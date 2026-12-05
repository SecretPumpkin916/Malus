// SPDX-License-Identifier: GPL-3.0-only
//! # Trace — the unified diagnostic ring
//!
//! One ring for the whole kernel.  The arbiter, the gate, the port and the
//! power plane all write the same record shape, so a single reader can
//! reconstruct an ordering across subsystems.  Observation is not a second
//! mechanism bolted on afterwards; it is part of the boot path.

use crate::contract::Class;

pub const TRACE_CAP: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Origin {
    Boot = 0,
    Arbiter = 1,
    Gate = 2,
    Port = 3,
    Power = 4,
    Domain = 5,
}

impl Origin {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Arbiter => "arbiter",
            Self::Gate => "gate",
            Self::Port => "port",
            Self::Power => "power",
            Self::Domain => "domain",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u32,
    pub origin: Origin,
    pub code: u16,
    pub arg: u64,
    pub class: Class,
}

pub struct Trace {
    ring: [Option<Record>; TRACE_CAP],
    head: usize,
    count: usize,
    seq: u32,
    pub total: u32,
}

impl Trace {
    pub const fn new() -> Self {
        Self { ring: [None; TRACE_CAP], head: 0, count: 0, seq: 0, total: 0 }
    }

    pub fn push(&mut self, origin: Origin, code: u16, arg: u64, class: Class) {
        let rec = Record { seq: self.seq, origin, code, arg, class };
        self.seq = self.seq.wrapping_add(1);
        self.total = self.total.wrapping_add(1);
        if self.count == TRACE_CAP {
            self.head = (self.head + 1) % TRACE_CAP;
            self.count -= 1;
        }
        let at = (self.head + self.count) % TRACE_CAP;
        self.ring[at] = Some(rec);
        self.count += 1;
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub fn at(&self, i: usize) -> Option<Record> {
        if i >= self.count {
            None
        } else {
            self.ring[(self.head + i) % TRACE_CAP]
        }
    }
}
