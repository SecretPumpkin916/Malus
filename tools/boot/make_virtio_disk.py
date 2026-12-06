#!/usr/bin/env python3
"""Create a 1 MiB raw disk image for the virtio-blk probe.

LBA 0 carries a version marker so a hexdump of the image proves the kernel
really wrote LBA 42: the kernel prints the same string it read back.
"""

import os

PATH = "/tmp/malus-virtio-disk.img"
SIZE = 1024 * 1024


def main() -> None:
    img = bytearray(SIZE)
    img[0:16] = b"MALUS-DISK-V1\0\0\0"
    with open(PATH, "wb") as f:
        f.write(img)
    print(f"[disk] {PATH}: {SIZE} bytes, {SIZE // 512} sectors")


if __name__ == "__main__":
    main()
