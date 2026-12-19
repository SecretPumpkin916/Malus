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

use crate::{clock, clock_core, halt, println, vbe};
use crate::input_core::{ByteQueue, Key, MouseDecoder, ScancodeDecoder};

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

/// Mouse position plus rising-edge click tracking.  Byte-to-packet framing
/// and overflow resync live in `input_core::MouseDecoder` (host-tested);
/// this struct only maps signed deltas onto the canvas.
struct Mouse {
    decoder: MouseDecoder,
    x: usize,
    y: usize,
    left_down: bool,
}

impl Mouse {
    const fn new(x: usize, y: usize) -> Self {
        Self { decoder: MouseDecoder::new(), x, y, left_down: false }
    }

    /// Feed one aux byte.  Returns Some((left_click, left_release, x, y,
    /// moved)) when a full packet is assembled.  Both edges are reported so
    /// the shell can implement press-move-release window dragging.
    fn feed(&mut self, byte: u8) -> Option<(bool, bool, usize, usize, bool)> {
        let packet = self.decoder.feed(byte)?;
        // PS/2 Y grows upward; Vintner's canvas grows downward.
        let nx = (self.x as isize + packet.dx as isize)
            .clamp(0, (CANVAS_W - 1) as isize) as usize;
        let ny = (self.y as isize - packet.dy as isize)
            .clamp(0, (CANVAS_H - 1) as isize) as usize;
        let moved = nx != self.x || ny != self.y;
        self.x = nx;
        self.y = ny;
        let click = packet.left && !self.left_down;    // rising edge
        let release = !packet.left && self.left_down;  // falling edge
        self.left_down = packet.left;
        Some((click, release, nx, ny, moved))
    }

    /// Whether the primary button is currently held (for drag motion).
    fn is_left_down(&self) -> bool {
        self.left_down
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

/// Translate a decoded `input_core::Key` into a Vintner event.
///
/// The scancode-to-key mapping (including E0 escapes and break codes) is
/// host-tested in `input_core`.  This function only adapts the key to the
/// desktop's vocabulary.  Enter is deliberately NOT folded into `Char`: it
/// stays a distinct key so the shell can later treat it as "submit" rather
/// than text — feeding `\n` as a character was the old bug.
fn key_to_event(key: Key) -> Option<vintner::Event> {
    use vintner::{AppId, Event};
    match key {
        Key::F(n) => {
            // F7/F8 cycle workspaces; F1..F6 still open apps.
            match n {
                7 => return Some(Event::CycleWorkspace(-1)), // F7 = previous
                8 => return Some(Event::CycleWorkspace(1)),  // F8 = next
                _ => {}
            }
            let app = match n {
                1 => AppId::Finder,
                2 => AppId::Terminal,
                3 => AppId::Calculator,
                4 => AppId::Monitor,
                5 => AppId::Settings,
                6 => AppId::About,
                _ => return None,
            };
            Some(Event::OpenApp(app))
        }
        // Ctrl+1..4 arrives as 1-based Workspace(n); the shell uses 0-based.
        Key::Workspace(n) => Some(Event::SwitchWorkspace(n.saturating_sub(1))),
        Key::Undo => Some(Event::UndoClose),
        Key::Escape => Some(Event::ToggleLaunchpad),
        // Vintner's AppState uses 0x08 as erase; `\n` is the submit marker.
        Key::Backspace => Some(Event::Key(0x08)),
        Key::Enter => Some(Event::Key(b'\n')),
        // Arrow keys drive Finder's ↑↓ navigation.  Vintner models only the
        // vertical pair; Left/Right stay reserved until a shell action uses
        // them, rather than being misreported as printable characters.
        Key::Up => Some(Event::ArrowUp),
        Key::Down => Some(Event::ArrowDown),
        Key::Left | Key::Right => None,
        Key::Char(byte) => Some(Event::Key(byte)),
        Key::ToggleLaunchpad => Some(Event::ToggleLaunchpad),
        Key::Unknown(_) => None,
    }
}

/// Copy a byte string into `out`, returning the truncated length.  Terminal
/// history lines are fixed-width, so every backend response must fit.
fn emit(out: &mut [u8], s: &[u8]) -> usize {
    let n = s.len().min(out.len());
    out[..n].copy_from_slice(&s[..n]);
    n
}

/// Seed the desktop's real filesystem.  These nodes live in the kernel's
/// `STORE` VFS (the same one syscalls use) — unlike the old Finder's
/// hard-coded table, `ls`/`cat` below read these back from the actual VFS.
unsafe fn seed_desktop_fs() {
    let store = &mut *core::ptr::addr_of_mut!(crate::storage::STORE);
    use crate::vfs_core::{self, Kind, ALL};
    // /config is always created by the boot self-check; add the shell files
    // that the `shell_demo` feature would normally provide.
    // Names are lowercase because the PS/2 decoder emits lowercase only
    // (shift is not tracked); an uppercase name could never be typed at the
    // shell prompt.  The keyboard is the authority here, not convention.
    for (name, data) in [
        (&b"readme"[..], &b"Malus desktop v0.1"[..]),
        (&b"version"[..], &b"0.1.0-fuji"[..]),
    ] {
        if store.vfs.resolve_from(vfs_core::ROOT, name, ALL).is_err() {
            // mask must include WRITE or the seed write below is refused —
            // the mask is checked at access time, not just at create time.
            if let Ok(id) = store.vfs.create(vfs_core::ROOT, name, Kind::File, ALL, ALL) {
                let _ = store.vfs.write(id, data, ALL);
            }
        }
    }
    // A real subdirectory so `cd`-style navigation has somewhere to go.
    if store.vfs.resolve(b"/etc", ALL).is_err() {
        if let Ok(etc) = store.vfs.create(vfs_core::ROOT, b"etc", Kind::Dir, ALL, ALL) {
            if let Ok(motd) = store.vfs.create(etc, b"motd", Kind::File, ALL, ALL) {
                let _ = store.vfs.write(motd, b"welcome to malus", ALL);
            }
        }
    }
}

/// Real metrics backend injected into Vintner's Monitor.  Both figures come
/// from live kernel state: the PIT monotonic tick counter and the heap
/// allocator's accounting.  No fabricated CPU percentage — this kernel has no
/// CPU-load sampler, so the panel visualises true uptime instead.
fn desktop_metrics() -> vintner::Metrics {
    vintner::Metrics {
        uptime_secs: crate::clock::uptime_secs(),
        ticks: crate::clock::ticks(),
        mem_used: crate::heap::used() as u32,
        mem_total: crate::heap::HEAP_SIZE as u32,
    }
}

/// Real identity for Vintner's About panel, read straight from the kernel's
/// `identity` constants.  The panel used to paint a hard-coded `0.28` that
/// contradicted the `ver` command; now both come from the same source.
fn desktop_info() -> vintner::SystemInfo {
    let mut info = vintner::SystemInfo::default();
    info.set_version(crate::identity::VERSION.as_bytes());
    info.set_codename(crate::identity::CODENAME.as_bytes());
    info
}

/// Real Terminal backend injected into Vintner.  Every response is read from
/// live kernel state — VFS nodes, RTC, monotonic ticks — never a hard-coded
/// string.  `None` means "not mine", letting Vintner's built-ins handle it.
fn desktop_command(cmd: &[u8], out: &mut [u8], hh: u8, mm: u8) -> Option<usize> {
    use crate::vfs_core::{self, ALL};
    if cmd == b"ls" {
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        let mut at = 0usize;
        for n in store.vfs.nodes.iter().filter(|n| n.used && n.parent == vfs_core::ROOT) {
            if at > 0 {
                if at >= out.len() { break; }
                out[at] = b' ';
                at += 1;
            }
            let name = n.name();
            let take = name.len().min(out.len().saturating_sub(at));
            out[at..at + take].copy_from_slice(&name[..take]);
            at += take;
        }
        return Some(at);
    }
    if cmd.starts_with(b"cat ") {
        let path = &cmd[4..];
        let store = unsafe { &mut *core::ptr::addr_of_mut!(crate::storage::STORE) };
        if let Ok(id) = store.vfs.resolve(path, ALL) {
            let mut buf = [0u8; 256];
            if let Ok(n) = store.vfs.read(id, &mut buf, ALL) {
                return Some(emit(out, &buf[..n]));
            }
        }
        return Some(emit(out, b"cat: no such file"));
    }
    if cmd == b"pwd" {
        let store = unsafe { &*core::ptr::addr_of_mut!(crate::storage::STORE) };
        let mut buf = [0u8; 64];
        if let Ok(n) = store.vfs.path_of(vfs_core::ROOT, &mut buf) {
            return Some(emit(out, &buf[..n]));
        }
        return Some(emit(out, b"/"));
    }
    if cmd == b"ver" {
        let s = crate::identity::banner_line();
        return Some(emit(out, s.as_bytes()));
    }
    if cmd == b"uptime" {
        let mut buf = [0u8; 32];
        let n = clock_core::format_uptime(clock::ticks(), &mut buf);
        return Some(emit(out, &buf[..n]));
    }
    if cmd == b"date" {
        let wt = clock::wall_time();
        let mut s = [0u8; 8];
        let n = wt.format_clock(&mut s);
        let _ = hh; let _ = mm; // RTC is authoritative; ignore shell-cached time.
        return Some(emit(out, &s[..n]));
    }
    if cmd == b"whoami" {
        return Some(emit(out, b"malus"));
    }
    None // help/echo/clear stay built-in
}

/// Boot an interactive Vintner session into the VBE framebuffer and drive it
/// with a PIT-timed input loop.  Called from `rust_main` under the
/// `vbe_desktop` feature only.
///
/// The old loop busy-polled the 8042 with `spin_loop` and repainted the whole
/// framebuffer on every byte, so it cooked the CPU and dropped bytes during
/// repaints.  Now a 100 Hz PIT heartbeat wakes `hlt`; each wake drains every
/// pending PS/2 byte into a queue (no loss), decodes them, and repaints at
/// most once per wake.
pub fn run() -> ! {
    // Interrupt-driven clock: install IDT, remap PIC, arm PIT channel 0, then
    // repoint vector 0x20 at the desktop heartbeat stub (no scheduler here).
    unsafe {
        crate::idt::init();
        crate::pic::init();
        crate::pit::start();
        crate::idt::install_desktop_timer();
    }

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

    // Seed the kernel VFS with the shell's real files, then wire Terminal to
    // the live backend.  `ls`/`cat`/`pwd`/`ver`/`uptime`/`date` now read this
    // state instead of Vintner's old hard-coded demo strings.
    unsafe { seed_desktop_fs(); }
    let mut shell = vintner::Shell::new();
    shell.set_command_handler(Some(desktop_command));
    shell.set_metrics_provider(Some(desktop_metrics));
    shell.set_info_provider(Some(desktop_info));
    shell.boot();
    let mut ver_status = [0u8; 40];
    let ver_line = {
        let v = crate::identity::VERSION.as_bytes();
        let c = crate::identity::CODENAME.as_bytes();
        let mut at = 0usize;
        for &b in b"Malus ".iter().chain(v.iter()).chain(b" \"".iter()).chain(c.iter()).chain(b"\" ready".iter()) {
            if at >= ver_status.len() { break; }
            ver_status[at] = b;
            at += 1;
        }
        &ver_status[..at]
    };
    shell.set_status(ver_line);
    // NOTE: a previous build fired Event::Launch{b"Malus"} here.  That maps
    // to an About window, and launch_app raises + focuses the new window —
    // stealing focus from the Terminal that boot deliberately left focused.
    // The version greeting is already in the status bar above; no extra
    // window, so keystrokes land in the Terminal where the shell lives.
    shell.handle(vintner::Event::Tick);

    unsafe { init_ps2_mouse(); }
    let mut mouse = Mouse::new(CANVAS_W / 2, CANVAS_H / 2);

    println!("[vbe]  desktop painted: windows={} focused={:?}",
             shell.window_count(), shell.focused());
    println!("[vbe]  framebuffer live at {:#010x}", info.lfb);
    println!("[vbe]  keys: a-z/0-9 type | Esc Launchpad | F1..F6 open apps");
    println!("[vbe]  workspaces: Ctrl+1..4 jump | F7 prev | F8 next");
    println!("[vbe]  windows: Ctrl+Z undo close | click menu-bar undo arrow");
    println!("[vbe]  mouse: click to focus | drag title bar to move | drag bottom-right grip to resize");
    println!("[vbe]  F1 Finder F2 Terminal F3 Calc F4 Monitor F5 Settings F6 About");
    println!("[vbe]  interactive loop ready — mouse + keyboard live");

    // Full repaint: wallpaper -> Vintner desktop -> cursor on top.
    unsafe { fb.fill(0, 0, info.width, info.height, 0x01); }
    shell.paint(|x, y, colour| {
        let _ = unsafe { fb.put(x + ox, y + oy, colour) };
    });
    unsafe { draw_cursor(&fb, ox, oy, mouse.x, mouse.y); }

    println!("[vbe]  pit heartbeat armed: {} Hz, jiffies live", clock_core::PIT_HZ);
    let boot_wt = clock::wall_time();
    // Seed the shell's menu-bar clock from the real CMOS/RTC.  Vintner's
    // `Tick` never advances its own clock — `set_clock` is the only writer —
    // so without this the bar is stuck at the 09:41 default forever.
    shell.set_clock(boot_wt.hour, boot_wt.minute);
    let mut boot_clock = [0u8; 32];
    let boot_clock_len = boot_wt.format(&mut boot_clock);
    println!("[vbe]  wall clock: {}",
        core::str::from_utf8(&boot_clock[..boot_clock_len]).unwrap_or("?"));

    // Byte queues: the heartbeat ISR-style drain pushes raw bytes here; the
    // decoders run in the main loop.  Separating them is what stops byte loss.
    let mut kbd_q: ByteQueue<64> = ByteQueue::new();
    let mut mouse_q: ByteQueue<64> = ByteQueue::new();
    let mut kbd_dec = ScancodeDecoder::new();

    let mut last_tick = clock::ticks();
    let mut last_wall_log = 0u64;

    // Interrupt-driven loop: `sti; hlt` parks the CPU until the next PIT
    // tick.  Every wake we drain all pending bytes, decode, and repaint at
    // most once.  No spin_loop, no full-frame repaint per byte.
    loop {
        unsafe {
            // sti then hlt: if a tick was pending, hlt returns immediately;
            // either way we do exactly one input/refresh pass per wake.
            core::arch::asm!("sti", "hlt", options(nostack));
        }

        let now = clock::ticks();

        // Drain every pending 8042 byte.  bit5 of the status port tells
        // keyboard (0) from mouse (1); we never decode while draining, so a
        // repaint cannot make us miss the second byte of a mouse packet.
        loop {
            // Read status ONCE: bit5 (aux) and bit0 (data-ready) describe the
            // same byte.  Reading DATA clears bit0, so aux must be captured
            // before that read — otherwise the source is ambiguous.
            let status = unsafe { inb(PS2_STATUS) };
            if status & 0x01 == 0 {
                break;
            }
            let byte = unsafe { inb(PS2_DATA) };
            if status & 0x20 != 0 {
                let _ = mouse_q.push(byte);
            } else {
                let _ = kbd_q.push(byte);
            }
        }

        let mut dirty = false;

        // Keyboard: decode queued bytes into shell events.
        while let Some(byte) = kbd_q.pop() {
            if let Some(key) = kbd_dec.feed(byte) {
                if let Some(ev) = key_to_event(key) {
                    shell.handle(ev);
                    dirty = true;
                }
            }
        }

        // Mouse: decode queued bytes into hover / press / drag / release.
        while let Some(byte) = mouse_q.pop() {
            if let Some((click, release, mx, my, moved)) = mouse.feed(byte) {
                // A press can start a window drag; deliver it before any
                // motion from the same packet so the shell has a grab point.
                if click {
                    shell.handle(vintner::Event::Click(mx, my));
                }
                if moved {
                    if mouse.is_left_down() {
                        shell.handle(vintner::Event::Drag(mx, my));
                    } else {
                        shell.hover(mx, my);
                    }
                }
                if release {
                    shell.handle(vintner::Event::Drop);
                }
                if moved || click || release {
                    dirty = true;
                }
            }
        }

        // Once a second, re-read the RTC and sync the menu-bar clock.  Only
        // `set_clock` writes Vintner's displayed time; `Tick` is just a
        // heartbeat for its internal animation counter.  Reading CMOS here
        // keeps the bar identical to the wall clock printed on the serial
        // line, instead of the old "one Tick = one fake minute" drift.
        if clock_core::elapsed(last_tick, now, clock_core::PIT_HZ) {
            last_tick = now;
            shell.handle(vintner::Event::Tick);
            let wt = clock::wall_time();
            if wt.hour != shell.clock_hh || wt.minute != shell.clock_mm {
                shell.set_clock(wt.hour, wt.minute);
            }
            dirty = true;
        }

        // Log the real wall clock every 10 s so the serial line proves the
        // RTC is live rather than a frozen simulation.
        if clock_core::elapsed(last_wall_log, now, clock_core::PIT_HZ * 10) {
            last_wall_log = now;
            let wt = clock::wall_time();
            let mut b = [0u8; 32];
            let n = wt.format(&mut b);
            println!("[clock] wall={} uptime={}s",
                core::str::from_utf8(&b[..n]).unwrap_or("?"),
                clock::uptime_secs());
        }

        // One repaint per wake, only when something changed.
        if dirty {
            unsafe { fb.fill(0, 0, info.width, info.height, 0x01); }
            shell.paint(|x, y, colour| {
                let _ = unsafe { fb.put(x + ox, y + oy, colour) };
            });
            unsafe { draw_cursor(&fb, ox, oy, mouse.x, mouse.y); }
        }
    }
}

/// Read back a written pixel (VBE LFB is readable RAM).
unsafe fn pixel(fb: &vbe::Framebuffer, x: usize, y: usize) -> Option<u8> {
    let off = fb.offset(x, y)?;
    Some((fb.info.lfb as *const u8).add(off).read_volatile())
}
