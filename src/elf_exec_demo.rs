// SPDX-License-Identifier: GPL-3.0-only
//! # Multi-segment ELF exec demo
//!
//! Loads a real two-PT_LOAD ELF with a bss tail through `elf_exec`, verifies
//! the pages from kernel mode, then enters ring 3 at the ELF's own entry.
//! The program reads its data segment, fills bss and writes the magic to
//! stdout — impossible with the old flat single-page loader.

use crate::io;
use crate::{elf_exec, spaces, user};

static MULTISEG_ELF: &[u8] = include_bytes!("../programs/multiseg.elf");

const DATA_VADDR: u64 = 0x4000_2000;
const BSS_VADDR: u64 = 0x4000_2100;

pub fn run() -> ! {
    io::raw_str("[exec] multi-segment ELF: ");
    io::raw_u64(MULTISEG_ELF.len() as u64);
    io::raw_str(" bytes\n");

    unsafe {
        if !spaces::build_all() {
            io::raw_str("[exec] space build FAILED\n");
            halt();
        }
        // Install the ELF into space0, which is not active yet.
        let space = core::ptr::addr_of_mut!(spaces::SPACES[0]);
        let loaded = match elf_exec::load_into_space(&mut *space, MULTISEG_ELF, 8) {
            Ok(l) => l,
            Err(e) => {
                io::raw_str("[exec] load FAILED code=");
                io::raw_u64(e.code());
                io::raw_byte(b'\n');
                halt();
            }
        };
        elf_exec::report(loaded);

        // Load the address space the ELF was installed into BEFORE reading:
        // under the boot CR3, 0x4000_2000 is the identity huge page, not the
        // frame we just installed in space0's page table.
        spaces::switch(0);

        // Verify from kernel mode that both segments landed at their OWN
        // virtual addresses with the right content (before ring 3 runs).
        let magic = core::ptr::read_volatile(DATA_VADDR as *const u64);
        let bss = core::ptr::read_volatile(BSS_VADDR as *const u64);
        io::raw_str("[exec] data@0x40002000=");
        io::raw_u64(magic);
        io::raw_str(" bss@0x40002100=");
        io::raw_u64(bss);
        io::raw_byte(b'\n');
        let data_ok = magic == u64::from_le_bytes(*b"MULTISEG");
        let bss_ok = bss == 0;
        io::raw_str("[exec] segments_ok=");
        io::raw_u64((data_ok && bss_ok && loaded.pages == 2) as u64);
        io::raw_byte(b'\n');

        crate::idt::init();
        user::init_syscall();
        io::raw_str("[exec] entering ring 3 at ELF entry\n");
        user::enter_user_at(loaded.entry)
    }
}

fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("hlt", options(nostack)) };
    }
}
