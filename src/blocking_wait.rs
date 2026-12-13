// SPDX-License-Identifier: GPL-3.0-only
//! # Blocking-wait glue — sleep/wakeup on the real ring-3 path
//!
//! Follows xv6's wait/sleep/wakeup (kernel/proc.c), adapted to Malus's
//! single-core interrupt-gated world (no lock needed).  The parent spinner
//! calls `int $0x80` with rax=OP_WAIT: the kernel marks it SLEEPING, preserves
//! its frame and slot, and iretqs into the child.  The child later exits with
//! `int $0x80` (rax = exit code): the kernel marks it Zombie, retires its slot,
//! calls wakeup(chan=child_pid), injects the code into the parent's saved RAX,
//! loads the parent's intact frame and iretqs back into it.  The parent then
//! prints the recovered code via rax=OP_IDENTITY — the `for(;;)`-style resume
//! proof that it genuinely slept and woke, rather than reaping synchronously
//! in the exit trap as v0.17 did.
//!
//! The 0x80 trap is multiplexed by rax: OP_WAIT suspends, OP_IDENTITY prints
//! rdi and resumes the same process, any other value is an exit code.

use crate::io;
use crate::syscalls::{OP_IDENTITY, OP_WAIT};
use crate::wait_core::{
    sched_core::{self, RAX, R12, REGS},
    WaitBridge, WaitError, WaitResult,
};

const PARENT_PID: u32 = 1;
const CHILD_PID: u32 = 2;
const EXIT_CODE: u64 = 0xDEAD_BEEF_CAFE_BABE;
const PARENT_SEED: u64 = 0x0000_1000_0000_0000;
const CHILD_SEED: u64 = 0x0000_2000_0000_0000;

static mut BRIDGE: WaitBridge = WaitBridge::new();
static mut TICKS: u64 = 0;
static mut PARENT_SLEPT: bool = false;
static mut CHILD_EXITED: bool = false;
static mut CODE_OK: bool = false;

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

/// Timer dispatch (0x20) over the SAME bridge.  Sleeping processes are skipped
/// by pick_next, so a waiting parent is never resumed by a stray tick.
#[unsafe(no_mangle)]
pub extern "C" fn user_timer_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let cr3 = unsafe { read_cr3() };
    let bridge = unsafe { &mut *core::ptr::addr_of_mut!(BRIDGE) };

    let out_r12 = regs[R12];
    let (incoming, in_cr3) = bridge.frames.tick(&regs, cr3);
    frame.copy_from_slice(&incoming);
    if in_cr3 != cr3 { unsafe { write_cr3(in_cr3) }; }
    unsafe { crate::pic::acknowledge() };

    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;
    let slept = unsafe { *core::ptr::addr_of!(PARENT_SLEPT) };
    io::raw_str("[wait] tick=");
    io::raw_u64(*t);
    io::raw_str(" r12="); io::raw_u64(out_r12);
    io::raw_str(" runnable="); io::raw_u64(bridge.runnable() as u64);
    io::raw_str(" parent_sleeping="); io::raw_u64(if slept { 1 } else { 0 });
    io::raw_byte(b'\n');
}

/// The multiplexed 0x80 trap handler.
#[unsafe(no_mangle)]
pub extern "C" fn user_exit_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let rax = frame[RAX];
    let bridge = unsafe { &mut *core::ptr::addr_of_mut!(BRIDGE) };

    if rax == OP_WAIT {
        // ---- parent calls wait: suspend it, switch to the child ----
        let pid = bridge.frames.slots[bridge.frames.current].id;
        let rdi = frame[sched_core::RDI]; // child pid argument
        io::raw_str("[wait] OP_WAIT from pid="); io::raw_u64(pid as u64);
        io::raw_str(" child="); io::raw_u64(rdi); io::raw_byte(b'\n');
        match bridge.wait(pid, rdi as u32) {
            Ok(WaitResult::Suspended { chan }) => {
                unsafe { *core::ptr::addr_of_mut!(PARENT_SLEPT) = true; }
                io::raw_str("[wait] parent SLEEPING on chan="); io::raw_u64(chan);
                io::raw_str(" frame preserved\n");
            }
            Ok(WaitResult::Reaped(p, code)) => {
                // Fast path: child already Zombie — inject code and resume self.
                frame[RAX] = code;
                io::raw_str("[wait] fast-path reap child="); io::raw_u64(p as u64);
                io::raw_byte(b'\n');
                let _ = bridge.ready_after_wake(pid);
                return; // iretq back into the same process with code in rax
            }
            Ok(WaitResult::NoChildren) | Err(_) => {
                io::raw_str("[wait] wait failed\n");
            }
        }
        // Save the parent's outgoing frame (with the OP_WAIT trap image) into
        // its slot, then switch to the now-sole runnable process.
        bridge.frames.save_current(&regs, unsafe { read_cr3() });
        let next = match bridge.frames.pick_next() {
            Some(n) => n,
            None => { return; } // nobody to run; iretq would resume a sleeper
        };
        let cur = bridge.frames.current;
        bridge.frames.current = next;
        let (incoming, in_cr3) = bridge.frames.load(next);
        frame.copy_from_slice(&incoming);
        let cur_cr3 = unsafe { read_cr3() };
        if in_cr3 != cur_cr3 { unsafe { write_cr3(in_cr3) }; }
        io::raw_str("[wait] switched away from slot="); io::raw_u64(cur as u64);
        io::raw_str(" to slot="); io::raw_u64(next as u64); io::raw_byte(b'\n');
        return;
    }

    if rax == OP_IDENTITY {
        // ---- resumed parent reports the recovered exit code ----
        let rdi = frame[sched_core::RDI];
        let expected = unsafe { *core::ptr::addr_of!(CODE_OK) };
        io::raw_str("[wait] parent resumed, recovered code via OP_IDENTITY: ");
        io::raw_u64(rdi);
        io::raw_str(" match=");
        io::raw_u64(if rdi == EXIT_CODE && expected { 1 } else { 0 });
        io::raw_byte(b'\n');
        return; // iretq resumes the same process (frame untouched)
    }

    // ---- otherwise: rax is an exit code ----
    let code = rax;
    let pid = bridge.frames.slots[bridge.frames.current].id;
    io::raw_str("[wait] EXIT from pid="); io::raw_u64(pid as u64);
    io::raw_str(" code="); io::raw_u64(code); io::raw_byte(b'\n');

    match bridge.exit(pid, code) {
        Ok(n) => {
            io::raw_str("[wait] exit woke "); io::raw_u64(n as u64);
            io::raw_str(" waiter(s)\n");
        }
        Err(e) => {
            io::raw_str("[wait] exit refused: ");
            io::raw_u64(match e { WaitError::NoProcess => 1, WaitError::BadState => 2 });
            io::raw_byte(b'\n');
        }
    }
    unsafe { *core::ptr::addr_of_mut!(CHILD_EXITED) = true; }

    // Inject the exit code into the parent's preserved frame RAX.  This is the
    // value iretq will hand to user mode when the parent resumes after wait.
    let parent_slot = bridge.frames.slots.iter().position(|s| s.active && s.id == PARENT_PID);
    if let Some(ps) = parent_slot {
        bridge.frames.slots[ps].regs[RAX] = code;
        let _ = bridge.ready_after_wake(PARENT_PID);
        unsafe { *core::ptr::addr_of_mut!(CODE_OK) = true; }
        io::raw_str("[wait] wakeup: parent RUNNABLE, exit code injected into its RAX\n");
    }

    // Also perform the xv6 wait_resume re-scan: the parent's wait loop finds
    // the Zombie and reaps it, proving the for(;;) semantics across time.
    match bridge.wait_resume(PARENT_PID, pid) {
        Ok(Some((child, recovered))) => {
            io::raw_str("[wait] parent wait_resume reaped child="); io::raw_u64(child as u64);
            io::raw_str(" code="); io::raw_u64(recovered); io::raw_byte(b'\n');
        }
        _ => io::raw_str("[wait] parent wait_resume: no zombie\n"),
    }

    // Load the parent's frame into this stack and switch to its CR3.
    let next = parent_slot.unwrap_or(bridge.frames.current);
    bridge.frames.current = next;
    let (incoming, in_cr3) = bridge.frames.load(next);
    frame.copy_from_slice(&incoming);
    let cur_cr3 = unsafe { read_cr3() };
    if in_cr3 != cur_cr3 { unsafe { write_cr3(in_cr3) }; }
    io::raw_str("[wait] iretq into parent, runnable="); io::raw_u64(bridge.runnable() as u64);
    io::raw_byte(b'\n');
    // No PIC ack: int $0x80 is a software trap.
}

/// Build two spaces, install parent (waits) + child (exits), arm gates, enter
/// the PARENT first so it sleeps before the child exits.  Never returns.
pub fn run() -> ! {
    io::raw_str("[wait] building two address spaces\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[wait] space build failed\n");
        halt();
    }

    extern "C" {
        fn user_wait_parent();
        fn user_wait_parent_end();
        fn user_wait_child();
        fn user_wait_child_end();
    }
    unsafe {
        let psrc = user_wait_parent as *const u8;
        let pend = user_wait_parent_end as *const u8;
        core::ptr::copy_nonoverlapping(psrc, crate::spaces::code_frame(0) as *mut u8,
                                       pend.offset_from(psrc) as usize);
        let csrc = user_wait_child as *const u8;
        let cend = user_wait_child_end as *const u8;
        core::ptr::copy_nonoverlapping(csrc, crate::spaces::code_frame(1) as *mut u8,
                                       cend.offset_from(csrc) as usize);
    }

    let bridge = unsafe { &mut *core::ptr::addr_of_mut!(BRIDGE) };
    let p = bridge.install_parent_child(unsafe { crate::spaces::cr3(0) },
                                        unsafe { crate::spaces::cr3(1) });
    let (_p, _c) = match p { Ok(v) => v, Err(_) => { io::raw_str("[wait] install failed\n"); halt(); } };
    for (slot, seed) in [(0usize, PARENT_SEED), (1usize, CHILD_SEED)] {
        let r = &mut bridge.frames.slots[slot].regs;
        r[sched_core::RIP] = crate::spaces::USER_VBASE;
        r[sched_core::CS] = crate::gdt_core::USER_CS; // RPL3 baked in
        r[sched_core::RFLAGS] = 0x202;
        r[sched_core::RSP] = crate::spaces::USER_STACK_TOP;
        r[sched_core::SS] = crate::gdt_core::USER_SS;
        r[R12] = seed;
    }
    // Enter the PARENT (slot 0) so it can sleep in wait before child exits.
    bridge.frames.current = 0;
    io::raw_str("[wait] parent(pid1)=wait  child(pid2)=exit-after-8-rounds\n");

    // No PIT here on purpose: the whole point is the *voluntary* sleep/wakeup,
    // driven by int $0x80.  A pending timer tick would preempt the parent
    // before its first `wait` instruction.  Switching is done explicitly in
    // the wait/exit traps, so the sequence is deterministic and self-checking.
    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_exit_gate();   // 0x80 DPL3, wait/exit/identity traps
        crate::tss::init();                // ring-3 traps need RSP0 on the stub
    }
    io::raw_str("[wait] trap(0x80,DPL3) armed, no timer (voluntary switch only)\n");

    let entry = bridge.frames.slots[0].regs;
    unsafe {
        write_cr3(crate::spaces::cr3(0));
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
