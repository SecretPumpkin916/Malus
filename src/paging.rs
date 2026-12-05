// SPDX-License-Identifier: GPL-3.0-only
//! # Paging glue (single address space, hardware CPL boundary)
//!
//! The boot map already covers the whole low 1 GiB as a supervisor huge page.
//! We add one 4 KiB U/S=1 page for ring 3 by populating PDPT[1] -> PD -> PT ->
//! page, which maps virtual 0x4000_0000 to a dedicated physical frame.  The
//! kernel keeps CR3 unchanged: the boundary is enforced by the page's U/S bit
//! plus CPL, not by switching address spaces.  This is the smallest honest
//! ring-3 boundary and avoids the fault-handler-on-foreign-CR3 problem.

use crate::paging_core::*;

// User virtual base: PDPT[1] covers 0x4000_0000 - 0x7FFF_FFFF.
pub const USER_VBASE: u64 = 0x0000_0000_4000_0000;
pub const USER_STACK_VA: u64 = 0x0000_0000_4000_0000 + 4 * PAGE;

#[inline(always)]
fn phys_of(sym: u64) -> u64 {
    sym
}

/// Populate the user mapping in the *current* (boot) page tables.  Symbols
/// come from boot.rs's .bss; all are physical == virtual in the identity map.
pub unsafe fn install_user_page() -> bool {
    extern "C" {
        static boot_pdpt: u8;
        static user_pd: u8;
        static user_pt: u8;
        static user_page: u8;
    }
    let pdpt = core::ptr::addr_of!(boot_pdpt) as usize as *mut u64;
    let pd = core::ptr::addr_of!(user_pd) as usize as *mut u64;
    let pt = core::ptr::addr_of!(user_pt) as usize as *mut u64;
    let page = core::ptr::addr_of!(user_page) as usize as u64;

    let pdpt_phys = phys_of(core::ptr::addr_of!(boot_pdpt) as usize as u64);
    let pd_phys = phys_of(core::ptr::addr_of!(user_pd) as usize as u64);
    let pt_phys = phys_of(core::ptr::addr_of!(user_pt) as usize as u64);

    let mut p4 = [0u64; ENTRIES];
    let mut p3 = [0u64; ENTRIES];
    let mut p2 = [0u64; ENTRIES];
    let mut p1 = [0u64; ENTRIES];

    // Five user pages in one PT: 0..3 code/data, 4 ring-3 stack.
    for i in 0..5 {
        if !map_4kib(&mut p4, &mut p3, &mut p2, &mut p1,
            pdpt_phys, pd_phys, pt_phys, page + (i as u64) * PAGE,
            USER_VBASE + (i as u64) * PAGE, true) {
            return false;
        }
    }
    let i1 = pdpt_index(USER_VBASE); // 1
    *pdpt.add(i1) = p3[i1];
    let i2 = pd_index(USER_VBASE); // 0
    *pd.add(i2) = p2[i2];
    for i in 0..5 {
        *pt.add(i) = p1[i];
    }
    true
}

pub fn user_code_vaddr() -> u64 {
    USER_VBASE
}

pub fn user_stack_top() -> u64 {
    USER_STACK_VA + PAGE - 8 // stack grows down from the top of page 1
}

pub fn user_code_frame() -> u64 {
    extern "C" {
        static user_page: u8;
    }
    unsafe { core::ptr::addr_of!(user_page) as usize as u64 }
}
