#!/usr/bin/env python3
"""Host-side tests for link_elf.py.  Run with: python3 tools/boot/test_link_elf.py

These verify the linker's output contract (ELF header, PT_LOAD, entry,
relocation results) against the actual C programs shipped in programs/c/.
No kernel, no QEMU: a broken toolchain is caught at build time.
"""

import os
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
LINK = os.path.join(HERE, "link_elf.py")
CSRC = os.path.join(ROOT, "programs", "c")
CLANG_ARGS = ["clang", "-target", "x86_64-unknown-none",
              "-ffreestanding", "-fno-pic", "-fno-stack-protector",
              "-mno-red-zone", "-O2", "-c"]

passed = 0
failed = 0


def check(name, cond, detail=""):
    global passed, failed
    if cond:
        passed += 1
        print(f"  ok  {name}")
    else:
        failed += 1
        print(f"FAIL  {name}: {detail}")


def compile_and_link(name):
    tmp = tempfile.mkdtemp(prefix="malus-link-test-")
    obj = os.path.join(tmp, name + ".o")
    elf = os.path.join(tmp, name + ".elf")
    src = os.path.join(CSRC, name + ".c")
    subprocess.run(CLANG_ARGS + [src, "-o", obj], check=True)
    out = subprocess.run([sys.executable, LINK, elf, obj],
                         capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(out.stderr.strip())
    return open(elf, "rb").read()


def parse_elf(d):
    return {
        "magic": d[:4],
        "class": d[4],
        "data": d[5],
        "type": struct.unpack_from("<H", d, 16)[0],
        "machine": struct.unpack_from("<H", d, 18)[0],
        "entry": struct.unpack_from("<Q", d, 24)[0],
        "phoff": struct.unpack_from("<Q", d, 32)[0],
        "phentsize": struct.unpack_from("<H", d, 54)[0],
        "phnum": struct.unpack_from("<H", d, 56)[0],
    }


def program_body(d, h):
    p = h["phoff"]
    ptype, flags, off, vaddr, paddr, filesz, memsz, align = \
        struct.unpack_from("<IIQQQQQQ", d, p)
    return dict(ptype=ptype, flags=flags, off=off, vaddr=vaddr,
                filesz=filesz, memsz=memsz), d[off:off + filesz]


def test_hello():
    print("test: hello.c links to a runnable ET_EXEC")
    d = compile_and_link("hello")
    h = parse_elf(d)
    check("ELF magic", h["magic"] == b"\x7fELF")
    check("ELF64", h["class"] == 2)
    check("little endian", h["data"] == 1)
    check("ET_EXEC", h["type"] == 2, f"got {h['type']}")
    check("x86_64", h["machine"] == 62, f"got {h['machine']}")
    check("one PT_LOAD", h["phnum"] == 1, f"got {h['phnum']}")
    check("entry at 0x40000000", h["entry"] == 0x40000000,
          f"got {hex(h['entry'])}")
    ph, body = program_body(d, h)
    check("PT_LOAD type", ph["ptype"] == 1)
    check("readable+executable", ph["flags"] & 5 == 5, f"got {ph['flags']}")
    check("vaddr 0x40000000", ph["vaddr"] == 0x40000000)
    check("has syscall opcode", b"\x0f\x05" in body)
    check("string present", b"HELLO FROM C\n" in body)
    # R_X86_64_32 relocation: mov esi, 0x40000020 -> be 20 00 00 40
    str_off = body.find(b"HELLO FROM C\n")
    expect = b"\xbe" + struct.pack("<I", 0x40000000 + str_off)
    check("relocation applied", expect in body,
          f"expected {expect.hex()} in {body.hex()}")


def test_sysinfo():
    print("test: sysinfo.c links with 33 relocations resolved")
    d = compile_and_link("sysinfo")
    h = parse_elf(d)
    check("ET_EXEC", h["type"] == 2)
    check("entry at 0x40000000", h["entry"] == 0x40000000)
    ph, body = program_body(d, h)
    check("string present", b"SYSINFO FROM C\n" in body)
    check("hex digits table present", b"0123456789ABCDEF" in body)
    check("image under one page", ph["filesz"] <= 4096,
          f"got {ph['filesz']}")
    # The program calls OP_IDENTITY (op=2) and OP_UPTIME (op=8) via
    # malus_syscall1; both use "mov eax, imm; ... syscall".  Verify the
    # immediate opcodes are present in the text.
    check("has OP_IDENTITY immediate", b"\xb8\x02\x00\x00\x00" in body)
    check("has OP_UPTIME immediate", b"\xb8\x08\x00\x00\x00" in body)


def program_headers(d, h):
    """Return all PT_LOAD headers as dicts."""
    out = []
    for i in range(h["phnum"]):
        p = h["phoff"] + i * h["phentsize"]
        ptype, flags, off, vaddr, paddr, filesz, memsz, align = \
            struct.unpack_from("<IIQQQQQQ", d, p)
        out.append(dict(ptype=ptype, flags=flags, off=off, vaddr=vaddr,
                        filesz=filesz, memsz=memsz, align=align))
    return out


def compile_and_link_multi(names, output_name):
    tmp = tempfile.mkdtemp(prefix="malus-libc-test-")
    objs = []
    for name in names:
        obj = os.path.join(tmp, name + ".o")
        src = os.path.join(CSRC, name + ".c")
        subprocess.run(CLANG_ARGS + [src, "-o", obj], check=True)
        objs.append(obj)
    elf = os.path.join(tmp, output_name + ".elf")
    out = subprocess.run([sys.executable, LINK, elf] + objs,
                         capture_output=True, text=True)
    if out.returncode != 0:
        raise RuntimeError(out.stderr.strip())
    return open(elf, "rb").read()


def test_libc_two_objects():
    print("test: libc.c + libc_demo.c link into a two-segment ET_EXEC")
    d = compile_and_link_multi(["libc", "libc_demo"], "libc_demo")
    h = parse_elf(d)
    check("libc ET_EXEC", h["type"] == 2)
    check("libc x86_64", h["machine"] == 62)
    phdrs = program_headers(d, h)
    check("two PT_LOAD segments", len(phdrs) == 2, f"got {len(phdrs)}")
    if len(phdrs) != 2:
        return
    code, data = phdrs
    check("code is R+X", code["flags"] & 5 == 5, f"got {code['flags']}")
    check("code at BASE", code["vaddr"] == 0x40000000)
    check("data is R+W", data["flags"] & 6 == 6, f"got {data['flags']}")
    check("data at 0x40002000", data["vaddr"] == 0x40002000,
          f"got {hex(data['vaddr'])}")
    check("data bss tail: memsz > filesz", data["memsz"] > data["filesz"],
          f"memsz={data['memsz']} filesz={data['filesz']}")
    check("entry inside code segment",
          code["vaddr"] <= h["entry"] < code["vaddr"] + code["filesz"],
          f"entry={hex(h['entry'])}")
    # Cross-object strings and the initialized .data pointer must survive.
    body = d[code["off"]:code["off"] + code["filesz"]]
    dbody = d[data["off"]:data["off"] + data["filesz"]]
    check("format string present", b"libc demo: build=%d" in body)
    check("banner in rodata", b"MALUS libc v0.1" in body)
    check("libc_build initialized in .data",
          any(struct.unpack_from("<I", dbody, o)[0] == 24
              for o in range(0, max(0, len(dbody) - 4), 8)))
    # PLT32 cross-object calls: 'call rel32' (e8) must exist in the text.
    check("has cross-object call", b"\xe8" in body)


def test_self_test():
    print("test: link_elf.py --self-test")
    out = subprocess.run([sys.executable, LINK, "--self-test"],
                         capture_output=True, text=True)
    check("self-test exits 0", out.returncode == 0, out.stderr.strip())


def main():
    test_self_test()
    test_hello()
    test_sysinfo()
    test_libc_two_objects()
    print(f"\n{passed} passed, {failed} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
