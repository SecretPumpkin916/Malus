// SPDX-License-Identifier: GPL-3.0-only
//! Pure TSS / descriptor logic — host-testable.
//!
//! A ring-3 interrupt or exception must land on a kernel stack.  Without a
//! TSS the CPU keeps the user RSP and the handler corrupts the user page —
//! the classic double-fault.  This module builds the 64-bit TSS image and its
//! GDT system descriptor; only RSP0 and the IST slots we actually use are
//! populated.  Hardware task switching is deliberately not used.

/// x86-64 TSS.  The fields the CPU reads on a privilege change are RSP0 and
/// IST[0..6]; everything else exists to keep the layout correct.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Tss {
    reserved0: u32,
    pub rsp0: u64,
    pub rsp1: u64,
    pub rsp2: u64,
    /// IST entries are 1-based in the gate descriptor; index 0 here is IST1.
    pub ist: [u64; 7],
    reserved1: u64,
    reserved2: u16,
    pub iomap_base: u16,
}

impl Tss {
    pub const fn new(rsp0: u64) -> Self {
        Self {
            reserved0: 0,
            rsp0,
            rsp1: 0,
            rsp2: 0,
            ist: [0; 7],
            reserved1: 0,
            reserved2: 0,
            iomap_base: 0,
        }
    }

    pub const fn size() -> usize {
        core::mem::size_of::<Self>()
    }

    pub fn set_ist(&mut self, slot: usize, rsp: u64) -> bool {
        if slot == 0 || slot > 7 {
            return false;
        }
        self.ist[slot - 1] = rsp;
        true
    }
}

/// Build a 64-bit system-segment descriptor for a TSS at `base` with the
/// given `limit`.  Type 0x9 = available 64-bit TSS, present, DPL 0.
/// The descriptor occupies two 8-byte GDT slots (little-endian halves).
pub const fn tss_descriptor(base: u64, limit: u16) -> [u64; 2] {
    let low = (limit as u64)
        | ((base & 0xFFFF_FFFF) << 32);
    // qword1 layout: base[63:32] in bits 0..31, limit[19:16] in 32..35,
    // type 0x9 in 40..43, present in 47, limit[16:19] high nibble at 48..51,
    // base[63:56] in 56..63.
    let high = ((base >> 32) & 0xFFFF_FFFF)
        | ((((limit as u32) >> 16) as u64 & 0xF) << 32) // limit[19:16]
        | (0x9 << 40)                          // type: available 64-bit TSS
        | (1 << 47)                            // present
        | ((base & 0xFF00_0000_0000_0000));    // base[63:56]
    [low, high]
}

/// Selector for a GDT slot.  RPL 0, no table indirection.
pub const fn selector(index: usize) -> u16 {
    (index as u16) << 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tss_layout_is_104_bytes() {
        assert_eq!(Tss::size(), 104);
    }

    #[test]
    fn rsp0_and_ist_are_set() {
        let mut t = Tss::new(0x20_0000);
        assert_eq!(t.rsp0, 0x20_0000);
        assert!(t.set_ist(1, 0x21_0000));
        assert_eq!(t.ist[0], 0x21_0000);
        assert!(!t.set_ist(0, 1), "IST is 1-based");
        assert!(!t.set_ist(8, 1));
    }

    #[test]
    fn descriptor_encodes_base_limit_and_type() {
        let d = tss_descriptor(0x20_3000, 103);
        assert_eq!(d[0] & 0xFFFF, 103);
        assert_eq!(d[0] >> 32, 0x20_3000);
        assert_eq!((d[1] >> 40) & 0xF, 0x9);
        assert_ne!(d[1] & (1 << 47), 0, "present bit");
    }

    #[test]
    fn selector_encodes_slot_index() {
        assert_eq!(selector(5), 0x28);
        assert_eq!(selector(6), 0x30);
    }
}
