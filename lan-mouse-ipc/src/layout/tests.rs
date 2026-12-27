use super::*;
use Position::*;

/// a laptop
const LAPTOP: Rect = Rect::new(0, 0, 1500, 1000);
/// a bigger display to the right of it, 200 further up
const MONITOR: Rect = Rect::new(1500, -200, 2500, 1400);
/// the displays of another computer
const PEER: Rect = Rect::new(0, 0, 2000, 1200);

fn p(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn block(size: (i32, i32), place: Option<Point>, side: Position) -> Block {
    Block {
        size,
        room: size,
        place,
        side,
        active: true,
    }
}

fn check(ours: &[Rect], blocks: &[Rect]) {
    for (i, a) in blocks.iter().enumerate() {
        assert!(touches(a, ours), "{a:?} cannot be reached");
        let others = ours.iter().chain(&blocks[i + 1..]);
        for b in others {
            assert!(!a.overlaps(b), "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn displays_from_elsewhere_are_checked() {
    assert!(valid_displays(&[LAPTOP, MONITOR]));
    assert!(valid_displays(&[LAPTOP; MAX_DISPLAYS]));
    for invalid in [
        vec![],
        vec![LAPTOP; MAX_DISPLAYS + 1],
        vec![Rect::new(0, 0, 0, 100)],
        vec![Rect::new(0, 0, 100, -1)],
        vec![LAPTOP, Rect::new(0, 0, i32::MAX, 100)],
        vec![Rect::new(i32::MIN, 0, 100, 100)],
        vec![Rect::new(0, i32::MAX, 100, 100)],
        // small ones, but far apart
        vec![Rect::new(0, 0, 9, 9), Rect::new(0, 40_000, 9, 9)],
        vec![Rect::new(-200_000, 0, 9, 9), Rect::new(200_000, 0, 9, 9)],
    ] {
        assert!(!valid_displays(&invalid), "{invalid:?}");
    }
    assert!(valid_point(p(-5000, 5000)));
    assert!(!valid_point(p(i32::MAX, 0)) && !valid_point(p(0, i32::MIN)));
}

#[test]
fn block_lands_on_the_nearest_edge() {
    let size = PEER.size();
    for (wish, expected, side) in [
        // beside, with the offset kept
        (p(1700, 137), p(1500, 137), Right),
        (p(-2300, -90), p(-2000, -90), Left),
        (p(-250, -1300), p(-250, -1200), Top),
        (p(-250, 1111), p(-250, 1000), Bottom),
        // dropped on the display, it moves out the shortest way
        (p(1400, 10), p(1500, 10), Right),
        // too far away to touch it
        (p(1600, 5000), p(1452, 1000), Bottom),
    ] {
        let rect = settle(&[LAPTOP], &[], size, wish, None);
        assert_eq!(rect.origin(), expected, "{wish:?}");
        assert_eq!(side_of(&[LAPTOP], &rect), side, "{wish:?}");
        check(&[LAPTOP], &[rect]);
    }
}

#[test]
fn block_fits_into_a_corner_between_two_displays() {
    let ours = [LAPTOP, MONITOR];
    // above the laptop there is room beside the monitor
    let rect = settle(&ours, &[], (800, 600), p(650, -580), None);
    assert_eq!(rect.origin(), p(650, -600));
    let rect = settle(&ours, &[], (800, 600), p(720, -580), None);
    assert_eq!(rect.origin(), p(700, -600));
    check(&ours, &[rect]);
    // it touches both of them
    let link = Link::placed(&ours, &[Rect::new(0, 0, 800, 600)], &rect);
    let sides: Vec<_> = link.stretches().iter().map(|s| s.side).collect();
    assert_eq!(sides, [Left, Top]);
    assert_eq!(link.stretches()[0].range(), (-200, 0));
    assert_eq!(link.stretches()[1].range(), (700, 1500));
}

#[test]
fn blocks_never_overlap() {
    let ours = [LAPTOP, MONITOR];
    let other = settle(&ours, &[], PEER.size(), p(4000, 0), None);
    assert_eq!(other.origin(), p(4000, 0));
    for x in (-3000..6000).step_by(211) {
        for y in (-3000..4000).step_by(173) {
            for size in [PEER.size(), (300, 200), (5000, 600)] {
                let rect = settle(&ours, &[other], size, p(x, y), None);
                check(&ours, &[rect, other]);
                let rect = snap(&ours, &[other], size, p(x, y), 60);
                check(&ours, &[rect, other]);
                // what is dropped stays there
                assert_eq!(
                    settle(&ours, &[other], size, rect.origin(), None),
                    rect,
                    "{x} {y} {size:?}"
                );
            }
        }
    }
}

#[test]
fn several_blocks_share_a_side() {
    let blocks = [
        block((800, 400), Some(p(1500, -100)), Right),
        block((800, 500), Some(p(1500, 300)), Right),
        block((800, 500), Some(p(1500, 800)), Right),
    ];
    let placed = arrange(&[LAPTOP], &blocks);
    for (block, rect) in blocks.iter().zip(&placed) {
        assert_eq!(Some(rect.origin()), block.place);
    }
    check(&[LAPTOP], &placed);
}

#[test]
fn edges_and_centres_attract_a_little() {
    let snap = |y| snap(&[LAPTOP], &[], (900, 600), p(1530, y), 20).y;
    // tops, bottoms, centres
    assert_eq!((snap(15), snap(-20)), (0, 0));
    assert_eq!((snap(385), snap(419)), (400, 400));
    assert_eq!((snap(190), snap(211)), (200, 200));
    // not from further away
    assert_eq!((snap(21), snap(-21), snap(150)), (21, -21, 150));
}

#[test]
fn blocks_attract_each_other_without_a_gap() {
    let other = Rect::new(1500, -500, 900, 600);
    let snap = |y| snap(&[LAPTOP], &[other], (900, 600), p(1500, y), 20).y;
    assert_eq!((snap(90), snap(115), snap(130)), (100, 100, 130));
}

#[test]
fn block_only_chosen_by_its_side_is_in_the_middle() {
    let sides = [Left, Right, Top, Bottom];
    let blocks = sides.map(|side| block((500, 400), None, side));
    let placed = arrange(&[LAPTOP], &blocks);
    let places = placed.iter().map(Rect::origin).collect::<Vec<_>>();
    assert_eq!(
        places,
        [p(-500, 300), p(1500, 300), p(500, -400), p(500, 1000)]
    );
    // even if there are more of them on one side than fit
    let blocks = [block(PEER.size(), None, Right); 20];
    let placed = arrange(&[LAPTOP], &blocks);
    assert_eq!(placed.len(), blocks.len());
    assert_eq!(placed[0].origin(), p(1500, -100));
    for (i, a) in placed.iter().enumerate() {
        assert!(!a.overlaps(&LAPTOP));
        assert!(placed[i + 1..].iter().all(|b| !a.overlaps(b)));
    }
}

#[test]
fn changed_displays_never_make_a_block_unreachable() {
    let blocks = [
        block(PEER.size(), Some(p(4000, 100)), Right),
        block((900, 600), Some(p(4000, -500)), Right),
        block((900, 600), Some(p(100, 1000)), Bottom),
        block((900, 600), None, Left),
    ];
    let before = arrange(&[LAPTOP, MONITOR], &blocks);
    check(&[LAPTOP, MONITOR], &before);
    for ours in [
        // the monitor is unplugged
        vec![LAPTOP],
        vec![MONITOR],
        // rearranged, and one more
        vec![LAPTOP, Rect::new(-2500, 0, 2500, 1400)],
        vec![LAPTOP, MONITOR, Rect::new(4000, 0, 1000, 1000)],
        // another resolution
        vec![LAPTOP, Rect::new(1500, 0, 1280, 720)],
        vec![Rect::new(0, 0, 200, 100)],
    ] {
        let after = arrange(&ours, &blocks);
        check(&ours, &after);
    }
    // the side stays the same
    let after = arrange(&[LAPTOP], &blocks);
    assert_eq!(after[0].origin(), p(1500, 100));
    assert_eq!(side_of(&[LAPTOP], &after[1]), Right);
    // and everything returns with the monitor
    assert_eq!(arrange(&[LAPTOP, MONITOR], &blocks), before);
}

#[test]
fn block_stays_in_its_room() {
    for (place, side) in [
        (p(1500, 900), Right),
        // it reaches down to 80
        (p(1500, -1000), Right),
        (p(-1920, 40), Left),
        (p(-1800, -1080), Top),
        (p(1400, 1000), Bottom),
    ] {
        let mut block = block(ASSUMED_SIZE, Some(place), side);
        let room = arrange(&[LAPTOP], &[block])[0];
        assert_eq!(room.origin(), place);
        for size in [(1500, 1000), (300, 200), (5000, 90), (1, 1), (9999, 9999)] {
            block.size = size;
            let rect = arrange(&[LAPTOP], &[block])[0];
            assert!(touches(&rect, &[LAPTOP]), "{rect:?}");
            assert_eq!(side_of(&[LAPTOP], &rect), side);
            assert_eq!(common_part(&rect, &room), Some(rect));
        }
    }
}

#[test]
fn block_grows_where_it_stands_and_only_into_free_space() {
    let mut blocks = [
        block((600, 300), Some(p(-600, 100)), Left),
        // one ends at 48, the other one begins at 500
        block((600, 400), Some(p(-600, -352)), Left),
        block((600, 400), Some(p(-600, 500)), Left),
        block((600, 400), None, Right),
    ];
    let before = arrange(&[LAPTOP], &blocks);
    for (height, y) in [
        (400, Some(100)),
        // one more than there is below it, so it also grows upwards
        (401, Some(99)),
        // all there is
        (452, Some(48)),
        (453, None),
    ] {
        let size = (900, height);
        blocks[0].size = size;
        assert_eq!(grown(&[LAPTOP], &blocks, 0), y.map(|_| size));
        if let Some(y) = y {
            let mut blocks = blocks;
            blocks[0].room = size;
            let after = arrange(&[LAPTOP], &blocks);
            assert_eq!(after[0], Rect::new(-900, y, 900, height));
            assert_eq!(after[1..], before[1..]);
            check(&[LAPTOP], &after);
        }
    }
    blocks[0].size = (900, 452);
    blocks[0].room = (900, 452);
    // it is smaller than its room, or there is none for it
    assert_eq!(grown(&[LAPTOP], &blocks, 1), None);
    assert_eq!(grown(&[LAPTOP], &blocks, 4), None);
    // it does not matter what is on
    blocks[0].size = (900, 600);
    for on in [[true, false], [false, true], [false, false]] {
        [blocks[0].active, blocks[2].active] = on;
        assert_eq!(grown(&[LAPTOP], &blocks, 0), None);
    }
}

#[test]
fn block_which_is_off_keeps_its_place_while_another_one_grows() {
    let laptop = Rect::new(0, 0, 1512, 982);
    let mut blocks = [
        block((900, 500), Some(p(1512, 0)), Right),
        block((900, 500), Some(p(1512, 500)), Right),
    ];
    let before = arrange(&[laptop], &blocks);
    blocks[1].active = false;
    blocks[0].size = (900, 2000);
    if let Some(room) = grown(&[laptop], &blocks, 0) {
        blocks[0].room = room;
    }
    blocks[1].active = true;
    assert_eq!(arrange(&[laptop], &blocks), before);
}

#[test]
fn block_which_does_not_fit_on_its_side_needs_a_place() {
    let laptop = Rect::new(0, 0, 1512, 982);
    let old = block(ASSUMED_SIZE, None, Right);
    let above = Rect::new(-408, -1080, 1920, 1080);
    assert_eq!(displaced(&[laptop], &[old]), []);
    assert_eq!(displaced(&[laptop], &[old, old]), [(1, above)]);
    // if there is space for both, nothing has to change
    let small = block((400, 300), None, Right);
    assert_eq!(displaced(&[laptop], &[small, small]), []);
    // one which has a place takes the whole side
    let placed = block(ASSUMED_SIZE, Some(p(1512, 0)), Right);
    let needed = displaced(&[laptop], &[old, placed]);
    assert_eq!(needed.len(), 1);
    assert_eq!(needed[0].0, 0);
    // what is off neither needs a place nor takes one
    let off = Block {
        active: false,
        ..old
    };
    assert_eq!(displaced(&[laptop], &[off, old, off]), []);
}

#[test]
fn block_which_is_put_somewhere_gets_the_room_it_needs() {
    let mut blocks = [
        block((600, 400), Some(p(1500, 0)), Right),
        block(ASSUMED_SIZE, Some(p(1500, 400)), Right),
    ];
    // it did not fit, and the other one needs less than was kept for it
    blocks[0].size = (600, 700);
    blocks[1].size = (600, 300);
    let rect = put(&[LAPTOP], &mut blocks, 0, p(-650, 30)).unwrap();
    assert_eq!(rect, Rect::new(-600, 30, 600, 700));
    assert_eq!((blocks[0].place, blocks[0].side), (Some(p(-600, 30)), Left));
    assert_eq!(blocks.map(|block| block.room), [(600, 700), (600, 300)]);
    assert_eq!(arrange(&[LAPTOP], &blocks)[0], rect);
    assert_eq!(put(&[LAPTOP], &mut blocks, 2, p(0, 0)), None);
}

#[test]
fn block_keeps_its_place_when_its_real_size_is_known() {
    for (place, side, expected) in [
        (p(-1920, 40), Left, p(-1500, 40)),
        (p(60, -1080), Top, p(60, -1000)),
        (p(1500, 40), Right, p(1500, 40)),
    ] {
        let assumed = arrange(&[LAPTOP], &[block(ASSUMED_SIZE, Some(place), side)]);
        assert_eq!(assumed[0].origin(), place);
        let real = arrange(&[LAPTOP], &[block((1500, 1000), Some(place), side)]);
        assert_eq!(real[0].origin(), expected);
    }
}

#[test]
fn keys_move_a_block_all_around() {
    let ours = [LAPTOP, MONITOR];
    let others = [settle(&ours, &[], (900, 600), p(4000, 0), None)];
    let mut rect = settle(&ours, &others, (600, 400), p(4000, 700), None);
    // up: past the other one and along the top
    for (to, reached) in [
        (Top, p(3950, -600)),
        (Left, p(-600, 0)),
        (Bottom, p(0, 1000)),
        (Right, p(4000, 0)),
    ] {
        for _ in 0..1000 {
            let next = nudge(&ours, &others, rect, to, 40);
            check(&ours, &[next, others[0]]);
            if next == rect {
                break;
            }
            rect = next;
        }
        // it cannot go any further in this direction
        assert_eq!(nudge(&ours, &others, rect, to, 40), rect);
        let edge = |rect: &Rect| outwards(to, rect.edge(to));
        assert!(
            edge(&rect) >= edge(&Rect::at(reached, rect.size())),
            "{to}: {rect:?}"
        );
    }
}

#[test]
fn key_moves_by_the_step_if_possible() {
    let rect = Rect::new(1500, 100, 600, 400);
    for (to, expected) in [(Top, p(1500, 60)), (Bottom, p(1500, 140))] {
        assert_eq!(nudge(&[LAPTOP], &[], rect, to, 40).origin(), expected);
    }
    assert_eq!(nudge(&[LAPTOP], &[], rect, Right, 40), rect);
}

#[test]
fn only_where_they_touch_is_a_crossing() {
    let place = Rect::at(p(1500, 700), PEER.size());
    let link = Link::placed(&[LAPTOP], &[PEER], &place);
    assert_eq!(link.stretches(), [Stretch::new(Right, 1500, (700, 1000))]);
    assert_eq!(link.way_back(), [Stretch::new(Left, 0, (0, 300))]);
    // the same height on the desk
    assert_eq!(link.enter(Right, p(1499, 850)), p(1, 150));
    assert_eq!(link.back(Left, p(0, 150)), p(1498, 850));
}

#[test]
fn every_way_there_is_also_the_way_back() {
    let peers = [
        vec![PEER],
        // the coordinates of the other computer begin anywhere
        vec![
            Rect::new(-700, -300, 1280, 720),
            Rect::new(580, -300, 900, 1600),
        ],
        // with a gap, and one which is set back
        vec![
            Rect::new(0, 0, 1000, 400),
            Rect::new(300, 400, 700, 300),
            Rect::new(0, 700, 1000, 500),
        ],
    ];
    let desks = [
        vec![LAPTOP],
        vec![LAPTOP, MONITOR],
        vec![LAPTOP, MONITOR, Rect::new(-1200, 300, 1200, 800)],
    ];
    for (ours, theirs) in desks.iter().flat_map(|o| peers.iter().map(move |t| (o, t))) {
        let size = bounds(theirs).unwrap().size();
        for x in (-3000..5000).step_by(701) {
            for y in (-2500..2500).step_by(613) {
                let place = settle(ours, &[], size, p(x, y), None);
                let link = Link::placed(ours, theirs, &place);
                round_trip(&link, ours, theirs);
            }
        }
    }
}

fn round_trip(link: &Link, ours: &[Rect], theirs: &[Rect]) {
    let contains = |displays: &[Rect], point: Point| {
        let point = Rect::at(point, (1, 1));
        displays.iter().any(|d| d.overlaps(&point))
    };
    assert!(!link.stretches().is_empty());
    assert!(!link.way_back().is_empty());
    for stretch in link.stretches() {
        assert!(contains(ours, stretch.inside(stretch.from)));
        for along in (stretch.from..stretch.to).step_by(37) {
            let there = link.enter(stretch.side, stretch.inside(along));
            assert!(contains(theirs, there), "{there:?}");
            let side = stretch.side.opposite();
            let on_way = |s: &&Stretch| s.inside(coordinate(s.side, there)) == there;
            let way = link.way_back().iter().find(on_way);
            assert!(way.is_some(), "{there:?} does not lead back: {link:?}");
            let here = link.back(way.unwrap().side, there);
            assert!(contains(ours, here), "{here:?}");
            let Mapping::Shift(shift) = link.mapping else {
                unreachable!()
            };
            // unless there was no display at this height
            let same = coordinate(side, there) == along - coordinate(side, shift);
            if way.unwrap().side == side && same {
                assert_eq!(here, stretch.inside(along));
            }
        }
    }
}

#[test]
fn gap_leads_to_the_nearest_display() {
    // nothing of the peer is between 400 and 700 at its left edge
    let theirs = [
        Rect::new(0, 0, 1000, 400),
        Rect::new(500, 400, 500, 300),
        Rect::new(0, 700, 1000, 500),
    ];
    let place = Rect::new(1500, 0, 1000, 1200);
    let link = Link::placed(&[LAPTOP], &theirs, &place);
    assert_eq!(link.enter(Right, p(1499, 399)), p(1, 399));
    // the one which is set back is seen from the left
    assert_eq!(link.enter(Right, p(1499, 500)), p(501, 500));
    assert_eq!(link.back(Left, p(500, 500)), p(1498, 500));
    assert_eq!(link.enter(Right, p(1499, 700)), p(1, 700));
    // really nothing there
    let link = Link::placed(&[LAPTOP], &[theirs[0], theirs[2]], &place);
    assert_eq!(link.enter(Right, p(1499, 420)), p(1, 399));
    assert_eq!(link.enter(Right, p(1499, 690)), p(1, 700));
}

#[test]
fn block_which_only_touches_with_a_gap_has_a_way_back() {
    let theirs = [Rect::new(0, 0, 300, 500), Rect::new(700, 0, 300, 500)];
    let place = Rect::new(-300, -500, 1000, 500);
    let link = Link::placed(&[Rect::new(0, 0, 400, 900)], &theirs, &place);
    let there = link.enter(Top, p(50, 0));
    assert_eq!(there, p(299, 498));
    let whole = [(0, 300), (700, 1000)].map(|range| Stretch::new(Bottom, 500, range));
    assert_eq!(link.way_back(), whole);
    assert_eq!(link.back(Bottom, there), p(0, 1));
}

#[test]
fn whole_side_leads_to_the_whole_side() {
    let link = Link::whole(&[LAPTOP], &[Rect::new(100, 50, 3000, 2000)], Right);
    assert_eq!(link.stretches(), [Stretch::new(Right, 1500, (0, 1000))]);
    assert_eq!(link.way_back(), [Stretch::new(Left, 100, (50, 2050))]);
    for (here, there) in [(0, 51), (250, 551), (500, 1051), (999, 2049)] {
        assert_eq!(link.enter(Right, p(1499, here)), p(101, there));
        assert_eq!(link.back(Left, p(100, there)), p(1498, here));
    }
    // the way does not depend on which side is the longer one
    let link = Link::whole(&[MONITOR], &[Rect::new(0, 0, 700, 350)], Top);
    let there = link.enter(Top, p(2750, -200));
    assert_eq!(there, p(350, 348));
    assert!((link.back(Bottom, there).x - 2750).abs() <= 3);
}

#[test]
fn absurd_points_are_brought_back() {
    let place = settle(&[LAPTOP], &[], PEER.size(), p(1500, 0), None);
    for link in [
        Link::placed(&[LAPTOP], &[PEER], &place),
        Link::whole(&[LAPTOP], &[PEER], Right),
    ] {
        for value in [i32::MIN, -1, i32::MAX] {
            for side in [Left, Right, Top, Bottom] {
                let here = link.back(side, p(value, value));
                assert!(LAPTOP.overlaps(&Rect::at(here, (1, 1))), "{here:?}");
            }
        }
    }
}

#[test]
fn way_back_is_found_on_changed_displays() {
    let ours = [PEER];
    let find = |ours: &[Rect], way: &[(Position, i32, i32)]| find_way_back(ours, way);
    assert_eq!(
        find(&ours, &[(Left, 100, 300)]),
        [Stretch::new(Left, 0, (100, 300))]
    );
    // too long
    assert_eq!(
        find(&ours, &[(Left, i32::MIN, i32::MAX)]),
        [Stretch::new(Left, 0, (0, 1200))]
    );
    // not there anymore, or nonsense: the whole side
    for (from, to) in [(5000, 6000), (300, 100), (i32::MAX, i32::MIN)] {
        assert_eq!(
            find(&ours, &[(Left, from, to)]),
            [Stretch::new(Left, 0, (0, 1200))]
        );
    }
    assert_eq!(find(&ours, &[]), []);
}
