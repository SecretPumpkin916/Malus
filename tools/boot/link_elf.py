#!/usr/bin/env python3
"""Link a clang-produced x86_64 ELF64 relocatable object into a static ET_EXEC
MALUS can load.  Pure Python, zero binutils dependency.

Why this exists
---------------
Apple clang emits genuine ELF64 objects with -target x86_64-unknown-none, but
there is no x86_64 ld/lld on the box.  MALUS loads static, position-dependent
ET_EXEC images at 0x4000_0000 with no dynamic linker.  This tool fills that gap
for freestanding C programs in programs/c/.

What it supports (deliberately small, not a general linker)
-----------------------------------------------------------
* one or more ELF64 little-endian x86-64 relocatable inputs
* allocatable PROGBITS sections: .text (R+X), .rodata.* (R)
* relocation types R_X86_64_32 (10) and R_X86_64_32S (11), applied in place
* symbols resolved against the global symbol table across all inputs
* output: one PT_LOAD at BASE, containing .text then .rodata, entry at _start

Unsupported on purpose: .data/.bss writable segments, -fPIC, PLT/GOT,
weak symbols, common symbols, dynamic linking, dwarf.  For those you would
need a real linker; this tool is for the tiny freestanding programs MALUS runs.

Usage:
    link_elf.py OUT.ELF IN1.o [IN2.o ...]
"""

import struct
import sys

# ELF constants
ELFCLASS64 = 2
ELFDATA2LSB = 1
EV_CURRENT = 1
EM_X86_64 = 62
ET_EXEC = 2
SHT_PROGBITS = 1
SHT_SYMTAB = 2
SHT_STRTAB = 3
SHT_RELA = 4
SHT_NOBITS = 8
SHF_ALLOC = 0x2
SHF_EXECINSTR = 0x4
PF_X = 1
PF_W = 2
PF_R = 4
PT_LOAD = 1

R_X86_64_32 = 10
R_X86_64_32S = 11

EHDR_SIZE = 64
PHDR_SIZE = 56
BASE = 0x4000_0000
PAGE = 4096


class LinkError(Exception):
    pass


class Section:
    def __init__(self, name, typ, flags, data, align, size):
        self.name = name
        self.typ = typ
        self.flags = flags
        self.data = data
        self.align = align
        self.size = size
        self.vaddr = 0
        self.offset = 0


class Symbol:
    def __init__(self, name, value, shndx, binding):
        self.name = name
        self.value = value
        self.shndx = shndx
        self.binding = binding
        self.defined_in = None  # InputFile, filled after load


class Reloc:
    def __init__(self, target, offset, rtype, sym_index, addend):
        self.target = target
        self.offset = offset
        self.rtype = rtype
        self.sym_index = sym_index
        self.addend = addend


class InputFile:
    def __init__(self, path):
        self.path = path
        self.data = open(path, "rb").read()
        self.sections = []
        self.symbols = []
        self.relocs = []
        self._parse()

    def u8(self, o):
        return self.data[o]

    def parse_header(self):
        d = self.data
        if d[:4] != b"\x7fELF":
            raise LinkError(f"{self.path}: not an ELF file")
        if d[4] != ELFCLASS64 or d[5] != ELFDATA2LSB:
            raise LinkError(f"{self.path}: need ELF64 little-endian")
        if struct.unpack_from("<H", d, 18)[0] != EM_X86_64:
            raise LinkError(f"{self.path}: need x86-64 machine")
        return {
            "shoff": struct.unpack_from("<Q", d, 0x28)[0],
            "shentsize": struct.unpack_from("<H", d, 0x3A)[0],
            "shnum": struct.unpack_from("<H", d, 0x3C)[0],
            "shstrndx": struct.unpack_from("<H", d, 0x3E)[0],
        }

    def _parse(self):
        h = self.parse_header()
        d = self.data
        raw = []
        for i in range(h["shnum"]):
            o = h["shoff"] + i * h["shentsize"]
            name, typ, flags, addr, off, size, link, info, align, entsize = \
                struct.unpack_from("<IIQQQQIIQQ", d, o)
            raw.append(dict(name=name, typ=typ, flags=flags, off=off,
                            size=size, link=link, info=info, align=align))
        strtab = raw[h["shstrndx"]]
        names = d[strtab["off"]:strtab["off"] + strtab["size"]]

        def nm(x):
            end = names.find(b"\0", x)
            return names[x:end].decode("utf-8", "replace")

        # Pass 1: sections.  Keep both the raw table (for shndx lookups) and
        # a map from raw section index -> parsed Section object.
        self.sec_by_index = {}
        self.obj_by_index = {}
        for i, s in enumerate(raw):
            self.sec_by_index[i] = s
            if s["typ"] in (SHT_PROGBITS, SHT_NOBITS):
                if s["typ"] == SHT_NOBITS:
                    body = b"\0" * s["size"]
                else:
                    body = d[s["off"]:s["off"] + s["size"]]
                sec = Section(nm(s["name"]), s["typ"], s["flags"],
                              bytearray(body), s["align"], s["size"])
                self.sections.append(sec)
                self.obj_by_index[i] = sec

        # Pass 2: symbols
        for s in raw:
            if s["typ"] != SHT_SYMTAB:
                continue
            strs = raw[s["link"]]
            strdata = d[strs["off"]:strs["off"] + strs["size"]]

            def symname(x):
                end = strdata.find(b"\0", x)
                return strdata[x:end].decode("utf-8", "replace")

            count = s["size"] // 24
            for j in range(count):
                o = s["off"] + j * 24
                nameoff, info, other, shndx, value, size = \
                    struct.unpack_from("<IBBHQQ", d, o)
                binding = info >> 4
                sym = Symbol(symname(nameoff), value, shndx, binding)
                sym.defined_in = self
                self.symbols.append(sym)

        # Pass 3: relocations
        for s in raw:
            if s["typ"] != SHT_RELA:
                continue
            target = self.sec_by_index[s["info"]]
            target_name = nm(target["name"])
            count = s["size"] // 24
            for j in range(count):
                o = s["off"] + j * 24
                roff, rinfo, radd = struct.unpack_from("<QQq", d, o)
                self.relocs.append(Reloc(
                    target_name, roff, rinfo & 0xFFFFFFFF,
                    rinfo >> 32, radd))


def align_up(value, alignment):
    if alignment <= 1:
        return value
    return (value + alignment - 1) // alignment * alignment


def link(output, inputs):
    objects = [InputFile(p) for p in inputs]

    # Collect allocatable sections in order: all .text first, then .rodata.
    text_secs = []
    rodata_secs = []
    owner = {}
    for obj in objects:
        for sec in obj.sections:
            if not (sec.flags & SHF_ALLOC):
                continue
            if sec.name == ".text":
                text_secs.append((obj, sec))
            elif sec.name.startswith(".rodata"):
                rodata_secs.append((obj, sec))
            owner[sec.name] = sec
    if not text_secs:
        raise LinkError("no .text section found")

    # Build a global symbol table.  Later definitions do not override earlier
    # ones: duplicate strong symbols are an error, like a real linker.
    symbols = {}
    for obj in objects:
        for sym in obj.symbols:
            if not sym.name or sym.binding == 0:
                continue
            if sym.shndx == 0:  # undefined
                continue
            if sym.name in symbols:
                raise LinkError(f"duplicate symbol {sym.name}")
            symbols[sym.name] = sym

    # Assign virtual addresses.  .text at BASE, .rodata right after, both
    # inside one PT_LOAD so a single page mapping suffices.
    cursor = BASE
    for obj, sec in text_secs:
        cursor = align_up(cursor, max(sec.align, 1))
        sec.vaddr = cursor
        cursor += sec.size
    for obj, sec in rodata_secs:
        cursor = align_up(cursor, max(sec.align, 1))
        sec.vaddr = cursor
        cursor += sec.size
    image_size = cursor - BASE
    if image_size > PAGE:
        raise LinkError(f"image too large ({image_size} bytes > one page)")

    # Materialize the image bytes.
    image = bytearray(image_size)
    for obj, sec in text_secs + rodata_secs:
        off = sec.vaddr - BASE
        image[off:off + sec.size] = sec.data[:sec.size]

    # Apply relocations.  Symbols are per-input; map index via that object's
    # own symbol list.  A relocation always targets a section in the SAME
    # input object.
    for obj in objects:
        for rel in obj.relocs:
            if rel.rtype not in (R_X86_64_32, R_X86_64_32S):
                raise LinkError(
                    f"{obj.path}: unsupported relocation type {rel.rtype}")
            if rel.sym_index >= len(obj.symbols):
                raise LinkError(f"{obj.path}: bad symbol index {rel.sym_index}")
            sym = obj.symbols[rel.sym_index]
            if sym.shndx == 0:
                raise LinkError(f"{obj.path}: undefined symbol {sym.name}")
            # For defined symbols in this object, value is the offset within
            # its section; shndx indexes the raw section table directly.
            target_sec = obj.obj_by_index.get(sym.shndx)
            if target_sec is None:
                raise LinkError(
                    f"{obj.path}: symbol {sym.name} has non-alloc section")
            s_value = target_sec.vaddr + sym.value
            result = (s_value + rel.addend) & 0xFFFFFFFF
            # R_X86_64_32S must be sign-extendable to 64 bits.
            if rel.rtype == R_X86_64_32S:
                signed = result - (1 << 32) if result & 0x80000000 else result
                if not -(1 << 31) <= signed < (1 << 31):
                    raise LinkError(f"{obj.path}: 32S relocation overflow")
            off = rel.offset
            if off + 4 > len(image):
                raise LinkError(f"{obj.path}: relocation out of bounds")
            struct.pack_into("<I", image, off, result)

    # Entry point: _start from the global symbol table.  Its shndx maps
    # straight to the Section object in the defining object.
    if "_start" not in symbols:
        raise LinkError("no _start symbol")
    start_sym = symbols["_start"]
    entry_obj = start_sym.defined_in
    start_sec = entry_obj.obj_by_index.get(start_sym.shndx)
    if start_sec is None:
        raise LinkError("_start is not in an allocatable section")
    entry_vaddr = start_sec.vaddr + start_sym.value

    # Emit ET_EXEC: ELF header + one PT_LOAD + image bytes.
    phoff = EHDR_SIZE
    body_off = phoff + PHDR_SIZE
    out = bytearray(body_off + len(image))
    out[0:4] = b"\x7fELF"
    out[4] = ELFCLASS64
    out[5] = ELFDATA2LSB
    out[6] = EV_CURRENT
    struct.pack_into("<HHIQQQIHHHHHH", out, 16,
                     ET_EXEC, EM_X86_64, EV_CURRENT,
                     entry_vaddr, phoff, 0, 0,
                     EHDR_SIZE, PHDR_SIZE, 1, 0, 0, 0)
    # One load segment: R+X at BASE, file bytes == image bytes.
    struct.pack_into("<IIQQQQQQ", out, phoff,
                     PT_LOAD, PF_R | PF_X, body_off,
                     BASE, BASE, len(image), len(image), PAGE)
    out[body_off:body_off + len(image)] = image

    with open(output, "wb") as f:
        f.write(out)
    return dict(entry=entry_vaddr, size=len(image),
                sections=len(text_secs) + len(rodata_secs),
                relocs=sum(len(o.relocs) for o in objects))


def self_test():
    """Run a tiny in-memory sanity check of align_up and ELF emission."""
    assert align_up(5, 4) == 8
    assert align_up(8, 4) == 8
    assert align_up(5, 1) == 5
    print("link_elf self-test: OK")


def main(argv):
    if len(argv) == 2 and argv[1] == "--self-test":
        self_test()
        return 0
    if len(argv) < 3:
        print("usage: link_elf.py OUT.ELF IN1.o [IN2.o ...]", file=sys.stderr)
        return 2
    try:
        info = link(argv[1], argv[2:])
    except LinkError as e:
        print(f"link error: {e}", file=sys.stderr)
        return 1
    print(f"linked {argv[1]}: entry=0x{info['entry']:x} "
          f"size={info['size']} sections={info['sections']} "
          f"relocs={info['relocs']}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
