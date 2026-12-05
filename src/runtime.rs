// SPDX-License-Identifier: GPL-3.0-only
//! # Preemptive runtime
//!
//! Owns the per-actor kernel stacks, the saved register contexts, and the
//! interrupt-time dispatch.  The arbiter decides *who* runs; this module
//! decides *how* the CPU is handed over.  Interrupts are off throughout the
//! dispatch (an interrupt gate clears IF), so the switch is atomic by
//! construction rather than by a lock.
//!
//! Stack discipline (this is the whole trick):
//!   - CPU pushes RIP/CS/RFLAGS; the stub pushes 15 GPRs => 144 bytes.
//!   - `saved_rsp` points at the low end of that 144-byte image.
//!   - We save BOTH the image and `saved_rsp` per actor.
//!   - Restoring writes the image back at that same `saved_rsp`, sets RSP to
//!     it, pops the GPRs and `iretq`s; the CPU then lands with RSP exactly
//!     where the interrupted actor left it.  No frame is ever lost.

use crate::arbiter::Arbiter;
use crate::contract::Class;
use crate::io;

pub const MAX_ACTORS: usize = 32;
pub const STACK_SIZE: usize = 8 * 1024;
const FRAME: u64 = 144; // 15 GPRs (120) + CPU frame (24); same-CPL iretq pops 3

/// Register image built by `int_asm.rs`.  Field order matches the push order
/// exactly; `repr(C)` forbids the compiler from reordering it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Context {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    // CPU-pushed frame follows:
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
}

impl Context {
    /// Synthetic frame for an actor that has never run.  `iretq` lands at
    /// `entry` with IF=1 on the actor's own stack.
    pub const fn initial(entry: u64) -> Self {
        Self {
            rax: 0, rbx: 0, rcx: 0, rdx: 0, rsi: 0, rdi: 0, rbp: 0,
            r8: 0, r9: 0, r10: 0, r11: 0, r12: 0, r13: 0, r14: 0, r15: 0,
            rip: entry,
            cs: 0x08,
            rflags: 0x202,
        }
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Stack([u8; STACK_SIZE]);

static mut STACKS: [Stack; MAX_ACTORS] = [Stack([0; STACK_SIZE]); MAX_ACTORS];
static mut CONTEXTS: [Option<Context>; MAX_ACTORS] = [None; MAX_ACTORS];
static mut SAVED_RSP: [u64; MAX_ACTORS] = [0; MAX_ACTORS];
static mut STARTED: [bool; MAX_ACTORS] = [false; MAX_ACTORS];
#[unsafe(no_mangle)]
pub static mut NEXT_RSP: u64 = 0;

pub struct Runtime {
    pub arbiter: Arbiter,
    pub current: Option<u32>,
    pub ticks: u64,
    pub switches: u64,
    pub slices: [u64; MAX_ACTORS],
    pub reports: u32,
}

static mut RUNTIME: Option<Runtime> = None;

impl Runtime {
    pub fn install(arbiter: Arbiter) {
        unsafe {
            RUNTIME = Some(Runtime {
                arbiter,
                current: None,
                ticks: 0,
                switches: 0,
                slices: [0; MAX_ACTORS],
                reports: 0,
            });
        }
    }

    pub fn get() -> &'static mut Runtime {
        unsafe { RUNTIME.as_mut().expect("runtime not installed") }
    }

    /// Seed an actor with a synthetic frame at the top of its own stack.
    pub fn prepare(id: u32, entry: u64) -> bool {
        let index = id as usize;
        if index >= MAX_ACTORS {
            return false;
        }
        unsafe {
            let top = STACKS[index].0.as_ptr().add(STACK_SIZE) as u64;
            let slot = top - FRAME;
            let mut ctx = Context::initial(entry);
            ctx.rbp = top; // valid frame-pointer base for a Rust callee
            core::ptr::write_unaligned(slot as *mut Context, ctx);
            CONTEXTS[index] = Some(Context::initial(entry));
            SAVED_RSP[index] = slot;
            STARTED[index] = false;
        }
        true
    }

    /// Begin preemptive execution through the same `iretq` an interrupt
    /// uses.  The synthetic frame sits at SAVED_RSP; skip the 15 saved GPRs
    /// so `iretq` reads RIP/CS/RFLAGS, after which RSP = stack top.
    pub fn enter(id: u32) -> ! {
        let index = id as usize;
        let saved = unsafe { SAVED_RSP[index] };
        let frame = saved + 120;
        let entry = unsafe {
            core::ptr::read_unaligned((saved + 120) as *const u64)
        };
        unsafe extern "C" {
            fn actor_start(base: u64) -> !;
        }
        unsafe { actor_start(saved + 144) }
    }

    fn restore(index: usize) -> u64 {
        unsafe {
            let slot = SAVED_RSP[index];
            if let Some(context) = CONTEXTS[index] {
                core::ptr::write_unaligned(slot as *mut Context, context);
            }
            slot
        }
    }
}

/// Shared device-IRQ dispatcher.  The per-vector stub pushed the vector
/// number just below the GPR image, so it sits at `saved_rsp + 120` — the
/// first qword above the fifteen saved registers.  No actor state is touched:
/// an IRQ returns to the exact instruction it interrupted.
#[unsafe(no_mangle)]
pub extern "C" fn irq_dispatch(saved_rsp: u64) {
    let vector = unsafe { *((saved_rsp + 120) as *const u64) } as u32;
    unsafe { crate::pic::acknowledge() };
    let _ = crate::kpi::dispatch(vector);
}

/// Called by `timer_entry` with the current stack pointer.  Returns the
/// stack pointer of the actor that should run next.
#[unsafe(no_mangle)]
pub extern "C" fn timer_dispatch(saved_rsp: u64) {
    let rt = Runtime::get();

    // Save the outgoing actor only when the interrupted stack belongs to a
    // live actor.  The boot stack (current=None) must never be captured.
    if let Some(id) = rt.current {
        let index = id as usize;
        if index < MAX_ACTORS {
            let (base, top) = unsafe {
                (STACKS[index].0.as_ptr() as u64,
                 STACKS[index].0.as_ptr().add(STACK_SIZE) as u64)
            };
            if saved_rsp >= base && saved_rsp < top {
                unsafe {
                    CONTEXTS[index] = Some(core::ptr::read_unaligned(saved_rsp as *const Context));
                    SAVED_RSP[index] = saved_rsp;
                }
            }
        }
    }

    rt.ticks += 1;
    unsafe { crate::pic::acknowledge() };

    let next = rt.arbiter.pick().or(rt.current);
    let next_id = match next {
        Some(id) => id,
        None => {
            unsafe { NEXT_RSP = saved_rsp };
            return;
        },
    };
    let index = next_id as usize;
    if rt.current != Some(next_id) {
        rt.switches += 1;
    }
    rt.current = Some(next_id);
    if index < MAX_ACTORS {
        rt.slices[index] += 1;
    }

    if rt.ticks % 16 == 0 {
        io::raw_str("[tick] n=");
        io::raw_u64(rt.ticks);
        io::raw_str(" sw=");
        io::raw_u64(rt.switches);
        io::raw_str(" cur=");
        io::raw_u64(next_id as u64);
        io::raw_byte(b'\n');
    }

    unsafe { NEXT_RSP = Runtime::restore(index) };
}

/// A fault is a kernel bug; print the interrupt image so it is diagnosable
/// on the same serial line as the boot transcript.
#[unsafe(no_mangle)]
pub extern "C" fn fault_dispatch(saved_rsp: u64) {
    let context = unsafe { core::ptr::read_unaligned(saved_rsp as *const Context) };
    let cs: u64;
    unsafe { core::arch::asm!("mov {}, cs", out(reg) cs, options(nostack)) };
    if cs & 3 == 3 {
        io::raw_str("[fault] from ring 3 (user violation)\n");
    }
    let _ = cs;
    io::raw_str("[fault] rip=");
    io::raw_u64(context.rip);
    io::raw_str(" rsp=");
    io::raw_u64(saved_rsp);
    io::raw_str(" rflags=");
    io::raw_u64(context.rflags);
    io::raw_byte(b'\n');
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}

/// First instruction of every actor.  It runs a bounded work loop; the
/// timer preempts it independently, so progress comes from real switches.
#[unsafe(no_mangle)]
pub extern "C" fn actor_entry() -> ! {
    let id = { let rt = Runtime::get(); rt.current.unwrap_or(0) };
    unsafe { core::arch::asm!("sti", options(nostack, preserves_flags)) };
    let rt = Runtime::get();
    let class = rt.arbiter.get(id).map(|a| a.class).unwrap_or(Class::Standard);
    let mut work: u64 = 0;
    loop {
        work = work.wrapping_add(1);
        if work == 0x20000 {
        }
        if work & 0x1FFFF == 0 {
            let rt = Runtime::get();
            io::raw_str("[actor "); io::raw_u64(id as u64); io::raw_str("] w=");
            io::raw_u64(work); io::raw_str(" t="); io::raw_u64(rt.ticks);
            io::raw_str(" sw="); io::raw_u64(rt.switches); io::raw_byte(b'\n');
        }
    }
}
