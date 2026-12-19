// SPDX-License-Identifier: GPL-3.0-only
//! # Kernel clock — RTC wall time + PIT monotonic ticks
//!
//! Wires `clock_core`'s pure arithmetic to real hardware:
//!
//! * `ticks()` — monotonic PIT tick counter, bumped by the desktop timer
//!   interrupt (or polled PIT latch when interrupts are off).
//! * `wall_time()` — one-shot CMOS/RTC read decoded via `clock_core`.
//!
//! No scheduler dependency: the desktop timer stub calls `tick()` from
//! ring 0 with interrupts disabled, so the counter is an `AtomicU64` and
//! EOI is handled by the stub, not here.

use core::sync::atomic::{AtomicU64, Ordering};
use crate::clock_core::{self, WallTime};

static TICKS: AtomicU64 = AtomicU64::new(0);

/// CMOS/RTC stores UTC.  The desktop shows local civil time; Malus ships
/// configured for China Standard Time (UTC+8), the builder's locale.  Change
/// this one constant to rezone the whole system.
pub const LOCAL_UTC_OFFSET_HOURS: i8 = 8;

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    core::arch::asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack));
    v
}

/// Advance the monotonic counter by one PIT tick.  Called from the timer
/// interrupt stub; safe with interrupts disabled.
#[inline(always)]
pub fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Current monotonic tick count since boot.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Interrupt-hook entry for the desktop heartbeat stub.  Bumps the jiffy
/// counter and acknowledges IRQ0.  Called from `desktop_timer_entry` with
/// interrupts disabled on the boot stack; never switches context.
#[unsafe(no_mangle)]
pub extern "C" fn desktop_timer_tick() {
    tick();
    unsafe { crate::pic::acknowledge() };
}

/// Whole seconds since boot.
pub fn uptime_secs() -> u64 {
    clock_core::jiffies_to_seconds(ticks()).0
}

/// Read one CMOS register.  Bit 7 of the index port gates NMI; we keep it
/// set (disable NMI) during the access and restore the previous state.
unsafe fn cmos_read(reg: u8) -> u8 {
    // 0x70 bit 7 = NMI disable.  Preserve it across the index write.
    let saved = inb(CMOS_INDEX) & 0x80;
    outb(CMOS_INDEX, (reg & 0x7F) | saved);
    let v = inb(CMOS_DATA);
    outb(CMOS_INDEX, saved);
    v
}

/// Read the wall clock from CMOS/RTC once and decode it.  RTC registers:
/// 0x00 sec, 0x02 min, 0x04 hour, 0x07 day, 0x08 month, 0x09 year,
/// 0x32 century.  Values are BCD by default (register B bit 2 clear).
pub fn wall_time() -> WallTime {
    let sec = unsafe { cmos_read(0x00) };
    let min = unsafe { cmos_read(0x02) };
    let hour = unsafe { cmos_read(0x04) };
    let day = unsafe { cmos_read(0x07) };
    let month = unsafe { cmos_read(0x08) };
    let year = unsafe { cmos_read(0x09) };
    let century = unsafe { cmos_read(0x32) };
    let utc = clock_core::decode_rtc(sec, min, hour, day, month, year, century);
    utc.utc_plus(LOCAL_UTC_OFFSET_HOURS)
}

/// Format the wall clock as `HH:MM` into `out`, returning length written.
pub fn clock_face(out: &mut [u8]) -> usize {
    wall_time().format_clock(out)
}

/// Format monotonic uptime as `H:MM:SS` into `out`, returning length written.
pub fn uptime_face(out: &mut [u8]) -> usize {
    clock_core::format_uptime(ticks(), out)
}
