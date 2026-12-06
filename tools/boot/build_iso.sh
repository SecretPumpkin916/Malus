#!/usr/bin/env bash
# Build a dual-boot (BIOS + UEFI) Malus ISO entirely from source.
# Requires: rustc/cargo (kernel + UEFI app), clang + rust-lld + llvm-objcopy
# (512-byte BIOS stage-1), python3 + pycdlib (ISO/FAT12 containers).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

# KERNEL_ELF lets a feature-flavoured build (e.g. target-vbe/.../malus with
# vbe_desktop) be packaged without disturbing the default kernel.  The
# default path keeps the plain `cargo build` behaviour.
KERNEL_ELF="${KERNEL_ELF:-target/x86_64-malus/debug/malus}"
if [ "$KERNEL_ELF" = "target/x86_64-malus/debug/malus" ]; then
    echo "[iso] building kernel ELF"
    cargo build
else
    echo "[iso] using kernel ELF: $KERNEL_ELF"
fi
[ -f "$KERNEL_ELF" ] || { echo "[iso] kernel ELF missing: $KERNEL_ELF"; exit 1; }

CLANG="${CLANG:-clang}"
# Prefer tools already on PATH (CI), fall back to the rustup toolchain (macOS).
RL="$(command -v rust-lld || command -v ld.lld || true)"
OBJC="$(command -v llvm-objcopy || command -v objcopy || true)"
if [ -z "$RL" ] || [ -z "$OBJC" ]; then
    RUSTUP="${RUSTUP_HOME:-$HOME/.rustup}"
    [ -n "$RL" ] || RL="$(find "$RUSTUP" -name rust-lld -type f 2>/dev/null | head -1)"
    [ -n "$OBJC" ] || OBJC="$(find "$RUSTUP" -name llvm-objcopy -type f 2>/dev/null | head -1)"
fi
[ -n "$RL" ] && [ -n "$OBJC" ] || { echo "[iso] llvm tools not found"; exit 1; }

echo "[iso] assembling 512-byte BIOS stage-1"
cd tools/boot
"$CLANG" -target i386 -m32 -c bootloader.s -o bootloader.o
"$RL" -flavor gnu -m elf_i386 --image-base=0 -Ttext=0x7C00 \
    bootloader.o -o bootloader.elf
"$OBJC" -O binary --only-section=.text bootloader.elf bootloader.bin
cd "$ROOT"

echo "[iso] emitting flat kernel image (needed by the UEFI app)"
python3 tools/boot/make_iso.py \
    "$KERNEL_ELF" \
    tools/boot/bootloader.bin /tmp/malus-bios-only.iso >/dev/null
cp /tmp/.malus-iso/kernel.flat tools/uefi/src/kernel.flat

echo "[iso] building UEFI app (embeds flat kernel) + FAT12 ESP"
(cd tools/uefi && cargo build --release --target x86_64-unknown-uefi)
python3 tools/boot/make_uefi_img.py \
    tools/uefi/target/x86_64-unknown-uefi/release/malus-efi.efi \
    /tmp/malus-uefi.img

echo "[iso] packing dual-boot El Torito ISO"
python3 tools/boot/make_iso.py \
    "$KERNEL_ELF" \
    tools/boot/bootloader.bin \
    malus.iso \
    /tmp/malus-uefi.img

# Standalone UEFI image for Rufus/dd onto a USB stick.  UEFI removable-media
# boots \EFI\BOOT\BOOTX64.EFI from a FAT partition without needing El Torito.
cp /tmp/malus-uefi.img malus-uefi.img

echo "[iso] ready: $ROOT/malus.iso (BIOS + UEFI El Torito)"
echo "[uefi] ready: $ROOT/malus-uefi.img (FAT12, dd/Rufus to USB)"
echo "[iso] BIOS verify: qemu-system-x86_64 -cdrom malus.iso -m 128M -display none -serial stdio"
echo "[iso] UEFI verify: qemu-system-x86_64 -cdrom malus.iso -m 128M -drive if=pflash,format=raw,readonly=on,file=<OVMF-code.fd> -display none -serial stdio"
