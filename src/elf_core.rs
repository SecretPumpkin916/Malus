// SPDX-License-Identifier: GPL-3.0-only
//! # ELF64 loader — pure parsing logic
//!
//! Validates an ELF64 little-endian executable and extracts its loadable
//! segments.  No allocator, no architecture state: the loader hands back
//! (source offset, target vaddr, size, writable) tuples and the glue copies
//! bytes into the process's pages.  Malformed input is rejected at the first
//! inconsistent field — never repaired, never guessed.
//!
//! This is deliberately a *real* parser, not a stub: a hand-built ELF image
//! in the kernel is parsed byte-for-byte the same way a disk-loaded one would
//! be.

pub const ET_EXEC: u16 = 2;
pub const EM_X86_64: u16 = 62;
pub const PT_LOAD: u32 = 1;

pub const EHDR_SIZE: usize = 64;
pub const PHDR_SIZE: usize = 56;

pub const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
pub const ELFCLASS64: u8 = 2;
pub const ELFDATA2LSB: u8 = 1;
pub const EV_CURRENT: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooShort,
    BadMagic,
    Not64Bit,
    NotLittleEndian,
    BadVersion,
    NotExecutable,
    WrongMachine,
    BadHeaderSize,
    BadProgramHeaderSize,
    NoProgramHeaders,
    SegmentOutOfBounds,
    BadAlignment,
    TooManySegments,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub offset: usize,
    pub vaddr: u64,
    pub filesz: usize,
    pub memsz: usize,
    pub writable: bool,
}

#[inline]
fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([
        b[o], b[o + 1], b[o + 2], b[o + 3],
        b[o + 4], b[o + 5], b[o + 6], b[o + 7],
    ])
}

/// Header fields we actually consult.  The first program header is at
/// `phoff`, there are `phnum` of them, and execution starts at `entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub entry: u64,
    pub phoff: usize,
    pub phnum: usize,
}

pub fn parse_header(image: &[u8]) -> Result<Header, Error> {
    if image.len() < EHDR_SIZE { return Err(Error::TooShort); }
    if image[..4] != ELF_MAGIC { return Err(Error::BadMagic); }
    if image[4] != ELFCLASS64 { return Err(Error::Not64Bit); }
    if image[5] != ELFDATA2LSB { return Err(Error::NotLittleEndian); }
    if image[6] != EV_CURRENT { return Err(Error::BadVersion); }
    if u16le(image, 16) != ET_EXEC { return Err(Error::NotExecutable); }
    if u16le(image, 18) != EM_X86_64 { return Err(Error::WrongMachine); }
    if u16le(image, 52) as usize != EHDR_SIZE { return Err(Error::BadHeaderSize); }
    if u16le(image, 54) as usize != PHDR_SIZE { return Err(Error::BadProgramHeaderSize); }
    let phnum = u16le(image, 56) as usize;
    if phnum == 0 { return Err(Error::NoProgramHeaders); }
    Ok(Header {
        entry: u64le(image, 24),
        phoff: u64le(image, 32) as usize,
        phnum,
    })
}

/// Extract loadable segments.  `max` caps how many the caller can handle.
pub fn load_segments(image: &[u8], max: usize) -> Result<[Option<Segment>; 8], Error> {
    let h = parse_header(image)?;
    if h.phnum > max { return Err(Error::TooManySegments); }
    if h.phnum > 8 { return Err(Error::TooManySegments); }
    let end = h.phoff.checked_add(h.phnum.saturating_mul(PHDR_SIZE))
        .ok_or(Error::SegmentOutOfBounds)?;
    if end > image.len() { return Err(Error::SegmentOutOfBounds); }

    let mut out = [None; 8];
    let mut n = 0;
    for i in 0..h.phnum {
        let p = h.phoff + i * PHDR_SIZE;
        if u32le(image, p) != PT_LOAD { continue; }
        let offset = u64le(image, p + 8) as usize;
        let vaddr = u64le(image, p + 16);
        let filesz = u64le(image, p + 32) as usize;
        let memsz = u64le(image, p + 40) as usize;
        let align = u64le(image, p + 48);
        let flags = u32le(image, p + 4);
        if align > 1 && (align & (align - 1)) != 0 { return Err(Error::BadAlignment); }
        if filesz > memsz || offset.checked_add(filesz).map_or(true, |e| e > image.len()) {
            return Err(Error::SegmentOutOfBounds);
        }
        out[n] = Some(Segment {
            offset, vaddr, filesz, memsz,
            writable: flags & 2 != 0,
        });
        n += 1;
    }
    if n == 0 { return Err(Error::NoProgramHeaders); }
    Ok(out)
}

/// Build a minimal but valid ELF64 executable: one PT_LOAD segment containing
/// `code`, mapped at `vaddr`, with `entry` as the start address.  Used by the
/// kernel demo to exercise the parser on a real byte image.
pub fn build_image(code: &[u8], vaddr: u64, entry: u64) -> [u8; 512] {
    let mut b = [0u8; 512];
    b[..4].copy_from_slice(&ELF_MAGIC);
    b[4] = ELFCLASS64;
    b[5] = ELFDATA2LSB;
    b[6] = EV_CURRENT;
    b[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
    b[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
    b[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
    b[24..32].copy_from_slice(&entry.to_le_bytes());
    b[32..40].copy_from_slice(&(EHDR_SIZE as u64).to_le_bytes()); // e_phoff
    b[52..54].copy_from_slice(&(EHDR_SIZE as u16).to_le_bytes());
    b[54..56].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
    b[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
    let p = EHDR_SIZE;
    b[p..p + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
    b[p + 4..p + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R|PF_X
    b[p + 8..p + 16].copy_from_slice(&((EHDR_SIZE + PHDR_SIZE) as u64).to_le_bytes());
    b[p + 16..p + 24].copy_from_slice(&vaddr.to_le_bytes());
    b[p + 24..p + 32].copy_from_slice(&vaddr.to_le_bytes());
    let len = code.len().min(512 - EHDR_SIZE - PHDR_SIZE);
    b[p + 32..p + 40].copy_from_slice(&(len as u64).to_le_bytes());
    b[p + 40..p + 48].copy_from_slice(&(len as u64).to_le_bytes());
    b[p + 48..p + 56].copy_from_slice(&1u64.to_le_bytes()); // align 1
    let off = EHDR_SIZE + PHDR_SIZE;
    b[off..off + len].copy_from_slice(&code[..len]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_output_parses() {
        let image = build_image(b"\x90\x90\xC3", 0x40_0000, 0x40_0040);
        let h = parse_header(&image).unwrap();
        assert_eq!(h.entry, 0x40_0040);
        assert_eq!(h.phoff, EHDR_SIZE);
        assert_eq!(h.phnum, 1);
        let segs = load_segments(&image, 8).unwrap();
        let s = segs[0].unwrap();
        assert_eq!(s.vaddr, 0x40_0000);
        assert_eq!(s.filesz, 3);
        assert!(!s.writable);
    }

    #[test]
    fn rejects_corrupted_magic() {
        let mut image = build_image(b"\x90", 0x40_0000, 0x40_0000);
        image[0] = 0;
        assert_eq!(parse_header(&image), Err(Error::BadMagic));
    }

    #[test]
    fn rejects_short_input() {
        assert_eq!(parse_header(&[0u8; 10]), Err(Error::TooShort));
    }

    #[test]
    fn rejects_non_executable() {
        let mut image = build_image(b"\x90", 0, 0);
        image[16] = 3; // ET_DYN
        assert_eq!(parse_header(&image), Err(Error::NotExecutable));
    }

    #[test]
    fn rejects_truncated_program_headers() {
        let mut image = build_image(b"\x90", 0, 0);
        image[56] = 9; // claim 9 phdrs, only 1 present
        assert_eq!(load_segments(&image, 8), Err(Error::TooManySegments));
    }

    #[test]
    fn rejects_segment_past_eof() {
        let mut image = build_image(b"\x90", 0, 0);
        let p = EHDR_SIZE;
        image[p + 32..p + 40].copy_from_slice(&5000u64.to_le_bytes());
        assert_eq!(load_segments(&image, 8), Err(Error::SegmentOutOfBounds));
    }
}
