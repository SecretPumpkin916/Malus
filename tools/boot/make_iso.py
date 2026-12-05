#!/usr/bin/env python3
"""Build a bootable El Torito ISO for Malus — no external tools required.

Layout:
  floppy image (1.44 MiB): sector 0 = our bootloader.bin, LBA 1.. = kernel ELF
  ISO: El Torito floppy emulation points at that image, so the BIOS loads
       sector 0 at 0x7C00 and the bootloader's INT 13h reads the kernel from
       the following sectors of the same emulated floppy.

Usage: make_iso.py KERNEL_ELF BOOTLOADER_BIN OUTPUT.iso
"""

import os
import struct
import sys

try:
    import pycdlib
except ImportError:
    sys.exit("pycdlib missing: pip install --user pycdlib")

FLOPPY_1440K = 1440 * 1024


FLAT_BASE = 0x200000
FLAT_SIZE = 0x90000          # 576 KiB, covers kernel BSS tail


def make_floppy(kernel_path: str, boot_path: str, out_path: str) -> int:
    """Expand the kernel's PT_LOAD segments into a flat image at FLAT_BASE.
    The bootloader then needs only one rep movsl — no ELF parsing in 16-bit
    code, which proved fragile under QEMU's El Torito path."""
    import struct
    boot = open(boot_path, "rb").read()
    elf = open(kernel_path, "rb").read()
    if len(boot) != 512 or boot[510:512] != b"\x55\xaa":
        raise ValueError("bad bootloader (must be 512 bytes, 0x55AA)")

    phoff = struct.unpack_from("<Q", elf, 32)[0]
    phnum = struct.unpack_from("<H", elf, 56)[0]
    entry = struct.unpack_from("<Q", elf, 24)[0]
    flat = bytearray(FLAT_SIZE)
    for i in range(phnum):
        p = phoff + i * 56
        p_type = struct.unpack_from("<I", elf, p)[0]
        if p_type != 1:  # PT_LOAD
            continue
        off, vaddr, _pa, filesz, _memsz, _align = struct.unpack_from(
            "<QQQQQQ", elf, p + 8)
        dst = vaddr - FLAT_BASE
        if dst + filesz > FLAT_SIZE:
            raise ValueError(f"segment {i} outside flat window")
        flat[dst:dst + filesz] = elf[off:off + filesz]

    payload = bytes(flat)
    if 512 + len(payload) > FLOPPY_1440K:
        raise ValueError(f"flat kernel too large: {len(payload)}")
    img = bytearray(FLOPPY_1440K)
    img[0:512] = boot
    img[512:512 + len(payload)] = payload
    with open(out_path, "wb") as f:
        f.write(img)
    # UEFI EFI app embeds the same flat image (no filesystem protocol needed).
    uefi_blob = out_path.replace("boot.img", "kernel.flat")
    with open(uefi_blob, "wb") as f:
        f.write(payload)
    return entry, len(payload)


def make_iso(floppy_path: str, iso_path: str, uefi_path: str | None = None) -> None:
    iso = pycdlib.PyCdlib()
    iso.new(interchange_level=1, vol_ident="MALUS", sys_ident="MALUS",
            rock_ridge="1.09")
    iso.add_file(floppy_path, rr_name="BOOTIMG.;1", iso_path="/BOOTIMG.;1")
    iso.add_directory("/BOOT", rr_name="BOOT")
    iso.add_file(floppy_path, rr_name="MALUS.IMG;1",
                 iso_path="/BOOT/MALUS.IMG;1")
    # 1. BIOS: El Torito floppy emulation with our 512-byte stage-1.
    iso.add_eltorito("/BOOTIMG.;1", media_name="floppy", bootable=True)
    # 2. UEFI: a second El Torito section, platform_id 0xEF, pointing at a
    #    FAT12 image containing EFI/BOOT/BOOTX64.EFI.  pycdlib adds this as
    #    a new catalog section alongside the BIOS entry.
    if uefi_path:
        # UEFI El Torito: point the 0xEF section directly at the PE32+
        # application (no FAT emulation — firmware loads it as an EFI image).
        iso.add_file(uefi_path, rr_name="UEFIIMG.;1", iso_path="/UEFIIMG.;1")
        # FAT12 image with EFI/BOOT/BOOTX64.EFI, platform 0xEF, no-emul.
        # efi=False so pycdlib treats it as a raw boot image (the FAT12
        # filesystem is what firmware mounts to find BOOTX64.EFI).
        iso.add_eltorito("/UEFIIMG.;1", media_name="noemul",
                         platform_id=0xEF, efi=False, bootable=True)
    iso.write(iso_path)
    iso.close()


def main() -> int:
    if len(sys.argv) not in (4, 5):
        sys.exit("usage: make_iso.py KERNEL_ELF BOOTLOADER_BIN OUTPUT.iso [UEFI_IMG]")
    kernel, boot, iso = sys.argv[1:4]
    uefi = sys.argv[4] if len(sys.argv) == 5 else None
    work = os.path.join(os.path.dirname(os.path.abspath(iso)), ".malus-iso")
    os.makedirs(work, exist_ok=True)
    floppy = os.path.join(work, "boot.img")
    entry, size = make_floppy(kernel, boot, floppy)
    make_iso(floppy, iso, uefi)
    print(f"kernel:   {size} bytes (flat, entry {entry:#x})")
    print(f"floppy:   {FLOPPY_1440K} bytes (1.44m)")
    print(f"iso:      {os.path.getsize(iso)} bytes")
    print("bootable: BIOS stage-1 + UEFI BOOTX64.EFI" if uefi else
          "bootable: BIOS stage-1 only")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
