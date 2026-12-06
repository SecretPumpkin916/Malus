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

use crate::{halt, io, println, vbe};

/// Vintner's logical canvas.  The real VBE mode is larger; we centre this
/// canvas on screen so the exact same desktop the host preview renders
/// appears on hardware.
const CANVAS_W: usize = 320;
const CANVAS_H: usize = 200;

/// Boot a small Vintner session into the VBE framebuffer, then park.
/// Called from `rust_main` under the `vbe_desktop` feature only.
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
    // pixels, the kernel offsets them into the real framebuffer.  Cider's
    // geometry already handles the pitch-vs-width distinction inside fb.
    shell.paint(|x, y, colour| {
        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
    });

    println!("[vbe]  desktop painted: windows={} focused={:?}",
             shell.window_count(), shell.focused());
    println!("[vbe]  framebuffer live at {:#010x}", info.lfb);

    // Print a few sentinel bytes so a serial transcript can prove the sink
    // ran even when the screenshot capture is unavailable.
    for (x, y, c) in [(0usize, 0usize, 0u8), (319, 0, 1), (0, 199, 2), (319, 199, 3)] {
        if let Some(v) = unsafe { pixel(&fb, x + ox, y + oy) } {
            if v == c {
                io::raw_str(".");
            }
        }
    }
    io::raw_str("\n");

    halt()
}

/// Read back a written pixel (VBE LFB is readable RAM).
unsafe fn pixel(fb: &vbe::Framebuffer, x: usize, y: usize) -> Option<u8> {
    let off = fb.offset(x, y)?;
    Some((fb.info.lfb as *const u8).add(off).read_volatile())
}
