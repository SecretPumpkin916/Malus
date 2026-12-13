// SPDX-License-Identifier: GPL-3.0-only
//! # Ring-3 preemptive scheduling glue
//!
//! Wires the two halves that existed independently: `spaces.rs` gives each
//! process a real CR3 (fork's isolation), and the PIT timer gives real
//! preemption (`runtime.rs` only ever scheduled ring-0 number-crunchers).
//! Here two ring-3 spinners run on separate address spaces and the timer
//! genuinely switches between them via `iretq`.
//!
//! The proof is in the serial transcript.  Each spinner increments a private
//! `r12` seeded with a distinct high word.  On every switch the kernel prints
//! the outgoing process's saved `r12`.  If the full 160-byte frame really was
//! saved and restored per process, two interleaved, independently advancing
//! counter streams appear.  A shared or truncated frame would show one stream
//! jumping to the other's value — the test would fail visibly.
//!
//! Stack discipline: the CPU enters `user_timer_entry` on the ring-0 stack
//! (TSS.RSP0), pushing a five-word frame (SS/RSP/RFLAGS/CS/RIP); the stub
//! pushes 15 GPRs, giving sched_core's exact 20-word layout at `saved_rsp`.
//! `user_timer_dispatch` copies that image into the outgoing slot, round-
//! robins, copies the incoming image back onto the same stack, switches CR3,
//! and returns; the stub `pop`s + `iretq`s into the next process.  One CPU,
//! interrupts off in the gate: the switch is atomic without a lock.

use crate::io;
use crate::sched_core::{
    weight_of, FrameTable, R12, REGS,
};
#[cfg(any(feature = "qos_demo", feature = "slice_demo"))]
use crate::sched_core::{CLASS_BACKGROUND, CLASS_INTERACTIVE};
#[cfg(not(any(feature = "qos_demo", feature = "slice_demo")))]
use crate::sched_core::CLASS_STANDARD;

const PROCS: usize = 2;
const SPIN_SEED: [u64; PROCS] = [0x0000_1000_0000_0000, 0x0000_2000_0000_0000];

/// Service class per spinner.  `preempt_demo` keeps both at Standard (equal
/// weight → strict alternation, the original pure-preemption proof).
/// `qos_demo` gives process 0 Interactive and process 1 Background, so the
/// class contract shows up as a 16:1 CPU-share split on the serial line.
#[cfg(any(feature = "qos_demo", feature = "slice_demo"))]
const SPIN_CLASS: [u8; PROCS] = [CLASS_INTERACTIVE, CLASS_BACKGROUND];
#[cfg(not(any(feature = "qos_demo", feature = "slice_demo")))]
const SPIN_CLASS: [u8; PROCS] = [CLASS_STANDARD, CLASS_STANDARD];

static mut TABLE: FrameTable = FrameTable::new();
static mut TICKS: u64 = 0;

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

/// Kernel half of `user_timer_entry`.  `saved_rsp` points at a 20-word frame
/// on the ring-0 stack whose 15 GPRs were pushed by the stub and whose five
/// CPU words were pushed by the interrupt.  We cannot switch stacks here (the
/// stub returns on this one), so we copy the incoming frame back over the
/// outgoing image and let the stub restore it.
#[unsafe(no_mangle)]
pub extern "C" fn user_timer_dispatch(saved_rsp: u64) {
    let frame = unsafe { core::slice::from_raw_parts_mut(saved_rsp as *mut u64, REGS) };
    let mut regs = [0u64; REGS];
    regs.copy_from_slice(frame);
    let cr3 = unsafe { read_cr3() };

    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    let outgoing = table.current;
    let out_r12 = regs[R12];
    // Snapshot the outgoing slot's class before `tick` may re-key it.
    let out_class = table.slots[outgoing].class;
    let out_vruntime = table.slots[outgoing].vruntime;

    // slice_demo runs the timeslice path; every other variant keeps the
    // original per-tick path byte-for-byte.
    #[cfg(feature = "slice_demo")]
    let (incoming, in_cr3) = table.tick_slice(&regs, cr3);
    #[cfg(not(feature = "slice_demo"))]
    let (incoming, in_cr3) = table.tick(&regs, cr3);

    let current = table.current;
    let slices = [table.slots[0].slices, table.slots[1].slices];
    // Quantum actually consumed by the outgoing process.  tick_slice keeps
    // the outgoing `run` intact on hand-off, so this reads the finished slice.
    #[cfg(feature = "slice_demo")]
    let out_run = table.slots[outgoing].run;
    #[cfg(feature = "slice_demo")]
    let switches = table.switches;

    // Copy the incoming process's full frame back onto this stack so the stub
    // restores it verbatim, then move into its address space.
    frame.copy_from_slice(&incoming);
    if in_cr3 != cr3 {
        unsafe { write_cr3(in_cr3) };
    }
    unsafe { crate::pic::acknowledge() };

    let t = unsafe { &mut *core::ptr::addr_of_mut!(TICKS) };
    *t += 1;

    #[cfg(feature = "slice_demo")]
    {
        // Timeslice proof: the outgoing process ran `run` consecutive ticks
        // (16 for Interactive, 1 for Background), switches stay far below
        // ticks, yet cumulative shares still converge to ~16:1.
        io::raw_str("[slice] tick=");
        io::raw_u64(*t);
        io::raw_str(" from="); io::raw_u64(outgoing as u64);
        io::raw_str(" cls="); io::raw_u64(out_class as u64);
        io::raw_str(" quantum_run="); io::raw_u64(out_run);
        io::raw_str(" to="); io::raw_u64(current as u64);
        io::raw_str(" switches="); io::raw_u64(switches);
        io::raw_str(" shares=");
        io::raw_u64(slices[0]); io::raw_byte(b'/'); io::raw_u64(slices[1]);
        io::raw_str(" cr3="); io::raw_u64(in_cr3);
        io::raw_byte(b'\n');
    }
    #[cfg(all(feature = "qos_demo", not(feature = "slice_demo")))]
    {
        // Weighted share: the incoming process's class plus each process's
        // cumulative slice count.  Interactive should pull ~16x Background.
        io::raw_str("[qos] tick=");
        io::raw_u64(*t);
        io::raw_str(" from="); io::raw_u64(outgoing as u64);
        io::raw_str(" cls="); io::raw_u64(out_class as u64);
        io::raw_str(" w="); io::raw_u64(weight_of(out_class));
        io::raw_str(" vr="); io::raw_u64(out_vruntime);
        io::raw_str(" to="); io::raw_u64(current as u64);
        io::raw_str(" shares=");
        io::raw_u64(slices[0]); io::raw_byte(b'/'); io::raw_u64(slices[1]);
        io::raw_str(" r12="); io::raw_u64(out_r12);
        io::raw_str(" cr3="); io::raw_u64(in_cr3);
        io::raw_byte(b'\n');
    }
    #[cfg(not(any(feature = "qos_demo", feature = "slice_demo")))]
    {
        // Original proof: two interleaved streams + alternating CR3s.
        io::raw_str("[preempt] tick=");
        io::raw_u64(*t);
        io::raw_str(" from="); io::raw_u64(outgoing as u64);
        io::raw_str(" to="); io::raw_u64(current as u64);
        io::raw_str(" r12="); io::raw_u64(out_r12);
        io::raw_str(" cr3="); io::raw_u64(in_cr3);
        io::raw_byte(b'\n');
    }
}

/// Build two isolated spaces, seed their ring-3 entry frames, arm the timer,
/// and iretq into process 0.  Never returns.
pub fn run() -> ! {
    io::raw_str("[preempt] building two address spaces\n");
    if !unsafe { crate::spaces::build_all() } {
        io::raw_str("[preempt] space build failed\n");
        halt();
    }

    // Copy the identical spinner into each space's code frame.  Same bytes,
    // different physical frames and CR3s — the register seed is what tells
    // them apart, which is exactly the isolation under test.
    extern "C" {
        fn user_spin();
        fn user_spin_end();
    }
    unsafe {
        let src = user_spin as *const u8;
        let end = user_spin_end as *const u8;
        let len = end.offset_from(src) as usize;
        for i in 0..PROCS {
            let dst = crate::spaces::code_frame(i) as *mut u8;
            core::ptr::copy_nonoverlapping(src, dst, len);
        }
    }

    // Seed one process per slot.  rip = USER_VBASE where the spinner was
    // copied; rsp = top of that space's mapped stack page.  rflags = 0x202 so
    // iretq enters ring 3 with IF=1 and the timer can preempt immediately.
    let table = unsafe { &mut *core::ptr::addr_of_mut!(TABLE) };
    for i in 0..PROCS {
        let ok = table.install_with_class(
            i as u32,
            unsafe { crate::spaces::cr3(i) },
            crate::spaces::USER_VBASE,
            crate::gdt_core::USER_CS,   // RPL3 baked in; enter_iretq has no |3 wrapper
            0x202,
            crate::spaces::USER_STACK_TOP,
            crate::gdt_core::USER_SS,
            SPIN_SEED[i],
            SPIN_CLASS[i],
        );
        if !ok {
            io::raw_str("[preempt] table install failed\n");
            halt();
        }
    }
    #[cfg(feature = "slice_demo")]
    {
        io::raw_str("[slice] process0=Interactive(quantum=16) process1=Background(quantum=1)\n");
        io::raw_str("[slice] expect: quantum_run 16/1, switches << ticks, share ~16:1\n");
    }
    #[cfg(all(feature = "qos_demo", not(feature = "slice_demo")))]
    {
        io::raw_str("[qos] process0=Interactive(w256) process1=Background(w16)\n");
        io::raw_str("[qos] expecting CPU share ~16:1, vruntime held equal\n");
    }
    #[cfg(not(any(feature = "qos_demo", feature = "slice_demo")))]
    io::raw_str("[preempt] 2 processes seeded, entering ring 3\n");

    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::idt::install_user_timer();
        crate::tss::init();
        crate::pit::start();
    }
    io::raw_str("[preempt] timer gate armed (iretq), PIT channel0 running\n");

    // First entry: load process 0's CR3 and iretq with its saved frame.  The
    // frame already has IF=1, so no `sti` is needed (and none is safe here).
    let frame = table.slots[0].regs;
    unsafe {
        write_cr3(crate::spaces::cr3(0));
        extern "C" { fn enter_iretq(frame: *const u64); }
        enter_iretq(frame.as_ptr());
    }
    unreachable!()
}

fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}
