// SPDX-License-Identifier: GPL-3.0-only
//! # Gate — the invocation ABI
//!
//! Malus has one gate.  An actor declares an `Invoke`, the gate validates it
//! against the contracts, and a `Reply` comes back.  There is no per-subsystem
//! control surface and no filter bytecode to interpret.  The opcode names
//! are Malus vocabulary end to end.

use crate::arbiter::Arbiter;
use crate::contract::{Class, Event, Grant, PowerState, Vow};
use crate::domain::DomainTree;
use crate::registry::Registry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Op {
    Identity = 0,
    DeclareClass = 1,
    ReadClass = 2,
    NarrowVow = 3,
    Attenuate = 4,
    AdmitActor = 5,
    RetireActor = 6,
    SpawnActor = 7,
    WakeDevice = 8,
    SleepDevice = 9,
    ReadDevice = 10,
    PostEvent = 11,
    TakeEvent = 12,
    DomainAllows = 13,
    RunSlices = 14,
    Trace = 15,
    /// Translate a foreign ABI call through `compat` before dispatching.
    ViaAbi = 16,
}

impl Op {
    pub const fn from_raw(v: u16) -> Option<Self> {
        match v {
            0 => Some(Self::Identity),
            1 => Some(Self::DeclareClass),
            2 => Some(Self::ReadClass),
            3 => Some(Self::NarrowVow),
            4 => Some(Self::Attenuate),
            5 => Some(Self::AdmitActor),
            6 => Some(Self::RetireActor),
            7 => Some(Self::SpawnActor),
            8 => Some(Self::WakeDevice),
            9 => Some(Self::SleepDevice),
            10 => Some(Self::ReadDevice),
            11 => Some(Self::PostEvent),
            12 => Some(Self::TakeEvent),
            13 => Some(Self::DomainAllows),
            14 => Some(Self::RunSlices),
            15 => Some(Self::Trace),
            16 => Some(Self::ViaAbi),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i16)]
pub enum Status {
    Ok = 0,
    BadOp = -1,
    BadArg = -2,
    Denied = -3,
    NotFound = -4,
    Full = -5,
    Empty = -6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invoke {
    pub op: Op,
    pub a: u64,
    pub b: u64,
    pub c: u64,
}

impl Invoke {
    pub const fn new(op: Op, a: u64, b: u64, c: u64) -> Self {
        Self { op, a, b, c }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: Status,
    pub value: u64,
}

impl Reply {
    pub const fn ok(value: u64) -> Self {
        Self { status: Status::Ok, value }
    }
    pub const fn err(status: Status) -> Self {
        Self { status, value: 0 }
    }
}

/// The kernel's single entry point for user-space requests.  Every branch
/// routes through a contract; no branch reaches into an actor's fields and
/// writes a priority directly.
pub fn dispatch(
    invoke: Invoke,
    arbiter: &mut Arbiter,
    domains: &DomainTree,
    registry: &mut Registry,
) -> Reply {
    match invoke.op {
        Op::Identity => Reply::ok(crate::identity::VERSION_CODE),

        Op::DeclareClass => {
            let Some(class) = Class::from_raw(invoke.b as u8) else {
                return Reply::err(Status::BadArg);
            };
            // The ceiling comes from the actor's own domain, never from a
            // caller-supplied id.  Otherwise a caller could name a permissive
            // domain and walk straight through the bound.
            let Some(domain) = arbiter.get(invoke.a as u32).map(|a| a.domain) else {
                return Reply::err(Status::NotFound);
            };
            if !domains.allows(domain, class) {
                return Reply::err(Status::Denied);
            }
            if arbiter.declare_class(invoke.a as u32, class) {
                Reply::ok(class.raw() as u64)
            } else {
                Reply::err(Status::Denied)
            }
        }

        Op::ReadClass => match arbiter.get(invoke.a as u32) {
            Some(a) => Reply::ok(a.class.raw() as u64),
            None => Reply::err(Status::NotFound),
        },

        Op::NarrowVow => match arbiter.get_mut(invoke.a as u32) {
            Some(a) => {
                if a.vow(Vow::from_raw(invoke.b)) {
                    Reply::ok(a.vow.raw())
                } else {
                    Reply::err(Status::Denied)
                }
            }
            None => Reply::err(Status::NotFound),
        },

        Op::Attenuate => match arbiter.get_mut(invoke.a as u32) {
            Some(a) => {
                a.attenuate(invoke.b);
                Reply::ok(a.root.grant.raw())
            }
            None => Reply::err(Status::NotFound),
        },

        Op::AdmitActor => {
            let Some(class) = Class::from_raw(invoke.b as u8) else {
                return Reply::err(Status::BadArg);
            };
            if !domains.allows(invoke.c as u32, class) {
                return Reply::err(Status::Denied);
            }
            let actor = crate::actor::Actor::new(invoke.a as u32, "gate", class, invoke.c as u32);
            if arbiter.admit(actor) {
                Reply::ok(invoke.a)
            } else {
                Reply::err(Status::Full)
            }
        }

        Op::RetireActor => match arbiter.get_mut(invoke.a as u32) {
            Some(a) => {
                a.retire();
                Reply::ok(1)
            }
            None => Reply::err(Status::NotFound),
        },

        Op::SpawnActor => {
            let child = arbiter
                .get(invoke.a as u32)
                .and_then(|parent| parent.spawn(invoke.b as u32, "child"));
            match child {
                Some(c) if arbiter.admit(c) => Reply::ok(c.id as u64),
                Some(_) => Reply::err(Status::Full),
                None => Reply::err(Status::Denied),
            }
        }

        Op::WakeDevice => {
            if registry.wake(invoke.a as u32) {
                Reply::ok(registry.transitions as u64)
            } else {
                Reply::err(Status::NotFound)
            }
        }

        Op::SleepDevice => {
            if registry.sleep(invoke.a as u32) {
                Reply::ok(registry.transitions as u64)
            } else {
                Reply::err(Status::NotFound)
            }
        }

        Op::ReadDevice => match registry.get(invoke.a as u32) {
            Some(n) => Reply::ok(n.device.state.raw() as u64),
            None => Reply::err(Status::NotFound),
        },

        Op::PostEvent => match Event::from_raw(invoke.b as u8) {
            Some(_) => Reply::ok(0),
            None => Reply::err(Status::BadArg),
        },

        Op::TakeEvent => Reply::err(Status::Empty),

        Op::DomainAllows => match (Class::from_raw(invoke.b as u8), domains.get(invoke.a as u32)) {
            (Some(class), Some(d)) => Reply::ok(
                if (class as u8) <= (d.bound.ceiling as u8) { 1 } else { 0 },
            ),
            (None, _) => Reply::err(Status::BadArg),
            (_, None) => Reply::err(Status::NotFound),
        },

        Op::RunSlices => {
            let mut seq = [0u32; 16];
            let n = arbiter.run_slices(invoke.a as usize, &mut seq);
            Reply::ok(n as u64)
        }

        Op::Trace => Reply::ok(arbiter.ticks),

        Op::ViaAbi => {
            let Some(abi) = crate::compat::Abi::from_raw(invoke.a as u8) else {
                return Reply::err(Status::BadArg);
            };
            let regs = crate::compat::Registers {
                rax: invoke.b,
                rdi: invoke.c,
                rsi: 0,
                rdx: 0,
                r10: 0,
                r8: 0,
                r9: 0,
            };
            match crate::compat::translate(abi, regs) {
                crate::compat::Translation::Call(inner) => {
                    dispatch(inner, arbiter, domains, registry)
                }
                crate::compat::Translation::Value(v) => Reply::ok(v),
                crate::compat::Translation::Unsupported => Reply::err(Status::BadOp),
            }
        }
    }
}

/// Keep the imports meaningful at the ABI boundary: these are the types the
/// gate is allowed to speak, and nothing outside them crosses it.
#[allow(dead_code)]
fn abi_surface(_g: Grant, _p: PowerState) {}
