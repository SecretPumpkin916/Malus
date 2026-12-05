// SPDX-License-Identifier: GPL-3.0-only
//! # 8254 PIT — the fallback periodic source
//!
//! The Local APIC counter advances but this firmware configuration never
//! delivers its vector under emulation.  The 8254 channel 0 is wired to the
//! interrupt controller on every PC-compatible machine and its interrupt is
//! delivered reliably.  One source, one vector: the arbiter counts ticks, so
//! the exact frequency does not matter.

const CHANNEL0: u16 = 0x40;
const CONTROL: u16 = 0x43;

const DIVIDER: u16 = 1193; // ≈100 Hz against the 1.193182 MHz reference

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

/// Program channel 0: rate generator, low byte then high byte.
pub unsafe fn start() {
    outb(CONTROL, 0x36); // ch0, lo/hi, mode 3, binary
    outb(CHANNEL0, DIVIDER as u8);
    outb(CHANNEL0, (DIVIDER >> 8) as u8);
}
