// SPDX-License-Identifier: GPL-3.0-only
//! # KPI — kernel programming interface shim
//!
//! Device sources are often written against a familiar internal API shape:
//! `kmalloc`, `printk`, `request_irq`, `ioremap`, `readl`/`writel`, spinlocks.
//! This module implements that surface on top of this kernel's own heap,
//! console, registry and interrupt gates.  A source using only these names
//! compiles in without changes to its logic — but the implementation behind
//! every name is ours, and every device still goes through the Registry.
//!
//! This is deliberate.  The kernel does not borrow foreign code; it speaks a
//! dialect foreign code already knows.  That is the difference between a
//! compatibility *surface* and a merged source tree.

use alloc::alloc::{alloc, dealloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub use crate::kpi_core::{
    gfp_valid, GFP_ATOMIC, GFP_DMA, GFP_KERNEL, IndexList, IrqSlot, IrqTable, SpinState,
    IRQ_BASE, MAX_IRQS,
};

pub type Handler = extern "C" fn(vector: u32, data: usize);

static IRQ_TABLE: spin::Mutex<IrqTable> = spin::Mutex::new(IrqTable::new());
static HANDLERS: spin::Mutex<[Option<(Handler, usize)>; MAX_IRQS]> =
    spin::Mutex::new([None; MAX_IRQS]);
static ALLOC_FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Minimal spin mutex: no dependency on a scheduler, no dynamic allocation.
/// The kernel is single-core during boot; the guard disables nothing, callers
/// that need interrupt masking use `kpi::spin_lock_irqsave`.
mod spin {
    use core::sync::atomic::{AtomicBool, Ordering};

    pub struct Mutex<T> {
        locked: AtomicBool,
        data: core::cell::UnsafeCell<T>,
    }

    unsafe impl<T: Send> Sync for Mutex<T> {}

    impl<T> Mutex<T> {
        pub const fn new(data: T) -> Self {
            Self { locked: AtomicBool::new(false), data: core::cell::UnsafeCell::new(data) }
        }

        pub fn lock(&self) -> Guard<'_, T> {
            while self.locked.swap(true, Ordering::Acquire) {
                core::hint::spin_loop();
            }
            Guard { mutex: self }
        }
    }

    pub struct Guard<'a, T> {
        mutex: &'a Mutex<T>,
    }

    impl<T> core::ops::Deref for Guard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            unsafe { &*self.mutex.data.get() }
        }
    }

    impl<T> core::ops::DerefMut for Guard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            unsafe { &mut *self.mutex.data.get() }
        }
    }

    impl<T> Drop for Guard<'_, T> {
        fn drop(&mut self) {
            self.mutex.locked.store(false, Ordering::Release);
        }
    }
}

// ---- memory -------------------------------------------------------------

/// Allocate `size` bytes.  Flag words are validated rather than ignored:
/// an unknown guarantee is a driver bug, not something to paper over.
pub fn kmalloc(size: usize, flags: u32) -> *mut u8 {
    if !gfp_valid(flags) || size == 0 {
        ALLOC_FAILURES.fetch_add(1, Ordering::Relaxed);
        return core::ptr::null_mut();
    }
    let layout = match Layout::from_size_align(size, 8) {
        Ok(l) => l,
        Err(_) => {
            ALLOC_FAILURES.fetch_add(1, Ordering::Relaxed);
            return core::ptr::null_mut();
        }
    };
    let ptr = unsafe { alloc(layout) };
    if ptr.is_null() {
        ALLOC_FAILURES.fetch_add(1, Ordering::Relaxed);
    }
    ptr
}

pub fn kzalloc(size: usize, flags: u32) -> *mut u8 {
    let ptr = kmalloc(size, flags);
    if !ptr.is_null() {
        unsafe { core::ptr::write_bytes(ptr, 0, size) };
    }
    ptr
}

pub fn kfree(ptr: *mut u8, size: usize) {
    if ptr.is_null() || size == 0 {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(size, 8) {
        unsafe { dealloc(ptr, layout) };
    }
}

pub fn allocation_failures() -> usize {
    ALLOC_FAILURES.load(Ordering::Relaxed)
}

// ---- logging ------------------------------------------------------------

pub const KERN_INFO: u8 = 6;
pub const KERN_ERR: u8 = 3;

/// Log through the kernel console.  No formatting allocation in interrupt
/// context: callers pass a static string, the console owns the sinks.
pub fn printk(level: u8, message: &str) {
    crate::io::raw_str("[kpi ");
    crate::io::raw_u64(level as u64);
    crate::io::raw_str("] ");
    crate::io::raw_str(message);
    crate::io::raw_str("\n");
}

// ---- mmio ---------------------------------------------------------------

/// Identity map.  Early boot already owns a 1 GiB direct map, so a physical
/// address below that boundary is its own virtual address.  Refuse addresses
/// beyond the map instead of returning a pointer that will fault later.
pub fn ioremap(phys: u64, size: u64) -> Option<usize> {
    const DIRECT_MAP_LIMIT: u64 = 0x4000_0000;
    if phys.checked_add(size)? > DIRECT_MAP_LIMIT {
        return None;
    }
    Some(phys as usize)
}

pub fn iounmap(_vaddr: usize) {}

pub fn readl(addr: usize) -> u32 {
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

pub fn writel(addr: usize, value: u32) {
    unsafe { core::ptr::write_volatile(addr as *mut u32, value) };
}

pub fn readb(addr: usize) -> u8 {
    unsafe { core::ptr::read_volatile(addr as *const u8) }
}

pub fn writeb(addr: usize, value: u8) {
    unsafe { core::ptr::write_volatile(addr as *mut u8, value) };
}

// ---- interrupts ---------------------------------------------------------

pub fn request_irq(vector: u32, handler: Handler, name: &str, data: usize) -> i32 {
    let rc = IRQ_TABLE.lock().register(vector, name);
    if rc == 0 {
        let index = (vector - IRQ_BASE) as usize;
        if index < MAX_IRQS {
            HANDLERS.lock()[index] = Some((handler, data));
        } else {
            let _ = IRQ_TABLE.lock().release(vector);
            return -1;
        }
        // Install the gate on first registration; one shared entry decodes
        // the vector and dispatches to the registered handler.
        unsafe { crate::idt::install_irq_gate(vector) };
    }
    rc
}

pub fn free_irq(vector: u32) -> i32 {
    let rc = IRQ_TABLE.lock().release(vector);
    if rc == 0 {
        let index = (vector - IRQ_BASE) as usize;
        if index < MAX_IRQS {
            HANDLERS.lock()[index] = None;
        }
    }
    rc
}

/// Called by the shared interrupt entry.  Returning false means no handler
/// was registered; the caller should still acknowledge the interrupt but
/// must not claim it was delivered to a driver.
pub fn dispatch(vector: u32) -> bool {
    let delivered = { IRQ_TABLE.lock().note_delivery(vector) };
    if !delivered {
        return false;
    }
    let index = (vector - IRQ_BASE) as usize;
    let handler = if index < MAX_IRQS { HANDLERS.lock()[index] } else { None };
    match handler {
        Some((f, data)) => {
            f(vector, data);
            true
        }
        None => false,
    }
}

pub fn irq_deliveries(vector: u32) -> u32 {
    IRQ_TABLE.lock().deliveries_for(vector)
}

pub fn irq_active_count() -> usize {
    IRQ_TABLE.lock().active_count()
}

pub fn irq_snapshot() -> [IrqSlot; MAX_IRQS] {
    *IRQ_TABLE.lock().snapshot()
}

pub fn irq_stats() -> (u32, u32, u32, u32) {
    let t = IRQ_TABLE.lock();
    (t.registrations, t.releases, t.rejections, t.deliveries)
}

/// Software-generated delivery, used for driver probes and coherency tests.
/// Goes through the same registration table and handler as a hardware device.
pub fn raise_irq(vector: u32) -> bool {
    dispatch(vector)
}
