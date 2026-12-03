// SPDX-License-Identifier: MIT
//! Malus boot path.
//!
//! A PVH entry note plus a 32 -> 64 bit handoff, written as `global_asm!`
//! so the whole kernel stays Rust: there is no foreign runtime, no external
//! object file and no bootloader crate.  The firmware drops us in protected
//! mode at 2 MiB; we install a 1 GiB identity map, flip EFER.LME and
//! CR0.PG, then far-jump into long mode.  The switch is ours end to end.

core::arch::global_asm!(
    r#"

    /* ---- PVH entry note ----
     * The entry note tells the firmware where to hand off an ELF64 payload.
     * We arrive in 32-bit protected mode at `_start` with paging off; the
     * stub below owns the entire switch to long mode. */
    .section .note.malus.pvh, "a", @note
    .align 4
    .long 4                                /* name size: "Xen\0" */
    .long 4                                /* desc size: 32-bit entry */
    .long 18                               /* XEN_ELFNOTE_PHYS32_ENTRY */
    .asciz "Xen"
    .long _start

    /* ---- 32-bit protected-mode entry ---- */
    .section .boot, "ax"
    .code32
    .global _start
_start:
    movl $boot_stack_top, %esp
    movl %eax, %edi            /* keep the boot magic for rust_main (rdi) */
    movl %ebx, %esi            /* keep the info pointer for rust_main (rsi) */

    /* PML4[0] -> PDPT, PDPT[0] -> 1 GiB identity page (PS = bit 7) */
    movl $pml4, %eax
    movl $pdpt, %ecx
    orl  $3, %ecx              /* present | writable */
    movl %ecx, (%eax)
    movl $pdpt, %eax
    movl $0x83, (%eax)         /* present | writable | 1 GiB page */
    movl $0, 4(%eax)

    /* PAE on */
    movl %cr4, %eax
    orl  $0x20, %eax
    movl %eax, %cr4

    /* load the identity map */
    movl $pml4, %eax
    movl %eax, %cr3

    /* EFER.LME */
    movl $0xC0000080, %ecx
    rdmsr
    orl  $0x100, %eax
    wrmsr

    /* paging on -> IA-32e compatibility mode */
    movl %cr0, %eax
    orl  $0x80000000, %eax
    movl %eax, %cr0

    lgdt gdt_ptr
    ljmp $0x08, $long_mode_entry

    /* ---- 64-bit long-mode entry ---- */
    .code64
long_mode_entry:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movq $boot_stack_top, %rsp
    xorq %rbp, %rbp
    call rust_main
    cli
1:  hlt
    jmp 1b

    /* ---- 64-bit GDT ---- */
    .section .rodata, "a"
    .align 16
gdt:
    .quad 0x0000000000000000
    .quad 0x00AF9A000000FFFF   /* 0x08: 64-bit code */
    .quad 0x00AF92000000FFFF   /* 0x10: 64-bit data */
gdt_ptr:
    .short gdt_end - gdt - 1
    .long  gdt                 /* 32-bit base is enough: image lives at 2 MiB */
gdt_end:

    /* ---- early page tables and stack ---- */
    .section .bss, "aw", @nobits
    .align 4096
pml4:
    .skip 4096
pdpt:
    .skip 4096
boot_stack:
    .skip 16384
boot_stack_top:
"#,
    options(att_syntax),
);
