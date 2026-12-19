// SPDX-License-Identifier: GPL-3.0-only
//! # Input core — host-testable byte queue + scancode decoder
//!
//! The ring-3 desktop used to busy-poll the 8042 and decode in place.  Every
//! byte that arrived during a full-screen repaint was lost, because the
//! 8042 has a one-byte output buffer and the second byte overwrites the
//! first.  The fix splits the work in two:
//!
//! * an interrupt handler (or a tight poll) pushes raw bytes into a fixed
//!   SPSC ring — `ByteQueue::push` never blocks and never allocates;
//! * the main loop drains bytes through `ScancodeDecoder`, which turns PS/2
//!   set-1 scan codes into `Key` events, including two-byte `E0` escapes.
//!
//! Keeping the queue and decoder free of hardware access lets `rustc --test`
//! prove the byte-loss case and the escape-sequence case on the host.

/// Fixed-capacity single-producer/single-consumer byte ring.
///
/// Capacity is `N` usable bytes (one slot is reserved to distinguish full
/// from empty).  Power-of-two capacity is enforced so indices mask instead
/// of divide — important in an interrupt handler.
pub struct ByteQueue<const N: usize> {
    buf: [u8; N],
    head: usize, // read index
    tail: usize, // write index
    dropped: usize,
}

impl<const N: usize> ByteQueue<N> {
    pub const fn new() -> Self {
        assert!(N.is_power_of_two() && N >= 2, "capacity must be a power of two >= 2");
        Self { buf: [0; N], head: 0, tail: 0, dropped: 0 }
    }

    /// Push one byte.  Returns `false` when full, counting the drop so a
    /// caller can observe overflow instead of silently losing data.
    pub fn push(&mut self, byte: u8) -> bool {
        let next = (self.tail + 1) & (N - 1);
        if next == self.head {
            self.dropped += 1;
            return false;
        }
        self.buf[self.tail] = byte;
        self.tail = next;
        true
    }

    pub fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            return None;
        }
        let byte = self.buf[self.head];
        self.head = (self.head + 1) & (N - 1);
        Some(byte)
    }

    pub fn is_empty(&self) -> bool { self.head == self.tail }
    pub fn len(&self) -> usize { (self.tail + N - self.head) & (N - 1) }
    pub fn dropped(&self) -> usize { self.dropped }
}

/// A decoded key event.  `char` is a printable/control byte the shell can
/// feed directly; `Special` covers keys that need shell-level action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(u8),
    Enter,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    F(u8),       // 1..=8 (F7/F8 cycle workspaces)
    /// Ctrl + digit 1..4 — switch to that workspace (0-based in the shell).
    Workspace(u8),
    /// Ctrl + Z — undo the last window close.
    Undo,
    ToggleLaunchpad,
    Unknown(u8), // raw make code, kept for diagnostics
}

/// PS/2 set-1 decoder with `E0` extended-prefix support.
///
/// Only make codes are emitted; break codes (bit 7 set) are ignored so a
/// held key does not repeat.  `0xE0` switches to the extended table for the
/// next byte; an unknown extended code yields `Unknown` rather than
/// desynchronising the stream.
pub struct ScancodeDecoder {
    extended: bool,
    /// Left Ctrl make/break (0x1D/0x9D).  Held Ctrl turns digit keys into
    /// workspace switches / undo; the state is cleared on the matching break
    /// code so a stuck modifier cannot swallow ordinary typing.
    ctrl: bool,
}

impl ScancodeDecoder {
    pub const fn new() -> Self { Self { extended: false, ctrl: false } }

    /// Feed one raw byte; return a `Key` only when a full code is decoded.
    pub fn feed(&mut self, byte: u8) -> Option<Key> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        if byte & 0x80 != 0 {
            // Break code: ignore, but track Ctrl release and end any E0 prefix.
            let code = byte & 0x7F;
            if code == 0x1D {
                self.ctrl = false;
            }
            self.extended = false;
            return None;
        }
        if self.extended {
            self.extended = false;
            return Some(match byte {
                0x1C => Key::Enter,      // keypad enter
                // Main arrow cluster emits E0-prefixed codes.
                0x48 => Key::Up,
                0x50 => Key::Down,
                0x4B => Key::Left,
                0x4D => Key::Right,
                _ => Key::Unknown(byte),
            });
        }
        // Left Ctrl make (0x1D) — no key event, just modifier state.
        if byte == 0x1D {
            self.ctrl = true;
            return None;
        }
        // Ctrl + 1..4 (0x02..=0x05) becomes a workspace switch, so the digit
        // is never also typed into the focused app's input line.
        if self.ctrl && (0x02..=0x05).contains(&byte) {
            return Some(Key::Workspace(byte - 0x02 + 1));
        }
        // Ctrl+Z must never also type 'z' into the focused app.
        if self.ctrl && byte == 0x2C {
            return Some(Key::Undo);
        }
        Some(Self::decode_set1(byte))
    }

    fn decode_set1(code: u8) -> Key {
        use Key::*;
        match code {
            0x01 => Escape,
            0x1C => Enter,
            0x0E => Backspace,
            // Keypad arrows with NumLock off send bare set-1 codes too; some
            // emulated keyboards emit these without the E0 prefix.
            0x48 => Up,
            0x50 => Down,
            0x4B => Left,
            0x4D => Right,
            0x3B..=0x42 => F(code - 0x3B + 1), // F1..F8; F7/F8 cycle workspaces
            // Letters, lowercase (shift is not tracked; shell is case-insensitive
            // for commands and this keeps the decoder stateless).
            0x1E => Char(b'a'), 0x30 => Char(b'b'), 0x2E => Char(b'c'),
            0x20 => Char(b'd'), 0x12 => Char(b'e'), 0x21 => Char(b'f'),
            0x22 => Char(b'g'), 0x23 => Char(b'h'), 0x17 => Char(b'i'),
            0x24 => Char(b'j'), 0x25 => Char(b'k'), 0x26 => Char(b'l'),
            0x32 => Char(b'm'), 0x31 => Char(b'n'), 0x18 => Char(b'o'),
            0x19 => Char(b'p'), 0x10 => Char(b'q'), 0x13 => Char(b'r'),
            0x1F => Char(b's'), 0x14 => Char(b't'), 0x16 => Char(b'u'),
            0x2F => Char(b'v'), 0x11 => Char(b'w'), 0x2D => Char(b'x'),
            0x15 => Char(b'y'), 0x2C => Char(b'z'),
            0x02..=0x0A => Char(b'1' + code - 0x02), // '1'..'9'
            0x0B => Char(b'0'),
            0x39 => Char(b' '),
            other => Unknown(other),
        }
    }
}

/// PS/2 mouse stream-mode packet: three bytes — flags, dx, dy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePacket {
    pub left: bool,
    pub right: bool,
    pub dx: i8,
    pub dy: i8,
}

/// Accumulates mouse bytes into packets.  Resynchronises on an invalid
/// first byte (bit 3 must be set in stream mode) so a dropped byte does not
/// permanently corrupt the stream.
pub struct MouseDecoder {
    bytes: [u8; 3],
    at: usize,
}

impl MouseDecoder {
    pub const fn new() -> Self { Self { bytes: [0; 3], at: 0 } }

    pub fn feed(&mut self, byte: u8) -> Option<MousePacket> {
        if self.at == 0 && byte & 0x08 == 0 {
            return None; // not a packet header; wait for sync
        }
        self.bytes[self.at] = byte;
        self.at += 1;
        if self.at == 3 {
            self.at = 0;
            let flags = self.bytes[0];
            return Some(MousePacket {
                left: flags & 0x01 != 0,
                right: flags & 0x02 != 0,
                dx: self.bytes[1] as i8,
                dy: self.bytes[2] as i8,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_fifo_order() {
        let mut q = ByteQueue::<4>::new();
        assert!(q.is_empty());
        assert!(q.push(1));
        assert!(q.push(2));
        assert!(q.push(3));
        assert_eq!(q.len(), 3);
        assert_eq!(q.pop(), Some(1));
        assert_eq!(q.pop(), Some(2));
        assert!(q.push(4));
        assert_eq!(q.pop(), Some(3));
        assert_eq!(q.pop(), Some(4));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn queue_wraparound_and_capacity() {
        // Capacity 4 => 3 usable slots.
        let mut q = ByteQueue::<4>::new();
        assert!(q.push(10));
        assert!(q.push(20));
        assert!(q.push(30));
        assert!(!q.push(40), "fourth byte must be refused");
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.pop(), Some(10));
        assert!(q.push(40));
        assert_eq!(q.pop(), Some(20));
        assert_eq!(q.pop(), Some(30));
        assert_eq!(q.pop(), Some(40));
    }

    #[test]
    fn decoder_basic_keys() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x1E), Some(Key::Char(b'a')));
        assert_eq!(d.feed(0x1C), Some(Key::Enter));
        assert_eq!(d.feed(0x0E), Some(Key::Backspace));
        assert_eq!(d.feed(0x01), Some(Key::Escape));
        assert_eq!(d.feed(0x39), Some(Key::Char(b' ')));
    }

    #[test]
    fn decoder_break_codes_ignored() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x9E), None); // 'a' break
        assert_eq!(d.feed(0x1E), Some(Key::Char(b'a')));
        assert_eq!(d.feed(0x9C), None); // enter break
    }

    #[test]
    fn decoder_e0_enter_is_enter_not_char() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0xE0), None);
        assert_eq!(d.feed(0x1C), Some(Key::Enter));
    }

    #[test]
    fn decoder_function_keys() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x3B), Some(Key::F(1)));
        assert_eq!(d.feed(0x40), Some(Key::F(6)));
        assert_eq!(d.feed(0x41), Some(Key::F(7)));
        assert_eq!(d.feed(0x42), Some(Key::F(8)));
    }

    #[test]
    fn decoder_ctrl_digit_is_workspace_not_text() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x1D), None); // Ctrl make
        assert_eq!(d.feed(0x02), Some(Key::Workspace(1)));
        assert_eq!(d.feed(0x05), Some(Key::Workspace(4)));
        assert_eq!(d.feed(0x06), Some(Key::Char(b'5')), "Ctrl+5 is just 5 (no ws 5)");
        assert_eq!(d.feed(0x9D), None); // Ctrl break
        // After release, digits are ordinary characters again.
        assert_eq!(d.feed(0x02), Some(Key::Char(b'1')));
    }

    #[test]
    fn ctrl_state_clears_on_break_so_it_cannot_stick() {
        let mut d = ScancodeDecoder::new();
        d.feed(0x1D);                              // Ctrl down
        assert_eq!(d.feed(0x02), Some(Key::Workspace(1)));
        assert_eq!(d.feed(0x82), None);            // '2' break — Ctrl still held
        assert_eq!(d.feed(0x03), Some(Key::Workspace(2)));
        d.feed(0x9D);                              // Ctrl up
        assert_eq!(d.feed(0x03), Some(Key::Char(b'2')));
    }

    #[test]
    fn decoder_ctrl_z_is_undo_not_a_typed_letter() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x1D), None); // Ctrl make
        assert_eq!(d.feed(0x2C), Some(Key::Undo));
        assert_eq!(d.feed(0x2C), Some(Key::Undo), "repeatable while held");
        assert_eq!(d.feed(0x9D), None); // Ctrl break
        assert_eq!(d.feed(0x2C), Some(Key::Char(b'z')), "plain z still types");
    }

    #[test]
    fn decoder_arrows_bare_and_e0() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x48), Some(Key::Up));
        assert_eq!(d.feed(0x50), Some(Key::Down));
        assert_eq!(d.feed(0x4B), Some(Key::Left));
        assert_eq!(d.feed(0x4D), Some(Key::Right));
        // Extended-prefix form from the main arrow cluster.
        assert_eq!(d.feed(0xE0), None);
        assert_eq!(d.feed(0x48), Some(Key::Up));
        assert_eq!(d.feed(0xE0), None);
        assert_eq!(d.feed(0x50), Some(Key::Down));
    }

    #[test]
    fn decoder_digits() {
        let mut d = ScancodeDecoder::new();
        assert_eq!(d.feed(0x02), Some(Key::Char(b'1')));
        assert_eq!(d.feed(0x0A), Some(Key::Char(b'9')));
        assert_eq!(d.feed(0x0B), Some(Key::Char(b'0')));
    }

    #[test]
    fn byte_loss_scenario_bytes_survive_repaint() {
        // The old bug: 'l','s' arrive while the CPU repaints.  Queue them
        // immediately and decode later — both survive.
        let mut q = ByteQueue::<8>::new();
        q.push(0x26); // l
        q.push(0x1F); // s
        // ... repaint happens here, no decoding ...
        let mut d = ScancodeDecoder::new();
        let mut keys = [Key::Unknown(0); 2];
        let mut i = 0;
        while let Some(b) = q.pop() {
            if let Some(k) = d.feed(b) {
                keys[i] = k;
                i += 1;
            }
        }
        assert_eq!(keys, [Key::Char(b'l'), Key::Char(b's')]);
    }

    #[test]
    fn mouse_packet_and_resync() {
        let mut m = MouseDecoder::new();
        assert_eq!(m.feed(0x08), None); // header, no buttons, no overflow
        assert_eq!(m.feed(0x05), None); // dx=5
        assert_eq!(m.feed(0xFA), Some(MousePacket {
            left: false, right: false, dx: 5, dy: -6,
        }));
        // A stray byte without bit 3 is ignored until a valid header.
        assert_eq!(m.feed(0x00), None);
        assert_eq!(m.feed(0x09), None); // header + left button
        assert_eq!(m.feed(0x01), None);
        assert_eq!(m.feed(0x00), Some(MousePacket {
            left: true, right: false, dx: 1, dy: 0,
        }));
    }
}
