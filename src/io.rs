// SPDX-License-Identifier: GPL-3.0-only
//! Console: COM1 serial + VGA text buffer.
//!
//! Two sinks on purpose.  The serial line carries the boot transcript to
//! whatever is listening; the frame buffer is what a human sees on a real
//! screen.  Both are driven by the same `write_str`, so the boot banner
//! cannot drift between them.

use core::fmt::{self, Write};

const COM1: u16 = 0x3F8;
const VGA: *mut u8 = 0xB8000 as *mut u8;
const VGA_COLS: usize = 80;
const VGA_ROWS: usize = 25;

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack));
}

#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack));
    value
}

static mut CURSOR: usize = 0;

fn vga_put(byte: u8, colour: u8) {
    unsafe {
        let mut pos = CURSOR;
        if byte == b'\n' {
            pos = (pos / VGA_COLS + 1) * VGA_COLS;
        } else {
            if pos >= VGA_COLS * VGA_ROWS {
                pos = 0;
            }
            VGA.add(pos * 2).write_volatile(byte);
            VGA.add(pos * 2 + 1).write_volatile(colour);
            pos += 1;
        }
        CURSOR = pos;
    }
}

fn serial_put(byte: u8) {
    unsafe {
        // Wait until the transmit holding register is empty.
        let mut spins = 0u32;
        while (inb(COM1 + 5) & 0x20) == 0 && spins < 0x10000 {
            spins += 1;
        }
        outb(COM1, byte);
    }
}

/// Initialise COM1: 115200 8N1, FIFO on.
pub fn console_init() {
    unsafe {
        outb(COM1 + 1, 0x00); // interrupts off
        outb(COM1 + 3, 0x80); // DLAB
        outb(COM1 + 0, 0x01); // divisor lo  (115200)
        outb(COM1 + 1, 0x00); // divisor hi
        outb(COM1 + 3, 0x03); // 8N1
        outb(COM1 + 2, 0xC7); // FIFO + clear, 14-byte threshold
        outb(COM1 + 4, 0x0B); // IRQ enable, RTS/DSR
        CURSOR = 0;
        // Blank the frame buffer so stale firmware text never survives.
        let mut i = 0;
        while i < VGA_COLS * VGA_ROWS {
            VGA.add(i * 2).write_volatile(b' ');
            VGA.add(i * 2 + 1).write_volatile(0x07);
            i += 1;
        }
    }
}

pub struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            serial_put(b);
            vga_put(b, 0x0B); // bright cyan on black
        }
        Ok(())
    }
}

/// Poll COM1 for an incoming byte.  Returns None when no data is waiting;
/// never blocks and never touches interrupts, so it is safe from a syscall
/// handler running with IF cleared.
pub fn serial_try_get() -> Option<u8> {
    unsafe {
        // Line Status Register bit 0 = Data Ready.
        if inb(COM1 + 5) & 1 != 0 {
            Some(inb(COM1))
        } else {
            None
        }
    }
}

/// Raw serial output for interrupt context: no formatting machinery, no
/// allocation, no VGA.  Safe to call with interrupts disabled.
pub fn raw_byte(b: u8) {
    serial_put(b);
}

pub fn raw_str(s: &str) {
    for &b in s.as_bytes() {
        serial_put(b);
    }
}

pub fn raw_bytes(bytes: &[u8]) {
    for &b in bytes {
        serial_put(b);
    }
}

pub fn raw_u64(mut value: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if value == 0 {
        i -= 1;
        buf[i] = b'0';
    }
    while value > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    raw_str(core::str::from_utf8(&buf[i..]).unwrap_or("?"));
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::io::Console, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::io::Console, $($arg)*);
    }};
}
