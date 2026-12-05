// SPDX-License-Identifier: GPL-3.0-only
//! # 8259 interrupt controller
//!
//! At power-on IRQ0 lands on vector 0x08, which collides with the double
//! fault gate.  We remap the master to 0x20..0x27 (so PIT channel 0 becomes
//! our timer vector) and the slave to 0x28..0x2f, then mask everything
//! except IRQ0.  One source means no spurious nesting during the boot check.

const MASTER_CMD: u16 = 0x20;
const MASTER_DATA: u16 = 0x21;
const SLAVE_CMD: u16 = 0xA0;
const SLAVE_DATA: u16 = 0xA1;

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

#[inline(always)]
unsafe fn io_wait() {
    outb(0x80, 0);
}

pub unsafe fn init() {
    outb(MASTER_CMD, 0x11); io_wait();
    outb(SLAVE_CMD, 0x11); io_wait();
    outb(MASTER_DATA, 0x20); io_wait(); // master base = 0x20
    outb(SLAVE_DATA, 0x28); io_wait();  // slave base = 0x28
    outb(MASTER_DATA, 0x04); io_wait(); // slave on IRQ2
    outb(SLAVE_DATA, 0x02); io_wait();  // cascade identity
    outb(MASTER_DATA, 0x01); io_wait();
    outb(SLAVE_DATA, 0x01); io_wait();
    outb(MASTER_DATA, 0xFE); io_wait(); // unmask IRQ0 only
    outb(SLAVE_DATA, 0xFF); io_wait();
}

#[inline(always)]
pub unsafe fn acknowledge() {
    outb(MASTER_CMD, 0x20);
}
