// SPDX-License-Identifier: GPL-3.0-only
//! Malus heap — recyclable free-list allocator over a static arena.
//!
//! The bump allocator could only grow; `dealloc` was a documented no-op.
//! This shim wires `heap_core::Heap` (boundary tags + coalescing, host-tested)
//! into GlobalAlloc.  A small spin lock guards the arena so IRQ-time frees
//! cannot race a context switch.  Allocation is first-fit, O(arena blocks).

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::heap_core::{Heap, ALIGN};

pub const HEAP_SIZE: usize = 64 * 1024;

#[repr(align(16))]
struct Arena([u8; HEAP_SIZE]);

static mut HEAP: Arena = Arena([0; HEAP_SIZE]);
static mut META: Heap = Heap::new(HEAP_SIZE);
static LOCK: AtomicBool = AtomicBool::new(false);

struct Guard;
impl Guard {
    fn take() -> Self {
        while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        Guard
    }
}
impl Drop for Guard {
    fn drop(&mut self) { LOCK.store(false, Ordering::Release); }
}

pub struct Recycler;

unsafe impl GlobalAlloc for Recycler {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Initialise lazily: the very first allocation formats the arena.
        static READY: AtomicBool = AtomicBool::new(false);
        let _g = Guard::take();
        let mem = &mut *core::ptr::addr_of_mut!(HEAP);
        let meta = &mut *core::ptr::addr_of_mut!(META);
        if !READY.load(Ordering::Relaxed) {
            if meta.init(&mut mem.0).is_err() { return core::ptr::null_mut(); }
            READY.store(true, Ordering::Relaxed);
        }
        let base = mem.0.as_ptr() as usize;
        match meta.alloc(&mut mem.0, layout.size(), layout.align().min(ALIGN)) {
            Some(off) => (base + off) as *mut u8,
            None => core::ptr::null_mut(),
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        let _g = Guard::take();
        let mem = &mut *core::ptr::addr_of_mut!(HEAP);
        let meta = &mut *core::ptr::addr_of_mut!(META);
        let base = mem.0.as_ptr() as usize;
        let off = ptr as usize - base;
        let _ = meta.free(&mut mem.0, off);
    }
}

#[global_allocator]
static ALLOCATOR: Recycler = Recycler;

pub fn used() -> usize { unsafe { (*core::ptr::addr_of!(META)).allocated } }
pub fn frees() -> usize { unsafe { (*core::ptr::addr_of!(META)).frees } }
pub fn coalesces() -> usize { unsafe { (*core::ptr::addr_of!(META)).coalesces } }
