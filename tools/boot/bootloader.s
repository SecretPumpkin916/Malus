/* Malus El Torito stage-1 — flat 512-byte binary.
 *
 * BIOS loads this sector at 0x0000:0x7C00 with DL = boot drive.  The ISO's
 * 1.44m floppy image holds, from LBA 1, a pre-linked flat kernel image whose
 * bytes already sit at their final virtual addresses (built by make_iso.py).
 * This loader therefore has no ELF parser: it reads 64 tracks via CHS into
 * low memory, enters unreal mode for 32-bit addressing, copies 576 KiB to
 * 0x0000:0x200000 in one rep movsl, and near-jumps to the fixed entry. */

.code16
.section .text
.global _start
_start:
    cli
    xorw    %ax, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %ss
    movw    $0x7C00, %sp
    movb    %dl, boot_drive

    movw    $0x2401, %ax
    int     $0x15                     /* A20 */

    /* CHS read: 64 tracks x 18 sectors = 1152 sectors = 576 KiB -> 0x7E00.
     * 1.44m geometry: 36 sectors per cylinder, 18 per head, 2 heads. */
    xorw    %ax, %ax
    movw    %ax, %es
    movl    $1, read_lba
    movw    $64, read_tracks
read_loop:
    movl    read_lba, %eax
    xorl    %edx, %edx
    movl    $36, %ecx
    divl    %ecx
    movb    %al, read_cyl
    movl    %edx, %eax
    xorl    %edx, %edx
    movl    $18, %ecx
    divl    %ecx
    movb    %al, read_head
    incb    %dl
    movb    %dl, read_sec
    movb    $0x02, %ah
    movb    $18, %al
    movb    read_cyl, %ch
    movb    read_sec, %cl
    movb    read_head, %dh
    movb    boot_drive, %dl
    movw    $0x7E00, %bx
    int     $0x13
    jc      halt
    movw    %es, %ax
    addw    $0x240, %ax
    movw    %ax, %es
    addl    $18, read_lba
    decw    read_tracks
    jnz     read_loop

    /* Unreal mode: flat 4 GiB segments, PE on/off, 32-bit code continues. */
    lgdt    gdtr
    movl    %cr0, %eax
    orl     $1, %eax
    movl    %eax, %cr0
    ljmpl   $0x08, $unreal

.code32
unreal:
    movw    $0x10, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %fs
    movw    %ax, %gs
    movl    %cr0, %eax
    andl    $~1, %eax
    movl    %eax, %cr0

    /* Copy 576 KiB: ES:0x7E00 -> 0x200000.  rep movsl, 0x24000 dwords. */
    cld
    movl    $0x7E00, %esi
    movl    $0x200000, %edi
    movl    $0x24000, %ecx
    rep movsl

    /* Re-enter protected mode for the kernel (CS already flat 0x08). */
    movl    %cr0, %eax
    orl     $1, %eax
    movl    %eax, %cr0
    movl    $0x2BADB002, %eax          /* Multiboot magic (ignored) */
    xorl    %ebx, %ebx
    movl    $0x200014, %eax            /* kernel entry, from make_iso.py */
    jmp     *%eax

halt:
    hlt
    jmp     halt

.align 4
boot_drive:  .byte 0
read_lba:    .long 1
read_tracks: .word 64
read_cyl:    .byte 0
read_head:   .byte 0
read_sec:    .byte 1

.align 8
gdtr:
    .word gdt_end - gdt - 1
    .long gdt
gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
gdt_end:

.fill 510 - (. - _start), 1, 0
.byte 0x55
.byte 0xAA
