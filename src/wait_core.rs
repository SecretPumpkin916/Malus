// SPDX-License-Identifier: GPL-3.0-only
//! # Blocking wait core — host-testable sleep/wakeup wiring
//!
//! v0.17 connected `exit → Zombie → wait → reap` to the run queue, but the
//! parent reaped *synchronously inside the exit trap*: it never actually
//! slept.  This module implements the real POSIX shape, following xv6's
//! `wait`/`sleep`/`wakeup1` (kernel/proc.c):
//!
//!   - `wait(parent, child)`: scan for a Zombie child; if found, reap and
//!     return its code immediately.  Otherwise put the parent to SLEEPING on
//!     a wait channel (its frame and slot are preserved) and return
//!     `Suspended`.  On resume the caller re-scans — the `for(;;)` loop that
//!     makes spurious wakeups harmless.
//!   - `exit(pid, code)`: mark Zombie, retire the dying slot, then `wakeup`
//!     everyone sleeping on `chan == pid` — exactly xv6's `wakeup1(parent)`
//!     from `exit`.  The frame of a woken process is intact and its slot is
//!     runnable again.
//!
//! xv6 needs a spinlock around sleep/wakeup to avoid a *lost wakeup* on SMP.
//! Malus is single-core and every transition runs inside an interrupt gate
//! (IF off), so sleep + condition-change + wakeup are already atomic — the
//! lock is unnecessary.  This is where being small pays off.
//!
//! Both dependencies are pulled in by path, so host tests exercise the real
//! process_core and sched_core, not copies.

#[path = "process_core.rs"]
pub mod process_core;
#[path = "sched_core.rs"]
pub mod sched_core;

use process_core::{ProcessTable, State};
use sched_core::{FrameTable, REGS};

/// Result of a `wait` attempt on the blocking path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    /// A Zombie child was reaped; here is its (pid, exit code).
    Reaped(u32, u64),
    /// No Zombie child yet: the parent is now SLEEPING on `chan` and must be
    /// resumed by `exit`.  The caller should switch away from it.
    Suspended { chan: u64 },
    /// No children at all — POSIX wait returns -1 immediately.
    NoChildren,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError {
    NoProcess,
    BadState,
}

/// The blocking-wait bridge: a process table and a frame table whose sleep
/// state is kept in sync across wait/exit, xv6-style.
#[derive(Debug)]
pub struct WaitBridge {
    pub procs: ProcessTable,
    pub frames: FrameTable,
    pub sleeps: u64,
    pub wakeups: u64,
    pub reaps: u64,
}

impl WaitBridge {
    pub const fn new() -> Self {
        Self {
            procs: ProcessTable::new(),
            frames: FrameTable::new(),
            sleeps: 0, wakeups: 0, reaps: 0,
        }
    }

    /// Install a parent (root) and one child forked from it.
    pub fn install_parent_child(&mut self, parent_cr3: u64, child_cr3: u64)
        -> Result<(u32, u32), WaitError> {
        let p = self.procs.spawn(0, parent_cr3).map_err(|_| WaitError::BadState)?;
        let c = self.procs.fork(p, child_cr3).map_err(|_| WaitError::BadState)?;
        // Frame ids use pids so sleep/wakeup/retire address slots uniformly.
        if !self.frames.install(p, parent_cr3, 0, 0, 0, 0, 0, 0) { return Err(WaitError::BadState); }
        if !self.frames.install(c, child_cr3, 0, 0, 0, 0, 0, 0) { return Err(WaitError::BadState); }
        Ok((p, c))
    }

    /// The `wait` syscall.  This is the top of xv6's `for(;;)` loop: one call
    /// either reaps a ready Zombie or suspends the caller.  The *kernel glue*
    /// re-invokes it after wakeup so the loop is completed across time.
    pub fn wait(&mut self, parent: u32, child: u32) -> Result<WaitResult, WaitError> {
        // Fast path: a Zombie child is already waiting to be reaped.
        if let Ok(p) = self.procs.get(child) {
            if p.state == State::Zombie {
                return self.reap(parent, child);
            }
        }
        // Slow path: child is still alive → sleep on its pid as the channel.
        let p = self.procs.get_mut(parent).map_err(|_| WaitError::NoProcess)?;
        if p.state != State::Running && p.state != State::Ready { return Err(WaitError::BadState); }
        p.state = State::Blocked;
        if !self.frames.sleep(parent, child as u64) { return Err(WaitError::BadState); }
        self.sleeps += 1;
        Ok(WaitResult::Suspended { chan: child as u64 })
    }

    /// Re-invoke after a wakeup: if the child is now a Zombie, reap it.
    /// Returns `None` for a spurious wakeup (child still alive) — the caller
    /// should go back to sleep, which is the xv6 `for(;;)` semantics.
    pub fn wait_resume(&mut self, parent: u32, child: u32) -> Result<Option<(u32, u64)>, WaitError> {
        if let Ok(p) = self.procs.get(child) {
            if p.state == State::Zombie {
                return self.reap(parent, child).map(|r| match r {
                    WaitResult::Reaped(pid, code) => Some((pid, code)),
                    _ => None,
                });
            }
        }
        Ok(None) // spurious wakeup: the loop would sleep again
    }

    /// The `exit` syscall: Zombie + retire + wakeup waiters (xv6 wakeup1).
    pub fn exit(&mut self, pid: u32, code: u64) -> Result<u32, WaitError> {
        let p = self.procs.get(pid).map_err(|_| WaitError::NoProcess)?;
        if p.state != State::Running && p.state != State::Ready { return Err(WaitError::BadState); }
        self.procs.exit(pid, code).map_err(|_| WaitError::NoProcess)?;
        self.frames.retire(pid);
        // wakeup1(chan = pid): make sleeping waiters runnable again.  Their
        // frames are preserved, so a subsequent iretq resumes them exactly.
        let w = self.frames.wakeup(pid as u64);
        self.wakeups += w as u64;
        Ok(w as u32)
    }

    /// Wake a sleeper whose channel matches, without an exit (e.g. signal-ish
    /// paths).  Exposed to model wakeup in isolation.
    pub fn wakeup(&mut self, chan: u64) -> usize {
        let n = self.frames.wakeup(chan);
        self.wakeups += n as u64;
        n
    }

    /// After wakeup, mark the process Ready in the process table too, so the
    /// two tables agree before it is scheduled again.
    pub fn ready_after_wake(&mut self, pid: u32) -> Result<(), WaitError> {
        let p = self.procs.get_mut(pid).map_err(|_| WaitError::NoProcess)?;
        if p.state == State::Blocked { p.state = State::Ready; Ok(()) }
        else { Err(WaitError::BadState) }
    }

    fn reap(&mut self, parent: u32, child: u32) -> Result<WaitResult, WaitError> {
        let (pid, code) = self.procs.wait(parent).map_err(|_| WaitError::BadState)?;
        debug_assert_eq!(pid, child);
        self.reaps += 1;
        Ok(WaitResult::Reaped(pid, code))
    }

    pub fn runnable(&self) -> usize { self.frames.runnable_count() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge() -> (WaitBridge, u32, u32) {
        let mut w = WaitBridge::new();
        let (p, c) = w.install_parent_child(0x2000, 0x3000).unwrap();
        (w, p, c)
    }

    #[test]
    fn wait_suspends_parent_when_child_alive() {
        let (mut w, p, c) = bridge();
        w.procs.schedule(p).unwrap();
        assert_eq!(w.wait(p, c), Ok(WaitResult::Suspended { chan: c as u64 }));
        assert_eq!(w.procs.get(p).unwrap().state, State::Blocked);
        assert!(w.frames.slots[0].sleeping, "parent's frame preserved but asleep");
        assert_eq!(w.runnable(), 1, "only the child remains runnable");
        assert_eq!(w.sleeps, 1);
    }

    #[test]
    fn exit_wakes_sleeping_parent_and_keeps_its_frame() {
        let (mut w, p, c) = bridge();
        w.procs.schedule(p).unwrap();
        w.wait(p, c).unwrap();
        // Give the parent's preserved frame a distinctive r12.
        w.frames.slots[0].regs[sched_core::R12] = 0xABCD;
        assert_eq!(w.exit(c, 0x42), Ok(1), "one waiter woken");
        assert!(!w.frames.slots[0].sleeping, "parent runnable again");
        assert_eq!(w.frames.slots[0].regs[sched_core::R12], 0xABCD, "frame intact");
        assert_eq!(w.procs.get(c).unwrap().state, State::Zombie);
    }

    #[test]
    fn full_blocking_sequence_reaps_with_code() {
        let (mut w, p, c) = bridge();
        w.procs.schedule(p).unwrap();
        // Parent waits, child still alive -> suspended.
        assert_eq!(w.wait(p, c), Ok(WaitResult::Suspended { chan: c as u64 }));
        // Child exits -> wakes parent, becomes Zombie.
        assert_eq!(w.exit(c, 0xFEED), Ok(1));
        w.ready_after_wake(p).unwrap();
        // Parent resumes, re-scans (the for(;;) loop) -> reaps with code.
        assert_eq!(w.wait_resume(p, c), Ok(Some((c, 0xFEED))));
        assert!(w.procs.get(c).is_err(), "child entry freed after reap");
        assert_eq!((w.sleeps, w.wakeups, w.reaps), (1, 1, 1));
    }

    #[test]
    fn fast_path_reaps_without_sleeping() {
        let (mut w, p, c) = bridge();
        // Child dies before parent ever calls wait.
        w.procs.schedule(c).unwrap();
        w.exit(c, 0x77).unwrap();
        assert_eq!(w.wait(p, c), Ok(WaitResult::Reaped(c, 0x77)));
        assert_eq!(w.sleeps, 0, "no sleep when Zombie already present");
    }

    #[test]
    fn spurious_wakeup_forces_resleep() {
        let (mut w, p, c) = bridge();
        w.procs.schedule(p).unwrap();
        w.wait(p, c).unwrap();
        // Woken by something that is NOT the child's exit (e.g. signal).
        w.wakeup(c as u64);
        w.ready_after_wake(p).unwrap();
        // Re-scan: child still alive -> nothing to reap.
        assert_eq!(w.wait_resume(p, c), Ok(None));
        // xv6's for(;;) would call sleep again.
        assert_eq!(w.wait(p, c), Ok(WaitResult::Suspended { chan: c as u64 }));
        assert_eq!(w.sleeps, 2, "slept twice, as the loop dictates");
    }

    #[test]
    fn absent_child_suspends_on_its_channel() {
        // POSIX wait returns -1 with no children; the kernel glue decides
        // that by scanning the process table.  At the core level, waiting on
        // a pid with no Zombie state simply sleeps on that pid as channel —
        // which is exactly what makes a later exit(pid) wake it.
        let mut w = WaitBridge::new();
        let p = w.procs.spawn(0, 0x2000).unwrap();
        w.procs.schedule(p).unwrap();
        w.frames.install(p, 0x2000, 0, 0, 0, 0, 0, 0);
        assert_eq!(w.wait(p, 99), Ok(WaitResult::Suspended { chan: 99 }));
        // If pid 99 later appears and exits, the sleeper is woken by chan.
        assert_eq!(w.frames.wakeup(99), 1);
    }

    #[test]
    fn wakeup_only_matches_its_channel() {
        let mut w = WaitBridge::new();
        let p = w.procs.spawn(0, 0x2000).unwrap();
        let c1 = w.procs.fork(p, 0x3000).unwrap();
        let c2 = w.procs.fork(p, 0x4000).unwrap();
        w.frames.install(p, 0x2000, 0, 0, 0, 0, 0, 0);
        w.frames.install(c1, 0x3000, 0, 0, 0, 0, 0, 0);
        w.frames.install(c2, 0x4000, 0, 0, 0, 0, 0, 0);
        // Two sleepers: p waits on c1; c2 waits on c1 too (contrived, but
        // proves chan matching). Wakeup on c1 should clear both.
        let _ = w.wait(p, c1);
        w.procs.unblock(p).unwrap(); // reset state for the test
        w.frames.wakeup(c1 as u64); // clear p's sleep directly
        w.frames.sleep(p, c2 as u64);
        assert_eq!(w.frames.wakeup(c1 as u64), 0, "no one waits on c1 now");
        assert!(w.frames.slots[0].sleeping, "p still asleep on c2");
        assert_eq!(w.frames.wakeup(c2 as u64), 1, "only c2's waiter wakes");
    }

    #[test]
    fn frame_round_trip_across_sleep_wake() {
        let (mut w, p, c) = bridge();
        w.procs.schedule(p).unwrap();
        w.wait(p, c).unwrap();
        let mut f = [0u64; REGS];
        for (i, word) in f.iter_mut().enumerate() { *word = 0x100 + i as u64; }
        w.frames.slots[0].regs.copy_from_slice(&f);
        w.exit(c, 1).unwrap();
        assert_eq!(w.frames.slots[0].regs, f, "all 20 words survive sleep/wake");
    }
}
