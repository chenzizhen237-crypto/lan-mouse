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
    layout::{self, Block, Link, MAX_DISPLAYS, Point, Rect, Stretch},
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

type Client = (ClientHandle, ClientConfig, ClientState);

fn blocks(clients: &[Client]) -> Vec<Block> {
    clients.iter().map(|(_, c, s)| Block::of(c, s)).collect()
}

/// More space for the clients whose displays need it, as far as nothing else is there.
pub(crate) fn grow(ours: &[Rect], clients: &mut [Client]) -> Vec<(ClientHandle, (i32, i32))> {
    let mut grown = vec![];
    for i in 0..clients.len() {
        if let Some(room) = layout::grown(ours, &blocks(clients), i) {
            clients[i].2.room = Some(room);
            grown.push((clients[i].0, room));
        }
    }
    grown
}

/// what changes when a client is put somewhere
#[derive(Debug, PartialEq)]
pub(crate) struct Put {
    pub(crate) place: Point,
    pub(crate) pos: Position,
    /// the space of all clients for which it changes
    pub(crate) rooms: Vec<(ClientHandle, (i32, i32))>,
}

/// Where a client ends up when the user puts it here.
pub(crate) fn put(
    ours: &[Rect],
    clients: &[Client],
    handle: ClientHandle,
    place: Point,
) -> Option<Put> {
    let i = clients.iter().position(|(h, ..)| *h == handle)?;
    let mut blocks = blocks(clients);
    let rect = layout::put(ours, &mut blocks, i, place)?;
    let rooms = clients.iter().zip(&blocks);
    Some(Put {
        place: rect.origin(),
        pos: blocks[i].side,
        rooms: rooms.map(|((h, ..), block)| (*h, block.room)).collect(),
    })
}

/// The clients which need a place because of others on their side, see
/// [`layout::displaced`].
pub(crate) fn displaced(ours: &[Rect], clients: &[Client]) -> Vec<(ClientHandle, Put)> {
    let displaced = layout::displaced(ours, &blocks(clients)).into_iter();
    let displaced = displaced.map(|(i, rect)| {
        let handle = clients[i].0;
        let put = Put {
            place: rect.origin(),
            pos: layout::side_of(ours, &rect),
            rooms: vec![(handle, rect.size())],
        };
        (handle, put)
    });
    displaced.collect()
}

/// a device which is connected to this one
pub(crate) struct Peer<'a> {
    /// of the capture which leads back to it
    pub(crate) handle: ClientHandle,
    /// the client we would enter it as
    pub(crate) client: Option<ClientHandle>,
    /// it controls this device
    pub(crate) entered: bool,
    /// see [`way_back`]
    pub(crate) way_back: &'a [Side],
    pub(crate) pos: Position,
}

/// What each capture has to know, for the clients which are on and for all peers.
pub(crate) fn routes(
    ours: &[Rect],
    clients: &[Client],
    peers: &[Peer],
) -> Vec<(ClientHandle, Route)> {
    let placed = layout::arrange(ours, &blocks(clients));
    let outgoing = clients.iter().zip(&placed);
    let outgoing = outgoing.filter(|((_, _, state), _)| state.active);
    let outgoing = outgoing.map(|((handle, config, state), placed)| {
        // The way back to whoever controls this device does not depend on where we
        // would enter it.
        let controls = |peer: &Peer| peer.entered && peer.client == Some(*handle);
        let route = match peers.iter().any(controls) {
            true => Route::default(),
            false => route(ours, config, state, placed),
        };
        (*handle, route)
    });
    let incoming = peers.iter().map(|peer| {
        let route = match peer.entered {
            true => way_back(ours, peer.way_back, peer.pos),
            false => Route::default(),
        };
        (peer.handle, route)
    });
    outgoing.chain(incoming).collect()
}

/// `placed` is where the displays of the client are.
fn route(ours: &[Rect], config: &ClientConfig, state: &ClientState, placed: &Rect) -> Route {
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
    let whole = config.place.is_none();
    // Even without a place of its own, a client is found where the frontend shows it if
    // there are others on that side. If there is no space, it may be shown elsewhere,
    // but nothing leads there: the user has only chosen this side, and that is the
    // outermost edge. See [`displaced`] for those which would not be reached.
    let outermost = (config.pos, layout::outermost(ours, config.pos));
    let stretches = link.stretches().iter();
    let barriers = barriers(stretches.filter(|s| !whole || (s.side, s.at) == outermost));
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
fn way_back(ours: &[Rect], way_back: &[Side], side: Position) -> Route {
    let barriers = barriers(layout::find_way_back(ours, way_back).iter());
    Route {
        edge: Edge {
            whole: barriers.is_empty().then(|| to_capture_pos(side)),
            barriers,
            first: true,
        },
        ..Default::default()
    }
}

fn barriers<'a>(stretches: impl Iterator<Item = &'a Stretch>) -> Vec<Barrier> {
    let barrier = |stretch: &Stretch| Barrier {
        pos: to_capture_pos(stretch.side),
        at: stretch.at,
        from: stretch.from,
        to: stretch.to,
    };
    stretches.map(barrier).collect()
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
            room: layout::bounds(displays).map(|all| all.size()),
            ..Default::default()
        };
        (handle, config, state)
    }

    fn routes(clients: &[Client]) -> Vec<Route> {
        let routes = super::routes(&[LAPTOP], clients, &[]);
        routes.into_iter().map(|(_, route)| route).collect()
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
        let put = |handle, x, y| {
            let put = put(&[LAPTOP], &clients, handle, Point { x, y })?;
            assert_eq!(put.rooms, [(3, (600, 400)), (5, (600, 400))]);
            Some((put.place, put.pos))
        };
        // right below
        let below = Point { x: 1500, y: 400 };
        assert_eq!(put(5, 1510, 380), Some((below, Position::Right)));
        // it is not in its own way
        let moved = Point { x: 1500, y: 90 };
        assert_eq!(put(3, 1520, 90), Some((moved, Position::Right)));
        assert_eq!(put(4, 0, 0), None);
    }

    #[test]
    fn config_of_an_older_version_only_leads_to_its_side() {
        // a side and a size at which there is no room for a second one
        let laptop = Rect::new(0, 0, 1512, 982);
        let on = |handle, pos| client(handle, pos, None, &[]);
        let off = |handle, pos| {
            let mut client = on(handle, pos);
            client.2.active = false;
            client
        };
        for pos in [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ] {
            let alone = super::routes(&[laptop], &[on(1, pos)], &[]);
            for clients in [
                vec![off(0, pos), on(1, pos)],
                vec![on(1, pos), off(2, pos)],
                vec![off(0, pos), on(1, pos), on(2, pos), on(3, pos)],
            ] {
                let routes = super::routes(&[laptop], &clients, &[]);
                assert_eq!(routes[0], alone[0]);
                let on = clients.iter().filter(|(.., state)| state.active);
                assert_eq!(routes.len(), on.count());
                for (_, route) in routes {
                    let pos = to_capture_pos(pos);
                    assert_eq!(route.edge.whole, Some(pos));
                    assert!(route.edge.barriers.iter().all(|b| b.pos == pos));
                }
            }
        }
    }

    #[test]
    fn client_which_only_has_a_side_is_behind_the_outermost_edge() {
        // the nearest place on the left is beside the portrait display
        let ours = [Rect::new(0, 0, 1512, 982), Rect::new(36, -2560, 1440, 2560)];
        let mut client = client(0, Position::Left, None, &[]);
        let edge = |client: &Client| {
            let clients = std::slice::from_ref(client);
            super::routes(&ours, clients, &[]).remove(0).1.edge
        };
        let whole = edge(&client);
        assert_eq!(whole.whole, Some(input_capture::Position::Left));
        assert_eq!(whole.barriers, []);
        // but the user can put it there
        client.1.place = Some(Point { x: -1884, y: -1329 });
        assert_eq!(edge(&client).barriers[0].at, 36);
    }

    #[test]
    fn switching_a_client_on_never_hides_another_one() {
        let laptop = Rect::new(0, 0, 1512, 982);
        let portrait = Rect::new(36, -2560, 1440, 2560);
        for ours in [&[laptop][..], &[laptop, portrait]] {
            for pos in [
                Position::Left,
                Position::Right,
                Position::Top,
                Position::Bottom,
            ] {
                let mut clients = [client(0, pos, None, &[]), client(1, pos, None, &[])];
                // nothing changes for a single one
                clients[0].2.active = false;
                assert_eq!(displaced(ours, &clients), []);
                clients[0].2.active = true;
                let shown = layout::arrange(ours, &blocks(&clients));
                let displaced = displaced(ours, &clients);
                assert!(!displaced.is_empty(), "{pos}");
                for (handle, put) in displaced {
                    let (_, config, state) = &mut clients[handle as usize];
                    assert_eq!(put.rooms.len(), 1);
                    (config.place, config.pos) = (Some(put.place), put.pos);
                    state.room = Some(put.rooms[0].1);
                }
                // where they are shown is where they are reached
                assert_eq!(layout::arrange(ours, &blocks(&clients)), shown);
                for (handle, route) in super::routes(ours, &clients, &[]) {
                    assert!(!route.edge.barriers.is_empty(), "{pos} {handle}");
                }
                assert_eq!(super::displaced(ours, &clients), []);
            }
        }
    }

    #[test]
    fn inactive_client_is_never_in_the_way() {
        let place = |y| Some(Point { x: 1500, y });
        let active = client(1, Position::Right, place(300), &[PEER]);
        let alone = routes(std::slice::from_ref(&active));
        assert_eq!(alone[0].edge.barriers, [RIGHT]);
        for place in [None, place(300), place(0), place(-900)] {
            let mut inactive = client(0, Position::Right, place, &[PEER]);
            inactive.2.active = false;
            assert_eq!(routes(&[inactive, active.clone()]), alone, "{place:?}");
        }
    }

    #[test]
    fn device_which_reports_another_size_never_moves_others() {
        let place = |y| Some(Point { x: 1500, y });
        let small = Rect::new(0, 0, 600, 300);
        let clients = [
            client(0, Position::Right, place(0), &[small]),
            client(1, Position::Right, place(300), &[small]),
            client(2, Position::Right, place(700), &[small]),
            client(3, Position::Right, None, &[small]),
        ];
        let before = routes(&clients);
        let sizes = [(600, 300), (700, 310), (600, 390), (5000, 5000), (1, 1)];
        for i in 0..clients.len() {
            let mut clients = clients.clone();
            for (width, height) in sizes {
                clients[i].2.displays = vec![Rect::new(-9, 7, width, height)];
                grow(&[LAPTOP], &mut clients);
                let after = routes(&clients);
                for j in (0..clients.len()).filter(|&j| j != i) {
                    assert_eq!(after[j], before[j], "{i} {j} {width}x{height}");
                }
                for barrier in &after[i].edge.barriers {
                    assert_eq!(barrier.pos, input_capture::Position::Right);
                }
            }
        }
        // but if there is space, it is used
        let mut clients = clients;
        clients[1].2.displays = vec![Rect::new(0, 0, 900, 390)];
        assert_eq!(grow(&[LAPTOP], &mut clients), [(1, (900, 390))]);
        let barrier = &routes(&clients)[1].edge.barriers[0];
        assert_eq!((barrier.from, barrier.to), (300, 690));
    }

    #[test]
    fn device_in_control_only_has_its_way_back() {
        let clients = [
            client(0, Position::Right, None, &[PEER]),
            client(1, Position::Left, None, &[PEER]),
        ];
        let sides = [(Position::Right, 300, 1000)];
        let routes = |entered| {
            let peer = |handle, client, entered| Peer {
                handle,
                client,
                entered,
                way_back: &sides,
                pos: Position::Right,
            };
            // the second one is not a client of this device
            let peers = [peer(10, Some(1), entered), peer(11, None, false)];
            super::routes(&[LAPTOP], &clients, &peers)
        };
        let route = |clients: &[Client]| self::routes(clients).remove(0);
        let [right, left] = [route(&clients[..1]), route(&clients[1..])];
        let nothing = Route::default;
        let expected = [
            (0, right.clone()),
            (1, left),
            (10, nothing()),
            (11, nothing()),
        ];
        assert_eq!(routes(false), expected);
        // the other client is still reached
        let back = super::way_back(&[LAPTOP], &sides, Position::Right);
        assert_eq!(back.edge.barriers, [RIGHT]);
        assert_eq!(
            routes(true),
            [(0, right), (1, nothing()), (10, back), (11, nothing())]
        );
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
        // each of them is fine, but not both together
        let size = DisplayBounds {
            width: 100,
            height: 100,
            ..empty
        };
        let far = DisplayBounds { x: 150_000, ..size };
        assert!(from_proto(&[far]).is_some() && from_proto(&[size]).is_some());
        assert_eq!(from_proto(&[size, far]), None);
    }
}
