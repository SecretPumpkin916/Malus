// SPDX-License-Identifier: GPL-3.0-only
//! # Graphics core — framebuffer primitives, host-testable
//!
//! A tiny 8-bit indexed framebuffer with drawing primitives and a window
//! manager.  No hardware, no allocator: the same source runs in host tests
//! against a Vec buffer and in the kernel against VGA memory at 0xA0000.
//!
//! The desktop model: a wallpaper colour, a title bar ("taskbar") at the top,
//! and overlapping windows with focus/Z-order.  This is the policy layer for
//! a real display backend — mode 13h today, higher VESA modes later.

pub const MAX_WINDOWS: usize = 8;
pub const BAR_H: usize = 12;
pub const TITLE_H: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { BadWindow, Full, Clipped, BadCoord }

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: usize, pub y: usize, pub w: usize, pub h: usize,
}

impl Rect {
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }
    #[inline]
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Colour palette indices (VGA 256-colour defaults we rely on).
pub mod colour {
    pub const BLACK: u8 = 0;
    pub const BLUE: u8 = 1;
    pub const GREEN: u8 = 2;
    pub const CYAN: u8 = 3;
    pub const RED: u8 = 4;
    pub const MAGENTA: u8 = 5;
    pub const BROWN: u8 = 6;
    pub const WHITE: u8 = 7;
    pub const GRAY: u8 = 8;
    pub const LIGHT_BLUE: u8 = 9;
    pub const LIGHT_GREEN: u8 = 10;
    pub const LIGHT_CYAN: u8 = 11;
    pub const LIGHT_RED: u8 = 12;
    pub const LIGHT_MAGENTA: u8 = 13;
    pub const YELLOW: u8 = 14;
    pub const BRIGHT: u8 = 15;
}

/// A canvas over a caller-owned byte buffer, one byte per pixel.
pub struct Canvas<'a> {
    pub buf: &'a mut [u8],
    pub width: usize,
    pub height: usize,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u8], width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 || buf.len() < width * height { return None; }
        Some(Self { buf, width, height })
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, c: u8) -> Result<(), Error> {
        if x >= self.width || y >= self.height { return Err(Error::BadCoord); }
        self.buf[y * self.width + x] = c;
        Ok(())
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> Option<u8> {
        if x >= self.width || y >= self.height { return None; }
        Some(self.buf[y * self.width + x])
    }

    pub fn fill(&mut self, c: u8) {
        for b in self.buf[..self.width * self.height].iter_mut() { *b = c; }
    }

    pub fn rect(&mut self, r: Rect, c: u8) -> Result<(), Error> {
        if r.x + r.w > self.width || r.y + r.h > self.height { return Err(Error::Clipped); }
        for y in r.y..r.y + r.h {
            let off = y * self.width + r.x;
            self.buf[off..off + r.w].fill(c);
        }
        Ok(())
    }

    /// Bresenham line — used for window borders and future icons.
    pub fn line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, c: u8) {
        let mut x = x0; let mut y = y0;
        let dx = (x1 - x0).abs(); let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
                let _ = self.put(x as usize, y as usize, c);
            }
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinState { Normal, Minimized }

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub id: u32,
    pub title: [u8; 16],
    pub title_len: u8,
    pub area: Rect,
    pub state: WinState,
    pub body: u8,
}

impl Window {
    pub fn new(id: u32, title: &[u8], area: Rect, body: u8) -> Self {
        let mut t = [0u8; 16];
        let n = title.len().min(16);
        t[..n].copy_from_slice(&title[..n]);
        Self { id, title: t, title_len: n as u8, area,
               state: WinState::Normal, body }
    }
}

#[derive(Debug)]
pub struct Desktop {
    pub windows: [Option<Window>; MAX_WINDOWS],
    pub count: usize,
    pub focused: Option<u32>,
    pub next_id: u32,
    pub bar: u8,
    pub wallpaper: u8,
    pub draws: u64,
    pub focuses: u64,
}

impl Desktop {
    pub const fn new() -> Self {
        Self { windows: [None; MAX_WINDOWS], count: 0, focused: None,
               next_id: 1, bar: colour::BLUE, wallpaper: colour::CYAN,
               draws: 0, focuses: 0 }
    }

    pub fn open(&mut self, title: &[u8], area: Rect, body: u8) -> Result<u32, Error> {
        if self.count >= MAX_WINDOWS { return Err(Error::Full); }
        let id = self.next_id;
        self.next_id += 1;
        for slot in self.windows.iter_mut() {
            if slot.is_none() {
                *slot = Some(Window::new(id, title, area, body));
                self.count += 1;
                self.focused = Some(id);
                self.focuses += 1;
                return Ok(id);
            }
        }
        Err(Error::Full)
    }

    pub fn close(&mut self, id: u32) -> Result<(), Error> {
        for slot in self.windows.iter_mut() {
            if let Some(w) = slot {
                if w.id == id {
                    *slot = None;
                    self.count -= 1;
                    if self.focused == Some(id) { self.focused = None; }
                    return Ok(());
                }
            }
        }
        Err(Error::BadWindow)
    }

    pub fn focus(&mut self, id: u32) -> Result<(), Error> {
        if self.get(id).is_none() { return Err(Error::BadWindow); }
        self.focused = Some(id);
        self.focuses += 1;
        Ok(())
    }

    pub fn get(&self, id: u32) -> Option<&Window> {
        self.windows.iter().flatten().find(|w| w.id == id)
    }

    /// Bring a window to the front by swapping it into the last slot.
    pub fn raise(&mut self, id: u32) -> Result<(), Error> {
        let mut found = None;
        for i in 0..MAX_WINDOWS {
            if let Some(w) = &self.windows[i] {
                if w.id == id { found = Some(i); break; }
            }
        }
        let i = found.ok_or(Error::BadWindow)?;
        let mut last = MAX_WINDOWS - 1;
        while last > 0 && self.windows[last].is_none() { last -= 1; }
        if i != last { self.windows.swap(i, last); }
        self.focus(id)
    }

    pub fn minimise(&mut self, id: u32) -> Result<(), Error> {
        let w = self.windows.iter_mut().flatten().find(|w| w.id == id)
            .ok_or(Error::BadWindow)?;
        w.state = WinState::Minimized;
        Ok(())
    }

    /// Hit-test the topmost window at a point.  Iterates back-to-front so
    /// overlapping windows resolve to the one visually on top.
    pub fn hit(&self, x: usize, y: usize) -> Option<u32> {
        for w in self.windows.iter().flatten().rev() {
            if w.state == WinState::Normal && w.area.contains(x, y) {
                return Some(w.id);
            }
        }
        None
    }

    /// Full repaint: wallpaper, top bar, then windows back-to-front.
    pub fn paint<C: FnMut(usize, usize, u8)>(&mut self, mut put: C) -> Result<(), Error> {
        put(0, 0, self.wallpaper);
        for w in self.windows.iter().flatten() {
            if w.state == WinState::Minimized { continue; }
            let r = w.area;
            let focused = self.focused == Some(w.id);
            let title_col = if focused { colour::LIGHT_RED } else { colour::GRAY };
            let border = if focused { colour::BRIGHT } else { colour::WHITE };
            for x in r.x..r.x + r.w {
                put(x, r.y, border);
                if r.h > 1 { put(x, r.y + r.h - 1, border); }
            }
            for y in r.y..r.y + r.h {
                put(r.x, y, border);
                if r.w > 1 { put(r.x + r.w - 1, y, border); }
            }
            if r.h > TITLE_H && r.w > 2 {
                for x in r.x + 1..r.x + r.w - 1 {
                    for y in r.y + 1..r.y + TITLE_H {
                        put(x, y, title_col);
                    }
                }
            }
            if r.h > TITLE_H + 1 && r.w > 2 {
                for y in r.y + TITLE_H + 1..r.y + r.h - 1 {
                    for x in r.x + 1..r.x + r.w - 1 {
                        put(x, y, w.body);
                    }
                }
            }
        }
        self.draws += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> Desktop {
        let mut d = Desktop::new();
        d.open(b"Terminal", Rect::new(10, 20, 60, 40), colour::BLACK).unwrap();
        d.open(b"Files", Rect::new(30, 30, 60, 40), colour::BLUE).unwrap();
        d
    }

    #[test]
    fn canvas_primitives() {
        let mut buf = [0u8; 10 * 10];
        let mut c = Canvas::new(&mut buf, 10, 10).unwrap();
        c.rect(Rect::new(2, 2, 4, 3), colour::RED).unwrap();
        assert_eq!(c.get(2, 2), Some(colour::RED));
        assert_eq!(c.get(5, 4), Some(colour::RED));
        assert_eq!(c.get(6, 4), Some(0));
        assert!(c.rect(Rect::new(8, 8, 4, 4), 1).is_err());
    }

    #[test]
    fn line_draws_endpoints() {
        let mut buf = [0u8; 16 * 16];
        let mut c = Canvas::new(&mut buf, 16, 16).unwrap();
        c.line(1, 1, 10, 5, colour::YELLOW);
        assert_eq!(c.get(1, 1), Some(colour::YELLOW));
        assert_eq!(c.get(10, 5), Some(colour::YELLOW));
    }

    #[test]
    fn open_and_focus() {
        let d = desktop();
        assert_eq!(d.count, 2);
        assert_eq!(d.focused, Some(2));
        assert_eq!(d.focuses, 2);
    }

    #[test]
    fn table_is_bounded() {
        let mut d = Desktop::new();
        for _ in 0..MAX_WINDOWS {
            d.open(b"x", Rect::new(0, 0, 10, 10), 0).unwrap();
        }
        assert_eq!(d.open(b"x", Rect::new(0, 0, 10, 10), 0), Err(Error::Full));
    }

    #[test]
    fn hit_test_respects_z_order() {
        let d = desktop();
        assert_eq!(d.hit(35, 35), Some(2), "topmost window wins");
        assert_eq!(d.hit(11, 21), Some(1));
        assert_eq!(d.hit(200, 200), None);
    }

    #[test]
    fn minimize_removes_from_hit_test() {
        let mut d = desktop();
        d.minimise(2).unwrap();
        assert_eq!(d.hit(35, 35), Some(1));
    }

    #[test]
    fn close_clears_focus() {
        let mut d = desktop();
        d.close(2).unwrap();
        assert_eq!(d.count, 1);
        assert_eq!(d.focused, None);
        assert!(d.get(2).is_none());
    }

    #[test]
    fn repaint_touches_all_windows() {
        let mut d = desktop();
        let mut pixels = [0u8; 100 * 80];
        d.paint(|x, y, c| { pixels[y * 100 + x] = c; }).unwrap();
        assert_eq!(d.draws, 1);
        assert_eq!(pixels[0], colour::CYAN, "wallpaper");
        assert_eq!(pixels[20 * 100 + 10], colour::WHITE, "unfocused border");
    }
}
