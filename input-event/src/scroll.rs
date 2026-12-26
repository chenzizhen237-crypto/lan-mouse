use num_enum::{IntoPrimitive, TryFromPrimitive};

use crate::PointerEvent;

/// Fine scrolling, usually with two fingers on a touchpad. An ordinary mouse
/// wheel is [`PointerEvent::AxisDiscrete120`].
///
/// Points and lines are the same distance in different units, each as precise as
/// the system reports it. Positive is up and to the left, as if a wheel was turned
/// away from the user or tilted to the left, no matter whether the sending device
/// uses natural scrolling. This is the opposite of [`PointerEvent::AxisDiscrete120`]
/// on both axes.
///
/// A system which only has wheels can use three lines per notch and ten points per
/// line. That is on Windows, where a notch is a `delta` of 120:
///
/// ```text
/// WM_MOUSEWHEEL   (positive: away from the user)  lines_y =  delta / 40
/// WM_MOUSEHWHEEL  (positive: to the right)        lines_x = -delta / 40
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    pub phase: ScrollPhase,
    /// in points, which are pixels on most systems
    pub dx: f32,
    pub dy: f32,
    /// in lines, one notch of a wheel is three of them
    pub lines_x: f32,
    pub lines_y: f32,
}

/// Part of a gesture. The fingers move from `Began` to `Ended` or `Cancelled`,
/// what follows is momentum. It is always created by the sending device.
///
/// The numbers are part of the network protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
#[repr(u8)]
pub enum ScrollPhase {
    /// not a gesture, or the system does not tell
    #[default]
    None,
    /// The fingers touch the pad. `Began` or `Cancelled` follows.
    MayBegin,
    Began,
    Changed,
    Ended,
    Cancelled,
    MomentumBegan,
    MomentumChanged,
    MomentumEnded,
}

impl ScrollPhase {
    /// whether this is the first event of a gesture
    pub fn begins(self) -> bool {
        matches!(self, Self::MayBegin | Self::Began)
    }

    /// whether the fingers or the momentum come to a stop
    pub fn ends(self) -> bool {
        matches!(self, Self::Ended | Self::Cancelled | Self::MomentumEnded)
    }

    /// whether there may be any number of these in a row
    pub fn continues(self) -> bool {
        matches!(self, Self::None | Self::Changed | Self::MomentumChanged)
    }
}

impl Scroll {
    /// Add the event after this one, if nothing gets lost by that. Returns
    /// whether that is the case.
    pub fn merge(&mut self, next: &Self) -> bool {
        let merge = self.phase == next.phase && self.phase.continues();
        if merge {
            self.dx += next.dx;
            self.dy += next.dy;
            self.lines_x += next.lines_x;
            self.lines_y += next.lines_y;
        }
        merge
    }

    /// The same for those who do not know about gestures, vertical first.
    pub fn into_axis_events(self) -> impl Iterator<Item = PointerEvent> {
        let axes = [(0, self.dy), (1, self.dx)].into_iter();
        axes.filter(|&(_, value)| value != 0.)
            .map(|(axis, value)| PointerEvent::Axis {
                time: 0,
                axis,
                value: value.into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll(phase: ScrollPhase) -> Scroll {
        Scroll {
            phase,
            dx: 1.,
            dy: -3.,
            lines_x: 0.125,
            lines_y: -0.25,
        }
    }

    #[test]
    fn only_the_same_phase_is_merged() {
        for (a, a_continues) in [
            (ScrollPhase::None, true),
            (ScrollPhase::MayBegin, false),
            (ScrollPhase::Began, false),
            (ScrollPhase::Changed, true),
            (ScrollPhase::Ended, false),
            (ScrollPhase::Cancelled, false),
            (ScrollPhase::MomentumBegan, false),
            (ScrollPhase::MomentumChanged, true),
            (ScrollPhase::MomentumEnded, false),
        ] {
            for b in 0..=8 {
                let b = ScrollPhase::try_from(b).unwrap();
                let mut merged = scroll(a);
                assert_eq!(
                    merged.merge(&scroll(b)),
                    a == b && a_continues,
                    "{a:?} {b:?}"
                );
            }
        }
        let mut merged = scroll(ScrollPhase::Changed);
        merged.merge(&scroll(ScrollPhase::Changed));
        let sum = (merged.dx, merged.dy, merged.lines_x, merged.lines_y);
        assert_eq!(sum, (2., -6., 0.25, -0.5));
    }

    #[test]
    fn without_gestures_only_the_distance_is_left() {
        let axis = |axis, value| PointerEvent::Axis {
            time: 0,
            axis,
            value,
        };
        let events = |scroll: Scroll| scroll.into_axis_events().collect::<Vec<_>>();
        let both = scroll(ScrollPhase::Changed);
        assert_eq!(events(both), [axis(0, -3.), axis(1, 1.)]);
        assert_eq!(events(Scroll { dx: 0., ..both }), [axis(0, -3.)]);
        assert_eq!(events(Scroll { dy: 0., ..both }), [axis(1, 1.)]);
        let end = Scroll {
            phase: ScrollPhase::Ended,
            ..Default::default()
        };
        assert_eq!(events(end), []);
    }
}
