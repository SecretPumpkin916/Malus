// SPDX-License-Identifier: GPL-3.0-only
//! # VBE desktop handoff: Malus boots a Vintner desktop.
//!
//! This module is the thin seam between the kernel and the graphical
//! family.  Layer discipline is deliberate:
//!
//! ```text
//! desktop.rs (kernel glue)  ->  Vintner (desktop app)  ->  Cider (graphics lib)
//! ```
//!
//! The kernel does no window management.  It reads the VBE parameters the
//! stage-1 bootloader published, gives Vintner a pixel sink, and lets the
//! desktop paint itself into the linear framebuffer.  Vintner speaks only
//! in `(x, y, colour)` — it knows nothing about physical addresses.

use crate::{halt, println, vbe};

/// Vintner's logical canvas.  The real VBE mode is larger; we centre this
/// canvas on screen so the exact same desktop the host preview renders
/// appears on hardware.
const CANVAS_W: usize = 320;
const CANVAS_H: usize = 200;

// --- PS/2 controller ports (8042) -----------------------------------------
const PS2_STATUS: u16 = 0x64;
const PS2_DATA: u16 = 0x60;

#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    core::arch::asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack));
    v
}

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

/// Enable the PS/2 auxiliary device (mouse) and put it into stream mode so it
/// emits 3-byte motion packets on its own.  The 8042 routes device bytes to
/// port 0x60 and flags them with bit 5 of the status port (aux vs. keyboard).
unsafe fn init_ps2_mouse() {
    while inb(PS2_STATUS) & 0x01 != 0 {          // flush stale bytes
        let _ = inb(PS2_DATA);
    }
    outb(PS2_STATUS, 0xA8);                      // enable auxiliary (mouse) port
    outb(PS2_STATUS, 0xD4);                      // "write to mouse" -> next byte on 0x60
    outb(PS2_DATA, 0xF4);                        // mouse: enable data reporting
    for _ in 0..8 {                              // drain ACK (0xFA) + startup bytes
        if inb(PS2_STATUS) & 0x01 == 0 { break; }
        let _ = inb(PS2_DATA);
    }
}

/// Accumulates the 3-byte PS/2 mouse packet: [flags, dx, dy].
struct Mouse {
    packet: [u8; 3],
    idx: usize,
    x: usize,
    y: usize,
    left_down: bool,
}

impl Mouse {
    const fn new(x: usize, y: usize) -> Self {
        Self { packet: [0; 3], idx: 0, x, y, left_down: false }
    }

    /// Feed one aux byte.  Returns Some((left_click, x, y, moved)) when a
    /// full packet is assembled.  dx/dy are signed two's-complement deltas.
    fn feed(&mut self, byte: u8) -> Option<(bool, usize, usize, bool)> {
        self.packet[self.idx] = byte;
        self.idx += 1;
        if self.idx < 3 {
            return None;
        }
        self.idx = 0;
        let flags = self.packet[0];
        let left = flags & 0x01 != 0;
        let dx = self.packet[1] as i8 as isize;
        let dy = self.packet[2] as i8 as isize;
        // PS/2 Y grows upward; Vintner's canvas grows downward.
        let nx = (self.x as isize + dx).clamp(0, (CANVAS_W - 1) as isize) as usize;
        let ny = (self.y as isize - dy).clamp(0, (CANVAS_H - 1) as isize) as usize;
        let moved = nx != self.x || ny != self.y;
        self.x = nx;
        self.y = ny;
        let click = left && !self.left_down; // rising edge only
        self.left_down = left;
        Some((click, nx, ny, moved))
    }
}

/// Draw a small arrow cursor at canvas coordinates (cx, cy), on top of the
/// desktop.  7=pixel, 0=transparent, 8=shadow.
unsafe fn draw_cursor(fb: &vbe::Framebuffer, ox: usize, oy: usize, cx: usize, cy: usize) {
    const ARROW: [[u8; 7]; 10] = [
        [7, 0, 0, 0, 0, 0, 0],
        [7, 7, 0, 0, 0, 0, 0],
        [7, 8, 7, 0, 0, 0, 0],
        [7, 8, 8, 7, 0, 0, 0],
        [7, 8, 8, 8, 7, 0, 0],
        [7, 8, 8, 8, 8, 7, 0],
        [7, 8, 8, 8, 8, 8, 7],
        [7, 8, 8, 7, 7, 0, 0],
        [7, 8, 7, 0, 0, 0, 0],
        [7, 7, 0, 0, 0, 0, 0],
    ];
    for (row, bits) in ARROW.iter().enumerate() {
        for (col, colour) in bits.iter().enumerate() {
            if *colour == 0 { continue; }
            let _ = fb.put(ox + cx + col, oy + cy + row, *colour);
        }
    }
}

/// Translate one PS/2 scancode (set 1, make code) into a Vintner event.
///
/// QEMU's default keyboard speaks scancode set 1.  We only handle make codes
/// (bit 7 clear); break codes are ignored, so holding a key does not repeat.
/// Unknown keys return None and simply repaint (cheap, keeps the loop simple).
fn scancode_to_event(code: u8) -> Option<vintner::Event> {
    use vintner::{AppId, Event};
    // Function keys: F1..F6 launch the six built-in apps.
    let app = match code {
        0x3B => Some(AppId::Finder),    // F1
        0x3C => Some(AppId::Terminal),  // F2
        0x3D => Some(AppId::Calculator),// F3
        0x3E => Some(AppId::Monitor),   // F4
        0x3F => Some(AppId::Settings),  // F5
        0x40 => Some(AppId::About),     // F6
        _ => None,
    };
    if let Some(app) = app {
        return Some(Event::OpenApp(app));
    }
    if code == 0x01 {
        return Some(Event::ToggleLaunchpad); // Esc
    }
    let byte = match code {
        0x1E => b'a', 0x30 => b'b', 0x2E => b'c', 0x20 => b'd',
        0x12 => b'e', 0x21 => b'f', 0x22 => b'g', 0x23 => b'h',
        0x17 => b'i', 0x24 => b'j', 0x25 => b'k', 0x26 => b'l',
        0x32 => b'm', 0x31 => b'n', 0x18 => b'o', 0x19 => b'p',
        0x10 => b'q', 0x13 => b'r', 0x1F => b's', 0x14 => b't',
        0x16 => b'u', 0x2F => b'v', 0x11 => b'w', 0x2D => b'x',
        0x15 => b'y', 0x2C => b'z',
        0x02..=0x0A => b'1' + code - 0x02,   // 1..9
        0x0B => b'0',                        // 0
        0x39 => b' ',        // space
        0x1C => b'\n',       // enter
        0x0E => 0x08,        // backspace (AppState treats 0x08 as erase)
        _ => return None,
    };
    if byte == 0 {
        return None;
    }
    Some(Event::Key(byte))
}

/// Boot an interactive Vintner session into the VBE framebuffer and drive it
/// with a polled PS/2 keyboard loop.  Called from `rust_main` under the
/// `vbe_desktop` feature only.
pub fn run() -> ! {
    println!();
    println!("[vbe]  reading stage-1 framebuffer parameters...");

    let info = unsafe { vbe::read_params() };
    let info = match info {
        Some(i) => i,
        None => {
            println!("[vbe]  no VBE handshake (bad magic) — desktop unavailable");
            println!("[vbe]  boot the dual-mode ISO: mise run run-iso");
            halt()
        }
    };

    println!("[vbe]  lfb={:#010x} {}x{} pitch={}",
             info.lfb, info.width, info.height, info.pitch);

    if info.width < CANVAS_W || info.height < CANVAS_H {
        println!("[vbe]  framebuffer too small for the {}x{} canvas",
                 CANVAS_W, CANVAS_H);
        halt()
    }

    let fb = vbe::Framebuffer::new(info);
    let ox = (info.width - CANVAS_W) / 2;
    let oy = (info.height - CANVAS_H) / 2;

    // Paint the area outside the desktop first with a wallpaper colour, so
    // the centred canvas reads as a screen rather than a floating rectangle.
    unsafe { fb.fill(0, 0, info.width, info.height, 0x01 /* blue */); }

    let mut shell = vintner::Shell::new();
    shell.boot();
    shell.handle(vintner::Event::Launch {
        title: b"Malus",
        body: 0x00,
    });
    shell.handle(vintner::Event::Tick);

    unsafe { init_ps2_mouse(); }
    let mut mouse = Mouse::new(CANVAS_W / 2, CANVAS_H / 2);

    println!("[vbe]  desktop painted: windows={} focused={:?}",
             shell.window_count(), shell.focused());
    println!("[vbe]  framebuffer live at {:#010x}", info.lfb);
    println!("[vbe]  keys: a-z/0-9 type | Esc Launchpad | F1..F6 open apps");
    println!("[vbe]  mouse: move to hover, left-click to activate | PS/2 stream mode");
    println!("[vbe]  F1 Finder F2 Terminal F3 Calc F4 Monitor F5 Settings F6 About");
    println!("[vbe]  interactive loop ready — mouse + keyboard live");

    // Full repaint: wallpaper -> Vintner desktop -> cursor on top.
    unsafe { fb.fill(0, 0, info.width, info.height, 0x01); }
    shell.paint(|x, y, colour| {
        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
    });
    unsafe { draw_cursor(&fb, ox, oy, mouse.x, mouse.y); }

    // Polled PS/2 loop.  The 8042 status byte tells us whether the next byte
    // on 0x60 came from the keyboard (bit5=0) or the mouse (bit5=1).  No IRQ,
    // no PIC reprogramming; busy-poll with `pause` since there is no timer.
    loop {
        let status = unsafe { inb(PS2_STATUS) };
        if status & 0x01 != 0 {
            let byte = unsafe { inb(PS2_DATA) };
            if status & 0x20 != 0 {
                // --- mouse: accumulate a 3-byte motion packet ---
                if let Some((click, mx, my, moved)) = mouse.feed(byte) {
                    if moved {
                        shell.hover(mx, my);
                    }
                    if click {
                        shell.handle(vintner::Event::Click(mx, my));
                    }
                    if moved || click {
                        shell.handle(vintner::Event::Tick);
                        unsafe { fb.fill(0, 0, info.width, info.height, 0x01); }
                        shell.paint(|x, y, colour| {
                            let _ = unsafe { fb.put(x + ox, y + oy, colour) };
                        });
                        unsafe { draw_cursor(&fb, ox, oy, mouse.x, mouse.y); }
                    }
                }
            } else if byte & 0x80 == 0 {
                // --- keyboard: make code only, ignore key-up ---
                if let Some(ev) = scancode_to_event(byte) {
                    shell.handle(ev);
                    shell.handle(vintner::Event::Tick);
                    unsafe { fb.fill(0, 0, info.width, info.height, 0x01); }
                    shell.paint(|x, y, colour| {
                        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
                    });
                    unsafe { draw_cursor(&fb, ox, oy, mouse.x, mouse.y); }
                }
            }
        } else {
            core::hint::spin_loop();
        }
    }
}

/// Read back a written pixel (VBE LFB is readable RAM).
unsafe fn pixel(fb: &vbe::Framebuffer, x: usize, y: usize) -> Option<u8> {
    let off = fb.offset(x, y)?;
    Some((fb.info.lfb as *const u8).add(off).read_volatile())
}
