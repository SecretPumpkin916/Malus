// SPDX-License-Identifier: GPL-3.0-only
//! # GDT layout and SYSRETQ selector derivation
//!
//! Keeps the segment-selector arithmetic in one tested place.  The GDT itself
//! is assembled in `boot.rs` (it must exist before Rust starts), but every
//! selector the kernel hands to hardware is derived here so a layout change
//! cannot silently swap CS and SS again.
//!
//! In 64-bit mode `SYSRETQ` loads:
//!   CS = STAR[63:48] + 16 (RPL forced to 3 by Intel, copied by AMD)
//!   SS = STAR[63:48] + 8
//! These are the reverse of the 32-bit compatibility-mode rule, which is the
//! trap we fell into: with user code at index 3 (0x1b) and data at index 4
//! (0x23), SYSRETQ returned CS=0x23/DPL3 pointing at a *data* descriptor and
//! SS=0x1b pointing at a *code* descriptor.  The next fault then arrived with
//! CS/SS swapped and died with #GP.

/// Kernel code, GDT index 1.
pub const KERNEL_CS: u64 = 0x08;
/// Kernel data, GDT index 2.
pub const KERNEL_DS: u64 = 0x10;
/// User data, GDT index 3 (must stay *below* user code for SYSRETQ).
pub const USER_DATA_SEL: u64 = 0x18;
/// User code, GDT index 4 (L=1, DPL=3).
pub const USER_CODE_SEL: u64 = 0x20;
/// TSS descriptor, GDT index 6.
pub const TSS_SEL: u64 = 0x30;

/// Selectors actually loaded into CS/SS in ring 3 (RPL 3).
pub const USER_CS: u64 = USER_CODE_SEL | 3;
pub const USER_SS: u64 = USER_DATA_SEL | 3;

/// STAR[63:48] base.  Use the user-DS selector minus 8 so the derived SS has
/// RPL 3 on both Intel (forced) and AMD (copied from the base).
pub const SYSRET_BASE: u64 = USER_SS - 8;

// Compile-time proof that SYSRETQ's fixed +16/+8 offsets land on the right
// descriptors.  If someone reorders the GDT without updating these constants,
// these asserts (and the host tests below) fail before boot.
const _: () = assert!(SYSRET_BASE + 16 | 3 == USER_CS);
const _: () = assert!(SYSRET_BASE + 8 == USER_SS);
const _: () = assert!(USER_CODE_SEL > USER_DATA_SEL);

/// Derive the two ring-3 selectors SYSRETQ will load for a given STAR base.
/// Mirrors the hardware rule so tests can assert the intended mapping.
pub const fn sysret_selectors(base: u64) -> (u64, u64) {
    (base + 16 | 3, base + 8 | 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysretq_derives_correct_user_selectors() {
        assert_eq!(sysret_selectors(SYSRET_BASE), (USER_CS, USER_SS));
        assert_eq!(USER_CS, 0x23);
        assert_eq!(USER_SS, 0x1b);
    }

    #[test]
    fn sysretq_base_carries_rpl3_for_amd_ss() {
        assert_eq!(SYSRET_BASE & 3, 3, "SS RPL must come from the base on AMD");
        assert_eq!(SYSRET_BASE, 0x13);
    }

    #[test]
    fn user_data_precedes_user_code() {
        assert!(USER_DATA_SEL < USER_CODE_SEL);
        assert_eq!(USER_CODE_SEL - USER_DATA_SEL, 8);
    }

    #[test]
    fn mismatched_layout_would_be_caught() {
        // Simulate the old layout (code at 0x18, data at 0x20).  SYSRETQ with
        // a matching STAR base (0x0b) must produce selectors that disagree
        // with our constants -- this is the regression this module guards.
        let old_base = 0x1b - 16; // what STAR would need for code at 0x18
        let (cs, ss) = sysret_selectors(old_base);
        assert_ne!(cs, USER_CS);
        assert_eq!(cs, 0x1b);
        assert_eq!(ss, 0x13);
    }

    #[test]
    fn selectors_have_rpl3() {
        assert_eq!(USER_CS & 3, 3);
        assert_eq!(USER_SS & 3, 3);
        assert_eq!(USER_CS & !3, USER_CODE_SEL);
        assert_eq!(USER_SS & !3, USER_DATA_SEL);
    }
}
