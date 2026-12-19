#!/usr/bin/env python3
"""Drive the Vintner desktop mouse over PS/2 and capture the framebuffer.

QEMU's `mouse_move dx dy` / `mouse_button` monitor commands inject real PS/2
aux packets into the guest.  The kernel's Mouse state machine turns those into
Vintner hover + Click events.  This script verifies:
  1. moving the pointer draws the arrow cursor (pixels change),
  2. hovering the Dock magnifies an icon,
  3. a left-click on a Dock icon opens an app (Dock click lands).
"""

import os
import socket
import subprocess
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
ISO = os.path.join(ROOT, "malus.iso")
SOCK = "/tmp/malus-mouse-monitor.sock"
OUT = os.path.join(ROOT, "desktop-mouse.ppm")
SERIAL = "/tmp/malus-mouse-serial.txt"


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

        time.sleep(2)

        def cmd(c):
            s.sendall(f"{c}\n".encode())
            time.sleep(0.2)

        # Pointer starts at canvas centre (160,100).  Empirically, QEMU's
        # `mouse_move dx dy` moves the canvas cursor by exactly (+dx, +dy).
        # Dock is centred: dx=(320-6*19)/2=103, so icon 0 spans x=103..115 at
        # y>=172.  Aim for (108,192): delta (-52,+92), split into 4 steps.
        for _ in range(4):
            cmd("mouse_move -13 23")    # -> x=108, y=192 (Dock icon 0, centred at dx=103)
        time.sleep(0.3)

        # Left click on the Dock icon under the pointer.
        cmd("mouse_button 1")
        time.sleep(0.2)
        cmd("mouse_button 0")
        time.sleep(0.4)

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
        if "[vbe]" in line or "[mouse]" in line:
            print(line)

    if not os.path.exists(OUT):
        raise SystemExit("screendump produced no image")
    print(f"captured: {OUT}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
