// SPDX-License-Identifier: GPL-3.0-only
//! # Externally-authored device source
//!
//! This file deliberately speaks only the published kernel programming
//! interface: `kmalloc`/`kfree`, `printk`, `request_irq`/`free_irq`,
//! `ioremap`/`readl`/`writel`, `readb`/`writeb`.  It contains no reference
//! to this kernel's internal vocabulary (no arbiter, no gate, no registry,
//! no actor).  A source written against the conventional device-driver API
//! therefore drops in here unchanged — only the header path changes.
//!
//! The device is a tiny MMIO register block used to prove the surface works
//! end to end: probe maps it, identifies it, claims an IRQ, allocates a ring,
//! writes configuration, accepts a delivery, then tears everything down.

use crate::kpi;

pub const MMIO_BASE: u64 = 0x0004_0000;
pub const MMIO_SIZE: u64 = 0x100;
pub const IRQ_VECTOR: u32 = kpi::IRQ_BASE + 3;

const REG_ID: usize = 0x00;
const REG_COMMAND: usize = 0x04;
const REG_STATUS: usize = 0x08;
const REG_RING: usize = 0x10;
const EXPECTED_ID: u32 = 0x4D41_4C55; // "MALU"

pub struct Device {
    mmio: usize,
    ring: *mut u8,
    ring_size: usize,
    irq: u32,
    deliveries: u32,
}

impl Device {
    /// Probe returns `None` when the register block does not identify as the
    /// expected hardware.  Nothing is allocated or registered before that
    /// check succeeds.
    pub fn probe() -> Option<Self> {
        let mmio = kpi::ioremap(MMIO_BASE, MMIO_SIZE)?;
        if kpi::readl(mmio + REG_ID) != EXPECTED_ID {
            kpi::printk(kpi::KERN_ERR, "probe: id mismatch");
            return None;
        }
        kpi::printk(kpi::KERN_INFO, "probe: device identified");

        let ring_size = 64usize;
        let ring = kpi::kzalloc(ring_size, kpi::GFP_KERNEL);
        if ring.is_null() {
            kpi::printk(kpi::KERN_ERR, "probe: ring allocation failed");
            return None;
        }

        if kpi::request_irq(IRQ_VECTOR, irq_handler, "sample-nic", 0) != 0 {
            kpi::kfree(ring, ring_size);
            kpi::printk(kpi::KERN_ERR, "probe: irq claim failed");
            return None;
        }

        kpi::writel(mmio + REG_RING, ring as u64 as u32);
        kpi::writel(mmio + REG_COMMAND, 0x1);
        Some(Self { mmio, ring, ring_size, irq: IRQ_VECTOR, deliveries: 0 })
    }

    pub fn status(&self) -> u32 {
        kpi::readl(self.mmio + REG_STATUS)
    }

    pub fn poke(&mut self) -> bool {
        kpi::writeb(self.ring as usize, 0xA5);
        kpi::raise_irq(self.irq)
    }

    pub fn delivery_count(&self) -> u32 {
        self.deliveries
    }

    pub fn teardown(self) {
        kpi::writel(self.mmio + REG_COMMAND, 0);
        kpi::free_irq(self.irq);
        kpi::kfree(self.ring, self.ring_size);
        kpi::iounmap(self.mmio);
        kpi::printk(kpi::KERN_INFO, "teardown: resources released");
    }
}

extern "C" fn irq_handler(vector: u32, _data: usize) {
    DELIVERIES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let v = vector;
    kpi::printk(kpi::KERN_INFO, if v == IRQ_VECTOR { "irq: handled" } else { "irq: stray" });
}

static DELIVERIES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn handler_calls() -> u32 {
    DELIVERIES.load(core::sync::atomic::Ordering::Relaxed)
}
