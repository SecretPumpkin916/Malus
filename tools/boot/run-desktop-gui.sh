#!/usr/bin/env bash
# Launch the Malus+Vintner desktop in a real QEMU GUI window (macOS Cocoa).
#
# This boots the dual-mode ISO via the BIOS El Torito path with the same VBE
# linear framebuffer the screenshots were captured from.  A PS/2 keyboard is
# attached by default, so the guest's polled keyboard bridge receives keys:
#
#   mouse move ..... move the pointer; hover the Dock to magnify icons
#   left click ..... click Dock icons, traffic lights, menu bar, windows
#   a-z / 0-9 ...... type into the focused window (try the Terminal)
#   Backspace ...... delete the last typed character
#   Esc ............ toggle the Launchpad overview
#   F1..F6 ......... open Finder / Terminal / Calculator / Monitor / Settings / About
#
# Close the QEMU window (or press Ctrl+C here) to exit.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

ISO="${ISO:-$ROOT/malus.iso}"
if [ ! -f "$ISO" ]; then
    echo "[run-desktop] ISO missing: $ISO" >&2
    echo "[run-desktop] build it first: mise run desktop" >&2
    exit 1
fi

echo "[run-desktop] booting $ISO"
echo "[run-desktop] mouse: move + left-click | keys: a-z/0-9 type | Esc Launchpad | F1..F6 apps"
echo "[run-desktop] close the QEMU window to quit"

exec qemu-system-x86_64 \
    -m 128M \
    -display cocoa \
    -no-reboot \
    -cdrom "$ISO" \
    -serial stdio
