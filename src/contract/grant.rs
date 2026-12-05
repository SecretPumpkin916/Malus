// SPDX-License-Identifier: GPL-3.0-only
//! # Grant — the handle contract
//!
//! A `Handle` is an authority, not a name.  Possession is the whole proof:
//! there is no global table to consult and no identity check behind it.
//! Passing a handle is authorising; withdrawing it is revoking.  The one
//! invariant a kernel must never break is *no amplification* — nobody can
//! grant a right they do not hold.  That invariant lives in the type.

/// Rights carried by a handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Grant(u64);

impl Grant {
    pub const READ: u64 = 1 << 0;
    pub const WRITE: u64 = 1 << 1;
    pub const CONTROL: u64 = 1 << 2;
    pub const MAP: u64 = 1 << 3;
    pub const WAIT: u64 = 1 << 4;
    pub const DEVICE: u64 = 1 << 5;
    pub const SPAWN: u64 = 1 << 6;
    pub const POWER: u64 = 1 << 7;

    pub const FULL: u64 = 0xff;
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(Self::FULL);

    pub const fn from_raw(bits: u64) -> Self {
        Self(bits & Self::FULL)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn has(self, right: u64) -> bool {
        (self.0 & right) == right
    }

    pub const fn holds(self, subset: u64) -> bool {
        (subset & !self.0) == 0
    }

    /// Derive a weaker handle.  Asking for a right you lack is rejected.
    pub const fn derive(self, rights: u64) -> Option<Self> {
        if self.holds(rights) {
            Some(Self(rights))
        } else {
            None
        }
    }

    /// Irreversibly drop rights.  There is no inverse operation.
    pub const fn attenuate(self, rights: u64) -> Self {
        Self(self.0 & !rights)
    }

    /// Closing a handle removes all authority.
    pub const fn withdraw(self) -> Self {
        Self(0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// A handle is a grant plus an opaque slot.  The slot carries no meaning
/// outside the owning table; the grant is what makes the slot usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub slot: u32,
    pub grant: Grant,
}

impl Handle {
    pub const fn new(slot: u32, grant: Grant) -> Self {
        Self { slot, grant }
    }

    pub const fn allows(self, right: u64) -> bool {
        self.grant.has(right)
    }

    /// Transfer a subset of this handle's authority to another slot.
    pub const fn transfer(self, target_slot: u32, rights: u64) -> Option<Self> {
        match self.grant.derive(rights) {
            Some(grant) => Some(Self::new(target_slot, grant)),
            None => None,
        }
    }

    pub const fn closed(self) -> Self {
        Self { grant: Grant::NONE, ..self }
    }
}
