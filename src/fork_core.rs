// SPDX-License-Identifier: GPL-3.0-only
//! # Fork core — copy-on-write address-space split, host-testable
//!
//! The page-table-level semantics of `fork`, with no hardware and no
//! allocator: a parent space and a child space each hold their own page-table
//! copy.  Fork copies the parent's mappings into the child and marks every
//! writable page copy-on-write in *both* spaces.  The two PTEs point at the
//! same physical frame until one side stores; that store is a COW fault and
//! gives the writer a private frame, leaving the other space untouched.
//!
//! This is the policy layer.  It produces a [`CowCopy`] event describing
//! `old_frame -> new_frame`; the kernel glue performs the real memcpy and
//! rewrites the hardware PTE.  The same source compiles into host tests.

pub const MAX_PTES: usize = 16;
pub const MAX_SPACES: usize = 4;

/// A software page-table entry.  `cow` is a software bit (bit 9 in hardware,
/// see `pf_core::PTE_COW`); a COW page is present, read-only, and shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pte {
    pub frame: u64,
    pub present: bool,
    pub writable: bool,
    pub cow: bool,
}

impl Pte {
    pub const fn empty() -> Self {
        Self { frame: 0, present: false, writable: false, cow: false }
    }
    /// A present, deliberately-shared, read-only page: a store must trap.
    pub fn is_cow(&self) -> bool {
        self.present && self.cow && !self.writable
    }
}

/// One address space = one CR3 plus its own page-table image.
#[derive(Clone, Copy, Debug)]
pub struct AddrSpace {
    pub cr3: u64,
    pub ptes: [Pte; MAX_PTES],
}

impl AddrSpace {
    const fn new(cr3: u64) -> Self {
        Self { cr3, ptes: [Pte::empty(); MAX_PTES] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadVpn,
    NotPresent,
    NotCow,
    NoFreeSlot,
    SpaceInUse,
    BadSpace,
}

/// A COW store was resolved.  The glue copies `old_frame` to `new_frame` and
/// rewrites the faulting space's PTE to `new_frame` (writable, COW cleared).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CowCopy {
    pub vpn: u64,
    pub old_frame: u64,
    pub new_frame: u64,
}

/// Outcome of a store: either it hit a private writable page (no copy) or it
/// was a COW fault resolved into a fresh frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Direct,
    Copied(CowCopy),
}

pub struct ForkCore {
    pub spaces: [AddrSpace; MAX_SPACES],
    pub forks: usize,
    pub cow_copies: usize,
}

impl ForkCore {
    pub const fn new() -> Self {
        Self {
            spaces: [AddrSpace::new(0); MAX_SPACES],
            forks: 0,
            cow_copies: 0,
        }
    }

    fn idx(vpn: u64) -> Result<usize, Error> {
        if (vpn as usize) < MAX_PTES { Ok(vpn as usize) } else { Err(Error::BadVpn) }
    }

    /// Install a mapping in `space`.  A writable mapping is a private page;
    /// fork will later turn it into a shared COW page.
    pub fn map(&mut self, space: usize, vpn: u64, frame: u64, writable: bool)
        -> Result<(), Error>
    {
        let s = self.spaces.get_mut(space).ok_or(Error::BadSpace)?;
        let i = Self::idx(vpn)?;
        if frame == 0 { return Err(Error::BadVpn); }
        s.ptes[i] = Pte { frame, present: true, writable, cow: false };
        Ok(())
    }

    pub fn pte(&self, space: usize, vpn: u64) -> Result<Pte, Error> {
        let s = self.spaces.get(space).ok_or(Error::BadSpace)?;
        Ok(s.ptes[Self::idx(vpn)?])
    }

    /// Fork `parent` into a fresh space with its own `child_cr3`.
    ///
    /// Every present mapping is copied into the child at the same frame.
    /// Writable pages become COW (read-only) in *both* spaces so the first
    /// store from either side traps and gets a private copy.  Read-only pages
    /// are copied as shared read-only without a COW bit (nobody may write
    /// them, so no split is needed).
    pub fn fork(&mut self, parent: usize, child_cr3: u64) -> Result<usize, Error> {
        if parent >= MAX_SPACES || self.spaces[parent].cr3 == 0 {
            return Err(Error::BadSpace);
        }
        let child = self.spaces.iter().position(|s| s.cr3 == 0).ok_or(Error::NoFreeSlot)?;
        if child_cr3 == 0 || self.spaces.iter().any(|s| s.cr3 == child_cr3) {
            return Err(Error::SpaceInUse);
        }
        // Clone the parent image, then rewrite permissions on both sides.
        let parent_ptes = self.spaces[parent].ptes;
        for (i, pte) in parent_ptes.iter().enumerate() {
            if !pte.present { continue; }
            if pte.writable {
                let shared = Pte { writable: false, cow: true, ..*pte };
                self.spaces[parent].ptes[i] = shared;
                self.spaces[child].ptes[i] = shared;
            } else {
                // Already read-only: share it verbatim, no COW needed.
                self.spaces[child].ptes[i] = *pte;
            }
        }
        self.spaces[child].cr3 = child_cr3;
        self.forks += 1;
        Ok(child)
    }

    /// Resolve a store to `vpn` from `space`.
    ///
    /// - private writable page: success, no copy ([`Store::Direct`]);
    /// - COW page: allocate `free_frame`, emit a [`CowCopy`] and flip this
    ///   space's PTE to the private frame.  The other space still points at
    ///   the old frame — that is the isolation guarantee.
    /// - absent or read-only-without-COW: refused.
    pub fn store(&mut self, space: usize, vpn: u64, free_frame: u64) -> Result<Store, Error> {
        let s = self.spaces.get_mut(space).ok_or(Error::BadSpace)?;
        let i = Self::idx(vpn)?;
        let pte = s.ptes[i];
        if !pte.present { return Err(Error::NotPresent); }
        if pte.writable {
            return Ok(Store::Direct);
        }
        if !pte.is_cow() { return Err(Error::NotCow); }
        if free_frame == 0 { return Err(Error::BadVpn); }
        let event = CowCopy { vpn, old_frame: pte.frame, new_frame: free_frame };
        s.ptes[i] = Pte {
            frame: free_frame, present: true, writable: true, cow: false,
        };
        self.cow_copies += 1;
        Ok(Store::Copied(event))
    }

    /// Physical frame currently backing a VPN in a given space.
    pub fn frame_of(&self, space: usize, vpn: u64) -> Result<u64, Error> {
        Ok(self.pte(space, vpn)?.frame)
    }

    /// True when two spaces map a VPN to the same frame (shared, pre-split).
    pub fn shared(&self, a: usize, b: usize, vpn: u64) -> bool {
        match (self.pte(a, vpn), self.pte(b, vpn)) {
            (Ok(x), Ok(y)) => x.present && y.present && x.frame == y.frame,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> ForkCore {
        let mut f = ForkCore::new();
        f.spaces[0].cr3 = 0x1000;
        // vpn 1: writable private page on frame 10
        // vpn 2: read-only page on frame 20 (no COW)
        f.map(0, 1, 10, true).unwrap();
        f.map(0, 2, 20, false).unwrap();
        f
    }

    #[test]
    fn fork_gives_child_its_own_cr3() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        assert_eq!(c, 1);
        assert_eq!(f.spaces[c].cr3, 0x2000);
        assert_ne!(f.spaces[c].cr3, f.spaces[0].cr3);
        assert_eq!(f.forks, 1);
    }

    #[test]
    fn fork_shares_same_frames() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        assert!(f.shared(0, c, 1));
        assert_eq!(f.frame_of(0, 1).unwrap(), 10);
        assert_eq!(f.frame_of(c, 1).unwrap(), 10);
    }

    #[test]
    fn fork_marks_writable_pages_cow_on_both_sides() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        assert!(f.pte(0, 1).unwrap().is_cow());
        assert!(f.pte(c, 1).unwrap().is_cow());
        // Read-only page stays read-only but is NOT a COW candidate.
        assert!(!f.pte(0, 2).unwrap().writable);
        assert!(!f.pte(c, 2).unwrap().cow);
    }

    #[test]
    fn child_store_splits_into_private_frame() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        match f.store(c, 1, 99).unwrap() {
            Store::Copied(ev) => {
                assert_eq!(ev.vpn, 1);
                assert_eq!(ev.old_frame, 10);
                assert_eq!(ev.new_frame, 99);
            }
            Store::Direct => panic!("expected a COW split"),
        }
        assert_eq!(f.cow_copies, 1);
        assert_eq!(f.frame_of(c, 1).unwrap(), 99);
        assert!(f.pte(c, 1).unwrap().writable);
        assert!(!f.pte(c, 1).unwrap().cow);
    }

    #[test]
    fn child_split_leaves_parent_on_old_frame() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        let _ = f.store(c, 1, 99).unwrap();
        // Parent untouched: still frame 10, still COW, still read-only.
        assert_eq!(f.frame_of(0, 1).unwrap(), 10);
        assert!(f.pte(0, 1).unwrap().is_cow());
        assert!(!f.shared(0, c, 1));
    }

    #[test]
    fn parent_store_also_splits_independently() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        let _ = f.store(0, 1, 55).unwrap();
        assert_eq!(f.frame_of(0, 1).unwrap(), 55);
        assert_eq!(f.frame_of(c, 1).unwrap(), 10);
        assert_eq!(f.cow_copies, 1);
    }

    #[test]
    fn both_sides_can_split_independently() {
        let mut f = seeded();
        let c = f.fork(0, 0x2000).unwrap();
        let _ = f.store(0, 1, 55).unwrap();
        let _ = f.store(c, 1, 99).unwrap();
        assert_eq!(f.frame_of(0, 1).unwrap(), 55);
        assert_eq!(f.frame_of(c, 1).unwrap(), 99);
        assert_eq!(f.cow_copies, 2);
    }

    #[test]
    fn private_page_store_needs_no_copy() {
        let mut f = seeded();
        assert_eq!(f.store(0, 1, 99).unwrap(), Store::Direct);
        assert_eq!(f.cow_copies, 0);
    }

    #[test]
    fn absent_store_refused() {
        let mut f = seeded();
        assert_eq!(f.store(0, 7, 99), Err(Error::NotPresent));
    }

    #[test]
    fn read_only_page_store_refused() {
        let mut f = seeded();
        assert_eq!(f.store(0, 2, 99), Err(Error::NotCow));
    }

    #[test]
    fn bad_vpn_refused() {
        let mut f = seeded();
        assert_eq!(f.map(0, MAX_PTES as u64, 10, true), Err(Error::BadVpn));
    }

    #[test]
    fn duplicate_cr3_refused() {
        let mut f = seeded();
        assert_eq!(f.fork(0, 0x1000), Err(Error::SpaceInUse));
    }

    #[test]
    fn fork_capacity_is_bounded() {
        let mut f = seeded();
        f.fork(0, 0x2000).unwrap();
        f.fork(0, 0x3000).unwrap();
        // space 0,1,2 used; one slot (3) left
        f.fork(0, 0x4000).unwrap();
        assert_eq!(f.fork(0, 0x5000), Err(Error::NoFreeSlot));
    }

    #[test]
    fn fork_of_missing_space_refused() {
        let mut f = ForkCore::new();
        assert_eq!(f.fork(0, 0x2000), Err(Error::BadSpace));
    }
}
