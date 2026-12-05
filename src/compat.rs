// SPDX-License-Identifier: GPL-3.0-only
//! # Compatibility layer
//!
//! Malus speaks one native ABI (`Gate`).  Other systems' userland expects
//! other calling conventions and other operation numbers.  This module
//! translates those conventions *into* the native gate — it never lets a
//! foreign operation bypass a contract.  The translation is a pure function
//! over an `Abi` plus the raw register image, so it is testable on the host.
//!
//! Two profiles live in the kernel:
//!   - `SysV`: the register-order ABI (rax = number, args in rdi/rsi/rdx/
//!     r10/r8/r9), used by a large family of Unix-like userlands.
//!   - `Mach`: the BSD-side numbering used by a different family, with a
//!     small Mach trap range layered above it.
//!
//! Both map onto the same `Op` set.  Nothing here grants extra authority:
//! a translated call still goes through `gate::dispatch`, which enforces
//! class ceilings, vow monotonicity and handle attenuation.

use crate::gate::{Invoke, Op};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abi {
    /// Native Malus gate — no translation.
    Native = 0,
    /// Register-order syscall family.
    SysV = 1,
    /// BSD-side numbering with a Mach trap range.
    Mach = 2,
}

impl Abi {
    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Native),
            1 => Some(Self::SysV),
            2 => Some(Self::Mach),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::SysV => "sysv",
            Self::Mach => "mach",
        }
    }
}

/// Raw register image a foreign caller hands us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
}

/// A translation result: either a native invocation, an immediate reply
/// value, or an unsupported operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Translation {
    /// Map to this native gate call.
    Call(Invoke),
    /// Answer directly with a value (no side effects).
    Value(u64),
    /// Not implemented by this profile.
    Unsupported,
}

/// Translate one foreign call into the native gate.
///
/// This is a total function: an unknown number can never fall through to a
/// native operation by accident.  Every table entry is explicit.
pub fn translate(abi: Abi, regs: Registers) -> Translation {
    match abi {
        Abi::Native => Translation::Unsupported,
        Abi::SysV => translate_sysv(regs),
        Abi::Mach => translate_mach(regs),
    }
}

/// Register-order family.  The numbers below are the stable low-range
/// operations every implementation of that family shares.
fn translate_sysv(r: Registers) -> Translation {
    let op = match r.rax {
        0 => Op::ReadClass,       // read -> report the actor's class
        1 => Op::Trace,           // write -> trace hook (serial sink)
        2 => Op::SpawnActor,      // open -> derive a new handle
        3 => Op::RetireActor,     // close -> withdraw the handle
        39 => Op::Identity,       // getpid -> kernel identity
        57 => Op::SpawnActor,     // fork -> inherit via the contract
        60 => Op::RetireActor,    // exit -> retire
        157 => Op::DeclareClass,  // prctl -> route to the class contract
        _ => return Translation::Unsupported,
    };
    Translation::Call(Invoke::new(op, r.rdi, r.rsi, r.rdx))
}

/// BSD-side family plus its Mach trap range (numbers >= 0x1000_0000).
fn translate_mach(r: Registers) -> Translation {
    if r.rax >= 0x1000_0000 {
        // Mach traps: use the low bits as a class/vow selector.
        let trap = (r.rax & 0xFF) as u8;
        return match trap {
            0 => Translation::Call(Invoke::new(Op::Identity, 0, 0, 0)),
            1 => Translation::Call(Invoke::new(Op::ReadClass, r.rdi, 0, 0)),
            2 => Translation::Call(Invoke::new(Op::DeclareClass, r.rdi, r.rsi, 0)),
            3 => Translation::Call(Invoke::new(Op::NarrowVow, r.rdi, r.rsi, 0)),
            _ => Translation::Unsupported,
        };
    }
    let op = match r.rax {
        1 => Op::SpawnActor,      // fork
        4 => Op::Trace,           // write
        20 => Op::RetireActor,    // getpid is identity on our side
        23 => Op::DeclareClass,   // setpriority -> class contract
        43 => Op::Identity,       // uname -> identity
        _ => return Translation::Unsupported,
    };
    Translation::Call(Invoke::new(op, r.rdi, r.rsi, r.rdx))
}

/// Direct reply values for the two simple identity-style calls, kept as a
/// separate function so the gate never needs to know about ABI numbering.
pub fn identity_reply(abi: Abi, number: u64) -> Option<u64> {
    match (abi, number) {
        (Abi::SysV, 39) => Some(1),   // stable "kernel task" id
        (Abi::Mach, 20) => Some(1),
        (Abi::Mach, 43) => Some(crate::identity::VERSION_CODE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_numbers_are_never_mapped() {
        let r = Registers { rax: 9999, rdi: 0, rsi: 0, rdx: 0, r10: 0, r8: 0, r9: 0 };
        assert_eq!(translate(Abi::SysV, r), Translation::Unsupported);
        assert_eq!(translate(Abi::Mach, r), Translation::Unsupported);
        assert_eq!(translate(Abi::Native, r), Translation::Unsupported);
    }

    #[test]
    fn sysv_maps_registers_in_order() {
        let r = Registers { rax: 157, rdi: 7, rsi: 2, rdx: 3, r10: 0, r8: 0, r9: 0 };
        assert_eq!(
            translate(Abi::SysV, r),
            Translation::Call(Invoke::new(Op::DeclareClass, 7, 2, 3))
        );
    }

    #[test]
    fn mach_trap_range_is_explicit() {
        let r = Registers { rax: 0x1000_0002, rdi: 9, rsi: 1, rdx: 0, r10: 0, r8: 0, r9: 0 };
        assert_eq!(
            translate(Abi::Mach, r),
            Translation::Call(Invoke::new(Op::DeclareClass, 9, 1, 0))
        );
        let bad = Registers { rax: 0x1000_00FF, ..r };
        assert_eq!(translate(Abi::Mach, bad), Translation::Unsupported);
    }

    #[test]
    fn identity_replies_are_profile_specific() {
        assert_eq!(identity_reply(Abi::SysV, 39), Some(1));
        assert_eq!(identity_reply(Abi::Mach, 39), None);
        assert_eq!(identity_reply(Abi::Mach, 43), Some(crate::identity::VERSION_CODE));
    }
}
