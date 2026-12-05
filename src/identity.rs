// SPDX-License-Identifier: GPL-3.0-only
//! # Identity — what this kernel is
//!
//! One name, one version, one line of ancestry.  Malus is not a branch of
//! anything: it has its own boot path, its own ABI, its own vocabulary and
//! its own version line.  The codename sequence follows cultivars.

pub const SYSNAME: &str = "Malus";
pub const VERSION: &str = "0.1.0";
pub const CODENAME: &str = "Fuji";
pub const TRIPLE: &str = "x86_64-malus";
pub const MOTTO: &str = "monolithic shape, microkernel discipline";
pub const VERSION_CODE: u64 = 0x0001_0000;

/// Cultivars, in release order.  A version line, not a fork of someone
/// else's version line.
pub const CULTIVARS: [&str; 4] = ["Fuji", "Granny Smith", "Honeycrisp", "Pippin"];

pub fn banner_line() -> &'static str {
    "Malus 0.1.0 \"Fuji\"  (x86_64-malus)"
}
