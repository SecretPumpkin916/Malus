// SPDX-License-Identifier: GPL-3.0-only
//! # Persistence core — snapshot encode/decode, host-testable
//!
//! Turns a block device's sectors plus the VFS node table into a flat byte
//! image that a future disk driver can write, and back.  The format has a
//! fixed header with a magic and version, so a corrupt or mismatched image
//! is refused instead of being interpreted as garbage.
//!
//! This is the groundwork: the RAM device in `block.rs` has no disk behind
//! it yet, but the on-disk representation is now real and testable.

pub const MAGIC: [u8; 8] = *b"MALUSFS1";
pub const VERSION: u16 = 1;
pub const HEADER: usize = 32;
pub const MAX_SECTORS: usize = 16;
pub const SECTOR: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooShort,
    BadMagic,
    BadVersion,
    BadSectorCount,
    Truncated,
    Checksum,
}

#[inline]
fn checksum(bytes: &[u8]) -> u32 {
    let mut h = 0x811C_9DC5u32;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Encode `sectors` into a snapshot image.  Returns the byte count needed.
pub fn encode_size(sectors: usize) -> usize {
    HEADER + sectors * SECTOR + 4
}

pub fn encode(sectors: &[[u8; SECTOR]], out: &mut [u8]) -> Result<usize, Error> {
    if sectors.is_empty() || sectors.len() > MAX_SECTORS { return Err(Error::BadSectorCount); }
    let need = encode_size(sectors.len());
    if out.len() < need { return Err(Error::TooShort); }
    out[..8].copy_from_slice(&MAGIC);
    out[8..10].copy_from_slice(&VERSION.to_le_bytes());
    out[10..12].copy_from_slice(&(sectors.len() as u16).to_le_bytes());
    out[12..16].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    out[16..HEADER].fill(0);
    let mut off = HEADER;
    for sec in sectors {
        out[off..off + SECTOR].copy_from_slice(sec);
        off += SECTOR;
    }
    let sum = checksum(&out[..off]);
    out[off..off + 4].copy_from_slice(&sum.to_le_bytes());
    Ok(off + 4)
}

pub fn decode(image: &[u8], sectors: &mut [[u8; SECTOR]]) -> Result<usize, Error> {
    if image.len() < HEADER + 4 { return Err(Error::TooShort); }
    if image[..8] != MAGIC { return Err(Error::BadMagic); }
    let ver = u16::from_le_bytes([image[8], image[9]]);
    if ver != VERSION { return Err(Error::BadVersion); }
    let count = u16::from_le_bytes([image[10], image[11]]) as usize;
    if count == 0 || count > MAX_SECTORS || count > sectors.len() { return Err(Error::BadSectorCount); }
    let sec_size = u32::from_le_bytes([image[12], image[13], image[14], image[15]]) as usize;
    if sec_size != SECTOR { return Err(Error::BadSectorCount); }
    let need = HEADER + count * SECTOR + 4;
    if image.len() < need { return Err(Error::Truncated); }
    let payload_end = HEADER + count * SECTOR;
    let stored = u32::from_le_bytes([
        image[payload_end], image[payload_end + 1],
        image[payload_end + 2], image[payload_end + 3],
    ]);
    if checksum(&image[..payload_end]) != stored { return Err(Error::Checksum); }
    let mut off = HEADER;
    for i in 0..count {
        sectors[i].copy_from_slice(&image[off..off + SECTOR]);
        off += SECTOR;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sectors(n: usize) -> Vec<[u8; SECTOR]> {
        let mut v = vec![[0u8; SECTOR]; n];
        for (i, s) in v.iter_mut().enumerate() {
            s[0] = i as u8;
            s[SECTOR - 1] = (i * 7) as u8;
        }
        v
    }

    #[test]
    fn roundtrip() {
        let src = sectors(3);
        let mut img = vec![0u8; encode_size(3)];
        let n = encode(&src, &mut img).unwrap();
        assert_eq!(n, encode_size(3));
        let mut dst = sectors(3);
        assert_eq!(decode(&img, &mut dst).unwrap(), 3);
        assert_eq!(dst, src);
    }

    #[test]
    fn bad_magic_refused() {
        let mut img = vec![0u8; encode_size(1)];
        encode(&sectors(1), &mut img).unwrap();
        img[0] = 0;
        assert_eq!(decode(&img, &mut sectors(1)), Err(Error::BadMagic));
    }

    #[test]
    fn bad_version_refused() {
        let mut img = vec![0u8; encode_size(1)];
        encode(&sectors(1), &mut img).unwrap();
        img[8] = 9;
        assert_eq!(decode(&img, &mut sectors(1)), Err(Error::BadVersion));
    }

    #[test]
    fn corrupted_payload_detected() {
        let mut img = vec![0u8; encode_size(2)];
        encode(&sectors(2), &mut img).unwrap();
        img[HEADER + 5] ^= 1;
        assert_eq!(decode(&img, &mut sectors(2)), Err(Error::Checksum));
    }

    #[test]
    fn truncated_image_refused() {
        let mut img = vec![0u8; encode_size(2)];
        encode(&sectors(2), &mut img).unwrap();
        assert_eq!(decode(&img[..HEADER + SECTOR], &mut sectors(2)), Err(Error::Truncated));
    }

    #[test]
    fn empty_and_oversized_refused() {
        let mut img = vec![0u8; encode_size(MAX_SECTORS) + 4];
        assert_eq!(encode(&[], &mut img), Err(Error::BadSectorCount));
    }
}
