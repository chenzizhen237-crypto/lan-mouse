//! How far the cursor has to be pushed against an edge until it crosses it.
//!
//! The end of the screen is also where people aim at: the menu bar, a corner, a scroll
//! bar. Without any resistance, touching it is the same as leaving. It is measured as the
//! distance which the hand moves on while the cursor is already at the edge, so a quick
//! motion crosses at once.
//!
//! In a corner this is not enough: people throw the cursor there because it stops, and a
//! fast throw goes as far as a push. Only there, what comes right after the cursor has
//! arrived does not count.
//!
//! A hand which goes along the edge, down into a menu for instance, always drifts a bit
//! outwards. So what is pushed only counts while the motion is not mostly along the edge.
//!
//! This only calculates, it does not depend on a system.

use crate::{Display, Position, gate::Slot};

/// Anywhere on an edge. Only touching it is not enough.
const EDGE_PUSH: f64 = 12.;
/// Right after the cursor has crossed or was in a corner, until it was [`AWAY`] from the
/// edge. A hand which comes to rest moves some points back and forth.
const RETURN_PUSH: f64 = 60.;
/// In the corners and at the menu bar: more than a hand usually overshoots.
const CORNER_PUSH: f64 = 250.;
/// How long a corner is. The menu bar is up to 44 high.
const CORNER: f64 = 48.;
/// How long the cursor has to be in a corner until a push counts: longer than the rest of a
/// throw. There is no such wait at any other part of an edge.
const CORNER_REST_MS: u64 = 150;
/// This near to a corner, motion towards it is not meant to cross the edge.
const APPROACH: f64 = 240.;
/// How much of the way along the edge is subtracted there.
const APPROACH_ASIDE: f64 = 2.;
/// The same in a corner and at the menu bar, where a hand also slides along the edge.
const CORNER_ASIDE: f64 = 1.;
/// Anywhere, motion which goes less than this outwards for each point along the edge is
/// not a push, and ends the one before.
const ALONG: f64 = 0.5;
/// How much of a push has to remain without that. With both of these at one half, nothing
/// changes for a push at up to 45 degrees.
const DIRECT: f64 = 0.5;
/// Farther from the edge than this, the cursor has left it.
const AWAY: f64 = 24.;
/// Two pushes with more time in between do not add up.
const PAUSE_MS: u64 = 400;
/// The last position on a display is up to one point before its edge.
const AT_EDGE: f64 = 1.5;

/// motion of the cursor, and where it is afterwards
#[derive(Clone, Copy, Debug)]
pub(crate) struct Motion {
    pub(crate) x: f64,
    pub(crate) y: f64,
    /// may be more than the cursor could move
    pub(crate) dx: f64,
    pub(crate) dy: f64,
}

/// where something may be crossed
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Line {
    pub(crate) slot: Slot,
    pub(crate) pos: Position,
    /// where the edge is
    pub(crate) at: f64,
}

impl Line {
    /// how far this is from the edge, on the inner side of it
    fn distance(&self, (x, y): (f64, f64)) -> f64 {
        match self.pos {
            Position::Left => x - self.at,
            Position::Right => self.at - x,
            Position::Top => y - self.at,
            Position::Bottom => self.at - y,
        }
    }

    /// where this is along the edge
    fn along(&self, (x, y): (f64, f64)) -> f64 {
        match self.pos {
            Position::Left | Position::Right => y,
            Position::Top | Position::Bottom => x,
        }
    }

    /// how far it goes outwards
    fn outwards(&self, motion: &Motion) -> f64 {
        match self.pos {
            Position::Left => -motion.dx,
            Position::Right => motion.dx,
            Position::Top => -motion.dy,
            Position::Bottom => motion.dy,
        }
    }
}

/// what has already been pushed
#[derive(Clone, Copy, Debug)]
struct Against {
    line: Line,
    distance: f64,
    /// the same without what is only drift, see [`ALONG`]
    direct: f64,
    /// when it was pushed last
    at: u64,
    /// since when the cursor is in the corner, if it is
    corner: Option<u64>,
}

impl Against {
    /// with this much more of both
    fn with(self, distance: f64, direct: f64) -> Self {
        let direct = (self.direct + direct).max(0.);
        let distance = match direct > 0. {
            true => (self.distance + distance).max(0.),
            // it was only drift
            false => 0.,
        };
        Self {
            distance,
            direct,
            ..self
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Push {
    /// `None` if it is not known where the cursor was
    last: Option<(f64, f64)>,
    against: Option<Against>,
    /// where the cursor may be only because it has just crossed, or was in a corner
    fresh: Vec<Line>,
}

impl Push {
    /// The cursor has crossed one of these, which are all there are.
    pub(crate) fn crossed(&mut self, lines: Vec<Line>) {
        *self = Self {
            fresh: lines,
            ..Default::default()
        };
    }

    /// These have changed, usually because a peer has entered or left. Then the cursor is
    /// where the peer has left it, and its last motion may still arrive. What was pushed
    /// before was not meant for them.
    pub(crate) fn changed(&mut self, lines: impl IntoIterator<Item = Line>) {
        self.against = None;
        self.fresh.extend(lines);
    }

    /// The cursor has moved without being able to cross anything.
    pub(crate) fn moved(&mut self, motion: Motion) {
        let to = (motion.x, motion.y);
        self.last = Some(to);
        self.against = None;
        self.fresh.retain(|line| line.distance(to).abs() < AWAY);
    }

    /// Whether this motion crosses the edge which is in its way, if there is one.
    pub(crate) fn crosses(
        &mut self,
        line: Option<Line>,
        motion: Motion,
        displays: &[Display],
        now: u64,
    ) -> bool {
        let to = (motion.x, motion.y);
        let last = self.last.replace(to);
        self.fresh.retain(|line| line.distance(to).abs() < AWAY);
        let before = self.against.take().filter(|before| {
            before.line.distance(to).abs() < AWAY && now.saturating_sub(before.at) <= PAUSE_MS
        });
        let Some(line) = line else {
            // a hand is not that steady, so moving back a bit does not undo all of it
            self.against = before.map(|before| {
                let back = before.line.outwards(&motion).min(0.);
                let along = last.map_or(0., |last| before.line.along(to) - before.line.along(last));
                before.with(back, back - ALONG * along.abs())
            });
            return false;
        };
        // it only gets there with the next motion, or never
        if line.distance(to) > AT_EDGE {
            return false;
        }
        let outwards = line.outwards(&motion);
        // a part of the way was still on the display
        let way = last.map_or(0., |last| line.distance(last));
        let beyond = if way > AT_EDGE {
            outwards - way
        } else {
            outwards
        };
        let corner = Corner::near(line, to, displays);
        // Not what the hand has moved: once the cursor is in the corner, it cannot go on.
        let along = last.map_or(0., |last| line.along(to) - line.along(last));
        let aside = if corner.approaches(along) {
            APPROACH_ASIDE * along.abs()
        } else if corner.inside {
            CORNER_ASIDE * along.abs()
        } else {
            0.
        };
        // what was pushed in a corner does not count below it
        let before = before.filter(|b| {
            (b.line.pos, b.line.at) == (line.pos, line.at) && (corner.inside || b.corner.is_none())
        });
        let since = before.map_or(now, |b| b.corner.unwrap_or(b.at));
        let counts = !corner.inside || now.saturating_sub(since) >= CORNER_REST_MS;
        let beyond = if counts { beyond.max(0.) } else { 0. };
        // only of the part of this motion which was at the edge
        let drift = ALONG * along.abs() * beyond / outwards;
        let nothing = Against {
            line,
            distance: 0.,
            direct: 0.,
            at: now,
            corner: None,
        };
        let push = before.unwrap_or(nothing);
        let push = Against {
            line,
            at: now,
            corner: corner.inside.then_some(since),
            ..push.with(beyond - aside, beyond - drift)
        };
        self.against = Some(push);

        let mut needed = EDGE_PUSH;
        if self.fresh.contains(&line) {
            needed = needed.max(RETURN_PUSH);
        }
        if corner.inside {
            needed = needed.max(CORNER_PUSH);
            // for when it leaves the corner along the edge
            if !self.fresh.contains(&line) {
                self.fresh.push(line);
            }
        }
        push.distance >= needed && push.direct >= DIRECT * needed
    }
}

/// what is at the ends of an edge
#[derive(Debug, Default)]
struct Corner {
    /// in a corner or at the menu bar
    inside: bool,
    /// near the beginning and near the end
    near: [bool; 2],
}

impl Corner {
    fn near(line: Line, (x, y): (f64, f64), displays: &[Display]) -> Self {
        let upright = matches!(line.pos, Position::Left | Position::Right);
        let along = line.along((x, y));
        // of the display: its edge on this side, and from where to where that is
        let edge = |d: &Display| {
            let [left, right] = [d.x, d.x + d.width].map(f64::from);
            let [top, bottom] = [d.y, d.y + d.height].map(f64::from);
            match line.pos {
                Position::Left => (left, top, bottom),
                Position::Right => (right, top, bottom),
                Position::Top => (top, left, right),
                Position::Bottom => (bottom, left, right),
            }
        };
        let on = |along: f64| {
            let found = displays.iter().map(edge);
            let mut found =
                found.filter(|&(at, from, to)| at == line.at && (from..to).contains(&along));
            found.next()
        };
        let Some((_, from, to)) = on(along) else {
            return Self::default();
        };
        // every display has a menu bar, even below another one
        let is_corner = [upright || on(from - 1.).is_none(), on(to).is_none()];
        let near = |distance: f64| {
            let [begin, end] = is_corner;
            [
                begin && along - from < distance,
                end && to - along <= distance,
            ]
        };
        Self {
            inside: line.pos == Position::Top || near(CORNER).contains(&true),
            near: near(APPROACH),
        }
    }

    /// whether this motion along the edge goes to a corner which is near
    fn approaches(&self, along: f64) -> bool {
        let [begin, end] = self.near;
        begin && along < 0. || end && along > 0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Display = Display {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    const RIGHT: Line = Line {
        slot: 1,
        pos: Position::Right,
        at: 1920.,
    };
    const TOP: Line = Line {
        slot: 1,
        pos: Position::Top,
        at: 0.,
    };

    /// a hand which moves the cursor, with one event every 8ms
    struct Hand {
        push: Push,
        displays: Vec<Display>,
        line: Line,
        x: f64,
        y: f64,
        now: u64,
    }

    impl Hand {
        fn at(x: f64, y: f64) -> Self {
            Self {
                push: Push::default(),
                displays: vec![DISPLAY],
                line: RIGHT,
                x,
                y,
                now: 10_000,
            }
        }

        /// Returns after how many events it has crossed the edge.
        fn moves(&mut self, deltas: impl IntoIterator<Item = (f64, f64)>) -> Option<usize> {
            for (i, (dx, dy)) in deltas.into_iter().enumerate() {
                self.now += 8;
                // it stays on the display
                self.x = (self.x + dx).clamp(0., 1919.);
                self.y = (self.y + dy).clamp(0., 1079.);
                let (x, y) = (self.x, self.y);
                let motion = Motion { x, y, dx, dy };
                // what the backend asks for, and all that was necessary before
                let outwards = self.line.outwards(&motion);
                let reaches = outwards > 0. && self.line.distance((x, y)) <= outwards;
                let line = reaches.then_some(self.line);
                if self.push.crosses(line, motion, &self.displays, self.now) {
                    self.push.crossed(vec![self.line]);
                    return Some(i + 1);
                }
            }
            None
        }

        /// Comes back from the other device, just inside of the edge.
        fn returned(y: f64) -> Self {
            let mut hand = Self::at(1918., y);
            hand.push.crossed(vec![RIGHT]);
            hand
        }
    }

    #[test]
    fn menu_bar_in_the_corner_can_be_used() {
        // up to the right, along the edge into the corner
        let mut hand = Hand::at(1500., 300.);
        let into_the_corner = [
            (180., -90.),
            (160., -80.),
            (120., -60.),
            (80., -40.),
            (40., -20.),
            (15., -8.),
        ];
        assert_eq!(hand.moves(into_the_corner), None);
        assert_eq!((hand.x, hand.y), (1919., 2.));
        // to what is at its end, and against that
        assert_eq!(hand.moves([(-30., 0.); 5]), None);
        assert_eq!(hand.moves([(25., 0.); 10]), None);
        assert_eq!(hand.moves([(3., 1.), (-2., -1.), (2., 0.)]), None);
    }

    #[test]
    fn throw_into_the_corner_does_not_cross() {
        let throw = [180., 220., 260., 240., 160., 100., 50., 20., 5.];
        for speed in [1., 1.1, 1.5, 2.] {
            // from where it ends at the menu bar
            for (degrees, y) in [(0_f64, 10.), (6., 100.), (15., 270.)] {
                let up = degrees.to_radians().tan();
                let mut hand = Hand::at(900., y);
                let throw = throw.map(|dx| (dx * speed, -dx * speed * up));
                assert_eq!(hand.moves(throw), None, "{speed} {degrees}");
                assert_eq!(hand.x, 1919.);
                // the hand rests for a moment, but never completely
                hand.now += 200;
                let jitter = [(3., 1.), (-2., -1.), (2., 0.), (4., -2.), (-3., 1.)];
                for _ in 0..8 {
                    assert_eq!(hand.moves(jitter), None, "{speed} {degrees}");
                }
            }
        }
    }

    #[test]
    fn sliding_along_the_menu_bar_does_not_cross() {
        // to its end, and a bit further
        let mut hand = Hand::at(1000., 10.);
        assert_eq!(hand.moves([(25., 0.); 50]), None);
        // against the upper edge, with a device above
        let mut hand = Hand::at(300., 10.);
        hand.line = TOP;
        assert_eq!(hand.moves([(8., -3.); 190]), None);
        // up along the edge into the corner, and against its end
        let mut hand = Hand::at(1919., 230.);
        assert_eq!(hand.moves([(10., -10.); 20]), None);
        assert_eq!(hand.moves([(60., -20.); 8]), None);
    }

    /// downwards from the upper corner, and upwards from the lower one
    const FROM_CORNERS: [(f64, f64); 2] = [(10., 1.), (1070., -1.)];

    /// All along the edge with `speed` for each event. The hand drifts outwards by 1.
    fn slide(speed: f64, towards: f64) -> Vec<(f64, f64)> {
        vec![(1., speed * towards); (1000. / speed) as usize]
    }

    /// the same with a hand which is not steady
    fn unsteady_slide(speed: f64, towards: f64) -> Vec<(f64, f64)> {
        let jitter = [
            (1., 0.),
            (0., 0.),
            (2., 1.),
            (1., -1.),
            (-1., 1.),
            (3., 0.),
            (0., -1.),
            (2., 0.),
        ];
        let jitter = jitter.into_iter().cycle();
        let slide = jitter.map(|(dx, dy)| (dx, (speed + dy) * towards));
        slide.take((1000. / speed) as usize).collect()
    }

    #[test]
    fn going_along_the_whole_edge_does_not_cross() {
        for (y, towards) in FROM_CORNERS {
            for speed in [2., 3., 4., 8., 16., 40.] {
                let mut hand = Hand::at(1919., y);
                assert_eq!(hand.moves(slide(speed, towards)), None, "{y} {speed}");
                assert!((hand.y - y).abs() > 950.);
            }
            for speed in [3., 4., 8., 16., 40.] {
                let mut hand = Hand::at(1919., y);
                let slide = unsteady_slide(speed, towards);
                assert_eq!(hand.moves(slide), None, "{y} {speed}");
            }
            // clearly outwards from time to time, but not far
            let mut hand = Hand::at(1919., y);
            for _ in 0..25 {
                assert_eq!(hand.moves([(3., 2. * towards); 5]), None, "{y}");
                assert_eq!(hand.moves([(0., 10. * towards); 3]), None, "{y}");
            }
        }
        // not from a corner: slowly, so that most events do not go outwards
        for dy in [1., -1.] {
            let mut hand = Hand::at(1919., 540. - 280. * dy);
            let slow = [(1., dy), (0., dy), (0., dy), (0., dy)];
            for _ in 0..140 {
                assert_eq!(hand.moves(slow), None, "{dy}");
            }
            // the drift is not a part of a push after it
            assert_eq!(hand.moves([(3., 0.); 3]), None);
            assert_eq!(hand.moves([(3., 0.); 3]), Some(1));
            // in a bend
            let mut hand = Hand::at(1919., 540. - 280. * dy);
            let bend = [2., 2., 2., 2., 2., 2., 2., 0.];
            for _ in 0..18 {
                let bend = bend.map(|dx| (dx, if dx > 0. { 3. * dy } else { 10. * dy }));
                assert_eq!(hand.moves(bend), None, "{dy}");
            }
        }
    }

    #[test]
    fn push_in_the_corner_does_not_count_outside_of_it() {
        for (y, towards) in [(44., 1.), (1036., -1.)] {
            let mut hand = Hand::at(1919., y);
            // it counts by more than 180, which is not enough there
            assert_eq!(hand.moves([(3., 0.); 80]), None);
            assert_eq!(hand.moves(slide(8., towards)), None, "{y}");
        }
    }

    #[test]
    fn push_after_going_along_the_edge_crosses() {
        for (y, towards) in FROM_CORNERS {
            for speed in [3., 4., 8., 16., 40.] {
                for slide in [slide(speed, towards), unsteady_slide(speed, towards)] {
                    // to the middle
                    let half = slide.len() / 2;
                    // within 170ms even if it is slow
                    for (push, most) in [((25., 0.), 3), ((12., 4.), 6), ((3., 0.), 21)] {
                        let mut hand = Hand::at(1919., y);
                        assert_eq!(hand.moves(slide[..half].to_vec()), None);
                        let crossed = hand.moves(vec![push; most]);
                        assert!(crossed.is_some(), "{y} {speed} {push:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn separate_pushes_do_not_add_up() {
        let mut hand = Hand::at(1919., 5.);
        assert_eq!(hand.moves([(10., 0.); 30]), None);
        // not `PAUSE_MS`, which would be right with any value
        hand.now += 400;
        assert_eq!(hand.moves([(10., 0.); 30]), None);
        // without the pause it is one
        assert_eq!(hand.moves([(10., 0.); 30]), Some(14));
    }

    #[test]
    fn diagonal_push_near_a_corner_crosses() {
        // steadily by 25 for each event, at 15, 27, 30, 45 and 60 degrees
        for (dx, dy, events) in [
            (24.1, 6.5, 11),
            (22.3, 11.3, 43),
            (21.7, 12.5, 42),
            (17.7, 17.7, 46),
            (12.5, 21.7, 56),
        ] {
            for (y, dy) in [(200., -dy), (880., dy)] {
                let mut hand = Hand::at(1700., y);
                assert_eq!(hand.moves([(dx, dy); 99]), Some(events), "{y} {dx}");
            }
        }
        // to a device above, where all of the edge is at the menu bar
        let mut hand = Hand::at(300., 40.);
        hand.line = TOP;
        assert_eq!(hand.moves([(12., -22.); 99]), Some(45));
    }

    #[test]
    fn near_the_edge_is_not_at_the_edge() {
        // the next motion of the same length would reach it, but the hand stops
        let mut hand = Hand::at(1600., 500.);
        assert_eq!(
            hand.moves([(150., 0.), (100., 0.), (50., 0.), (0., 0.)]),
            None
        );
        // it only touches it
        assert_eq!(hand.moves([(20., 0.), (5., 0.), (-3., 0.)]), None);
    }

    #[test]
    fn cursor_which_comes_back_does_not_bounce() {
        for y in [500., 5.] {
            let mut hand = Hand::returned(y);
            let jitter = [4., 6., 8., -9., -6., 5., 7., 6., -8., -9., 3., -7.];
            for _ in 0..3 {
                assert_eq!(hand.moves(jitter.map(|dx| (dx, 1.))), None, "{y}");
            }
        }
        // a clear push crosses again without leaving the edge
        let mut hand = Hand::returned(500.);
        assert!(hand.moves([(25., 0.); 4]).is_some());
        // and once it was away, there is nothing special anymore
        let mut hand = Hand::returned(500.);
        assert_eq!(hand.moves([(-20., 0.), (-20., 0.), (20., 0.)]), None);
        assert_eq!(hand.moves([(30., 0.), (13., 0.)]), Some(2));
    }

    #[test]
    fn quick_motion_crosses_at_once() {
        let mut hand = Hand::at(1700., 500.);
        assert_eq!(hand.moves([(150., 10.); 9]), Some(2));
        let mut hand = Hand::at(1700., 400.);
        assert_eq!(hand.moves([(150., 150.); 9]), Some(2));
        // also right below the menu bar, and above the lower corner
        for y in [60., 1000.] {
            let mut hand = Hand::at(1700., y);
            assert_eq!(hand.moves([(150., 0.); 9]), Some(2), "{y}");
        }
        // the corner takes 160ms more
        for y in [5., 1070.] {
            let mut hand = Hand::at(1700., y);
            assert_eq!(hand.moves([(150., 0.); 30]), Some(22), "{y}");
            let mut hand = Hand::at(1919., y);
            assert_eq!(hand.moves([(25., 0.); 50]), Some(29), "{y}");
        }
    }

    #[test]
    fn slow_motion_crosses_soon() {
        for (dx, dy, events) in [(2., 0., 6), (1., 0., 12), (3., -1., 4), (4., 4., 3)] {
            let mut hand = Hand::at(1919., 500.);
            assert_eq!(hand.moves([(dx, dy); 20]), Some(events), "{dx} {dy}");
        }
        // also mostly along the edge, but clearly outwards
        for (dx, dy, events) in [(5., 3., 3), (3., -5., 7), (15., 26., 1)] {
            let mut hand = Hand::at(1919., 500.);
            assert_eq!(hand.moves([(dx, dy); 20]), Some(events), "{dx} {dy}");
        }
        // even if it is not steady
        let mut hand = Hand::at(1919., 500.);
        let unsteady = [3., 2., -1., 3., 3., -1., 3., 3., 3.];
        assert!(hand.moves(unsteady.map(|dx| (dx, 0.))).is_some());
    }

    #[test]
    fn rest_of_a_motion_does_not_cross_an_edge_which_has_just_appeared() {
        let mut hand = Hand::at(1919., 500.);
        // the peer which has pushed the cursor there has left
        hand.moves([(0., 0.)]);
        hand.push.changed([RIGHT]);
        assert_eq!(hand.moves([(20., 0.), (20., 0.), (10., 0.)]), None);
        // it was already pushed there, for another peer
        let mut hand = Hand::returned(500.);
        assert_eq!(hand.moves([(25., 0.); 2]), None);
        hand.push.changed([RIGHT]);
        assert_eq!(hand.moves([(25., 0.); 2]), None);
        // the cursor was not near this one
        let mut hand = Hand::at(1000., 500.);
        hand.moves([(0., 0.)]);
        hand.push.changed([RIGHT]);
        assert_eq!(hand.moves([(800., 0.), (110., 0.), (40., 0.)]), Some(3));
    }

    #[test]
    fn displays_beside_each_other_have_no_corner_between_them() {
        let below = Display { y: 1080, ..DISPLAY };
        let inside =
            |line: Line, x, y, displays: &[Display]| Corner::near(line, (x, y), displays).inside;
        assert!(inside(RIGHT, 1919., 1070., &[DISPLAY]));
        assert!(!inside(RIGHT, 1919., 1070., &[DISPLAY, below]));
        // but there is a menu bar
        assert!(inside(RIGHT, 1919., 1090., &[DISPLAY, below]));
        assert!(inside(RIGHT, 1919., 2150., &[DISPLAY, below]));
        // which is all along the upper edge
        assert!(inside(TOP, 900., 0., &[DISPLAY]));
        let bottom = Line {
            pos: Position::Bottom,
            at: 1080.,
            ..RIGHT
        };
        assert!(!inside(bottom, 900., 1079., &[DISPLAY]));
        assert!(inside(bottom, 5., 1079., &[DISPLAY]));
        // displays are not known
        assert!(!inside(RIGHT, 1919., 5., &[]));
    }
}
