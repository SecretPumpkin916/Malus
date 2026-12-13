// SPDX-License-Identifier: GPL-3.0-only
//! # Re-nicing on the ring-3 weighted path
//!
//! v0.16 wired the class contract into ring-3 scheduling, but a process's
//! class was fixed at install time.  `contract::Class` has always allowed a
//! one-way narrowing (`may_narrow_to`: target <= current) and the arbiter
//! counts refused escalations — yet that P0 rule only ever touched ring-0
//! actors.  This demo brings re-nicing to *real* weighted ring-3 processes:
//!
//!   - Two processes start Interactive (equal weight -> ~1:1 share).
//!   - Process B issues `int $0x80` with rax=OP_NICE(13) to downgrade itself
//!     to Background (rdi=0): legal, `set_class` succeeds, and because
//!     `charge()` reads the class every tick, B's share collapses immediately
//!     to 1/16 while A keeps running — ~16:1 from that point on.
//!   - B then tries to escalate back to Interactive (rdi=3): refused by the
//!     P0 rule, counted in `refused`, class unchanged.  Escalation cannot be
//!     bought back through a syscall.
//!
//! Both the timer (0x20) and the 0x80 trap share one frame table, so a class
//! change is visible to the very next scheduling decision.

use crate::io;
use crate::sched_core::{self, FrameTable, R12, RAX, RDI, REGS};
use crate::syscalls::OP_NICE;

const PROCS: usize = 2;
const SEED: [u64; PROCS] = [0x0000_1000_0000_0000, 0x0000_2000_0000_0000];

static mut TABLE: FrameTable = FrameTable::new();
static mut TICKS: u64 = 0;
static mut NICE_CALLS: u64 = 0;

#[inline(always)]
unsafe fn read_cr3() -> u64 {
    let v: u64;
    core::arch::asm!("mov {}, cr3", out(reg) v, options(nostack));
    v
}
#[inline(always)]
unsafe fn write_cr3(v: u64) {
    core::arch::asm!("mov cr3, {}", in(reg) v, options(nostack, preserves_flags));
}

/// Timer dispatch: weighted scheduling over the shared frame table.  Prints
/// each process's cumulative slices so a mid-run class change is observable
/// as a kink in the share ratio.
#[unsafe(no_mangle)]
pub extern "C" fn user_timer_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let cr3 = unsafe { read_cr3() };
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };

    let out_r12 = regs[R12];
    let (incoming, in_cr3) = table.tick(&regs, cr3);
    frame.copy_from_slice(&incoming);
    if in_cr3 != cr3 { unsafe { write_cr3(in_cr3) }; }
    unsafe { crate::pic::acknowledge() };

    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;
    io::raw_str("[nice] tick=");
    io::raw_u64(*t);
    io::raw_str(" r12="); io::raw_u64(out_r12);
    io::raw_str(" slices=");
    io::raw_u64(table.slots[0].slices); io::raw_byte(b'/'); io::raw_u64(table.slots[1].slices);
    io::raw_str(" cls=");
    io::raw_u64(table.slots[0].class as u64); io::raw_byte(b'/'); io::raw_u64(table.slots[1].class as u64);
    io::raw_str(" refused="); io::raw_u64(table.refused);
    io::raw_byte(b'\n');
}

/// 0x80 trap: the only operation here is OP_NICE.  Read the caller's pid from
/// the current slot, apply `set_class`, and report the outcome.  We do NOT
/// switch processes — the trap returns into the same caller with its frame
/// intact, so the next timer tick simply observes the new class.
#[unsafe(no_mangle)]
pub extern "C" fn user_exit_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let rax = frame[RAX];
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let pid = table.slots[table.current].id;
    let target = frame[RDI];

    if rax != OP_NICE {
        io::raw_str("[nice] unexpected trap rax="); io::raw_u64(rax);
        io::raw_byte(b'\n');
        return;
    }

    let ok = table.set_class(pid, target as u8);
    let n = unsafe { &mut *core::ptr::addr_of_mut!(NICE_CALLS) };
    *n += 1;
    io::raw_str("[nice] OP_NICE pid="); io::raw_u64(pid as u64);
    io::raw_str(" target="); io::raw_u64(target);
    io::raw_str(" result="); io::raw_u64(if ok { 1 } else { 0 });
    io::raw_str(" now_cls="); io::raw_u64(table.slots[table.current].class as u64);
    io::raw_str(" refused="); io::raw_u64(table.refused);
    io::raw_byte(b'\n');
}

/// Build two spaces, seed both Interactive, arm timer + 0x80 gate, enter.
pub fn run() -> ! {
    io::raw_str("[nice] building two address spaces (both Interactive)\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[nice] space build failed\n");
        halt();
    }
    extern "C" {
        fn user_nice_a(); fn user_nice_a_end();
        fn user_nice_b(); fn user_nice_b_end();
    }
    unsafe {
        let a = user_nice_a as *const u8;
        let ae = user_nice_a_end as *const u8;
        core::ptr::copy_nonoverlapping(a, crate::spaces::code_frame(0) as *mut u8,
                                       ae.offset_from(a) as usize);
        let b = user_nice_b as *const u8;
        let be = user_nice_b_end as *const u8;
        core::ptr::copy_nonoverlapping(b, crate::spaces::code_frame(1) as *mut u8,
                                       be.offset_from(b) as usize);
    }
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    for i in 0..PROCS {
        let ok = table.install_with_class(
            i as u32, unsafe { crate::spaces::cr3(i) },
            crate::spaces::USER_VBASE,
            crate::gdt_core::USER_CS, 0x202,
            crate::spaces::USER_STACK_TOP, crate::gdt_core::USER_SS,
            SEED[i], sched_core::CLASS_INTERACTIVE, // both start equal
        );
        if !ok { io::raw_str("[nice] install failed\n"); halt(); }
    }
    io::raw_str("[nice] A=Interactive  B=Interactive -> B downgrades to Background\n");
    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_user_timer();  // 0x20, weighted timer scheduling
        crate::idt::install_exit_gate();   // 0x80 DPL3, OP_NICE trap
        crate::tss::init();
        crate::pit::start();
    }
    io::raw_str("[nice] timer(0x20) + nice trap(0x80,DPL3) armed\n");

    let entry = table.slots[0].regs;
    unsafe {
        write_cr3(crate::spaces::cr3(0));
        extern "C" { fn enter_iretq(frame: *const u64); }
        enter_iretq(entry.as_ptr());
    }
    unreachable!()
}

fn halt() -> ! {
    loop { unsafe { core::arch::asm!("hlt", options(nostack)) }; }
}
