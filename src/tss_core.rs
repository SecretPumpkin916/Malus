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
// `packed` is essential: x86-64 puts RSP0 at byte offset 4, immediately
// after the 4-byte previous-task-link field.  Plain `#[repr(C)]` inserts
// four bytes of alignment padding there, so the CPU would read a garbage
// RSP0 and a ring-3 interrupt would die with #SS -> #DF before ever reaching
// the handler.  The trailing bytes bring the packed image to SDM's 104.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Tss {
    reserved0: u32,       // 0..4
    pub rsp0: u64,        // 4..12
    pub rsp1: u64,        // 12..20
    pub rsp2: u64,        // 20..28
    /// IST entries are 1-based in the gate descriptor; index 0 here is IST1.
    pub ist: [u64; 7],    // 28..84
    reserved1: u64,       // 84..92
    reserved2: u16,       // 92..94
    pub iomap_base: u16,  // 94..96
    reserved3: [u8; 8],   // 96..104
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
            reserved3: [0; 8],
        }
    }

    pub const fn size() -> usize {
        core::mem::size_of::<Self>()
    }

    pub fn set_ist(&mut self, slot: usize, rsp: u64) -> bool {
        if slot == 0 || slot > 7 {
            return false;
        }
        let ptr = core::ptr::addr_of_mut!(self.ist[slot - 1]);
        unsafe { core::ptr::write_unaligned(ptr, rsp) };
        true
    }
}

/// Build a 64-bit system-segment descriptor for a TSS at `base` with the
/// given `limit`.  Type 0x9 = available 64-bit TSS, present, DPL 0.
///
/// Intel SDM Vol.3A, Figure 4-10 ("64-bit TSS Descriptor"): the descriptor
/// occupies two consecutive GDT slots, but the fields are NOT a linear split
/// of the 64-bit base.  Low qword:
///   bits  0..15  limit[15:0]
///   bits 16..31  base[15:0]
///   bits 32..39  base[23:16]
///   bits 40..43  type (0x9 = available 64-bit TSS)
///   bit  44      S = 0 (system segment)
///   bits 45..46  DPL = 0
///   bit  47      P = 1
///   bits 48..51  limit[19:16]
///   bits 52..55  reserved (0)
///   bits 56..63  base[31:24]
/// High qword:
///   bits  0..31  base[63:32]
///   bits 32..63  reserved (0)
///
/// Anything else makes `ltr` raise #GP(selector), which used to be blamed on
/// the emulator.  It was our encoding, not QEMU.
pub const fn tss_descriptor(base: u64, limit: u32) -> [u64; 2] {
    let low = (limit as u64 & 0xFFFF)                        // limit[15:0]
        | ((base & 0xFFFF) << 16)                            // base[15:0]
        | (((base >> 16) & 0xFF) << 32)                      // base[23:16]
        | (0x9 << 40)                                        // type: available 64-bit TSS
        | (1 << 47)                                          // present, S=0, DPL=0
        | ((((limit >> 16) as u64) & 0xF) << 48)             // limit[19:16]
        | (((base >> 24) & 0xFF) << 56);                     // base[31:24]
    let high = (base >> 32) & 0xFFFF_FFFF;                   // base[63:32]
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
    fn rsp0_sits_at_sdm_offset_four() {
        // The CPU reads RSP0 from byte 4.  A #[repr(C)] layout inserts four
        // padding bytes after reserved0 and moves it to 8 — the classic bug
        // that turns a ring-3 interrupt into #SS -> #DF.
        let mut t = Tss::new(0x1122_3344_5566_7788);
        let base = core::ptr::addr_of_mut!(t) as *mut u8;
        let mut bytes = [0u8; 8];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = unsafe { core::ptr::read(base.add(4 + i)) };
        }
        assert_eq!(u64::from_le_bytes(bytes), 0x1122_3344_5566_7788);
    }

    #[test]
    fn rsp0_and_ist_are_set() {
        let mut t = Tss::new(0x20_0000);
        let rsp0 = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(t.rsp0)) };
        assert_eq!(rsp0, 0x20_0000);
        assert!(t.set_ist(1, 0x21_0000));
        let ist1 = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(t.ist[0])) };
        assert_eq!(ist1, 0x21_0000);
        assert!(!t.set_ist(0, 1), "IST is 1-based");
        assert!(!t.set_ist(8, 1));
    }

    #[test]
    fn descriptor_encodes_sdm_64bit_tss_layout() {
        // base = 0x20_3000, limit = 103 (a 104-byte TSS)
        let d = tss_descriptor(0x20_3000, 103);
        let (lo, hi) = (d[0], d[1]);
        assert_eq!(lo & 0xFFFF, 103, "limit[15:0]");
        assert_eq!((lo >> 16) & 0xFFFF, 0x3000, "base[15:0]");
        assert_eq!((lo >> 32) & 0xFF, 0x20, "base[23:16]");
        assert_eq!((lo >> 40) & 0xF, 0x9, "type: available 64-bit TSS");
        assert_eq!((lo >> 44) & 0x1, 0, "S must be 0 for a system segment");
        assert_eq!((lo >> 45) & 0x3, 0, "DPL 0");
        assert_eq!((lo >> 47) & 0x1, 1, "present");
        assert_eq!((lo >> 48) & 0xF, 0, "limit[19:16]");
        assert_eq!((lo >> 56) & 0xFF, 0, "base[31:24]");
        assert_eq!(hi & 0xFFFF_FFFF, 0, "base[63:32]");
        assert_eq!(hi >> 32, 0, "high qword upper half reserved");
    }

    #[test]
    fn descriptor_scatters_high_base_and_limit_correctly() {
        // A base above 4 GiB and a limit with high nibble set exercise every
        // scattered field at once; the old encoding failed all of them.
        let d = tss_descriptor(0x0000_00FF_AABB_CCDD, 0x1_ABCD);
        let (lo, hi) = (d[0], d[1]);
        assert_eq!(lo & 0xFFFF, 0xABCD);
        assert_eq!((lo >> 16) & 0xFFFF, 0xCCDD);
        assert_eq!((lo >> 32) & 0xFF, 0xBB);
        assert_eq!((lo >> 56) & 0xFF, 0xAA);
        assert_eq!((lo >> 48) & 0xF, 0x1);
        assert_eq!(hi, 0xFF);
    }

    #[test]
    fn selector_encodes_slot_index() {
        assert_eq!(selector(5), 0x28);
        assert_eq!(selector(6), 0x30);
    }
}
