// SPDX-License-Identifier: GPL-3.0-only
//! # Local APIC timer (MMIO)
//!
//! One periodic source.  The arbiter counts ticks, not nanoseconds, so
//! correctness does not depend on the emulated bus frequency.

use core::ptr::{read_volatile, write_volatile};

const BASE: usize = 0xFEE0_0000;
const SVR: usize = 0xF0;
const EOI: usize = 0xB0;
const LVT_TIMER: usize = 0x320;
const DIVIDE: usize = 0x3E0;
const INIT_COUNT: usize = 0x380;
const CURRENT_COUNT: usize = 0x390;
const DIV16: u32 = 0x3;
const PERIODIC: u32 = 1 << 17;
const MASKED: u32 = 1 << 16;

#[inline(always)] unsafe fn read(o: usize) -> u32 { read_volatile((BASE + o) as *const u32) }
#[inline(always)] unsafe fn write(o: usize, v: u32) { write_volatile((BASE + o) as *mut u32, v) }

pub unsafe fn start(vector: u8, count: u32) {
    let svr = read(SVR);
    write(SVR, (svr | (1 << 8) | 0xFF) & !(1 << 4));
    write(DIVIDE, DIV16);
    write(LVT_TIMER, MASKED);
    write(INIT_COUNT, count);
    write(LVT_TIMER, PERIODIC | vector as u32);
}
#[inline(always)] pub unsafe fn acknowledge() { write(EOI, 0); }
pub unsafe fn remaining() -> u32 { read(CURRENT_COUNT) }
pub unsafe fn enabled() -> bool { (read(SVR) & (1 << 8)) != 0 }
