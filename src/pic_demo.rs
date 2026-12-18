// SPDX-License-Identifier: GPL-3.0-only
//! # Transitive priority inheritance on the ring-3 path
//!
//! Extends v0.21's single-hop PIP into a two-hop chain, live on the serial:
//!
//!   L (pid1, Background, q1) holds lock A
//!   M (pid2, Utility, q4)    holds lock B, then blocks on A
//!   H (pid3, Interactive)    kernel-injected virtual waiter on B — it never
//!                            runs ring3 code, it only sits in the wait graph
//!                            (2 address spaces cannot host a third real
//!                            process, but inheritance needs no CR3)
//!
//! When M acquires B the kernel injects H's lock(B) request: M borrows
//! Interactive from H (hop 1).  When M then blocks on A (held by L), the
//! borrowed class propagates a SECOND hop to L — L's effective becomes
//! Interactive, quantum 1 -> 16, so it drains its critical section fast.
//! On L's unlock the chain unwinds: L returns to Background, A goes to M;
//! M's unlock of B hands it to H and M returns to Utility.
//!
//! Timer (0x20) runs tick_slice, so the transitive boost is observable as a
//! live change of effective class and quantum on the serial line.

use crate::io;
use crate::pic_core::{self, LockOutcome, PicTable, UnlockOutcome};
use crate::sched_core::{self, FrameTable, RAX, RDI, REGS, R12};

const L: usize = 1;   // slot 0, Background, holds lock A
const M: usize = 2;   // slot 1, Utility, holds lock B then waits on A
const H: usize = 3;   // virtual waiter, Interactive, never runs ring3
const LOCK_A: usize = 0;
const LOCK_B: usize = 1;
const L_SEED: u64 = 0x0000_1000_0000_0000;
const M_SEED: u64 = 0x0000_2000_0000_0000;

static mut TABLE: FrameTable = FrameTable::new();
static mut PIC: PicTable = PicTable::new();
static mut TICKS: u64 = 0;
static mut BOOST_TICKS: u64 = 0;
static mut TIMER_STARTED: bool = false;
static mut H_INJECTED: bool = false;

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

/// Mirror the wait-for graph's effective classes into scheduler slots.
/// Effective is derived from the graph, never a second stored truth.
unsafe fn sync_effective() {
    let table = &mut *core::ptr::addr_of_mut!(TABLE);
    let pic = &*core::ptr::addr_of!(PIC);
    for i in 0..table.slots.len() {
        let pid = table.slots[i].id;
        if table.slots[i].active {
            table.slots[i].effective = pic.effective(pid as usize);
        }
    }
}

unsafe fn switch_to(frame: &mut [u64], slot: usize) {
    let table = &mut *core::ptr::addr_of_mut!(TABLE);
    table.current = slot;
    let (incoming, in_cr3) = table.load(slot);
    frame.copy_from_slice(&incoming);
    let cr3 = read_cr3();
    if in_cr3 != cr3 { write_cr3(in_cr3); }
}

/// Timer (0x20): weighted timeslices; shows effective classes and quanta.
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
    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;
    let boosted = table.slots.iter().any(|s| s.active && s.effective > s.class);
    if boosted { unsafe { *core::ptr::addr_of_mut!(BOOST_TICKS) += 1; } }
    io::raw_str("[pic] tick="); io::raw_u64(*t);
    io::raw_str(" declared="); io::raw_u64(table.slots[0].class as u64);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].class as u64);
    io::raw_str(" effective="); io::raw_u64(table.slots[0].effective as u64);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].effective as u64);
    io::raw_str(" q="); io::raw_u64(table.slots[0].budget);
    io::raw_byte(b'/'); io::raw_u64(table.slots[1].budget);
    io::raw_str(" shares=");
    io::raw_u64(table.slots[0].slices); io::raw_byte(b'/'); io::raw_u64(table.slots[1].slices);
    io::raw_str(" cur="); io::raw_u64(table.current as u64);
    io::raw_str(" bt="); io::raw_u64(unsafe { *core::ptr::addr_of!(BOOST_TICKS) });
    io::raw_byte(b'\n');
}

/// 0x80 trap: OP_LOCK / OP_UNLOCK (RDI = lock id) / OP_IDENTITY.
#[unsafe(no_mangle)]
pub extern "C" fn user_exit_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let rax = frame[RAX];
    let lock_id = frame[RDI] as usize;
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let cur = table.current;
    let pid = table.slots[cur].id as usize;

    if rax == crate::syscalls::OP_IDENTITY {
        io::raw_str("[pic] L critical r12="); io::raw_u64(frame[R12]);
        io::raw_str(" eff="); io::raw_u64(table.slots[cur].effective as u64);
        io::raw_byte(b'\n');
        return;
    }

    if rax == crate::syscalls::OP_LOCK {
        let pic = unsafe { &mut *core::ptr::addr_of_mut!(PIC) };
        match pic.lock(pid, lock_id) {
            LockOutcome::Acquired => {
                frame[RAX] = 1;
                unsafe { sync_effective() };
                io::raw_str("[pic] LOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" lock="); io::raw_u64(lock_id as u64);
                io::raw_str(" Acquired\n");

                // Arm PIT only after L owns A — otherwise a higher-weight
                // process could win the first tick and invert the setup.
                if !unsafe { *core::ptr::addr_of!(TIMER_STARTED) } {
                    unsafe {
                        *core::ptr::addr_of_mut!(TIMER_STARTED) = true;
                        crate::pit::start();
                    }
                    io::raw_str("[pic] timer armed after L took A\n");
                }

                // When M takes B, inject virtual Interactive waiter H on B.
                // This boosts M (hop 1); M's later wait on A carries the
                // borrowed class to L (hop 2) — the transitive chain.
                if pid == M && lock_id == LOCK_B && !unsafe { *core::ptr::addr_of!(H_INJECTED) } {
                    unsafe { *core::ptr::addr_of_mut!(H_INJECTED) = true; }
                    match pic.lock(H, LOCK_B) {
                        LockOutcome::Blocked { owner } => {
                            unsafe { sync_effective() };
                            io::raw_str("[pic] H(Interactive) waits B -> M eff=");
                            io::raw_u64(table.slots[1].effective as u64);
                            io::raw_str(" owner="); io::raw_u64(owner as u64);
                            io::raw_byte(b'\n');
                        }
                        _ => { io::raw_str("[pic] H inject unexpected\n"); }
                    }
                }
                return;
            }
            LockOutcome::Blocked { owner } => {
                frame[RAX] = 0;
                table.sleep(pid as u32, lock_id as u64 + 1);
                unsafe { sync_effective() };
                io::raw_str("[pic] LOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" lock="); io::raw_u64(lock_id as u64);
                io::raw_str(" Blocked owner="); io::raw_u64(owner as u64);
                if pid == M && lock_id == LOCK_A {
                    io::raw_str(" -> L eff transitively=");
                    io::raw_u64(table.slots[0].effective as u64);
                }
                io::raw_byte(b'\n');
                table.save_current(&regs, unsafe { read_cr3() });
                if let Some(s) = table.slots.iter().position(|s| s.active && s.id as usize == owner) {
                    unsafe { switch_to(frame, s) };
                }
                return;
            }
            LockOutcome::BadLock => {
                frame[RAX] = u64::MAX;
                io::raw_str("[pic] LOCK bad lock id\n");
            }
        }
        return;
    }

    if rax == crate::syscalls::OP_UNLOCK {
        let pic = unsafe { &mut *core::ptr::addr_of_mut!(PIC) };
        match pic.unlock(pid, lock_id) {
            UnlockOutcome::Released { next } => {
                unsafe { sync_effective() };
                io::raw_str("[pic] UNLOCK pid="); io::raw_u64(pid as u64);
                io::raw_str(" lock="); io::raw_u64(lock_id as u64);
                io::raw_str(" self_eff="); io::raw_u64(table.slots[cur].effective as u64);
                io::raw_str(" next="); io::raw_u64(next.unwrap_or(0) as u64);
                io::raw_str(" boosts="); io::raw_u64(pic.boosts);
                io::raw_str(" restored="); io::raw_u64(pic.restorations);
                io::raw_byte(b'\n');
                if let Some(np) = next {
                    table.wakeup(lock_id as u64 + 1);
                    if let Some(s) = table.slots.iter().position(|s| s.active && s.id as usize == np && !s.sleeping) {
                        table.save_current(&regs, unsafe { read_cr3() });
                        unsafe { switch_to(frame, s) };
                    }
                }
                return;
            }
            UnlockOutcome::NotOwner => { io::raw_str("[pic] UNLOCK refused: not owner\n"); return; }
            UnlockOutcome::BadLock => { io::raw_str("[pic] UNLOCK bad lock id\n"); return; }
        }
    }

    io::raw_str("[pic] unexpected trap rax="); io::raw_u64(rax);
    io::raw_byte(b'\n');
}

pub fn run() -> ! {
    io::raw_str("[pic] building 2 spaces (L=Background/A, M=Utility/B->A, H=Interactive virtual)\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[pic] space build failed\n");
        halt();
    }
    extern "C" {
        fn user_pic_l(); fn user_pic_l_end();
        fn user_pic_m(); fn user_pic_m_end();
    }
    unsafe {
        let l = user_pic_l as *const u8;
        let le = user_pic_l_end as *const u8;
        core::ptr::copy_nonoverlapping(l, crate::spaces::code_frame(0) as *mut u8,
                                       le.offset_from(l) as usize);
        let m = user_pic_m as *const u8;
        let me = user_pic_m_end as *const u8;
        core::ptr::copy_nonoverlapping(m, crate::spaces::code_frame(1) as *mut u8,
                                       me.offset_from(m) as usize);
    }

    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let seeds = [L_SEED, M_SEED];
    let classes = [pic_core::CLASS_BACKGROUND, pic_core::CLASS_UTILITY];
    for (i, pid) in [L, M].iter().enumerate() {
        let ok = table.install_with_class(
            *pid as u32, unsafe { crate::spaces::cr3(i) },
            crate::spaces::USER_VBASE,
            crate::gdt_core::USER_CS, 0x202,
            crate::spaces::USER_STACK_TOP, crate::gdt_core::USER_SS,
            seeds[i], classes[i],
        );
        if !ok { io::raw_str("[pic] install failed\n"); halt(); }
    }
    let pic = unsafe { &mut *core::ptr::addr_of_mut!(PIC) };
    pic.install(L, classes[0]);
    pic.install(M, classes[1]);
    pic.install(H, pic_core::CLASS_INTERACTIVE);
    unsafe { sync_effective() };

    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_user_timer();
        crate::idt::install_exit_gate();
        crate::tss::init();
    }
    io::raw_str("[pic] entering L; chain H->M->L forms at the first waits\n");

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
