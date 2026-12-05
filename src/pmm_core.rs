// SPDX-License-Identifier: GPL-3.0-only
//! # PMM core — physical page-frame allocator, host-testable
//!
//! A bitmap over a caller-owned frame range.  One bit per 4 KiB page; set
//! means allocated.  Frame 0 is permanently reserved (null / boot structures)
//! so a successful alloc never returns a zero index.  No globals, no hardware.

pub const PAGE: usize = 4096;
pub const BITS: usize = 64;

#[derive(Debug)]
pub struct Pmm {
    pub frames: usize,       // total frames managed
    pub allocated: usize,    // frames currently handed out
    pub reserved: usize,     // frames reserved at init
}

impl Pmm {
    pub const fn new(frames: usize) -> Self {
        Self { frames, allocated: 0, reserved: 0 }
    }

    /// words must hold at least ceil(frames/64) u64s, initialised to zero.
    pub fn init(&mut self, words: &mut [u64]) -> Result<(), ()> {
        if words.len() < self.frames.div_ceil(BITS) { return Err(()); }
        for w in words.iter_mut() { *w = 0; }
        self.allocated = 0;
        self.reserved = 0;
        if self.frames > 0 { self.reserve(words, 0)?; }
        Ok(())
    }

    #[inline]
    fn bit(frame: usize) -> (usize, u64) {
        (frame / BITS, 1u64 << (frame % BITS))
    }

    #[inline]
    fn is_set(words: &[u64], frame: usize) -> bool {
        let (i, m) = Self::bit(frame);
        words[i] & m != 0
    }

    #[inline]
    fn set(words: &mut [u64], frame: usize, on: bool) {
        let (i, m) = Self::bit(frame);
        if on { words[i] |= m; } else { words[i] &= !m; }
    }

    pub fn reserve(&mut self, words: &mut [u64], frame: usize) -> Result<(), ()> {
        if frame >= self.frames || Self::is_set(words, frame) { return Err(()); }
        Self::set(words, frame, true);
        self.reserved += 1;
        Ok(())
    }

    /// Allocate one free frame, scanning from `hint`.  Returns frame index.
    pub fn alloc(&mut self, words: &mut [u64], hint: usize) -> Option<usize> {
        if self.frames == 0 { return None; }
        for n in 0..self.frames {
            let f = (hint + n) % self.frames;
            if !Self::is_set(words, f) {
                Self::set(words, f, true);
                self.allocated += 1;
                return Some(f);
            }
        }
        None
    }

    pub fn free(&mut self, words: &mut [u64], frame: usize) -> Result<(), ()> {
        if frame == 0 || frame >= self.frames { return Err(()); }
        if !Self::is_set(words, frame) { return Err(()); }
        Self::set(words, frame, false);
        self.allocated = self.allocated.saturating_sub(1);
        Ok(())
    }

    pub fn free_count(&self) -> usize {
        self.frames - self.allocated - self.reserved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pmm(frames: usize) -> (Pmm, Vec<u64>) {
        let mut p = Pmm::new(frames);
        let mut w = vec![0u64; frames.div_ceil(BITS)];
        p.init(&mut w).unwrap();
        (p, w)
    }

    #[test]
    fn frame_zero_reserved() {
        let (mut p, mut w) = pmm(64);
        assert!(Pmm::is_set(&w, 0));
        assert_eq!(p.reserved, 1);
        assert_eq!(p.alloc(&mut w, 0), Some(1));
    }

    #[test]
    fn alloc_free_roundtrip() {
        let (mut p, mut w) = pmm(128);
        let f = p.alloc(&mut w, 0).unwrap();
        assert!(f > 0);
        assert_eq!(p.allocated, 1);
        p.free(&mut w, f).unwrap();
        assert_eq!(p.allocated, 0);
    }

    #[test]
    fn double_free_refused() {
        let (mut p, mut w) = pmm(64);
        let f = p.alloc(&mut w, 0).unwrap();
        p.free(&mut w, f).unwrap();
        assert!(p.free(&mut w, f).is_err());
    }

    #[test]
    fn zero_never_allocated() {
        let (mut p, mut w) = pmm(32);
        for _ in 0..10 {
            assert_ne!(p.alloc(&mut w, 0), Some(0));
        }
    }

    #[test]
    fn exhaustion_returns_none() {
        let (mut p, mut w) = pmm(4);
        assert!(p.alloc(&mut w, 0).is_some());
        assert!(p.alloc(&mut w, 0).is_some());
        assert!(p.alloc(&mut w, 0).is_some());
        assert!(p.alloc(&mut w, 0).is_none());
    }

    #[test]
    fn free_count_accounting() {
        let (mut p, mut w) = pmm(16);
        assert_eq!(p.free_count(), 15);
        p.alloc(&mut w, 0).unwrap();
        assert_eq!(p.free_count(), 14);
    }

    #[test]
    fn hint_wraps_around() {
        let (mut p, mut w) = pmm(8);
        p.reserve(&mut w, 1).unwrap();
        p.reserve(&mut w, 2).unwrap();
        let f = p.alloc(&mut w, 1).unwrap();
        assert_eq!(f, 3);
    }
}
