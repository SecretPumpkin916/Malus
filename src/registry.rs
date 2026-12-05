// SPDX-License-Identifier: GPL-3.0-only
//! # Registry — the live device graph
//!
//! Devices are objects with state, not passive records.  The registry keeps
//! three simultaneous views of the same set: the functional plane (who
//! provides what), the physical plane (what is attached to what), and the
//! power plane (who must wake before whom).  A query can ask any plane
//! without the others being rebuilt.

use crate::contract::{Class, Device, PowerState};

pub const MAX_DEVICES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Plane {
    Functional = 0,
    Physical = 1,
    Power = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub device: Device,
    pub parent: Option<u32>,
    pub plane: Plane,
}

pub struct Registry {
    nodes: [Option<Node>; MAX_DEVICES],
    count: usize,
    pub transitions: u32,
    pub refusals: u32,
}

impl Registry {
    pub const fn new() -> Self {
        Self { nodes: [None; MAX_DEVICES], count: 0, transitions: 0, refusals: 0 }
    }

    pub fn attach(&mut self, device: Device, parent: Option<u32>, plane: Plane) -> bool {
        if self.count == MAX_DEVICES || self.find(device.id).is_some() {
            return false;
        }
        if let Some(p) = parent {
            if self.find(p).is_none() {
                return false;
            }
        }
        self.nodes[self.count] = Some(Node { device, parent, plane });
        self.count += 1;
        true
    }

    pub fn find(&self, id: u32) -> Option<usize> {
        self.nodes[..self.count].iter().position(|n| n.as_ref().map(|x| x.device.id) == Some(id))
    }

    pub fn get(&self, id: u32) -> Option<&Node> {
        self.find(id).and_then(|i| self.nodes[i].as_ref())
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Node> {
        match self.find(id) {
            Some(i) => self.nodes[i].as_mut(),
            None => None,
        }
    }

    /// Wake a device and every ancestor on the power plane, in order.  This
    /// is the single suspend/resume path: there is no separate runtime-power
    /// mechanism that could disagree with the machine-wide one.
    pub fn wake(&mut self, id: u32) -> bool {
        let (chain, len) = self.power_chain(id);
        if len == 0 {
            return false;
        }
        for did in chain[..len].iter().copied() {
            let before = self.get(did).map(|n| n.device.transitions).unwrap_or(0);
            if let Some(node) = self.get_mut(did) {
                if !node.device.resume() {
                    self.refusals += 1;
                    return false;
                }
            }
            let after = self.get(did).map(|n| n.device.transitions).unwrap_or(0);
            self.transitions += after.saturating_sub(before);
        }
        true
    }

    /// Suspend leaves: children first, ancestors last.
    pub fn sleep(&mut self, id: u32) -> bool {
        let (chain, len) = self.power_chain(id);
        if len == 0 {
            return false;
        }
        for did in chain[..len].iter().rev().copied() {
            let before = self.get(did).map(|n| n.device.transitions).unwrap_or(0);
            if let Some(node) = self.get_mut(did) {
                if !node.device.suspend() {
                    self.refusals += 1;
                    return false;
                }
            }
            let after = self.get(did).map(|n| n.device.transitions).unwrap_or(0);
            self.transitions += after.saturating_sub(before);
        }
        true
    }

    /// Root -> leaf ordering (the wake order).  Returns the array and how
    /// many entries are valid; the caller must slice it.
    fn power_chain(&self, id: u32) -> ([u32; MAX_DEVICES], usize) {
        let mut leaf_first = [0u32; MAX_DEVICES];
        let mut n = 0usize;
        let mut cur = Some(id);
        while let Some(cid) = cur {
            if n >= MAX_DEVICES {
                break;
            }
            leaf_first[n] = cid;
            n += 1;
            cur = self.get(cid).and_then(|node| node.parent);
        }
        let mut out = [0u32; MAX_DEVICES];
        for i in 0..n {
            out[i] = leaf_first[n - 1 - i];
        }
        (out, n)
    }

    pub fn count_in_plane(&self, plane: Plane, state: PowerState) -> usize {
        self.nodes[..self.count]
            .iter()
            .filter(|n| n.as_ref().map(|x| x.plane == plane && x.device.state == state).unwrap_or(false))
            .count()
    }

    pub const fn len(&self) -> usize {
        self.count
    }

    pub fn all(&self) -> &[Option<Node>; MAX_DEVICES] {
        &self.nodes
    }

    pub fn set_class(&mut self, id: u32, class: Class) -> bool {
        match self.get_mut(id) {
            Some(n) => {
                n.device = n.device.with_class(class);
                true
            }
            None => false,
        }
    }
}
