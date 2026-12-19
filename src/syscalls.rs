// SPDX-License-Identifier: GPL-3.0-only
//! # Syscall ABI and descriptor table — pure logic
//!
//! The ABI is shared between user and kernel: RAX = opcode, RDI/RSI/RDX =
//! arguments, RAX = return.  Unknown opcodes return u64::MAX (the one value
//! no valid handle or byte count can equal), never a plausible success.
//!
//! The descriptor table is the only way user mode reaches a file.  Every
//! slot carries the grant the file was opened with; a later read is rechecked
//! against it, so attenuating a handle after open cannot be bypassed.

pub const OP_EXIT: u64 = 0;
pub const OP_WRITE: u64 = 1;
pub const OP_IDENTITY: u64 = 2;
pub const OP_OPEN: u64 = 3;
pub const OP_READ: u64 = 4;
pub const OP_CLOSE: u64 = 5;
pub const OP_GETC: u64 = 6;      /* poll COM1, returns 0 when no byte ready */
pub const OP_READDIR: u64 = 7;   /* list a directory into a user buffer    */
pub const OP_UPTIME: u64 = 8;    /* raw TSC (no wall-clock pretence)       */
pub const OP_FORK: u64 = 9;      /* clone the current process              */
pub const OP_EXEC: u64 = 10;     /* replace image: path in RDI             */
pub const OP_WAIT: u64 = 11;     /* reap a child, return exit code          */
pub const OP_YIELD: u64 = 12;    /* voluntary scheduling point              */
pub const OP_NICE: u64 = 13;     /* narrow own class (P0: downgrade only)    */
pub const OP_LOCK: u64 = 14;     /* acquire mutex; sleep if held by another  */
pub const OP_UNLOCK: u64 = 15;   /* release mutex; hand off + return borrow   */
pub const OP_CHDIR: u64 = 16;    /* set cwd: path in RDI, 0 on success         */
pub const OP_GETCWD: u64 = 17;   /* render cwd: buffer in RDI, len in RSI       */

pub const DENIED: u64 = u64::MAX;
pub const FD_STDOUT: u64 = 1;
pub const MAX_FDS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TableFull,
    BadFd,
    Denied,
    Closed,
}

pub struct FdTable {
    entries: [Option<(u32, u64)>; MAX_FDS], // (node id, grant)
    next: usize,
}

impl FdTable {
    pub const fn new() -> Self {
        Self { entries: [None; MAX_FDS], next: 0 }
    }

    pub fn insert(&mut self, node: u32, grant: u64) -> Result<u64, Error> {
        let start = self.next.max(2); // 0/1 reserved
        for i in 0..MAX_FDS {
            let slot = (start + i) % MAX_FDS;
            if slot < 2 { continue; }
            if self.entries[slot].is_none() {
                self.entries[slot] = Some((node, grant));
                self.next = slot + 1;
                return Ok(slot as u64);
            }
        }
        Err(Error::TableFull)
    }

    pub fn get(&self, fd: u64) -> Result<(u32, u64), Error> {
        if fd == FD_STDOUT { return Ok((0, 0)); }
        let i = fd as usize;
        if i >= MAX_FDS || i < 2 { return Err(Error::BadFd); }
        self.entries[i].ok_or(Error::Closed)
    }

    pub fn close(&mut self, fd: u64) -> Result<(), Error> {
        let i = fd as usize;
        if i >= MAX_FDS || i < 2 { return Err(Error::BadFd); }
        self.entries[i].take().ok_or(Error::Closed)?;
        Ok(())
    }

    pub fn open_fds(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fd_zero_and_stdout_are_reserved() {
        let mut t = FdTable::new();
        let fd = t.insert(5, 0b101).unwrap();
        assert!(fd >= 2);
        assert_eq!(t.get(0), Err(Error::BadFd));
        assert_eq!(t.get(FD_STDOUT), Ok((0, 0)));
    }

    #[test]
    fn open_read_close_lifecycle() {
        let mut t = FdTable::new();
        let fd = t.insert(3, 0b111).unwrap();
        assert_eq!(t.get(fd), Ok((3, 0b111)));
        assert_eq!(t.open_fds(), 1);
        assert!(t.close(fd).is_ok());
        assert_eq!(t.get(fd), Err(Error::Closed));
        assert_eq!(t.close(fd), Err(Error::Closed));
    }

    #[test]
    fn table_is_bounded() {
        let mut t = FdTable::new();
        for i in 0..(MAX_FDS - 2) {
            assert!(t.insert(i as u32, 1).is_ok());
        }
        assert_eq!(t.insert(99, 1), Err(Error::TableFull));
    }

    #[test]
    fn unknown_opcode_has_unmistakable_failure() {
        assert_ne!(DENIED, 0);
        assert_eq!(DENIED, u64::MAX);
    }

    #[test]
    fn chdir_and_getcwd_opcodes_are_distinct() {
        assert_eq!(OP_CHDIR, 16);
        assert_eq!(OP_GETCWD, 17);
        assert_ne!(OP_CHDIR, OP_GETCWD);
        assert_ne!(OP_CHDIR, OP_EXIT); // 0 is the halt opcode, never a cwd call
    }
}
