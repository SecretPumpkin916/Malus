// SPDX-License-Identifier: GPL-3.0-only
//! # Actor — an execution context
//!
//! An actor is the only schedulable thing in Malus.  It carries its class,
//! its handle set, its vow and its domain in one place, so no subsystem can
//! read a priority without also seeing the authority and intent behind it.

use crate::contract::{Class, ClassMap, Grant, Handle, Vow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ActorState {
    /// Created, not yet admitted to the arbiter.
    Embryo = 0,
    Ready = 1,
    Running = 2,
    Waiting = 3,
    Retired = 4,
}

#[derive(Clone, Copy, Debug)]
pub struct Actor {
    pub id: u32,
    pub label: &'static str,
    pub class: Class,
    pub state: ActorState,
    pub domain: u32,
    pub root: Handle,
    pub vow: Vow,
    /// Virtual runtime: the arbiter's accounting unit.
    pub vruntime: u64,
    pub parent: Option<u32>,
}

impl Actor {
    pub const fn new(id: u32, label: &'static str, class: Class, domain: u32) -> Self {
        Self {
            id,
            label,
            class,
            state: ActorState::Embryo,
            domain,
            root: Handle::new(id, Grant::ALL),
            vow: Vow::UNSET,
            vruntime: 0,
            parent: None,
        }
    }

    pub const fn map(&self) -> ClassMap {
        ClassMap::of(self.class)
    }

    /// A child inherits class, vow and domain.  Its root handle is derived,
    /// never invented: no amplification at spawn.
    pub fn spawn(&self, id: u32, label: &'static str) -> Option<Self> {
        let root = self.root.transfer(id, Grant::READ | Grant::WAIT)?;
        Some(Self {
            id,
            label,
            class: self.class.inherited(),
            state: ActorState::Embryo,
            domain: self.domain,
            root,
            vow: self.vow.inherited(),
            vruntime: 0,
            parent: Some(self.id),
        })
    }

    /// Declare a narrower class.  Escalation is refused.
    pub fn narrow_class(&mut self, target: Class) -> bool {
        if self.class.may_narrow_to(target) {
            self.class = target;
            true
        } else {
            false
        }
    }

    /// Declare an intent.  One-way.
    pub fn vow(&mut self, next: Vow) -> bool {
        match self.vow.narrow(next) {
            Some(v) => {
                self.vow = v;
                true
            }
            None => false,
        }
    }

    pub fn attenuate(&mut self, rights: u64) {
        self.root.grant = self.root.grant.attenuate(rights);
    }

    pub fn retire(&mut self) {
        self.state = ActorState::Retired;
        self.root = self.root.closed();
    }

    /// Charge virtual runtime for a slice, inversely proportional to weight.
    /// An interactive actor accumulates vruntime four times slower than a
    /// background one, so it wins the next pick — the class contract made
    /// concrete in the scheduler itself.
    pub fn charge(&mut self, slice: u64) {
        let weight = self.map().weight as u64;
        self.vruntime += (slice * 1024) / weight;
    }
}
