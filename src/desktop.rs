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

    // The only bridge from app policy to hardware: Vintner emits virtual
    // pixels, the kernel offsets them into the real framebuffer.
    shell.paint(|x, y, colour| {
        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
    });

    println!("[vbe]  desktop painted: windows={} focused={:?}",
             shell.window_count(), shell.focused());
    println!("[vbe]  framebuffer live at {:#010x}", info.lfb);
    println!("[vbe]  keys: a-z/0-9 type | Esc Launchpad | F1..F6 open apps");
    println!("[vbe]  F1 Finder F2 Terminal F3 Calc F4 Monitor F5 Settings F6 About");
    println!("[vbe]  interactive loop ready — try typing in the Terminal window");

    // Full repaint: clear the canvas to wallpaper, then let Vintner redraw.
    // We only touch the 320x200 canvas; the blue surround stays intact.
    unsafe { fb.fill(ox, oy, CANVAS_W, CANVAS_H, 0x01); }
    shell.paint(|x, y, colour| {
        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
    });

    // Polled keyboard loop.  No IRQ, no PIC reprogramming: read the 8042
    // status port, drain a make code, translate, dispatch, repaint.  When
    // idle, `hlt` parks the CPU until the next interrupt wakes it.
    loop {
        let status = unsafe { inb(PS2_STATUS) };
        if status & 0x01 != 0 {
            let code = unsafe { inb(PS2_DATA) };
            if code & 0x80 == 0 {
                // make code only; ignore key-up to avoid double input
                if let Some(ev) = scancode_to_event(code) {
                    shell.handle(ev);
                    shell.handle(vintner::Event::Tick);
                    unsafe { fb.fill(ox, oy, CANVAS_W, CANVAS_H, 0x01); }
                    shell.paint(|x, y, colour| {
                        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
                    });
                }
            }
        } else {
            // Do NOT `hlt` here: the desktop feature never unmasks IRQ1 and
            // has no timer running, so an interrupt-gated sleep would never
            // wake to notice a keypress.  Busy-poll with `pause` instead.
            core::hint::spin_loop();
        }
    }
}

/// Read back a written pixel (VBE LFB is readable RAM).
unsafe fn pixel(fb: &vbe::Framebuffer, x: usize, y: usize) -> Option<u8> {
    let off = fb.offset(x, y)?;
    Some((fb.info.lfb as *const u8).add(off).read_volatile())
}
