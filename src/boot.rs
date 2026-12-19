// SPDX-License-Identifier: GPL-3.0-only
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
    .code32
    .global _start
_start:
    movl $boot_stack_top, %esp
    movl %eax, %edi            /* keep the boot magic for rust_main (rdi) */
    movl %ebx, %esi            /* keep the info pointer for rust_main (rsi) */

    /* PML4[0] -> PDPT.  Two 1 GiB identity pages:
     *   PDPT[0] -> 0x0000_0000  (kernel image, stacks, VGA)
     *   PDPT[3] -> 0xC000_0000  (Local APIC MMIO at 0xFEE0_0000) */
    movl $pml4, %eax
    movl $pdpt, %ecx
    orl  $7, %ecx              /* present | writable | user (page-level U/S
                                * still guards each PDPT entry: the kernel
                                * huge page stays supervisor-only) */
    movl %ecx, (%eax)
    movl $pdpt, %eax
    movl $0x83, (%eax)         /* present | writable | 1 GiB page */
    movl $0, 4(%eax)
    movl $0xC0000083, 24(%eax) /* PDPT[3]: 3 GiB base | 1 GiB page */
    movl $0, 28(%eax)

    /* PAE + SSE support for user mode.
     * OSFXSR (bit 9) enables XSAVE/FXSAVE and lets SSE instructions run in
     * ring 3; OSXMMEXCPT (bit 10) lets SIMD exceptions reach the IDT.
     * clang -O2 lowers even a 32-byte memset to movdqu/punpcklbw/pshufd,
     * so without these bits the first user-mode SSE op raises #UD and the
     * task dies silently (no #PF, no serial output). */
    movl %cr4, %eax
    orl  $0x620, %eax          /* PAE(0x20) | OSFXSR(0x200) | OSXMMEXCPT(0x400) */
    movl %eax, %cr4

    /* load the identity map */
    movl $pml4, %eax
    movl %eax, %cr3

    /* EFER: LME (long mode) + SCE (syscall/sysret enabled) */
    movl $0xC0000080, %ecx
    rdmsr
    orl  $0x101, %eax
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

    /* ---- 64-bit GDT ----
     * 0x00 null
     * 0x08 kernel code (DPL 0)
     * 0x10 kernel data (DPL 0)
     * 0x18 user data   (DPL 3)       -> selector 0x1b
     * 0x20 user code   (DPL 3, L=1)  -> selector 0x23
     *
     * Order is forced by SYSRETQ: in 64-bit mode it loads CS from
     * STAR[63:48]+16 and SS from STAR[63:48]+8.  With STAR[63:48]=0x13
     * (user-DS selector 0x1b minus 8, so AMD keeps SS RPL=3) that means
     * CS=0x23 and SS=0x1b -- user CODE must be at index 4, DATA at 3.
     * The DPL 3 descriptors make the hardware boundary real: a ring-3
     * instruction cannot read kernel memory or issue privileged ops. */
    .section .data, "aw"
    .align 16
    .global gdt
gdt:
    .quad 0x0000000000000000
    .quad 0x00AF9A000000FFFF   /* 0x08: kernel code */
    .quad 0x00AF92000000FFFF   /* 0x10: kernel data */
    .quad 0x00AFF2000000FFFF   /* 0x18: user data, DPL 3 */
    .quad 0x00AFFA000000FFFF   /* 0x20: user code, DPL 3, L=1 */
    .quad 0                    /* 0x28: spare */
    .quad 0                    /* 0x30: TSS low half (filled at runtime) */
    .quad 0                    /* 0x38: TSS high half */
    .global gdt_ptr
gdt_ptr:
    .short gdt_end - gdt - 1
    .long  gdt                 /* 32-bit base is enough: image lives at 2 MiB */
gdt_end:

    /* ---- early page tables and stack ---- */
    .section .bss, "aw", @nobits
    .align 4096
    .global boot_pml4
boot_pml4:
pml4:
    .skip 4096
    .global boot_pdpt
boot_pdpt:
pdpt:
    .skip 4096
    /* User page tables: PDPT[1] -> user_pd -> user_pt -> five 4 KiB pages.
     * Pages 0..3 hold the shell (code + line buffer + scratch); page 4 is
     * the ring-3 stack.  A 4 KiB code page was not enough for a shell. */
    .align 4096
    .global user_pd
user_pd:
    .skip 4096
    .align 4096
    .global user_pt
user_pt:
    .skip 4096
    .align 4096
    .global user_page
user_page:
    .skip 20480
boot_stack:
    .skip 16384
    .global boot_stack_top
boot_stack_top:

    /* ---- TSS and the ring-0 stack used by interrupts from ring 3 ---- */
    .align 16
    .global kernel_tss
kernel_tss:
    .skip 104
    .align 4096
    .global ring0_stack
ring0_stack:
    .skip 16384
    .global ring0_stack_top
ring0_stack_top:
"#,
    options(att_syntax),
);
