// SPDX-License-Identifier: GPL-3.0-only
//! # Page-fault classification — pure, host-testable
//!
//! The x86-64 #PF error code carries five independent flags.  This module
//! turns that word plus the faulting address (CR2) into a decision, with no
//! registers, no page tables and no globals.  The kernel glue in `pf.rs`
//! executes the decision; tests here replay it on the host.
//!
//! Policy (deliberately narrow — this is an infrastructure demo, not a VMM):
//!   - only NOT-present faults (P=0) are candidates;
//!   - supervisor faults in the high-half demand region map as kernel pages;
//!   - ring-3 faults in the low-half user data window map as U/S=1 pages,
//!     writable only when the faulting access was a store;
//!   - ring-3 *write* faults in the COW window (a present, read-only page with
//!     the PTE's software COW bit set) are copied into a private frame;
//!   - reserved-bit, protection and instruction-fetch faults are always
//!     rejected.
//! Everything else is a real bug and must reach the diagnostic handler.

/// Start of the high-half demand window: PML4[256], the first entry of the
/// canonical kernel half.  Two pages are reserved so a fault on one cannot
/// alias the other.
pub const DEMAND_BASE: u64 = 0xFFFF_8000_0000_0000;
pub const DEMAND_PAGES: usize = 2;
pub const DEMAND_END: u64 = DEMAND_BASE + (DEMAND_PAGES as u64) * 4096;

/// Start of the low-half user demand window.  The boot mappings install five
/// user pages at `0x4000_0000 .. 0x4000_4FFF`; these two pages sit just past
/// them and are deliberately left non-present so ring 3 can fault them in.
pub const USER_DEMAND_BASE: u64 = 0x0000_0000_4000_5000;
pub const USER_DEMAND_PAGES: usize = 2;
pub const USER_DEMAND_END: u64 = USER_DEMAND_BASE + (USER_DEMAND_PAGES as u64) * 4096;

/// The COW window: one page at `0x4000_7000` prepared as a shared, read-only
/// mapping whose PTE carries the software COW bit.  A ring-3 store here is a
/// legitimate copy-on-write request, not a protection violation.
pub const USER_COW_BASE: u64 = 0x0000_0000_4000_7000;
pub const USER_COW_END: u64 = USER_COW_BASE + 4096;

/// Software-only bit in an x86-64 PTE (bit 9, AVL0).  Hardware ignores it; we
/// use it to mark a present-but-read-only user page as copy-on-write.
pub const PTE_COW: u64 = 1 << 9;

/// #PF error-code bits (Intel SDM Vol.3 §4.7).
pub const PF_P: u64 = 1 << 0;     // 0 = not-present, 1 = protection violation
pub const PF_W: u64 = 1 << 1;     // 0 = read, 1 = write
pub const PF_U: u64 = 1 << 2;     // 0 = supervisor, 1 = user
pub const PF_RSVD: u64 = 1 << 3;  // reserved-bit violation
pub const PF_ID: u64 = 1 << 4;    // instruction fetch

/// Why a fault was refused.  Kept distinct so the kernel can log the reason
/// instead of a generic "unhandled".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    OutsideRegion,
    ProtectionViolation,
    ReservedBit,
    UserAccess,
    InstructionFetch,
}

/// What the fault handler is allowed to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// A supervisor fault in the high-half kernel window.
    DemandMap { page: u64, write: bool },
    /// A ring-3 fault in the low-half user window.  The mapping must be
    /// U/S=1 so the retry from CPL 3 can reach it.
    UserDemandMap { page: u64, write: bool, user: bool },
    /// A ring-3 store to a present, read-only COW page.  The glue copies the
    /// frame and rewrites this page's PTE before the instruction is retried.
    CowWrite { page: u64 },
    Reject(Reject),
}

/// Decode the error code into its five flags.  Pure bit extraction, useful
/// both to the classifier and to the diagnostic logger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code(pub u64);

impl Code {
    pub const fn present(self) -> bool { self.0 & PF_P != 0 }
    pub const fn write(self) -> bool { self.0 & PF_W != 0 }
    pub const fn user(self) -> bool { self.0 & PF_U != 0 }
    pub const fn reserved(self) -> bool { self.0 & PF_RSVD != 0 }
    pub const fn instruction(self) -> bool { self.0 & PF_ID != 0 }
}

/// Decide what to do about a fault at `vaddr` with error code `ec`.
///
/// Order matters: reserved-bit and protection violations are bugs even when
/// the address happens to fall in a demand window — we must not paper over a
/// corrupted page table by silently remapping it.  Instruction fetches are
/// refused too: demand pages are data-only.
pub fn classify(vaddr: u64, ec: u64) -> Decision {
    let code = Code(ec);
    if code.reserved() {
        return Decision::Reject(Reject::ReservedBit);
    }
    if code.instruction() {
        return Decision::Reject(Reject::InstructionFetch);
    }
    // A present protection violation from ring 3 that is a STORE inside the
    // COW window is the one present-fault we repair.  The glue re-checks the
    // PTE's software COW bit before copying; classification only narrows the
    // candidate set by address + error code.
    if code.present() {
        if code.write() && code.user() && vaddr >= USER_COW_BASE && vaddr < USER_COW_END {
            return Decision::CowWrite { page: vaddr & !0xFFF };
        }
        return Decision::Reject(Reject::ProtectionViolation);
    }
    // A user-mode access to a low-half address inside the user window is a
    // legitimate demand miss.  Any other user fault (kernel address, code,
    // supervisor-only page) stays a hard rejection.
    if code.user() {
        if vaddr >= USER_DEMAND_BASE && vaddr < USER_DEMAND_END {
            return Decision::UserDemandMap {
                page: vaddr & !0xFFF,
                write: code.write(),
                user: true,
            };
        }
        return Decision::Reject(Reject::UserAccess);
    }
    if vaddr < DEMAND_BASE || vaddr >= DEMAND_END {
        return Decision::Reject(Reject::OutsideRegion);
    }
    Decision::DemandMap {
        page: vaddr & !0xFFF,
        write: code.write(),
    }
}

/// A tiny counter block the kernel can expose over serial.  No atomics are
/// used inside the handler (interrupts are off), so plain integers suffice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub mapped: usize,
    pub rejected: usize,
}

impl Stats {
    pub fn record(&mut self, decision: Decision) {
        match decision {
            Decision::DemandMap { .. } | Decision::UserDemandMap { .. }
            | Decision::CowWrite { .. } => self.mapped += 1,
            Decision::Reject(_) => self.rejected += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_decodes_all_flags() {
        let c = Code(PF_P | PF_W | PF_U | PF_RSVD | PF_ID);
        assert!(c.present());
        assert!(c.write());
        assert!(c.user());
        assert!(c.reserved());
        assert!(c.instruction());
        let zero = Code(0);
        assert!(!zero.present() && !zero.write() && !zero.user()
                && !zero.reserved() && !zero.instruction());
    }

    #[test]
    fn demand_read_is_mapped() {
        assert_eq!(classify(DEMAND_BASE, 0),
                   Decision::DemandMap { page: DEMAND_BASE, write: false });
    }

    #[test]
    fn demand_write_is_mapped_with_write_flag() {
        assert_eq!(classify(DEMAND_BASE + 0x123, PF_W),
                   Decision::DemandMap { page: DEMAND_BASE, write: true });
    }

    #[test]
    fn second_demand_page_maps_its_own_page() {
        let addr = DEMAND_BASE + 4096 + 8;
        assert_eq!(classify(addr, 0),
                   Decision::DemandMap { page: DEMAND_BASE + 4096, write: false });
    }

    #[test]
    fn address_outside_window_rejected() {
        assert_eq!(classify(DEMAND_END, 0),
                   Decision::Reject(Reject::OutsideRegion));
        assert_eq!(classify(DEMAND_BASE - 1, 0),
                   Decision::Reject(Reject::OutsideRegion));
        assert_eq!(classify(0x4000_0000, 0),
                   Decision::Reject(Reject::OutsideRegion));
    }

    #[test]
    fn protection_violation_never_remapped() {
        assert_eq!(classify(DEMAND_BASE, PF_P),
                   Decision::Reject(Reject::ProtectionViolation));
        assert_eq!(classify(DEMAND_BASE, PF_P | PF_W),
                   Decision::Reject(Reject::ProtectionViolation));
    }

    #[test]
    fn reserved_bit_takes_precedence() {
        // Even with P=1 and an in-window address, RSVD wins.
        assert_eq!(classify(DEMAND_BASE, PF_P | PF_RSVD),
                   Decision::Reject(Reject::ReservedBit));
    }

    #[test]
    fn user_and_instruction_faults_rejected() {
        assert_eq!(classify(DEMAND_BASE, PF_U),
                   Decision::Reject(Reject::UserAccess));
        assert_eq!(classify(DEMAND_BASE, PF_ID),
                   Decision::Reject(Reject::InstructionFetch));
    }

    #[test]
    fn ring3_read_in_user_window_is_mapped() {
        assert_eq!(classify(USER_DEMAND_BASE, PF_U),
                   Decision::UserDemandMap {
                       page: USER_DEMAND_BASE, write: false, user: true,
                   });
    }

    #[test]
    fn ring3_write_in_user_window_carries_write_flag() {
        assert_eq!(classify(USER_DEMAND_BASE + 4096 + 17, PF_U | PF_W),
                   Decision::UserDemandMap {
                       page: USER_DEMAND_BASE + 4096, write: true, user: true,
                   });
    }

    #[test]
    fn ring3_fault_outside_user_window_rejected() {
        // The five already-mapped pages and the kernel high half are not
        // demand candidates for CPL 3.
        assert_eq!(classify(0x4000_0000, PF_U),
                   Decision::Reject(Reject::UserAccess));
        assert_eq!(classify(USER_DEMAND_END, PF_U),
                   Decision::Reject(Reject::UserAccess));
        assert_eq!(classify(DEMAND_BASE, PF_U),
                   Decision::Reject(Reject::UserAccess));
    }

    #[test]
    fn supervisor_fault_in_user_window_rejected() {
        // A kernel access there with U=0 means a broken kernel mapping, not
        // a user demand miss.
        assert_eq!(classify(USER_DEMAND_BASE, 0),
                   Decision::Reject(Reject::OutsideRegion));
    }

    #[test]
    fn user_protection_and_reserved_faults_never_remapped() {
        assert_eq!(classify(USER_DEMAND_BASE, PF_U | PF_P),
                   Decision::Reject(Reject::ProtectionViolation));
        assert_eq!(classify(USER_DEMAND_BASE, PF_U | PF_RSVD),
                   Decision::Reject(Reject::ReservedBit));
        assert_eq!(classify(USER_DEMAND_BASE, PF_U | PF_ID),
                   Decision::Reject(Reject::InstructionFetch));
    }

    #[test]
    fn stats_count_both_outcomes() {
        let mut s = Stats::default();
        s.record(classify(DEMAND_BASE, 0));
        s.record(classify(DEMAND_BASE, PF_W));
        s.record(classify(DEMAND_END, 0));
        assert_eq!(s, Stats { mapped: 2, rejected: 1 });
    }

    #[test]
    fn stats_count_user_demand_as_mapped() {
        let mut s = Stats::default();
        s.record(classify(USER_DEMAND_BASE, PF_U));
        s.record(classify(USER_DEMAND_BASE, PF_U | PF_W));
        assert_eq!(s, Stats { mapped: 2, rejected: 0 });
    }

    #[test]
    fn cow_write_in_window_is_accepted() {
        // P=1 (protection), W=1 (store), U=1 (ring 3) -- exactly what a
        // write to a present, read-only COW page raises.
        let ec = PF_P | PF_W | PF_U;
        assert_eq!(classify(USER_COW_BASE + 37, ec),
                   Decision::CowWrite { page: USER_COW_BASE });
        assert_eq!(classify(USER_COW_BASE + 4095, ec),
                   Decision::CowWrite { page: USER_COW_BASE });
    }

    #[test]
    fn cow_read_is_not_a_cow_request() {
        // Reading a read-only COW page succeeds in hardware; if a present
        // read fault somehow arrives it is a real protection violation.
        assert_eq!(classify(USER_COW_BASE, PF_P | PF_U),
                   Decision::Reject(Reject::ProtectionViolation));
    }

    #[test]
    fn cow_write_outside_window_still_rejected() {
        let ec = PF_P | PF_W | PF_U;
        assert_eq!(classify(USER_DEMAND_BASE, ec),
                   Decision::Reject(Reject::ProtectionViolation));
        assert_eq!(classify(USER_COW_END, ec),
                   Decision::Reject(Reject::ProtectionViolation));
    }

    #[test]
    fn supervisor_or_reserved_cow_fault_rejected() {
        // A kernel store to the COW window is a bug, not a user COW request.
        assert_eq!(classify(USER_COW_BASE, PF_P | PF_W),
                   Decision::Reject(Reject::ProtectionViolation));
        assert_eq!(classify(USER_COW_BASE, PF_P | PF_W | PF_U | PF_RSVD),
                   Decision::Reject(Reject::ReservedBit));
        assert_eq!(classify(USER_COW_BASE, PF_P | PF_W | PF_U | PF_ID),
                   Decision::Reject(Reject::InstructionFetch));
    }

    #[test]
    fn cow_pte_bit_is_software_only() {
        assert_eq!(PTE_COW, 1 << 9);
        let pte = 0x24_0000 | 1 | (1 << 2) | PTE_COW; // present + user + COW
        assert_ne!(pte & PTE_COW, 0);
        // Clearing the bit and adding WRITABLE is the entire repair.
        let fixed = (pte & !PTE_COW) | 2;
        assert_eq!(fixed & PTE_COW, 0);
        assert_ne!(fixed & 2, 0);
        assert_eq!(fixed & 1, 1, "present survives the repair");
    }

    #[test]
    fn stats_count_cow_as_mapped() {
        let mut s = Stats::default();
        s.record(classify(USER_COW_BASE, PF_P | PF_W | PF_U));
        assert_eq!(s, Stats { mapped: 1, rejected: 0 });
    }

    #[test]
    fn window_is_two_pages() {
        assert_eq!(DEMAND_END - DEMAND_BASE, 8192);
        assert_eq!(DEMAND_PAGES, 2);
        assert_eq!(USER_DEMAND_END - USER_DEMAND_BASE, 8192);
        assert_eq!(USER_DEMAND_PAGES, 2);
    }
}
