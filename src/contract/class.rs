// SPDX-License-Identifier: GPL-3.0-only
//! # Class — the service-class contract
//!
//! Malus has one declaration of intent and derives every layer's priority
//! from it.  There is no separate knob for the arbiter, the block lanes, the
//! wire or the interrupt threads: a single `Class` produces a `ClassMap`,
//! and the map is the only thing any subsystem is allowed to read.
//!
//! Illegal states are unrepresentable here.  An out-of-range value cannot
//! become a `Class`; every numeric mapping is a total function over the four
//! variants, so two layers can never drift apart.

/// Four service classes, ordered from least to most urgent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Class {
    /// Maintenance, indexing, backup.  Throttle freely.
    Background = 0,
    /// Long-running work the operator is not waiting on.
    Utility = 1,
    /// Ordinary work.  The default before anything is declared.
    Standard = 2,
    /// Foreground interaction, input, audio.  Latency sensitive.
    Interactive = 3,
}

impl Class {
    pub const DEFAULT: Self = Self::Standard;
    pub const ALL: [Self; 4] = [
        Self::Background,
        Self::Utility,
        Self::Standard,
        Self::Interactive,
    ];

    /// Decode from the gate ABI.  Reject, never clamp: clamping hides a bug
    /// at the boundary and turns a malformed call into silent throttling.
    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Background),
            1 => Some(Self::Utility),
            2 => Some(Self::Standard),
            3 => Some(Self::Interactive),
            _ => None,
        }
    }

    pub const fn raw(self) -> u8 {
        self as u8
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Utility => "utility",
            Self::Standard => "standard",
            Self::Interactive => "interactive",
        }
    }

    /// Arbiter weight.  Higher class gets a larger share of the run queue.
    pub const fn weight(self) -> u16 {
        match self {
            Self::Background => 16,
            Self::Utility => 64,
            Self::Standard => 128,
            Self::Interactive => 256,
        }
    }

    /// Scheduling bias, -20..19.  A single scalar derived from the class;
    /// the arbiter adds a small per-actor offset on top of this baseline.
    pub const fn bias(self) -> i8 {
        match self {
            Self::Background => 19,
            Self::Utility => 5,
            Self::Standard => 0,
            Self::Interactive => -10,
        }
    }

    /// Block-lane priority, 0..7 (lower is more urgent).
    pub const fn lane(self) -> u8 {
        match self {
            Self::Background => 7,
            Self::Utility => 4,
            Self::Standard => 2,
            Self::Interactive => 0,
        }
    }

    /// Wire priority, 0..7 (lower is more urgent).
    pub const fn wire(self) -> u8 {
        self.lane()
    }

    /// Interrupt-thread bias.
    pub const fn irq_bias(self) -> i8 {
        match self {
            Self::Background => 5,
            Self::Utility => 2,
            Self::Standard => 0,
            Self::Interactive => -5,
        }
    }

    /// Whether the reclaimer should visit this actor's pages first under
    /// pressure.  Degradation is graded, not a single kill at the ceiling.
    pub const fn reclaim_first(self) -> bool {
        matches!(self, Self::Background | Self::Utility)
    }

    /// A child inherits the parent's class and may only move down.  This is
    /// what prevents priority escalation through a chain of forks.
    pub const fn inherited(self) -> Self {
        self
    }

    /// True when `target` is a legal narrowing from `self`.
    pub const fn may_narrow_to(self, target: Self) -> bool {
        (target as u8) <= (self as u8)
    }
}

/// The complete cross-layer mapping.  Built from one class value so the
/// layers cannot disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClassMap {
    pub class: Class,
    pub weight: u16,
    pub bias: i8,
    pub lane: u8,
    pub wire: u8,
    pub irq_bias: i8,
    pub reclaim_first: bool,
}

impl ClassMap {
    pub const fn of(class: Class) -> Self {
        Self {
            class,
            weight: class.weight(),
            bias: class.bias(),
            lane: class.lane(),
            wire: class.wire(),
            irq_bias: class.irq_bias(),
            reclaim_first: class.reclaim_first(),
        }
    }
}
