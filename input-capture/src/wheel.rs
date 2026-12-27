//! What kind of device Windows reports as a wheel.

use input_event::{Wheel, WheelKind};

/// Whole notches this soon after fine scrolling belong to it, in milliseconds.
const PAUSE: u32 = 500;

/// how many wheel events of the hook may be missing in raw input
const GRACE_EVENTS: u32 = 32;

/// Scrolling by anything but whole notches comes from a touchpad or a
/// high-resolution wheel. A touchpad may also happen to scroll by whole ones.
#[derive(Debug)]
pub(crate) struct WheelReader {
    fine: Option<Fine>,
}

#[derive(Clone, Copy, Debug)]
struct Fine {
    touchpad: bool,
    inverted: bool,
    time: u32,
}

impl WheelReader {
    pub(crate) const fn new() -> Self {
        Self { fine: None }
    }

    /// `touchpad`: whether this may be one, which `natural` applies to
    pub(crate) fn read(
        &mut self,
        horizontal: bool,
        delta: i16,
        touchpad: bool,
        time: u32,
        natural: impl FnOnce() -> bool,
    ) -> Wheel {
        // the time wraps around, and events of the hook may come first
        let recent = |fine: &Fine| (time.wrapping_sub(fine.time) as i32) < PAUSE as i32;
        let previous = self.fine.filter(|fine| fine.touchpad == touchpad);
        self.fine = match previous.filter(recent) {
            Some(fine) => Some(Fine { time, ..fine }),
            None if delta % 120 != 0 => Some(Fine {
                touchpad,
                inverted: touchpad && natural(),
                time,
            }),
            None => None,
        };
        let kind = self.fine.map_or(WheelKind::Notches, |fine| {
            let inverted = fine.inverted;
            WheelKind::Fine { inverted }
        });
        Wheel {
            horizontal,
            delta,
            kind,
        }
    }
}

/// Raw input is documented to contain wheels, but not explicitly the scrolling of
/// touchpads. If only the hook reports it, that has to be used instead.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WheelsWithoutRaw(u32);

impl WheelsWithoutRaw {
    pub(crate) const fn new() -> Self {
        Self(0)
    }

    pub(crate) fn raw(&mut self) {
        self.0 = 0;
    }

    /// Returns whether raw input does not contain this.
    pub(crate) fn hook(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        if self.0 == GRACE_EVENTS + 1 {
            log::warn!("no raw input for scrolling, using the hook");
        }
        self.0 > GRACE_EVENTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINE: WheelKind = WheelKind::Fine { inverted: false };
    const INVERTED: WheelKind = WheelKind::Fine { inverted: true };

    #[test]
    fn whole_notches_are_an_ordinary_wheel() {
        let mut reader = WheelReader::new();
        for (i, delta) in [120, -120, 240, 120].into_iter().enumerate() {
            for (horizontal, touchpad) in [(false, false), (true, true)] {
                let wheel = reader.read(horizontal, delta, touchpad, i as u32, || true);
                let expected = Wheel {
                    horizontal,
                    delta,
                    kind: WheelKind::Notches,
                };
                assert_eq!(wheel, expected);
            }
        }
    }

    #[test]
    fn natural_scrolling_only_applies_to_touchpads() {
        for (touchpad, natural, kind) in [
            (false, false, FINE),
            (false, true, FINE),
            (true, false, FINE),
            (true, true, INVERTED),
        ] {
            let wheel = WheelReader::new().read(false, 1, touchpad, 0, || natural);
            assert_eq!(wheel.kind, kind);
        }
    }

    /// Otherwise it would jump in the other direction for a moment.
    #[test]
    fn touchpad_may_scroll_by_a_whole_notch() {
        let mut reader = WheelReader::new();
        // 60ms before the time wraps around
        let start = u32::MAX - 60;
        let mut kind = |delta, touchpad, ms| {
            let time = start.wrapping_add(ms);
            reader.read(false, delta, touchpad, time, || true).kind
        };
        assert_eq!(kind(7, true, 0), INVERTED);
        assert_eq!(kind(120, true, 100), INVERTED);
        assert_eq!(kind(120, true, 599), INVERTED);
        assert_eq!(kind(120, true, 1099), WheelKind::Notches);
        // an ordinary mouse next to it
        assert_eq!(kind(7, true, 2000), INVERTED);
        assert_eq!(kind(120, false, 2010), WheelKind::Notches);
    }

    #[test]
    fn hook_is_used_if_raw_input_has_no_scrolling() {
        let mut wheels = WheelsWithoutRaw::new();
        for _ in 0..100 {
            // the hook is called first
            assert!(!wheels.hook());
            wheels.raw();
        }
        let used = (0..100).filter(|_| wheels.hook()).count();
        assert_eq!(used, 68);
        wheels.raw();
        assert!(!wheels.hook());
    }
}
