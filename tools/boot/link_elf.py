#!/usr/bin/env python3
"""Link clang-produced x86_64 ELF64 relocatable objects into a static ET_EXEC
MALUS can load.  Pure Python, zero binutils dependency.

Why this exists
---------------
Apple clang emits genuine ELF64 objects with -target x86_64-unknown-none, but
there is no x86_64 ld/lld on the box.  MALUS loads static, position-dependent
ET_EXEC images at 0x4000_0000 with no dynamic linker.  This tool fills that gap
for freestanding C programs and a small libc in programs/c/.

What it supports
----------------
* multiple relocatable inputs, with cross-object symbol resolution
* allocatable sections: .text* and .rodata* -> R+X PT_LOAD at BASE;
  .data* and .bss* -> R+W PT_LOAD at BASE + 2*PAGE (skipping the user stack page)
* relocations: R_X86_64_64 (1), PC32 (2), PLT32 (4), 32 (10), 32S (11)
* NOBITS .bss: p_memsz > p_filesz; the kernel zero-fills the tail
* entry point _start resolved from the global symbol table

Unsupported on purpose: PIC/PLT GOT generation, weak/common symbols, dynamic
linking, DWARF.  A real linker is the right answer for those; this is the
smallest tool that can produce a libc-bearing image for MALUS.

Usage:
    link_elf.py OUT.ELF IN1.o [IN2.o ...]

Layout note
-----------
spaces::build_all() maps the user stack at 0x4000_1000.  The exec path
overlays PT_LOAD pages on this space, so the writable data segment is placed
at 0x4000_2000 to avoid clobbering the live stack.
"""

import struct
import sys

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
PF_X = 1
PF_W = 2
PF_R = 4
PT_LOAD = 1
SHN_UNDEF = 0
SHN_ABS = 0xFFF1

R_X86_64_64 = 1
R_X86_64_PC32 = 2
R_X86_64_PLT32 = 4
R_X86_64_32 = 10
R_X86_64_32S = 11
SUPPORTED_RELOCS = (R_X86_64_64, R_X86_64_PC32, R_X86_64_PLT32,
                    R_X86_64_32, R_X86_64_32S)

EHDR_SIZE = 64
PHDR_SIZE = 56
BASE = 0x4000_0000
PAGE = 4096
DATA_BASE = BASE + 2 * PAGE


class LinkError(Exception):
    pass


class Section:
    def __init__(self, name, typ, flags, data, align, size):
        self.name = name
        self.typ = typ
        self.flags = flags
        self.data = data          # bytearray; zero-filled for NOBITS
        self.align = align
        self.size = size
        self.vaddr = 0
        self.img_off = 0          # offset in the image body (= output file - body_off)

    @property
    def nobits(self):
        return self.typ == SHT_NOBITS


class Symbol:
    def __init__(self, name, value, shndx, binding):
        self.name = name
        self.value = value
        self.shndx = shndx
        self.binding = binding
        self.defined_in = None


class Reloc:
    def __init__(self, target_index, offset, rtype, sym_index, addend):
        self.target_index = target_index   # raw section index inside its object
        self.offset = offset               # byte offset within that section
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

        # Pass 1: allocatable PROGBITS/NOBITS sections only.
        self.sec_by_index = {}
        self.obj_by_index = {}
        for i, s in enumerate(raw):
            self.sec_by_index[i] = s
            if not (s["flags"] & SHF_ALLOC):
                continue
            if s["typ"] not in (SHT_PROGBITS, SHT_NOBITS):
                continue
            if s["typ"] == SHT_NOBITS:
                body = bytearray(s["size"])       # zero-filled by construction
            else:
                body = bytearray(d[s["off"]:s["off"] + s["size"]])
            sec = Section(nm(s["name"]), s["typ"], s["flags"],
                          body, s["align"], s["size"])
            self.sections.append(sec)
            self.obj_by_index[i] = sec

        # Pass 2: symbol table.  Keep every symbol (including the empty index 0)
        # so r_info indices line up with this list.
        for s in raw:
            if s["typ"] != SHT_SYMTAB:
                continue
            strs = raw[s["link"]]
            strdata = d[strs["off"]:strs["off"] + strs["size"]]

            def symname(x):
                end = strdata.find(b"\0", x)
                return strdata[x:end].decode("utf-8", "replace")

            for j in range(s["size"] // 24):
                o = s["off"] + j * 24
                nameoff, info, other, shndx, value, size = \
                    struct.unpack_from("<IBBHQQ", d, o)
                sym = Symbol(symname(nameoff), value, shndx, info >> 4)
                sym.defined_in = self
                self.symbols.append(sym)

        # Pass 3: relocations.  Store the target section index rather than its
        # name: several objects all have a section called ".text".
        for s in raw:
            if s["typ"] != SHT_RELA:
                continue
            target_index = s["info"]
            for j in range(s["size"] // 24):
                o = s["off"] + j * 24
                roff, rinfo, radd = struct.unpack_from("<QQq", d, o)
                self.relocs.append(Reloc(
                    target_index, roff, rinfo & 0xFFFFFFFF,
                    rinfo >> 32, radd))


def align_up(value, alignment):
    if alignment <= 1:
        return value
    return (value + alignment - 1) // alignment * alignment


def classify(sec):
    """Return 'exec' or 'data' for an allocatable section, else raise."""
    n = sec.name
    if n == ".text" or n.startswith(".text."):
        return "exec"
    if n == ".rodata" or n.startswith(".rodata"):
        return "exec"
    if n == ".data" or n.startswith(".data."):
        return "data"
    if n == ".bss" or n.startswith(".bss"):
        return "data"
    raise LinkError(f"unsupported allocatable section {n!r}")


def link(output, inputs):
    objects = [InputFile(p) for p in inputs]

    exec_secs = []   # (obj, Section)
    data_secs = []
    for obj in objects:
        for sec in obj.sections:
            (exec_secs if classify(sec) == "exec" else data_secs).append((obj, sec))
    if not exec_secs:
        raise LinkError("no .text section found")

    # Global symbol table.  Later definitions never override earlier ones:
    # duplicate strong definitions are an error, as in a real linker.
    symbols = {}
    for obj in objects:
        for sym in obj.symbols:
            if not sym.name or sym.binding == 0 or sym.shndx == SHN_UNDEF:
                continue
            if sym.shndx == SHN_ABS:
                continue
            if sym.name in symbols:
                raise LinkError(f"duplicate symbol {sym.name}")
            symbols[sym.name] = sym

    # Assign virtual addresses and image-body offsets.  Exec at BASE, data at
    # DATA_BASE (one page past the user stack), each section at its own align.
    cursor = BASE
    for obj, sec in exec_secs:
        cursor = align_up(cursor, max(sec.align, 1))
        sec.vaddr = cursor
        sec.img_off = cursor - BASE
        cursor += sec.size
    exec_size = cursor - BASE

    cursor = DATA_BASE
    for obj, sec in data_secs:
        cursor = align_up(cursor, max(sec.align, 1))
        sec.vaddr = cursor
        sec.img_off = exec_size + (cursor - DATA_BASE)
        cursor += sec.size
    data_memsz = cursor - DATA_BASE

    # file-backed data ends at the last non-NOBITS data section; .bss is the
    # zero-filled tail represented only by p_memsz.
    data_filesz = 0
    for obj, sec in data_secs:
        if not sec.nobits:
            data_filesz = max(data_filesz, sec.img_off - exec_size + sec.size)

    image = bytearray(exec_size + data_memsz)
    for obj, sec in exec_secs + data_secs:
        if sec.nobits:
            continue
        lo = sec.img_off
        image[lo:lo + sec.size] = sec.data[:sec.size]

    def symbol_address(obj, sym):
        """Resolve a relocation's symbol, following undefined entries to the
        global table (that is what makes cross-object libc calls work)."""
        if sym.shndx == SHN_UNDEF:
            sym = symbols.get(sym.name)
            if sym is None:
                raise LinkError(f"{obj.path}: undefined symbol {sym.name}")
        if sym.shndx == SHN_ABS:
            return sym.value
        def_obj = sym.defined_in
        target = def_obj.obj_by_index.get(sym.shndx)
        if target is None:
            raise LinkError(f"{def_obj.path}: symbol {sym.name} in non-alloc section")
        return target.vaddr + sym.value

    # Apply relocations.  P is the virtual address of the relocation field,
    # which matters for PC-relative types (call/jump).
    for obj in objects:
        for rel in obj.relocs:
            if rel.rtype not in SUPPORTED_RELOCS:
                raise LinkError(
                    f"{obj.path}: unsupported relocation type {rel.rtype}")
            if rel.sym_index >= len(obj.symbols):
                raise LinkError(f"{obj.path}: bad symbol index {rel.sym_index}")
            target_sec = obj.obj_by_index.get(rel.target_index)
            if target_sec is None:
                raise LinkError(
                    f"{obj.path}: relocation targets non-alloc section")
            sym = obj.symbols[rel.sym_index]
            S = symbol_address(obj, sym)
            A = rel.addend
            P = target_sec.vaddr + rel.offset

            lo = target_sec.img_off + rel.offset
            width = 8 if rel.rtype == R_X86_64_64 else 4
            if lo < 0 or lo + width > len(image):
                raise LinkError(f"{obj.path}: relocation out of bounds")

            if rel.rtype in (R_X86_64_PC32, R_X86_64_PLT32):
                value = (S + A - P) & 0xFFFFFFFF
                signed = value - (1 << 32) if value & 0x80000000 else value
                if not -(1 << 31) <= signed < (1 << 31):
                    raise LinkError(f"{obj.path}: PC32 relocation overflow")
                struct.pack_into("<I", image, lo, value)
            elif rel.rtype == R_X86_64_64:
                struct.pack_into("<Q", image, lo, (S + A) & 0xFFFFFFFFFFFFFFFF)
            else:
                value = (S + A) & 0xFFFFFFFF
                if rel.rtype == R_X86_64_32:
                    if value > 0xFFFFFFFF:
                        raise LinkError(f"{obj.path}: 32 relocation overflow")
                else:  # 32S: must be sign-extendable to 64 bits
                    signed = value - (1 << 32) if value & 0x80000000 else value
                    if not -(1 << 31) <= signed < (1 << 31):
                        raise LinkError(f"{obj.path}: 32S relocation overflow")
                struct.pack_into("<I", image, lo, value)

    # Entry: _start from the global table, following its defining object.
    if "_start" not in symbols:
        raise LinkError("no _start symbol")
    entry = symbol_address(symbols["_start"].defined_in, symbols["_start"])
    if not (BASE <= entry < BASE + exec_size):
        raise LinkError(f"_start outside executable segment: {hex(entry)}")

    # Emit ET_EXEC: header + two PT_LOADs + image bytes.  The data segment's
    # p_filesz stops before .bss; p_memsz includes it so the kernel zero-fills.
    phnum = 2 if data_secs else 1
    phoff = EHDR_SIZE
    body_off = phoff + phnum * PHDR_SIZE
    file_bytes = exec_size + data_filesz
    out = bytearray(body_off + file_bytes)
    out[0:4] = b"\x7fELF"
    out[4] = ELFCLASS64
    out[5] = ELFDATA2LSB
    out[6] = EV_CURRENT
    struct.pack_into("<HHIQQQIHHHHHH", out, 16,
                     ET_EXEC, EM_X86_64, EV_CURRENT,
                     entry, phoff, 0, 0,
                     EHDR_SIZE, PHDR_SIZE, phnum, 0, 0, 0)
    struct.pack_into("<IIQQQQQQ", out, phoff,
                     PT_LOAD, PF_R | PF_X, body_off,
                     BASE, BASE, exec_size, exec_size, PAGE)
    if data_secs:
        struct.pack_into("<IIQQQQQQ", out, phoff + PHDR_SIZE,
                         PT_LOAD, PF_R | PF_W, body_off + exec_size,
                         DATA_BASE, DATA_BASE, data_filesz, data_memsz, PAGE)
    out[body_off:body_off + file_bytes] = image[:file_bytes]

    with open(output, "wb") as f:
        f.write(out)
    return dict(entry=entry, exec_size=exec_size,
                data_filesz=data_filesz, data_memsz=data_memsz,
                sections=len(exec_secs) + len(data_secs),
                relocs=sum(len(o.relocs) for o in objects),
                objects=len(objects))


def self_test():
    assert align_up(5, 4) == 8
    assert align_up(8, 4) == 8
    assert align_up(5, 1) == 5
    assert classify(Section(".text", 1, 6, bytearray(), 1, 0)) == "exec"
    assert classify(Section(".bss", 8, 3, bytearray(), 1, 0)) == "data"
    try:
        classify(Section(".weird", 1, 2, bytearray(), 1, 0))
    except LinkError:
        pass
    else:
        raise AssertionError("unexpected alloc section was accepted")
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
          f"exec={info['exec_size']} data={info['data_filesz']}/{info['data_memsz']} "
          f"objects={info['objects']} sections={info['sections']} "
          f"relocs={info['relocs']}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
