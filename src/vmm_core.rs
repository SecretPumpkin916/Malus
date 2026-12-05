// SPDX-License-Identifier: GPL-3.0-only
//! # VMM core — demand-paging state machine, host-testable
//!
//! Per-virtual-page metadata: which frames back which VPNs, whether a page
//! is present, dirty, copy-on-write, or swapped to a snapshot slot.  This is
//! the policy layer; wiring it into real page-table entries comes later.
//! No allocator, no hardware — pure state transitions.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageState { Absent, Present, Swapped, Cow }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { BadVpn, BadFrame, NotPresent, AlreadyPresent, Full }

pub const MAX_PAGES: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct Page {
    pub vpn: u64,
    pub frame: usize,       // 0 = none
    pub state: PageState,
    pub slot: u32,          // snapshot slot when Swapped
    pub dirty: bool,
    pub access: u64,
}

impl Page {
    pub const fn empty() -> Self {
        Self { vpn: 0, frame: 0, state: PageState::Absent,
               slot: 0, dirty: false, access: 0 }
    }
}

#[derive(Debug)]
pub struct Vmm {
    pub pages: [Page; MAX_PAGES],
    pub present: usize,
    pub faults: usize,
    pub swaps: usize,
    pub cow_hits: usize,
}

impl Vmm {
    pub const fn new() -> Self {
        Self { pages: [Page::empty(); MAX_PAGES], present: 0,
               faults: 0, swaps: 0, cow_hits: 0 }
    }

    fn index(vpn: u64) -> Option<usize> {
        if vpn == 0 || vpn as usize > MAX_PAGES { None } else { Some(vpn as usize - 1) }
    }

    pub fn map(&mut self, vpn: u64, frame: usize) -> Result<(), Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        if frame == 0 { return Err(Error::BadFrame); }
        if self.pages[i].state == PageState::Present { return Err(Error::AlreadyPresent); }
        self.pages[i] = Page { vpn, frame, state: PageState::Present,
                               slot: 0, dirty: false, access: 0 };
        self.present += 1;
        Ok(())
    }

    pub fn lookup(&self, vpn: u64) -> Result<&Page, Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        Ok(&self.pages[i])
    }

    /// Page fault: missing page gets a frame; swapped page is restored.
    pub fn handle_fault(&mut self, vpn: u64, frame: usize) -> Result<usize, Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        if frame == 0 { return Err(Error::BadFrame); }
        self.faults += 1;
        let p = &mut self.pages[i];
        match p.state {
            PageState::Absent | PageState::Swapped => {
                p.frame = frame;
                p.state = PageState::Present;
                p.dirty = false;
                self.present += 1;
                if p.slot != 0 { self.swaps += 1; }
                Ok(frame)
            }
            PageState::Present => Err(Error::AlreadyPresent),
            PageState::Cow => {
                p.state = PageState::Present;
                p.frame = frame;
                self.cow_hits += 1;
                Ok(frame)
            }
        }
    }

    pub fn mark_dirty(&mut self, vpn: u64) -> Result<(), Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        if self.pages[i].state != PageState::Present { return Err(Error::NotPresent); }
        self.pages[i].dirty = true;
        Ok(())
    }

    pub fn touch(&mut self, vpn: u64) -> Result<(), Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        self.pages[i].access += 1;
        Ok(())
    }

    /// Swap out a dirty page to a snapshot slot, freeing its frame.
    pub fn swap_out(&mut self, vpn: u64, slot: u32) -> Result<usize, Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        if self.pages[i].state != PageState::Present { return Err(Error::NotPresent); }
        let frame = self.pages[i].frame;
        self.pages[i].state = PageState::Swapped;
        self.pages[i].slot = slot;
        self.pages[i].frame = 0;
        self.present -= 1;
        Ok(frame)
    }

    pub fn share_cow(&mut self, vpn: u64) -> Result<(), Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        self.pages[i].state = PageState::Cow;
        Ok(())
    }

    pub fn unmap(&mut self, vpn: u64) -> Result<(), Error> {
        let i = Self::index(vpn).ok_or(Error::BadVpn)?;
        if self.pages[i].state == PageState::Present { self.present -= 1; }
        self.pages[i] = Page::empty();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_then_lookup() {
        let mut v = Vmm::new();
        v.map(1, 10).unwrap();
        assert_eq!(v.lookup(1).unwrap().state, PageState::Present);
        assert_eq!(v.lookup(1).unwrap().frame, 10);
        assert_eq!(v.present, 1);
    }

    #[test]
    fn zero_vpn_refused() {
        let mut v = Vmm::new();
        assert_eq!(v.map(0, 1), Err(Error::BadVpn));
    }

    #[test]
    fn zero_frame_refused() {
        let mut v = Vmm::new();
        assert_eq!(v.map(1, 0), Err(Error::BadFrame));
    }

    #[test]
    fn double_map_refused() {
        let mut v = Vmm::new();
        v.map(1, 10).unwrap();
        assert_eq!(v.map(1, 11), Err(Error::AlreadyPresent));
    }

    #[test]
    fn fault_allocates_frame() {
        let mut v = Vmm::new();
        assert_eq!(v.handle_fault(1, 7).unwrap(), 7);
        assert_eq!(v.faults, 1);
        assert_eq!(v.present, 1);
    }

    #[test]
    fn swap_then_restore() {
        let mut v = Vmm::new();
        v.map(1, 5).unwrap();
        v.mark_dirty(1).unwrap();
        assert_eq!(v.swap_out(1, 3).unwrap(), 5);
        assert_eq!(v.lookup(1).unwrap().state, PageState::Swapped);
        assert_eq!(v.handle_fault(1, 9).unwrap(), 9);
        assert_eq!(v.swaps, 1);
    }

    #[test]
    fn cow_fault_counted() {
        let mut v = Vmm::new();
        v.map(1, 5).unwrap();
        v.share_cow(1).unwrap();
        v.handle_fault(1, 8).unwrap();
        assert_eq!(v.cow_hits, 1);
        assert_eq!(v.lookup(1).unwrap().state, PageState::Present);
    }

    #[test]
    fn dirty_needs_present() {
        let mut v = Vmm::new();
        assert_eq!(v.mark_dirty(1), Err(Error::NotPresent));
    }
}
