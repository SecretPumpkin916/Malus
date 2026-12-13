// SPDX-License-Identifier: GPL-3.0-only
//! # Ring-3 process lifecycle glue — exit on the preemptive path
//!
//! `preempt_demo` proved ring-3 processes can be timer-preempted on separate
//! CR3s.  `lifecycle_demo` adds the missing half: a process can now *die*.
//! The child spinner runs a few rounds under normal timer preemption, then
//! executes `int $0x80` with an exit code in rax.  The kernel:
//!   - marks it Zombie in the process table (so its code survives),
//!   - retires its scheduling slot at once (so no tick resumes it),
//!   - has the parent `wait` reap it and prints the recovered code,
//!   - iretqs into the surviving parent, whose CR3 and full frame are loaded.
//!
//! Both the timer vector (0x20) and the exit vector (0x80, DPL 3) reach stubs
//! in `int_asm.rs` that share this module's single `Lifecycle` table — that
//! shared table is why a dead process cannot be scheduled by a stray timer
//! tick.  Software `int` needs no PIC ack, unlike the hardware timer.

use crate::io;
use crate::lifecycle_core::{
    sched_core::{self, RAX, R12, REGS},
    LifeError, Lifecycle,
};

const PARENT_PID: u32 = 1;
const CHILD_PID: u32 = 2;
const EXIT_CODE: u64 = 0xFEED_FACE_DEAD_BEEF;
const PARENT_SEED: u64 = 0x0000_1000_0000_0000;
const CHILD_SEED: u64 = 0x0000_2000_0000_0000;

static mut LIFE: Lifecycle = Lifecycle::new();
static mut TICKS: u64 = 0;
static mut EXITED: bool = false;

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

/// Kernel half of `user_timer_entry` (shared stub).  Normal preemption: save
/// the outgoing frame, charge it, pick the lowest-vruntime survivor, write its
/// frame back onto this ring-0 stack and switch CR3.  After the child exits
/// only the parent remains, so ticks stop counting switches — the observable
/// signature of a converged run queue.
#[unsafe(no_mangle)]
pub extern "C" fn user_timer_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let cr3 = unsafe { read_cr3() };
    let life = unsafe { &mut *core::ptr::addr_of_mut!(LIFE) };

    let out_r12 = regs[R12];
    let (incoming, in_cr3) = life.tick(&regs, cr3);
    frame.copy_from_slice(&incoming);
    if in_cr3 != cr3 { unsafe { write_cr3(in_cr3) }; }
    unsafe { crate::pic::acknowledge() }; // hardware IRQ0 must be acked

    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;
    let exited = unsafe { *core::ptr::addr_of!(EXITED) };
    io::raw_str("[life] tick=");
    io::raw_u64(*t);
    io::raw_str(" r12="); io::raw_u64(out_r12);
    io::raw_str(" cr3="); io::raw_u64(in_cr3);
    io::raw_str(" runnable="); io::raw_u64(life.runnable() as u64);
    io::raw_str(" exited="); io::raw_u64(if exited { 1 } else { 0 });
    io::raw_byte(b'\n');
}

/// Kernel half of `user_exit_entry`: a voluntary `int $0x80` from ring 3.
/// The outgoing frame's rax holds the exit code.  Unlike the timer path we do
/// NOT save this frame (the process is dying) and do NOT ack the PIC (software
/// trap, no 8259 involvement).  We retire the slot, reap via the parent's
/// wait, load the next runnable process's frame into this stack and iretq it.
#[unsafe(no_mangle)]
pub extern "C" fn user_exit_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let code = frame[RAX];
    let life = unsafe { &mut *core::ptr::addr_of_mut!(LIFE) };

    io::raw_str("[life] EXIT trap: code=");
    io::raw_u64(code);
    io::raw_str(" current_pid=");
    io::raw_u64(life.current_pid().unwrap_or(0) as u64);
    io::raw_byte(b'\n');

    // Retire the dying process from both tables.
    let died = life.exit(CHILD_PID, code);
    match died {
        Ok(pid) => {
            io::raw_str("[life] process "); io::raw_u64(pid as u64);
            io::raw_str(" -> Zombie (exit_code kept)\n");
        }
        Err(e) => {
            io::raw_str("[life] exit refused: ");
            io::raw_u64(match e {
                LifeError::NoProcess => 1,
                LifeError::NotRunning => 2,
                LifeError::NoChild => 3,
                LifeError::TableFull => 4,
            });
            io::raw_byte(b'\n');
        }
    }

    // Parent reaps: Zombie -> Free, and the code is recovered through wait.
    match life.wait(PARENT_PID) {
        Ok((pid, recovered)) => {
            io::raw_str("[life] parent wait reaped pid="); io::raw_u64(pid as u64);
            io::raw_str(" code="); io::raw_u64(recovered);
            io::raw_str(" match=");
            io::raw_u64(if recovered == code { 1 } else { 0 });
            io::raw_byte(b'\n');
        }
        Err(_) => io::raw_str("[life] parent wait: no zombie child\n"),
    }
    unsafe { *core::ptr::addr_of_mut!(EXITED) = true; }

    // Load the surviving parent into this stack and switch to its CR3.
    let next = life.frames.pick_next().unwrap_or(life.frames.current);
    let (incoming, in_cr3) = life.frames.load(next);
    frame.copy_from_slice(&incoming);
    let cur_cr3 = unsafe { read_cr3() };
    if in_cr3 != cur_cr3 { unsafe { write_cr3(in_cr3) }; }
    // No PIC ack: int $0x80 is a software trap.
    io::raw_str("[life] switched to surviving parent, runnable=");
    io::raw_u64(life.runnable() as u64);
    io::raw_byte(b'\n');
}

/// Build two spaces, install parent (infinite spinner) + child (exits), arm
/// the timer and exit gates, then enter the child at ring 3.  Never returns.
pub fn run() -> ! {
    io::raw_str("[life] building two address spaces\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[life] space build failed\n");
        halt();
    }

    extern "C" {
        fn user_spin();
        fn user_spin_end();
        fn user_exit_spin();
        fn user_exit_spin_end();
    }
    unsafe {
        // Parent runs the infinite spinner; child runs the one that exits.
        let psrc = user_spin as *const u8;
        let pend = user_spin_end as *const u8;
        core::ptr::copy_nonoverlapping(psrc, crate::spaces::code_frame(0) as *mut u8,
                                       pend.offset_from(psrc) as usize);
        let csrc = user_exit_spin as *const u8;
        let cend = user_exit_spin_end as *const u8;
        core::ptr::copy_nonoverlapping(csrc, crate::spaces::code_frame(1) as *mut u8,
                                       cend.offset_from(csrc) as usize);
    }

    let life = unsafe { &mut *core::ptr::addr_of_mut!(LIFE) };
    // Parent = pid 1 = space 0 (root, parent 0).  Child = pid 2 = space 1.
    let p = life.install(PARENT_PID, 0, unsafe { crate::spaces::cr3(0) },
                         sched_core::CLASS_STANDARD, PARENT_SEED);
    let c = life.install(CHILD_PID, PARENT_PID, unsafe { crate::spaces::cr3(1) },
                         sched_core::CLASS_STANDARD, CHILD_SEED);
    if p.is_err() || c.is_err() {
        io::raw_str("[life] process install failed\n");
        halt();
    }
    // Fill the ring-3 entry frames.  Lifecycle::install seeds only r12/cr3;
    // the CS/SS here must carry RPL 3 or iretq raises #GP (learned in v0.15).
    for (slot, _seed) in [(p.unwrap().slot, PARENT_SEED), (c.unwrap().slot, CHILD_SEED)] {
        let r = &mut life.frames.slots[slot].regs;
        r[sched_core::RIP] = crate::spaces::USER_VBASE;
        r[sched_core::CS] = crate::gdt_core::USER_CS;
        r[sched_core::RFLAGS] = 0x202;
        r[sched_core::RSP] = crate::spaces::USER_STACK_TOP;
        r[sched_core::SS] = crate::gdt_core::USER_SS;
    }
    io::raw_str("[life] parent(pid1)=spin  child(pid2)=exit-after-6-rounds\n");

    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_user_timer();  // 0x20 DPL0, ring-3 timer via iretq
        crate::idt::install_exit_gate();   // 0x80 DPL3, voluntary exit
        crate::tss::init();
        crate::pit::start();
    }
    io::raw_str("[life] timer(0x20) + exit(0x80,DPL3) gates armed\n");

    // Enter the CHILD first so the trace starts with it being preempted, then
    // exiting, leaving the parent as the sole survivor.  CRITICAL: point the
    // frame table's `current` at the child slot before entry — the timer stub
    // saves the outgoing frame into `slots[current]`, and leaving it at 0
    // (parent) would overwrite the parent's frame with the child's on tick 1.
    let child_slot = c.unwrap().slot;
    life.frames.current = child_slot;
    let entry = life.frames.slots[child_slot].regs;
    unsafe {
        write_cr3(crate::spaces::cr3(1));
        extern "C" { fn enter_iretq(frame: *const u64); }
        enter_iretq(entry.as_ptr());
    }
    unreachable!()
}

fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}
