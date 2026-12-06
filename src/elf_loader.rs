// SPDX-License-Identifier: GPL-3.0-only
//! # ELF loader — from bytes in the filesystem to runnable user code
//!
//! `elf_core` parses ELF64 headers and segments; this module turns that
//! description into an image placed at a destination base.  It is policy,
//! not hardware: host tests copy into a Vec, the kernel copies into the
//! user page frame.  The same source validates both.
//!
//! Scope: ET_EXEC, x86_64, up to 4 PT_LOAD segments, flat vaddr mapping with
//! a caller-supplied `vaddr -> destination offset` translation.  The shell's
//! programs are static position-dependent images at 0x4000_0000, so a simple
//! base subtraction is enough — no relocation, no dynamic linker.

use crate::elf_core::{self, Header, Segment};

pub const MAX_SEGMENTS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Elf(elf_core::Error),
    BadVaddr,
    Overflow,
    NoSegments,
    EntryOutsideImage,
    TargetTooSmall,
}

impl From<elf_core::Error> for Error {
    fn from(e: elf_core::Error) -> Self { Error::Elf(e) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub entry: u64,
    pub bytes: usize,
    pub segments: usize,
}

/// Copy ELF segments into a destination buffer.
///
/// * `image` — raw ELF bytes (from VFS read).
/// * `base` — lowest segment vaddr; subtracted from each segment vaddr to
///   get the destination offset.
/// * `dst` — caller-owned destination (host Vec slice or user page memory).
pub fn load(image: &[u8], base: u64, dst: &mut [u8]) -> Result<Loaded, Error> {
    let header: Header = elf_core::parse_header(image)?;
    let segs = elf_core::load_segments(image, MAX_SEGMENTS)?;

    let mut count = 0usize;
    let mut max_end = 0usize;
    let mut entry_in = false;

    for seg in segs.iter().flatten() {
        let s: Segment = *seg;
        if s.vaddr < base { return Err(Error::BadVaddr); }
        let off = (s.vaddr - base) as usize;
        let end = off.checked_add(s.filesz).ok_or(Error::Overflow)?;
        if s.filesz > dst.len().saturating_sub(off) { return Err(Error::TargetTooSmall); }
        let src_end = s.offset.checked_add(s.filesz).ok_or(Error::Overflow)?;
        if src_end > image.len() { return Err(Error::Elf(elf_core::Error::SegmentOutOfBounds)); }
        dst[off..end].copy_from_slice(&image[s.offset..src_end]);
        if header.entry >= s.vaddr && header.entry < s.vaddr.saturating_add(s.filesz as u64) {
            entry_in = true;
        }
        max_end = max_end.max(end);
        count += 1;
    }

    if count == 0 { return Err(Error::NoSegments); }
    if !entry_in { return Err(Error::EntryOutsideImage); }
    Ok(Loaded {
        entry: header.entry - base,
        bytes: max_end,
        segments: count,
    })
}

/// Convenience for the flat single-page case: entry offset must fit in a
/// page and the image must not exceed it.
pub fn load_page(image: &[u8], base: u64, page: &mut [u8; 4096]) -> Result<Loaded, Error> {
    load(image, base, page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elf(code: &[u8], vaddr: u64, entry: u64) -> [u8; 512] {
        elf_core::build_image(code, vaddr, entry)
    }

    #[test]
    fn loads_built_image_into_page() {
        let img = elf(b"\x90\x90\xc3", 0x4000_0000, 0x4000_0000);
        let mut page = [0u8; 4096];
        let r = load_page(&img, 0x4000_0000, &mut page).unwrap();
        assert_eq!(r.entry, 0);
        assert_eq!(r.bytes, 3);
        assert_eq!(r.segments, 1);
        assert_eq!(&page[..3], b"\x90\x90\xc3");
    }

    #[test]
    fn entry_at_middle_is_rebased() {
        let code = [0x90u8; 16];
        let img = elf(&code, 0x4000_0000, 0x4000_0008);
        let mut page = [0u8; 4096];
        let r = load_page(&img, 0x4000_0000, &mut page).unwrap();
        assert_eq!(r.entry, 8);
    }

    #[test]
    fn rejects_non_elf() {
        let mut page = [0u8; 4096];
        assert_eq!(load_page(b"not an elf at all", 0, &mut page),
                   Err(Error::Elf(elf_core::Error::TooShort)));
    }

    #[test]
    fn rejects_bad_entry() {
        let img = elf(b"\x90", 0x4000_0000, 0x5000_0000);
        let mut page = [0u8; 4096];
        assert_eq!(load_page(&img, 0x4000_0000, &mut page),
                   Err(Error::EntryOutsideImage));
    }

    #[test]
    fn rejects_small_target() {
        let img = elf(&[0x90u8; 200], 0x4000_0000, 0x4000_0000);
        let mut small = [0u8; 64];
        assert_eq!(load(&img, 0x4000_0000, &mut small), Err(Error::TargetTooSmall));
    }

    #[test]
    fn rejects_segment_below_base() {
        let img = elf(b"\x90", 0x4000_0000, 0x4000_0000);
        let mut page = [0u8; 4096];
        assert_eq!(load_page(&img, 0x4000_1000, &mut page), Err(Error::BadVaddr));
    }

    #[test]
    fn loader_is_idempotent() {
        // Loading twice into the same page must produce the same result —
        // no hidden state, safe for repeated exec.
        let code = b"\x48\x31\xc0\xc3";
        let img = elf(code, 0x4000_0000, 0x4000_0000);
        let mut page = [0u8; 4096];
        let a = load_page(&img, 0x4000_0000, &mut page).unwrap();
        let b = load_page(&img, 0x4000_0000, &mut page).unwrap();
        assert_eq!(a, b);
        assert_eq!(&page[..4], code);
    }
}
