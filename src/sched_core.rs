// SPDX-License-Identifier: GPL-3.0-only
//! # Scheduling frame core — host-testable
//!
//! The arbiter answers *who* runs next.  This module answers *what* it means
//! to switch: every process owns a full register frame (15 GPRs plus the
//! five-word `iretq` CPU image), a CR3, and a service class.  A timer tick
//! charges the outgoing process's virtual runtime, picks the runnable process
//! with the smallest vruntime, then loads that process's frame and CR3.  A
//! high-weight class accumulates vruntime slowly, so it wins the next pick
//! more often — the class contract made concrete on the real ring-3 path.
//!
//! There is no hardware here — the assembly stub in `int_asm.rs` performs the
//! same save/load on the real CPU, and the glue in `preempt.rs` drives this
//! table.  Same source, host tests.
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

/// One scheduler slice, mirroring `arbiter::SLICE`.  Kept local so this file
/// stays a single self-contained host-testable unit.
pub const SLICE: u64 = 1024;

/// Service classes, mirroring `contract::Class` discriminants.  The weights
/// below are the same total map the arbiter derives from that contract.
pub const CLASS_BACKGROUND: u8 = 0;
pub const CLASS_UTILITY: u8 = 1;
pub const CLASS_STANDARD: u8 = 2;
pub const CLASS_INTERACTIVE: u8 = 3;

/// Arbiter weight for a raw class.  Higher class gets a larger CPU share.
/// Illegal class falls back to Standard so a malformed value can never gain
/// privilege through the scheduler.
pub const fn weight_of(class: u8) -> u64 {
    match class {
        CLASS_BACKGROUND => 16,
        CLASS_UTILITY => 64,
        CLASS_STANDARD => 128,
        CLASS_INTERACTIVE => 256,
        _ => 128,
    }
}

/// Number of timer ticks a class may run before it must yield its quantum.
/// Proportional to weight, so a full round still hands out CPU in exact
/// weight ratios (Interactive 16 : Background 1) — but the switch decision
/// happens once per quantum instead of once per tick.  This is the real
/// reason timeslices exist: each switch saves/loads twenty words and usually
/// flushes CR3, so switching every single tick is pure overhead.
pub const fn slice_ticks(class: u8) -> u64 {
    weight_of(class) / 16
}

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub id: u32,
    pub cr3: u64,
    pub regs: [u64; REGS],
    pub active: bool,
    /// Number of slices this process was picked to run.
    pub slices: u64,
    /// Raw declared service class (see CLASS_* constants).  Only ever moves
    /// down, via `set_class`'s P0 one-way rule.
    pub class: u8,
    /// Effective class used for weight/charge: normally equals `class`, but
    /// priority inheritance may raise it temporarily while this process owns
    /// a lock that a more urgent process waits on.  The kernel sets this; a
    /// user cannot (there is no syscall to raise your own effective class).
    pub effective: u8,
    /// Virtual runtime: charged inversely to weight; the pick key.
    pub vruntime: u64,
    /// SLEEPING (xv6): frame and slot are preserved, but the process is not
    /// runnable until `wakeup` clears this.  Distinct from `active=false`
    /// (UNUSED/retired), which discards the slot.  Single-core + interrupt
    /// gates mean sleep/wakeup need no lock: the whole transition is atomic.
    pub sleeping: bool,
    /// Wait channel (xv6): the pid this process is waiting on.  `wakeup`
    /// only clears processes whose chan matches.
    pub chan: u64,
    /// Ticks left in this process's quantum (timeslice mode only).  Refilled
    /// from `slice_ticks(class)` on every pick; zero means the process has
    /// exhausted its slice and must yield at the next tick.
    pub budget: u64,
    /// Consecutive ticks this process has run in the current quantum — the
    /// observable that proves a timeslice was actually honoured on the wire.
    pub run: u64,
}

impl Slot {
    pub const fn empty() -> Self {
        Self {
            id: 0, cr3: 0, regs: [0; REGS], active: false,
            slices: 0, class: CLASS_STANDARD, effective: CLASS_STANDARD, vruntime: 0,
            sleeping: false, chan: 0, budget: 0, run: 0,
        }
    }

    /// Charge one consumed slice.  The *effective* class decides the weight:
    /// normally equals `class`, but priority inheritance may lift it while
    /// this process holds a lock that a more urgent waiter needs.
    pub fn charge(&mut self) {
        self.vruntime += (SLICE * 1024) / weight_of(self.effective);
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
    /// Refused escalation attempts — visible, never silently ignored.  Same
    /// P0 rule as `arbiter`: a process may only narrow (lower) its own class.
    pub refused: u64,
}

impl FrameTable {
    pub const fn new() -> Self {
        Self { slots: [Slot::empty(); MAX_PROCS], current: 0, switches: 0, ticks: 0,
               refused: 0 }
    }

    /// Install a runnable process with the default Standard class.
    pub fn install(&mut self, id: u32, cr3: u64, rip: u64, cs: u64,
                   rflags: u64, rsp: u64, ss: u64, seed_r12: u64) -> bool {
        self.install_with_class(id, cr3, rip, cs, rflags, rsp, ss, seed_r12,
                                CLASS_STANDARD)
    }

    /// Install a runnable process with an explicit service class.  The class
    /// drives vruntime accounting in `tick`; illegal values are refused so a
    /// bad declaration cannot slip into the scheduler.
    pub fn install_with_class(&mut self, id: u32, cr3: u64, rip: u64, cs: u64,
                   rflags: u64, rsp: u64, ss: u64, seed_r12: u64,
                   class: u8) -> bool {
        if class > CLASS_INTERACTIVE { return false; }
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
        *slot = Slot {
            id, cr3, regs, active: true, slices: 0, class, effective: class, vruntime: 0,
            sleeping: false, chan: 0,
            budget: slice_ticks(class), run: 0,
        };
        true
    }

    /// Re-nice a process: declare a *narrower* (lower or equal) class.  The P0
    /// rule from `contract::Class::may_narrow_to` is `target <= current`, so
    /// escalation is refused and counted — a process cannot buy more CPU by
    /// claiming Interactive after starting Background.  `charge()` reads the
    /// class each tick, so a successful downgrade changes the CPU share at
    /// once, with no other machinery.
    pub fn set_class(&mut self, id: u32, target: u8) -> bool {
        if target > CLASS_INTERACTIVE { self.refused += 1; return false; }
        match self.slots.iter_mut().find(|s| s.active && s.id == id) {
            Some(s) => {
                if target <= s.class {
                    let was_unboosted = s.effective == s.class;
                    s.class = target;
                    // If not currently boosted, the effective class tracks the
                    // declared one.  A borrowed (boosted) class is left intact
                    // — inheritance is the kernel's business, not the user's.
                    if was_unboosted { s.effective = target; }
                    true
                } else { self.refused += 1; false }
            }
            None => { self.refused += 1; false }
        }
    }

    /// Set a process's *effective* class from priority inheritance.  Kernel-
    /// only: unlike `set_class`, this may raise the value above `class`,
    /// because the kernel is lending a waiter's urgency to a lock owner.
    /// `floor` is the owner's declared class — passing a lower class simply
    /// drops the borrow (the effective class never sinks below declared).
    pub fn set_effective(&mut self, id: u32, value: u8) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.active && s.id == id) {
            s.effective = if value < s.class { s.class } else { value };
        }
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.active).count()
    }

    /// Put a process to sleep on `chan`: keep its frame and slot (active),
    /// but exclude it from picking until `wakeup` matches it.  Mirrors xv6's
    /// `sleep` state transition; no lock needed on a single core with IF off.
    pub fn sleep(&mut self, id: u32, chan: u64) -> bool {
        match self.slots.iter_mut().find(|s| s.active && s.id == id && !s.sleeping) {
            Some(s) => { s.sleeping = true; s.chan = chan; true }
            None => false,
        }
    }

    /// Wake exactly the sleeping processes whose chan matches (xv6 wakeup1):
    /// SLEEPING -> runnable, keep frame/CR3/vruntime intact.  Returns count.
    pub fn wakeup(&mut self, chan: u64) -> usize {
        let mut n = 0;
        for s in self.slots.iter_mut() {
            if s.active && s.sleeping && s.chan == chan {
                s.sleeping = false;
                s.chan = 0;
                n += 1;
            }
        }
        n
    }

    /// Number of processes actually runnable (active and not sleeping).
    pub fn runnable_count(&self) -> usize {
        self.slots.iter().filter(|s| s.active && !s.sleeping).count()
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

    /// Pick the runnable slot with the smallest virtual runtime.  Ties break
    /// by lower id then lower index — with equal weights this degrades to a
    /// stable round-robin, preserving the original preemption proof.
    pub fn pick_next(&self) -> Option<usize> {
        let mut best: Option<(u64, u32, usize)> = None;
        for i in 0..self.slots.len() {
            let s = &self.slots[i];
            if !s.active || s.sleeping { continue; }
            let key = (s.vruntime, s.id, i);
            let take = match best {
                None => true,
                Some((bv, bid, _)) => key.0 < bv || (key.0 == bv && key.1 < bid),
            };
            if take { best = Some(key); }
        }
        best.map(|(_, _, i)| i)
    }

    /// Load a slot's frame + CR3 to be written back to hardware.
    pub fn load(&self, idx: usize) -> ([u64; REGS], u64) {
        (self.slots[idx].regs, self.slots[idx].cr3)
    }

    /// One tick: save outgoing state, charge it for the slice it just used,
    /// pick the lowest-vruntime process, load its frame + CR3.  With one
    /// process it saves, charges and reloads the same slot — no switch.
    pub fn tick(&mut self, regs: &[u64; REGS], cr3: u64) -> ([u64; REGS], u64) {
        self.ticks += 1;
        self.save_current(regs, cr3);
        let cur = self.current;
        self.slots[cur].charge();

        let next = match self.pick_next() {
            Some(n) => n,
            None => {
                self.slots[cur].slices += 1;
                return (regs.clone(), cr3);
            }
        };
        if next != cur {
            self.switches += 1;
            self.current = next;
        }
        self.slots[next].slices += 1;
        self.load(next)
    }

    /// One tick in *timeslice* mode.  Unlike `tick`, which re-picks every
    /// tick (a switch costs a 20-word frame copy plus usually a CR3 flush),
    /// this lets the current process keep its CPU until its quantum is spent.
    ///
    /// The quantum length is `slice_ticks(class)` — proportional to weight —
    /// so a full round still hands out CPU in exact weight ratios while the
    /// number of expensive switches drops by roughly the slice length.  The
    /// vruntime charge is kept: after each quantum the low-vruntime process
    /// wins, so a heavy class that just used its long slice yields cleanly to
    /// a light class that has been waiting with a small vruntime.
    ///
    /// `run` is the consecutive-tick count of the *outgoing* process on a
    /// switch: we reset the incoming slot's counter, never the outgoing one,
    /// so the glue can read `slots[outgoing].run` after the tick and print the
    /// quantum that was actually honoured.
    pub fn tick_slice(&mut self, regs: &[u64; REGS], cr3: u64) -> ([u64; REGS], u64) {
        self.ticks += 1;
        self.save_current(regs, cr3);
        let cur = self.current;
        self.slots[cur].charge();
        self.slots[cur].run += 1;
        if self.slots[cur].budget > 0 {
            self.slots[cur].budget -= 1;
        }

        // Keep running while the quantum lasts and the slot is still runnable.
        let keep = self.slots[cur].budget > 0
            && self.slots[cur].active
            && !self.slots[cur].sleeping;
        let next = if keep {
            cur
        } else {
            match self.pick_next() {
                Some(n) => n,
                None => {
                    // Nobody runnable: hold the frame, refresh a fresh quantum.
                    self.slots[cur].slices += 1;
                    self.slots[cur].run = 0;
                    self.slots[cur].budget = slice_ticks(self.slots[cur].effective);
                    return (regs.clone(), cr3);
                }
            }
        };

        if next != cur {
            self.switches += 1;
            self.current = next;
            // The incoming process starts a fresh run; the outgoing keeps its
            // final count so the caller can observe the slice length.
            self.slots[next].run = 0;
            self.slots[next].budget = slice_ticks(self.slots[next].effective);
        } else if !keep {
            // The quantum expired but this is still the only runnable process:
            // re-picking self must refresh the budget, else it would stay at
            // zero and re-decide every tick forever (the very thrash we fixed).
            self.slots[next].run = 0;
            self.slots[next].budget = slice_ticks(self.slots[next].effective);
        }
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
    fn weight_table_matches_contract() {
        assert_eq!(weight_of(CLASS_BACKGROUND), 16);
        assert_eq!(weight_of(CLASS_UTILITY), 64);
        assert_eq!(weight_of(CLASS_STANDARD), 128);
        assert_eq!(weight_of(CLASS_INTERACTIVE), 256);
        assert_eq!(weight_of(99), 128, "illegal class falls back to Standard");
    }

    #[test]
    fn install_and_activate() {
        let mut t = FrameTable::new();
        assert!(t.install(1, 0x2000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0xAAAA));
        assert!(t.install(2, 0x3000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0xBBBB));
        assert_eq!(t.active_count(), 2);
        assert_eq!(t.slots[0].regs[R12], 0xAAAA);
        assert_eq!(t.slots[1].regs[R12], 0xBBBB);
        assert_eq!(t.slots[0].class, CLASS_STANDARD, "install defaults to Standard");
    }

    #[test]
    fn install_with_class_and_reject_illegal() {
        let mut t = FrameTable::new();
        assert!(t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE));
        assert_eq!(t.slots[0].class, CLASS_INTERACTIVE);
        assert!(!t.install_with_class(2, 0x3000, 0, 0, 0, 0, 0, 0, 99));
        assert_eq!(t.active_count(), 1);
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
        let (loaded, _) = t.tick(&frame(0x1010), 0x2000);
        assert_eq!(loaded[R12], 0x2000, "process 1 keeps its own seed");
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
        assert_eq!(cr3, 0x4000, "slot 1 retired, min-vruntime lands on slot 2");
    }

    #[test]
    fn full_cpu_image_survives_round_trip() {
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0);
        t.install(2, 0x3000, 0x1000, 0x23, 0x202, 0x7000, 0x1b, 0);
        let mut f = [0u64; REGS];
        for (i, w) in f.iter_mut().enumerate() { *w = 0x100 + i as u64; }
        t.tick(&f, 0x2000);
        let (back, _) = t.tick(&frame(0), 0x3000);
        assert_eq!(back, f, "all twenty words restored verbatim");
    }

    #[test]
    fn weighted_share_is_sixteen_to_one() {
        // slot 0 = Interactive (weight 256), slot 1 = Background (weight 16).
        // Interactive accumulates vruntime 16x slower, so over a long run it
        // must be picked ~16x as often.  This is the class contract expressed
        // as observable CPU share — the same ratio the QEMU demo prints.
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        t.install_with_class(2, 0x3000, 0, 0, 0, 0, 0, 0, CLASS_BACKGROUND);
        for _ in 0..1700 {
            let _ = t.tick(&frame(0), 0);
        }
        let hi = t.slots[0].slices;
        let lo = t.slots[1].slices;
        assert!(hi > lo * 12 && hi < lo * 20,
                "Interactive {} vs Background {} slices; expected ~16:1", hi, lo);
    }

    #[test]
    fn charge_is_inverse_to_weight() {
        let mut hi = Slot::empty();
        hi.class = CLASS_INTERACTIVE;
        hi.effective = CLASS_INTERACTIVE;
        let mut lo = Slot::empty();
        lo.class = CLASS_BACKGROUND;
        lo.effective = CLASS_BACKGROUND;
        hi.charge();
        lo.charge();
        assert_eq!(hi.vruntime, 4096);   // 1024*1024/256
        assert_eq!(lo.vruntime, 65536);  // 1024*1024/16
        assert_eq!(lo.vruntime / hi.vruntime, 16);
    }

    #[test]
    fn set_class_narrows_only() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        // Downgrade Interactive -> Standard is legal (target <= current).
        assert!(t.set_class(1, CLASS_STANDARD));
        assert_eq!(t.slots[0].class, CLASS_STANDARD);
        // Escalating Standard -> Interactive is refused and counted (P0).
        assert!(!t.set_class(1, CLASS_INTERACTIVE));
        assert_eq!(t.slots[0].class, CLASS_STANDARD, "escalation must not stick");
        assert_eq!(t.refused, 1);
        // Downgrade all the way to Background is fine.
        assert!(t.set_class(1, CLASS_BACKGROUND));
        assert_eq!(t.slots[0].class, CLASS_BACKGROUND);
        assert_eq!(t.refused, 1, "legal changes never increment refused");
    }

    #[test]
    fn set_class_rejects_illegal_and_unknown() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        assert!(!t.set_class(1, 99), "out-of-range class refused");
        assert!(!t.set_class(2, CLASS_BACKGROUND), "unknown pid refused");
        assert_eq!(t.refused, 2);
        assert_eq!(t.slots[0].class, CLASS_INTERACTIVE, "nothing changed");
    }

    #[test]
    fn charge_uses_new_class_after_downgrade() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        t.slots[0].charge();
        assert_eq!(t.slots[0].vruntime, 4096, "interactive charge is small");
        assert!(t.set_class(1, CLASS_BACKGROUND));
        t.slots[0].charge();
        assert_eq!(t.slots[0].vruntime, 4096 + 65536,
                   "after downgrade the very next charge uses the new weight");
    }

    #[test]
    fn slice_ticks_are_proportional_to_weight() {
        assert_eq!(slice_ticks(CLASS_BACKGROUND), 1);
        assert_eq!(slice_ticks(CLASS_UTILITY), 4);
        assert_eq!(slice_ticks(CLASS_STANDARD), 8);
        assert_eq!(slice_ticks(CLASS_INTERACTIVE), 16);
        assert_eq!(slice_ticks(99), 8, "illegal class falls back to Standard");
    }

    #[test]
    fn timeslice_runs_eight_ticks_before_switch() {
        // Two Standard processes: quantum = 8 ticks.  The first seven ticks
        // must NOT switch; the eighth exhausts the budget and hands off.
        let mut t = FrameTable::new();
        t.install(1, 0x2000, 0, 0, 0, 0, 0, 0);
        t.install(2, 0x3000, 0, 0, 0, 0, 0, 0);
        assert_eq!(t.slots[0].budget, 8, "install seeds the quantum");
        for i in 0..7 {
            let (_, cr3) = t.tick_slice(&frame(0), 0x2000);
            assert_eq!(t.current, 0, "tick {} still inside quantum", i + 1);
            assert_eq!(cr3, 0x2000);
            assert_eq!(t.switches, 0);
        }
        let (_, cr3) = t.tick_slice(&frame(0), 0x2000);
        assert_eq!(t.current, 1, "8th tick exhausts budget, hands off");
        assert_eq!(cr3, 0x3000);
        assert_eq!(t.switches, 1);
        assert_eq!(t.slots[0].run, 8, "outgoing ran the full quantum");
        assert_eq!(t.slots[1].run, 0, "incoming starts a fresh run");
        assert_eq!(t.slots[1].budget, 8, "incoming refilled");
    }

    #[test]
    fn timeslice_slashes_switch_count_vs_per_tick() {
        // Same workload, two ways: per-tick `tick` switches every tick;
        // `tick_slice` with 8-tick quanta switches ~8x less.  This is the
        // entire point of timeslices — a switch copies 20 words and flushes
        // CR3, so doing it on every tick is pure overhead.
        let mut per_tick = FrameTable::new();
        per_tick.install(1, 0x2000, 0, 0, 0, 0, 0, 0);
        per_tick.install(2, 0x3000, 0, 0, 0, 0, 0, 0);
        let mut sliced = FrameTable::new();
        sliced.install(1, 0x2000, 0, 0, 0, 0, 0, 0);
        sliced.install(2, 0x3000, 0, 0, 0, 0, 0, 0);
        for _ in 0..1600 {
            let _ = per_tick.tick(&frame(0), 0);
            let _ = sliced.tick_slice(&frame(0), 0);
        }
        assert_eq!(per_tick.switches, 1600, "per-tick switches every time");
        assert!(sliced.switches <= 210,
                "8-tick quantum should switch ~200 times, got {}", sliced.switches);
        assert!(sliced.switches * 6 < per_tick.switches,
                "timeslice should cut switches by >= 6x");
    }

    #[test]
    fn timeslice_preserves_sixteen_to_one_share() {
        // Interactive quantum 16, Background quantum 1 — a full round still
        // yields 16:1 CPU, just delivered in chunks instead of per-tick.
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        t.install_with_class(2, 0x3000, 0, 0, 0, 0, 0, 0, CLASS_BACKGROUND);
        for _ in 0..1700 {
            let _ = t.tick_slice(&frame(0), 0);
        }
        let hi = t.slots[0].slices;
        let lo = t.slots[1].slices;
        assert!(hi > lo * 12 && hi < lo * 20,
                "Interactive {} vs Background {} slices; expected ~16:1", hi, lo);
        // Background's quantum is 1 tick, so its consecutive run never exceeds 1.
        assert_eq!(t.slots[1].run, 1, "Background honours its 1-tick quantum");
    }

    #[test]
    fn effective_class_starts_at_declared() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_BACKGROUND);
        assert_eq!(t.slots[0].class, CLASS_BACKGROUND);
        assert_eq!(t.slots[0].effective, CLASS_BACKGROUND, "no borrow at install");
    }

    #[test]
    fn boost_raises_effective_not_declared_and_charges_faster() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_BACKGROUND);
        t.slots[0].charge();
        assert_eq!(t.slots[0].vruntime, 65536, "Background charge before boost");
        // An Interactive waiter arrives: the kernel lends its class.
        t.set_effective(1, CLASS_INTERACTIVE);
        assert_eq!(t.slots[0].class, CLASS_BACKGROUND, "declared never moves (P0)");
        assert_eq!(t.slots[0].effective, CLASS_INTERACTIVE, "effective borrowed");
        t.slots[0].charge();
        assert_eq!(t.slots[0].vruntime, 65536 + 4096, "next charge uses borrowed weight");
        // Unlock: the borrow is returned.
        t.set_effective(1, CLASS_BACKGROUND);
        assert_eq!(t.slots[0].effective, CLASS_BACKGROUND);
    }

    #[test]
    fn set_effective_never_sinks_below_declared() {
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_UTILITY);
        t.set_effective(1, CLASS_BACKGROUND); // bogus low borrow
        assert_eq!(t.slots[0].effective, CLASS_UTILITY, "floored at declared");
    }

    #[test]
    fn boosted_owner_gets_longer_timeslice() {
        // A Background owner normally gets a 1-tick quantum.  While boosted
        // to Interactive it gets 16 — it can finish the critical section and
        // unlock quickly, which is the whole point of inheritance.
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_BACKGROUND);
        assert_eq!(t.slots[0].budget, 1, "Background quantum before boost");
        // Boost, then exhaust the 1-tick quantum: the sole process is re-picked
        // and its budget must refill from the borrowed class, not the declared.
        t.set_effective(1, CLASS_INTERACTIVE);
        let (_, _) = t.tick_slice(&frame(0), 0x2000);
        assert_eq!(t.slots[0].budget, 16, "boosted owner refills 16-tick quantum");
        assert_eq!(t.slots[0].class, CLASS_BACKGROUND, "declared unchanged");
    }

    #[test]
    fn downgrade_shifts_share() {
        // Both start Interactive: equal 1:1 share.  Downgrade pid 2 to
        // Background mid-run: its share should collapse while pid 1 keeps
        // running — proof that re-nicing changes live scheduling, not just a
        // stored field.
        let mut t = FrameTable::new();
        t.install_with_class(1, 0x2000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        t.install_with_class(2, 0x3000, 0, 0, 0, 0, 0, 0, CLASS_INTERACTIVE);
        for _ in 0..400 { let _ = t.tick(&frame(0), 0); }
        let before = [t.slots[0].slices, t.slots[1].slices];
        let diff = if before[0] > before[1] { before[0] - before[1] } else { before[1] - before[0] };
        assert!(diff <= 2, "equal Interactive classes start ~1:1, got {:?}", before);
        assert!(t.set_class(2, CLASS_BACKGROUND));
        t.slots[0].slices = 0;
        t.slots[1].slices = 0;
        for _ in 0..1700 { let _ = t.tick(&frame(0), 0); }
        let after = [t.slots[0].slices, t.slots[1].slices];
        assert!(after[0] > after[1] * 12,
                "after pid2 downgrade, pid1 should dominate ~16:1, got {:?}", after);
    }
}
