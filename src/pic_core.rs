// SPDX-License-Identifier: GPL-3.0-only
//! # Transitive priority inheritance — host-testable core
//!
//! v0.21 proved single-lock PIP: a high-class waiter lends its class to the
//! lock owner.  That breaks down the moment the chain is longer than one hop:
//!
//!   L (Background) holds lock A
//!   M (Utility)    holds lock B, then blocks on A
//!   H (Interactive) blocks on B
//!
//! H cannot run until M releases B; M cannot run until L releases A.  A
//! single-lock owner check only boosts M — L still crawls on a 1-tick slice
//! and the whole chain stays blocked.  The fix is the *transitive closure*:
//! the urgency propagates along the hold/wait edges until it reaches L.
//!
//!   effective(p) = max(declared(p),
//!                      effective(w) for every w waiting on a lock p holds)
//!
//! This is a fixed point over a finite graph.  A lock cycle is a deadlock;
//! the wait-for walk cuts it instead of recursing forever, and `detect_cycle`
//! makes the condition observable rather than silent.
//!
//! Pure logic: no CR3s, no timers.  `pi.rs` drives the same type from ring 3.

pub const CLASS_BACKGROUND: u8 = 0;
pub const CLASS_UTILITY: u8 = 1;
pub const CLASS_STANDARD: u8 = 2;
pub const CLASS_INTERACTIVE: u8 = 3;

pub const MAX_PROCS: usize = 8;
pub const MAX_LOCKS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOutcome {
    /// Lock was free (or already ours); caller now holds it.
    Acquired,
    /// Lock is held by `owner`; caller is queued as a waiter.
    Blocked { owner: usize },
    /// Unknown lock id.
    BadLock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockOutcome {
    /// Released; handed to `next` when a waiter of highest effective class exists.
    Released { next: Option<usize> },
    /// Caller does not own the lock — refused, no state change.
    NotOwner,
    /// Unknown lock id.
    BadLock,
}

#[derive(Clone, Debug)]
pub struct PicTable {
    /// Declared classes — immutable upward (P0 intact, same rule as P0 in pi_core).
    pub declared: [u8; MAX_PROCS],
    /// Bitmask of lock ids each process holds.
    pub held: [u64; MAX_PROCS],
    /// Lock id a process is currently blocked on, if any.
    pub waiting: [Option<usize>; MAX_PROCS],
    /// Owner of each lock, if held.
    pub owner: [Option<usize>; MAX_LOCKS],
    /// Number of times some process's effective class rose on a lock attempt.
    pub boosts: u64,
    /// Number of times some process's effective class fell on an unlock.
    pub restorations: u64,
    /// Number of lock attempts that closed a wait-for cycle (deadlock).
    pub cycles_detected: u64,
}

impl PicTable {
    pub const fn new() -> Self {
        Self {
            declared: [CLASS_STANDARD; MAX_PROCS],
            held: [0; MAX_PROCS],
            waiting: [None; MAX_PROCS],
            owner: [None; MAX_LOCKS],
            boosts: 0,
            restorations: 0,
            cycles_detected: 0,
        }
    }

    pub fn install(&mut self, pid: usize, class: u8) -> bool {
        if pid >= MAX_PROCS || class > CLASS_INTERACTIVE { return false; }
        self.declared[pid] = class;
        true
    }

    /// Transitive effective class.  `visited` is copied per branch, so a node
    /// reached on one edge does not poison a sibling edge — only a true
    /// ancestor on the current path cuts the recursion.
    fn effective_inner(&self, pid: usize, visited: u64) -> u8 {
        if visited & (1u64 << pid) != 0 {
            return self.declared[pid]; // cycle: cut, no propagation through it
        }
        let path = visited | (1u64 << pid);
        let mut best = self.declared[pid];
        for l in 0..MAX_LOCKS {
            if self.held[pid] & (1u64 << l) == 0 { continue; }
            for w in 0..MAX_PROCS {
                if self.waiting[w] == Some(l) {
                    let we = self.effective_inner(w, path);
                    if we > best { best = we; }
                }
            }
        }
        best
    }

    pub fn effective(&self, pid: usize) -> u8 {
        if pid >= MAX_PROCS { return CLASS_STANDARD; }
        self.effective_inner(pid, 0)
    }

    /// Wait-for graph edge: w -> owner(lock w waits on).  True when walking
    /// from `pid` reaches `pid` again (a deadlock cycle).
    fn reaches(&self, from: usize, target: usize, seen: &mut u64) -> bool {
        let l = match self.waiting[from] { Some(l) => l, None => return false };
        let o = match self.owner[l] { Some(o) => o, None => return false };
        if o == target { return true; }
        if *seen & (1u64 << o) != 0 { return false; }
        *seen |= 1u64 << o;
        self.reaches(o, target, seen)
    }

    pub fn detect_cycle(&self) -> bool {
        for w in 0..MAX_PROCS {
            if self.waiting[w].is_some() && self.reaches(w, w, &mut 0) {
                return true;
            }
        }
        false
    }

    fn snapshot(&self) -> [u8; MAX_PROCS] {
        let mut s = [CLASS_STANDARD; MAX_PROCS];
        for p in 0..MAX_PROCS { s[p] = self.effective(p); }
        s
    }

    pub fn lock(&mut self, pid: usize, lock: usize) -> LockOutcome {
        if pid >= MAX_PROCS || lock >= MAX_LOCKS { return LockOutcome::BadLock; }
        let before = self.snapshot();
        match self.owner[lock] {
            None => {
                self.owner[lock] = Some(pid);
                self.held[pid] |= 1u64 << lock;
                self.waiting[pid] = None;
                LockOutcome::Acquired
            }
            Some(o) if o == pid => LockOutcome::Acquired,
            Some(o) => {
                self.waiting[pid] = Some(lock);
                let after = self.snapshot();
                for i in 0..MAX_PROCS {
                    if after[i] > before[i] { self.boosts += 1; }
                }
                if self.detect_cycle() { self.cycles_detected += 1; }
                LockOutcome::Blocked { owner: o }
            }
        }
    }

    pub fn unlock(&mut self, pid: usize, lock: usize) -> UnlockOutcome {
        if pid >= MAX_PROCS || lock >= MAX_LOCKS { return UnlockOutcome::BadLock; }
        if self.owner[lock] != Some(pid) { return UnlockOutcome::NotOwner; }
        let before = self.snapshot();

        // Hand off to the waiter with the highest effective class (which may
        // itself be borrowed from a deeper link, not just its declared class).
        let mut best: Option<(usize, u8)> = None;
        for w in 0..MAX_PROCS {
            if self.waiting[w] == Some(lock) {
                let e = self.effective(w);
                if best.map_or(true, |(_, be)| e > be) { best = Some((w, e)); }
            }
        }

        self.held[pid] &= !(1u64 << lock);
        match best {
            Some((w, _)) => {
                self.waiting[w] = None;
                self.owner[lock] = Some(w);
                self.held[w] |= 1u64 << lock;
            }
            None => { self.owner[lock] = None; }
        }

        let after = self.snapshot();
        for i in 0..MAX_PROCS {
            if after[i] < before[i] { self.restorations += 1; }
        }
        UnlockOutcome::Released { next: best.map(|(w, _)| w) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L holds A, M holds B — the two-lock inversion chain base state.
    fn chain() -> PicTable {
        let mut p = PicTable::new();
        p.install(0, CLASS_BACKGROUND);
        p.install(1, CLASS_UTILITY);
        p.install(2, CLASS_INTERACTIVE);
        assert_eq!(p.lock(0, 0), LockOutcome::Acquired); // L : A
        assert_eq!(p.lock(1, 1), LockOutcome::Acquired); // M : B
        p
    }

    #[test]
    fn free_lock_is_acquired() {
        let mut p = PicTable::new();
        assert_eq!(p.lock(3, 2), LockOutcome::Acquired);
        assert_eq!(p.owner[2], Some(3));
        assert_eq!(p.effective(3), CLASS_STANDARD);
    }

    #[test]
    fn direct_waiter_borrows_one_hop() {
        let mut p = PicTable::new();
        p.install(0, CLASS_BACKGROUND);
        p.install(1, CLASS_INTERACTIVE);
        p.lock(0, 0);
        assert_eq!(p.lock(1, 0), LockOutcome::Blocked { owner: 0 });
        assert_eq!(p.effective(0), CLASS_INTERACTIVE);
        assert_eq!(p.declared[0], CLASS_BACKGROUND, "P0 intact");
    }

    #[test]
    fn transitive_boost_reaches_bottom_of_chain() {
        let mut p = chain();
        assert_eq!(p.effective(0), CLASS_BACKGROUND);
        assert_eq!(p.effective(1), CLASS_UTILITY);

        // H waits on B, held by M -> M borrows Interactive.
        assert_eq!(p.lock(2, 1), LockOutcome::Blocked { owner: 1 });
        assert_eq!(p.effective(1), CLASS_INTERACTIVE, "M borrowed from H");
        assert_eq!(p.effective(0), CLASS_BACKGROUND, "L not in chain yet");

        // M (now effectively Interactive) waits on A, held by L -> L borrows
        // through M.  This is the hop single-lock PIP cannot perform.
        assert_eq!(p.lock(1, 0), LockOutcome::Blocked { owner: 0 });
        assert_eq!(p.effective(0), CLASS_INTERACTIVE, "transitive: H -> M -> L");
        assert_eq!(p.declared[0], CLASS_BACKGROUND, "declared never moves up");
    }

    #[test]
    fn boost_count_reflects_chain_width() {
        let mut p = chain();
        p.lock(2, 1); // raises M
        p.lock(1, 0); // raises L
        assert_eq!(p.boosts, 2, "two processes were boosted along the chain");
    }

    #[test]
    fn unlock_restores_transitive_class_stepwise() {
        let mut p = chain();
        p.lock(2, 1);
        p.lock(1, 0);
        assert_eq!(p.effective(0), CLASS_INTERACTIVE);

        // L releases A -> handed to M; L loses the borrow immediately.
        match p.unlock(0, 0) {
            UnlockOutcome::Released { next } => assert_eq!(next, Some(1)),
            other => panic!("expected handoff, got {:?}", other),
        }
        assert_eq!(p.effective(0), CLASS_BACKGROUND, "L returned its borrow");
        // M now holds both A and B, and H still waits on B -> still borrowed.
        assert_eq!(p.effective(1), CLASS_INTERACTIVE, "M keeps the torch");

        // M releases A (no waiters), then B -> handed to H, M returns to own.
        assert_eq!(p.unlock(1, 0), UnlockOutcome::Released { next: None });
        match p.unlock(1, 1) {
            UnlockOutcome::Released { next } => assert_eq!(next, Some(2)),
            other => panic!("expected H promotion, got {:?}", other),
        }
        assert_eq!(p.effective(1), CLASS_UTILITY, "M finally back to declared");
        assert_eq!(p.effective(2), CLASS_INTERACTIVE, "H runs at its own class");
    }

    #[test]
    fn highest_effective_waiter_wins_handoff() {
        let mut p = PicTable::new();
        p.install(0, CLASS_STANDARD);
        p.install(1, CLASS_UTILITY);
        p.install(2, CLASS_INTERACTIVE);
        p.lock(0, 0);
        p.lock(2, 3);        // H holds an unrelated lock 3
        p.install(3, CLASS_BACKGROUND);
        p.lock(3, 3);        // low waiter deeper
        // Both 1 (Utility) and 2 (Interactive, via declared) wait on A.
        p.lock(1, 0);
        p.lock(2, 0);
        assert_eq!(p.effective(0), CLASS_INTERACTIVE);
        match p.unlock(0, 0) {
            UnlockOutcome::Released { next } => assert_eq!(next, Some(2)),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn deadlock_cycle_is_detected_not_infinite() {
        let mut p = PicTable::new();
        p.install(0, CLASS_BACKGROUND);
        p.install(1, CLASS_INTERACTIVE);
        p.lock(0, 0);
        p.lock(1, 1);
        p.lock(0, 1); // L waits on B (M holds)
        p.lock(1, 0); // M waits on A (L holds) -> cycle
        assert!(p.detect_cycle(), "wait-for cycle visible");
        assert!(p.cycles_detected >= 1, "cycle counted on the closing edge");
        // Effective computation terminates; cycle edge is cut.
        let _ = p.effective(0);
        let _ = p.effective(1);
    }

    #[test]
    fn non_owner_unlock_is_refused() {
        let mut p = PicTable::new();
        p.lock(0, 0);
        assert_eq!(p.unlock(1, 0), UnlockOutcome::NotOwner);
        assert_eq!(p.owner[0], Some(0));
    }

    #[test]
    fn bad_lock_ids_are_rejected() {
        let mut p = PicTable::new();
        assert_eq!(p.lock(0, MAX_LOCKS), LockOutcome::BadLock);
        assert_eq!(p.unlock(0, MAX_LOCKS), UnlockOutcome::BadLock);
    }

    #[test]
    fn recursive_lock_does_not_queue() {
        let mut p = PicTable::new();
        assert_eq!(p.lock(0, 0), LockOutcome::Acquired);
        assert_eq!(p.lock(0, 0), LockOutcome::Acquired);
        assert_eq!(p.waiting[0], None);
    }
}
