// SPDX-License-Identifier: GPL-3.0-only
//! # Interrupt descriptor table
//!
//! Malus owns its IDT from scratch: 256 interrupt gates, all DPL 0, all on
//! the kernel stack.  The timer vector is the only one armed at boot; a
//! generic fault gate catches everything else so a bug is visible instead
//! of becoming a silent triple fault.

use core::arch::asm;

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist_flags: u16, // low 3 bits IST; high byte = type/S/DPL/P
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl Gate {
    const EMPTY: Self = Self {
        offset_low: 0,
        selector: 0,
        ist_flags: 0,
        offset_mid: 0,
        offset_high: 0,
        zero: 0,
    };

    /// 0x8E = present, interrupt gate, DPL 0, system segment (long mode).
    fn new(offset: u64) -> Self {
        Self {
            offset_low: offset as u16,
            selector: 0x08,
            ist_flags: 0x8E00,
            offset_mid: (offset >> 16) as u16,
            offset_high: (offset >> 32) as u32,
            zero: 0,
        }
    }

    /// 0xEE = present, interrupt gate, DPL 3 — callable from ring 3 via
    /// `int $0x80`.  Same gate as `new` but with DPL raised so CPL 3 is
    /// allowed to trigger it (a DPL 0 gate would raise #GP from user mode).
    #[cfg(any(feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
    fn user(offset: u64) -> Self {
        Self { ist_flags: 0xEE00, ..Self::new(offset) }
    }
}

pub const TIMER_VECTOR: u8 = 0x20;

static mut IDT: [Gate; 256] = [Gate::EMPTY; 256];

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u64,
}

unsafe extern "C" {
    fn timer_entry();
    #[cfg(feature = "vbe_desktop")]
    fn desktop_timer_entry();
    fn fault_entry();
    #[cfg(any(feature = "preempt_demo", feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
    fn user_timer_entry();
    #[cfg(any(feature = "pf_demo", feature = "user_pf_demo", feature = "cow_demo", feature = "fork_demo"))]
    fn pf_entry();
}

/// Repoint the timer vector at the ring-3-capable stub.  The default
/// `timer_entry` restores with `ret` (correct for ring-0 actors, whose frame
/// has no SS/RSP); a timer taken from CPL 3 must return via `iretq`, which
/// `user_timer_entry` does.  Called after `init()` by the preempt demo.
#[cfg(any(feature = "preempt_demo", feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
pub unsafe fn install_user_timer() {
    IDT[TIMER_VECTOR as usize] = Gate::new(user_timer_entry as usize as u64);
}

/// Point the timer vector at the desktop heartbeat stub.  Unlike the
/// scheduler timer, this one does no context switch — the VBE desktop runs
/// on the boot stack with no Runtime installed.  Called by `desktop::run()`
/// after `pic::init()` and before `sti`.
#[cfg(feature = "vbe_desktop")]
pub unsafe fn install_desktop_timer() {
    IDT[TIMER_VECTOR as usize] = Gate::new(desktop_timer_entry as usize as u64);
}

/// Install the ring-3 voluntary-exit gate at vector 0x80 with DPL 3, so a
/// user process may `int $0x80` to hand itself to the kernel reaper.
#[cfg(any(feature = "lifecycle_demo", feature = "wait_demo", feature = "nice_demo", feature = "pi_demo", feature = "pic_demo"))]
pub unsafe fn install_exit_gate() {
    extern "C" { fn user_exit_entry(); }
    IDT[0x80] = Gate::user(user_exit_entry as usize as u64);
}

/// Install a device IRQ gate.  The vector must be in the shim's range; the
/// per-vector stub pushes the number before entering the shared entry, which
/// lets one Rust dispatcher serve all device sources.
pub unsafe fn install_irq_gate(vector: u32) {
    const NAMES: [unsafe extern "C" fn(); 16] = [
        irq_stub_30, irq_stub_31, irq_stub_32, irq_stub_33,
        irq_stub_34, irq_stub_35, irq_stub_36, irq_stub_37,
        irq_stub_38, irq_stub_39, irq_stub_3a, irq_stub_3b,
        irq_stub_3c, irq_stub_3d, irq_stub_3e, irq_stub_3f,
    ];
    if vector < 0x30 || vector > 0x3f {
        return;
    }
    IDT[vector as usize] = Gate::new(NAMES[(vector - 0x30) as usize] as usize as u64);
}

unsafe extern "C" {
    fn irq_stub_30(); fn irq_stub_31(); fn irq_stub_32(); fn irq_stub_33();
    fn irq_stub_34(); fn irq_stub_35(); fn irq_stub_36(); fn irq_stub_37();
    fn irq_stub_38(); fn irq_stub_39(); fn irq_stub_3a(); fn irq_stub_3b();
    fn irq_stub_3c(); fn irq_stub_3d(); fn irq_stub_3e(); fn irq_stub_3f();
}

pub unsafe fn init() {
    // Fault gates first: a bad access after we enable interrupts should be
    // reported, not swallowed by a missing descriptor.
    for vector in [0x06u8, 0x0D, 0xFF] {
        IDT[vector as usize] = Gate::new(fault_entry as usize as u64);
    }
    // #PF gets a repair-and-retry gate when the demand-paging feature is on;
    // otherwise it falls back to the diagnostic-only generic fault gate.
    #[cfg(any(feature = "pf_demo", feature = "user_pf_demo", feature = "cow_demo", feature = "fork_demo"))]
    {
        IDT[0x0E] = Gate::new(pf_entry as usize as u64);
    }
    #[cfg(not(any(feature = "pf_demo", feature = "user_pf_demo", feature = "cow_demo", feature = "fork_demo")))]
    {
        IDT[0x0E] = Gate::new(fault_entry as usize as u64);
    }
    IDT[TIMER_VECTOR as usize] = Gate::new(timer_entry as usize as u64);

    let pointer = Pointer {
        limit: (core::mem::size_of_val(&IDT) - 1) as u16,
        base: core::ptr::addr_of!(IDT) as u64,
    };
    asm!("lidt [{}]", in(reg) &pointer, options(nostack, preserves_flags));
}
