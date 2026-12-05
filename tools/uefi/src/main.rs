#![no_std]
#![no_main]

use core::panic::PanicInfo;

/// UEFI x86_64 System Table — ConOut at 0x40.
#[repr(C)]
struct SystemTable {
    _pad: [u8; 0x40],
    con_out: *mut SimpleTextOutput,
}

#[repr(C)]
struct SimpleTextOutput {
    _pad: [u8; 24],
    output_string: Option<unsafe extern "efiapi" fn(*mut SimpleTextOutput, *const u16) -> usize>,
}

const MSG: &[u16] = &[
    'M' as u16, 'a' as u16, 'l' as u16, 'u' as u16, 's' as u16, ' ' as u16,
    'U' as u16, 'E' as u16, 'F' as u16, 'I' as u16, ' ' as u16, 's' as u16,
    't' as u16, 'a' as u16, 'g' as u16, 'e' as u16, '\n' as u16, 0,
];

// The pre-linked flat kernel image, emitted by make_iso.py.  Its bytes are
// already laid out at their final virtual addresses (base 0x200000).
static KERNEL: &[u8] = include_bytes!("kernel.flat");

const KERNEL_BASE: usize = 0x200000;
const LONG_MODE_ENTRY: usize = 0x200084; // from nm: long_mode_entry
const PML4: *mut u64 = 0x225000 as *mut u64;
const PDPT: *mut u64 = 0x226000 as *mut u64;

#[no_mangle]
pub extern "efiapi" fn efi_main(_image: usize, system_table: *mut SystemTable) -> usize {
    let st = unsafe { &mut *system_table };
    if !st.con_out.is_null() {
        if let Some(f) = unsafe { (*st.con_out).output_string } {
            unsafe { f(st.con_out, MSG.as_ptr()) };
        }
    }

    unsafe {
        // 1. Copy the flat kernel to its link address.  UEFI apps load low,
        //    so 0x200000 is free and identity-mapped by firmware page tables.
        core::ptr::copy_nonoverlapping(
            KERNEL.as_ptr(), KERNEL_BASE as *mut u8, KERNEL.len());

        // 2. Build Malus's own page tables (same layout as the 32-bit stub).
        //    PML4[0] -> PDPT, PDPT[0] -> 0..1GiB huge, PDPT[3] -> APIC MMIO.
        *PML4 = (PDPT as u64) | 7;
        *PDPT = 0x83;
        *PDPT.add(3) = 0xC000_0083;

        // 3. PAE + our CR3.  The new tables identity-map 0..1GiB, which
        //    covers this EFI app, the copied kernel, and its boot stack.
        core::arch::asm!(
            "mov rax, cr4",
            "or rax, 0x20",
            "mov cr4, rax",
            "mov rax, {pml4}",
            "mov cr3, rax",
            pml4 = in(reg) PML4 as u64,
            options(nostack, preserves_flags),
        );

        // 4. EFER: LME (already set by UEFI) + SCE for syscall/sysret.
        core::arch::asm!(
            "mov rcx, 0xC0000080",
            "rdmsr",
            "or eax, 0x101",
            "wrmsr",
            options(nostack, preserves_flags),
        );

        // 5. Hand off.  long_mode_entry sets segments, stack, and calls
        //    rust_main.  We never return.  Interrupts stay off from here.
        core::arch::asm!(
            "cli",
            "jmp {entry}",
            entry = in(reg) LONG_MODE_ENTRY,
            options(noreturn),
        );
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop { unsafe { core::arch::asm!("hlt") }; }
}
