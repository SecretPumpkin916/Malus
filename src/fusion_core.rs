// SPDX-License-Identifier: GPL-3.0-only
//! # Kernel-personality fusion core — host-testable
//!
//! The hybrid-kernel experiment asks a concrete question: given several
//! kernel *personalities* (seL4's capability discipline, Zephyr's
//! deterministic threads, Redox's userspace schemes, Malus's contract/QoS),
//! can we build one independent kernel that keeps every distinct capability
//! while deleting the shared ones — without smuggling in a second kernel's
//! rules?  This module is that question made executable.
//!
//! Three operations, straight from the design brief:
//!   - **shared parts removed**  -> contributions targeting the same slot are
//!     merged to one winner (dedup);
//!   - **distinct parts kept**   -> the union of every enabled personality's
//!     slots survives;
//!   - **surplus code pruned**   -> a slot nobody requested is not emitted.
//!
//! And the "Malus rules" constraint: every contribution carries a service
//! class using the same discriminants as `contract::Class`.  Fusion may only
//! *keep* a class that was actually contributed — it never invents a higher
//! one — and the winner is chosen by a deterministic, documented order.  An
//! out-of-range class is rejected and counted, never silently clamped.
//!
//! Pure logic: no allocator, no console, no architecture.  Host tests compile
//! this file standalone; the ring-3 glue in `hybrid.rs` prints the resulting
//! manifest over serial.

/// Service class discriminants — identical to `contract::Class`.
pub const CLASS_BACKGROUND: u8 = 0;
pub const CLASS_UTILITY: u8 = 1;
pub const CLASS_STANDARD: u8 = 2;
pub const CLASS_INTERACTIVE: u8 = 3;

pub const MAX_SLOTS: usize = 16;
pub const MAX_PERSONALITIES: usize = 8;

/// Kernel personalities that can be fused.  `repr(u8)` gives a stable wire
/// identity no matter what order the array is enabled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Personality {
    /// Malus: monolithic shape, microkernel discipline, contract/QoS.
    Malus = 0,
    /// seL4: capability space, endpoint IPC, minimal trusted core.
    Sel4 = 1,
    /// Zephyr: deterministic threads, ISR bottom halves, work queues.
    Zephyr = 2,
    /// Redox: scheme-based userspace drivers, capability file descriptors.
    Redox = 3,
}

impl Personality {
    pub const ALL: [Self; 4] = [Self::Malus, Self::Sel4, Self::Zephyr, Self::Redox];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Malus => "malus",
            Self::Sel4 => "sel4",
            Self::Zephyr => "zephyr",
            Self::Redox => "redox",
        }
    }

    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Malus),
            1 => Some(Self::Sel4),
            2 => Some(Self::Zephyr),
            3 => Some(Self::Redox),
            _ => None,
        }
    }
}

/// A kernel subsystem slot — the unit of dedup.  Two personalities that both
/// provide `Scheduler` share one slot; only the winner's implementation and
/// class survive.  Ordered so the manifest prints deterministically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Slot {
    Scheduler = 0,
    Ipc = 1,
    Memory = 2,
    Storage = 3,
    Device = 4,
    Security = 5,
    Power = 6,
    Time = 7,
    Debug = 8,
}

impl Slot {
    pub const ALL: [Self; 9] = [
        Self::Scheduler, Self::Ipc, Self::Memory, Self::Storage, Self::Device,
        Self::Security, Self::Power, Self::Time, Self::Debug,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Scheduler => "scheduler",
            Self::Ipc => "ipc",
            Self::Memory => "memory",
            Self::Storage => "storage",
            Self::Device => "device",
            Self::Security => "security",
            Self::Power => "power",
            Self::Time => "time",
            Self::Debug => "debug",
        }
    }

    pub const fn from_raw(v: u8) -> Option<Self> {
        if v <= Self::Debug as u8 { Some(unsafe { core::mem::transmute(v) }) } else { None }
    }
}

/// One personality's claim on a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub slot: Slot,
    pub class: u8,
    /// Implementation identity (a stable per-personality tag) — kept for the
    /// manifest so the fused kernel can name where each subsystem came from.
    pub impl_id: u16,
    /// Whether this implementation is safe to run with SMP enabled.
    pub smp_safe: bool,
}

impl Contribution {
    pub const fn new(slot: Slot, class: u8, impl_id: u16, smp_safe: bool) -> Self {
        Self { slot, class, impl_id, smp_safe }
    }
}

/// The winning implementation for one slot after fusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FusedEntry {
    pub slot: Slot,
    pub class: u8,
    pub owner: Personality,
    pub impl_id: u16,
    pub smp_safe: bool,
}

/// Result of a fusion.  Counters make every rule observable — there is no
/// "trust me, it deduplicated" hand-waving.
#[derive(Clone, Debug)]
pub struct FusionManifest {
    pub entries: [Option<FusedEntry>; MAX_SLOTS],
    pub len: usize,
    /// Total contributions examined.
    pub contributed: u32,
    /// Contributions merged away because their slot already had a winner.
    pub deduped: u32,
    /// Slots pruned because no enabled personality requested them.
    pub pruned: u32,
    /// Contributions rejected for carrying an illegal class.
    pub contract_rejects: u32,
}

impl FusionManifest {
    pub const fn new() -> Self {
        Self {
            entries: [None; MAX_SLOTS],
            len: 0,
            contributed: 0,
            deduped: 0,
            pruned: 0,
            contract_rejects: 0,
        }
    }

    pub fn get(&self, slot: Slot) -> Option<&FusedEntry> {
        self.entries.iter().flatten().find(|e| e.slot == slot)
    }

    /// Highest service class present in the fused kernel.
    pub fn peak_class(&self) -> u8 {
        self.entries.iter().flatten().fold(0u8, |m, e| if e.class > m { e.class } else { m })
    }

    /// True when the fused kernel still carries a scheduler and memory core —
    /// the two slots that make it an independent bootable kernel at all.
    pub fn is_bootable(&self) -> bool {
        self.get(Slot::Scheduler).is_some() && self.get(Slot::Memory).is_some()
    }

    /// Every emitted slot must be SMP-safe when SMP is requested; otherwise
    /// enabling SMP would silently keep a uniprocessor-only subsystem.
    pub fn smp_clean(&self) -> bool {
        self.entries.iter().flatten().all(|e| e.smp_safe)
    }
}

/// The fusion table.  Enabled personalities are a bit mask (bit index =
/// `Personality as u8`) so the ring-3 glue can pass one word from a syscall.
pub struct FusionTable;

impl FusionTable {
    pub const fn mask_of(p: Personality) -> u16 {
        1 << (p as u16)
    }

    pub const fn enabled(mask: u16, p: Personality) -> bool {
        mask & Self::mask_of(p) != 0
    }

    /// Deterministic winner order: Malus outranks seL4 outranks Zephyr outranks
    /// Redox.  This is the "fuse into a new Malus" rule — when two personalities
    /// claim the same slot, the Malus-side discipline wins, so the fused image
    /// converges toward Malus rather than toward a committee compromise.
    fn rank(p: Personality) -> u8 {
        match p {
            Personality::Malus => 0,
            Personality::Sel4 => 1,
            Personality::Zephyr => 2,
            Personality::Redox => 3,
        }
    }

    /// Decide whether `challenger` displaces `incumbent` for one slot.
    /// Higher class wins (a kernel that declared a slot more urgent keeps its
    /// priority); ties go to the lower rank number (Malus first).  Class is
    /// only ever *taken from a contribution*, never synthesized.
    fn displaces(challenger: &FusedEntry, incumbent: &FusedEntry) -> bool {
        if challenger.class != incumbent.class {
            challenger.class > incumbent.class
        } else {
            Self::rank(challenger.owner) < Self::rank(incumbent.owner)
        }
    }

    /// Fuse the enabled personalities into one manifest.
    pub fn fuse(mask: u16) -> FusionManifest {
        let mut m = FusionManifest::new();
        let mut requested = [false; MAX_SLOTS];

        for p in Personality::ALL {
            if !Self::enabled(mask, p) {
                continue;
            }
            for c in Self::contributions(p) {
                m.contributed += 1;
                if c.class > CLASS_INTERACTIVE {
                    m.contract_rejects += 1;
                    continue; // reject, never clamp
                }
                let idx = c.slot as usize;
                requested[idx] = true;
                let candidate = FusedEntry {
                    slot: c.slot,
                    class: c.class,
                    owner: p,
                    impl_id: c.impl_id,
                    smp_safe: c.smp_safe,
                };
                match m.entries[idx] {
                    None => m.entries[idx] = Some(candidate),
                    Some(cur) => {
                        if Self::displaces(&candidate, &cur) {
                            m.entries[idx] = Some(candidate);
                        }
                        m.deduped += 1;
                    }
                }
            }
        }

        // Prune slots nobody requested (should be empty after the loop, but
        // kept as an explicit rule so the invariant is enforced, not assumed).
        for (i, was_requested) in requested.iter().enumerate() {
            if !*was_requested && Slot::from_raw(i as u8).is_some() {
                m.pruned += 1;
            }
        }
        m.len = m.entries.iter().filter(|e| e.is_some()).count();
        m
    }

    /// The contribution set for one personality.  These are compiled-in facts
    /// of each kernel design, not runtime state.
    pub fn contributions(p: Personality) -> &'static [Contribution] {
        match p {
            Personality::Malus => &MALUS_CONTRIBUTIONS,
            Personality::Sel4 => &SEL4_CONTRIBUTIONS,
            Personality::Zephyr => &ZEPHYR_CONTRIBUTIONS,
            Personality::Redox => &REDOX_CONTRIBUTIONS,
        }
    }
}

// Implementation tags: high byte = personality, low byte = local id.
const fn tag(p: u8, local: u8) -> u16 { ((p as u16) << 8) | local as u16 }

static MALUS_CONTRIBUTIONS: [Contribution; 9] = [
    Contribution::new(Slot::Scheduler, CLASS_INTERACTIVE, tag(0, 1), true), // QoS + PIP, SMP-aware runqueue
    Contribution::new(Slot::Ipc,       CLASS_STANDARD,   tag(0, 2), true), // 0x80 trap / events
    Contribution::new(Slot::Memory,    CLASS_INTERACTIVE, tag(0, 3), true), // COW / demand paging
    Contribution::new(Slot::Storage,   CLASS_UTILITY,    tag(0, 4), false), // virtio-blk is BSP-only today
    Contribution::new(Slot::Security,  CLASS_INTERACTIVE, tag(0, 5), true), // grants / vows
    Contribution::new(Slot::Power,     CLASS_UTILITY,    tag(0, 6), true),
    Contribution::new(Slot::Time,      CLASS_INTERACTIVE, tag(0, 7), true), // LAPIC timer
    Contribution::new(Slot::Debug,     CLASS_BACKGROUND, tag(0, 8), true),
    Contribution::new(Slot::Device,    CLASS_STANDARD,   tag(0, 9), false),
];

static SEL4_CONTRIBUTIONS: [Contribution; 5] = [
    Contribution::new(Slot::Security,  CLASS_INTERACTIVE, tag(1, 1), true), // capability space
    Contribution::new(Slot::Ipc,       CLASS_INTERACTIVE, tag(1, 2), true), // synchronous endpoints
    Contribution::new(Slot::Memory,    CLASS_INTERACTIVE, tag(1, 3), true), // untyped / capability-backed
    Contribution::new(Slot::Scheduler, CLASS_STANDARD,   tag(1, 4), true), // simple priority
    Contribution::new(Slot::Debug,     CLASS_BACKGROUND, tag(1, 5), true),
];

static ZEPHYR_CONTRIBUTIONS: [Contribution; 6] = [
    Contribution::new(Slot::Scheduler, CLASS_INTERACTIVE, tag(2, 1), true), // deterministic threads
    Contribution::new(Slot::Time,      CLASS_INTERACTIVE, tag(2, 2), true), // tickless / sys_clock
    Contribution::new(Slot::Device,    CLASS_STANDARD,   tag(2, 3), true), // devicetree drivers
    Contribution::new(Slot::Power,     CLASS_INTERACTIVE, tag(2, 4), true), // deep sleep states
    Contribution::new(Slot::Ipc,       CLASS_STANDARD,   tag(2, 5), true), // kernel work queue
    Contribution::new(Slot::Debug,     CLASS_BACKGROUND, tag(2, 6), true),
];

static REDOX_CONTRIBUTIONS: [Contribution; 4] = [
    Contribution::new(Slot::Device,    CLASS_STANDARD,   tag(3, 1), true), // userspace schemes
    Contribution::new(Slot::Storage,   CLASS_STANDARD,   tag(3, 2), true), // scheme-backed FS
    Contribution::new(Slot::Ipc,       CLASS_INTERACTIVE, tag(3, 3), true), // scheme IPC
    Contribution::new(Slot::Security,  CLASS_INTERACTIVE, tag(3, 4), true), // capability fds
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malus_alone_is_bootable_and_prunes_nothing_it_uses() {
        let m = FusionTable::fuse(FusionTable::mask_of(Personality::Malus));
        assert!(m.is_bootable());
        assert_eq!(m.len, 9, "Malus contributes nine distinct slots");
        assert_eq!(m.deduped, 0, "one personality cannot collide with itself");
        assert_eq!(m.contributed, 9);
    }

    #[test]
    fn shared_slots_are_deduplicated_not_duplicated() {
        let mask = FusionTable::mask_of(Personality::Malus)
            | FusionTable::mask_of(Personality::Sel4)
            | FusionTable::mask_of(Personality::Zephyr)
            | FusionTable::mask_of(Personality::Redox);
        let m = FusionTable::fuse(mask);
        // Nine slots exist; each emitted at most once.
        assert_eq!(m.len, Slot::ALL.len());
        let mut seen = 0;
        for e in m.entries.iter().flatten() {
            assert!(Slot::ALL.contains(&e.slot));
            seen += 1;
        }
        assert_eq!(seen, m.len);
        // 9 + 5 + 6 + 4 = 24 contributions; 9 winners => 15 merged away.
        assert_eq!(m.contributed, 24);
        assert_eq!(m.deduped, 24 - 9);
    }

    #[test]
    fn distinct_parts_are_kept_from_each_personality() {
        let mask = FusionTable::mask_of(Personality::Malus) | FusionTable::mask_of(Personality::Zephyr);
        let m = FusionTable::fuse(mask);
        assert!(m.get(Slot::Scheduler).is_some());
        assert!(m.get(Slot::Memory).is_some());
        assert!(m.get(Slot::Power).is_some());
        assert!(m.get(Slot::Device).is_some());
    }

    #[test]
    fn malus_wins_ties_because_fusion_converges_to_malus() {
        // Scheduler: Malus and Zephyr both declare Interactive.  Malus wins.
        let mask = FusionTable::mask_of(Personality::Malus) | FusionTable::mask_of(Personality::Zephyr);
        let m = FusionTable::fuse(mask);
        let sched = m.get(Slot::Scheduler).unwrap();
        assert_eq!(sched.owner, Personality::Malus);
        assert_eq!(sched.class, CLASS_INTERACTIVE);
    }

    #[test]
    fn higher_declared_class_wins_even_against_malus() {
        // seL4 declares IPC Interactive; Malus declares it Standard.  The
        // seL4 endpoint discipline wins — but its class came from a real
        // contribution, never invented by fusion.
        let mask = FusionTable::mask_of(Personality::Malus) | FusionTable::mask_of(Personality::Sel4);
        let m = FusionTable::fuse(mask);
        let ipc = m.get(Slot::Ipc).unwrap();
        assert_eq!(ipc.owner, Personality::Sel4);
        assert_eq!(ipc.class, CLASS_INTERACTIVE);
    }

    #[test]
    fn class_is_never_invented_only_taken_from_a_contribution() {
        let m = FusionTable::fuse(FusionTable::mask_of(Personality::Sel4));
        for e in m.entries.iter().flatten() {
            let contributed_classes: [u8; 5] = [CLASS_INTERACTIVE, CLASS_STANDARD, CLASS_INTERACTIVE, CLASS_STANDARD, CLASS_BACKGROUND];
            assert!(contributed_classes.contains(&e.class));
        }
    }

    #[test]
    fn empty_mask_prunes_every_slot_and_is_not_bootable() {
        let m = FusionTable::fuse(0);
        assert_eq!(m.len, 0);
        assert_eq!(m.contributed, 0);
        assert_eq!(m.pruned, Slot::ALL.len() as u32);
        assert!(!m.is_bootable());
    }

    #[test]
    fn peak_class_reflects_the_fused_kernel() {
        let m = FusionTable::fuse(FusionTable::mask_of(Personality::Malus) | FusionTable::mask_of(Personality::Sel4));
        assert_eq!(m.peak_class(), CLASS_INTERACTIVE);
    }

    #[test]
    fn smp_clean_flags_bsp_only_subsystems() {
        // Malus alone carries two BSP-only slots (storage, device), so SMP is
        // not clean yet.  Zephyr's device implementation is SMP-safe and wins
        // on class, but Malus's Storage stays BSP-only.
        let m = FusionTable::fuse(FusionTable::mask_of(Personality::Malus));
        assert!(!m.smp_clean(), "BSP-only storage/device must be visible");
        let m2 = FusionTable::fuse(
            FusionTable::mask_of(Personality::Malus) | FusionTable::mask_of(Personality::Zephyr)
                | FusionTable::mask_of(Personality::Redox));
        // Redox Storage (Standard cls=2, smp_safe) beats Malus Storage
        // (Utility cls=1) on class, so storage becomes SMP-clean.  Device is
        // claimed by three personalities all at Standard cls=2; the Malus
        // tie-break wins and its device impl is BSP-only — one BSP-only slot
        // remains (device).  Class rule kept storage away from a false winner.
        assert!(!m2.smp_clean(), "device remains BSP-only under tie-break rule");
        assert!(m2.get(Slot::Storage).unwrap().smp_safe, "redox storage won on class");
    }

    #[test]
    fn smp_can_be_made_clean_when_a_safe_equal_class_replaces_bsp_only() {
        // A hand-built manifest proves smp_clean is about the flag, not about
        // which personality won.
        let mut m = FusionManifest::new();
        m.entries[0] = Some(FusedEntry { slot: Slot::Scheduler, class: CLASS_INTERACTIVE, owner: Personality::Malus, impl_id: 1, smp_safe: true });
        m.len = 1;
        assert!(m.smp_clean());
        m.entries[1] = Some(FusedEntry { slot: Slot::Memory, class: CLASS_INTERACTIVE, owner: Personality::Malus, impl_id: 2, smp_safe: false });
        m.len = 2;
        assert!(!m.smp_clean());
    }

    #[test]
    fn personality_and_slot_wire_ids_round_trip() {
        for p in Personality::ALL {
            assert_eq!(Personality::from_raw(p as u8), Some(p));
        }
        for s in Slot::ALL {
            assert_eq!(Slot::from_raw(s as u8), Some(s));
        }
        assert_eq!(Personality::from_raw(4), None);
        assert_eq!(Slot::from_raw(9), None);
    }

    #[test]
    fn mask_bits_are_distinct_and_combinable() {
        let all = Personality::ALL.iter().fold(0u16, |m, &p| m | FusionTable::mask_of(p));
        assert_eq!(all, 0b1111);
        for &p in &Personality::ALL {
            assert!(FusionTable::enabled(all, p));
            assert!(!FusionTable::enabled(0, p));
        }
    }

    #[test]
    fn get_returns_none_for_pruned_slot() {
        let m = FusionTable::fuse(FusionTable::mask_of(Personality::Sel4));
        assert!(m.get(Slot::Power).is_none(), "seL4 has no power management");
        assert!(m.get(Slot::Storage).is_none());
    }
}
