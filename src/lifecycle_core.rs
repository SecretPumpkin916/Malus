// SPDX-License-Identifier: GPL-3.0-only
//! # Process lifecycle core — host-testable wiring
//!
//! The arbiter/scheduler knows *frames and CR3s*; the process table knows
//! *pids, parents, exit codes and Zombie state*.  Until now they were two
//! halves: `process_core::exit/wait` passed its host tests, and ring-3
//! processes were scheduled by `sched_core::FrameTable`, but a running
//! process could never die — the exit state machine was never connected to
//! the run queue.
//!
//! `Lifecycle` is that connection.  It keeps a pid↔slot map and drives the
//! exact sequence a real `int $0x80` exit takes on the preemptive path:
//!
//!   1. `exit(pid, code)`: process table entry → Zombie (kept, so `wait` can
//!      still read its code); its scheduling slot is retired at once so the
//!      dead process is never picked again.
//!   2. `wait(parent)`: reaps the oldest Zombie child, returns its code, and
//!      frees the process-table entry.
//!   3. the run queue converges to the surviving processes.
//!
//! No hardware here — `lifecycle.rs` calls the same operations on the real
//! ring-3 path.  Both modules are pulled in by path so host tests exercise
//! the *actual* process_core and sched_core, not copies.

#[path = "process_core.rs"]
pub mod process_core;
#[path = "sched_core.rs"]
pub mod sched_core;

use process_core::{ProcessTable, State};
use sched_core::{FrameTable, REGS};

/// One process's identity on both sides of the wiring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub pid: u32,
    pub slot: usize,
}

/// The lifecycle bridge: a process table and a scheduling frame table kept in
/// sync across exits and waits.  Fixed capacity, no allocator.
#[derive(Debug)]
pub struct Lifecycle {
    pub procs: ProcessTable,
    pub frames: FrameTable,
    /// Active bindings, dense; index = order of installation.
    bindings: [Option<Binding>; sched_core::MAX_PROCS],
    map_len: usize,
    pub exits: u64,
    pub waits: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifeError {
    NoProcess,
    NotRunning,
    NoChild,
    TableFull,
}

impl Lifecycle {
    pub const fn new() -> Self {
        Self {
            procs: ProcessTable::new(),
            frames: FrameTable::new(),
            bindings: [None; sched_core::MAX_PROCS],
            map_len: 0,
            exits: 0,
            waits: 0,
        }
    }

    /// Install a process on both tables.  `parent` is a pid already present
    /// (or 0 for the root).  The process starts Ready and runnable.
    pub fn install(&mut self, pid: u32, parent: u32, cr3: u64, class: u8,
                   seed_r12: u64) -> Result<Binding, LifeError> {
        if self.map_len >= self.bindings.len() { return Err(LifeError::TableFull); }
        let slot = self.bindings[..self.map_len].iter().position(|b| b.is_none())
            .unwrap_or(self.map_len);
        if slot >= self.bindings.len() { return Err(LifeError::TableFull); }
        // Use the pid as the frame id so retire() can find the slot by id.
        if !self.frames.install_with_class(pid, cr3, 0, 0, 0, 0, 0, seed_r12, class) {
            return Err(LifeError::TableFull);
        }
        let spawned = if parent == 0 {
            self.procs.spawn(0, cr3)
        } else {
            // A true child of an existing parent; cr3 already built by caller.
            self.procs.fork(parent, cr3)
        };
        let real_pid = match spawned {
            Ok(p) if p == pid => p,
            Ok(_) => {
                // pid mismatch: roll back the frame to keep tables in sync.
                let _ = self.frames.retire(pid);
                return Err(LifeError::TableFull);
            }
            Err(_) => { let _ = self.frames.retire(pid); return Err(LifeError::NoProcess); }
        };
        let b = Binding { pid: real_pid, slot };
        self.bindings[slot] = Some(b);
        if slot == self.map_len { self.map_len += 1; }
        Ok(b)
    }

    /// pid of the process currently scheduled on the frame table.
    pub fn current_pid(&self) -> Option<u32> {
        self.bindings
            .iter()
            .flatten()
            .find(|b| b.slot == self.frames.current)
            .map(|b| b.pid)
    }

    /// Ring-3 `exit(code)`: keep the process-table entry as Zombie but retire
    /// its run-queue slot immediately.  Returns the pid that died.
    pub fn exit(&mut self, pid: u32, code: u64) -> Result<u32, LifeError> {
        let b = self.binding_of(pid).ok_or(LifeError::NoProcess)?;
        let p = self.procs.get(pid).map_err(|_| LifeError::NoProcess)?;
        if p.state != State::Running && p.state != State::Ready {
            return Err(LifeError::NotRunning);
        }
        self.procs.exit(pid, code).map_err(|_| LifeError::NoProcess)?;
        if !self.frames.retire(pid) { return Err(LifeError::NoProcess); }
        self.exits += 1;
        Ok(b.pid)
    }

    /// Parent `wait`: reap an oldest Zombie child, return (child pid, code).
    /// The process-table entry becomes Free; no scheduling slot remains.
    pub fn wait(&mut self, parent: u32) -> Result<(u32, u64), LifeError> {
        let (pid, code) = self.procs.wait(parent).map_err(|_| LifeError::NoChild)?;
        // Drop the binding so a later install can reuse the slot.
        if let Some(b) = self.bindings.iter_mut().find(|b| b.map(|x| x.pid) == Some(pid)) {
            *b = None;
        }
        self.waits += 1;
        Ok((pid, code))
    }

    /// Number of runnable processes left after exits.
    pub fn runnable(&self) -> usize {
        self.frames.active_count()
    }

    /// Drive one scheduler tick over the real frame table.
    pub fn tick(&mut self, regs: &[u64; REGS], cr3: u64) -> ([u64; REGS], u64) {
        self.frames.tick(regs, cr3)
    }

    fn binding_of(&self, pid: u32) -> Option<Binding> {
        self.bindings.iter().flatten().copied().find(|b| b.pid == pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install_parent_child() -> Lifecycle {
        let mut l = Lifecycle::new();
        // pid 1 = parent root, pid 2 = child forked from pid 1.
        l.install(1, 0, 0x2000, sched_core::CLASS_STANDARD, 0x1000).unwrap();
        l.install(2, 1, 0x3000, sched_core::CLASS_STANDARD, 0x2000).unwrap();
        l
    }

    #[test]
    fn install_binds_both_tables() {
        let l = install_parent_child();
        assert_eq!(l.runnable(), 2);
        assert_eq!(l.procs.get(1).unwrap().state, State::Ready);
        assert_eq!(l.procs.get(2).unwrap().parent, 1);
        assert_eq!(l.frames.slots[0].regs[sched_core::R12], 0x1000);
    }

    #[test]
    fn exit_makes_zombie_and_retires_slot() {
        let mut l = install_parent_child();
        // Mark child Running first (a real exit comes from a running process).
        l.procs.schedule(2).unwrap();
        assert_eq!(l.exit(2, 0x2A), Ok(2));
        assert_eq!(l.procs.get(2).unwrap().state, State::Zombie);
        assert_eq!(l.procs.get(2).unwrap().exit_code, 0x2A);
        assert_eq!(l.runnable(), 1, "dead process leaves the run queue at once");
        assert_eq!(l.exits, 1);
    }

    #[test]
    fn zombie_keeps_code_until_wait() {
        let mut l = install_parent_child();
        l.procs.schedule(2).unwrap();
        l.exit(2, 0xBEEF).unwrap();
        // Zombie entry survives with its code intact.
        assert_eq!(l.procs.get(2).unwrap().exit_code, 0xBEEF);
        let (pid, code) = l.wait(1).unwrap();
        assert_eq!((pid, code), (2, 0xBEEF));
        assert!(l.procs.get(2).is_err(), "reaped entry is Free");
        assert_eq!(l.waits, 1);
    }

    #[test]
    fn wait_requires_a_zombie_child() {
        let mut l = install_parent_child();
        // Child still alive → nothing to reap.
        assert_eq!(l.wait(1), Err(LifeError::NoChild));
    }

    #[test]
    fn double_exit_is_refused() {
        let mut l = install_parent_child();
        l.procs.schedule(2).unwrap();
        assert_eq!(l.exit(2, 1), Ok(2));
        // Second exit hits a Zombie — not runnable.
        assert_eq!(l.exit(2, 2), Err(LifeError::NotRunning));
        assert_eq!(l.exits, 1, "exit counted once");
    }

    #[test]
    fn scheduling_converges_after_child_exits() {
        let mut l = install_parent_child();
        l.frames.current = 0; // parent slot
        l.procs.schedule(2).unwrap();
        l.exit(2, 7).unwrap();
        // Tick with only parent runnable: save+charge+reload same slot, no switch.
        let mut f = [0u64; REGS];
        f[sched_core::R12] = 0x1001;
        let (loaded, cr3) = l.tick(&f, 0x2000);
        assert_eq!(cr3, 0x2000, "converged on the parent's CR3");
        assert_eq!(loaded[sched_core::R12], 0x1001);
        assert_eq!(l.frames.switches, 0, "no switch with a single runnable process");
    }

    #[test]
    fn slot_reusable_after_reap() {
        let mut l = install_parent_child();
        l.procs.schedule(2).unwrap();
        l.exit(2, 9).unwrap();
        l.wait(1).unwrap();
        // The child's frame slot was retired on exit; install a fresh process.
        // (pid 3 would need a real cr3; frame install alone proves the slot is free.)
        assert!(l.frames.install(3, 0x4000, 0, 0, 0, 0, 0, 0x3000));
        assert_eq!(l.frames.active_count(), 2);
    }

    #[test]
    fn full_lifecycle_sequence() {
        let mut l = install_parent_child();
        // Parent runs, yields to child, child exits, parent reaps.
        l.procs.schedule(1).unwrap();
        l.procs.yield_cpu(1).unwrap();
        l.procs.schedule(2).unwrap();
        assert_eq!(l.exit(2, 0xFEED).unwrap(), 2);
        assert_eq!(l.procs.get(2).unwrap().state, State::Zombie);
        assert_eq!(l.wait(1).unwrap(), (2, 0xFEED));
        assert_eq!(l.runnable(), 1);
        assert_eq!((l.exits, l.waits), (1, 1));
    }
}
