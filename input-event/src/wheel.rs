use crate::{PointerEvent, Scroll, ScrollPhase};

/// Points which touchpads and high-resolution wheels scroll per notch of a wheel.
///
/// Windows reports and accepts scrolling only in units of a 120th of a notch, and
/// leaves it to the apps how far that is. This is what Chromium uses with the
/// default setting of 3 lines (100 pixels), so that the content follows the
/// fingers as far as it does on macOS. Other apps scroll by lines, and differ.
pub const POINTS_PER_NOTCH: f64 = 100.;

/// Windows: `WHEEL_DELTA`
pub const UNITS_PER_NOTCH: f64 = 120.;

/// with the default settings of Windows
const LINES_PER_NOTCH: f64 = 3.;

/// Scrolling as Windows reports it, where a touchpad looks like a wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wheel {
    pub horizontal: bool,
    /// 120 is a notch. Positive is up (away from the user) or to the right.
    pub delta: i16,
    pub kind: WheelKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelKind {
    /// an ordinary wheel
    Notches,
    /// A touchpad or a high-resolution wheel. `inverted` if Windows has applied
    /// natural scrolling to it.
    Fine { inverted: bool },
}

impl Wheel {
    /// For those with [`PointerEvent::Scroll`] for wheels. An ordinary wheel is
    /// the same as before, so that a notch keeps its distance.
    pub fn into_event(self) -> PointerEvent {
        let WheelKind::Fine { inverted } = self.kind else {
            return self.into_discrete();
        };
        // positive is to the left there
        let up_or_left = f64::from(self.delta) * if self.horizontal { -1. } else { 1. };
        let notches = up_or_left * if inverted { -1. } else { 1. } / UNITS_PER_NOTCH;
        let points = (notches * POINTS_PER_NOTCH) as f32;
        let lines = (notches * LINES_PER_NOTCH) as f32;
        let mut scroll = Scroll {
            // Windows does not tell
            phase: ScrollPhase::None,
            ..Default::default()
        };
        if self.horizontal {
            (scroll.dx, scroll.lines_x) = (points, lines);
        } else {
            (scroll.dy, scroll.lines_y) = (points, lines);
        }
        PointerEvent::Scroll(scroll)
    }

    /// For everybody else, exactly as Windows reported it.
    pub fn into_discrete(self) -> PointerEvent {
        let delta = i32::from(self.delta);
        // positive is down or to the right there
        match self.horizontal {
            true => PointerEvent::AxisDiscrete120 {
                axis: 1,
                value: delta,
            },
            false => PointerEvent::AxisDiscrete120 {
                axis: 0,
                value: -delta,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wheel(horizontal: bool, delta: i16, kind: WheelKind) -> Wheel {
        Wheel {
            horizontal,
            delta,
            kind,
        }
    }

    fn scroll(event: PointerEvent) -> Scroll {
        match event {
            PointerEvent::Scroll(scroll) => scroll,
            event => panic!("{event:?}"),
        }
    }

    #[test]
    fn notch_is_the_same_as_before() {
        for (horizontal, delta, axis, value) in [
            (false, 120, 0, -120),
            (false, -240, 0, 240),
            (true, 120, 1, 120),
            (true, -120, 1, -120),
        ] {
            let wheel = wheel(horizontal, delta, WheelKind::Notches);
            let expected = PointerEvent::AxisDiscrete120 { axis, value };
            assert_eq!(wheel.into_event(), expected);
            assert_eq!(wheel.into_discrete(), expected);
        }
    }

    #[test]
    fn fine_scrolling_has_the_direction_of_the_fingers() {
        // positive is up and to the left
        for (horizontal, delta, inverted, dx, dy) in [
            (false, 6, false, 0., 5.),
            (false, -6, false, 0., -5.),
            (true, 6, false, -5., 0.),
            (true, -6, false, 5., 0.),
            (false, 6, true, 0., -5.),
            (false, -6, true, 0., 5.),
            (true, 6, true, 5., 0.),
            (true, -6, true, -5., 0.),
        ] {
            let kind = WheelKind::Fine { inverted };
            let scroll = scroll(wheel(horizontal, delta, kind).into_event());
            let expected = Scroll {
                phase: ScrollPhase::None,
                dx,
                dy,
                lines_x: dx * 3. / 100.,
                lines_y: dy * 3. / 100.,
            };
            assert_eq!(scroll, expected, "{horizontal} {delta} {inverted}");
        }
    }

    /// Older versions and other systems must not notice any of this.
    #[test]
    fn discrete_scrolling_is_what_windows_reported() {
        for inverted in [false, true] {
            let kind = WheelKind::Fine { inverted };
            for delta in [1, -7, 120, i16::MIN, i16::MAX] {
                for (horizontal, axis, value) in
                    [(false, 0, -i32::from(delta)), (true, 1, i32::from(delta))]
                {
                    let event = wheel(horizontal, delta, kind).into_discrete();
                    assert_eq!(event, PointerEvent::AxisDiscrete120 { axis, value });
                }
            }
        }
    }

    #[test]
    fn smallest_delta_scrolls() {
        let kind = WheelKind::Fine { inverted: false };
        let scroll = scroll(wheel(false, 1, kind).into_event());
        assert_eq!(scroll.dy, 100. / 120.);
        assert_eq!(scroll.lines_y, 1. / 40.);
    }
}
