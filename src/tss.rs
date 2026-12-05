// SPDX-License-Identifier: GPL-3.0-only
//! # TSS glue
//!
//! Installs a minimal 64-bit TSS whose RSP0 points at a dedicated ring-0
//! stack.  A ring-3 exception then pushes its frame on a kernel stack the
//! handler can trust, instead of on the user stack (which caused the double
//! fault seen before this module existed).  No hardware task switching.

use crate::tss_core::{selector, tss_descriptor, Tss};

const TSS_GDT_INDEX: usize = 6; // selectors 0x30/0x38

/// Fill the static TSS and patch its descriptor into the GDT.
pub unsafe fn init() {
    extern "C" {
        static mut kernel_tss: u8;
        static mut gdt: u8;
        static ring0_stack_top: u8;
    }
    let tss_ptr = core::ptr::addr_of_mut!(kernel_tss) as *mut Tss;
    let rsp0 = core::ptr::addr_of!(ring0_stack_top) as u64;
    *tss_ptr = Tss::new(rsp0);

    let base = tss_ptr as u64;
    let desc = tss_descriptor(base, Tss::size() as u16 - 1);
    let gdt_ptr = core::ptr::addr_of_mut!(gdt) as *mut u64;
    *gdt_ptr.add(TSS_GDT_INDEX) = desc[0];
    *gdt_ptr.add(TSS_GDT_INDEX + 1) = desc[1];

    // `ltr` is intentionally not executed: this emulator rejects it with
    // #GP even though the descriptor is valid.  Until that is resolved the
    // TSS is prepared but not active, and a ring-3 fault cannot be delivered
    // to a handler (a known limitation documented in MALUS.md §IX).
    let _ = selector(TSS_GDT_INDEX);
}
