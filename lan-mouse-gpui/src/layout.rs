//! Where the device cards are on the desk. This device is in the middle and
//! every other one on the side where the cursor leaves the screen.

use lan_mouse_ipc::Position;

pub const GAP: f32 = 8.;
/// the side of the card is rounded down to whole pixels
const MARGIN: f32 = 16.;
const MAX_WIDTH: f32 = 176.;
/// cards in a row above and below this device
const COLUMNS: usize = 3;

/// How much of a device a card has space for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardSize {
    /// icon above name and status
    Full,
    /// the same with less space around it
    Small,
    /// icon next to name and status
    Flat,
    /// icon next to the name
    Line,
}

impl CardSize {
    const ALL: [Self; 4] = [Self::Full, Self::Small, Self::Flat, Self::Line];

    fn height(self) -> f32 {
        match self {
            Self::Full => 110.,
            Self::Small => 86.,
            Self::Flat => 52.,
            Self::Line => 36.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Desk {
    pub card: CardSize,
    /// this device
    pub local: Rect,
    /// in the order of the positions given to [`desk`]
    pub devices: Vec<Rect>,
    /// larger than the available height if the cards need to be scrolled
    pub height: f32,
}

/// Arranges one card per entry of `positions` around this device.
pub fn desk(width: f32, height: f32, positions: &[Position]) -> Desk {
    let count = |pos| positions.iter().filter(|&&p| p == pos).count();
    let rows_above = count(Position::Top).div_ceil(COLUMNS);
    let rows_below = count(Position::Bottom).div_ceil(COLUMNS);
    let rows_beside = count(Position::Left).max(count(Position::Right)).max(1);
    let rows = rows_above + rows_beside + rows_below;

    // the margin shrinks a bit in a narrow window, as the cards need the space
    let margin = if width < 3. * MAX_WIDTH + 2. * GAP + 2. * MARGIN {
        12.
    } else {
        MARGIN
    };
    let card_width = ((width - 2. * margin - 2. * GAP) / 3.)
        .floor()
        .clamp(60., MAX_WIDTH);
    let stack = |rows: usize, card: CardSize| rows as f32 * (card.height() + GAP) - GAP;
    let largest = if card_width < 160. {
        CardSize::Small
    } else {
        CardSize::Full
    };
    let card = CardSize::ALL
        .into_iter()
        .skip_while(|&card| card.height() > largest.height())
        .find(|&card| stack(rows, card) <= height - 2. * margin)
        .unwrap_or(CardSize::Line);
    let card_height = card.height();
    let step = card_height + GAP;
    let height = height.max(stack(rows, card) + 2. * margin);

    // keep this device in the middle as long as nothing is cut off
    let above = rows_above as f32 * step;
    let beside = stack(rows_beside, card);
    let below = rows_below as f32 * step;
    let band = ((height - beside) / 2.)
        .min(height - margin - below - beside)
        .max(margin + above)
        .floor();
    let center = (width / 2.).floor();
    let rect = |x: f32, y: f32| Rect {
        x: (x - card_width / 2.).floor(),
        y: y.floor(),
        width: card_width,
        height: card_height,
    };

    let mut placed = [0usize; 4];
    let devices = positions
        .iter()
        .map(|&pos| {
            let i = placed[pos as usize];
            placed[pos as usize] += 1;
            let total = count(pos);
            // cards of the last row are centered
            let column = |i: usize| {
                let in_row = (total - i / COLUMNS * COLUMNS).min(COLUMNS);
                (i % COLUMNS) as f32 - (in_row - 1) as f32 / 2.
            };
            let beside_y = |i: usize| band + (beside - stack(total, card)) / 2. + i as f32 * step;
            let column_x = |i: usize| center + column(i) * (card_width + GAP);
            match pos {
                Position::Left => rect(center - card_width - GAP, beside_y(i)),
                Position::Right => rect(center + card_width + GAP, beside_y(i)),
                Position::Top => rect(column_x(i), band - (i / COLUMNS + 1) as f32 * step),
                Position::Bottom => rect(
                    column_x(i),
                    band + beside + GAP + (i / COLUMNS) as f32 * step,
                ),
            }
        })
        .collect();
    Desk {
        card,
        local: rect(center, band + (beside - card_height) / 2.),
        devices,
        height,
    }
}

/// The side of this device that is closest to a point, for dropping a card.
pub fn side_at(local: &Rect, x: f32, y: f32) -> Position {
    let (cx, cy) = local.center();
    let (dx, dy) = ((x - cx) / local.width, (y - cy) / local.height);
    if dx.abs() >= dy.abs() {
        if dx < 0. {
            Position::Left
        } else {
            Position::Right
        }
    } else if dy < 0. {
        Position::Top
    } else {
        Position::Bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Position::*;

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    }

    #[test]
    fn matches_the_design() {
        let d = desk(575., 502., &[Left, Right]);
        assert_eq!(d.card, CardSize::Full);
        let cards = [&d.devices[0], &d.local, &d.devices[1]];
        for (card, x) in cards.into_iter().zip([16., 200., 384.]) {
            assert_eq!((card.width, card.height), (176., 110.));
            assert!((card.x - x).abs() <= 1., "{card:?}");
            assert!((card.y - 195.).abs() <= 1., "{card:?}");
        }
        // the smallest window
        let d = desk(455., 462., &[Left, Right]);
        assert_eq!(d.card, CardSize::Small);
        assert!((d.devices[0].width - 138.).abs() <= 1., "{d:?}");
        assert_eq!(d.devices[0].height, 86.);
    }

    #[test]
    fn cards_never_overlap_or_leave_the_desk() {
        let many = |pos, n| vec![pos; n];
        let cases = [
            vec![],
            vec![Left, Right, Top, Bottom],
            many(Right, 6),
            many(Right, 30),
            many(Top, 7),
            [many(Left, 9), many(Top, 4), many(Bottom, 1)].concat(),
            [many(Bottom, 5), many(Right, 2)].concat(),
        ];
        for (width, height) in [(575., 502.), (455., 462.), (455., 380.), (1400., 900.)] {
            for positions in &cases {
                let d = desk(width, height, positions);
                assert_eq!(d.devices.len(), positions.len());
                let mut cards = d.devices.clone();
                cards.push(d.local);
                for (i, card) in cards.iter().enumerate() {
                    assert!(card.x >= 0. && card.x + card.width <= width, "{card:?}");
                    assert!(card.y >= 0. && card.y + card.height <= d.height, "{card:?}");
                    for other in &cards[i + 1..] {
                        assert!(!overlap(card, other), "{card:?} {other:?}");
                    }
                }
                for (card, &pos) in d.devices.iter().zip(positions) {
                    let (x, y) = card.center();
                    let beside = matches!(pos, Left | Right);
                    // rows above and below are as wide as three cards
                    if beside && positions.len() <= 4 {
                        assert_eq!(side_at(&d.local, x, y), pos);
                    }
                }
            }
        }
    }

    #[test]
    fn many_devices_on_one_side_fit_without_scrolling() {
        let d = desk(575., 502., &[Right; 10]);
        assert_eq!((d.card, d.height), (CardSize::Line, 502.));
        assert!(desk(575., 502., &[Right; 30]).height > 502.);
    }

    #[test]
    fn dropping_picks_the_closest_side() {
        let local = desk(575., 502., &[]).local;
        assert_eq!(side_at(&local, 20., 250.), Left);
        assert_eq!(side_at(&local, 560., 250.), Right);
        assert_eq!(side_at(&local, 290., 10.), Top);
        assert_eq!(side_at(&local, 290., 490.), Bottom);
    }
}
