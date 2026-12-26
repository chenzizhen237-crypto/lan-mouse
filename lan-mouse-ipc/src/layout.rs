//! How the screens of several computers stand next to each other.
//!
//! Only geometry, without any UI or OS code, because the daemon and the frontend
//! have to come to the same result.
//!
//! Everything is in the coordinates in which this computer arranges its own
//! displays, with `y` growing downwards. The displays of another computer are one
//! *block*: they keep their arrangement among each other and are moved together.
//! A block always touches a display of this computer and never overlaps anything.
//!
//! ```text
//!   +--------+
//!   | ours   +-------+
//!   |        | block |   the pointer crosses where they touch, and nowhere else
//!   +--------+       |
//!            +-------+
//! ```

use serde::{Deserialize, Serialize};

use crate::{ClientConfig, ClientState, Position};

/// more than anybody puts on a desk, and few enough for one datagram
pub const MAX_DISPLAYS: usize = 8;
/// Beyond this, coordinates are an error or an attack.
const MAX_COORDINATE: i32 = 200_000;
const MAX_SIZE: i32 = 32_768;

/// assumed for a computer whose displays are not known
pub const ASSUMED_SIZE: (i32, i32) = (1920, 1080);

/// A block touches a display at least this far, so that the pointer finds the way.
const MIN_TOUCH: i32 = 48;

const SIDES: [Position; 4] = [
    Position::Left,
    Position::Right,
    Position::Top,
    Position::Bottom,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn origin(&self) -> Point {
        Point {
            x: self.x,
            y: self.y,
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    fn at(point: Point, (width, height): (i32, i32)) -> Self {
        Self::new(point.x, point.y, width, height)
    }

    /// where the edge on this side is
    fn edge(&self, side: Position) -> i32 {
        match side {
            Position::Left => self.x,
            Position::Right => self.x + self.width,
            Position::Top => self.y,
            Position::Bottom => self.y + self.height,
        }
    }

    /// from where to where the edge on this side goes, without the end
    fn along(&self, side: Position) -> (i32, i32) {
        match side {
            Position::Left | Position::Right => (self.y, self.y + self.height),
            Position::Top | Position::Bottom => (self.x, self.x + self.width),
        }
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        [Position::Left, Position::Top]
            .iter()
            .all(|&side| common(self.along(side), other.along(side)).is_some())
    }

    /// how far the two touch, if they do on this side of `self`
    fn touch(&self, side: Position, other: &Self) -> Option<(i32, i32)> {
        (self.edge(side) == other.edge(side.opposite()))
            .then(|| common(self.along(side), other.along(side)))
            .flatten()
    }
}

/// what two ranges have in common
fn common(a: (i32, i32), b: (i32, i32)) -> Option<(i32, i32)> {
    let (from, to) = (a.0.max(b.0), a.1.min(b.1));
    (from < to).then_some((from, to))
}

/// whether the edge on this side is left or right
fn upright(side: Position) -> bool {
    matches!(side, Position::Left | Position::Right)
}

/// Greater means further outside on this side.
fn outwards(side: Position, at: i32) -> i32 {
    match side {
        Position::Left | Position::Top => -at,
        Position::Right | Position::Bottom => at,
    }
}

fn coordinate(side: Position, point: Point) -> i32 {
    if upright(side) { point.y } else { point.x }
}

/// Whether these can be the displays of a computer. Has to be checked for
/// everything which comes from the network or a file.
pub fn valid_displays(displays: &[Rect]) -> bool {
    (1..=MAX_DISPLAYS).contains(&displays.len())
        && displays
            .iter()
            .all(|d| valid_size(d.size()) && valid_point(d.origin()))
        // and so that they do not take up the whole desk together
        && bounds(displays).is_some_and(|all| valid_size(all.size()))
}

pub fn valid_size((width, height): (i32, i32)) -> bool {
    let range = 1..=MAX_SIZE;
    range.contains(&width) && range.contains(&height)
}

pub fn valid_point(point: Point) -> bool {
    let range = -MAX_COORDINATE..=MAX_COORDINATE;
    range.contains(&point.x) && range.contains(&point.y)
}

/// the smallest rectangle around all of them, `None` without any
pub fn bounds(rects: &[Rect]) -> Option<Rect> {
    let edge = |side| rects.iter().map(move |r| r.edge(side));
    let (x, y) = (edge(Position::Left).min()?, edge(Position::Top).min()?);
    let right = edge(Position::Right).max()?;
    let bottom = edge(Position::Bottom).max()?;
    Some(Rect::new(x, y, right - x, bottom - y))
}

/// another computer which has to be placed
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    /// size of all its displays together
    pub size: (i32, i32),
    /// The space which is kept for it. This only grows if nothing else is there, so a
    /// computer which reports another size never moves the others.
    pub room: (i32, i32),
    /// where the user has put it, `None` if they only chose a side
    pub place: Option<Point>,
    pub side: Position,
    /// switched on: these come first
    pub active: bool,
}

impl Block {
    pub fn of(config: &ClientConfig, state: &ClientState) -> Self {
        let room = state.room.unwrap_or(ASSUMED_SIZE);
        Self {
            size: bounds(&state.displays).map_or(room, |bounds| bounds.size()),
            room,
            place: config.place,
            side: config.pos,
            active: state.active,
        }
    }
}

/// Where all blocks are, in the same order. A block stays where the user has put
/// it if possible. Otherwise, because displays have changed, it is moved as little
/// as possible.
pub fn arrange(ours: &[Rect], blocks: &[Block]) -> Vec<Rect> {
    let rooms = rooms(ours, blocks);
    let blocks = blocks.iter().zip(&rooms);
    blocks
        .map(|(block, room)| within(ours, room, block))
        .collect()
}

/// The space which is kept for each block. The sizes of the blocks do not matter here.
fn rooms(ours: &[Rect], blocks: &[Block]) -> Vec<Rect> {
    let mut placed: Vec<Option<Rect>> = vec![None; blocks.len()];
    let others = |placed: &[Option<Rect>]| placed.iter().flatten().copied().collect::<Vec<_>>();
    // what is switched off never is in the way of what is on
    for active in [true, false] {
        // those which can stay come first, so that no other block takes their place
        for (i, block) in blocks.iter().enumerate() {
            let Some(place) = block.place.filter(|_| block.active == active) else {
                continue;
            };
            let rect = Rect::at(place, block.room);
            if is_free(&rect, ours, &others(&placed)) && touches(&rect, ours) {
                placed[i] = Some(rect);
            }
        }
        for with_place in [true, false] {
            for (i, block) in blocks.iter().enumerate() {
                let now = block.active == active && block.place.is_some() == with_place;
                if placed[i].is_some() || !now {
                    continue;
                }
                let wish = block
                    .place
                    .unwrap_or_else(|| centred(ours, block.room, block.side));
                let others = others(&placed);
                placed[i] = Some(settle(ours, &others, block.room, wish, Some(block.side)));
            }
        }
    }
    placed.into_iter().flatten().collect()
}

/// Where the block is in its room: still touching our displays. What does not fit
/// into the room is not shown.
fn within(ours: &[Rect], room: &Rect, block: &Block) -> Rect {
    let width = block.size.0.min(room.width);
    let height = block.size.1.min(room.height);
    let (mut x, mut y) = (room.x, room.y);
    if block.place.is_none() {
        x += (room.width - width) / 2;
        y += (room.height - height) / 2;
    }
    let touching = ours.iter().flat_map(|display| {
        SIDES
            .into_iter()
            .filter_map(move |side| Some((side, display.touch(side, room)?)))
    });
    if let Some((side, (from, to))) = touching.max_by_key(|(_, common)| len(*common)) {
        let along = |start: i32, length: i32| {
            let touch = min_touch(to - from, length);
            start.clamp(from + touch - length, to - touch)
        };
        match side {
            Position::Left => x = room.x + room.width - width,
            Position::Right => x = room.x,
            Position::Top => y = room.y + room.height - height,
            Position::Bottom => y = room.y,
        }
        if upright(side) {
            y = along(y, height);
        } else {
            x = along(x, width);
        }
    }
    Rect::new(x, y, width, height)
}

/// where the outermost edge on this side is
pub fn outermost(ours: &[Rect], side: Position) -> i32 {
    bounds(ours).unwrap_or_default().edge(side)
}

/// The blocks which need a place of their own, and where that is. One without a place is
/// behind the whole outermost edge of its side. If another one is there too, both have
/// to touch it. A block which does not fit there anymore is shown elsewhere, but nothing
/// would lead to it.
pub fn displaced(ours: &[Rect], blocks: &[Block]) -> Vec<(usize, Rect)> {
    let shown = arrange(ours, blocks);
    let touches_side = |i: usize, side| {
        let at = outermost(ours, side);
        ours.iter()
            .any(|d| d.edge(side) == at && d.touch(side, &shown[i]).is_some())
    };
    let on = || (0..blocks.len()).filter(|&i| blocks[i].active);
    on().filter(|&i| {
        let side = blocks[i].side;
        let mut others = on().filter(|&j| j != i);
        blocks[i].place.is_none()
            && !touches_side(i, side)
            && others.any(|j| blocks[j].side == side || touches_side(j, side))
    })
    .map(|i| (i, shown[i]))
    .collect()
}

/// The room this block should get because it has grown, `None` if it does not need any
/// or if something else is there, switched on or off. Nothing changes for the others.
/// It keeps all the space it had. If there is not enough on one side of that, it also
/// grows to the other side, as little as possible.
pub fn grown(ours: &[Rect], blocks: &[Block], i: usize) -> Option<(i32, i32)> {
    let block = blocks.get(i)?;
    let size = (
        block.room.0.max(block.size.0),
        block.room.1.max(block.size.1),
    );
    if size == block.room {
        return None;
    }
    let before = rooms(ours, blocks);
    let mut blocks = blocks.to_vec();
    blocks[i].room = size;
    let after = rooms(ours, &blocks);
    let stays = common_part(&before[i], &after[i]) == Some(before[i]);
    let unchanged = (0..blocks.len()).all(|j| j == i || before[j] == after[j]);
    (stays && unchanged).then_some(size)
}

fn common_part(a: &Rect, b: &Rect) -> Option<Rect> {
    let (left, right) = common(a.along(Position::Top), b.along(Position::Top))?;
    let (top, bottom) = common(a.along(Position::Left), b.along(Position::Left))?;
    Some(Rect::new(left, top, right - left, bottom - top))
}

/// The user puts a block here: it gets the nearest free place. They have seen what the
/// others look like, so from now on that is the room which is kept for them.
pub fn put(ours: &[Rect], blocks: &mut [Block], i: usize, wish: Point) -> Option<Rect> {
    let size = blocks.get(i)?.size;
    let mut others = arrange(ours, blocks);
    for (block, rect) in blocks.iter_mut().zip(&others) {
        block.room = rect.size();
    }
    others.remove(i);
    let rect = settle(ours, &others, size, wish, None);
    let block = &mut blocks[i];
    block.room = size;
    block.place = Some(rect.origin());
    block.side = side_of(ours, &rect);
    Some(rect)
}

/// in the middle of this side
fn centred(ours: &[Rect], (width, height): (i32, i32), side: Position) -> Point {
    let desk = bounds(ours).unwrap_or_default();
    let (x, y) = (
        desk.x + (desk.width - width) / 2,
        desk.y + (desk.height - height) / 2,
    );
    match side {
        Position::Left => Point {
            x: desk.x - width,
            y,
        },
        Position::Right => Point {
            x: desk.edge(side),
            y,
        },
        Position::Top => Point {
            x,
            y: desk.y - height,
        },
        Position::Bottom => Point {
            x,
            y: desk.edge(side),
        },
    }
}

fn is_free(rect: &Rect, ours: &[Rect], others: &[Rect]) -> bool {
    !ours.iter().chain(others).any(|r| r.overlaps(rect))
}

fn min_touch(a: i32, b: i32) -> i32 {
    MIN_TOUCH.min(a).min(b)
}

fn len((from, to): (i32, i32)) -> i32 {
    to - from
}

/// Whether the block touches one of these far enough.
fn touches(block: &Rect, rects: &[Rect]) -> bool {
    rects.iter().any(|r| {
        SIDES.iter().any(|&side| {
            r.touch(side, block).is_some_and(|common| {
                len(common) >= min_touch(len(r.along(side)), len(block.along(side)))
            })
        })
    })
}

/// The free place nearest to the wish where a block of this size touches one of our
/// displays, on this side of it if possible.
pub fn settle(
    ours: &[Rect],
    others: &[Rect],
    size: (i32, i32),
    wish: Point,
    side: Option<Position>,
) -> Rect {
    let nearest = |to: &[Rect], side: Option<Position>| {
        to.iter()
            .flat_map(|display| SIDES.map(|s| (display, s)))
            .filter(|&(_, s)| side.is_none_or(|side| side == s))
            .filter_map(|(display, side)| beside(display, side, ours, others, size, wish))
            .min_by_key(|rect| {
                let (dx, dy) = (
                    i64::from(rect.x) - i64::from(wish.x),
                    i64::from(rect.y) - i64::from(wish.y),
                );
                dx * dx + dy * dy
            })
    };
    side.and_then(|side| nearest(ours, Some(side)))
        .or_else(|| nearest(ours, None))
        // all around our displays there is something, so beside that
        .or_else(|| nearest(others, None))
        .unwrap_or(Rect::at(wish, size))
}

/// the nearest free place on one side of a display
fn beside(
    display: &Rect,
    side: Position,
    ours: &[Rect],
    others: &[Rect],
    size: (i32, i32),
    wish: Point,
) -> Option<Rect> {
    let edge = display.edge(side);
    let place = |along: i32| {
        let point = match side {
            Position::Left => Point {
                x: edge - size.0,
                y: along,
            },
            Position::Right => Point { x: edge, y: along },
            Position::Top => Point {
                x: along,
                y: edge - size.1,
            },
            Position::Bottom => Point { x: along, y: edge },
        };
        Rect::at(point, size)
    };
    let length = if upright(side) { size.1 } else { size.0 };
    let (start, end) = display.along(side);
    let touch = min_touch(end - start, length);
    let (first, last) = (start + touch - length, end - touch);
    let wish = coordinate(side, wish).clamp(first, last);
    // if something is in the way, the nearest place is right beside it
    let next_to = ours.iter().chain(others).flat_map(|other| {
        let (start, end) = other.along(side);
        [start - length, end]
    });
    std::iter::once(wish)
        .chain(next_to)
        .filter(|along| (first..=last).contains(along))
        .filter(|&along| is_free(&place(along), ours, others))
        .min_by_key(|along| (along - wish).abs())
        .map(place)
}

/// Where a block which is dropped here ends up. Within `pull`, it is aligned with
/// the edges and centres of the others.
pub fn snap(ours: &[Rect], others: &[Rect], size: (i32, i32), wish: Point, pull: i32) -> Rect {
    let rect = settle(ours, others, size, wish, None);
    let along = side_of(ours, &rect);
    let (start, end) = rect.along(along);
    let mut deltas: Vec<_> = ours
        .iter()
        .chain(others)
        .flat_map(|other| {
            let (from, to) = other.along(along);
            // aligned, centred, or right beside another block
            [
                from - start,
                to - end,
                (from + to - start - end) / 2,
                to - start,
                from - end,
            ]
        })
        .filter(|delta| delta.abs() <= pull)
        .collect();
    deltas.sort_by_key(|delta| (delta.abs(), *delta));
    deltas
        .into_iter()
        .map(|delta| moved(&rect, upright(along), delta))
        .find(|rect| is_free(rect, ours, others) && touches(rect, ours))
        .unwrap_or(rect)
}

fn moved(rect: &Rect, vertically: bool, by: i32) -> Rect {
    let (dx, dy) = if vertically { (0, by) } else { (by, 0) };
    Rect::new(rect.x + dx, rect.y + dy, rect.width, rect.height)
}

/// The next place in this direction, at least `step` away if there is one so near.
/// This goes around corners and past other blocks.
pub fn nudge(ours: &[Rect], others: &[Rect], block: Rect, to: Position, step: i32) -> Rect {
    let step = step.max(1);
    let all: Vec<_> = ours.iter().chain(others).copied().collect();
    let desk = bounds(&all).unwrap_or(block);
    let (width, height) = (desk.width + block.width, desk.height + block.height);
    let vertically = !upright(to);
    let farthest = if vertically { height } else { width };
    let sign = outwards(to, 1);
    let ahead = |rect: &Rect| outwards(to, rect.edge(to)) - outwards(to, block.edge(to));
    (1..=farthest / step + 1)
        .map(|n| moved(&block, vertically, sign * n * step).origin())
        .map(|wish| settle(ours, others, block.size(), wish, None))
        .find(|rect| ahead(rect) > 0)
        .unwrap_or(block)
}

/// The side on which a block mostly touches our displays. This is what frontends and
/// versions see which only know sides.
pub fn side_of(ours: &[Rect], block: &Rect) -> Position {
    let touching = SIDES.map(|side| {
        let touching = ours.iter().filter_map(|d| d.touch(side, block));
        (touching.map(len).sum::<i32>(), side)
    });
    let most = touching.iter().map(|(length, _)| *length).max();
    match touching.iter().find(|(length, _)| Some(*length) == most) {
        Some(&(length, side)) if length > 0 => side,
        // it only touches other blocks
        _ => {
            let desk = bounds(ours).unwrap_or_default();
            let outside = |side: Position| {
                outwards(side, block.edge(side.opposite())) - outwards(side, desk.edge(side))
            };
            let side = SIDES.into_iter().max_by_key(|&side| outside(side));
            side.unwrap_or_default()
        }
    }
}

/// a part of the edges on one side of the displays
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub side: Position,
    /// where the edge is
    pub at: i32,
    /// from where to where, without the end
    pub from: i32,
    pub to: i32,
}

impl Stretch {
    fn new(side: Position, at: i32, (from, to): (i32, i32)) -> Self {
        Self { side, at, from, to }
    }

    fn range(&self) -> (i32, i32) {
        (self.from, self.to)
    }

    fn clamp(&self, along: i32) -> i32 {
        along.clamp(self.from, self.to - 1)
    }

    /// just inside of the edge
    fn inside(&self, along: i32) -> Point {
        let along = self.clamp(along);
        let across = match self.side {
            Position::Left | Position::Top => self.at + 1,
            Position::Right | Position::Bottom => self.at - 2,
        };
        if upright(self.side) {
            Point {
                x: across,
                y: along,
            }
        } else {
            Point {
                x: along,
                y: across,
            }
        }
    }
}

/// The edges which are seen when looking at the displays from this side.
fn exposed(displays: &[Rect], side: Position) -> Vec<Stretch> {
    let mut stretches = vec![];
    for (i, display) in displays.iter().enumerate() {
        let out = |d: &Rect| outwards(side, d.edge(side));
        let mut parts = vec![display.along(side)];
        for (j, other) in displays.iter().enumerate() {
            // of two at the same place, the first one
            if (out(other), i) > (out(display), j) && i != j {
                let (from, to) = other.along(side);
                parts = parts
                    .into_iter()
                    .flat_map(|part| [(part.0, part.1.min(from)), (part.0.max(to), part.1)])
                    .filter(|(from, to)| from < to)
                    .collect();
            }
        }
        let at = display.edge(side);
        stretches.extend(parts.into_iter().map(|part| Stretch::new(side, at, part)));
    }
    joined(stretches)
}

/// Adjacent ones become one.
fn joined(mut stretches: Vec<Stretch>) -> Vec<Stretch> {
    stretches.sort_by_key(|s| (s.side as u8, s.at, s.from));
    let mut joined: Vec<Stretch> = vec![];
    for stretch in stretches {
        match joined.last_mut() {
            Some(last)
                if (last.side, last.at) == (stretch.side, stretch.at)
                    && last.to >= stretch.from =>
            {
                last.to = last.to.max(stretch.to);
            }
            _ => joined.push(stretch),
        }
    }
    joined
}

/// The way between this computer and another one, in both directions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// where the pointer leaves our displays, in our coordinates
    ours: Vec<Stretch>,
    /// where it leaves the displays of the other computer, in the coordinates of that
    theirs: Vec<Stretch>,
    mapping: Mapping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapping {
    /// what has to be added to their coordinates to get ours
    Shift(Point),
    /// A whole side leads to a whole side, whatever their lengths are.
    Whole {
        ours: (i32, i32),
        theirs: (i32, i32),
    },
}

impl Link {
    /// `block` is where the displays of the other computer stand.
    pub fn placed(ours: &[Rect], theirs: &[Rect], block: &Rect) -> Self {
        let origin = bounds(theirs).unwrap_or_default().origin();
        let shift = Point {
            x: block.x - origin.x,
            y: block.y - origin.y,
        };
        let touching: Vec<_> = SIDES
            .into_iter()
            .flat_map(|side| {
                ours.iter().filter_map(move |display| {
                    let common = display.touch(side, block)?;
                    Some(Stretch::new(side, display.edge(side), common))
                })
            })
            .collect();
        let mapping = Mapping::Shift(shift);
        // There may be nothing behind a part of the block, if their displays do not
        // form a rectangle.
        let mut behind = vec![];
        for stretch in &touching {
            let side = stretch.side.opposite();
            let shift = coordinate(side, shift);
            let range = (stretch.from - shift, stretch.to - shift);
            behind.extend(exposed(theirs, side).into_iter().filter_map(|seen| {
                common(seen.range(), range).map(|part| Stretch::new(side, seen.at, part))
            }));
        }
        if behind.is_empty() {
            let sides = touching.iter().map(|stretch| stretch.side.opposite());
            behind = sides.flat_map(|side| exposed(theirs, side)).collect();
        }
        Self {
            ours: joined(touching),
            theirs: longest(joined(behind)),
            mapping,
        }
    }

    /// The whole side leads there, without the user having placed anything.
    pub fn whole(ours: &[Rect], theirs: &[Rect], side: Position) -> Self {
        let range = |displays, side| bounds(displays).unwrap_or_default().along(side);
        Self {
            ours: exposed(ours, side),
            theirs: longest(exposed(theirs, side.opposite())),
            mapping: Mapping::Whole {
                ours: range(ours, side),
                theirs: range(theirs, side),
            },
        }
    }

    /// where the pointer leaves our displays
    pub fn stretches(&self) -> &[Stretch] {
        &self.ours
    }

    /// Where the pointer comes back to us, in their coordinates. At most
    /// [`MAX_DISPLAYS`].
    pub fn way_back(&self) -> &[Stretch] {
        &self.theirs
    }

    /// Where the pointer appears there when it leaves our displays at this point.
    pub fn enter(&self, side: Position, point: Point) -> Point {
        let along = coordinate(side, point);
        let along = match self.mapping {
            Mapping::Shift(shift) => along - coordinate(side, shift),
            Mapping::Whole { ours, theirs } => scale(along, ours, theirs),
        };
        nearest(&self.theirs, side.opposite(), along).unwrap_or(point)
    }

    /// Where the pointer appears here when it leaves their displays at this point.
    pub fn back(&self, side: Position, point: Point) -> Point {
        let along = coordinate(side, point);
        let along = match self.mapping {
            Mapping::Shift(shift) => along.saturating_add(coordinate(side, shift)),
            Mapping::Whole { ours, theirs } => scale(along, theirs, ours),
        };
        nearest(&self.ours, side.opposite(), along).unwrap_or(point)
    }
}

fn longest(mut stretches: Vec<Stretch>) -> Vec<Stretch> {
    stretches.sort_by_key(|stretch| -len(stretch.range()));
    stretches.truncate(MAX_DISPLAYS);
    stretches
}

fn nearest(stretches: &[Stretch], side: Position, along: i32) -> Option<Point> {
    let distance = |s: &&Stretch| (s.side != side, s.clamp(along).abs_diff(along));
    let stretch = stretches.iter().min_by_key(distance)?;
    Some(stretch.inside(along))
}

fn scale(along: i32, from: (i32, i32), to: (i32, i32)) -> i32 {
    // the middle of a pixel
    let along = f64::from(along) - f64::from(from.0) + 0.5;
    let scaled = along * f64::from(len(to)) / f64::from(len(from).max(1));
    (f64::from(to.0) + scaled).floor() as i32
}

/// Finds the way back on the computer which was entered. The other one says between
/// where and where on which side, our displays say where the edge is. If they do not
/// fit together, because our displays have just changed, the whole side leads back.
pub fn find_way_back(ours: &[Rect], way_back: &[(Position, i32, i32)]) -> Vec<Stretch> {
    let on = |&(side, from, to): &(Position, i32, i32)| {
        exposed(ours, side).into_iter().filter_map(move |seen| {
            let part = common(seen.range(), (from, to))?;
            Some(Stretch::new(side, seen.at, part))
        })
    };
    let stretches: Vec<_> = way_back.iter().flat_map(on).collect();
    if !stretches.is_empty() {
        return joined(stretches);
    }
    let sides = way_back.iter().map(|&(side, ..)| side);
    joined(sides.flat_map(|side| exposed(ours, side)).collect())
}

#[cfg(test)]
mod tests;
