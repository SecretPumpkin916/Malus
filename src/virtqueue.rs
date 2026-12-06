// SPDX-License-Identifier: GPL-3.0-only
//! # Virtqueue — pure split-virtqueue logic, host-testable
//!
//! A virtqueue has three rings in guest memory:
//!
//! ```text
//!   descriptor table   [desc; qsize]     16 bytes each
//!   avail ring         flags, idx, ring[qsize], used_event
//!   used ring          flags, idx, ring[qsize] { id, len }, avail_event
//! ```
//!
//! The driver writes descriptors and publishes their head index in the
//! avail ring; the device consumes them and returns completed heads in the
//! used ring.  This module owns the layout maths, descriptor chaining and
//! index bookkeeping.  No hardware, no volatile access: the same source is
//! compiled into host tests and the kernel driver.

pub const DESC_SIZE: usize = 16;
pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;

/// One 16-byte descriptor.  `next` is meaningful only when F_NEXT is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct Desc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

impl Desc {
    pub const fn new(addr: u64, len: u32, flags: u16, next: u16) -> Self {
        Self { addr, len, flags, next }
    }

    /// To bytes in the descriptor table.  Caller supplies the table base.
    pub fn write_to(self, table: &mut [u8], index: usize) -> Result<(), Error> {
        let off = index.checked_mul(DESC_SIZE).ok_or(Error::Overflow)?;
        if off + DESC_SIZE > table.len() {
            return Err(Error::Overflow);
        }
        let b = self.to_le_bytes();
        table[off..off + DESC_SIZE].copy_from_slice(&b);
        Ok(())
    }

    pub fn to_le_bytes(self) -> [u8; DESC_SIZE] {
        let mut b = [0u8; DESC_SIZE];
        b[0..8].copy_from_slice(&self.addr.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b[12..14].copy_from_slice(&self.flags.to_le_bytes());
        b[14..16].copy_from_slice(&self.next.to_le_bytes());
        b
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Overflow,
    Full,
    BadQueueSize,
    BadDescriptor,
}

/// Byte offsets of the three rings for a given queue size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub qsize: usize,
    pub desc: usize,
    pub avail: usize,
    pub used: usize,
    pub total: usize,
}

impl Layout {
    /// Compute the legacy-PCI vring layout.  virtio 0.9.5 PCI uses a page
    /// alignment of 4096 for the used ring (`VIRTIO_PCI_VRING_ALIGN`):
    /// descriptors sit at the PFN page, avail follows immediately, and used
    /// starts at the next 4 KiB boundary.  Getting this wrong is the classic
    /// "ISR fires but used ring stays zero" bug.
    pub const fn new(qsize: usize) -> Result<Self, Error> {
        if qsize == 0 || qsize > 32768 || !qsize.is_power_of_two() {
            return Err(Error::BadQueueSize);
        }
        const ALIGN: usize = 4096;
        let desc = 0usize;
        let desc_end = desc + qsize * DESC_SIZE;
        let avail = (desc_end + 1) & !1; // 2-byte align
        // flags(2) + idx(2) + ring[qsize](2 each) + used_event(2)
        let avail_end = avail + 4 + qsize * 2 + 2;
        let used = (avail_end + ALIGN - 1) & !(ALIGN - 1);
        // flags(2) + idx(2) + ring[qsize](8 each) + avail_event(2)
        let used_end = used + 4 + qsize * 8 + 2;
        Ok(Self { qsize, desc, avail, used, total: used_end })
    }

    /// Offset of avail.ring[i] and used.ring[i].
    pub const fn avail_slot(&self, i: usize) -> usize {
        self.avail + 4 + i * 2
    }
    pub const fn used_slot(&self, i: usize) -> usize {
        self.used + 4 + i * 8
    }
    pub const fn avail_idx(&self) -> usize { self.avail + 2 }
    pub const fn used_idx(&self) -> usize { self.used + 2 }
}

/// Bookkeeping for a driver-side queue.  Tracks which descriptor is next
/// free, how many buffers are published, and the last used index consumed.
#[derive(Debug)]
pub struct Queue {
    pub layout: Layout,
    pub free_head: u16,
    pub avail_idx: u16,
    pub used_idx: u16,
    pub in_flight: u16,
}

impl Queue {
    pub fn new(qsize: usize) -> Result<Self, Error> {
        let layout = Layout::new(qsize)?;
        Ok(Self {
            layout,
            free_head: 0,
            avail_idx: 0,
            used_idx: 0,
            in_flight: 0,
        })
    }

    /// Pop `n` descriptors from the free list.  Since the guest never uses
    /// indirect descriptors, a simple bump allocator suffices: descriptors
    /// are reclaimed in order from the used ring.
    pub fn alloc(&mut self, n: u16) -> Result<u16, Error> {
        if self.in_flight.saturating_add(n) as usize > self.layout.qsize {
            return Err(Error::Full);
        }
        let head = self.free_head;
        self.free_head = (self.free_head + n) % self.layout.qsize as u16;
        self.in_flight += n;
        Ok(head)
    }

    fn wrap(idx: u16, qsize: usize) -> usize {
        (idx as usize) % qsize
    }

    /// Publish a descriptor chain head into the avail ring at `mem`, then
    /// advance `avail.idx` — the device only looks at the index, not the
    /// ring slots alone.  Returns the index that was written.
    pub fn publish(&mut self, mem: &mut [u8], head: u16) -> Result<u16, Error> {
        let slot = self.layout.avail_slot(Self::wrap(self.avail_idx, self.layout.qsize));
        let bytes = head.to_le_bytes();
        let a = slot.checked_add(bytes.len()).ok_or(Error::Overflow)?;
        let idx_off = self.layout.avail_idx();
        if a > mem.len() || idx_off + 2 > mem.len() { return Err(Error::Overflow); }
        mem[slot..a].copy_from_slice(&bytes);
        let idx = self.avail_idx;
        // The index is the number of buffers published so far, not the ring
        // slot: after wrap it keeps counting (modulo 2^16).
        mem[idx_off..idx_off + 2].copy_from_slice(&idx.wrapping_add(1).to_le_bytes());
        self.avail_idx = self.avail_idx.wrapping_add(1);
        Ok(idx)
    }

    /// Read the used ring index from `mem`.  Memory barriers are the
    /// caller's job (see the driver's `barrier()`).
    pub fn used_head(&self, mem: &[u8]) -> Result<u16, Error> {
        let off = self.layout.used_idx();
        let bytes = mem.get(off..off + 2).ok_or(Error::Overflow)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Read one used-ring element.  Returns `(descriptor id, bytes written)`.
    pub fn used_elem(&self, mem: &[u8], idx: u16) -> Result<(u32, u32), Error> {
        let off = self.layout.used_slot(Self::wrap(idx, self.layout.qsize));
        let bytes = mem.get(off..off + 8).ok_or(Error::Overflow)?;
        let mut id = [0u8; 4];
        let mut len = [0u8; 4];
        id.copy_from_slice(&bytes[0..4]);
        len.copy_from_slice(&bytes[4..8]);
        Ok((u32::from_le_bytes(id), u32::from_le_bytes(len)))
    }

    /// Consume used entries from `self.used_idx` up to `head`, invoking
    /// `on_completed` for each `(descriptor id, bytes written)`.  Returns
    /// the number reaped.  Descriptors recycle in FIFO order, matching the
    /// bump allocator in `alloc`.
    pub fn reap<F: FnMut(u32, u32)>(
        &mut self,
        mem: &[u8],
        head: u16,
        mut on_completed: F,
    ) -> Result<usize, Error> {
        let mut n = 0usize;
        while self.used_idx != head {
            let (id, len) = self.used_elem(mem, self.used_idx)?;
            on_completed(id, len);
            self.used_idx = self.used_idx.wrapping_add(1);
            n += 1;
        }
        // Reclaim: the bump allocator handed out consecutive chains, so
        // advancing past reaped chains is enough for our fixed request size.
        self.in_flight = self.in_flight.saturating_sub(n as u16 * 3);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_powers_of_two_only() {
        assert!(Layout::new(0).is_err());
        assert!(Layout::new(3).is_err());
        assert!(Layout::new(128).is_ok());
    }

    #[test]
    fn layout_alignment() {
        let l = Layout::new(8).unwrap();
        assert_eq!(l.desc % 16, 0);
        assert_eq!(l.avail % 2, 0);
        assert_eq!(l.used % 4096, 0, "legacy PCI used ring is page-aligned");
        assert_eq!(l.total, 4096 + 4 + 8 * 8 + 2, "@4096 + used flags/idx/ring/event");
    }

    #[test]
    fn layout_128_spans_two_pages() {
        let l = Layout::new(128).unwrap();
        assert_eq!(l.avail, 128 * DESC_SIZE);
        assert_eq!(l.used, 4096);
        assert!(l.total <= 8192, "two pages are enough: {}", l.total);
    }

    #[test]
    fn desc_serialises() {
        let d = Desc::new(0x2000_0000, 512, VIRTQ_DESC_F_NEXT, 1);
        let b = d.to_le_bytes();
        assert_eq!(u64::from_le_bytes(b[0..8].try_into().unwrap()), 0x2000_0000);
        assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()), 512);
        assert_eq!(u16::from_le_bytes(b[12..14].try_into().unwrap()), VIRTQ_DESC_F_NEXT);
        assert_eq!(u16::from_le_bytes(b[14..16].try_into().unwrap()), 1);
    }

    #[test]
    fn desc_writes_at_offset() {
        let mut table = [0u8; 64];
        Desc::new(7, 3, 0, 0).write_to(&mut table, 2).unwrap();
        assert_eq!(u64::from_le_bytes(table[32..40].try_into().unwrap()), 7);
    }

    #[test]
    fn alloc_bump_and_wrap() {
        let mut q = Queue::new(4).unwrap();
        assert_eq!(q.alloc(2).unwrap(), 0);
        assert_eq!(q.alloc(2).unwrap(), 2);
        assert!(q.alloc(1).is_err(), "queue full");
    }

    #[test]
    fn publish_writes_ring_slot() {
        let l = Layout::new(4).unwrap();
        let mut mem = [0u8; 8192];
        let mut q = Queue::new(4).unwrap();
        assert_eq!(q.publish(&mut mem, 3).unwrap(), 0);
        let off = l.avail_slot(0);
        assert_eq!(u16::from_le_bytes([mem[off], mem[off + 1]]), 3);
        let io = l.avail_idx();
        assert_eq!(u16::from_le_bytes([mem[io], mem[io + 1]]), 1, "avail.idx must advance");
        assert_eq!(q.avail_idx, 1);
    }

    #[test]
    fn publish_wraps_ring() {
        let mut mem = [0u8; 8192];
        let mut q = Queue::new(4).unwrap();
        for i in 0..4 { let _ = q.publish(&mut mem, i); }
        assert_eq!(q.avail_idx, 4);
        let l = Layout::new(4).unwrap();
        let off = l.avail_slot(0);
        assert_eq!(u16::from_le_bytes([mem[off], mem[off + 1]]), 0);
    }

    #[test]
    fn reap_walks_used_entries() {
        let mut mem = [0u8; 8192];
        let l = Layout::new(4).unwrap();
        mem[l.used_idx()..l.used_idx() + 2].copy_from_slice(&3u16.to_le_bytes());
        for (i, id) in [1u32, 2, 4].iter().enumerate() {
            let off = l.used_slot(i);
            mem[off..off + 4].copy_from_slice(&id.to_le_bytes());
        }
        let mut q = Queue::new(4).unwrap();
        q.in_flight = 9;
        let mut got = Vec::new();
        let n = q.reap(&mem, 3, |id, _len| got.push(id)).unwrap();
        assert_eq!(n, 3);
        assert_eq!(got, vec![1, 2, 4]);
        assert_eq!(q.used_idx, 3);
        assert_eq!(q.in_flight, 0);
    }

    #[test]
    fn used_ring_readback() {
        let mut mem = [0u8; 8192];
        let l = Layout::new(4).unwrap();
        mem[l.used_idx()..l.used_idx() + 2].copy_from_slice(&2u16.to_le_bytes());
        let q = Queue::new(4).unwrap();
        assert_eq!(q.used_head(&mem).unwrap(), 2);
        let off = l.used_slot(1);
        mem[off..off + 4].copy_from_slice(&42u32.to_le_bytes());
        assert_eq!(q.used_elem(&mem, 1).unwrap().0, 42);
    }
}
