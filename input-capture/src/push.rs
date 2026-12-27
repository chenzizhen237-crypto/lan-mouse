//! How far the cursor has to be pushed against an edge until it crosses it.
//!
//! The end of the screen is also where people aim at: the menu bar, a corner, a scroll
//! bar. Without any resistance, touching it is the same as leaving. It is measured as the
//! distance which the hand moves on while the cursor is already at the edge, so a quick
//! motion crosses at once and nobody ever has to wait.
//!
//! This only calculates, it does not depend on a system.

use crate::{Display, Position, gate::Slot};

/// Anywhere on an edge. Only touching it is not enough.
const EDGE_PUSH: f64 = 12.;
/// Right after the cursor has crossed, until it was [`AWAY`] from the edge. A hand which
/// comes to rest moves some points back and forth.
const RETURN_PUSH: f64 = 60.;
/// In the corners and at the menu bar: more than a hand usually overshoots.
const CORNER_PUSH: f64 = 250.;
/// How long a corner is. The menu bar is up to 44 high.
const CORNER: f64 = 48.;
/// This near to a corner, motion towards it is not meant to cross the edge.
const APPROACH: f64 = 240.;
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

    /// how far it goes outwards and along the edge
    fn delta(&self, motion: &Motion) -> (f64, f64) {
        let Motion { dx, dy, .. } = *motion;
        match self.pos {
            Position::Left => (-dx, dy),
            Position::Right => (dx, dy),
            Position::Top => (-dy, dx),
            Position::Bottom => (dy, dx),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Push {
    /// `None` if it is not known where the cursor was
    last: Option<(f64, f64)>,
    /// the edge it is pushed against, how far, and when that was
    against: Option<(Line, f64, u64)>,
    /// where the cursor may be only because it has just crossed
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
    /// where the peer has left it, and its last motion may still arrive.
    pub(crate) fn changed(&mut self, lines: impl IntoIterator<Item = Line>) {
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
        let before = self.against.take().filter(|&(line, _, at)| {
            line.distance(to).abs() < AWAY && now.saturating_sub(at) <= PAUSE_MS
        });
        let Some(line) = line else {
            // a hand is not that steady, so moving back a bit does not undo all of it
            self.against = before.map(|(line, push, at)| {
                let (outwards, _) = line.delta(&motion);
                (line, (push + outwards.min(0.)).max(0.), at)
            });
            return false;
        };
        // it only gets there with the next motion, or never
        if line.distance(to) > AT_EDGE {
            return false;
        }
        let (outwards, along) = line.delta(&motion);
        // a part of the way was still on the display
        let way = last.map_or(0., |last| line.distance(last));
        let beyond = if way > AT_EDGE {
            outwards - way
        } else {
            outwards
        };
        let corner = Corner::near(line, to, displays);
        let aside = if corner.approaches(along) {
            2. * along.abs()
        } else {
            0.
        };
        let before = before.filter(|(l, ..)| (l.pos, l.at) == (line.pos, line.at));
        let push = before.map_or(0., |(_, push, _)| push) + beyond.max(0.) - aside;
        self.against = Some((line, push.max(0.), now));

        let mut needed = EDGE_PUSH;
        if self.fresh.contains(&line) {
            needed = needed.max(RETURN_PUSH);
        }
        if corner.inside {
            needed = needed.max(CORNER_PUSH);
        }
        push >= needed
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
        let along = if upright { y } else { x };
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
                let (outwards, _) = self.line.delta(&motion);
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
        // and quickly along the whole menu bar
        let mut hand = Hand::at(900., 10.);
        let along = [180., 220., 260., 240., 160., 100., 50., 20., 5.];
        assert_eq!(hand.moves(along.map(|dx| (dx, 0.))), None);
        // pushing again later is not the same push
        hand.now += PAUSE_MS;
        assert_eq!(hand.moves([(60., 0.), (60., 0.), (30., 0.)]), None);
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
        // also right below the menu bar, and above the lower corner
        for y in [60., 1000.] {
            let mut hand = Hand::at(1700., y);
            assert_eq!(hand.moves([(150., 0.); 9]), Some(2), "{y}");
        }
        // the corner takes two or three events more
        for y in [5., 1070.] {
            let mut hand = Hand::at(1700., y);
            assert_eq!(hand.moves([(150., 0.); 9]), Some(4), "{y}");
        }
    }

    #[test]
    fn slow_motion_crosses_soon() {
        for (dx, dy, events) in [(2., 0., 6), (1., 0., 12), (3., -1., 4), (4., 4., 3)] {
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
        let line = |pos, at| Line { slot: 1, pos, at };
        // which is all along the upper edge
        assert!(inside(line(Position::Top, 0.), 900., 0., &[DISPLAY]));
        let bottom = line(Position::Bottom, 1080.);
        assert!(!inside(bottom, 900., 1079., &[DISPLAY]));
        assert!(inside(bottom, 5., 1079., &[DISPLAY]));
        // displays are not known
        assert!(!inside(RIGHT, 1919., 5., &[]));
    }
}
