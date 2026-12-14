// SPDX-License-Identifier: GPL-3.0-only
//! # Priority-inheritance core — host-testable
//!
//! v0.19 gave each process a declared class with a one-way (downgrade-only)
//! rule, and v0.20 gave classes proportional timeslices.  None of that helps
//! when a low-priority process holds a lock a high-priority process needs:
//! the high-priority waiter blocks, the low-priority owner keeps only its
//! tiny Background slice, and the lock is released at a crawl.  That is the
//! classic *priority inversion*, and the fix is priority inheritance (PIP):
//!
//!   - while a waiter blocks on a lock, the owner temporarily runs at
//!     `max(owner declared class, highest waiting class)` — it "borrows" the
//!     waiter's urgency so it can finish the critical section and unlock;
//!   - the borrow is an **effective** class.  The declared class never moves
//!     up — P0 (one-way narrowing) stays intact.  On unlock the effective
//!     class falls back to whatever the remaining waiters justify;
//!   - on unlock the lock is handed to the highest-class waiter, so the most
//!     urgent contender resumes first.
//!
//! This module is pure logic: it knows nothing about CR3s or timer stubs.
//! Host tests import the real `sched_core` by path to prove the borrowed
//! class actually changes CPU share, not just a stored field.  The ring-3
//! glue in `pi.rs` drives this same type from the 0x80 trap.

/// Borrowed classes are plain u8, same discriminants as `contract::Class`:
/// 0 Background, 1 Utility, 2 Standard, 3 Interactive.  Higher is more
/// urgent.  Kept local so this file compiles standalone under `rustc --test`.
pub const CLASS_BACKGROUND: u8 = 0;
pub const CLASS_UTILITY: u8 = 1;
pub const CLASS_STANDARD: u8 = 2;
pub const CLASS_INTERACTIVE: u8 = 3;

pub const MAX_WAITERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockResult {
    /// Lock was free or already owned by this caller; it now owns the lock.
    Acquired,
    /// Lock is held by `owner`; caller is queued as a waiter.
    Blocked { owner: u32 },
    /// Table is full — the wait queue cannot accept another contender.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockResult {
    /// Unlocked and handed to `next` (Some when a waiter was promoted).
    Released { next: Option<u32> },
    /// Caller does not own the lock — a no-op, counted as ignored.
    NotOwner,
}

/// A single mutex with a bounded, priority-ordered wait queue.
#[derive(Clone, Debug)]
pub struct PiLock {
    pub owner: Option<u32>,
    pub waiter: [Option<(u32, u8)>; MAX_WAITERS], // (pid, declared class)
    pub wait_count: usize,
}

impl PiLock {
    pub const fn new() -> Self {
        Self {
            owner: None,
            waiter: [None; MAX_WAITERS],
            wait_count: 0,
        }
    }

    /// Highest declared class currently queued, or `owner_class` if nobody
    /// waits.  This is the class the owner should *effectively* run at.
    pub fn effective_for(&self, owner_class: u8) -> u8 {
        let mut e = owner_class;
        for i in 0..self.wait_count {
            if let Some((_, c)) = self.waiter[i] {
                if c > e { e = c; }
            }
        }
        e
    }

    /// The most urgent waiter (highest declared class, ties by earliest
    /// arrival) — the process the lock is handed to on unlock.
    fn top_waiter(&self) -> Option<(u32, u8, usize)> {
        let mut best: Option<(u32, u8, usize)> = None;
        for i in 0..self.wait_count {
            if let Some((pid, c)) = self.waiter[i] {
                let take = match best {
                    None => true,
                    Some((_, bc, _)) => c > bc,
                };
                if take { best = Some((pid, c, i)); }
            }
        }
        best
    }

    /// Acquire.  Free -> take ownership.  Same owner -> recursive, no queue.
    /// Otherwise queue as a waiter; this may raise the owner's effective
    /// class, which the caller observes via `effective_for`.
    pub fn lock(&mut self, pid: u32, class: u8) -> LockResult {
        match self.owner {
            None => { self.owner = Some(pid); LockResult::Acquired }
            Some(o) if o == pid => LockResult::Acquired,
            Some(o) => {
                if self.wait_count >= MAX_WAITERS { return LockResult::Full; }
                self.waiter[self.wait_count] = Some((pid, class));
                self.wait_count += 1;
                LockResult::Blocked { owner: o }
            }
        }
    }

    /// Release.  Only the owner may unlock.  The most urgent waiter becomes
    /// the new owner and is removed from the queue; remaining waiters keep
    /// borrowing into the new owner.
    pub fn unlock(&mut self, pid: u32) -> UnlockResult {
        if self.owner != Some(pid) { return UnlockResult::NotOwner; }
        match self.top_waiter() {
            Some((next, _, idx)) => {
                self.waiter[idx] = None;
                // Compact the queue, preserving arrival order.
                for i in idx..self.wait_count.saturating_sub(1) {
                    self.waiter[i] = self.waiter[i + 1];
                }
                self.wait_count -= 1;
                self.owner = Some(next);
                UnlockResult::Released { next: Some(next) }
            }
            None => {
                self.owner = None;
                UnlockResult::Released { next: None }
            }
        }
    }
}

/// The whole PIP state: declared classes (immutable upward) plus one lock.
/// A real kernel may have many locks; one is enough to prove inheritance and
/// is exactly what the two-process ring-3 demo drives.
#[derive(Clone, Debug)]
pub struct PiTable {
    pub lock: PiLock,
    /// Declared class per pid — indexed directly by pid (1..MAX_WAITERS-1; 0 unused).
    pub declared: [u8; MAX_WAITERS],
    /// How many times an owner's effective class was raised above its declared class.
    pub boosts: u64,
    /// How many times a borrowed class was returned toward the declared class.
    pub restorations: u64,
    /// Rejected unlock attempts by non-owners — observable, never silent.
    pub ignored_unlocks: u64,
}

impl PiTable {
    pub const fn new() -> Self {
        Self {
            lock: PiLock::new(),
            declared: [CLASS_STANDARD; MAX_WAITERS],
            boosts: 0,
            restorations: 0,
            ignored_unlocks: 0,
        }
    }

    /// Install a process with an initial declared class — the moment before
    /// the P0 rule starts applying.  Mirrors `install_with_class`; afterwards
    /// only `declare` (downgrade) may change it.
    pub fn install(&mut self, pid: u32, class: u8) -> bool {
        if class > CLASS_INTERACTIVE { return false; }
        let i = pid as usize;
        if i >= MAX_WAITERS { return false; }
        self.declared[i] = class;
        true
    }

    /// P0 one-way narrowing: a process may only lower its own declared class.
    /// Escalation is refused, exactly like the arbiter and `sched_core`.
    pub fn declare(&mut self, pid: u32, class: u8) -> bool {
        if class > CLASS_INTERACTIVE { return false; }
        let i = pid as usize;
        if i >= MAX_WAITERS { return false; }
        if class <= self.declared[i] { self.declared[i] = class; true }
        else { false }
    }

    pub fn class_of(&self, pid: u32) -> u8 {
        self.declared.get(pid as usize).copied().unwrap_or(CLASS_STANDARD)
    }

    /// Effective class of `pid`: its declared class, borrowed up to the most
    /// urgent waiter if it owns the lock.  Declared values are read-only here.
    pub fn effective(&self, pid: u32) -> u8 {
        let declared = self.class_of(pid);
        if self.lock.owner == Some(pid) {
            self.lock.effective_for(declared)
        } else {
            declared
        }
    }

    pub fn lock(&mut self, pid: u32) -> LockResult {
        let owner_before = self.lock.owner;
        let class = self.class_of(pid);
        let effective_before = owner_before.map(|o| self.effective(o)).unwrap_or(0);
        let r = self.lock.lock(pid, class);
        // A new, more urgent waiter may have raised the owner's effective class.
        if let Some(o) = owner_before {
            if self.effective(o) > effective_before { self.boosts += 1; }
        }
        r
    }

    pub fn unlock(&mut self, pid: u32) -> UnlockResult {
        let effective_before = if self.lock.owner == Some(pid) { self.effective(pid) } else { 0 };
        let r = self.lock.unlock(pid);
        if r == UnlockResult::NotOwner {
            self.ignored_unlocks += 1;
        } else if effective_before > self.class_of(pid) {
            // The departing owner had borrowed a higher class; it is returned.
            self.restorations += 1;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_lock_is_acquired() {
        let mut p = PiTable::new();
        assert_eq!(p.lock(1), LockResult::Acquired);
        assert_eq!(p.lock.owner, Some(1));
        assert_eq!(p.effective(1), CLASS_STANDARD, "no waiter -> declared unchanged");
    }

    #[test]
    fn recursive_lock_does_not_queue() {
        let mut p = PiTable::new();
        assert_eq!(p.lock(1), LockResult::Acquired);
        assert_eq!(p.lock(1), LockResult::Acquired);
        assert_eq!(p.lock.wait_count, 0);
    }

    #[test]
    fn blocked_waiter_reports_owner() {
        let mut p = PiTable::new();
        p.install(1, CLASS_BACKGROUND);
        assert_eq!(p.lock(1), LockResult::Acquired);
        assert_eq!(p.lock(2), LockResult::Blocked { owner: 1 });
        assert_eq!(p.lock.wait_count, 1);
        assert_eq!(p.lock.owner, Some(1), "owner does not change on contention");
    }

    #[test]
    fn urgent_waiter_borrows_effective_class() {
        // Classic inversion setup: Background owner, Interactive waiter.
        let mut p = PiTable::new();
        p.install(1, CLASS_BACKGROUND);
        p.install(2, CLASS_INTERACTIVE);
        assert_eq!(p.lock(1), LockResult::Acquired);
        assert_eq!(p.effective(1), CLASS_BACKGROUND, "before waiter");
        assert_eq!(p.lock(2), LockResult::Blocked { owner: 1 });
        assert_eq!(p.effective(1), CLASS_INTERACTIVE, "owner borrows waiter's class");
        assert_eq!(p.class_of(1), CLASS_BACKGROUND, "declared never moves up (P0 intact)");
        assert_eq!(p.boosts, 1);
    }

    #[test]
    fn unlock_returns_borrowed_class_and_promotes_waiter() {
        let mut p = PiTable::new();
        p.install(1, CLASS_BACKGROUND);
        p.install(2, CLASS_INTERACTIVE);
        p.lock(1);
        p.lock(2);
        assert_eq!(p.effective(1), CLASS_INTERACTIVE);
        match p.unlock(1) {
            UnlockResult::Released { next } => assert_eq!(next, Some(2)),
            other => panic!("expected release with promotion, got {:?}", other),
        }
        assert_eq!(p.lock.owner, Some(2), "highest-class waiter now owns it");
        assert_eq!(p.lock.wait_count, 0);
        assert_eq!(p.effective(1), CLASS_BACKGROUND, "former owner back to declared");
        assert_eq!(p.restorations, 1);
    }

    #[test]
    fn highest_class_waiter_wins_handoff() {
        // Three waiters of mixed class: the Interactive one must be promoted,
        // not the first arrival (Utility).
        let mut p = PiTable::new();
        p.install(1, CLASS_BACKGROUND);
        p.install(2, CLASS_UTILITY);
        p.install(3, CLASS_INTERACTIVE);
        p.install(4, CLASS_STANDARD);
        p.lock(1);
        p.lock(2); // Utility arrives first
        p.lock(3); // Interactive arrives second
        p.lock(4);
        assert_eq!(p.effective(1), CLASS_INTERACTIVE, "max of all waiters");
        match p.unlock(1) {
            UnlockResult::Released { next } => assert_eq!(next, Some(3), "Interactive promoted"),
            other => panic!("unexpected {:?}", other),
        }
        assert_eq!(p.lock.wait_count, 2, "remaining waiters still queued");
        assert_eq!(p.effective(3), CLASS_INTERACTIVE, "new owner keeps its own high class");
    }

    #[test]
    fn non_owner_unlock_is_refused_and_counted() {
        let mut p = PiTable::new();
        p.lock(1);
        assert_eq!(p.unlock(2), UnlockResult::NotOwner);
        assert_eq!(p.lock.owner, Some(1));
        assert_eq!(p.ignored_unlocks, 1);
    }

    #[test]
    fn declare_only_narrows() {
        let mut p = PiTable::new();
        p.declare(1, CLASS_INTERACTIVE);
        assert!(p.declare(1, CLASS_STANDARD), "downgrade legal");
        assert!(!p.declare(1, CLASS_INTERACTIVE), "escalation refused (P0)");
        assert_eq!(p.class_of(1), CLASS_STANDARD);
    }

    #[test]
    fn wait_queue_full_is_refused() {
        let mut p = PiTable::new();
        p.lock(1);
        for pid in 2..(MAX_WAITERS as u32 + 2) {
            let _ = p.lock(pid);
        }
        assert_eq!(p.lock.wait_count, MAX_WAITERS);
        assert_eq!(p.lock(99), LockResult::Full);
    }
}
