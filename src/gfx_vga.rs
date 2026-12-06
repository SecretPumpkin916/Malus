// SPDX-License-Identifier: GPL-3.0-only
//! # VGA graphics backend — mode 13h (320x200x256)
//!
//! We arrive in 32-bit protected mode with no BIOS real-mode service, so
//! VBE (int 0x10) is unavailable.  VGA mode 13h is different: it is set by
//! writing the CRT controller registers directly over I/O ports, which
//! works from protected mode.  The linear framebuffer lives at 0xA0000.
//!
//! EXPERIMENTAL: framebuffer writes are verified (screendump shows the
//! correct colours) but QEMU currently renders vertical stripes — the VGA
//! timing/plane configuration is not final.  Do not treat the desktop as
//! production-ready.  A future VESA linear framebuffer backend would avoid
//! the plane issue entirely.

use crate::gfx_core::{Canvas, Desktop, Rect, colour};

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 200;
pub const FB: usize = 0xA0000;

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                     options(nomem, nostack, preserves_flags));
}

/// Program the VGA sequencer, graphics and CRT controller for mode 13h.
/// Port sequence follows the standard VGA mode-13h register set; no BIOS
/// call and no real mode are involved.
pub unsafe fn set_mode_13h() {
    // Attribute controller flip-flop reset: read 0x3DA to make 0x3C0 accept
    // index writes.  Skipping this is the classic "blank screen" bug.
    let _ = inb(0x3DA);

    // Misc output: 25 MHz, colour graphics, enable RAM.
    outb(0x3C2, 0x63);

    // Sequencer.
    outb(0x3C4, 0x00); outb(0x3C5, 0x01); // reset
    outb(0x3C4, 0x01); outb(0x3C5, 0x0F); // clocks on
    outb(0x3C4, 0x02); outb(0x3C5, 0x03); // plane mask
    outb(0x3C4, 0x03); outb(0x3C5, 0x00);
    outb(0x3C4, 0x04); outb(0x3C5, 0x06); // chain-4 + extended memory
    outb(0x3C4, 0x00); outb(0x3C5, 0x03); // end reset

    // CRTC: unlock first.
    outb(0x3D4, 0x11);
    let unlock = inb(0x3D5) & 0x7F;
    outb(0x3D5, unlock);
    const CRTC: [(u8, u8); 25] = [
        (0x00, 0x5F), (0x01, 0x4F), (0x02, 0x4F), (0x03, 0x8F),
        (0x04, 0x4F), (0x05, 0x96), (0x06, 0xB9), (0x07, 0x3E),
        (0x08, 0x00), (0x09, 0x3F), (0x0A, 0x00), (0x0B, 0x00),
        (0x0C, 0x00), (0x0D, 0x00), (0x0E, 0x00), (0x0F, 0x00),
        (0x10, 0x00), (0x11, 0x1F), (0x12, 0x00), (0x13, 0x40),
        (0x14, 0x00), (0x15, 0x00), (0x16, 0xBC), (0x17, 0x03),
        (0x18, 0xFF),
    ];
    for &(reg, val) in CRTC.iter() { outb(0x3D4, reg); outb(0x3D5, val); }

    // Graphics controller: graphics mode, chain-4, FB at 0xA0000.
    const GC: [(u8, u8); 9] = [
        (0x00, 0x00), (0x01, 0x00), (0x02, 0x00), (0x03, 0x00),
        (0x04, 0x00), (0x05, 0x40), (0x06, 0x05), (0x07, 0x0F),
        (0x08, 0xFF),
    ];
    for &(reg, val) in GC.iter() { outb(0x3CE, reg); outb(0x3CF, val); }

    // Attribute controller: identity palette, all planes, graphics mode.
    let _ = inb(0x3DA); // reset flip-flop again
    outb(0x3C0, 0x10); outb(0x3C0, 0x41);
    outb(0x3C0, 0x11); outb(0x3C0, 0x00);
    outb(0x3C0, 0x12); outb(0x3C0, 0x0F);
    for i in 0..16u8 { outb(0x3C0, i); outb(0x3C0, i); }
    outb(0x3C0, 0x20); // enable palette
}
#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    core::arch::asm!("in al, dx", out("al") v, in("dx") port,
                     options(nomem, nostack, preserves_flags));
    v
}

/// Paint a desktop into the real framebuffer.  The caller owns `desktop`;
/// the backend only translates its policy into pixel writes.
pub unsafe fn paint(desktop: &mut Desktop) {
    let fb = core::ptr::slice_from_raw_parts_mut(FB as *mut u8, WIDTH * HEIGHT);
    let mut canvas = match Canvas::new(&mut *fb, WIDTH, HEIGHT) {
        Some(c) => c,
        None => return,
    };
    canvas.fill(desktop.wallpaper);
    let _ = desktop.paint(|x, y, c| { let _ = canvas.put(x, y, c); });
}

/// Minimal boot splash: a bordered panel with a solid body, drawn directly
/// without a Desktop — used to prove the framebuffer is live before the
/// window manager is initialised.
pub unsafe fn splash() {
    let fb = core::ptr::slice_from_raw_parts_mut(FB as *mut u8, WIDTH * HEIGHT);
    let mut canvas = match Canvas::new(&mut *fb, WIDTH, HEIGHT) {
        Some(c) => c,
        None => return,
    };
    canvas.fill(colour::BLUE);
    let _ = canvas.rect(Rect::new(20, 20, 280, 160), colour::WHITE);
    let _ = canvas.rect(Rect::new(24, 24, 272, 152), colour::BLACK);
    canvas.line(40, 60, 280, 60, colour::LIGHT_CYAN);
    canvas.line(40, 140, 280, 140, colour::LIGHT_CYAN);
}
