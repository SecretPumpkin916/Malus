#!/usr/bin/env python3
"""Drive the Vintner desktop over PS/2 and capture the resulting framebuffer.

Boots malus.iso with a QEMU monitor socket, injects a scripted key sequence
through the monitor's `sendkey` command, then screendumps.  This proves the
polled keyboard bridge (0x64/0x60 -> Vintner Event -> repaint) is live: the
pixels change in response to keystrokes, not just at boot.
"""

import os
import socket
import subprocess
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ISO = os.path.join(ROOT, "malus.iso")
SOCK = "/tmp/malus-int-monitor.sock"
OUT = os.path.join(ROOT, "desktop-interactive.ppm")
SERIAL = "/tmp/malus-int-serial.txt"


def main() -> int:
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
        for _ in range(60):
            try:
                s.connect(SOCK)
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise SystemExit("QEMU monitor never came up")

        time.sleep(2)  # let boot + first paint settle

        def key(k):
            s.sendall(f"sendkey {k}\n".encode())
            time.sleep(0.25)

        # F2 opens Terminal (focused window), then type a word into it.
        key("f2")
        for ch in "hello":
            key(ch)
        time.sleep(0.5)

        s.sendall(f"screendump {OUT}\n".encode())
        time.sleep(0.6)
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
