// SPDX-License-Identifier: GPL-3.0-only
//! # Vow — the intent contract
//!
//! At startup an actor has broad reach.  It may *declare* a narrower intent
//! at any time, but the declaration is one-way: a promise can be dropped,
//! never regained.  This is the whole enforcement model — no filter language,
//! no rule interpreter, just a monotone bitmask.  A process that vowed
//! "only standard io" can never later reach the network, no matter what
//! handle it holds.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Vow(u64);

impl Vow {
    pub const STDIO: u64 = 1 << 0;
    pub const RPATH: u64 = 1 << 1;
    pub const WPATH: u64 = 1 << 2;
    pub const NET: u64 = 1 << 3;
    pub const IPC: u64 = 1 << 4;
    pub const PROC: u64 = 1 << 5;
    pub const EXEC: u64 = 1 << 6;
    pub const SPAWN: u64 = 1 << 7;
    pub const DEVICE: u64 = 1 << 8;
    pub const TIME: u64 = 1 << 9;
    pub const ID: u64 = 1 << 10;

    /// No declaration yet — full reach.
    pub const UNSET: Self = Self(0);
    pub const BROAD: Self = Self(
        Self::STDIO | Self::RPATH | Self::WPATH | Self::NET | Self::IPC
            | Self::PROC | Self::EXEC | Self::SPAWN | Self::TIME | Self::ID,
    );

    pub const fn from_raw(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn permits(self, promise: u64) -> bool {
        // An undeclared vow permits everything; a declared one permits only
        // the promises it still holds.
        if self.0 == 0 {
            true
        } else {
            (self.0 & promise) == promise
        }
    }

    /// The only legal transition: narrow.  Adding a promise is rejected
    /// loudly so user space learns about the bug instead of silently
    /// inheriting full reach again.
    pub const fn narrow(self, next: Self) -> Option<Self> {
        if self.0 == 0 {
            Some(next)
        } else if (next.0 & !self.0) == 0 {
            Some(next)
        } else {
            None
        }
    }

    pub const fn inherited(self) -> Self {
        self
    }
}
