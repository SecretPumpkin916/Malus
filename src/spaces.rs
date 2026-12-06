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
    pub fn is_built(&self) -> bool { self.built }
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

pub fn cr3(i: usize) -> u64 { unsafe { SPACES[i].cr3() } }
pub fn code_frame(i: usize) -> u64 { unsafe { SPACES[i].code_frame() } }
pub fn stack_frame(i: usize) -> u64 { unsafe { SPACES[i].stack_frame() } }

/// Switch CR3.  Call only from kernel code on a stack mapped in every space.
pub unsafe fn switch(i: usize) {
    core::arch::asm!("mov cr3, {}", in(reg) cr3(i), options(nostack, preserves_flags));
}
