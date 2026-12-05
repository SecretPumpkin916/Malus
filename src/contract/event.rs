// SPDX-License-Identifier: GPL-3.0-only
//! # Event — the single completion source
//!
//! There is one wait point in Malus.  I/O completion, signals, timers, child
//! exits and device notices all arrive as the same `Event` through the same
//! port.  Five separate readiness mechanisms would mean five wakeup paths;
//! one port means one.

use super::class::Class;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Event {
    Io = 0,
    Signal = 1,
    Timer = 2,
    Child = 3,
    Device = 4,
}

impl Event {
    pub const ALL: [Self; 5] = [
        Self::Io,
        Self::Signal,
        Self::Timer,
        Self::Child,
        Self::Device,
    ];

    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Io),
            1 => Some(Self::Signal),
            2 => Some(Self::Timer),
            3 => Some(Self::Child),
            4 => Some(Self::Device),
            _ => None,
        }
    }

    pub const fn raw(self) -> u8 {
        self as u8
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Io => "io",
            Self::Signal => "signal",
            Self::Timer => "timer",
            Self::Child => "child",
            Self::Device => "device",
        }
    }
}

/// A posted completion.  `class` is the class of the actor that caused it,
/// so the port can order by the same contract as the arbiter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Posting {
    pub event: Event,
    pub origin: u32,
    pub class: Class,
    pub payload: u64,
}

impl Posting {
    pub const fn new(event: Event, origin: u32, class: Class, payload: u64) -> Self {
        Self { event, origin, class, payload }
    }
}

/// A bounded ring of completed events — one wait point, one trace of what
/// passed through it.  Fixed capacity keeps the kernel allocation-free on
/// the wakeup path.
pub struct Port<const N: usize> {
    ring: [Option<Posting>; N],
    head: usize,
    count: usize,
    dropped: u64,
}

impl<const N: usize> Port<N> {
    pub const fn new() -> Self {
        Self {
            ring: [None; N],
            head: 0,
            count: 0,
            dropped: 0,
        }
    }

    pub fn post(&mut self, posting: Posting) {
        if self.count == N {
            self.dropped += 1;
            self.head = (self.head + 1) % N;
            self.count -= 1;
        }
        let at = (self.head + self.count) % N;
        self.ring[at] = Some(posting);
        self.count += 1;
    }

    /// Pop the most urgent pending posting: interactive first, then FIFO.
    pub fn take(&mut self) -> Option<Posting> {
        if self.count == 0 {
            return None;
        }
        let mut best = 0usize;
        for i in 1..self.count {
            let idx = (self.head + i) % N;
            let c = self.ring[idx].map(|p| p.class).unwrap_or(Class::Background);
            let b = self.ring[(self.head + best) % N]
                .map(|p| p.class)
                .unwrap_or(Class::Background);
            if c > b {
                best = i;
            }
        }
        let idx = (self.head + best) % N;
        let out = self.ring[idx].take();
        // Compact the hole by shifting the tail left one slot.
        let mut i = best;
        while i + 1 < self.count {
            let src = (self.head + i + 1) % N;
            let dst = (self.head + i) % N;
            self.ring[dst] = self.ring[src].take();
            i += 1;
        }
        self.count -= 1;
        out
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub const fn dropped(&self) -> u64 {
        self.dropped
    }
}
