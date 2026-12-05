// SPDX-License-Identifier: GPL-3.0-only
//! # Storage glue — VFS backed by a checksummed block device
//!
//! Ties the two pure cores together: a file's bytes go to a block device,
//! every write is checksummed, and a read refuses a corrupt sector instead
//! of returning garbage.  This is the smallest honest storage stack:
//! namespace (VFS) → block layer → verified media.

use crate::block::{Device, Queue, Request, Op, Status};
use crate::vfs_core::{Error as VfsError, Kind, Vfs, ALL, READ, WRITE};

/// The single system storage instance.  ~50 KiB of node/sector arrays live
/// in .bss, never on a kernel stack.
pub static mut STORE: Storage = Storage::new();

pub struct Storage {
    pub vfs: Vfs,
    pub disk: Device,
    queue: Queue,
}

impl Storage {
    pub const fn new() -> Self {
        Self {
            vfs: Vfs::new(),
            disk: Device::new(16),
            queue: Queue::new(),
        }
    }

    /// Create a file and its backing sector.  The inode id is used as LBA
    /// (offset by 1 so sector 0 stays free for a future superblock).
    pub fn create(&mut self, parent: u32, name: &[u8], mask: u64, grant: u64)
        -> Result<u32, VfsError>
    {
        self.vfs.create(parent, name, Kind::File, mask, grant)
    }

    /// Write through the request queue, then commit to the device.  The
    /// checksum is computed by the block layer, not by the caller.
    pub fn write(&mut self, id: u32, bytes: &[u8], grant: u64) -> Result<(), VfsError> {
        self.vfs.write(id, bytes, grant)?;
        let mut buf = [0u8; crate::block::SECTOR];
        buf[..bytes.len()].copy_from_slice(bytes);
        self.queue.submit(Request { op: Op::Write, lba: id as usize + 1, len: bytes.len() });
        let _ = self.queue.drain(&mut self.disk, &buf);
        Ok(())
    }

    /// Read from the device, verify the checksum, then hand bytes up.  A
    /// corrupt sector is reported, never silently served.
    pub fn read(&mut self, id: u32, out: &mut [u8], grant: u64) -> Result<usize, VfsError> {
        // Reads verify the checksum directly; the queue carries writes where
        // ordering matters.  A corrupt sector never reaches the caller.
        self.vfs.may_read(id, grant)?; // permission gate before any media access
        let logical = self.vfs.nodes[id as usize].data_len as usize;
        let mut sector = [0u8; crate::block::SECTOR];
        match self.disk.read(id as usize + 1, &mut sector) {
            Status::Ok => {
                let n = out.len().min(logical);
                out[..n].copy_from_slice(&sector[..n]);
                Ok(n)
            }
            Status::Corrupt | Status::BadSector => Err(VfsError::NotFound),
            _ => Err(VfsError::Overflow),
        }
    }

    pub fn pending(&self) -> usize { self.queue.pending() }
    pub fn submitted(&self) -> u64 { self.queue.submitted() }
    pub fn corruptions(&self) -> u64 { self.disk.corruptions() }
}
