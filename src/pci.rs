// SPDX-License-Identifier: GPL-3.0-only
//! # PCI configuration space — scan logic plus x86_64 I/O access
//!
//! Configuration-space access is behind the `Config` trait so the scan
//! algorithm can be tested on any host with a canned bus, while the real
//! driver uses port I/O (`0xCF8`/`0xCFC`) on x86_64.  Nothing here knows
//! about virtio: this is a plain bus enumerator.

pub const VENDOR_VIRTIO: u16 = 0x1AF4;
pub const DEVICE_VIRTIO_BLK: u16 = 0x1001;
pub const DEVICE_VIRTIO_BLK_MODERN: u16 = 0x1042;
pub const CLASS_MASS_STORAGE: u8 = 0x01;
pub const SUBCLASS_SCSI: u8 = 0x00;

/// Minimum interface a configuration-space source must provide.
pub trait Config {
    fn read_u32(&self, bus: u8, slot: u8, func: u8, offset: u8) -> u32;
    fn write_u32(&self, bus: u8, slot: u8, func: u8, offset: u8, value: u32);
}

/// A discovered PCI function with the fields a bus driver needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device {
    pub bus: u8,
    pub slot: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub command: u16,
    pub bars: [u32; 6],
}

impl Device {
    pub fn is_virtio_blk(&self) -> bool {
        self.vendor == VENDOR_VIRTIO
            && (self.device == DEVICE_VIRTIO_BLK || self.device == DEVICE_VIRTIO_BLK_MODERN)
    }

    /// BAR0 base address, masking the type bits.  Legacy virtio puts its
    /// register block here; an I/O BAR has bit 0 set.
    pub fn bar0_addr(&self) -> u32 {
        self.bars[0] & !0xF
    }

    pub fn bar0_is_io(&self) -> bool {
        self.bars[0] & 1 != 0
    }
}

/// Read the standard header fields of one function.  A vendor of 0xFFFF
/// means "no device".
pub fn read_device<C: Config>(cfg: &C, bus: u8, slot: u8, func: u8) -> Option<Device> {
    let id = cfg.read_u32(bus, slot, func, 0x00);
    let vendor = (id & 0xFFFF) as u16;
    if vendor == 0xFFFF || vendor == 0 {
        return None;
    }
    let device = (id >> 16) as u16;
    let cc = cfg.read_u32(bus, slot, func, 0x08);
    let command = (cfg.read_u32(bus, slot, func, 0x04) & 0xFFFF) as u16;
    let mut bars = [0u32; 6];
    for (i, bar) in bars.iter_mut().enumerate() {
        *bar = cfg.read_u32(bus, slot, func, 0x10 + (i as u8) * 4);
    }
    Some(Device {
        bus, slot, func, vendor, device,
        class: (cc >> 24) as u8,
        subclass: (cc >> 16) as u8,
        prog_if: (cc >> 8) as u8,
        command, bars,
    })
}

/// Scan bus 0, all 32 slots, all 8 functions.  Returns every discovered
/// function.  The count is bounded by topology (256), so a fixed-capacity
/// result would also work; a caller-provided sink keeps it allocation-free.
pub fn scan<C: Config, F: FnMut(Device)>(cfg: &C, mut found: F) -> usize {
    let mut n = 0usize;
    for slot in 0u8..32 {
        for func in 0u8..8 {
            if let Some(dev) = read_device(cfg, 0, slot, func) {
                n += 1;
                found(dev);
                // A single-function device answers only for func 0.
                if func == 0 && dev.bars[0] & 0xFFFF_FFFE == 0x0000_0000
                    && dev.device == 0x0000
                {
                    break;
                }
            } else if func == 0 {
                // No function 0 means no further functions on this slot.
                break;
            }
        }
    }
    n
}

/// Find the first virtio block device on bus 0.
pub fn find_virtio_blk<C: Config>(cfg: &C) -> Option<Device> {
    for slot in 0u8..32 {
        for func in 0u8..8 {
            if let Some(dev) = read_device(cfg, 0, slot, func) {
                if dev.is_virtio_blk() {
                    return Some(dev);
                }
            } else if func == 0 {
                break;
            }
        }
    }
    None
}

/// Enable I/O and bus-mastering in the command register.
pub fn enable_bus_master<C: Config>(cfg: &C, dev: &Device) {
    let cmd = (dev.command | 0x0007) as u32;
    cfg.write_u32(dev.bus, dev.slot, dev.func, 0x04, cmd);
}

/// Real configuration-space access through the x86 I/O ports.
#[cfg(target_arch = "x86_64")]
pub struct PortConfig;

#[cfg(target_arch = "x86_64")]
impl PortConfig {
    const ADDR: u16 = 0xCF8;
    const DATA: u16 = 0xCFC;

    #[inline(always)]
    unsafe fn outl(port: u16, value: u32) {
        core::arch::asm!("out dx, eax", in("dx") port, in("eax") value,
                         options(nomem, nostack, preserves_flags));
    }

    #[inline(always)]
    unsafe fn inl(port: u16) -> u32 {
        let v: u32;
        core::arch::asm!("in eax, dx", out("eax") v, in("dx") port,
                         options(nomem, nostack, preserves_flags));
        v
    }

    #[inline]
    fn address(bus: u8, slot: u8, func: u8, offset: u8) -> u32 {
        0x8000_0000
            | ((bus as u32) << 16)
            | ((slot as u32) << 11)
            | ((func as u32) << 8)
            | (offset as u32 & 0xFC)
    }
}

#[cfg(target_arch = "x86_64")]
impl Config for PortConfig {
    fn read_u32(&self, bus: u8, slot: u8, func: u8, offset: u8) -> u32 {
        unsafe {
            Self::outl(Self::ADDR, Self::address(bus, slot, func, offset));
            Self::inl(Self::DATA + (offset & 3) as u16)
        }
    }

    fn write_u32(&self, bus: u8, slot: u8, func: u8, offset: u8, value: u32) {
        unsafe {
            Self::outl(Self::ADDR, Self::address(bus, slot, func, offset));
            Self::outl(Self::DATA + (offset & 3) as u16, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    /// Canned configuration bus: slot 3 holds a virtio-blk, slot 1 a host
    /// bridge.  Reads of an unimplemented slot return 0xFFFF vendor.
    struct FakeBus {
        writes: RefCell<Vec<(u8, u8, u8, u8, u32)>>,
    }

    impl FakeBus {
        fn new() -> Self {
            Self { writes: RefCell::new(Vec::new()) }
        }
    }

    impl Config for FakeBus {
        fn read_u32(&self, bus: u8, slot: u8, func: u8, offset: u8) -> u32 {
            if bus != 0 || func != 0 {
                return 0xFFFF_FFFF;
            }
            match (slot, offset) {
                (1, 0x00) => 0x7100_8086,             // vendor 0x8086 (low), dev 0x7100 (high)
                (1, 0x08) => 0x0604_0000,             // PCI bridge
                (1, 0x10) => 0x0000_0000,
                (3, 0x00) => (DEVICE_VIRTIO_BLK as u32) << 16 | VENDOR_VIRTIO as u32,
                (3, 0x04) => 0x0000_0007,
                (3, 0x08) => (CLASS_MASS_STORAGE as u32) << 24
                           | (SUBCLASS_SCSI as u32) << 16,
                (3, 0x10) => 0xC000_0001,             // I/O BAR at 0xC0000000
                _ => 0xFFFF_FFFF,
            }
        }

        fn write_u32(&self, bus: u8, slot: u8, func: u8, offset: u8, value: u32) {
            self.writes.borrow_mut().push((bus, slot, func, offset, value));
        }
    }

    #[test]
    fn find_skips_empty_slots() {
        let bus = FakeBus::new();
        let dev = find_virtio_blk(&bus).unwrap();
        assert_eq!((dev.bus, dev.slot, dev.func), (0, 3, 0));
        assert!(dev.is_virtio_blk());
    }

    #[test]
    fn decodes_class_and_bar() {
        let bus = FakeBus::new();
        let dev = find_virtio_blk(&bus).unwrap();
        assert_eq!(dev.class, CLASS_MASS_STORAGE);
        assert_eq!(dev.subclass, SUBCLASS_SCSI);
        assert!(dev.bar0_is_io());
        assert_eq!(dev.bar0_addr(), 0xC000_0000);
    }

    #[test]
    fn scan_reports_both_devices() {
        let bus = FakeBus::new();
        let mut devs = Vec::new();
        let n = scan(&bus, |d| devs.push(d));
        assert_eq!(n, 2);
        assert_eq!(devs[0].vendor, 0x8086);
        assert_eq!(devs[1].vendor, VENDOR_VIRTIO);
    }

    #[test]
    fn bus_master_enable_writes_command() {
        let bus = FakeBus::new();
        let dev = find_virtio_blk(&bus).unwrap();
        enable_bus_master(&bus, &dev);
        let writes = bus.writes.borrow();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0], (0, 3, 0, 0x04, 0x0007));
    }

    #[test]
    fn no_device_is_none() {
        struct Empty;
        impl Config for Empty {
            fn read_u32(&self, _: u8, _: u8, _: u8, _: u8) -> u32 { 0xFFFF_FFFF }
            fn write_u32(&self, _: u8, _: u8, _: u8, _: u8, _: u32) {}
        }
        assert!(find_virtio_blk(&Empty).is_none());
    }
}
