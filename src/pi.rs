// SPDX-License-Identifier: GPL-3.0-only
//! # Priority inheritance on the ring-3 path
//!
//! The classic priority-inversion case, live on real ring-3 processes with
//! independent CR3s:
//!
//!   - Low  (Background, quantum 1) acquires a mutex, enters a long critical
//!     section, and reports progress via OP_IDENTITY.
//!   - High (Interactive, quantum 16) tries to lock.  The lock is held, so the
//!     0x80 trap marks High SLEEPING and — this is PIP — raises Low's
//!     *effective* class to Interactive.  Low's declared class stays
//!     Background (P0 intact), but `sched_core` charges it at Interactive
//!     weight and refills a 16-tick quantum, so it drains the critical section
//!     at high priority instead of crawling on a 1-tick slice.
//!   - Low unlocks: the borrowed class is returned and High is woken and
//!     promoted to lock owner.  The inversion is bounded by the critical
//!     section, not by Low's original (tiny) share.
//!
//! Timer (0x20) and 0x80 traps share one frame table and one `PiTable`.  The
//! timer runs `tick_slice`, so the boost is observable as a longer quantum and
//! a shifted CPU share on the serial line.  No PIT ack for the software trap.

use crate::io;
use crate::pi_core::{self, LockResult, PiTable, UnlockResult};
use crate::sched_core::{self, FrameTable, RAX, RDI, REGS, R12};
use crate::syscalls::{OP_IDENTITY, OP_LOCK, OP_UNLOCK};

const LOW: u32 = 1;   // slot 0, Background, holds the lock
const HIGH: u32 = 2;  // slot 1, Interactive, waits then inherits
const LOW_SEED: u64 = 0x0000_1000_0000_0000;
const HIGH_SEED: u64 = 0x0000_2000_0000_0000;

static mut TABLE: FrameTable = FrameTable::new();
static mut PI: PiTable = PiTable::new();
static mut TICKS: u64 = 0;
static mut SLEEPS: u64 = 0;
static mut BOOST_TICKS: u64 = 0;
static mut TIMER_STARTED: bool = false;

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

/// Copy the frame table's effective classes from the PI table.  Called after
/// every lock/unlock and every tick, so the two sources of truth can never
/// drift: effective class is *derived* from who waits on the lock.
unsafe fn sync_effective() {
    let table = &mut *core::ptr::addr_of_mut!(TABLE);
    let pi = &*core::ptr::addr_of!(PI);
    for i in 0..table.slots.len() {
        let pid = table.slots[i].id;
        if table.slots[i].active {
            table.slots[i].effective = pi.effective(pid);
        }
    }
}

/// Switch the CPU to `slot`, copying that slot's frame onto this interrupt
/// stack and moving into its CR3.  The stub's `iretq` resumes it; the outgoing
/// frame is assumed already saved via `save_current`.
unsafe fn switch_to(frame: &mut [u64], slot: usize) {
    let table = &mut *core::ptr::addr_of_mut!(TABLE);
    table.current = slot;
    let (incoming, in_cr3) = table.load(slot);
    frame.copy_from_slice(&incoming);
    let cr3 = read_cr3();
    if in_cr3 != cr3 { write_cr3(in_cr3); }
}

/// Timer dispatch (0x20): weighted timeslices over the shared frame table.
/// Keeps effective classes synced each tick, then prints the state.
#[unsafe(no_mangle)]
pub extern "C" fn user_timer_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let cr3 = unsafe { read_cr3() };
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };

    let out_r12 = regs[R12];
    let (incoming, in_cr3) = table.tick_slice(&regs, cr3);
    frame.copy_from_slice(&incoming);
    if in_cr3 != cr3 { unsafe { write_cr3(in_cr3) }; }
    unsafe { crate::pic::acknowledge() };

    unsafe { sync_effective() };
    let pi = unsafe { &*core::ptr::addr_of!(PI) };
    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;
    let boosted = table.slots.iter().any(|s| s.active && s.effective > s.class);
    if boosted { unsafe { *core::ptr::addr_of_mut!(BOOST_TICKS) += 1; } }
    let cur = table.current;
    io::raw_str("[pi] tick=");
    io::raw_u64(*t);
    io::raw_str(" r12="); io::raw_u64(out_r12);
    io::raw_str(" declared="); io::raw_u64(table.slots[0].class as u64);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].class as u64);
    io::raw_str(" effective="); io::raw_u64(table.slots[0].effective as u64);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].effective as u64);
    io::raw_str(" q="); io::raw_u64(table.slots[0].budget);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].budget);
    io::raw_str(" shares=");
    io::raw_u64(table.slots[0].slices); io::raw_byte(b'/'); io::raw_u64(table.slots[1].slices);
    io::raw_str(" cur="); io::raw_u64(cur as u64);
    io::raw_byte(b'\n');
}

/// 0x80 trap: OP_LOCK / OP_UNLOCK / OP_IDENTITY.
#[unsafe(no_mangle)]
pub extern "C" fn user_exit_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let rax = frame[RAX];
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let cur = table.current;
    let pid = table.slots[cur].id;

    if rax == OP_IDENTITY {
        io::raw_str("[pi] LOW critical-section r12="); io::raw_u64(frame[RDI]);
        io::raw_str(" effective="); io::raw_u64(table.slots[cur].effective as u64);
        io::raw_byte(b'\n');
        return; // resume same process
    }

    if rax == OP_LOCK {
        let pi = unsafe { &mut *core::ptr::addr_of_mut!(PI) };
        match pi.lock(pid) {
            LockResult::Acquired => {
                frame[RAX] = 1;
                unsafe { sync_effective() };
                io::raw_str("[pi] LOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" Acquired owner="); io::raw_u64(pi.lock.owner.unwrap_or(0) as u64);
                io::raw_byte(b'\n');
                // Arm the timer only after Low has taken the lock.  Starting
                // PIT before ring-3 entry would let High (Interactive, low
                // vruntime) win the first tick and grab the lock itself — no
                // inversion to demonstrate.  One-shot, on the first acquire.
                if !unsafe { *core::ptr::addr_of!(TIMER_STARTED) } {
                    unsafe {
                        *core::ptr::addr_of_mut!(TIMER_STARTED) = true;
                        crate::pit::start();
                    }
                    io::raw_str("[pi] timer armed after owner took the lock\n");
                }
                return; // resume same process with RAX=1
            }
            LockResult::Blocked { owner } => {
                frame[RAX] = 0;
                table.sleep(pid, 1); // SLEEPING on the lock
                unsafe { sync_effective() };
                unsafe { *core::ptr::addr_of_mut!(SLEEPS) += 1; }
                io::raw_str("[pi] LOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" Blocked on owner="); io::raw_u64(owner as u64);
                io::raw_str(" -> owner effective borrowed=");
                io::raw_u64(table.slots.iter().find(|s| s.id == owner).map(|s| s.effective).unwrap_or(0) as u64);
                io::raw_byte(b'\n');
                // Save the sleeper's frame, then switch to the (boosted) owner.
                table.save_current(&regs, unsafe { read_cr3() });
                let owner_slot = table.slots.iter().position(|s| s.active && s.id == owner);
                if let Some(s) = owner_slot {
                    unsafe { switch_to(frame, s) };
                }
                return;
            }
            LockResult::Full => {
                frame[RAX] = u64::MAX;
                io::raw_str("[pi] LOCK wait queue full\n");
                return;
            }
        }
    }

    if rax == OP_UNLOCK {
        let pi = unsafe { &mut *core::ptr::addr_of_mut!(PI) };
        match pi.unlock(pid) {
            UnlockResult::Released { next } => {
                unsafe { sync_effective() };
                io::raw_str("[pi] UNLOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" effective returned=");
                io::raw_u64(table.slots[cur].effective as u64);
                io::raw_str(" woke="); io::raw_u64(next.unwrap_or(0) as u64);
                io::raw_str(" boosts="); io::raw_u64(pi.boosts);
                io::raw_str(" restorations="); io::raw_u64(pi.restorations);
                io::raw_byte(b'\n');
                if let Some(npid) = next {
                    if let Some(s) = table.slots.iter().position(|s| s.active && s.id == npid && s.sleeping) {
                        table.wakeup(1);
                        table.save_current(&regs, unsafe { read_cr3() });
                        unsafe { switch_to(frame, s) };
                    }
                }
                return; // otherwise resume same process
            }
            UnlockResult::NotOwner => {
                io::raw_str("[pi] UNLOCK refused: not owner\n");
                return;
            }
        }
    }

    io::raw_str("[pi] unexpected trap rax="); io::raw_u64(rax);
    io::raw_byte(b'\n');
}

/// Build two isolated spaces, install Low (Background, lock owner) + High
/// (Interactive, contender), arm timer + 0x80 gate, enter Low so it grabs the
/// lock first.  Never returns.
pub fn run() -> ! {
    io::raw_str("[pi] building two address spaces (Low=Background owner, High=Interactive contender)\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[pi] space build failed\n");
        halt();
    }
    extern "C" {
        fn user_pi_low(); fn user_pi_low_end();
        fn user_pi_high(); fn user_pi_high_end();
    }
    unsafe {
        let l = user_pi_low as *const u8;
        let le = user_pi_low_end as *const u8;
        core::ptr::copy_nonoverlapping(l, crate::spaces::code_frame(0) as *mut u8,
                                       le.offset_from(l) as usize);
        let h = user_pi_high as *const u8;
        let he = user_pi_high_end as *const u8;
        core::ptr::copy_nonoverlapping(h, crate::spaces::code_frame(1) as *mut u8,
                                       he.offset_from(h) as usize);
    }

    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let seeds = [LOW_SEED, HIGH_SEED];
    let classes = [pi_core::CLASS_BACKGROUND, pi_core::CLASS_INTERACTIVE];
    for (i, pid) in [LOW, HIGH].iter().enumerate() {
        let ok = table.install_with_class(
            *pid, unsafe { crate::spaces::cr3(i) },
            crate::spaces::USER_VBASE,
            crate::gdt_core::USER_CS, 0x202,
            crate::spaces::USER_STACK_TOP, crate::gdt_core::USER_SS,
            seeds[i], classes[i],
        );
        if !ok { io::raw_str("[pi] install failed\n"); halt(); }
    }
    let pi = unsafe { &mut *core::ptr::addr_of_mut!(PI) };
    pi.install(LOW, classes[0]);
    pi.install(HIGH, classes[1]);
    unsafe { sync_effective() };
    io::raw_str("[pi] Low declared=Background(q1)  High declared=Interactive(q16)\n");

    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_user_timer();
        crate::idt::install_exit_gate();
        crate::tss::init();
        // PIT is armed on Low's first OP_LOCK (see the trap handler) so the
        // lock owner is established before High can contend for it.
    }
    io::raw_str("[pi] trap(0x80,DPL3) armed; entering Low (timer armed on first lock)\n");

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
