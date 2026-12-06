#!/usr/bin/env python3
"""Build a genuine multi-segment ELF64 for the kernel's segment loader.

Unlike make_elf.py (one flat PT_LOAD at 0x4000_0000), this emits TWO PT_LOADs
at different virtual addresses plus a bss tail:

  PT_LOAD #1  code   @ 0x4000_0000  R E   48 bytes
  PT_LOAD #2  data   @ 0x4000_2000  RW    8 file bytes + 248 bss bytes

The ring-3 program reads the magic from the data segment, writes a copy into
the bss tail, then writes it to stdout and exits.  A flat loader cannot run
this image: the two segments are 8 KiB apart and the second one is writable.

Layout: ELF header (64) + 2 program headers (2*56) = 176; code at 176,
data at 224.  No dependency on binutils.
"""

import struct
import sys

BASE = 0x4000_0000
DATA_VADDR = 0x4000_2000
EHDR = 64
PHDR = 56
CODE_OFF = EHDR + 2 * PHDR          # 176
DATA_OFF = CODE_OFF + 48            # 224
MAGIC = b"MULTISEG-OK"
ENTRY = BASE

# OP_WRITE=1, OP_EXIT=0 from src/syscalls.rs.  The code reads the first byte
# of the data segment (0x4000_2000), stores it into bss (0x4000_2100), then
# writes 11 bytes from the data segment to stdout.
CODE = bytes([
    0x48, 0x8b, 0x04, 0x25, 0x00, 0x20, 0x00, 0x40,  # mov rax,[0x40002000]
    0x48, 0x89, 0x04, 0x25, 0x00, 0x21, 0x00, 0x40,  # mov [0x40002100],rax
    0xbe, 0x00, 0x20, 0x00, 0x40,                    # mov esi, 0x40002000
    0xba, 0x0b, 0x00, 0x00, 0x00,                    # mov edx, 11
    0xbf, 0x01, 0x00, 0x00, 0x00,                    # mov edi, 1 (stdout)
    0xb8, 0x01, 0x00, 0x00, 0x00,                    # mov eax, 1 (OP_WRITE)
    0x0f, 0x05,                                      # syscall
    0x31, 0xff,                                      # xor edi,edi
    0xb8, 0x00, 0x00, 0x00, 0x00,                    # mov eax, 0 (OP_EXIT)
    0x0f, 0x05,                                      # syscall
])
CODE = CODE + b"\x90" * (48 - len(CODE))
assert len(CODE) == 48

# First 8 bytes are the magic prefix; the rest of the page is zero-filled bss.
DATA = MAGIC[:8]


def build() -> bytes:
    image = bytearray(DATA_OFF + 8)
    image[0:4] = b"\x7fELF"
    image[4] = 2       # ELFCLASS64
    image[5] = 1       # ELFDATA2LSB
    image[6] = 1       # EV_CURRENT
    image[8:16] = b"\x00" * 8
    struct.pack_into("<HHIQQQIHHHHHH", image, 16,
                     2,          # ET_EXEC
                     62,         # EM_X86_64
                     1,          # EV_CURRENT
                     ENTRY,      # entry
                     EHDR,       # phoff
                     0,          # shoff
                     0,          # flags
                     EHDR,       # e_ehsize
                     PHDR,       # e_phentsize
                     2,          # e_phnum
                     0, 0, 0)    # sh fields

    def phdr(idx, ptype, flags, off, vaddr, filesz, memsz, align):
        struct.pack_into("<IIQQQQQQ", image, EHDR + idx * PHDR,
                         ptype, flags, off, vaddr, vaddr,
                         filesz, memsz, align)

    phdr(0, 1, 5, CODE_OFF, BASE,     len(CODE), len(CODE), 4096)  # R+X
    phdr(1, 1, 6, DATA_OFF, DATA_VADDR, len(DATA), 256, 4096)      # RW + bss

    image[CODE_OFF:CODE_OFF + len(CODE)] = CODE
    image[DATA_OFF:DATA_OFF + len(DATA)] = DATA
    return bytes(image)


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/multiseg.elf"
    data = build()
    with open(out, "wb") as f:
        f.write(data)
    print(f"wrote {out}: {len(data)} bytes, 2 PT_LOAD, bss tail 248 bytes")


if __name__ == "__main__":
    main()
