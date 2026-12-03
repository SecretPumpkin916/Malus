// SPDX-License-Identifier: MIT
//! Malus heap — a bump allocator over a static arena.
//!
//! A standalone kernel owns its own memory policy.  Early boot is single-core
//! and allocations are monotonic, so a compare-and-swap bump pointer is both
//! sufficient and honest: `dealloc` is deliberately a no-op, which is the
//! contract every caller sees.  Deliberate, not an omission.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicUsize, Ordering};

pub const HEAP_SIZE: usize = 64 * 1024;

#[repr(align(16))]
struct Arena([u8; HEAP_SIZE]);

static mut HEAP: Arena = Arena([0; HEAP_SIZE]);
static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Bump;

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let base = core::ptr::addr_of!(HEAP) as usize;
        loop {
            let cur = NEXT.load(Ordering::Relaxed);
            let aligned = (base + cur + layout.align() - 1) & !(layout.align() - 1);
            let offset = aligned - base;
            let end = match offset.checked_add(layout.size()) {
                Some(v) => v,
                None => return core::ptr::null_mut(),
            };
            if end > HEAP_SIZE {
                return core::ptr::null_mut();
            }
            if NEXT
                .compare_exchange_weak(cur, end, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return aligned as *mut u8;
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
        // Monotonic arena: individual frees are not reclaimable by design.
    }
}

#[global_allocator]
static ALLOCATOR: Bump = Bump;

pub fn used() -> usize {
    NEXT.load(Ordering::Relaxed)
}
