// SPDX-License-Identifier: GPL-3.0-only
//! # Real C program exec demo
//!
//! Loads an ELF produced by clang + tools/boot/link_elf.py into ring 3 and
//! runs it.  The image is a genuine C program (`programs/c/hello.c`), not a
//! hand-assembled byte array: it was compiled by a C compiler, linked by our
//! Python linker, and talks to MALUS through the documented syscall ABI.

use crate::io;
use crate::{elf_exec, spaces, user};

// The libc demo is a two-object image with writable .data/.bss; the plain
// c_demo keeps the single-object hello program.  Both travel the same exec
// path — only the ELF bytes differ.
#[cfg(feature = "libc_demo")]
static C_ELF: &[u8] = include_bytes!("../programs/libc_demo.elf");
#[cfg(not(feature = "libc_demo"))]
static C_ELF: &[u8] = include_bytes!("../programs/hello.elf");

#[cfg(feature = "libc_demo")]
const LABEL: &str = "[c] libc demo ELF: ";
#[cfg(not(feature = "libc_demo"))]
const LABEL: &str = "[c] clang-built ELF: ";

pub fn run() -> ! {
    io::raw_str(LABEL);
    io::raw_u64(C_ELF.len() as u64);
    io::raw_str(" bytes\n");

    unsafe {
        if !spaces::build_all() {
            io::raw_str("[c] space build FAILED\n");
            halt();
        }
        let space = core::ptr::addr_of_mut!(spaces::SPACES[0]);
        let loaded = match elf_exec::load_into_space(&mut *space, C_ELF, 8) {
            Ok(l) => l,
            Err(e) => {
                io::raw_str("[c] load FAILED code=");
                io::raw_u64(e.code());
                io::raw_byte(b'\n');
                halt();
            }
        };
        elf_exec::report(loaded);
        spaces::switch(0);
        crate::idt::init();
        user::init_syscall();
        // spaces::build_all() maps the user stack frame at USER_VBASE+PAGE.
        // The legacy enter_user_at() stack pointer targets a different page,
        // so use the one that is actually mapped (top of the stack frame).
        let stack_top = spaces::USER_VBASE + 2 * 4096 - 8;
        io::raw_str("[c] entering ring 3 (C program owns the console now)\n");
        user::enter_user_at_with_stack(loaded.entry, stack_top)
    }
}

fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}
