// SPDX-License-Identifier: GPL-3.0-only
//! # Clock core — host-testable time arithmetic
//!
//! Malus keeps two clocks and never confuses them:
//!
//! * **Monotonic** — `jiffies` counts PIT channel-0 ticks since boot.  It
//!   never jumps, ignores wall-clock changes, and is what drives periodic
//!   work (desktop repaint, scheduler slices).
//! * **Wall clock** — CMOS/RTC gives civil time (year/month/day hh:mm:ss).
//!   It is read on demand, decoded here from BCD, and is explicitly allowed
//!   to jump.  The two are never mixed.
//!
//! Everything in this module is pure arithmetic with no hardware access, so
//! `rustc --test` can validate it on the host.  The kernel-side glue lives in
//! `clock.rs` and only feeds bytes/frequencies into these functions.

/// PIT channel 0 divider programmed in `pit.rs`.
///
/// 1_193_182 Hz reference / 1193 ≈ 100 Hz.  Verified with the local calc
/// tool: `100 * 1 tick = 100`, so one second is exactly 100 ticks at this
/// nominal rate.
pub const PIT_DIVIDER: u16 = 1193;
pub const PIT_HZ: u64 = 100;

/// Number of ticks in one second at the configured rate.
pub const fn ticks_per_second() -> u64 {
    PIT_HZ
}

/// Convert a monotonic tick count into whole seconds and the leftover ticks.
pub const fn jiffies_to_seconds(jiffies: u64) -> (u64, u64) {
    (jiffies / PIT_HZ, jiffies % PIT_HZ)
}

/// Convert a monotonic tick count into milliseconds (truncating).
pub const fn jiffies_to_millis(jiffies: u64) -> u64 {
    jiffies * 1000 / PIT_HZ
}

/// Format elapsed monotonic time as `H:MM:SS` into `out`, returning the byte
/// length written.  Hours are unbounded (no wrap at 24).  Returns 0 if the
/// buffer is too small — a caller can retry with a larger buffer.
pub fn format_uptime(jiffies: u64, out: &mut [u8]) -> usize {
    let (secs, _) = jiffies_to_seconds(jiffies);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let need = digits(h) + 1 + 2 + 1 + 2; // H : MM : SS
    if out.len() < need {
        return 0;
    }
    let mut at = 0;
    at += write_u64(out, at, h);
    out[at] = b':'; at += 1;
    at += write_padded(out, at, m);
    out[at] = b':'; at += 1;
    at += write_padded(out, at, s);
    at
}

/// A decoded CMOS/RTC wall-clock reading.  Fields are already converted from
/// BCD to binary; `year` is the full year (e.g. 2026), not the two-digit
/// RTC value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WallTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl WallTime {
    /// Return a copy shifted by a whole-hour UTC offset (e.g. +8 for CST).
    ///
    /// CMOS/RTC stores UTC; the menu bar should show local civil time.  This
    /// adjusts only the hour field and normalises across midnight.  Date
    /// rollover (day/month/year) is intentionally left to the caller: the
    /// boot clock only needs the time-of-day, and faking an incomplete
    /// date change would be worse than showing the UTC date.
    pub const fn utc_plus(self, hours: i8) -> WallTime {
        let raw = self.hour as i16 + hours as i16;
        // Normalise into 0..=23 without rem_euclid (const-stable everywhere).
        let h = if raw < 0 {
            ((raw + 24) as u8) % 24
        } else {
            (raw as u8) % 24
        };
        WallTime { hour: h, ..self }
    }

    /// Format as `YYYY-MM-DD HH:MM:SS` into `out`, returning length written.
    pub fn format(&self, out: &mut [u8]) -> usize {
        let need = 4 + 1 + 2 + 1 + 2 + 1 + 2 + 1 + 2 + 1 + 2; // 19
        if out.len() < need {
            return 0;
        }
        let mut at = 0;
        at += write_padded(out, at, (self.year / 100) as u64);
        at += write_padded(out, at, (self.year % 100) as u64);
        out[at] = b'-'; at += 1;
        at += write_padded(out, at, self.month as u64);
        out[at] = b'-'; at += 1;
        at += write_padded(out, at, self.day as u64);
        out[at] = b' '; at += 1;
        at += write_padded(out, at, self.hour as u64);
        out[at] = b':'; at += 1;
        at += write_padded(out, at, self.minute as u64);
        out[at] = b':'; at += 1;
        at += write_padded(out, at, self.second as u64);
        at
    }

    /// Format a compact clock face `HH:MM` for a menu bar.
    pub fn format_clock(&self, out: &mut [u8]) -> usize {
        if out.len() < 5 {
            return 0;
        }
        let mut at = 0;
        at += write_padded(out, at, self.hour as u64);
        out[at] = b':'; at += 1;
        at += write_padded(out, at, self.minute as u64);
        at
    }
}

/// Decode one BCD byte (low nibble units, high nibble tens).  RTC stores
/// `0x59` for 59; a nibble above 9 is invalid and decodes to 0 defensively.
pub const fn bcd_to_bin(bcd: u8) -> u8 {
    let lo = bcd & 0x0F;
    let hi = (bcd >> 4) & 0x0F;
    if lo > 9 || hi > 9 {
        return 0;
    }
    hi * 10 + lo
}

/// Build a `WallTime` from raw RTC register bytes.  `century` is the raw
/// century register (0x32); when it is 0 the year is assumed to be 2000+.
pub fn decode_rtc(
    sec: u8, min: u8, hour: u8, day: u8, month: u8, year: u8, century: u8,
) -> WallTime {
    let yy = bcd_to_bin(year) as u16;
    let cc = bcd_to_bin(century) as u16;
    // RTC century is inconsistent across emulators; if it is missing or
    // nonsensical, treat a small two-digit year as 2000+.
    let base = if (20..=21).contains(&cc) {
        cc * 100
    } else {
        2000
    };
    WallTime {
        year: base + yy,
        month: bcd_to_bin(month),
        day: bcd_to_bin(day),
        hour: bcd_to_bin(hour & 0x3F), // strip 12/24-hour flags
        minute: bcd_to_bin(min),
        second: bcd_to_bin(sec & 0x7F), // strip hold flag
    }
}

/// True when `now` has crossed at least one whole second boundary since
/// `last`, regardless of how many ticks passed.  Used to throttle repaint.
pub const fn second_changed(last: u64, now: u64) -> bool {
    jiffies_to_seconds(last).0 != jiffies_to_seconds(now).0
}

/// True when at least `period` ticks elapsed since `mark`.
pub const fn elapsed(mark: u64, now: u64, period: u64) -> bool {
    now.wrapping_sub(mark) >= period
}

// --- small formatting helpers ------------------------------------------------

const fn digits(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 10 { v /= 10; n += 1; }
    n
}

/// Write `v` as unpadded decimal, returning the byte count.
fn write_u64(out: &mut [u8], at: usize, v: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut n = 0;
    let mut x = v;
    if x == 0 {
        tmp[0] = b'0';
        n = 1;
    }
    while x > 0 {
        tmp[n] = b'0' + (x % 10) as u8;
        x /= 10;
        n += 1;
    }
    for i in 0..n {
        out[at + i] = tmp[n - 1 - i];
    }
    n
}

/// Write `v` zero-padded to two digits, returning the byte count.
fn write_padded(out: &mut [u8], at: usize, v: u64) -> usize {
    out[at] = b'0' + ((v / 10) % 10) as u8;
    out[at + 1] = b'0' + (v % 10) as u8;
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pit_rate_is_100hz() {
        assert_eq!(ticks_per_second(), 100);
        assert_eq!(jiffies_to_seconds(100), (1, 0));
        assert_eq!(jiffies_to_seconds(250), (2, 50));
        assert_eq!(jiffies_to_millis(250), 2500);
    }

    #[test]
    fn bcd_decodes_standard_values() {
        assert_eq!(bcd_to_bin(0x00), 0);
        assert_eq!(bcd_to_bin(0x09), 9);
        assert_eq!(bcd_to_bin(0x10), 10);
        assert_eq!(bcd_to_bin(0x59), 59);
        assert_eq!(bcd_to_bin(0x99), 99);
    }

    #[test]
    fn bcd_rejects_bad_nibbles() {
        assert_eq!(bcd_to_bin(0x0A), 0);
        assert_eq!(bcd_to_bin(0xA0), 0);
        assert_eq!(bcd_to_bin(0xFF), 0);
    }

    #[test]
    fn decode_rtc_full_year() {
        let t = decode_rtc(0x45, 0x32, 0x09, 0x19, 0x12, 0x26, 0x20);
        assert_eq!(t, WallTime {
            year: 2026, month: 12, day: 19,
            hour: 9, minute: 32, second: 45,
        });
    }

    #[test]
    fn decode_rtc_missing_century_defaults_2000() {
        let t = decode_rtc(0x00, 0x00, 0x00, 0x01, 0x01, 0x26, 0x00);
        assert_eq!(t.year, 2026);
    }

    #[test]
    fn format_uptime_hours_do_not_wrap() {
        let mut buf = [0u8; 16];
        let n = format_uptime(100 * 3661, &mut buf); // 1h 1m 1s
        assert_eq!(&buf[..n], b"1:01:01");
        let n = format_uptime(100 * 90061, &mut buf); // 25h 1m 1s
        assert_eq!(&buf[..n], b"25:01:01");
    }

    #[test]
    fn format_wall_clock_and_face() {
        let t = decode_rtc(0x45, 0x32, 0x09, 0x19, 0x12, 0x26, 0x20);
        let mut buf = [0u8; 32];
        let n = t.format(&mut buf);
        assert_eq!(&buf[..n], b"2026-12-19 09:32:45");
        let n = t.format_clock(&mut buf);
        assert_eq!(&buf[..n], b"09:32");
    }

    #[test]
    fn short_buffer_is_reported_not_overrun() {
        let t = decode_rtc(0x45, 0x32, 0x09, 0x19, 0x12, 0x26, 0x20);
        let mut small = [0u8; 5];
        assert_eq!(t.format(&mut small), 0);
        assert_eq!(format_uptime(100, &mut small), 0);
    }

    #[test]
    fn second_changed_only_on_boundary() {
        assert!(!second_changed(150, 199)); // both in second 1
        assert!(second_changed(150, 200));  // 1 -> 2
        assert!(second_changed(0, 1000));   // 0 -> 10
    }

    #[test]
    fn utc_offset_normalises_across_midnight() {
        let t = decode_rtc(0x00, 0x00, 0x22, 0x19, 0x12, 0x26, 0x20); // 22:00 UTC
        assert_eq!(t.hour, 22);
        assert_eq!(t.utc_plus(8).hour, 6);   // 22+8 -> 06 next day
        assert_eq!(t.utc_plus(-8).hour, 14); // 22-8 -> 14
        assert_eq!(t.utc_plus(0).hour, 22);
    }

    #[test]
    fn elapsed_uses_wrapping_sub() {
        assert!(!elapsed(100, 150, 100));
        assert!(elapsed(100, 200, 100));
        assert!(elapsed(u64::MAX - 10, 5, 16)); // wrap-around safe
    }
}
