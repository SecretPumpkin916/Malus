// SPDX-License-Identifier: GPL-3.0-only
//! # PowerState — the device power contract
//!
//! A device is a live object with a state, not a passive struct.  The whole
//! machine hangs off one ordered power plane: resuming must climb one rung
//! at a time so every driver's resume hook runs in order, and suspending
//! must descend so every suspend hook runs too.  Skipping a rung would
//! bypass a callback, so it is not representable.

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum PowerState {
    /// Not yet probed.
    Off = 0,
    /// No power, context lost.
    Cold = 1,
    /// Sleeping, context retained.
    Doze = 2,
    /// Clocks gated, still responsive.
    Idle = 3,
    /// Fully operational.
    Awake = 4,
}

impl PowerState {
    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Cold),
            2 => Some(Self::Doze),
            3 => Some(Self::Idle),
            4 => Some(Self::Awake),
            _ => None,
        }
    }

    pub const fn raw(self) -> u8 {
        self as u8
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Cold => "cold",
            Self::Doze => "doze",
            Self::Idle => "idle",
            Self::Awake => "awake",
        }
    }

    pub const fn up(self) -> Option<Self> {
        Self::from_raw((self as u8) + 1)
    }

    pub const fn down(self) -> Option<Self> {
        let v = self as u8;
        if v == 0 {
            None
        } else {
            Self::from_raw(v - 1)
        }
    }

    /// The one legal transition function.  Everything else is `None`.
    pub const fn step_toward(self, target: Self) -> Option<Self> {
        let a = self as u8;
        let b = target as u8;
        if a == b {
            Some(self)
        } else if b > a {
            self.up()
        } else {
            self.down()
        }
    }

    pub const fn skips_rungs(self, target: Self) -> bool {
        let d = (self as i8) - (target as i8);
        d > 1 || d < -1
    }
}

/// A registered device couples its power state with the class of work that
/// caused it to wake.  A device resumed for background work must not sit
/// awake at interactive priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: u32,
    pub state: PowerState,
    pub class: super::class::Class,
    pub wake_capable: bool,
    pub transitions: u32,
}

impl Device {
    pub const fn new(id: u32, class: super::class::Class) -> Self {
        Self {
            id,
            state: PowerState::Off,
            class,
            wake_capable: false,
            transitions: 0,
        }
    }

    pub const fn with_class(self, class: super::class::Class) -> Self {
        Self { class, ..self }
    }

    /// Climb to awake one rung at a time, counting every callback.
    pub fn resume(&mut self) -> bool {
        while self.state != PowerState::Awake {
            match self.state.up() {
                Some(next) => {
                    self.state = next;
                    self.transitions += 1;
                }
                None => return false,
            }
        }
        true
    }

    /// Descend to cold one rung at a time.
    pub fn suspend(&mut self) -> bool {
        while self.state != PowerState::Cold {
            match self.state.down() {
                Some(next) => {
                    self.state = next;
                    self.transitions += 1;
                }
                None => return false,
            }
        }
        true
    }
}
