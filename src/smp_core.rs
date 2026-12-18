// SPDX-License-Identifier: GPL-3.0-only
//! # SMP core — host-testable topology and bring-up state machine
//!
//! Malus boots through a PVH note: firmware drops one processor (the BSP)
//! into long mode and leaves every application processor (AP) parked in
//! wait-for-SIPI.  This module is the pure logic of bringing those APs up and
//! keeping their state isolated:
//!
//!   - **topology**: map LAPIC ids to slots, pick exactly one BSP, assign each
//!     AP an independent stack;
//!   - **bring-up state machine**: `Absent -> Init -> Sipi -> Running`, plus the
//!     BSP's direct `Running`.  Illegal transitions are rejected and counted —
//!     never silently accepted (a double SIPI or a resurrected CPU is a bug);
//!   - **IPI**: directed / broadcast delivery with an observable target mask;
//!   - **per-CPU runqueue**: each CPU owns its queue, so a scheduler decision
//!     on one CPU cannot steal another CPU's task.
//!
//! Pure logic: no MMIO, no allocator, no stubs.  Host tests compile this file
//! standalone.  The `smp.rs` glue feeds it real LAPIC ids and prints the trace.

/// Service class discriminants — identical to `contract::Class`.
pub const CLASS_BACKGROUND: u8 = 0;
pub const CLASS_UTILITY: u8 = 1;
pub const CLASS_STANDARD: u8 = 2;
pub const CLASS_INTERACTIVE: u8 = 3;

pub const MAX_CPUS: usize = 8;
pub const STACK_BYTES: u64 = 16 * 1024;
pub const STACK_ALIGN: u64 = 16;
/// Vector base for the two SIPI pulses (real-mode trampoline page = vector<<12).
pub const SIPI_VECTOR: u8 = 0x08;

/// Lifecycle of one CPU.  Only the transitions in `CpuState::advance` exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuState {
    /// Slot unused / processor not present in the topology.
    Absent,
    /// Bootstrap processor: firmware already put us in long mode.
    Bsp,
    /// Received INIT IPI, awaiting SIPI.
    Init,
    /// Received SIPI, trampoline executing, not yet joined the scheduler.
    Sipi,
    /// Joined the scheduler, running tasks.
    Running,
    /// Parked (hot-unplug or shutdown path) — terminal.
    Halted,
}

impl CpuState {
    /// The one legal forward transition.  `None` means the event is illegal
    /// for this state and must be rejected by the caller.
    pub const fn advance(self) -> Option<Self> {
        match self {
            Self::Absent => Some(Self::Init),
            Self::Init => Some(Self::Sipi),
            Self::Sipi => Some(Self::Running),
            Self::Running => Some(Self::Halted),
            Self::Bsp | Self::Halted => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Bsp => "bsp",
            Self::Init => "init",
            Self::Sipi => "sipi",
            Self::Running => "running",
            Self::Halted => "halted",
        }
    }
}

/// One CPU's persistent record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuSlot {
    pub lapic_id: u8,
    pub state: CpuState,
    /// Top of this CPU's private stack (descending stack).
    pub stack_top: u64,
    pub boosts: u64,
}

impl CpuSlot {
    pub const fn empty() -> Self {
        Self { lapic_id: 0, state: CpuState::Absent, stack_top: 0, boosts: 0 }
    }

    pub const fn is_bsp(&self) -> bool {
        matches!(self.state, CpuState::Bsp)
    }
}

/// Result of a bring-up event, so the glue can print exactly what happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BringupResult {
    Advanced(CpuState),
    /// Event rejected: slot absent, already in that state, or terminal.
    Rejected,
    /// No free slot for a newly discovered AP.
    TableFull,
}

/// Directed IPI delivery record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpiKind {
    /// INIT then SIPI bring-up pulse.
    Init,
    Sipi,
    /// Reschedule poke to another CPU.
    Reschedule,
    /// Generic interrupt broadcast.
    Broadcast,
}

/// Per-CPU runqueue entry: a task bound to exactly one CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskSlot {
    pub id: u32,
    pub class: u8,
    pub cpu: usize,
    pub active: bool,
}

impl TaskSlot {
    pub const fn empty() -> Self {
        Self { id: 0, class: CLASS_STANDARD, cpu: 0, active: false }
    }
}

pub const MAX_TASKS: usize = 32;

/// The whole SMP picture.  All fields are plain data so host tests can assert
/// on them without any hardware.
pub struct SmpTopology {
    pub bsp_lapic_id: u8,
    pub cpus: [CpuSlot; MAX_CPUS],
    pub cpu_count: usize,
    /// Rejected transitions — observable, never silent.
    pub illegal_transitions: u64,
    pub rejected_ipis: u64,
    /// Last IPI target bitmask (bit = slot index) and its kind.
    pub last_ipi_mask: u16,
    pub last_ipi_kind: Option<IpiKind>,
    pub tasks: [TaskSlot; MAX_TASKS],
}

impl SmpTopology {
    pub const fn new() -> Self {
        Self {
            bsp_lapic_id: 0,
            cpus: [CpuSlot::empty(); MAX_CPUS],
            cpu_count: 0,
            illegal_transitions: 0,
            rejected_ipis: 0,
            last_ipi_mask: 0,
            last_ipi_kind: None,
            tasks: [TaskSlot::empty(); MAX_TASKS],
        }
    }

    /// Install the BSP.  Exactly one CPU may ever be the BSP; a second attempt
    /// is rejected and counted instead of producing two boot processors.
    pub fn install_bsp(&mut self, lapic_id: u8, stack_top: u64) -> BringupResult {
        if self.cpu_count != 0 {
            self.illegal_transitions += 1;
            return BringupResult::Rejected;
        }
        if stack_top % STACK_ALIGN != 0 || stack_top < STACK_BYTES {
            self.illegal_transitions += 1;
            return BringupResult::Rejected;
        }
        self.bsp_lapic_id = lapic_id;
        self.cpus[0] = CpuSlot {
            lapic_id,
            state: CpuState::Bsp,
            stack_top,
            boosts: 0,
        };
        self.cpu_count = 1;
        BringupResult::Advanced(CpuState::Bsp)
    }

    /// Register an AP from a discovered LAPIC id.  Duplicate ids are refused —
    /// two slots claiming the same LAPIC id would corrupt IPI targeting.
    /// `stack_top` has the same meaning as in `install_bsp`: the top of this
    /// CPU's private stack, already computed by the caller.  Keeping one
    /// convention avoids a class of off-by-one-stack bugs in the glue.
    pub fn discover_ap(&mut self, lapic_id: u8, stack_top: u64) -> BringupResult {
        if self.cpu_count == 0 {
            return BringupResult::Rejected; // BSP must exist first
        }
        if self.cpus.iter().any(|c| c.state != CpuState::Absent && c.lapic_id == lapic_id) {
            self.illegal_transitions += 1;
            return BringupResult::Rejected;
        }
        let slot = match self.cpus.iter().position(|c| c.state == CpuState::Absent) {
            Some(i) => i,
            None => return BringupResult::TableFull,
        };
        if stack_top % STACK_ALIGN != 0 || stack_top < STACK_BYTES {
            self.illegal_transitions += 1;
            return BringupResult::Rejected;
        }
        self.cpus[slot] = CpuSlot {
            lapic_id,
            state: CpuState::Init,
            stack_top,
            boosts: 0,
        };
        self.cpu_count += 1;
        BringupResult::Advanced(CpuState::Init)
    }

    /// Drive one CPU through the next legal bring-up state.
    pub fn advance(&mut self, slot: usize) -> BringupResult {
        if slot >= MAX_CPUS {
            self.illegal_transitions += 1;
            return BringupResult::Rejected;
        }
        let cur = self.cpus[slot].state;
        match cur.advance() {
            Some(next) => {
                // BSP is already fully up; it has no further bring-up steps.
                if cur == CpuState::Bsp {
                    self.illegal_transitions += 1;
                    return BringupResult::Rejected;
                }
                self.cpus[slot].state = next;
                BringupResult::Advanced(next)
            }
            None => {
                self.illegal_transitions += 1;
                BringupResult::Rejected
            }
        }
    }

    /// Bring one AP all the way from INIT to RUNNING (INIT pulse already done
    /// by discovery).  Returns the number of successful steps.
    pub fn bring_up(&mut self, slot: usize) -> usize {
        let mut steps = 0;
        while self.cpus.get(slot).map(|c| c.state) == Some(CpuState::Init)
            || self.cpus.get(slot).map(|c| c.state) == Some(CpuState::Sipi)
        {
            match self.advance(slot) {
                BringupResult::Advanced(_) => steps += 1,
                BringupResult::Rejected => break,
                BringupResult::TableFull => break,
            }
        }
        steps
    }

    /// A CPU that is eligible to receive a reschedule/broadcast poke: both a
    /// running AP and the BSP (which is already in long mode and scheduling)
    /// count.  One predicate shared by directed and broadcast paths so they
    /// cannot drift apart.
    fn runs_tasks(state: CpuState) -> bool {
        matches!(state, CpuState::Bsp | CpuState::Running)
    }

    /// Send an IPI.  `target = None` broadcasts to every task-running CPU
    /// except the sender; `Some(slot)` is directed.  Only task-running CPUs
    /// can receive a reschedule poke; INIT/SIPI may target an INIT/SIPI-state AP.
    pub fn send_ipi(&mut self, from: usize, target: Option<usize>, kind: IpiKind) -> bool {
        if from >= MAX_CPUS || !matches!(self.cpus[from].state, CpuState::Bsp | CpuState::Running) {
            self.rejected_ipis += 1;
            return false;
        }
        let mut mask: u16 = 0;
        match target {
            Some(t) => {
                if t >= MAX_CPUS || t == from {
                    self.rejected_ipis += 1;
                    return false;
                }
                let st = self.cpus[t].state;
                let allowed = match kind {
                    IpiKind::Init => st == CpuState::Init || st == CpuState::Absent,
                    IpiKind::Sipi => st == CpuState::Init,
                    IpiKind::Reschedule => Self::runs_tasks(st),
                    IpiKind::Broadcast => Self::runs_tasks(st),
                };
                if !allowed {
                    self.rejected_ipis += 1;
                    return false;
                }
                mask |= 1 << t;
            }
            None => {
                for (i, c) in self.cpus.iter().enumerate() {
                    if i != from && matches!(kind, IpiKind::Broadcast | IpiKind::Reschedule)
                        && Self::runs_tasks(c.state)
                    {
                        mask |= 1 << i;
                    }
                }
                if mask == 0 {
                    self.rejected_ipis += 1;
                    return false;
                }
            }
        }
        self.last_ipi_mask = mask;
        self.last_ipi_kind = Some(kind);
        true
    }

    /// Bind a task to a CPU's runqueue.  Reject illegal class values and
    /// out-of-range CPUs instead of storing garbage.
    pub fn bind_task(&mut self, id: u32, class: u8, cpu: usize) -> bool {
        if class > CLASS_INTERACTIVE || cpu >= MAX_CPUS {
            return false;
        }
        if !matches!(self.cpus[cpu].state, CpuState::Bsp | CpuState::Running) {
            return false;
        }
        if let Some(slot) = self.tasks.iter_mut().find(|t| !t.active) {
            *slot = TaskSlot { id, class, cpu, active: true };
            true
        } else {
            false
        }
    }

    /// Number of active tasks on one CPU.  This is what a per-CPU scheduler
    /// reads to balance load without touching another CPU's queue.
    pub fn tasks_on(&self, cpu: usize) -> usize {
        self.tasks.iter().filter(|t| t.active && t.cpu == cpu).count()
    }

    /// Unbind a task; the queue slot becomes reusable.
    pub fn unbind_task(&mut self, id: u32) -> bool {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.active && t.id == id) {
            t.active = false;
            true
        } else {
            false
        }
    }

    /// Highest service class currently bound to a CPU (0 when empty).
    pub fn peak_class_on(&self, cpu: usize) -> u8 {
        self.tasks.iter()
            .filter(|t| t.active && t.cpu == cpu)
            .fold(0u8, |m, t| if t.class > m { t.class } else { m })
    }

    /// True when every discovered CPU except a Halted one is RUNNING and no
    /// two CPUs share a stack top.
    pub fn bringup_complete(&self) -> bool {
        let mut tops = [0u64; MAX_CPUS];
        for (i, c) in self.cpus.iter().enumerate().take(self.cpu_count) {
            if c.state != CpuState::Bsp && c.state != CpuState::Running {
                return false;
            }
            if tops[..i].contains(&c.stack_top) {
                return false;
            }
            tops[i] = c.stack_top;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topology_2cpu() -> SmpTopology {
        let mut t = SmpTopology::new();
        assert_eq!(t.install_bsp(0, STACK_BYTES), BringupResult::Advanced(CpuState::Bsp));
        assert_eq!(t.discover_ap(1, STACK_BYTES * 2), BringupResult::Advanced(CpuState::Init));
        t
    }

    #[test]
    fn state_machine_only_has_the_legal_forward_path() {
        assert_eq!(CpuState::Absent.advance(), Some(CpuState::Init));
        assert_eq!(CpuState::Init.advance(), Some(CpuState::Sipi));
        assert_eq!(CpuState::Sipi.advance(), Some(CpuState::Running));
        assert_eq!(CpuState::Running.advance(), Some(CpuState::Halted));
        assert_eq!(CpuState::Bsp.advance(), None);
        assert_eq!(CpuState::Halted.advance(), None);
    }

    #[test]
    fn bsp_is_unique_and_second_install_is_rejected() {
        let mut t = topology_2cpu();
        assert_eq!(t.install_bsp(3, STACK_BYTES * 8), BringupResult::Rejected);
        assert_eq!(t.illegal_transitions, 1);
        assert_eq!(t.cpus.iter().filter(|c| c.is_bsp()).count(), 1);
    }

    #[test]
    fn bsp_requires_nonzero_aligned_stack() {
        let mut t = SmpTopology::new();
        assert_eq!(t.install_bsp(0, STACK_BYTES - 1), BringupResult::Rejected);
        assert_eq!(t.install_bsp(0, STACK_BYTES + 1), BringupResult::Rejected);
        assert_eq!(t.install_bsp(0, STACK_BYTES), BringupResult::Advanced(CpuState::Bsp));
    }

    #[test]
    fn ap_requires_bsp_first_and_rejects_duplicate_lapic_id() {
        let mut t = SmpTopology::new();
        assert_eq!(t.discover_ap(1, STACK_BYTES), BringupResult::Rejected);
        assert_eq!(t.install_bsp(0, STACK_BYTES), BringupResult::Advanced(CpuState::Bsp));
        assert_eq!(t.discover_ap(0, STACK_BYTES * 2), BringupResult::Rejected, "duplicate BSP id");
        assert_eq!(t.discover_ap(1, STACK_BYTES * 2), BringupResult::Advanced(CpuState::Init));
    }

    #[test]
    fn bring_up_walks_init_sipi_running_and_then_rejects_extra_step() {
        let mut t = topology_2cpu();
        assert_eq!(t.bring_up(1), 2, "INIT -> SIPI -> RUNNING");
        assert_eq!(t.cpus[1].state, CpuState::Running);
        assert_eq!(t.advance(1), BringupResult::Advanced(CpuState::Halted));
        assert_eq!(t.advance(1), BringupResult::Rejected, "halted is terminal");
        assert_eq!(t.illegal_transitions, 1);
    }

    #[test]
    fn bsp_cannot_be_advanced_through_ap_path() {
        let mut t = topology_2cpu();
        assert_eq!(t.advance(0), BringupResult::Rejected);
        assert_eq!(t.cpus[0].state, CpuState::Bsp);
        assert_eq!(t.illegal_transitions, 1);
    }

    #[test]
    fn duplicate_sipi_is_rejected() {
        let mut t = topology_2cpu();
        t.advance(1); // Init -> Sipi
        t.advance(1); // Sipi -> Running
        assert_eq!(t.send_ipi(0, Some(1), IpiKind::Sipi), false, "running AP cannot take another SIPI");
        assert_eq!(t.rejected_ipis, 1);
    }

    #[test]
    fn stacks_are_distinct_and_aligned() {
        let mut t = topology_2cpu();
        t.bring_up(1);
        assert_eq!(t.cpus[0].stack_top, STACK_BYTES);
        assert_eq!(t.cpus[1].stack_top, STACK_BYTES * 2);
        assert_ne!(t.cpus[0].stack_top, t.cpus[1].stack_top);
        for c in t.cpus.iter().take(t.cpu_count) {
            assert_eq!(c.stack_top % STACK_ALIGN, 0);
        }
        assert!(t.bringup_complete());
    }

    #[test]
    fn bringup_incomplete_while_an_ap_is_parked() {
        let t = topology_2cpu();
        assert!(!t.bringup_complete(), "AP still in INIT");
    }

    #[test]
    fn directed_reschedule_ipi_sets_exact_target_mask() {
        let mut t = topology_2cpu();
        t.bring_up(1);
        assert!(t.send_ipi(0, Some(1), IpiKind::Reschedule));
        assert_eq!(t.last_ipi_mask, 0b0010);
        assert_eq!(t.last_ipi_kind, Some(IpiKind::Reschedule));
    }

    #[test]
    fn broadcast_reaches_only_other_running_cpus() {
        let mut t = topology_2cpu();
        t.bring_up(1);
        assert!(t.send_ipi(1, None, IpiKind::Broadcast));
        // sender is slot 1; only slot 0 (BSP) is a RUNNING target.
        assert_eq!(t.last_ipi_mask, 0b0001);
    }

    #[test]
    fn broadcast_with_no_receiver_is_rejected() {
        let mut t = SmpTopology::new();
        t.install_bsp(0, STACK_BYTES);
        assert!(!t.send_ipi(0, None, IpiKind::Broadcast));
        assert_eq!(t.rejected_ipis, 1);
    }

    #[test]
    fn cannot_ipi_self_or_from_a_parked_ap() {
        let mut t = topology_2cpu();
        t.bring_up(1);
        assert!(!t.send_ipi(1, Some(1), IpiKind::Reschedule), "self-IPI refused");
        assert!(!t.send_ipi(2, Some(0), IpiKind::Reschedule), "no such CPU");
    }

    #[test]
    fn runqueues_are_per_cpu_and_isolated() {
        let mut t = topology_2cpu();
        t.bring_up(1);
        assert!(t.bind_task(100, CLASS_INTERACTIVE, 0));
        assert!(t.bind_task(101, CLASS_UTILITY, 0));
        assert!(t.bind_task(200, CLASS_STANDARD, 1));
        assert_eq!(t.tasks_on(0), 2);
        assert_eq!(t.tasks_on(1), 1);
        assert_eq!(t.peak_class_on(0), CLASS_INTERACTIVE);
        assert_eq!(t.peak_class_on(1), CLASS_STANDARD);
        // Unbinding on one CPU leaves the other intact.
        assert!(t.unbind_task(100));
        assert_eq!(t.tasks_on(0), 1);
        assert_eq!(t.tasks_on(1), 1);
    }

    #[test]
    fn bind_rejects_illegal_class_and_unready_cpu() {
        let mut t = topology_2cpu(); // AP still in INIT
        assert!(!t.bind_task(1, CLASS_INTERACTIVE + 1, 0), "bad class");
        assert!(!t.bind_task(1, CLASS_STANDARD, 1), "AP not running");
        assert!(!t.bind_task(1, CLASS_STANDARD, MAX_CPUS), "no such cpu");
    }

    #[test]
    fn task_table_full_is_reported_not_overwritten() {
        let mut t = topology_2cpu();
        for i in 0..MAX_TASKS as u32 {
            assert!(t.bind_task(i, CLASS_STANDARD, 0));
        }
        assert!(!t.bind_task(999, CLASS_STANDARD, 0), "table full");
        assert_eq!(t.tasks_on(0), MAX_TASKS);
    }

    #[test]
    fn cpu_table_full_is_reported() {
        let mut t = topology_2cpu();
        for id in 2..MAX_CPUS as u8 {
            assert_eq!(t.discover_ap(id, STACK_BYTES * (id as u64 + 1)), BringupResult::Advanced(CpuState::Init));
        }
        assert_eq!(t.cpu_count, MAX_CPUS);
        assert_eq!(t.discover_ap(99, STACK_BYTES * 100), BringupResult::TableFull);
    }

    #[test]
    fn wire_names_are_stable_for_serial_trace() {
        assert_eq!(CpuState::Bsp.name(), "bsp");
        assert_eq!(CpuState::Sipi.name(), "sipi");
        assert_eq!(CpuState::Running.name(), "running");
    }

    #[test]
    fn full_four_cpu_bringup_is_complete() {
        let mut t = topology_2cpu();
        for id in 2..4u8 {
            t.discover_ap(id, STACK_BYTES * (id as u64 + 1));
        }
        for slot in 1..t.cpu_count {
            assert_eq!(t.bring_up(slot), 2);
        }
        assert!(t.bringup_complete());
        assert_eq!(t.illegal_transitions, 0);
    }
}
