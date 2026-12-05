// SPDX-License-Identifier: GPL-3.0-only
//! # Heap core — free-list allocator logic, host-testable
//!
//! Boundary-tagged allocator over a caller-owned byte slice.  Each block:
//!   [ HEADER 16B ][ payload ][ FOOTER 8B ]
//! Header stores `size | USED` in the first u64.  Block size is 16-aligned,
//! so a block's payload at `off + 16` is naturally 16-aligned.  `free` can
//! coalesce with the next block in O(1) and with the previous by walking.
//!
//! First-fit is deliberate: small workload, determinism over cleverness.
//! No globals, no hardware — the same source runs in host tests and in the
//! kernel's GlobalAlloc shim.

pub const ALIGN: usize = 16;
pub const HEADER: usize = 16;
pub const FOOTER: usize = 8;
pub const USED: u64 = 1 << 63;
pub const SIZE_MASK: u64 = USED - 1;
pub const MIN_BLOCK: usize = HEADER + FOOTER + ALIGN; // 40, rounds to 48

#[inline]
fn align_up(v: usize) -> usize { (v + ALIGN - 1) & !(ALIGN - 1) }

#[inline]
fn read_word(mem: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&mem[off..off + 8]);
    u64::from_le_bytes(b)
}

#[inline]
fn write_word(mem: &mut [u8], off: usize, v: u64) {
    mem[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[derive(Debug)]
pub struct Heap {
    pub bytes: usize,
    pub allocated: usize,
    pub frees: usize,
    pub coalesces: usize,
}

impl Heap {
    pub const fn new(bytes: usize) -> Self {
        Self { bytes, allocated: 0, frees: 0, coalesces: 0 }
    }

    pub fn init(&self, mem: &mut [u8]) -> Result<(), ()> {
        let total = align_up(mem.len());
        if total > mem.len() || total < MIN_BLOCK { return Err(()); }
        write_word(mem, 0, total as u64 & SIZE_MASK);
        write_word(mem, total - FOOTER, total as u64 & SIZE_MASK);
        Ok(())
    }

    #[inline]
    fn size_of(mem: &[u8], off: usize) -> usize {
        (read_word(mem, off) & SIZE_MASK) as usize
    }

    #[inline]
    fn used(mem: &[u8], off: usize) -> bool { read_word(mem, off) & USED != 0 }

    pub fn walk<F: FnMut(usize, usize, bool)>(&self, mem: &[u8], mut f: F) {
        let mut off = 0;
        while off + MIN_BLOCK <= mem.len() {
            let w = read_word(mem, off);
            let size = (w & SIZE_MASK) as usize;
            if size < MIN_BLOCK || off + size > mem.len() { break; }
            f(off, size, w & USED != 0);
            off += size;
        }
    }

    /// Allocate `size` bytes.  `align` above 16 is refused — the kernel's
    /// Layout requests rarely exceed pointer alignment, and refusing is
    /// more honest than silently under-aligning.
    pub fn alloc(&mut self, mem: &mut [u8], size: usize, align: usize) -> Option<usize> {
        if size == 0 || align > ALIGN { return None; }
        let need = align_up(size + HEADER + FOOTER).max(MIN_BLOCK);
        let mut off = 0;
        while off + MIN_BLOCK <= mem.len() {
            let w = read_word(mem, off);
            let total = (w & SIZE_MASK) as usize;
            if total < MIN_BLOCK || off + total > mem.len() { return None; }
            if w & USED == 0 && total >= need {
                write_word(mem, off, (need as u64) | USED);
                write_word(mem, off + need - FOOTER, (need as u64) | USED);
                let tail = off + need;
                let rest = total - need;
                if rest >= MIN_BLOCK {
                    write_word(mem, tail, rest as u64 & SIZE_MASK);
                    write_word(mem, tail + rest - FOOTER, rest as u64 & SIZE_MASK);
                } else {
                    let merged = need + rest;
                    write_word(mem, off, (merged as u64) | USED);
                    write_word(mem, off + merged - FOOTER, (merged as u64) | USED);
                }
                self.allocated += size;
                return Some(off + HEADER);
            }
            off += total;
        }
        None
    }

    /// Free the block whose payload starts at `ptr`.
    pub fn free(&mut self, mem: &mut [u8], ptr: usize) -> Result<(), ()> {
        if ptr < HEADER || ptr >= mem.len() { return Err(()); }
        let off = ptr - HEADER;
        if !Self::used(mem, off) { return Err(()); }
        let size = Self::size_of(mem, off);
        self.allocated = self.allocated.saturating_sub(size - HEADER - FOOTER);
        write_word(mem, off, size as u64 & SIZE_MASK);
        write_word(mem, off + size - FOOTER, size as u64 & SIZE_MASK);
        self.frees += 1;

        let mut cur = off;
        let mut cur_size = size;
        let next = off + size;
        if next + MIN_BLOCK <= mem.len() && !Self::used(mem, next) {
            cur_size += Self::size_of(mem, next);
            self.coalesces += 1;
        }
        let mut p = 0;
        while p + MIN_BLOCK <= mem.len() {
            let ps = Self::size_of(mem, p);
            if ps < MIN_BLOCK { break; }
            if p + ps == off && !Self::used(mem, p) {
                cur = p;
                cur_size += ps;
                self.coalesces += 1;
                break;
            }
            p += ps;
        }
        write_word(mem, cur, cur_size as u64 & SIZE_MASK);
        write_word(mem, cur + cur_size - FOOTER, cur_size as u64 & SIZE_MASK);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arena() -> Vec<u8> { vec![0u8; 4096] }

    #[test]
    fn init_creates_one_free_block() {
        let mut m = arena();
        let h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let mut n = 0;
        h.walk(&m, |_, _, used| { assert!(!used); n += 1; });
        assert_eq!(n, 1);
    }

    #[test]
    fn alloc_then_free_restores_single_block() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let p = h.alloc(&mut m, 64, 8).unwrap();
        assert_eq!(p % 16, 0);
        assert!(h.free(&mut m, p).is_ok());
        assert_eq!(h.allocated, 0);
        let mut n = 0;
        h.walk(&m, |_, _, _| { n += 1; });
        assert_eq!(n, 1, "free must coalesce back to one block");
    }

    #[test]
    fn double_free_refused() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let p = h.alloc(&mut m, 32, 16).unwrap();
        assert!(h.free(&mut m, p).is_ok());
        assert!(h.free(&mut m, p).is_err());
    }

    #[test]
    fn multiple_allocs_are_distinct() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let a = h.alloc(&mut m, 100, 8).unwrap();
        let b = h.alloc(&mut m, 100, 8).unwrap();
        let c = h.alloc(&mut m, 100, 8).unwrap();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_eq!(h.allocated, 300);
    }

    #[test]
    fn reuse_after_free() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let first = h.alloc(&mut m, 512, 8).unwrap();
        h.free(&mut m, first).unwrap();
        let again = h.alloc(&mut m, 512, 8).unwrap();
        assert_eq!(again, first, "should reuse the coalesced head block");
    }

    #[test]
    fn exhaustion_returns_none() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        assert!(h.alloc(&mut m, 4096, 8).is_none());
    }

    #[test]
    fn over_alignment_refused() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        assert!(h.alloc(&mut m, 8, 32).is_none());
    }

    #[test]
    fn fragmented_allocs_free_in_reverse() {
        let mut m = arena();
        let mut h = Heap::new(m.len());
        h.init(&mut m).unwrap();
        let ps: Vec<usize> = (0..8).map(|_| h.alloc(&mut m, 128, 8).unwrap()).collect();
        for &p in ps.iter().rev() { h.free(&mut m, p).unwrap(); }
        assert_eq!(h.allocated, 0);
        let mut n = 0;
        h.walk(&m, |_, _, _| { n += 1; });
        assert_eq!(n, 1);
    }
}
