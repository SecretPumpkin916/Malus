// SPDX-License-Identifier: GPL-3.0-only
//! Host harness: pull the pure modules into one crate root so `crate::elf_core`
//! resolves exactly as it does inside the kernel.

#[path = "../src/elf_core.rs"]
mod elf_core;
#[path = "../src/elf_map.rs"]
mod elf_map;
