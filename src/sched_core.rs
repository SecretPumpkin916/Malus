// SPDX-License-Identifier: GPL-3.0-only
//! # Scheduling frame core — host-testable
//!
//! The arbiter answers *who* runs next.  This module answers *what* it means
//! to switch: every process owns a full register frame (15 GPRs plus the
//! five-word `iretq` CPU image) and a CR3.  A timer tick saves the outgoing
//! process's frame and address space, picks the next runnable process, then
//! loads that process's frame and CR3.  There is no hardware here — the
//! assembly stub in `int_asm.rs` performs the same save/load on the real CPU,
//! and the glue in `preempt.rs` drives this table.  Same source, host tests.
//!
//! Why a full frame matters: a process's counter lives in a callee-saved
//! register (`r12`).  If the switch failed to restore it, two processes
//! running the same code would corrupt each other's counter.  Restoring all
//! twenty words is what makes the "each r12 advances independently" proof
//! in `preempt_demo` meaningful rather than decorative.
//!
//! Frame word order matches the push order in `int_asm.rs`:
//!   0:rax 1:rbx 2:rcx 3:rdx 4:rsi 5:rdi 6:rbp
//!   7:r8 8:r9 9:r10 10:r11 11:r12 12:r13 13:r14 14:r15
//!   15:rip 16:cs 17:rflags 18:rsp 19:ss

pub const REGS: usize = 20;
pub const FRAME_BYTES: usize = REGS * 8;

pub const RAX: usize = 0;
pub const RDI: usize = 5;
pub const R12: usize = 11;
pub const RIP: usize = 15;
pub const CS: usize = 16;
pub const RFLAGS: usize = 17;
pub const RSP: usize = 18;
pub const SS: usize = 19;

pub const MAX_PROCS: usize = 8;

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub id: u32,
    pub cr3: u64,
    pub regs: [u64; REGS],
    pub active: bool,
    pub slices: u64,
}

impl Slot {
    pub const fn empty() -> Self {
        Self { id: 0, cr3: 0, regs: [0; REGS], active: false, slices: 0 }
    }
}

/// Per-process register frames.  `current` is an index into `slots`, not a
/// PID — the table is dense and fixed-capacity, so no search on the hot path.
#[derive(Debug)]
pub struct FrameTable {
    pub slots: [Slot; MAX_PROCS],
    pub current: usize,
    pub switches: u64,
    pub ticks: u64,
}

impl FrameTable {
    pub const fn new() -> Self {
        Self { slots: [Slot::empty(); MAX_PROCS], current: 0, switches: 0, ticks: 0 }
    }

    /// Install a runnable process.  The initial frame describes where it will
    /// start in ring 3; `r12` is seeded so the demo can tell processes apart.
    pub fn install(&mut self, id: u32, cr3: u64, rip: u64, cs: u64,
                   rflags: u64, rsp: u64, ss: u64, seed_r12: u64) -> bool {
        if self.active_count() >= MAX_PROCS { return false; }
        if self.slots.iter().any(|s| s.active && s.id == id) { return false; }
        let slot = self.slots.iter_mut().find(|s| !s.active).unwrap();
        let mut regs = [0u64; REGS];
        regs[RIP] = rip;
        regs[CS] = cs;
        regs[RFLAGS] = rflags;
        regs[RSP] = rsp;
        regs[SS] = ss;
        regs[R12] = seed_r12;
        *slot = Slot { id, cr3, regs, active: true, slices: 0 };
        true
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.active).count()
    }

    pub fn retire(&mut self, id: u32) -> bool {
        let slot = self.slots.iter_mut().find(|s| s.active && s.id == id);
        match slot {
            Some(s) => { s.active = false; true }
            None => false,
        }
    }

    /// Save the outgoing frame + CR3 into the current slot.
    pub fn save_current(&mut self, regs: &[u64; REGS], cr3: u64) {
        let s = &mut self.slots[self.current];
        s.regs.copy_from_slice(regs);
        s.cr3 = cr3;
    }

    /// Pick the next active slot round-robin.  Returns `None` when fewer than
    /// two processes are runnable (nothing to switch to).
    pub fn pick_next(&mut self) -> Option<usize> {
        let n = self.slots.len();
        for step in 1..=n {
            let cand = (self.current + step) % n;
            if self.slots[cand].active {
                if cand == self.current { return None; }
                return Some(cand);
            }
        }
        None
    }

    /// Load a slot's frame + CR3 to be written back to hardware.
    pub fn load(&self, idx: usize) -> ([u64; REGS], u64) {
        (self.slots[idx].regs, self.slots[idx].cr3)
    }

    /// One tick: save outgoing state, advance round-robin, load incoming.
    /// Returns `(frame, cr3)` to program the CPU with.  With a single runnable
    /// process it saves and reloads the same slot — no switch is counted.
    pub fn tick(&mut self, regs: &[u64; REGS], cr3: u64) -> ([u64; REGS], u64) {
        self.ticks += 1;
        self.save_current(regs, cr3);
        let next = match self.pick_next() {
            Some(n) => n,
            None => {
                self.slots[self.current].slices += 1;
                return (regs.clone(), cr3);
            }
        };
        self.current = next;
        self.switches += 1;
        self.slots[next].slices += 1;
        self.load(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seed: u64) -> [u64; REGS] {
        let mut f = [0u64; REGS];
        f[R12] = seed;
        f
    }

    #[test]
    fn frame_is_twenty_words() {
        assert_eq!(FRAME_BYTES, 160);
        assert_eq!(REGS, 20);
    }

    #[test]
    fn install_and_activate() {
        let mut t = FrameTable::new();
        assert!(t.install(1, 0x2000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0xAAAA));
        assert!(t.install(2, 0x3000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0xBBBB));
        assert_eq!(t.active_count(), 2);
        assert_eq!(t.slots[0].regs[R12], 0xAAAA);
        assert_eq!(t.slots[1].regs[R12], 0xBBBB);
    }

    #[test]
    fn duplicate_id_refused() {
        let mut t = FrameTable::new();
        assert!(t.install(1, 0x2000, 0, 0, 0, 0, 0, 0));
        assert!(!t.install(1, 0x3000, 0, 0, 0, 0, 0, 0));
        assert_eq!(t.active_count(), 1);
    }

    #[test]
    fn round_robin_alternates_two_processes() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0, 0, 0, 0, 0, 0);
        t.install(2, 0x3000, 0, 0, 0, 0, 0, 0);
        let (_, cr3) = t.tick(&frame(0xAAAA), 0x2000);
        assert_eq!(t.current, 1);
        assert_eq!(cr3, 0x3000);
        let (_, cr3) = t.tick(&frame(0xBBBB), 0x3000);
        assert_eq!(t.current, 0);
        assert_eq!(cr3, 0x2000);
        let (_, cr3) = t.tick(&frame(0xAAAA), 0x2000);
        assert_eq!(t.current, 1);
        assert_eq!(cr3, 0x3000);
        assert_eq!(t.switches, 3);
    }

    #[test]
    fn callee_saved_register_isolated_across_switches() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0, 0, 0, 0, 0, 0x1000);
        t.install(2, 0x3000, 0, 0, 0, 0, 0, 0x2000);
        // Process 0 runs: its r12 advances to 0x1010.  Tick saves it.
        let (loaded, _) = t.tick(&frame(0x1010), 0x2000);
        assert_eq!(loaded[R12], 0x2000, "process 1 keeps its own seed");
        // Process 1 runs: r12 advances.  Tick back to process 0.
        let (loaded, _) = t.tick(&frame(0x2010), 0x3000);
        assert_eq!(loaded[R12], 0x1010, "process 0's r12 survived the switch");
    }

    #[test]
    fn single_process_never_counts_a_switch() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0, 0, 0, 0, 0, 0x7);
        let (loaded, cr3) = t.tick(&frame(0x8), 0x2000);
        assert_eq!(loaded[R12], 0x8);
        assert_eq!(cr3, 0x2000);
        assert_eq!(t.switches, 0);
        assert_eq!(t.ticks, 1);
        assert_eq!(t.slots[0].slices, 1);
    }

    #[test]
    fn retired_process_is_skipped() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0, 0, 0, 0, 0, 0);
        t.install(2, 0x3000, 0, 0, 0, 0, 0, 0);
        t.install(3, 0x4000, 0, 0, 0, 0, 0, 0);
        assert!(t.retire(2));
        let (_, cr3) = t.tick(&frame(0), 0x2000);
        assert_eq!(cr3, 0x4000, "slot 1 retired, round-robin lands on slot 2");
    }

    #[test]
    fn full_cpu_image_survives_round_trip() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0);
        t.install(2, 0x3000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0);
        let mut f = [0u64; REGS];
        for (i, w) in f.iter_mut().enumerate() { *w = 0x100 + i as u64; }
        t.tick(&f, 0x2000);          // save into slot 0
        let (back, _) = t.tick(&frame(0), 0x3000); // switch back to slot 0
        assert_eq!(back, f, "all twenty words restored verbatim");
    }
}
