// SPDX-License-Identifier: GPL-3.0-only
//! # Arbiter — the scheduling core
//!
//! This is not an add-on policy module.  The arbiter *is* the scheduler: it
//! owns the run queue, decides who runs next, and accounts virtual runtime
//! using the weights derived from `Class`.  One declaration of intent drives
//! the actual pick, not a hint consulted afterwards.

use crate::actor::{Actor, ActorState};
use crate::contract::Class;

pub const MAX_ACTORS: usize = 32;
pub const SLICE: u64 = 1024;

pub struct Arbiter {
    actors: [Option<Actor>; MAX_ACTORS],
    count: usize,
    pub current: Option<u32>,
    pub ticks: u64,
    pub switches: u64,
    /// Refused escalation attempts — visible, not silently ignored.
    pub refused: u64,
}

impl Arbiter {
    pub const fn new() -> Self {
        Self {
            actors: [None; MAX_ACTORS],
            count: 0,
            current: None,
            ticks: 0,
            switches: 0,
            refused: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub fn admit(&mut self, mut actor: Actor) -> bool {
        if self.count == MAX_ACTORS || self.find(actor.id).is_some() {
            return false;
        }
        actor.state = ActorState::Ready;
        self.actors[self.count] = Some(actor);
        self.count += 1;
        true
    }

    pub fn find(&self, id: u32) -> Option<usize> {
        self.actors[..self.count].iter().position(|a| a.as_ref().map(|x| x.id) == Some(id))
    }

    pub fn get(&self, id: u32) -> Option<&Actor> {
        self.find(id).and_then(|i| self.actors[i].as_ref())
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Actor> {
        match self.find(id) {
            Some(i) => self.actors[i].as_mut(),
            None => None,
        }
    }

    /// Set an actor's class through the contract.  Escalation is rejected and
    /// counted — this is the P0 rule enforced at the point of decision.
    pub fn declare_class(&mut self, id: u32, class: Class) -> bool {
        match self.get_mut(id) {
            Some(a) => {
                let ok = a.narrow_class(class);
                if !ok {
                    self.refused += 1;
                }
                ok
            }
            None => false,
        }
    }

    /// Choose the runnable actor with the smallest virtual runtime, then
    /// charge it a slice.  Ties break by higher class, then by lower id.
    pub fn pick(&mut self) -> Option<u32> {
        let mut best: Option<(u64, u8, u32, usize)> = None;
        for i in 0..self.count {
            let Some(a) = &self.actors[i] else { continue };
            if a.state == ActorState::Retired || a.state == ActorState::Waiting {
                continue;
            }
            let key = (a.vruntime, a.class.raw(), a.id, i);
            let take = match best {
                None => true,
                Some(b) => {
                    a.vruntime < b.0
                        || (a.vruntime == b.0
                            && (a.class.raw() > b.1
                                || (a.class.raw() == b.1 && a.id < b.2)))
                }
            };
            if take {
                best = Some(key);
            }
        }
        let (_, _, id, idx) = best?;
        if let Some(prev) = self.current {
            if prev != id {
                self.switches += 1;
            }
        }
        for i in 0..self.count {
            if let Some(a) = self.actors[i].as_mut() {
                a.state = if a.id == id { ActorState::Running } else if a.state == ActorState::Running { ActorState::Ready } else { a.state };
            }
        }
        if let Some(a) = self.actors[idx].as_mut() {
            a.charge(SLICE);
        }
        self.current = Some(id);
        self.ticks += 1;
        Some(id)
    }

    /// Run `n` slices and return the sequence of chosen ids.  Used by the
    /// boot self-check so the schedule is observable through the serial port.
    pub fn run_slices(&mut self, n: usize, out: &mut [u32]) -> usize {
        let mut written = 0;
        for _ in 0..n {
            match self.pick() {
                Some(id) if written < out.len() => {
                    out[written] = id;
                    written += 1;
                }
                Some(_) => break,
                None => break,
            }
        }
        written
    }

    pub fn snapshot(&self) -> &[Option<Actor>; MAX_ACTORS] {
        &self.actors
    }

    pub fn snapshot_mut(&mut self) -> &mut [Option<Actor>; MAX_ACTORS] {
        &mut self.actors
    }
}
