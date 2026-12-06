#!/usr/bin/env python3
"""Boot the desktop ISO in QEMU and capture the VBE framebuffer to desktop.ppm.

QEMU's `screendump` monitor command reads the guest's graphical console, so
this proves the kernel really wrote the linear framebuffer — not just that
the serial log claimed it did.  Usage: `mise run desktop-shot` from the
Malus root (after the ISO has been built with the vbe_desktop kernel).
"""

import os
import socket
import subprocess
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ISO = os.path.join(ROOT, "malus.iso")
SOCK = "/tmp/malus-monitor.sock"
OUT = os.path.join(ROOT, "desktop.ppm")
SERIAL = "/tmp/malus-desktop-serial.txt"


def main() -> int:
    if not os.path.exists(ISO):
        raise SystemExit(f"ISO missing: {ISO} (run mise run desktop first)")
    for p in (SOCK, OUT, SERIAL):
        if os.path.exists(p):
            os.remove(p)

    qemu = subprocess.Popen([
        "qemu-system-x86_64", "-m", "128M", "-display", "none", "-no-reboot",
        "-cdrom", ISO,
        "-monitor", f"unix:{SOCK},server,nowait",
        "-serial", f"file:{SERIAL}",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        connected = False
        for _ in range(50):
            try:
                s.connect(SOCK)
                connected = True
                break
            except OSError:
                time.sleep(0.1)
        if not connected:
            raise SystemExit("QEMU monitor never came up")
        # Give the kernel time to read VBE params and paint all windows.
        time.sleep(2)
        s.sendall(f"screendump {OUT}\n".encode())
        time.sleep(0.5)
        s.sendall(b"quit\n")
        s.close()
    finally:
        try:
            qemu.wait(timeout=5)
        except subprocess.TimeoutExpired:
            qemu.kill()

    with open(SERIAL, "r", errors="replace") as f:
        log = f.read()
    for line in log.splitlines():
        if "[vbe]" in line:
            print(line)

    if not os.path.exists(OUT):
        raise SystemExit("screendump produced no image")
    print(f"captured: {OUT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
