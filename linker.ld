/* Malus standalone kernel link map.
 * The loader brings us in at 2 MiB; a 1 GiB identity page covers the whole
 * image, the VGA aperture and the boot stack.  No external runtime exists. */

ENTRY(_start)

SECTIONS
{
    . = 0x200000;

    /* The PVH note must be visible to the ELF program-header loader. */
    .note.malus.pvh : ALIGN(4) { KEEP(*(.note.malus.pvh)) }
    .boot           : ALIGN(16) { KEEP(*(.boot)) }

    .text   : ALIGN(4096) { *(.text .text.*) }
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) }
    .data   : ALIGN(4096) { *(.data .data.*) }

    .bss (NOLOAD) : ALIGN(4096)
    {
        *(.bss .bss.*)
        *(COMMON)
    }

    _image_end = .;

    /DISCARD/ : { *(.eh_frame) *(.eh_frame_hdr) *(.note.gnu.build-id) *(.comment) }
}
