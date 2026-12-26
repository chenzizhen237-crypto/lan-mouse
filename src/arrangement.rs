//! Where the other devices stand, and what that means for the capture.
//!
//! The device which is entered from owns the arrangement: its user has put the other
//! screens where they are. Nothing about it is shared or merged. The peer only gets to
//! know where the cursor appears and, for this one session, where it leads back. So it
//! does not matter whether or how the user of the peer has placed us, and two changes at
//! the same time cannot contradict each other.
//!
//! What a peer tells about itself, the size of its displays and the way back, only
//! affects its own client and its own connection.

use input_capture::{Barrier, Edge};
use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, Position,
    layout::{self, ASSUMED_SIZE, Block, Link, MAX_DISPLAYS, Point, Rect, Stretch},
};
use lan_mouse_proto::{DisplayBounds, List};

use crate::capture::to_capture_pos;

/// a part of a side of our displays: from where to where
pub(crate) type Side = (Position, i32, i32);

/// where a capture begins and what is behind it
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Route {
    pub(crate) edge: Edge,
    /// The whole side which is used as well if the peer does not support anything else.
    pub(crate) fallback: Option<Position>,
    /// `None` if the displays of the peer are not known
    pub(crate) link: Option<Link>,
}

/// The displays of this device, empty if they are not known.
pub(crate) fn our_displays() -> Vec<Rect> {
    let mut displays: Vec<Rect> = vec![];
    for d in input_capture::displays().unwrap_or_default() {
        let rect = Rect::new(d.x, d.y, d.width, d.height);
        // mirrored
        if !displays.contains(&rect) && displays.len() < MAX_DISPLAYS {
            displays.push(rect);
        }
    }
    if layout::valid_displays(&displays) {
        displays
    } else {
        vec![]
    }
}

pub(crate) fn to_proto(displays: &[Rect]) -> List<DisplayBounds> {
    let size = |size: i32| size.try_into().unwrap_or(u16::MAX);
    let displays = displays.iter().map(|d| DisplayBounds {
        x: d.x,
        y: d.y,
        width: size(d.width),
        height: size(d.height),
    });
    displays.collect()
}

/// `None` if these cannot be displays.
pub(crate) fn from_proto(displays: &[DisplayBounds]) -> Option<Vec<Rect>> {
    let displays = displays
        .iter()
        .map(|d| Rect::new(d.x, d.y, d.width.into(), d.height.into()));
    let displays: Vec<_> = displays.collect();
    // nothing is valid as well: they are not known
    (displays.is_empty() || layout::valid_displays(&displays)).then_some(displays)
}

fn block(config: &ClientConfig, state: &ClientState) -> Block {
    Block {
        size: layout::bounds(&state.displays).map_or(ASSUMED_SIZE, |bounds| bounds.size()),
        place: config.place,
        side: config.pos,
    }
}

type Client = (ClientHandle, ClientConfig, ClientState);

/// Where all clients are, in the same order.
pub(crate) fn arrange(ours: &[Rect], clients: &[Client]) -> Vec<Rect> {
    let blocks: Vec<_> = clients.iter().map(|(_, c, s)| block(c, s)).collect();
    layout::arrange(ours, &blocks)
}

/// Where a client ends up when the user puts it here, and on which side that is.
pub(crate) fn put(
    ours: &[Rect],
    clients: &[Client],
    handle: ClientHandle,
    place: Point,
) -> Option<(Point, Position)> {
    let placed = arrange(ours, clients);
    let others = clients
        .iter()
        .zip(&placed)
        .filter(|((h, ..), _)| *h != handle);
    let others: Vec<_> = others.map(|(_, rect)| *rect).collect();
    let (_, config, state) = clients.iter().find(|(h, ..)| *h == handle)?;
    let rect = layout::settle(ours, &others, block(config, state).size, place, None);
    Some((rect.origin(), layout::side_of(ours, &rect)))
}

/// `placed` is where the displays of the client are.
pub(crate) fn route(
    ours: &[Rect],
    config: &ClientConfig,
    state: &ClientState,
    placed: &Rect,
) -> Route {
    let side = Some(config.pos);
    if ours.is_empty() {
        return Route {
            edge: Edge {
                whole: side.map(to_capture_pos),
                ..Default::default()
            },
            ..Default::default()
        };
    }
    let assumed = [Rect::new(0, 0, placed.width, placed.height)];
    let (known, theirs) = match &state.displays[..] {
        [] => (false, &assumed[..]),
        displays => (true, displays),
    };
    let link = Link::placed(ours, theirs, placed);
    // Even without a place of its own, a client is found where the frontend shows it if
    // there are others on that side.
    let barriers = barriers(link.stretches());
    let whole = config.place.is_none();
    let link = match whole {
        true => Link::whole(ours, theirs, config.pos),
        false => link,
    };
    Route {
        edge: Edge {
            barriers,
            whole: side.filter(|_| whole).map(to_capture_pos),
            first: false,
        },
        fallback: side,
        link: known.then_some(link),
    }
}

/// The way back to a device which controls this one. `way_back` is empty if it did not
/// tell, then `side` is where it has entered.
pub(crate) fn way_back(ours: &[Rect], way_back: &[Side], side: Position) -> Route {
    let barriers = barriers(&layout::find_way_back(ours, way_back));
    Route {
        edge: Edge {
            whole: barriers.is_empty().then(|| to_capture_pos(side)),
            barriers,
            first: true,
        },
        ..Default::default()
    }
}

fn barriers(stretches: &[Stretch]) -> Vec<Barrier> {
    let barrier = |stretch: &Stretch| Barrier {
        pos: to_capture_pos(stretch.side),
        at: stretch.at,
        from: stretch.from,
        to: stretch.to,
    };
    stretches.iter().map(barrier).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Rect = Rect::new(0, 0, 1500, 1000);
    const PEER: Rect = Rect::new(0, 0, 2000, 1200);

    fn client(
        handle: ClientHandle,
        pos: Position,
        place: Option<Point>,
        displays: &[Rect],
    ) -> Client {
        let config = ClientConfig {
            pos,
            place,
            ..Default::default()
        };
        let state = ClientState {
            active: true,
            displays: displays.to_vec(),
            ..Default::default()
        };
        (handle, config, state)
    }

    fn routes(clients: &[Client]) -> Vec<Route> {
        let placed = arrange(&[LAPTOP], clients);
        let routes = clients.iter().zip(&placed);
        routes
            .map(|((_, config, state), placed)| route(&[LAPTOP], config, state, placed))
            .collect()
    }

    const RIGHT: Barrier = Barrier {
        pos: input_capture::Position::Right,
        at: 1500,
        from: 300,
        to: 1000,
    };

    #[test]
    fn client_of_an_existing_config_keeps_its_whole_side() {
        let clients = [client(0, Position::Right, None, &[PEER])];
        let route = &routes(&clients)[0];
        assert_eq!(route.edge.whole, Some(input_capture::Position::Right));
        let link = route.link.as_ref().unwrap();
        // from the top to the top
        let there = link.enter(Position::Right, Point { x: 1499, y: 0 });
        assert_eq!(there, Point { x: 1, y: 0 });
        // displays of this device are not known, as on Linux and Windows
        let (_, config, state) = &clients[0];
        let whole = super::route(&[], config, state, &PEER);
        assert_eq!(whole.edge.whole, Some(input_capture::Position::Right));
        assert_eq!((whole.edge.barriers, whole.link), (vec![], None));
    }

    #[test]
    fn placed_client_is_only_entered_where_it_touches() {
        let place = Some(Point { x: 1500, y: 300 });
        let route = &routes(&[client(0, Position::Right, place, &[PEER])])[0];
        assert_eq!((route.edge.whole, route.edge.first), (None, false));
        assert_eq!(route.edge.barriers, [RIGHT]);
        assert_eq!(route.fallback, Some(Position::Right));
        assert!(route.link.is_some());
        // without knowing the size, nobody can say where the cursor appears
        let route = &routes(&[client(0, Position::Right, place, &[])])[0];
        assert_eq!(route.edge.barriers, [RIGHT]);
        assert_eq!(route.link, None);
    }

    #[test]
    fn client_is_put_beside_the_others() {
        let place = Point { x: 1500, y: 0 };
        let clients = [
            client(
                3,
                Position::Right,
                Some(place),
                &[Rect::new(0, 0, 600, 400)],
            ),
            client(5, Position::Left, None, &[Rect::new(0, 0, 600, 400)]),
        ];
        let put = |handle, x, y| put(&[LAPTOP], &clients, handle, Point { x, y });
        // right below
        let below = Point { x: 1500, y: 400 };
        assert_eq!(put(5, 1510, 380), Some((below, Position::Right)));
        // it is not in its own way
        let moved = Point { x: 1500, y: 90 };
        assert_eq!(put(3, 1520, 90), Some((moved, Position::Right)));
        assert_eq!(put(4, 0, 0), None);
    }

    #[test]
    fn way_back_is_where_the_peer_says_or_the_whole_side() {
        let sides = [(Position::Right, 300, 5000)];
        let route = super::way_back(&[LAPTOP], &sides, Position::Left);
        assert_eq!(route.edge.barriers, [RIGHT]);
        assert_eq!((route.edge.whole, route.edge.first), (None, true));
        // older versions
        let route = super::way_back(&[LAPTOP], &[], Position::Left);
        assert_eq!(route.edge.whole, Some(input_capture::Position::Left));
        assert!(route.edge.first && route.edge.barriers.is_empty());
    }

    #[test]
    fn displays_of_a_peer_are_checked() {
        let ours = [LAPTOP, Rect::new(-300, 20, 300, 400)];
        assert_eq!(from_proto(&to_proto(&ours)).as_deref(), Some(&ours[..]));
        assert_eq!(from_proto(&[]), Some(vec![]));
        let empty = DisplayBounds::default();
        assert_eq!(from_proto(&[empty]), None);
        let far = DisplayBounds {
            x: i32::MAX,
            width: 100,
            height: 100,
            ..empty
        };
        assert_eq!(from_proto(&[far]), None);
    }
}
