// SPDX-License-Identifier: GPL-3.0-only
//! # virtio-blk driver — legacy PCI, split virtqueue
//!
//! One queue, synchronous requests, no interrupts: the driver publishes a
//! three-descriptor chain (request header, data buffer, status byte), rings
//! the notify register, then polls the used ring.  That is enough to prove
//! real disk I/O without touching the interrupt or scheduler paths.
//!
//! Hardware register access is behind `Regs` so the initialisation state
//! machine and request layout can be tested on the host with a fake device.
//! The kernel uses `IoRegs` over the PCI BAR0 I/O ports.

use crate::block::SECTOR;
use crate::virtqueue::{Desc, Error as VqError,
                       VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE};

// Legacy virtio PCI register offsets (BAR0).
pub const REG_DEVICE_FEATURES: u16 = 0x00;
pub const REG_DRIVER_FEATURES: u16 = 0x04;
pub const REG_QUEUE_PFN: u16 = 0x08;
pub const REG_QUEUE_SIZE: u16 = 0x0C;
pub const REG_QUEUE_SELECT: u16 = 0x0E;
pub const REG_QUEUE_NOTIFY: u16 = 0x10;
pub const REG_DEVICE_STATUS: u16 = 0x12;
pub const REG_ISR_STATUS: u16 = 0x13;
pub const REG_CONFIG_BASE: u16 = 0x14;

// Device status bits.
pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FEATURES_OK: u8 = 8;
pub const STATUS_FAILED: u8 = 0x80;

// Virtio feature bits we understand (0 = none required for basic I/O).
pub const FEATURE_ANY: u32 = 0;

// virtio-blk request types.
pub const BLK_REQ_READ: u32 = 0;
pub const BLK_REQ_WRITE: u32 = 1;
pub const BLK_REQ_HEADER_LEN: usize = 16;
pub const BLK_STATUS_LEN: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotFound,
    Init(VqError),
    Timeout,
    Io,
    BadStatus(u8),
}

impl From<VqError> for Error {
    fn from(e: VqError) -> Self { Error::Init(e) }
}

/// Register access abstraction: eight/16/32-bit reads and writes at a
/// BAR-relative offset, plus a 64-bit config-space read.
pub trait Regs {
    fn read32(&self, off: u16) -> u32;
    fn write32(&self, off: u16, value: u32);
    fn read16(&self, off: u16) -> u16;
    fn write16(&self, off: u16, value: u16);
    fn read8(&self, off: u16) -> u8;
    fn write8(&self, off: u16, value: u8);
}

/// Encode a virtio-blk request header: type(u32), reserved(u32), sector(u64).
pub fn request_header(req_type: u32, sector: u64) -> [u8; BLK_REQ_HEADER_LEN] {
    let mut h = [0u8; BLK_REQ_HEADER_LEN];
    h[0..4].copy_from_slice(&req_type.to_le_bytes());
    h[8..16].copy_from_slice(&sector.to_le_bytes());
    h
}

/// Build the three descriptor chain for one request.  The data buffer is
/// device-readable on write, device-writable on read (virtio convention).
pub fn request_chain(
    head: u16,
    header_addr: u64,
    data_addr: u64,
    status_addr: u64,
    is_read: bool,
) -> [Desc; 3] {
    let data_flags = if is_read { VIRTQ_DESC_F_WRITE } else { 0 };
    [
        Desc::new(header_addr, BLK_REQ_HEADER_LEN as u32, VIRTQ_DESC_F_NEXT, head + 1),
        Desc::new(data_addr, SECTOR as u32, VIRTQ_DESC_F_NEXT | data_flags, head + 2),
        Desc::new(status_addr, BLK_STATUS_LEN as u32, VIRTQ_DESC_F_WRITE, 0),
    ]
}

/// The number of descriptors each request consumes.
pub const DESCS_PER_REQUEST: u16 = 3;

/// Capacity (in 512-byte sectors) from the legacy device config block.
pub fn decode_capacity(b: &[u8; 8]) -> u64 {
    u64::from_le_bytes(*b)
}

/// Real I/O register block over PCI BAR0 I/O ports.
#[cfg(target_arch = "x86_64")]
pub struct IoRegs {
    pub base: u16,
}

#[cfg(target_arch = "x86_64")]
impl IoRegs {
    #[inline(always)]
    unsafe fn outb(port: u16, value: u8) {
        core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                         options(nomem, nostack, preserves_flags));
    }
    #[inline(always)]
    unsafe fn outw(port: u16, value: u16) {
        core::arch::asm!("out dx, ax", in("dx") port, in("ax") value,
                         options(nomem, nostack, preserves_flags));
    }
    #[inline(always)]
    unsafe fn outl(port: u16, value: u32) {
        core::arch::asm!("out dx, eax", in("dx") port, in("eax") value,
                         options(nomem, nostack, preserves_flags));
    }
    #[inline(always)]
    unsafe fn inb(port: u16) -> u8 {
        let v: u8;
        core::arch::asm!("in al, dx", out("al") v, in("dx") port,
                         options(nomem, nostack, preserves_flags));
        v
    }
    #[inline(always)]
    unsafe fn inw(port: u16) -> u16 {
        let v: u16;
        core::arch::asm!("in ax, dx", out("ax") v, in("dx") port,
                         options(nomem, nostack, preserves_flags));
        v
    }
    #[inline(always)]
    unsafe fn inl(port: u16) -> u32 {
        let v: u32;
        core::arch::asm!("in eax, dx", out("eax") v, in("dx") port,
                         options(nomem, nostack, preserves_flags));
        v
    }
}

#[cfg(target_arch = "x86_64")]
impl Regs for IoRegs {
    fn read32(&self, off: u16) -> u32 { unsafe { Self::inl(self.base + off) } }
    fn write32(&self, off: u16, value: u32) { unsafe { Self::outl(self.base + off, value) } }
    fn read16(&self, off: u16) -> u16 { unsafe { Self::inw(self.base + off) } }
    fn write16(&self, off: u16, value: u16) { unsafe { Self::outw(self.base + off, value) } }
    fn read8(&self, off: u16) -> u8 { unsafe { Self::inb(self.base + off) } }
    fn write8(&self, off: u16, value: u8) { unsafe { Self::outb(self.base + off, value) } }
}

/// Initialise the device through a register block.  Returns the queue size
/// reported by the device.  Pure over `R`, so host tests can verify the
/// exact status sequence.
pub fn init_device<R: Regs>(regs: &R, queue_pfn: u32) -> Result<usize, Error> {
    let _offered = regs.read32(REG_DEVICE_FEATURES);
    regs.write32(REG_DRIVER_FEATURES, FEATURE_ANY);
    regs.write8(REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE);
    regs.write8(REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    // virtio 1.0: FEATURES_OK after feature negotiation.  Legacy devices
    // ignore the bit; writing it is harmless.
    regs.write8(REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
    let status = regs.read8(REG_DEVICE_STATUS);
    if status & STATUS_FAILED != 0 {
        return Err(Error::Io);
    }
    regs.write16(REG_QUEUE_SELECT, 0);
    let qsize = regs.read16(REG_QUEUE_SIZE) as usize;
    if qsize == 0 {
        return Err(Error::Io);
    }
    regs.write32(REG_QUEUE_PFN, queue_pfn);
    regs.write8(REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK);
    Ok(qsize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    #[derive(Default)]
    struct FakeRegs {
        regs: RefCell<[u32; 16]>,
        log: RefCell<Vec<(u16, u32, u8)>>, // offset, value, width
    }

    impl FakeRegs {
        fn with_queue_size(n: u16) -> Self {
            let f = Self::default();
            f.regs.borrow_mut()[REG_QUEUE_SIZE as usize / 4] = n as u32;
            f
        }
    }

    impl Regs for FakeRegs {
        fn read32(&self, off: u16) -> u32 { self.regs.borrow()[(off / 4) as usize] }
        fn write32(&self, off: u16, value: u32) {
            self.regs.borrow_mut()[(off / 4) as usize] = value;
            self.log.borrow_mut().push((off, value, 4));
        }
        fn read16(&self, off: u16) -> u16 {
            if off == REG_QUEUE_SIZE { return self.read32(off) as u16; }
            self.read32(off & !1) as u16
        }
        fn write16(&self, off: u16, value: u16) {
            self.log.borrow_mut().push((off, value as u32, 2));
        }
        fn read8(&self, off: u16) -> u8 {
            if off == REG_DEVICE_STATUS { return self.read32(REG_DEVICE_STATUS & !3) as u8; }
            self.read32(off & !3) as u8
        }
        fn write8(&self, off: u16, value: u8) {
            self.log.borrow_mut().push((off, value as u32, 1));
            if off == REG_DEVICE_STATUS {
                let base = (REG_DEVICE_STATUS & !3) as usize / 4;
                self.regs.borrow_mut()[base] = value as u32;
            }
        }
    }

    #[test]
    fn header_layout() {
        let h = request_header(BLK_REQ_WRITE, 0x1122_3344_5566_7788);
        assert_eq!(&h[0..4], &1u32.to_le_bytes());
        assert_eq!(&h[8..16], &0x1122_3344_5566_7788u64.to_le_bytes());
    }

    #[test]
    fn read_chain_marks_data_writable() {
        let c = request_chain(0, 0x1000, 0x2000, 0x3000, true);
        assert_eq!(c[0].flags, VIRTQ_DESC_F_NEXT);
        assert_eq!(c[1].flags, VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE);
        assert_eq!(c[2].flags, VIRTQ_DESC_F_WRITE);
        assert_eq!(c[0].next, 1);
        assert_eq!(c[1].next, 2);
    }

    #[test]
    fn write_chain_marks_data_readable() {
        let c = request_chain(4, 0x1000, 0x2000, 0x3000, false);
        assert_eq!(c[1].flags, VIRTQ_DESC_F_NEXT);
        assert_eq!(c[0].next, 5);
        assert_eq!(c[1].next, 6);
    }

    #[test]
    fn capacity_decode() {
        assert_eq!(decode_capacity(&1234u64.to_le_bytes()), 1234);
    }

    #[test]
    fn init_writes_expected_status_sequence() {
        let regs = FakeRegs::with_queue_size(128);
        assert_eq!(init_device(&regs, 0x5_0000).unwrap(), 128);
        let log = regs.log.borrow();
        let statuses: Vec<(u16, u32)> = log.iter()
            .filter(|(off, _, w)| *off == REG_DEVICE_STATUS && *w == 1)
            .map(|(_, v, _)| (*v))
            .map(|v| (REG_DEVICE_STATUS, v))
            .collect();
        assert_eq!(statuses[0].1, STATUS_ACKNOWLEDGE as u32);
        assert_eq!(statuses[1].1, (STATUS_ACKNOWLEDGE | STATUS_DRIVER) as u32);
        assert_eq!(statuses.last().unwrap().1,
                   (STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK) as u32);
    }

    #[test]
    fn init_reports_queue_size() {
        let regs = FakeRegs::with_queue_size(64);
        assert_eq!(init_device(&regs, 0).unwrap(), 64);
    }

    #[test]
    fn init_rejects_zero_queue() {
        let regs = FakeRegs::with_queue_size(0);
        assert_eq!(init_device(&regs, 0), Err(Error::Io));
    }

}
