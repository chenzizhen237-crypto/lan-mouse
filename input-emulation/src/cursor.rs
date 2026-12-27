//! Where the cursor is, without asking the system for every event.
//!
//! Asking is slow, and the answer may be outdated: the system handles posted
//! events later, so right after some motion it still reports an earlier
//! position. Continuing from there would lose the motion in between. It may also
//! drop fractions, so that slow motion never gets anywhere.
//!
//! So the position is tracked here, and compared with the system's every
//! [`CHECK_INTERVAL`] while there is motion. If the system reports a position we
//! have not been at recently, something else moved the cursor, and we continue
//! from there. The displays are looked up again at the same time.
//!
//! What this cannot detect:
//! - Something else moves the cursor to within a pixel of where we have been in
//!   the last [`SETTLE_TIME`]. We continue from our own position then.
//! - Something else moves the cursor between two checks. The next motion takes it
//!   back, until the check corrects that. The same goes for displays.
//!
//! The caller provides the clock and the system.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// after this time the system has certainly handled what we posted
const SETTLE_TIME: Duration = Duration::from_millis(250);
/// limits how many positions are remembered, a mouse sends up to 1000 per second
const MAX_POSTED: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Point {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

impl Point {
    /// the same position, apart from rounding by the system
    fn is_near(self, other: Self) -> bool {
        (self.x - other.x).abs() < 1. && (self.y - other.y).abs() < 1.
    }
}

/// area of a display, `max_x` and `max_y` do not belong to it
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Display {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Display {
    /// `None` if it is empty, which the system reports for displays which do not
    /// exist anymore, or invalid.
    pub(crate) fn new(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        let valid = [x, y, width, height].iter().all(|v| v.is_finite());
        (valid && width >= 1. && height >= 1.).then_some(Self {
            min_x: x,
            min_y: y,
            max_x: x + width,
            max_y: y + height,
        })
    }

    fn contains(&self, Point { x, y }: Point) -> bool {
        (self.min_x..self.max_x).contains(&x) && (self.min_y..self.max_y).contains(&y)
    }

    /// closest pixel
    fn clamp(&self, Point { x, y }: Point) -> Point {
        Point {
            x: x.clamp(self.min_x, self.max_x - 1.),
            y: y.clamp(self.min_y, self.max_y - 1.),
        }
    }

    fn distance_squared(&self, point: Point) -> f64 {
        let closest = self.clamp(point);
        (closest.x - point.x).powi(2) + (closest.y - point.y).powi(2)
    }
}

/// the system
pub(crate) trait Screen {
    fn cursor(&self) -> Option<Point>;
    /// `None` if they are not known at the moment
    fn displays(&self) -> Option<Vec<Display>>;
}

/// motion to post
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Move {
    pub(crate) to: Point,
    /// Whole pixels the mouse moved, regardless of the edges of the displays.
    /// What is missing is part of the next one.
    pub(crate) delta: (i64, i64),
}

#[derive(Debug, Default)]
pub(crate) struct CursorTracker {
    position: Option<Point>,
    /// where we have been recently, oldest first, ends with the current position
    posted: VecDeque<(Instant, Point)>,
    displays: Vec<Display>,
    checked: Option<Instant>,
    /// motion not included in a [`Move::delta`] yet
    remainder: (f64, f64),
}

impl CursorTracker {
    /// Compare with the system before the next event.
    pub(crate) fn resync(&mut self) {
        self.checked = None;
    }

    /// current position, `None` if the system does not tell
    pub(crate) fn position(&mut self, now: Instant, screen: &impl Screen) -> Option<Point> {
        let recent = self
            .checked
            .is_some_and(|checked| now.saturating_duration_since(checked) < CHECK_INTERVAL);
        if self.position.is_some() && recent {
            return self.position;
        }
        self.checked = Some(now);
        if let Some(displays) = screen.displays() {
            self.displays = displays;
        }
        if let Some(cursor) = screen.cursor() {
            if !self.explains(cursor, now) {
                self.position = Some(cursor);
                self.posted = VecDeque::from([(now, cursor)]);
            }
        }
        self.position
    }

    /// Whether the cursor can be there because of what we did.
    fn explains(&mut self, cursor: Point, now: Instant) -> bool {
        // The system may report a position until a while after the next one was
        // posted, however old it is. The last one is always kept.
        while self
            .posted
            .get(1)
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > SETTLE_TIME)
        {
            self.posted.pop_front();
        }
        self.posted.iter().any(|(_, p)| p.is_near(cursor))
    }

    /// Continue from this point, or the closest one on a display. Returns that point,
    /// `None` if there is no display.
    pub(crate) fn place(
        &mut self,
        point: Point,
        now: Instant,
        screen: &impl Screen,
    ) -> Option<Point> {
        self.resync();
        self.position(now, screen);
        if self.displays.is_empty() {
            return None;
        }
        let to = self.limit(point, point);
        self.moved_to(to, now);
        Some(to)
    }

    fn moved_to(&mut self, to: Point, now: Instant) {
        self.position = Some(to);
        if self.posted.len() == MAX_POSTED {
            self.posted.pop_front();
        }
        self.posted.push_back((now, to));
    }

    pub(crate) fn move_by(
        &mut self,
        dx: f64,
        dy: f64,
        now: Instant,
        screen: &impl Screen,
    ) -> Option<Move> {
        let from = self.position(now, screen)?;
        // Differences of finite numbers may still be too large. All of this is
        // summed up, so nothing could move the cursor afterwards.
        let finite = |delta: f64| if delta.is_finite() { delta } else { 0. };
        let (dx, dy) = (finite(dx), finite(dy));
        let to = self.limit(
            from,
            Point {
                x: from.x + dx,
                y: from.y + dy,
            },
        );
        self.moved_to(to, now);

        let whole = |remainder: &mut f64, delta: f64| {
            *remainder += delta;
            let whole = remainder.trunc();
            *remainder -= whole;
            whole as i64
        };
        let delta = (
            whole(&mut self.remainder.0, dx),
            whole(&mut self.remainder.1, dy),
        );
        Some(Move { to, delta })
    }

    /// Stay on the current display, unless there is another one at `to`.
    fn limit(&self, from: Point, to: Point) -> Point {
        if self.displays.iter().any(|display| display.contains(to)) {
            return to;
        }
        // The cursor may be on none, e.g. because the display was removed.
        let current = self.displays.iter().min_by(|a, b| {
            a.distance_squared(from)
                .total_cmp(&b.distance_squared(from))
        });
        match current {
            Some(display) => display.clamp(to),
            None => from,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const MS: Duration = Duration::from_millis(1);
    const EVENT: Duration = Duration::from_millis(8);

    fn point(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn display(x: f64, y: f64, width: f64, height: f64) -> Display {
        Display::new(x, y, width, height).unwrap()
    }

    /// A system which drops fractions and takes a while to handle events.
    struct System {
        now: Instant,
        latency: Duration,
        cursor: Point,
        posted: VecDeque<(Instant, Point)>,
        displays: Option<Vec<Display>>,
        queries: Cell<usize>,
        tracker: CursorTracker,
    }

    impl Screen for (&Cell<usize>, Point, &Option<Vec<Display>>) {
        fn cursor(&self) -> Option<Point> {
            self.0.set(self.0.get() + 1);
            Some(self.1)
        }
        fn displays(&self) -> Option<Vec<Display>> {
            self.2.clone()
        }
    }

    impl System {
        fn new(cursor: Point, displays: Vec<Display>) -> Self {
            Self {
                now: Instant::now(),
                latency: Duration::ZERO,
                cursor,
                posted: VecDeque::new(),
                displays: Some(displays),
                queries: Cell::new(0),
                tracker: CursorTracker::default(),
            }
        }

        fn wait(&mut self, duration: Duration) {
            self.now += duration;
            while let Some(&(at, to)) = self.posted.front() {
                if at + self.latency > self.now {
                    break;
                }
                self.cursor = point(to.x.floor(), to.y.floor());
                self.posted.pop_front();
            }
        }

        fn move_by(&mut self, dx: f64, dy: f64) -> Move {
            self.wait(EVENT);
            let screen = (&self.queries, self.cursor, &self.displays);
            let moved = self.tracker.move_by(dx, dy, self.now, &screen).unwrap();
            self.posted.push_back((self.now, moved.to));
            moved
        }
    }

    fn single() -> Vec<Display> {
        vec![display(0., 0., 1920., 1080.)]
    }

    #[test]
    fn slow_motion_is_not_lost() {
        let mut system = System::new(point(100., 100.), single());
        let mut delta = (0, 0);
        let mut to = Point::default();
        for _ in 0..80 {
            let moved = system.move_by(0.125, -0.25);
            delta = (delta.0 + moved.delta.0, delta.1 + moved.delta.1);
            to = moved.to;
        }
        assert_eq!(to, point(110., 80.));
        assert_eq!(delta, (10, -20));
    }

    #[test]
    fn invalid_motion_has_no_lasting_effect() {
        let mut system = System::new(point(100., 100.), single());
        system.move_by(0.5, 0.);
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(system.move_by(invalid, invalid).delta, (0, 0));
        }
        let moved = system.move_by(0.5, 3.);
        assert_eq!((moved.to, moved.delta), (point(101., 103.), (1, 3)));
    }

    #[test]
    fn fractions_survive_pauses() {
        let mut system = System::new(point(100., 100.), single());
        for _ in 0..8 {
            system.move_by(0.25, 0.);
            system.wait(MS * 2_000);
        }
        assert_eq!(system.tracker.position, Some(point(102., 100.)));
    }

    #[test]
    fn late_system_does_not_take_motion_back() {
        let mut system = System::new(point(100., 100.), single());
        system.latency = MS * 60;
        for _ in 0..100 {
            system.move_by(5., 2.);
        }
        assert_eq!(system.tracker.position, Some(point(600., 300.)));
    }

    #[test]
    fn late_system_after_a_pause() {
        let mut system = System::new(point(100., 100.), single());
        system.latency = MS * 60;
        system.move_by(5., 0.);
        system.wait(MS * 1_000);
        // it still reports the position from before the pause
        for _ in 0..20 {
            system.move_by(5., 0.);
        }
        assert_eq!(system.tracker.position, Some(point(205., 100.)));
    }

    #[test]
    fn system_is_rarely_asked() {
        let mut system = System::new(point(100., 100.), single());
        for _ in 0..125 {
            system.move_by(1., 0.);
        }
        // a second, checked every 50ms
        assert!(system.queries.get() <= 20, "{}", system.queries.get());
    }

    #[test]
    fn continues_from_where_something_else_moved_the_cursor() {
        // right away after a pause, or if it was announced
        for pause in [MS * 1_000, Duration::ZERO] {
            let mut system = System::new(point(100., 100.), single());
            system.move_by(5., 0.);
            system.wait(pause);
            system.posted.clear();
            system.cursor = point(900., 500.);
            system.tracker.resync();
            assert_eq!(system.move_by(5., 0.).to, point(905., 500.));
        }
    }

    #[test]
    fn interference_during_motion_is_noticed_at_the_next_check() {
        let mut system = System::new(point(100., 100.), single());
        for _ in 0..20 {
            system.move_by(1., 0.);
        }
        // something else keeps moving the cursor, e.g. a mouse on this device
        let start = system.now;
        loop {
            system.posted.clear();
            system.cursor = point(900., 500.);
            if system.move_by(1., 0.).to == point(901., 500.) {
                break;
            }
            assert!(system.now - start <= CHECK_INTERVAL + EVENT);
        }
    }

    #[test]
    fn where_we_have_been_long_ago_counts_as_interference() {
        let mut system = System::new(point(100., 100.), single());
        for _ in 0..100 {
            system.move_by(5., 0.);
        }
        system.wait(MS * 1_000);
        system.cursor = point(100., 100.);
        assert_eq!(system.move_by(5., 0.).to, point(105., 100.));
    }

    #[test]
    fn stays_on_the_displays() {
        let right = display(1920., 200., 1000., 500.);
        let mut system = System::new(point(1900., 300.), vec![single()[0], right]);
        // there is a display
        assert_eq!(system.move_by(50., 0.).to, point(1950., 300.));
        // there is none, stay on this one
        assert_eq!(system.move_by(0., -500.).to, point(1950., 200.));
        assert_eq!(system.move_by(5_000., 0.).to, point(2919., 200.));
        // the delta does not end at the edge
        assert_eq!(system.move_by(7., 0.).delta, (7, 0));
    }

    #[test]
    fn slow_motion_reaches_the_next_display() {
        let right = display(1920., 0., 1920., 1080.);
        let mut system = System::new(point(1919., 300.), vec![single()[0], right]);
        for _ in 0..5 {
            system.move_by(0.25, 0.);
        }
        assert_eq!(system.tracker.position, Some(point(1920.25, 300.)));
    }

    #[test]
    fn removed_display() {
        let right = display(1920., 0., 1920., 1080.);
        let mut system = System::new(point(3_000., 300.), vec![single()[0], right]);
        system.move_by(1., 0.);
        // the system has not moved the cursor to the remaining display
        system.displays = Some(single());
        system.wait(CHECK_INTERVAL);
        assert_eq!(system.move_by(1., 0.).to, point(1919., 300.));
    }

    #[test]
    fn rearranged_displays() {
        let mut system = System::new(point(10., 300.), single());
        assert_eq!(system.move_by(-50., 0.).to, point(0., 300.));
        system.displays = Some(vec![single()[0], display(-800., 0., 800., 600.)]);
        system.wait(CHECK_INTERVAL);
        assert_eq!(system.move_by(-50., 0.).to, point(-50., 300.));
    }

    #[test]
    fn placed_cursor_is_where_motion_continues() {
        let right = display(1920., 200., 1000., 500.);
        let mut system = System::new(point(100., 100.), vec![single()[0], right]);
        // which takes a while to notice
        system.latency = MS * 60;
        system.move_by(5., 0.);
        for (to, expected) in [
            (point(1921., 300.), point(1921., 300.)),
            // the displays have changed in the meantime
            (point(5_000., 0.), point(2919., 200.)),
        ] {
            let screen = (&system.queries, system.cursor, &system.displays);
            let placed = system.tracker.place(to, system.now, &screen);
            assert_eq!(placed, Some(expected));
            system.posted.push_back((system.now, expected));
            let moved = system.move_by(-3., 1.);
            assert_eq!(moved.to, point(expected.x - 3., expected.y + 1.));
        }
        // not without knowing where it can be
        let screen = (&system.queries, system.cursor, &None);
        let mut tracker = CursorTracker::default();
        assert_eq!(tracker.place(point(1., 1.), system.now, &screen), None);
    }

    #[test]
    fn unknown_displays() {
        // briefly unknown: the last ones are used
        let mut system = System::new(point(1_900., 300.), single());
        system.move_by(1., 0.);
        system.displays = None;
        system.wait(CHECK_INTERVAL);
        assert_eq!(system.move_by(100., 0.).to, point(1_919., 300.));
        // there is none at all
        let mut system = System::new(point(100., 100.), vec![]);
        assert_eq!(system.move_by(5., 0.).to, point(100., 100.));
    }

    #[test]
    fn invalid_displays() {
        assert_eq!(Display::new(0., 0., 0., 0.), None);
        assert_eq!(Display::new(0., 0., f64::NAN, 1080.), None);
        assert_eq!(Display::new(0., 0., f64::INFINITY, 1080.), None);
        assert!(Display::new(-1440., -900., 1440., 900.).is_some());
    }

    #[test]
    fn nearest_display_is_used_if_the_cursor_is_on_none() {
        let left = display(-1440., 0., 1440., 900.);
        let mut tracker = CursorTracker {
            displays: vec![left, single()[0]],
            ..Default::default()
        };
        let limit = |tracker: &CursorTracker, x, y| tracker.limit(point(x, y), point(x, y));
        assert_eq!(limit(&tracker, 3_000., 500.), point(1_919., 500.));
        assert_eq!(limit(&tracker, -2_000., 500.), point(-1_440., 500.));
        tracker.displays = vec![display(1920., 1080., 1920., 1080.), single()[0]];
        assert_eq!(limit(&tracker, -50., -50.), point(0., 0.));
        assert_eq!(limit(&tracker, 4_000., 2_500.), point(3_839., 2_159.));
    }
}
