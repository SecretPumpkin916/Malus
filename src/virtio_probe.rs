// SPDX-License-Identifier: GPL-3.0-only
//! # virtio-blk boot probe — real disk I/O from the kernel
//!
//! Discovers a virtio-blk device on PCI, initialises its legacy register
//! block, and performs one write + read round-trip through the split
//! virtqueue.  All buffers live in one static 4 KiB page: legacy virtio
//! takes a guest page-frame number, and the kernel's identity map makes
//! virtual addresses equal physical ones below 1 GiB.
//!
//! This is deliberately synchronous (poll the used ring).  Interrupts and
//! scheduler integration are separate steps; the point here is to prove
//! the hardware path end to end.

use crate::block::SECTOR;
use crate::pci::{self, PortConfig};
use crate::println;
use crate::virtqueue::{self, Queue};
use crate::virtio_blk::{self as vb, Regs};

/// Magic payload written and read back, short enough to print.
const PAYLOAD: &[u8] = b"MALUS-VIRTIO-BLK-OK";
const TEST_LBA: u64 = 42;

/// The single 4 KiB DMA page: descriptor table, avail/used rings and the
/// three request buffers.  `repr(align(4096))` is what makes the PFN valid.
#[repr(C, align(4096))]
struct DmaPage {
    /// Virtqueue rings.  QEMU reports 256 descriptors, whose table +
    /// avail + used need ~10 KiB; legacy virtio only requires the PFN
    /// (first page) to be aligned, the rest may span following pages.
    rings: [u8; 16384],
    header: [u8; vb::BLK_REQ_HEADER_LEN],
    data: [u8; SECTOR],
    status: [u8; vb::BLK_STATUS_LEN],
}

static mut DMA: DmaPage = DmaPage {
    rings: [0u8; 16384],
    header: [0u8; vb::BLK_REQ_HEADER_LEN],
    data: [0u8; SECTOR],
    status: [0u8; vb::BLK_STATUS_LEN],
};

/// Run the probe.  Returns true if a real virtio-blk round-trip succeeded.
pub fn run() -> bool {
    println!();
    println!("[virtio] scanning PCI bus 0 for virtio-blk...");
    let cfg = PortConfig;
    let mut found: Option<pci::Device> = None;
    let mut seen = 0usize;
    let _ = pci::scan(&cfg, |dev| {
        seen += 1;
        println!("[virtio]   pci {:02x}:{:02x}.{} vendor={:#06x} device={:#06x} class={:#04x}:{:#04x}",
                 dev.bus, dev.slot, dev.func, dev.vendor, dev.device, dev.class, dev.subclass);
        if dev.is_virtio_blk() && found.is_none() {
            found = Some(dev);
        }
    });
    println!("[virtio] functions seen: {}", seen);

    let dev = match found {
        Some(d) => d,
        None => {
            println!("[virtio] no virtio-blk device; attach: -drive file=disk.img,if=virtio");
            return false;
        }
    };
    println!("[virtio] found virtio-blk at {:02x}:{:02x}.{} bar0={:#010x} io={}",
             dev.bus, dev.slot, dev.func, dev.bar0_addr(), dev.bar0_is_io());
    if !dev.bar0_is_io() {
        println!("[virtio] BAR0 is MMIO, not I/O — legacy driver needs an I/O BAR");
        return false;
    }
    pci::enable_bus_master(&cfg, &dev);

    let regs = vb::IoRegs { base: dev.bar0_addr() as u16 };
    let dma_addr = unsafe { core::ptr::addr_of_mut!(DMA) as usize };
    let pfn = (dma_addr >> 12) as u32;
    let qsize = match vb::init_device(&regs, pfn) {
        Ok(n) => n,
        Err(e) => {
            println!("[virtio] init failed: {:?}", e);
            return false;
        }
    };
    let layout = match virtqueue::Layout::new(qsize) {
        Ok(l) if l.total <= 16384 => l,
        Ok(l) => {
            println!("[virtio] queue size {} needs {} bytes > 16384", qsize, l.total);
            return false;
        }
        Err(e) => {
            println!("[virtio] bad queue size {}: {:?}", qsize, e);
            return false;
        }
    };
    println!("[virtio] initialised: queue_size={} pfn={:#x} dma={:#x} rings={} bytes",
             qsize, pfn, dma_addr, layout.total);

    let mut cap_bytes = [0u8; 8];
    for (i, b) in cap_bytes.iter_mut().enumerate() {
        *b = regs.read8(vb::REG_CONFIG_BASE + i as u16);
    }
    let capacity = vb::decode_capacity(&cap_bytes);
    println!("[virtio] device capacity: {} sectors ({} KiB)", capacity, capacity / 2);

    let mut queue = match Queue::new(qsize) {
        Ok(q) => q,
        Err(e) => {
            println!("[virtio] bad queue size: {:?}", e);
            return false;
        }
    };

    let ok = unsafe {
        let dma = &mut *core::ptr::addr_of_mut!(DMA);
        let write_ok = request(&regs, &mut queue, dma, true, TEST_LBA, PAYLOAD, None);
        println!("[virtio] write lba={} len={} -> {:?}", TEST_LBA, PAYLOAD.len(), write_ok);
        let mut out = [0u8; SECTOR];
        let read_ok = request(&regs, &mut queue, dma, false, TEST_LBA, &[], Some(&mut out));
        println!("[virtio] read  lba={} -> {:?}", TEST_LBA, read_ok);
        println!("[virtio] data='{}'", core::str::from_utf8(&out[..PAYLOAD.len()])
                 .unwrap_or("?"));
        write_ok.is_ok() && read_ok.is_ok() && &out[..PAYLOAD.len()] == PAYLOAD
    };
    println!("[virtio] round-trip: {}", ok);
    ok
}

/// Submit one synchronous read/write request and wait for the used ring.
unsafe fn request(
    regs: &impl Regs,
    queue: &mut Queue,
    dma: &mut DmaPage,
    is_write: bool,
    lba: u64,
    bytes: &[u8],
    out: Option<&mut [u8; SECTOR]>,
) -> Result<usize, vb::Error> {
    let head = queue.alloc(vb::DESCS_PER_REQUEST).map_err(vb::Error::Init)?;

    let header_addr = core::ptr::addr_of!(dma.header) as usize as u64;
    let data_addr = core::ptr::addr_of!(dma.data) as usize as u64;
    let status_addr = core::ptr::addr_of!(dma.status) as usize as u64;

    dma.header = vb::request_header(
        if is_write { vb::BLK_REQ_WRITE } else { vb::BLK_REQ_READ }, lba);
    if is_write {
        dma.data.fill(0);
        dma.data[..bytes.len()].copy_from_slice(bytes);
    }
    dma.status[0] = 0xFF;

    let chain = vb::request_chain(head, header_addr, data_addr, status_addr, !is_write);
    for (i, d) in chain.iter().enumerate() {
        let _ = d.write_to(&mut dma.rings, head as usize + i);
    }
    // Publish: ensure descriptor writes are visible before the device sees
    // the avail index, then ring the doorbell.
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Release);
    let _ = queue.publish(&mut dma.rings, head);
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Release);
    regs.write16(vb::REG_QUEUE_NOTIFY, 0);

    // Poll the used ring with a bounded spin.  A real system would sleep;
    // here the device answers within microseconds.
    let mut spins = 0u32;
    let used_head = loop {
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
        match queue.used_head(&dma.rings) {
            Ok(h) if h != queue.used_idx => break h,
            _ => {}
        }
        spins += 1;
        if spins > 20_000_000 {
            // Diagnostic snapshot: ISR, device status, avail idx and the
            // first descriptor tell us which side of the doorbell failed.
            let isr = regs.read8(vb::REG_ISR_STATUS);
            let status = regs.read8(vb::REG_DEVICE_STATUS);
            let a = queue.layout.avail_idx();
            let avail_idx = u16::from_le_bytes([dma.rings[a], dma.rings[a + 1]]);
            let u = queue.layout.used_idx();
            let used_idx = u16::from_le_bytes([dma.rings[u], dma.rings[u + 1]]);
            println!("[virtio] timeout diag: isr={:#x} status={:#x} avail_idx={} used_idx={} head={}",
                     isr, status, avail_idx, used_idx, head);
            return Err(vb::Error::Timeout);
        }
    };

    let mut status_byte = 0u8;
    let _ = queue.reap(&dma.rings, used_head, |id, _len| {
        if id == head as u32 {
            status_byte = dma.status[0];
        }
    });
    if status_byte != 0 {
        return Err(vb::Error::BadStatus(status_byte));
    }
    if !is_write {
        if let Some(dst) = out {
            dst.copy_from_slice(&dma.data);
        }
        Ok(SECTOR)
    } else {
        Ok(bytes.len())
    }
}
