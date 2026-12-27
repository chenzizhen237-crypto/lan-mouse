use std::fmt::{self, Debug, Display};

pub mod error;
pub mod scancode;
mod scroll;
#[cfg(windows)]
mod touchpad;
mod wheel;

pub use scroll::{Scroll, ScrollPhase};
#[cfg(windows)]
pub use touchpad::natural_touchpad_scrolling;
pub use wheel::{POINTS_PER_NOTCH, UNITS_PER_NOTCH, Wheel, WheelKind};

#[cfg(all(unix, feature = "libei", not(target_os = "macos")))]
mod libei;

// FIXME
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_BACK: u32 = 0x113;
pub const BTN_FORWARD: u32 = 0x114;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum PointerEvent {
    /// relative motion event
    Motion { time: u32, dx: f64, dy: f64 },
    /// mouse button event
    Button { time: u32, button: u32, state: u32 },
    /// axis event, scroll event for touchpads
    Axis { time: u32, axis: u8, value: f64 },
    /// discrete axis event, scroll event for mice - 120 = one scroll tick
    AxisDiscrete120 { axis: u8, value: i32 },
    /// both axes of a scroll event for touchpads, with the phase of the gesture
    Scroll(Scroll),
}

/// `Debug` and `Display` do not tell which key it is or which modifiers are
/// active, so that a log never contains what was typed.
#[derive(PartialEq, Clone, Copy)]
pub enum KeyboardEvent {
    /// a key press / release event
    Key { time: u32, key: u32, state: u8 },
    /// modifiers changed state
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
}

#[derive(PartialEq, Debug, Clone, Copy)]
pub enum Event {
    /// pointer event (motion / button / axis)
    Pointer(PointerEvent),
    /// keyboard events (key / modifiers)
    Keyboard(KeyboardEvent),
}

impl Display for PointerEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PointerEvent::Motion { time: _, dx, dy } => write!(f, "motion({dx},{dy})"),
            PointerEvent::Button {
                time: _,
                button,
                state,
            } => {
                let str = match *button {
                    BTN_LEFT => Some("left"),
                    BTN_RIGHT => Some("right"),
                    BTN_MIDDLE => Some("middle"),
                    BTN_FORWARD => Some("forward"),
                    BTN_BACK => Some("back"),
                    _ => None,
                };
                if let Some(button) = str {
                    write!(f, "button({button}, {state})")
                } else {
                    write!(f, "button({button}, {state}")
                }
            }
            PointerEvent::Axis {
                time: _,
                axis,
                value,
            } => write!(f, "scroll({axis}, {value})"),
            PointerEvent::AxisDiscrete120 { axis, value } => {
                write!(f, "scroll-120 ({axis}, {value})")
            }
            PointerEvent::Scroll(Scroll { phase, dx, dy, .. }) => {
                write!(f, "scroll({phase:?}, {dx}, {dy})")
            }
        }
    }
}

impl Display for KeyboardEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyboardEvent::Key { state, .. } => write!(f, "key({state})"),
            KeyboardEvent::Modifiers { .. } => write!(f, "modifiers"),
        }
    }
}

impl Debug for KeyboardEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Pointer(p) => write!(f, "{p}"),
            Event::Keyboard(k) => write!(f, "{k}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_keys_do_not_appear_in_logs() {
        let key = |key| {
            Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key,
                state: 1,
            })
        };
        let modifiers = |depressed| {
            Event::Keyboard(KeyboardEvent::Modifiers {
                depressed,
                latched: 0,
                locked: 0,
                group: 0,
            })
        };
        // looks the same for different keys
        for (a, b) in [
            (key(scancode::Linux::KeyA as u32), key(0xffff)),
            (modifiers(1), modifiers(4)),
        ] {
            assert_eq!(format!("{a:?} {a:#?} {a}"), format!("{b:?} {b:#?} {b}"));
        }
    }
}
