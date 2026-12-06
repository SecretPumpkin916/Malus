// SPDX-License-Identifier: GPL-3.0-only
//! # TSS glue
//!
//! Installs a minimal 64-bit TSS whose RSP0 points at a dedicated ring-0
//! stack.  A ring-3 exception then pushes its frame on that kernel stack the
//! handler can trust, instead of on the user stack (which caused the double
//! fault seen before this module existed).  No hardware task switching: the
//! TSS is loaded only for its privilege-change stack pointer.

use crate::tss_core::{selector, tss_descriptor, Tss};

const TSS_GDT_INDEX: usize = 6; // selectors 0x30/0x38

/// Fill the static TSS, patch its descriptor into the GDT and load the
/// task register.  After this returns, any interrupt or exception taken from
/// CPL 3 switches to `ring0_stack_top` before the CPU pushes its frame.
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
    let desc = tss_descriptor(base, Tss::size() as u32 - 1);
    let gdt_ptr = core::ptr::addr_of_mut!(gdt) as *mut u64;
    *gdt_ptr.add(TSS_GDT_INDEX) = desc[0];
    *gdt_ptr.add(TSS_GDT_INDEX + 1) = desc[1];

    // `ltr` requires CPL 0 (we are) and a present system descriptor of type
    // 0x9 or 0xB inside the GDT limit.  The old encoding failed on both
    // counts; with the SDM layout it succeeds and the task register is busy.
    let sel = selector(TSS_GDT_INDEX);
    core::arch::asm!("ltr {0:x}", in(reg) sel, options(nostack, preserves_flags));
}
