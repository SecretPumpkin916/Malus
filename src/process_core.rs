// SPDX-License-Identifier: GPL-3.0-only
//! # Process core — bounded process table, host-testable
//!
//! A real process table with lifecycle transitions, not just a CR3 trick.
//! Fixed capacity (no allocator), explicit states, parent links and exit
//! codes.  Fork duplicates the address-space generation; exec replaces it.
//! No hardware, no globals: the same source serves host tests and kernel.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State { Free, Ready, Running, Blocked, Zombie }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { TableFull, BadPid, WrongState, NoParent }

pub const MAX_PROCS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub state: State,
    pub cr3: u64,
    pub generation: u64,
    pub exit_code: u64,
    pub ticks: u64,
}

impl Process {
    pub const fn empty() -> Self {
        Self { pid: 0, parent: 0, state: State::Free, cr3: 0,
               generation: 0, exit_code: 0, ticks: 0 }
    }
}

#[derive(Debug)]
pub struct ProcessTable {
    pub slots: [Process; MAX_PROCS],
    pub next_pid: u32,
    pub live: usize,
    pub forks: usize,
    pub execs: usize,
    pub reaped: usize,
}

impl ProcessTable {
    pub const fn new() -> Self {
        Self { slots: [Process::empty(); MAX_PROCS], next_pid: 1,
               live: 0, forks: 0, execs: 0, reaped: 0 }
    }

    pub fn spawn(&mut self, parent: u32, cr3: u64) -> Result<u32, Error> {
        for s in self.slots.iter_mut() {
            if s.state == State::Free {
                let pid = self.next_pid;
                self.next_pid += 1;
                *s = Process { pid, parent, state: State::Ready, cr3,
                               generation: 0, exit_code: 0, ticks: 0 };
                self.live += 1;
                return Ok(pid);
            }
        }
        Err(Error::TableFull)
    }

    pub fn get(&self, pid: u32) -> Result<&Process, Error> {
        self.slots.iter().find(|s| s.pid == pid && s.state != State::Free)
            .ok_or(Error::BadPid)
    }

    pub fn get_mut(&mut self, pid: u32) -> Result<&mut Process, Error> {
        self.slots.iter_mut().find(|s| s.pid == pid && s.state != State::Free)
            .ok_or(Error::BadPid)
    }

    pub fn schedule(&mut self, pid: u32) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        if p.state != State::Ready { return Err(Error::WrongState); }
        p.state = State::Running;
        Ok(())
    }

    pub fn yield_cpu(&mut self, pid: u32) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        if p.state != State::Running { return Err(Error::WrongState); }
        p.state = State::Ready;
        p.ticks += 1;
        Ok(())
    }

    pub fn block(&mut self, pid: u32) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        if p.state != State::Running { return Err(Error::WrongState); }
        p.state = State::Blocked;
        Ok(())
    }

    pub fn unblock(&mut self, pid: u32) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        if p.state != State::Blocked { return Err(Error::WrongState); }
        p.state = State::Ready;
        Ok(())
    }

    /// Fork: child gets its own CR3 (a distinct address space) and inherits
    /// the parent's generation, starting Ready.  `parent_cr3` is checked so a
    /// caller cannot fork a process whose space was never built.
    pub fn fork(&mut self, parent: u32, child_cr3: u64) -> Result<u32, Error> {
        let (parent_cr3, generation) = {
            let p = self.get(parent)?;
            (p.cr3, p.generation)
        };
        if parent_cr3 == 0 { return Err(Error::NoParent); }
        let child = self.spawn(parent, child_cr3)?;
        self.get_mut(child)?.generation = generation;
        self.forks += 1;
        Ok(child)
    }

    /// Legacy fork that shares the parent's CR3 — kept only for the
    /// host-side state-machine tests that do not model real address spaces.
    #[cfg(test)]
    pub fn fork_shared(&mut self, parent: u32) -> Result<u32, Error> {
        let (cr3, generation) = {
            let p = self.get(parent)?;
            (p.cr3, p.generation)
        };
        let child = self.spawn(parent, cr3)?;
        self.get_mut(child)?.generation = generation;
        self.forks += 1;
        Ok(child)
    }

    /// Exec: replace the image — new generation, clear exit code.
    pub fn exec(&mut self, pid: u32, cr3: u64) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        if p.state != State::Ready && p.state != State::Running { return Err(Error::WrongState); }
        p.generation += 1;
        p.cr3 = cr3;
        p.exit_code = 0;
        self.execs += 1;
        Ok(())
    }

    pub fn exit(&mut self, pid: u32, code: u64) -> Result<(), Error> {
        let p = self.get_mut(pid)?;
        p.state = State::Zombie;
        p.exit_code = code;
        self.live -= 1;
        Ok(())
    }

    /// Wait: reap a direct child's zombie, returning its exit code.
    pub fn wait(&mut self, parent: u32) -> Result<(u32, u64), Error> {
        let mut found = None;
        for s in self.slots.iter_mut() {
            if s.parent == parent && s.state == State::Zombie {
                found = Some((s.pid, s.exit_code));
                break;
            }
        }
        let (pid, code) = found.ok_or(Error::NoParent)?;
        self.get_mut(pid)?.state = State::Free;
        self.reaped += 1;
        Ok((pid, code))
    }

    pub fn running_pid(&self) -> Option<u32> {
        self.slots.iter().find(|s| s.state == State::Running).map(|s| s.pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_and_schedule() {
        let mut t = ProcessTable::new();
        let pid = t.spawn(0, 0x1000).unwrap();
        assert_eq!(pid, 1);
        assert!(t.schedule(pid).is_ok());
        assert_eq!(t.running_pid(), Some(pid));
        assert!(t.yield_cpu(pid).is_ok());
        assert_eq!(t.running_pid(), None);
    }

    #[test]
    fn fork_gives_child_independent_cr3() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0x2000).unwrap();
        t.get_mut(p).unwrap().generation = 3;
        let c = t.fork(p, 0x4000).unwrap();
        assert_eq!(t.get(c).unwrap().parent, p);
        assert_eq!(t.get(c).unwrap().cr3, 0x4000);
        assert_ne!(t.get(c).unwrap().cr3, t.get(p).unwrap().cr3);
        assert_eq!(t.get(c).unwrap().generation, 3);
    }

    #[test]
    fn fork_refuses_missing_parent_space() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0).unwrap();
        assert_eq!(t.fork(p, 0x4000), Err(Error::NoParent));
    }

    #[test]
    fn exec_bumps_generation() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0x1000).unwrap();
        t.exec(p, 0x9000).unwrap();
        assert_eq!(t.get(p).unwrap().generation, 1);
        assert_eq!(t.get(p).unwrap().cr3, 0x9000);
    }

    #[test]
    fn exit_wait_lifecycle() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0).unwrap();
        let c = t.fork_shared(p).unwrap();
        t.exit(c, 42).unwrap();
        assert_eq!(t.get(c).unwrap().state, State::Zombie);
        assert_eq!(t.wait(p).unwrap(), (c, 42));
        assert!(t.get(c).is_err());
    }

    #[test]
    fn block_unblock() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0).unwrap();
        t.schedule(p).unwrap();
        t.block(p).unwrap();
        assert!(t.unblock(p).is_ok());
        assert_eq!(t.get(p).unwrap().state, State::Ready);
    }

    #[test]
    fn table_is_bounded() {
        let mut t = ProcessTable::new();
        for _ in 0..MAX_PROCS { t.spawn(0, 0).unwrap(); }
        assert_eq!(t.spawn(0, 0), Err(Error::TableFull));
    }

    #[test]
    fn wrong_state_refused() {
        let mut t = ProcessTable::new();
        let p = t.spawn(0, 0).unwrap();
        assert_eq!(t.block(p), Err(Error::WrongState));
    }
}
