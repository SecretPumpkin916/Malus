// SPDX-License-Identifier: GPL-3.0-only
//! # Block layer — pure request/device logic
//!
//! A block device is a fixed array of 512-byte sectors behind a request
//! queue.  Every write carries an end-to-end checksum stored alongside the
//! sector; a read verifies it and refuses corrupted data instead of handing
//! garbage upward.  No hardware, no allocator — host-testable, kernel-safe.

pub const SECTOR: usize = 512;
pub const MAX_SECTORS: usize = 64;
pub const MAX_REQUESTS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Read = 0,
    Write = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    BadSector,
    Corrupt,
    Full,
    Busy,
}

#[derive(Clone, Copy)]
struct Meta {
    checksum: u64,
    valid: bool,
}

pub struct Device {
    data: [[u8; SECTOR]; MAX_SECTORS],
    meta: [Meta; MAX_SECTORS],
    pub sectors: usize,
    reads: u64,
    writes: u64,
    corruptions: u64,
}

impl Device {
    pub const fn new(sectors: usize) -> Self {
        assert!(sectors <= MAX_SECTORS);
        Self {
            data: [[0; SECTOR]; MAX_SECTORS],
            meta: [Meta { checksum: 0, valid: false }; MAX_SECTORS],
            sectors,
            reads: 0, writes: 0, corruptions: 0,
        }
    }

    pub fn reads(&self) -> u64 { self.reads }
    pub fn writes(&self) -> u64 { self.writes }
    pub fn corruptions(&self) -> u64 { self.corruptions }

    /// FNV-1a over a sector's bytes.  Chosen because it needs no table and
    /// no SIMD: the same function runs on the host and in the kernel.
    fn checksum(bytes: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h
    }

    pub fn write(&mut self, lba: usize, bytes: &[u8]) -> Status {
        if lba >= self.sectors || bytes.len() > SECTOR {
            return Status::BadSector;
        }
        // Zero the whole sector first: the checksum always covers a full
        // sector, so a short write checksums deterministically.
        self.data[lba] = [0u8; SECTOR];
        self.data[lba][..bytes.len()].copy_from_slice(bytes);
        self.meta[lba].checksum = Self::checksum(&self.data[lba]);
        self.meta[lba].valid = true;
        self.writes += 1;
        Status::Ok
    }

    pub fn read(&mut self, lba: usize, out: &mut [u8; SECTOR]) -> Status {
        if lba >= self.sectors { return Status::BadSector; }
        let m = self.meta[lba];
        if !m.valid { return Status::BadSector; }
        let actual = Self::checksum(&self.data[lba]);
        if actual != m.checksum {
            self.corruptions += 1;
            return Status::Corrupt;
        }
        *out = self.data[lba];
        self.reads += 1;
        Status::Ok
    }

    /// Inject a bit flip — how a test (or a scrubbing daemon) simulates media
    /// corruption.  The next read must refuse the sector.
    pub fn corrupt(&mut self, lba: usize, byte: usize) -> bool {
        if lba >= self.sectors || byte >= SECTOR { return false; }
        self.data[lba][byte] ^= 1;
        true
    }
}

#[derive(Clone, Copy)]
pub struct Request {
    pub op: Op,
    pub lba: usize,
    pub len: usize,
}

pub struct Queue {
    slots: [Option<Request>; MAX_REQUESTS],
    count: usize,
    submitted: u64,
    completed: u64,
}

impl Queue {
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_REQUESTS],
            count: 0, submitted: 0, completed: 0,
        }
    }

    pub fn submit(&mut self, req: Request) -> Status {
        if self.count >= MAX_REQUESTS || req.lba >= MAX_SECTORS || req.len > SECTOR {
            return Status::Full;
        }
        self.slots[self.count] = Some(req);
        self.count += 1;
        self.submitted += 1;
        Status::Ok
    }

    pub fn next(&mut self) -> Option<Request> {
        if self.count == 0 { return None; }
        let req = self.slots[0];
        for i in 1..self.count {
            self.slots[i - 1] = self.slots[i];
        }
        self.slots[self.count - 1] = None;
        self.count -= 1;
        self.completed += 1;
        req
    }

    pub fn pending(&self) -> usize { self.count }
    pub fn submitted(&self) -> u64 { self.submitted }
    pub fn completed(&self) -> u64 { self.completed }

    /// Drain the queue through a device.  Returns how many requests committed.
    pub fn drain(&mut self, dev: &mut Device, buf: &[u8; SECTOR]) -> usize {
        let mut n = 0;
        while let Some(req) = self.next() {
            match req.op {
                Op::Write => { let _ = dev.write(req.lba, &buf[..req.len]); },
                Op::Read => {
                    let mut tmp = [0u8; SECTOR];
                    let _ = dev.read(req.lba, &mut tmp);
                }
            }
            n += 1;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_read_roundtrip() {
        let mut d = Device::new(4);
        let mut payload = [0u8; SECTOR];
        payload[..5].copy_from_slice(b"malus");
        assert_eq!(d.write(2, &payload), Status::Ok);
        let mut out = [0u8; SECTOR];
        assert_eq!(d.read(2, &mut out), Status::Ok);
        assert_eq!(&out[..5], b"malus");
        assert_eq!(d.writes(), 1);
        assert_eq!(d.reads(), 1);
    }

    #[test]
    fn checksum_detects_corruption() {
        let mut d = Device::new(2);
        assert_eq!(d.write(0, b"checksum me"), Status::Ok);
        assert!(d.corrupt(0, 3));
        let mut out = [0u8; SECTOR];
        assert_eq!(d.read(0, &mut out), Status::Corrupt);
        assert_eq!(d.corruptions(), 1);
    }

    #[test]
    fn out_of_range_is_refused() {
        let mut d = Device::new(2);
        assert_eq!(d.write(2, b"x"), Status::BadSector);
        assert_eq!(d.read(99, &mut [0u8; SECTOR]), Status::BadSector);
    }

    #[test]
    fn queue_is_fifo_and_bounded() {
        let mut q = Queue::new();
        q.submit(Request { op: Op::Read, lba: 0, len: SECTOR });
        q.submit(Request { op: Op::Write, lba: 1, len: 16 });
        assert_eq!(q.pending(), 2);
        assert_eq!(q.next().unwrap().op, Op::Read);
        assert_eq!(q.next().unwrap().lba, 1);
        assert!(q.next().is_none());
        assert_eq!(q.completed(), 2);
    }

    #[test]
    fn drain_commits_requests() {
        let mut q = Queue::new();
        let mut d = Device::new(4);
        let mut buf = [0u8; SECTOR];
        buf[0] = 0xAB;
        q.submit(Request { op: Op::Write, lba: 0, len: 1 });
        q.submit(Request { op: Op::Read, lba: 0, len: 1 });
        assert_eq!(q.drain(&mut d, &buf), 2);
        assert_eq!(q.pending(), 0);
        assert_eq!(d.writes(), 1);
        assert_eq!(d.reads(), 1);
    }
}
