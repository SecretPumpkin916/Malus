// SPDX-License-Identifier: GPL-3.0-only
//! # Address spaces (per-process CR3)
//!
//! Two independent PML4 tables.  Each maps the whole low 1 GiB as a
//! supervisor huge page (the kernel, stacks, and devices) and one 4 KiB
//! U/S=1 user page at 0x4000_0000.  The user page is *different physical
//! memory* in each space, so switching CR3 makes one process's memory
//! invisible to the other — the hardware isolation that a single shared
//! address space cannot provide.
//!
//! Kernel mappings are identical in both tables, so a syscall can switch
//! CR3 on the kernel stack and `sysretq` straight into the other process.

use crate::paging_core::*;
use crate::pf_core::PTE_COW;

pub const NUM_SPACES: usize = 2;

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

impl Table {
    const fn zero() -> Self {
        Self([0; ENTRIES])
    }
}

pub struct Space {
    pml4: Table,
    pdpt: Table,
    pd: Table,
    pt: Table,
    code: Table,
    stack: Table,
    built: bool,
}

impl Space {
    const fn new() -> Self {
        Self {
            pml4: Table::zero(), pdpt: Table::zero(), pd: Table::zero(),
            pt: Table::zero(), code: Table::zero(), stack: Table::zero(),
            built: false,
        }
    }

    fn phys(t: &Table) -> u64 {
        t.0.as_ptr() as u64
    }

    /// Build this space with its own user-code and user-stack frames.
    pub fn build(&mut self) -> bool {
        let p4 = Self::phys(&self.pml4);
        let p3 = Self::phys(&self.pdpt);
        let p2 = Self::phys(&self.pd);
        let p1 = Self::phys(&self.pt);
        // Kernel low half: one supervisor 1 GiB huge page in PDPT[0].
        if !map_1gib(&mut self.pml4.0, &mut self.pdpt.0, p4, p3, 0, 0, false) {
            return false;
        }
        // User code + stack in PDPT[1] -> PD[0] -> PT[0..1], U/S=1.
        let cp = Self::phys(&self.code);
        let sp = Self::phys(&self.stack);
        if !map_4kib(&mut self.pml4.0, &mut self.pdpt.0, &mut self.pd.0, &mut self.pt.0,
            p3, p2, p1, cp, USER_VBASE, true) { return false; }
        if !map_4kib(&mut self.pml4.0, &mut self.pdpt.0, &mut self.pd.0, &mut self.pt.0,
            p3, p2, p1, sp, USER_VBASE + PAGE, true) { return false; }
        self.built = true;
        true
    }

    /// Map one arbitrary 4 KiB user page into this space.  Called by the ELF
    /// exec path to install PT_LOAD segments at their own virtual addresses.
    /// The caller supplies the physical frame from the PMM; permissions are
    /// always U/S=1 so ring 3 can reach the page.
    pub unsafe fn map_user_page(&mut self, vaddr: u64, phys: u64, writable: bool) -> bool {
        if !self.built || vaddr & 0xFFF != 0 || phys & 0xFFF != 0 {
            return false;
        }
        let p4 = Self::phys(&self.pml4);
        let p3 = Self::phys(&self.pdpt);
        let p2 = Self::phys(&self.pd);
        let p1 = Self::phys(&self.pt);
        map_4kib(&mut self.pml4.0, &mut self.pdpt.0, &mut self.pd.0, &mut self.pt.0,
                 p3, p2, p1, phys, vaddr, true);
        // map_4kib always sets WRITABLE; clear it for read-only code pages.
        if !writable {
            let idx = pt_index(vaddr);
            self.pt.0[idx] &= !WRITABLE;
        }
        let _ = p4;
        true
    }

    pub fn cr3(&self) -> u64 { Self::phys(&self.pml4) }
    pub fn code_frame(&self) -> u64 { Self::phys(&self.code) }
    pub fn stack_frame(&self) -> u64 { Self::phys(&self.stack) }
    pub fn pt_frame(&self) -> u64 { Self::phys(&self.pt) }
    pub fn is_built(&self) -> bool { self.built }

    /// Fork this space into `child`: clone every present user PTE so both
    /// tables point at the same physical frames, then mark each writable
    /// page copy-on-write in *both* tables.  The first store from either side
    /// will trap and give that side a private frame (handled in `pf.rs`).
    /// Returns false if either space is not built.
    pub fn fork_into(&mut self, child: &mut Space) -> bool {
        if !self.built || !child.built { return false; }
        for i in 0..ENTRIES {
            let pte = self.pt.0[i];
            if pte & PRESENT == 0 { continue; }
            if pte & WRITABLE != 0 {
                let shared = (pte & !WRITABLE) | PTE_COW;
                self.pt.0[i] = shared;
                child.pt.0[i] = shared;
            } else {
                child.pt.0[i] = pte;
            }
        }
        true
    }

    /// Read the raw PTE for a virtual address in this space.
    pub fn pte(&self, vaddr: u64) -> u64 {
        if !self.built { return 0; }
        self.pt.0[pt_index(vaddr)]
    }

    /// Rewrite this space's PTE at `vaddr` (used by the COW repair path once
    /// it knows which space is active).
    pub unsafe fn set_pte(&mut self, vaddr: u64, pte: u64) -> bool {
        if !self.built { return false; }
        self.pt.0[pt_index(vaddr)] = pte;
        true
    }
}

pub const USER_VBASE: u64 = 0x0000_0000_4000_0000;
pub const USER_STACK_TOP: u64 = USER_VBASE + PAGE - 8;

pub static mut SPACES: [Space; NUM_SPACES] = [
    Space::new(), Space::new(),
];

pub fn build_all() -> bool {
    for i in 0..NUM_SPACES {
        if !unsafe { SPACES[i].build() } { return false; }
    }
    true
}

/// Build just one space, leaving the others free for a later `fork_space`.
pub fn build_one(i: usize) -> bool {
    if i >= NUM_SPACES { return false; }
    unsafe { SPACES[i].build() }
}

pub fn cr3(i: usize) -> u64 { unsafe { SPACES[i].cr3() } }
pub fn code_frame(i: usize) -> u64 { unsafe { SPACES[i].code_frame() } }
pub fn stack_frame(i: usize) -> u64 { unsafe { SPACES[i].stack_frame() } }
pub fn pt_frame(i: usize) -> u64 { unsafe { SPACES[i].pt_frame() } }
pub fn pte(i: usize, vaddr: u64) -> u64 { unsafe { SPACES[i].pte(vaddr) } }

/// Fork parent space `p` into a free slot; returns the child index.
pub unsafe fn fork_space(p: usize) -> Option<usize> {
    let child = (0..NUM_SPACES).find(|&i| i != p && !SPACES[i].is_built())?;
    // fork_into needs a built child table to write into; build it now, then
    // overwrite its user PTEs with a clone of the parent's.
    if !SPACES[child].build() { return None; }
    if !SPACES[p].fork_into(&mut SPACES[child]) { return None; }
    Some(child)
}

/// Rewrite a PTE in the space identified by its PT frame address.  COW repair
/// calls this after locating the active PT; returns false if no space matches.
pub unsafe fn set_pte_in(pt: u64, vaddr: u64, value: u64) -> bool {
    for i in 0..NUM_SPACES {
        if SPACES[i].is_built() && SPACES[i].pt_frame() == pt {
            return SPACES[i].set_pte(vaddr, value);
        }
    }
    false
}

/// Which space is currently mapped, by reading CR3.  Used by the COW handler
/// to repair the right page table when a ring-3 store faults.
pub fn active_space() -> Option<usize> {
    let cr3: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nostack)); }
    (0..NUM_SPACES).find(|&i| unsafe { SPACES[i].is_built() && SPACES[i].cr3() == cr3 })
}

/// Switch CR3.  Call only from kernel code on a stack mapped in every space.
pub unsafe fn switch(i: usize) {
    core::arch::asm!("mov cr3, {}", in(reg) cr3(i), options(nostack, preserves_flags));
}
