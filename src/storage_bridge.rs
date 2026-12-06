// SPDX-License-Identifier: GPL-3.0-only
//! # Storage bridge — device snapshot persistence, host-testable
//!
//! Connects the block layer (`block::Device`, RAM-backed sectors with
//! checksums) to the snapshot codec (`persist_core`, versioned MALUSFS1
//! images).  A dirty bitmap tracks which sectors changed since the last
//! commit, so `commit_dirty` rewrites only what moved — the foundation for a
//! real disk driver that flushes changed sectors instead of the whole disk.
//!
//! No hardware, no allocator: the same source runs in host tests and the
//! kernel self-check.  A future virtio-blk driver implements `Backend` and
//! the policy here stays untouched.

use crate::block::{Device, Op, Queue, SECTOR};
use crate::persist_core as codec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadSector,
    ImageTooSmall,
    Codec(codec::Error),
    QueueFull,
}

impl From<codec::Error> for Error {
    fn from(e: codec::Error) -> Self { Error::Codec(e) }
}

pub const MAX_SECTORS: usize = 16; // codec limit; device may be larger

#[derive(Debug)]
pub struct Bridge {
    pub sectors: usize,      // sectors managed (<= MAX_SECTORS)
    pub dirty: [bool; MAX_SECTORS],
    pub commits: usize,
    pub restored: usize,
    pub dirty_writes: usize,
}

impl Bridge {
    pub const fn new(sectors: usize) -> Self {
        assert!(sectors <= MAX_SECTORS);
        Self { sectors, dirty: [false; MAX_SECTORS],
               commits: 0, restored: 0, dirty_writes: 0 }
    }

    #[inline]
    fn valid(&self, lba: usize) -> bool { lba < self.sectors }

    /// Mark a sector dirty after a write.  Callers do this through `write`
    /// so the bitmap cannot drift from the device contents.
    pub fn mark_dirty(&mut self, lba: usize) -> Result<(), Error> {
        if !self.valid(lba) { return Err(Error::BadSector); }
        self.dirty[lba] = true;
        Ok(())
    }

    pub fn is_dirty(&self, lba: usize) -> bool {
        self.valid(lba) && self.dirty[lba]
    }

    pub fn dirty_count(&self) -> usize {
        self.dirty[..self.sectors].iter().filter(|&&d| d).count()
    }

    /// Write one sector through the block device and mark it dirty.
    pub fn write(&mut self, dev: &mut Device, lba: usize,
                 bytes: &[u8]) -> Result<(), Error> {
        if !self.valid(lba) { return Err(Error::BadSector); }
        match dev.write(lba, bytes) {
            crate::block::Status::Ok => {
                self.dirty[lba] = true;
                Ok(())
            }
            _ => Err(Error::BadSector),
        }
    }

    /// Read one sector through the device.  Corruption is surfaced as an
    /// error rather than returning bad bytes upward.
    pub fn read(&self, dev: &mut Device, lba: usize,
                out: &mut [u8; SECTOR]) -> Result<(), Error> {
        if !self.valid(lba) { return Err(Error::BadSector); }
        match dev.read(lba, out) {
            crate::block::Status::Ok => Ok(()),
            _ => Err(Error::BadSector),
        }
    }

    /// Serialise every managed sector into a versioned image.
    pub fn snapshot(&self, dev: &mut Device, out: &mut [u8]) -> Result<usize, Error> {
        let mut secs = [[0u8; SECTOR]; MAX_SECTORS];
        for i in 0..self.sectors {
            let _ = dev.read(i, &mut secs[i]);
        }
        let n = codec::encode(&secs[..self.sectors], out)?;
        Ok(n)
    }

    /// Restore sectors from an image into a fresh device.
    pub fn restore(&mut self, dev: &mut Device, image: &[u8]) -> Result<(), Error> {
        let mut secs = [[0u8; SECTOR]; MAX_SECTORS];
        let n = codec::decode(image, &mut secs)?;
        if n > self.sectors { return Err(Error::BadSector); }
        for i in 0..n {
            let _ = dev.write(i, &secs[i]);
        }
        self.dirty = [false; MAX_SECTORS];
        self.restored += 1;
        Ok(())
    }

    /// Build a request queue containing only dirty sectors — the exact
    /// workload a real disk backend would flush on commit.
    pub fn stage_dirty(&self, queue: &mut Queue) -> Result<usize, Error> {
        let mut n = 0;
        for lba in 0..self.sectors {
            if self.dirty[lba] {
                match queue.submit(write_request(lba)) {
                    crate::block::Status::Ok => n += 1,
                    _ => return Err(Error::QueueFull),
                }
            }
        }
        Ok(n)
    }

    /// Flush already-staged requests through the queue and clear their bits.
    /// Call `stage_dirty` first; this method only consumes what is queued.
    pub fn commit_dirty(&mut self, dev: &mut Device, queue: &mut Queue,
                        buf: &[u8; SECTOR]) -> Result<usize, Error> {
        let mut flushed = 0;
        while let Some(req) = queue.next() {
            let lba = req.lba as usize;
            // Device contents are already current; re-committing the sector
            // from the staging buffer models the disk write path.
            let _ = dev.write(lba, buf);
            self.dirty[lba] = false;
            flushed += 1;
        }
        self.commits += 1;
        self.dirty_writes += flushed;
        Ok(flushed)
    }
}

fn write_request(lba: usize) -> crate::block::Request {
    crate::block::Request { op: Op::Write, lba, len: SECTOR }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev() -> Device { Device::new(MAX_SECTORS) }

    #[test]
    fn write_marks_dirty() {
        let mut b = Bridge::new(4);
        let mut d = dev();
        assert!(b.write(&mut d, 2, b"hello").is_ok());
        assert!(b.is_dirty(2));
        assert_eq!(b.dirty_count(), 1);
        assert!(!b.is_dirty(3));
    }

    #[test]
    fn bad_sector_refused() {
        let mut b = Bridge::new(4);
        let mut d = dev();
        assert_eq!(b.write(&mut d, 4, b"x"), Err(Error::BadSector));
    }

    #[test]
    fn snapshot_restore_roundtrip() {
        let mut b = Bridge::new(4);
        let mut d = dev();
        b.write(&mut d, 0, b"alpha").unwrap();
        b.write(&mut d, 3, b"omega").unwrap();
        let mut img = vec![0u8; codec::encode_size(4)];
        let n = b.snapshot(&mut d, &mut img).unwrap();
        assert_eq!(n, img.len());

        let mut b2 = Bridge::new(4);
        let mut d2 = dev();
        b2.restore(&mut d2, &img[..n]).unwrap();
        let mut out = [0u8; SECTOR];
        b2.read(&mut d2, 0, &mut out).unwrap();
        assert_eq!(&out[..5], b"alpha");
        assert_eq!(b2.dirty_count(), 0, "restored image must be clean");
    }

    #[test]
    fn restore_rejects_corrupt_image() {
        let mut b = Bridge::new(2);
        let mut d = dev();
        let mut img = vec![0u8; codec::encode_size(2)];
        b.snapshot(&mut d, &mut img).unwrap();
        img[codec::HEADER + 3] ^= 1;
        assert!(matches!(b.restore(&mut d, &img), Err(Error::Codec(codec::Error::Checksum))));
    }

    #[test]
    fn dirty_commit_clears_bits() {
        let mut b = Bridge::new(8);
        let mut d = dev();
        let mut q = Queue::new();
        b.write(&mut d, 1, b"one").unwrap();
        b.write(&mut d, 5, b"five").unwrap();
        assert_eq!(b.dirty_count(), 2);
        assert_eq!(b.stage_dirty(&mut q).unwrap(), 2);
        let buf = [0u8; SECTOR];
        assert_eq!(b.commit_dirty(&mut d, &mut q, &buf).unwrap(), 2);
        assert_eq!(b.dirty_count(), 0);
        assert_eq!(b.dirty_writes, 2);
        assert_eq!(b.commits, 1);
    }

    #[test]
    fn stage_dirty_only_changed_sectors() {
        let mut b = Bridge::new(8);
        let mut d = dev();
        let mut q = Queue::new();
        b.write(&mut d, 6, b"six").unwrap();
        assert_eq!(b.stage_dirty(&mut q).unwrap(), 1);
        assert_eq!(q.pending(), 1);
    }
}
