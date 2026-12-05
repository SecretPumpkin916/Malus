#!/usr/bin/env python3
"""Build a minimal FAT12 boot image containing EFI/BOOT/BOOTX64.EFI.

UEFI firmware loads the El Torito UEFI boot entry as a FAT-formatted image
and looks for exactly \\EFI\\BOOT\\BOOTX64.EFI.  pycdlib can create that
El Torito entry but does not build FAT itself, so we do it here — no external
tools, ~100 lines of pure Python.

Usage: make_uefi_img.py EFI_BINARY OUTPUT_IMG
"""

import struct
import sys

SECTOR = 512
TOTAL_SECTORS = 2880          # 1.44 MiB
RESERVED = 1
NUM_FATS = 2
FAT_SECTORS = 9
ROOT_ENTRIES = 224
ROOT_SECTORS = (ROOT_ENTRIES * 32 + SECTOR - 1) // SECTOR
DATA_START = RESERVED + NUM_FATS * FAT_SECTORS + ROOT_SECTORS
DATA_SECTORS = TOTAL_SECTORS - DATA_START
CLUSTER_SIZE = SECTOR
FAT12_MAGIC = 0xFF8


def make_fat12(efi_path: str, out_path: str) -> None:
    efi = open(efi_path, "rb").read()
    n_clusters = (len(efi) + CLUSTER_SIZE - 1) // CLUSTER_SIZE
    if n_clusters >= 4085:
        raise ValueError(f"EFI binary too large for FAT12: {len(efi)}")

    img = bytearray(TOTAL_SECTORS * SECTOR)

    # ---- Boot Parameter Block (BPB) ----
    bpb = bytearray(SECTOR)
    bpb[0:3] = b"\xEB\x3C\x90"          # jump over BPB
    bpb[3:11] = b"MALUSEFI"              # OEM name
    struct.pack_into("<H", bpb, 11, SECTOR)              # bytes/sector
    bpb[13] = 1                                          # sectors/cluster
    struct.pack_into("<H", bpb, 14, RESERVED)            # reserved sectors
    bpb[16] = NUM_FATS
    struct.pack_into("<H", bpb, 17, ROOT_ENTRIES)
    struct.pack_into("<H", bpb, 19, TOTAL_SECTORS)
    bpb[21] = 0xF0                                       # media: 1.44m floppy
    struct.pack_into("<H", bpb, 22, FAT_SECTORS)
    struct.pack_into("<H", bpb, 24, 18)                  # sectors/track
    struct.pack_into("<H", bpb, 26, 2)                   # heads
    struct.pack_into("<I", bpb, 28, 0)                   # hidden sectors
    struct.pack_into("<I", bpb, 32, 0)                   # total sectors (16-bit used)
    bpb[36] = 0x80                                       # drive number
    bpb[38] = 0x29                                       # extended boot signature
    struct.pack_into("<I", bpb, 39, 0x12345678)          # volume ID
    bpb[43:54] = b"MALUS EFI  "                          # volume label (11)
    bpb[54:62] = b"FAT12   "                             # filesystem type
    bpb[510:512] = b"\x55\xAA"
    img[0:SECTOR] = bpb

    # ---- FAT tables ----
    fat = bytearray(FAT_SECTORS * SECTOR)
    fat[0:3] = b"\xF0\xFF\xFF"           # cluster 0: media
    fat[3:6] = b"\xFF\xFF\xFF"           # cluster 1: EOC
    # Cluster chain for the EFI file: clusters 2..(2+n-1)
    def set_fat12(cluster: int, value: int) -> None:
        off = cluster * 3 // 2
        if cluster % 2 == 0:
            fat[off] = value & 0xFF
            fat[off + 1] = (fat[off + 1] & 0xF0) | ((value >> 8) & 0x0F)
        else:
            fat[off] = (fat[off] & 0x0F) | ((value & 0x0F) << 4)
            fat[off + 1] = (value >> 4) & 0xFF

    for c in range(2, 2 + n_clusters):
        set_fat12(c, FAT12_MAGIC if c == 2 + n_clusters - 1 else c + 1)
    for f in range(NUM_FATS):
        off = (RESERVED + f * FAT_SECTORS) * SECTOR
        img[off:off + len(fat)] = fat

    # ---- Root directory ----
    root_off = (RESERVED + NUM_FATS * FAT_SECTORS) * SECTOR
    entries = []

    def dirent(name: str, attr: int, cluster: int, size: int) -> bytes:
        d = bytearray(32)
        d[0:11] = name.encode("ascii").ljust(11, b" ")
        d[11] = attr
        struct.pack_into("<H", d, 26, cluster)
        struct.pack_into("<I", d, 28, size)
        return bytes(d)

    # EFI (dir, cluster 2+ n_clusters), BOOT (dir), BOOTX64.EFI (file, cluster 2)
    dir_cluster = 2 + n_clusters
    entries.append(dirent("EFI        ", 0x10, dir_cluster, 0))
    nsh = b"\\EFI\\BOOT\\BOOTX64.EFI\r\n"
    nsh_cluster = dir_cluster + 2
    entries.append(dirent("STARTUP NSH", 0x20, nsh_cluster, len(nsh)))
    pos = root_off
    img[pos:pos + 32] = entries[0]
    img[pos + 32:pos + 64] = entries[1]
    # FAT chain for startup.nsh cluster (single cluster)
    set_fat12(nsh_cluster, FAT12_MAGIC)

    # EFI/ directory lives in data cluster dir_cluster
    def cluster_offset(c: int) -> int:
        return (DATA_START + (c - 2)) * SECTOR

    efi_dir = bytearray(SECTOR)
    efi_dir[0:11] = b".          "
    efi_dir[11] = 0x10
    struct.pack_into("<H", efi_dir, 26, dir_cluster)
    efi_dir[32:43] = b"..         "
    efi_dir[43] = 0x10
    struct.pack_into("<H", efi_dir, 26 + 32, 0)
    efi_dir[64:75] = b"BOOT       "
    efi_dir[75] = 0x10
    struct.pack_into("<H", efi_dir, 26 + 64, dir_cluster + 1)
    img[cluster_offset(dir_cluster):cluster_offset(dir_cluster) + SECTOR] = efi_dir

    # EFI/BOOT/ directory
    boot_dir = bytearray(SECTOR)
    boot_dir[0:11] = b".          "
    boot_dir[11] = 0x10
    struct.pack_into("<H", boot_dir, 26, dir_cluster + 1)
    boot_dir[32:43] = b"..         "
    boot_dir[43] = 0x10
    struct.pack_into("<H", boot_dir, 26 + 32, dir_cluster)
    # BOOTX64.EFI: 8.3 name "BOOTX6~1EFI" would be needed for long names, but
    # "BOOTX64EFI" fits exactly 10 chars + no ext? Use "BOOTX64 EFI" split:
    # base "BOOTX64 " (8) + ext "EFI" (3) = 11.
    boot_dir[64:75] = b"BOOTX64 EFI"
    boot_dir[75] = 0x20
    struct.pack_into("<H", boot_dir, 26 + 64, 2)
    struct.pack_into("<I", boot_dir, 28 + 64, len(efi))
    img[cluster_offset(dir_cluster + 1):cluster_offset(dir_cluster + 1) + SECTOR] = boot_dir

    # File data at cluster 2
    off = cluster_offset(2)
    img[off:off + len(efi)] = efi
    # startup.nsh data
    off = cluster_offset(nsh_cluster)
    img[off:off + len(nsh)] = nsh

    with open(out_path, "wb") as f:
        f.write(img)


def main() -> int:
    if len(sys.argv) != 3:
        sys.exit("usage: make_uefi_img.py EFI_BINARY OUTPUT_IMG")
    make_fat12(sys.argv[1], sys.argv[2])
    print(f"FAT12 image: {sys.argv[2]} ({TOTAL_SECTORS * SECTOR} bytes)")
    print("contains: \\EFI\\BOOT\\BOOTX64.EFI")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
