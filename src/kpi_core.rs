// SPDX-License-Identifier: GPL-3.0-only
//! Pure logic of the kernel programming interface shim.
//!
//! No architecture code, no allocator, no console.  Everything here is
//! host-testable.  The glue in `kpi.rs` binds these state machines to the
//! kernel's actual heap, console and interrupt descriptor table.
//!
//! The point of this module is *surface*, not source: device sources written
//! against a familiar internal API can be compiled in unchanged, while every
//! implementation behind that surface belongs to this kernel.

/// Allocation behaviour flags.  Names match the conventional surface so
/// external sources compile as-is; the local allocator decides what they mean.
pub const GFP_KERNEL: u32 = 0;
pub const GFP_ATOMIC: u32 = 1;
pub const GFP_DMA: u32 = 2;

/// Reject flag words the shim does not understand rather than silently
/// ignoring them: a driver asking for an unknown guarantee must find out.
pub fn gfp_valid(flags: u32) -> bool {
    flags & !(GFP_KERNEL | GFP_ATOMIC | GFP_DMA) == 0
}

pub const MAX_IRQS: usize = 16;
pub const IRQ_BASE: u32 = 0x30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrqSlot {
    pub vector: u32,
    pub name_hash: u8,
    pub active: bool,
    pub deliveries: u32,
}

/// Interrupt registration table.  Duplicate vectors are refused; a freed
/// vector can be reused.  Deliveries are counted so a driver probe can be
/// verified end to end from userspace-visible diagnostics.
pub struct IrqTable {
    slots: [IrqSlot; MAX_IRQS],
    pub registrations: u32,
    pub releases: u32,
    pub rejections: u32,
    pub deliveries: u32,
}

impl IrqTable {
    pub const fn new() -> Self {
        Self {
            slots: [IrqSlot { vector: 0, name_hash: 0, active: false, deliveries: 0 }; MAX_IRQS],
            registrations: 0,
            releases: 0,
            rejections: 0,
            deliveries: 0,
        }
    }

    fn index(&self, vector: u32) -> Option<usize> {
        self.slots.iter().position(|s| s.active && s.vector == vector)
    }

    /// Historical slot lookup: a released vector keeps its delivery count so
    /// diagnostics survive teardown.  Re-registration at the same vector
    /// starts a fresh slot, which is the expected lifetime semantics.
    fn historic(&self, vector: u32) -> Option<usize> {
        self.slots.iter().position(|s| s.vector == vector && (s.active || s.deliveries > 0))
    }

    pub fn register(&mut self, vector: u32, name: &str) -> i32 {
        if vector < IRQ_BASE || vector >= IRQ_BASE + 0x100 || self.index(vector).is_some() {
            self.rejections += 1;
            return -1;
        }
        let hash = name.bytes().fold(0u8, |acc, b| acc.wrapping_add(b));
        if let Some(slot) = self.slots.iter_mut().find(|s| !s.active) {
            *slot = IrqSlot { vector, name_hash: hash, active: true, deliveries: 0 };
            self.registrations += 1;
            0
        } else {
            self.rejections += 1;
            -1
        }
    }

    pub fn release(&mut self, vector: u32) -> i32 {
        match self.index(vector) {
            Some(i) => {
                self.slots[i].active = false;
                self.releases += 1;
                0
            }
            None => {
                self.rejections += 1;
                -1
            }
        }
    }

    pub fn note_delivery(&mut self, vector: u32) -> bool {
        match self.index(vector) {
            Some(i) => {
                self.slots[i].deliveries += 1;
                self.deliveries += 1;
                true
            }
            None => false,
        }
    }

    pub fn deliveries_for(&self, vector: u32) -> u32 {
        self.historic(vector).map(|i| self.slots[i].deliveries).unwrap_or(0)
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.active).count()
    }

    pub fn snapshot(&self) -> &[IrqSlot; MAX_IRQS] {
        &self.slots
    }
}

/// A spin lock with a contender count.  Acquisition is a single state
/// transition: a second acquire cannot corrupt the owner, it is counted and
/// rejected.  The glue layer wraps this with the appropriate interrupt mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpinState {
    locked: bool,
    pub contenders: u32,
    pub acquisitions: u32,
}

impl SpinState {
    pub const fn new() -> Self {
        Self { locked: false, contenders: 0, acquisitions: 0 }
    }

    pub fn acquire(&mut self) -> bool {
        if self.locked {
            self.contenders += 1;
            return false;
        }
        self.locked = true;
        self.acquisitions += 1;
        true
    }

    pub fn release(&mut self) -> bool {
        if !self.locked {
            return false;
        }
        self.locked = false;
        true
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }
}

/// Index-backed intrusive list.  External sources use handle-based list API;
/// this keeps the same shape without pointer aliasing in the kernel.
pub struct IndexList<const N: usize> {
    next: [Option<u8>; 16],
    slots: [bool; 16],
    head: Option<u8>,
    count: u8,
}

impl<const N: usize> IndexList<N> {
    pub const fn new() -> Self {
        assert!(N <= 16);
        Self { next: [None; 16], slots: [false; 16], head: None, count: 0 }
    }

    pub fn push(&mut self, item: u8) -> bool {
        if item as usize >= N || self.slots[item as usize] {
            return false;
        }
        self.slots[item as usize] = true;
        self.next[item as usize] = self.head;
        self.head = Some(item);
        self.count += 1;
        true
    }

    pub fn remove(&mut self, item: u8) -> bool {
        if item as usize >= N || !self.slots[item as usize] {
            return false;
        }
        let mut cur = self.head;
        let mut prev: Option<u8> = None;
        while let Some(c) = cur {
            if c == item {
                match prev {
                    Some(p) => self.next[p as usize] = self.next[c as usize],
                    None => self.head = self.next[c as usize],
                }
                self.next[c as usize] = None;
                self.slots[c as usize] = false;
                self.count -= 1;
                return true;
            }
            prev = Some(c);
            cur = self.next[c as usize];
        }
        false
    }

    pub fn contains(&self, item: u8) -> bool {
        (item as usize) < N && self.slots[item as usize]
    }

    pub fn len(&self) -> u8 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = u8> + '_ {
        let mut cur = self.head;
        core::iter::from_fn(move || {
            let c = cur?;
            cur = self.next[c as usize];
            Some(c)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gfp_flags_are_checked() {
        assert!(gfp_valid(GFP_KERNEL));
        assert!(gfp_valid(GFP_ATOMIC | GFP_DMA));
        assert!(!gfp_valid(0x100));
    }

    #[test]
    fn irq_register_duplicate_refused_release_reuses() {
        let mut t = IrqTable::new();
        assert_eq!(t.register(IRQ_BASE, "card"), 0);
        assert_eq!(t.register(IRQ_BASE, "card2"), -1);
        assert_eq!(t.active_count(), 1);
        assert_eq!(t.release(IRQ_BASE), 0);
        assert_eq!(t.register(IRQ_BASE, "card3"), 0);
        assert_eq!(t.rejections, 1);
    }

    #[test]
    fn irq_vector_range_enforced() {
        let mut t = IrqTable::new();
        assert_eq!(t.register(0x10, "low"), -1);
        assert_eq!(t.register(IRQ_BASE + 0x100, "high"), -1);
    }

    #[test]
    fn irq_deliveries_counted_per_vector() {
        let mut t = IrqTable::new();
        t.register(IRQ_BASE + 1, "a");
        t.register(IRQ_BASE + 2, "b");
        assert!(t.note_delivery(IRQ_BASE + 1));
        assert!(t.note_delivery(IRQ_BASE + 1));
        assert!(!t.note_delivery(IRQ_BASE + 9));
        assert_eq!(t.deliveries_for(IRQ_BASE + 1), 2);
        assert_eq!(t.deliveries_for(IRQ_BASE + 2), 0);
        assert_eq!(t.deliveries, 2);
    }

    #[test]
    fn spin_state_rejects_second_acquire() {
        let mut s = SpinState::new();
        assert!(s.acquire());
        assert!(!s.acquire());
        assert_eq!(s.contenders, 1);
        assert!(s.release());
        assert!(!s.release());
        assert_eq!(s.acquisitions, 1);
    }

    #[test]
    fn index_list_push_remove_iterate() {
        let mut l: IndexList<4> = IndexList::new();
        assert!(l.push(1));
        assert!(l.push(2));
        assert!(l.push(3));
        assert!(!l.push(1));
        assert!(!l.push(9));
        let mut order = [0u8; 3];
        let mut n = 0;
        for item in l.iter() {
            order[n] = item;
            n += 1;
        }
        assert_eq!(&order[..n], &[3, 2, 1]);
        assert!(l.remove(2));
        n = 0;
        for item in l.iter() {
            order[n] = item;
            n += 1;
        }
        assert_eq!(&order[..n], &[3, 1]);
        assert_eq!(l.len(), 2);
    }
}
