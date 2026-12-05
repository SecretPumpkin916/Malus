// SPDX-License-Identifier: GPL-3.0-only
//! # Domain — the resource tree
//!
//! One tree for every resource ceiling: compute share, memory budget, device
//! access and the class ceiling.  A child domain cannot exceed the ceiling of
//! its parent, so the whole tree is a monotone bound rather than a set of
//! unrelated knobs.  Moving an actor between domains moves every bound at
//! once.

use crate::contract::Class;

pub const MAX_DOMAINS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bound {
    /// Share of the arbiter, in permille.
    pub compute: u16,
    /// Memory budget in pages.
    pub pages: u32,
    /// Highest class any actor in this domain may declare.
    pub ceiling: Class,
    /// Device ids reachable from this domain (bitmask).
    pub devices: u32,
}

impl Bound {
    pub const fn new(compute: u16, pages: u32, ceiling: Class, devices: u32) -> Self {
        Self { compute, pages, ceiling, devices }
    }

    /// A child bound is the pointwise minimum.  Escalation through nesting
    /// is impossible by construction.
    pub const fn narrowed_by(self, other: Self) -> Self {
        Self {
            compute: if self.compute < other.compute { self.compute } else { other.compute },
            pages: if self.pages < other.pages { self.pages } else { other.pages },
            ceiling: if (self.ceiling as u8) < (other.ceiling as u8) { self.ceiling } else { other.ceiling },
            devices: self.devices & other.devices,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Domain {
    pub id: u32,
    pub label: &'static str,
    pub parent: Option<u32>,
    pub bound: Bound,
}

impl Domain {
    pub const fn new(id: u32, label: &'static str, parent: Option<u32>, bound: Bound) -> Self {
        Self { id, label, parent, bound }
    }
}

pub struct DomainTree {
    nodes: [Option<Domain>; MAX_DOMAINS],
    count: usize,
}

impl DomainTree {
    pub const fn new() -> Self {
        Self { nodes: [None; MAX_DOMAINS], count: 0 }
    }

    /// Insert a domain.  The effective bound is the requested one narrowed
    /// by the parent's effective bound.
    pub fn insert(&mut self, domain: Domain) -> bool {
        if self.count == MAX_DOMAINS || self.find(domain.id).is_some() {
            return false;
        }
        let mut d = domain;
        if let Some(parent_id) = domain.parent {
            if let Some(p) = self.get(parent_id) {
                d.bound = p.bound.narrowed_by(domain.bound);
            } else {
                return false;
            }
        }
        self.nodes[self.count] = Some(d);
        self.count += 1;
        true
    }

    pub fn find(&self, id: u32) -> Option<usize> {
        self.nodes[..self.count].iter().position(|n| n.as_ref().map(|x| x.id) == Some(id))
    }

    pub fn get(&self, id: u32) -> Option<&Domain> {
        self.find(id).and_then(|i| self.nodes[i].as_ref())
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub fn all(&self) -> &[Option<Domain>; MAX_DOMAINS] {
        &self.nodes
    }

    pub fn allows(&self, domain: u32, class: Class) -> bool {
        match self.get(domain) {
            Some(d) => (class as u8) <= (d.bound.ceiling as u8),
            None => false,
        }
    }
}
