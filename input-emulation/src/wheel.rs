//! Scrolling on Windows, which only knows wheels: whole units of a 120th of a notch.

use std::collections::HashMap;

use input_event::{POINTS_PER_NOTCH, PointerEvent, UNITS_PER_NOTCH};

use crate::EmulationHandle;

/// how far to turn the wheels, in the units and directions of `MOUSEINPUT`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Turn {
    /// positive is up, away from the user
    pub(crate) vertical: i32,
    /// positive is to the right
    pub(crate) horizontal: i32,
}

/// What was not scrolled yet, for each peer.
#[derive(Default)]
pub(crate) struct Wheels(HashMap<EmulationHandle, Peer>);

#[derive(Default)]
struct Peer {
    vertical: Rest,
    horizontal: Rest,
    /// Whether the content follows the fingers. Stays the same during a gesture
    /// and its momentum.
    natural: Option<bool>,
}

/// less than a unit
#[derive(Default)]
struct Rest(f64);

impl Rest {
    fn turn(&mut self, units: f64) -> i32 {
        // messages contain 16 bits
        const MAX: f64 = i16::MAX as f64;
        // Distances are sent as `f32`. Without this, a unit which consists of
        // several events might be missing until the next one.
        const TOLERANCE: f64 = 1e-3;
        let sum = self.0 + units;
        if sum.abs() > MAX {
            // nobody scrolls that far with one event
            self.0 = 0.;
            return sum.clamp(-MAX, MAX) as i32;
        }
        let whole = (sum + TOLERANCE.copysign(sum)).trunc();
        self.0 = sum - whole;
        whole as i32
    }
}

impl Wheels {
    /// `None` if this is not about scrolling. `natural` tells whether the user of this
    /// device has natural scrolling for touchpads. It does not apply to wheels.
    pub(crate) fn turn(
        &mut self,
        event: &PointerEvent,
        handle: EmulationHandle,
        natural: impl FnOnce() -> bool,
    ) -> Option<Turn> {
        let peer = self.0.entry(handle).or_default();
        let turn = match *event {
            PointerEvent::Scroll(scroll) => {
                if scroll.phase.begins() {
                    *peer = Peer::default();
                }
                let natural = *peer.natural.get_or_insert_with(natural);
                let units = |points: f32| {
                    let units = f64::from(points) * UNITS_PER_NOTCH / POINTS_PER_NOTCH;
                    if natural { -units } else { units }
                };
                Turn {
                    vertical: peer.vertical.turn(units(scroll.dy)),
                    // positive is to the left there
                    horizontal: peer.horizontal.turn(-units(scroll.dx)),
                }
            }
            // From Linux and older versions. Positive is down or to the right.
            PointerEvent::Axis { axis: 0, value, .. } => Turn {
                vertical: peer.vertical.turn(-value),
                horizontal: 0,
            },
            PointerEvent::Axis { axis: 1, value, .. } => Turn {
                vertical: 0,
                horizontal: peer.horizontal.turn(value),
            },
            PointerEvent::AxisDiscrete120 { axis: 0, value } => Turn {
                vertical: value.saturating_neg(),
                horizontal: 0,
            },
            PointerEvent::AxisDiscrete120 { axis: 1, value } => Turn {
                vertical: 0,
                horizontal: value,
            },
            _ => return None,
        };
        Some(turn)
    }

    pub(crate) fn remove(&mut self, handle: EmulationHandle) {
        self.0.remove(&handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Emulation, EmulationError, InputEmulation};
    use async_trait::async_trait;
    use input_event::{Event, Scroll, ScrollPhase, Wheel, WheelKind};
    use std::sync::{Arc, Mutex};

    fn scroll(phase: ScrollPhase, dx: f32, dy: f32) -> PointerEvent {
        PointerEvent::Scroll(Scroll {
            phase,
            dx,
            dy,
            // not used
            lines_x: f32::NAN,
            lines_y: f32::NAN,
        })
    }

    fn turn(vertical: i32, horizontal: i32) -> Turn {
        Turn {
            vertical,
            horizontal,
        }
    }

    /// total distance of several events, and how many of them turned a wheel
    fn sum(
        wheels: &mut Wheels,
        natural: bool,
        events: impl IntoIterator<Item = PointerEvent>,
    ) -> (Turn, usize) {
        let (mut total, mut count) = (Turn::default(), 0);
        for event in events {
            let turn = wheels.turn(&event, 0, || natural).expect("scrolling");
            total.vertical += turn.vertical;
            total.horizontal += turn.horizontal;
            count += usize::from(turn != Turn::default());
        }
        (total, count)
    }

    #[test]
    fn slow_scrolling_adds_up_exactly() {
        use ScrollPhase::*;
        // points of an event, number of events, units in total
        for (points, events, units) in [
            (1., 1000, 1200),
            (0.25, 1000, 300),
            (0.015625, 6400, 120),
            (100. / 120., 1200, 1200),
            (10. / 120., 1200, 120),
        ] {
            for sign in [1, -1] {
                let points = points * sign as f32;
                let gesture = std::iter::once(scroll(Began, 0., 0.))
                    .chain((0..events).map(|_| scroll(Changed, points, points)));
                let (total, _) = sum(&mut Wheels::default(), false, gesture);
                assert_eq!(total, turn(units * sign, -units * sign), "{points}");
            }
        }
    }

    #[test]
    fn every_point_scrolls_at_once() {
        let gesture = [scroll(ScrollPhase::Changed, 0., 1.); 50];
        assert_eq!(
            sum(&mut Wheels::default(), false, gesture),
            (turn(60, 0), 50)
        );
    }

    /// The momentum continues with what the fingers left.
    #[test]
    fn fast_flick_keeps_its_distance_and_direction() {
        use ScrollPhase::*;
        let flick = [
            (MayBegin, 0.),
            (Began, 3.),
            (Changed, 61.),
            (Changed, 257.),
            (Ended, 0.),
            (MomentumBegan, 243.),
            (MomentumChanged, 180.),
            (MomentumChanged, 5.),
            (MomentumChanged, 1.),
            (MomentumEnded, 0.),
        ];
        for sign in [1., -1.] {
            let events = flick.map(|(phase, dy)| scroll(phase, 0., sign * dy));
            let (total, _) = sum(&mut Wheels::default(), false, events);
            assert_eq!(total, turn(900 * sign as i32, 0));
        }
    }

    #[test]
    fn distances_beyond_the_range_keep_their_direction() {
        for (dy, vertical) in [(f32::MAX, 32767), (f32::MIN, -32767)] {
            let wheels = &mut Wheels::default();
            let huge = scroll(ScrollPhase::Changed, 0., dy);
            assert_eq!(sum(wheels, false, [huge]).0, turn(vertical, 0));
            // and are over then
            let end = scroll(ScrollPhase::Ended, 0., 0.);
            assert_eq!(sum(wheels, false, [end]).0, turn(0, 0));
        }
    }

    #[test]
    fn direction_depends_on_the_setting_of_this_device() {
        // Positive is up and to the left. Windows: up and to the right.
        for (natural, dx, dy, vertical, horizontal) in [
            (false, 0., 5., 6, 0),
            (false, 5., 0., 0, -6),
            (true, 0., 5., -6, 0),
            (true, 5., 0., 0, 6),
        ] {
            let event = scroll(ScrollPhase::Changed, dx, dy);
            let (total, _) = sum(&mut Wheels::default(), natural, [event]);
            assert_eq!(total, turn(vertical, horizontal), "{natural} {dx} {dy}");
        }
    }

    #[test]
    fn setting_does_not_change_during_a_gesture() {
        use ScrollPhase::*;
        let wheels = &mut Wheels::default();
        assert_eq!(sum(wheels, true, [scroll(Began, 0., 5.)]).0, turn(-6, 0));
        for phase in [Changed, MomentumBegan, MomentumChanged] {
            assert_eq!(sum(wheels, false, [scroll(phase, 0., 5.)]).0, turn(-6, 0));
        }
        assert_eq!(sum(wheels, false, [scroll(Began, 0., 5.)]).0, turn(6, 0));
    }

    #[test]
    fn next_gesture_does_not_begin_with_an_old_rest() {
        use ScrollPhase::*;
        let wheels = &mut Wheels::default();
        assert_eq!(sum(wheels, false, [scroll(Changed, 0.75, 0.75)]).1, 0);
        let next = [scroll(Began, 0.25, 0.25)];
        assert_eq!(sum(wheels, false, next).1, 0);
    }

    #[test]
    fn peers_do_not_share_a_rest() {
        let wheels = &mut Wheels::default();
        let event = scroll(ScrollPhase::Changed, 0., 0.5);
        for expected in [0, 1, 0, 1, 1] {
            for handle in [1, 2] {
                let turned = wheels.turn(&event, handle, || false);
                assert_eq!(turned, Some(turn(expected, 0)), "{handle}");
            }
        }
    }

    /// what a wheel which was turned on one Windows device does on another one
    #[test]
    fn wheel_notches_are_passed_on() {
        for (horizontal, delta) in [(false, 120), (false, -120), (true, 120), (true, -240)] {
            let wheel = Wheel {
                horizontal,
                delta,
                kind: WheelKind::Notches,
            };
            let expected = match horizontal {
                true => turn(0, delta.into()),
                false => turn(delta.into(), 0),
            };
            for event in [wheel.into_event(), wheel.into_discrete()] {
                // the setting for touchpads does not matter
                for natural in [false, true] {
                    let (total, _) = sum(&mut Wheels::default(), natural, [event]);
                    assert_eq!(total, expected);
                }
            }
        }
    }

    /// Both conversions are the inverse of each other, whatever a notch consists of.
    #[test]
    fn notch_of_fine_scrolling_returns_unchanged() {
        for natural in [false, true] {
            for horizontal in [false, true] {
                for delta in [1, 3, 7, 24, 40, 60, -1, -24] {
                    let wheel = Wheel {
                        horizontal,
                        delta,
                        kind: WheelKind::Fine { inverted: natural },
                    };
                    let events = std::iter::repeat_n(wheel.into_event(), 120);
                    let (total, count) = sum(&mut Wheels::default(), natural, events);
                    let units = 120 * i32::from(delta);
                    let expected = match horizontal {
                        true => turn(0, units),
                        false => turn(units, 0),
                    };
                    assert_eq!((total, count), (expected, 120), "{wheel:?}");
                }
            }
        }
    }

    /// Whole points of a Mac in the direction as before, and Linux with fractions.
    #[test]
    fn older_versions_scroll_as_before() {
        let axis = |axis, value| PointerEvent::Axis {
            time: 0,
            axis,
            value,
        };
        let wheels = &mut Wheels::default();
        for natural in [false, true] {
            for (event, expected) in [
                (axis(0, 7.), turn(-7, 0)),
                (axis(0, -7.), turn(7, 0)),
                (axis(1, 7.), turn(0, 7)),
                (axis(1, -7.), turn(0, -7)),
            ] {
                assert_eq!(sum(wheels, natural, [event]).0, expected);
            }
            assert_eq!(sum(wheels, natural, [axis(0, 0.25); 10]).0, turn(-2, 0));
            assert_eq!(sum(wheels, natural, [axis(0, -0.25); 10]).0, turn(2, 0));
        }
    }

    /// [`InputEmulation`] with everything of the Windows backend except for the
    /// system.
    struct Backend(Wheels, Arc<Mutex<Vec<(EmulationHandle, Turn)>>>);

    #[async_trait]
    impl Emulation for Backend {
        async fn consume(
            &mut self,
            event: Event,
            handle: EmulationHandle,
        ) -> Result<(), EmulationError> {
            if let Event::Pointer(event) = event {
                let turned = self.0.turn(&event, handle, || false);
                let turned = turned.filter(|&turned| turned != Turn::default());
                self.1.lock().unwrap().extend(turned.map(|t| (handle, t)));
            }
            Ok(())
        }
        async fn create(&mut self, _: EmulationHandle) {}
        async fn destroy(&mut self, handle: EmulationHandle) {
            self.0.remove(handle);
        }
        async fn terminate(&mut self) {}
        fn supports_gestures(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn nothing_scrolls_after_leaving_during_momentum() {
        use ScrollPhase::*;
        let turns = Arc::new(Mutex::new(vec![]));
        let backend = Backend(Wheels::default(), turns.clone());
        let mut emulation = InputEmulation::with_emulation(Box::new(backend));
        let event = |phase, dy| Event::Pointer(scroll(phase, 0., dy));
        for handle in [1, 2] {
            emulation.create(handle).await;
            for (phase, dy) in [(Began, 5.), (Ended, 0.), (MomentumBegan, 5.5)] {
                emulation.consume(event(phase, dy), handle).await.unwrap();
            }
        }
        assert_eq!(
            std::mem::take(&mut *turns.lock().unwrap()),
            [1, 1, 2, 2].map(|handle| (handle, turn(6, 0)))
        );

        // This is also what happens if the connection is lost.
        emulation.destroy(1).await;
        assert_eq!(*turns.lock().unwrap(), []);
        // late, and when it comes back before the momentum is over
        for back in [false, true] {
            if back {
                emulation.create(1).await;
            }
            for phase in [MomentumChanged, MomentumEnded] {
                emulation.consume(event(phase, 50.), 1).await.unwrap();
            }
        }
        assert_eq!(*turns.lock().unwrap(), []);

        // the other one continues where it was: 0.6 are left
        emulation
            .consume(event(MomentumChanged, 0.5), 2)
            .await
            .unwrap();
        assert_eq!(*turns.lock().unwrap(), [(2, turn(1, 0))]);
    }
}
