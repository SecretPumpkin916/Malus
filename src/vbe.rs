// SPDX-License-Identifier: GPL-3.0-only
//! # VBE linear framebuffer.
//!
//! The BIOS stage-1 bootloader programs VBE 2.0 mode 0x105
//! (1024x768, 8 bits per pixel) before leaving real mode and publishes a
//! small parameter block at physical address 0x5000:
//!
//! ```text
//! 0x5000  magic   u32  = 0xCAFEBABE
//! 0x5004  lfb     u32  physical base of the linear framebuffer
//! 0x5008  pitch   u16  bytes per scanline (>= width, could be padded)
//! 0x500A  width   u16
//! 0x500C  height  u16
//! ```
//!
//! Eight bits per pixel means one byte per pixel: the same palette indices
//! Cider's `gfx_core` uses.  Unlike VGA mode 13h there are no memory planes
//! to configure, so a plain linear write produces the colour we expect —
//! this is the path that sidesteps the historical QEMU striping problem.
//!
//! The parser (`parse`) is pure and host-testable; only `Framebuffer::put`
//! and `fill` touch hardware, and they are `unsafe` because they write to
//! caller-supplied physical memory.

/// Magic the bootloader writes to signal a valid VBE handshake.
pub const MAGIC: u32 = 0xCAFE_BABE;

/// Physical address of the parameter block published by stage-1.
pub const PARAM_ADDR: usize = 0x5000;

/// Size of the parameter block in bytes.
pub const PARAM_SIZE: usize = 14;

/// A decoded VBE parameter block.  Host-testable: no hardware access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub lfb: u32,
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}

/// Parse a raw parameter block.  Returns `None` on a bad magic, a zero
/// framebuffer, or geometry that cannot address a pixel — exactly the
/// checks that matter when the block came from firmware.
pub fn parse(raw: &[u8; PARAM_SIZE]) -> Option<Info> {
    let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if magic != MAGIC {
        return None;
    }
    let lfb = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let pitch = u16::from_le_bytes([raw[8], raw[9]]) as usize;
    let width = u16::from_le_bytes([raw[10], raw[11]]) as usize;
    let height = u16::from_le_bytes([raw[12], raw[13]]) as usize;
    if lfb == 0 || pitch == 0 || width == 0 || height == 0 {
        return None;
    }
    // pitch == width is the common case; a larger pitch is legal row
    // padding, a smaller one is malformed (rows would overlap).
    if pitch < width {
        return None;
    }
    Some(Info { lfb, pitch, width, height })
}

/// Read the parameter block the bootloader left at `PARAM_ADDR`.
///
/// # Safety
/// Only call once the identity mapping covers `PARAM_ADDR` (it does: the
/// boot stub maps the first 1 GiB).  Reading 14 bytes of low memory is
/// otherwise side-effect free.
pub unsafe fn read_params() -> Option<Info> {
    let p = PARAM_ADDR as *const u8;
    let mut raw = [0u8; PARAM_SIZE];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = p.add(i).read_volatile();
    }
    parse(&raw)
}

/// A view over a linear 8bpp framebuffer.  `pitch` may exceed `width`:
/// row `y` starts at `y * pitch`, never at `y * width`.
pub struct Framebuffer {
    pub info: Info,
}

impl Framebuffer {
    pub const fn new(info: Info) -> Self {
        Self { info }
    }

    /// Offset of a pixel in the linear buffer.  `None` when out of bounds.
    pub fn offset(&self, x: usize, y: usize) -> Option<usize> {
        if x >= self.info.width || y >= self.info.height {
            return None;
        }
        Some(y * self.info.pitch + x)
    }

    /// Byte offset for a host-side buffer test (same math, no hardware).
    pub fn host_offset(info: Info, x: usize, y: usize) -> Option<usize> {
        Self::new(info).offset(x, y)
    }

    /// Write one pixel.
    ///
    /// # Safety
    /// `info.lfb` must point to `pitch * height` writable bytes of memory
    /// that are identity-mapped in the current page tables.
    pub unsafe fn put(&self, x: usize, y: usize, colour: u8) -> Option<()> {
        let off = self.offset(x, y)?;
        (self.info.lfb as *mut u8).add(off).write_volatile(colour);
        Some(())
    }

    /// Fill a rectangle with a solid colour.
    ///
    /// # Safety
    /// Same requirement as `put`.  Coordinates are clamped by `offset`.
    pub unsafe fn fill(&self, x0: usize, y0: usize, w: usize, h: usize, colour: u8) {
        for y in y0..y0.saturating_add(h) {
            for x in x0..x0.saturating_add(w) {
                let _ = self.put(x, y, colour);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_ok() -> [u8; PARAM_SIZE] {
        let mut r = [0u8; PARAM_SIZE];
        r[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        r[4..8].copy_from_slice(&0xE000_0000u32.to_le_bytes());
        r[8..10].copy_from_slice(&1024u16.to_le_bytes());
        r[10..12].copy_from_slice(&1024u16.to_le_bytes());
        r[12..14].copy_from_slice(&768u16.to_le_bytes());
        r
    }

    #[test]
    fn parses_valid_block() {
        let info = parse(&raw_ok()).unwrap();
        assert_eq!(info.lfb, 0xE000_0000);
        assert_eq!(info.pitch, 1024);
        assert_eq!(info.width, 1024);
        assert_eq!(info.height, 768);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut r = raw_ok();
        r[0] = 0;
        assert_eq!(parse(&r), None);
    }

    #[test]
    fn rejects_zero_lfb() {
        let mut r = raw_ok();
        r[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse(&r), None);
    }

    #[test]
    fn rejects_zero_geometry() {
        let mut r = raw_ok();
        r[10..12].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse(&r), None);
    }

    #[test]
    fn rejects_pitch_smaller_than_width() {
        let mut r = raw_ok();
        r[8..10].copy_from_slice(&800u16.to_le_bytes());
        assert_eq!(parse(&r), None);
    }

    #[test]
    fn offset_uses_pitch_not_width() {
        let info = Info { lfb: 0xE000_0000, pitch: 1280, width: 1024, height: 768 };
        assert_eq!(Framebuffer::host_offset(info, 0, 0), Some(0));
        assert_eq!(Framebuffer::host_offset(info, 5, 2), Some(2 * 1280 + 5));
        assert_eq!(Framebuffer::host_offset(info, 1024, 0), None);
        assert_eq!(Framebuffer::host_offset(info, 0, 768), None);
    }

    #[test]
    fn padded_pitch_rows_do_not_overlap() {
        let info = Info { lfb: 0, pitch: 2048, width: 1024, height: 4 };
        let a = Framebuffer::host_offset(info, 100, 1).unwrap();
        let b = Framebuffer::host_offset(info, 100, 2).unwrap();
        assert_eq!(b - a, 2048, "row stride must be pitch, not width");
    }
}
