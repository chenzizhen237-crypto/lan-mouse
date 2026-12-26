//! Which screen edges may capture input, and when to contact the peers behind
//! them.
//!
//! An edge with an outgoing client is *open* only while its peer is known to
//! respond. Nothing is captured at a closed edge, however often the user pushes
//! against it. Peers are therefore contacted in the background:
//!
//! ```text
//!              attempt due                 handshake done
//!   offline ----------------> connecting ------------------> connected, closed
//!      ^  ^                       |                             |        ^
//!      |  +--- failed / 5s -------+       heard from it, alive  |        | silent,
//!      |                                                        v        | not alive
//!      +------ silent for 1.5s, send failed ------------ connected, open +
//! ```
//!
//! This module only decides, [`crate::capture`] carries it out.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use input_capture::{CaptureHandle, Position};

use crate::{
    capture::CaptureType,
    peer_health::{HEARTBEAT_INTERVAL, peer_silent},
};

/// A connection is given up after this much silence. Peers answer a ping every
/// 500ms, so this tolerates two lost ones.
const IDLE_TIMEOUT: Duration = Duration::from_millis(1500);

/// An edge which had to be closed during a capture stays closed at least this
/// long, so that a slow connection does not grab the cursor again and again.
const HOLD: Duration = Duration::from_millis(500);

/// limits for the time between the starts of two connection attempts
const MIN_ATTEMPT_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ATTEMPT_INTERVAL: Duration = Duration::from_secs(60);
/// the longer a peer has been away, the less often it is looked for
const ATTEMPT_BACKOFF: u32 = 30;

/// If the caller did not check for this long, it was stopped itself and knows
/// nothing about its peers.
const MAX_CHECK_GAP: Duration = Duration::from_secs(1);

/// incoming peers are told this often that the user pushes against their edge
const NOTIFY_INTERVAL: Duration = Duration::from_millis(100);

/// state of the connection to a peer
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Link {
    /// since when there is a connection, if there is one
    pub(crate) connected_since: Option<Instant>,
    /// last message received on this very connection
    pub(crate) last_heard: Option<Instant>,
    /// the peer said on this connection that it can take input
    pub(crate) alive: bool,
    /// an attempt to connect is in progress
    pub(crate) connecting: bool,
    /// the peer rejected our certificate in the last attempt
    pub(crate) refused: bool,
}

/// what to do about a connection
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    None,
    Connect,
    Drop,
}

/// a peer we may send input to
#[derive(Debug, Default)]
struct Outgoing {
    open: bool,
    /// only what is heard later counts as a sign of life
    heard_after: Option<Instant>,
    /// earliest time to open again
    closed_until: Option<Instant>,
    /// since when the peer is away
    down_since: Option<Instant>,
    last_attempt: Option<Instant>,
    /// there is a reason to try without waiting for the backoff
    wanted: bool,
}

impl Outgoing {
    fn close(&mut self, now: Instant) {
        self.open = false;
        self.heard_after = Some(now);
    }

    /// `captured_since` is set while input goes to this peer.
    fn check(
        &mut self,
        link: Link,
        captured_since: Option<Instant>,
        grace_from: Option<Instant>,
        now: Instant,
    ) -> Action {
        let Some(connected_since) = link.connected_since else {
            return self.check_offline(link, now);
        };
        self.wanted = false;
        // a connection without a single message proves nothing
        if link.last_heard.is_some() {
            self.down_since = None;
        } else {
            self.down_since.get_or_insert(now);
        }

        let last_sign = [Some(connected_since), link.last_heard, grace_from]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(connected_since);
        if now.saturating_duration_since(last_sign) > IDLE_TIMEOUT {
            self.close(now);
            self.down_since.get_or_insert(last_sign);
            return Action::Drop;
        }

        let hung = captured_since.is_some_and(|since| peer_silent(since, link.last_heard, now));
        if hung {
            self.closed_until = Some(now + HOLD);
        }
        if hung || !link.alive {
            if self.open {
                self.close(now);
            }
            return Action::None;
        }
        let heard_again = link.last_heard > self.heard_after && link.last_heard.is_some();
        if heard_again && self.closed_until.is_none_or(|until| now >= until) {
            self.open = true;
        }
        Action::None
    }

    fn check_offline(&mut self, link: Link, now: Instant) -> Action {
        if self.open {
            self.close(now);
        }
        let down_since = *self.down_since.get_or_insert(now);
        if link.connecting {
            return Action::None;
        }
        let interval = if self.wanted {
            MIN_ATTEMPT_INTERVAL
        } else if link.refused {
            // Every attempt asks the user of the peer to authorize us, so only
            // try again when there is a reason to.
            return Action::None;
        } else {
            (now.saturating_duration_since(down_since) / ATTEMPT_BACKOFF)
                .clamp(MIN_ATTEMPT_INTERVAL, MAX_ATTEMPT_INTERVAL)
        };
        let due = self
            .last_attempt
            .is_none_or(|last| now.saturating_duration_since(last) >= interval);
        if !due {
            return Action::None;
        }
        self.wanted = false;
        self.last_attempt = Some(now);
        Action::Connect
    }
}

/// what the user pushes against
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Crossed {
    /// all captures at this position, if the backend does not tell them apart
    Side(Position),
    /// only this one, with a peer of its own
    Capture(CaptureHandle),
}

impl From<Position> for Crossed {
    fn from(pos: Position) -> Self {
        Self::Side(pos)
    }
}

impl Crossed {
    fn includes(&self, entry: &Entry) -> bool {
        match *self {
            Self::Side(pos) => entry.pos == pos,
            Self::Capture(handle) => entry.handle == handle,
        }
    }
}

struct Entry {
    handle: CaptureHandle,
    pos: Position,
    /// `None` for an incoming connection, which only wants to know that its
    /// edge was crossed
    outgoing: Option<Outgoing>,
}

/// all configured captures
#[derive(Default)]
pub(crate) struct Edges {
    entries: Vec<Entry>,
    last_check: Option<Instant>,
    /// when we continued after being stopped
    resumed: Option<Instant>,
    last_notified: HashMap<Crossed, Instant>,
}

impl Edges {
    pub(crate) fn add(&mut self, handle: CaptureHandle, pos: Position, capture_type: CaptureType) {
        self.entries.push(Entry {
            handle,
            pos,
            outgoing: (capture_type == CaptureType::Default).then(Outgoing::default),
        });
    }

    pub(crate) fn remove(&mut self, handle: CaptureHandle) {
        self.entries.retain(|e| e.handle != handle);
        self.last_notified.remove(&Crossed::Capture(handle));
    }

    pub(crate) fn positions(&self) -> Vec<(CaptureHandle, Position)> {
        self.entries.iter().map(|e| (e.handle, e.pos)).collect()
    }

    pub(crate) fn pos(&self, handle: CaptureHandle) -> Option<Position> {
        self.entry(handle).map(|e| e.pos)
    }

    /// handles of all peers we may send input to
    pub(crate) fn outgoing(&self) -> Vec<CaptureHandle> {
        self.entries
            .iter()
            .filter(|e| e.outgoing.is_some())
            .map(|e| e.handle)
            .collect()
    }

    pub(crate) fn is_outgoing(&self, handle: CaptureHandle) -> bool {
        self.entry(handle).is_some_and(|e| e.outgoing.is_some())
    }

    fn entry(&self, handle: CaptureHandle) -> Option<&Entry> {
        self.entries.iter().find(|e| e.handle == handle)
    }

    fn outgoing_mut(&mut self, handle: CaptureHandle) -> Option<&mut Outgoing> {
        self.entries
            .iter_mut()
            .find(|e| e.handle == handle)?
            .outgoing
            .as_mut()
    }

    pub(crate) fn is_open(&self, handle: CaptureHandle) -> bool {
        let outgoing = self.entry(handle).and_then(|e| e.outgoing.as_ref());
        outgoing.is_some_and(|o| o.open)
    }

    /// Whether input may be captured there.
    pub(crate) fn open_at(&self, crossed: impl Into<Crossed>) -> bool {
        let crossed = crossed.into();
        self.entries
            .iter()
            .any(|e| crossed.includes(e) && e.outgoing.as_ref().is_some_and(|o| o.open))
    }

    /// Has to be called before the peers are checked, every
    /// [`HEARTBEAT_INTERVAL`].
    pub(crate) fn begin_check(&mut self, now: Instant) {
        const { assert!(HEARTBEAT_INTERVAL.as_millis() < MAX_CHECK_GAP.as_millis()) };
        let last = self.last_check.replace(now);
        if last.is_some_and(|last| now.saturating_duration_since(last) > MAX_CHECK_GAP) {
            self.resumed = Some(now);
            for outgoing in self.entries.iter_mut().filter_map(|e| e.outgoing.as_mut()) {
                outgoing.close(now);
            }
        }
    }

    pub(crate) fn check(
        &mut self,
        handle: CaptureHandle,
        link: Link,
        captured_since: Option<Instant>,
        now: Instant,
    ) -> Action {
        let resumed = self.resumed;
        self.outgoing_mut(handle).map_or(Action::None, |outgoing| {
            outgoing.check(link, captured_since, resumed, now)
        })
    }

    /// Sending to this peer failed.
    pub(crate) fn fail(&mut self, handle: CaptureHandle, now: Instant) {
        if let Some(outgoing) = self.outgoing_mut(handle) {
            outgoing.close(now);
        }
    }

    /// The peer is probably reachable, or the user wants it to be.
    pub(crate) fn want(&mut self, handle: CaptureHandle) {
        if let Some(outgoing) = self.outgoing_mut(handle) {
            outgoing.wanted = true;
        }
    }

    /// The user pushed against an edge which is not open. Returns the peers
    /// controlling this device which have to be told, and the ones the user
    /// failed to reach.
    pub(crate) fn crossed_closed(
        &mut self,
        crossed: impl Into<Crossed>,
        now: Instant,
    ) -> (Vec<CaptureHandle>, Vec<CaptureHandle>) {
        let crossed = crossed.into();
        let (unreachable, incoming): (Vec<_>, Vec<_>) = self
            .entries
            .iter()
            .filter(|e| crossed.includes(e))
            .partition(|e| e.outgoing.is_some());
        let handles = |entries: Vec<&Entry>| entries.iter().map(|e| e.handle).collect::<Vec<_>>();
        let (unreachable, mut incoming) = (handles(unreachable), handles(incoming));
        let notified = self.last_notified.get(&crossed);
        if notified.is_some_and(|&last| now.saturating_duration_since(last) < NOTIFY_INTERVAL) {
            incoming.clear();
        } else {
            self.last_notified.insert(crossed, now);
        }
        for &handle in &unreachable {
            self.want(handle);
        }
        (incoming, unreachable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: CaptureHandle = 1;
    const INCOMING: CaptureHandle = 2;
    const EDGE: Position = Position::Left;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// Plays the capture loop, the network and a user who may be pushing
    /// against the edge, in steps of 10ms.
    struct Sim {
        edges: Edges,
        start: Instant,
        now: Instant,
        link: Link,
        captured_since: Option<Instant>,
        /// the user keeps pushing against the edge
        pushing: bool,
        /// the peer answers pings and handshakes
        peer_up: bool,
        /// result of a handshake with a running peer
        peer_refuses: bool,
        attempt_started: Option<Instant>,
        attempts: Vec<u64>,
        captures: Vec<u64>,
        releases: Vec<u64>,
        drops: Vec<u64>,
        notified: usize,
    }

    impl Sim {
        fn new() -> Self {
            let start = Instant::now();
            let mut edges = Edges::default();
            edges.add(PEER, EDGE, CaptureType::Default);
            Self {
                edges,
                start,
                now: start,
                link: Link::default(),
                captured_since: None,
                pushing: false,
                peer_up: true,
                peer_refuses: false,
                attempt_started: None,
                attempts: vec![],
                captures: vec![],
                releases: vec![],
                drops: vec![],
                notified: 0,
            }
        }

        fn elapsed(&self) -> u64 {
            (self.now - self.start).as_millis() as u64
        }

        /// a new process on the other end does not know the old connection
        fn peer_dies(&mut self) {
            self.peer_up = false;
        }

        fn run(&mut self, duration: Duration) {
            let end = self.now + duration;
            while self.now < end {
                self.now += ms(10);
                self.step();
            }
        }

        fn step(&mut self) {
            let elapsed = self.elapsed();
            self.network(elapsed);
            if self.pushing && self.captured_since.is_none() {
                if self.edges.open_at(EDGE) {
                    self.captured_since = Some(self.now);
                    self.captures.push(elapsed);
                } else {
                    let (incoming, _) = self.edges.crossed_closed(EDGE, self.now);
                    self.notified += incoming.len();
                }
            }
            if elapsed % 100 < 10 {
                self.heartbeat(elapsed);
            }
        }

        fn network(&mut self, elapsed: u64) {
            if let Some(started) = self.attempt_started {
                // the handshake is repeated every second
                let retry = (self.now - started).as_millis() % 1000 == 20;
                if self.peer_up && retry {
                    self.attempt_started = None;
                    self.link = Link {
                        refused: self.peer_refuses,
                        connected_since: (!self.peer_refuses).then_some(self.now),
                        ..Default::default()
                    };
                } else if self.now - started >= Duration::from_secs(5) {
                    self.attempt_started = None;
                    self.link = Link::default();
                }
            }
            let ping = if self.captured_since.is_some() {
                100
            } else {
                500
            };
            if self.link.connected_since.is_some() && self.peer_up && elapsed % ping == 50 {
                self.link.last_heard = Some(self.now);
                self.link.alive = true;
            }
        }

        fn heartbeat(&mut self, elapsed: u64) {
            self.edges.begin_check(self.now);
            let action = self
                .edges
                .check(PEER, self.link, self.captured_since, self.now);
            if self.captured_since.is_some() && !self.edges.is_open(PEER) {
                self.captured_since = None;
                self.releases.push(elapsed);
            }
            match action {
                Action::None => {}
                Action::Connect => {
                    assert!(self.attempt_started.is_none(), "two attempts at once");
                    assert!(self.link.connected_since.is_none());
                    self.attempt_started = Some(self.now);
                    self.link = Link {
                        connecting: true,
                        ..Default::default()
                    };
                    self.attempts.push(elapsed);
                }
                Action::Drop => {
                    self.link = Link::default();
                    self.drops.push(elapsed);
                }
            }
        }
    }

    #[test]
    fn frozen_peer_is_released_once_and_not_captured_again() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        sim.pushing = true;
        sim.run(ms(1_000));
        assert_eq!(sim.captures, [2_010]);

        sim.peer_up = false;
        sim.run(ms(30_000));
        assert_eq!(sim.captures.len(), 1, "captured again: {:?}", sim.captures);
        assert_eq!(sim.releases.len(), 1);
        assert!(sim.releases[0] <= 3_000 + 800, "{:?}", sim.releases);
        assert_eq!(sim.drops.len(), 1);

        // the peer continues: usable again without any help
        sim.peer_up = true;
        let resumed = sim.elapsed();
        sim.run(ms(3_000));
        assert_eq!(sim.captures.len(), 2);
        assert!(sim.captures[1] - resumed <= 2_000, "{:?}", sim.captures);
        assert_eq!(sim.releases.len(), 1);
    }

    #[test]
    fn short_freeze_keeps_the_connection() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        sim.pushing = true;
        sim.run(ms(1_000));
        sim.peer_up = false;
        sim.run(ms(1_000));
        assert_eq!(sim.releases.len(), 1);
        sim.peer_up = true;
        sim.run(ms(1_000));
        assert_eq!(sim.captures.len(), 2);
        assert!(sim.captures[1] - sim.releases[0] >= HOLD.as_millis() as u64);
        assert_eq!(sim.attempts.len(), 1);
        assert!(sim.drops.is_empty());
    }

    #[test]
    fn restarted_peer_is_usable_again() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        assert!(sim.edges.is_open(PEER));
        sim.peer_dies();
        sim.run(ms(10_000));
        assert!(!sim.edges.is_open(PEER));
        assert_eq!(sim.drops.len(), 1);
        sim.peer_up = true;
        sim.run(ms(2_000));
        assert!(sim.edges.is_open(PEER));
        assert!(sim.captures.is_empty());
    }

    #[test]
    fn failed_send_closes_until_the_peer_is_heard_again() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        let now = sim.now;
        sim.edges.fail(PEER, now);
        assert!(!sim.edges.open_at(EDGE));
        // the last message is older than the failure
        assert_eq!(sim.edges.check(PEER, sim.link, None, now), Action::None);
        assert!(!sim.edges.open_at(EDGE));
        sim.run(ms(600));
        assert!(sim.edges.open_at(EDGE));
    }

    #[test]
    fn first_crossing_without_a_connection_is_not_captured() {
        let mut sim = Sim::new();
        sim.peer_up = false;
        sim.pushing = true;
        sim.run(ms(20_000));
        assert!(sim.captures.is_empty());
        assert!(sim.releases.is_empty());
        // pushing without a pause does not cause more attempts
        assert!(sim.attempts.len() <= 5, "{:?}", sim.attempts);
    }

    #[test]
    fn connection_alone_does_not_open_the_edge() {
        let mut edges = Edges::default();
        edges.add(PEER, EDGE, CaptureType::Default);
        let now = Instant::now();
        let mut link = Link {
            connected_since: Some(now),
            ..Default::default()
        };
        assert_eq!(edges.check(PEER, link, None, now), Action::None);
        assert!(!edges.open_at(EDGE));
        // heard from it, but its emulation is disabled
        link.last_heard = Some(now + ms(10));
        assert_eq!(edges.check(PEER, link, None, now + ms(20)), Action::None);
        assert!(!edges.open_at(EDGE));
        link.alive = true;
        assert_eq!(edges.check(PEER, link, None, now + ms(20)), Action::None);
        assert!(edges.open_at(EDGE));
        // and closed again as soon as that changes
        link.alive = false;
        assert_eq!(edges.check(PEER, link, None, now + ms(30)), Action::None);
        assert!(!edges.open_at(EDGE));
    }

    #[test]
    fn attempts_back_off_while_a_peer_is_away() {
        let mut edges = Edges::default();
        edges.add(PEER, EDGE, CaptureType::Default);
        let start = Instant::now();
        // attempts fail immediately, which is the worst case
        let attempts = |edges: &mut Edges, from: u64, to: u64| {
            (from..to)
                .step_by(100)
                .filter(|&t| {
                    let now = start + ms(t);
                    edges.begin_check(now);
                    edges.check(PEER, Link::default(), None, now) == Action::Connect
                })
                .collect::<Vec<_>>()
        };
        const HOUR: u64 = 3_600_000;
        let first = attempts(&mut edges, 0, 30_000);
        assert_eq!(first[0], 0);
        assert!(first.len() <= 30);
        assert!(first.windows(2).all(|w| w[1] - w[0] >= 1_000));
        attempts(&mut edges, 30_000, HOUR);
        let later = attempts(&mut edges, HOUR, 2 * HOUR);
        assert!(later.len() <= 60, "{} attempts in an hour", later.len());

        // crossing the edge probes at once, but not without limit
        let mut crossing = 0;
        for t in (2 * HOUR..2 * HOUR + 10_000).step_by(100) {
            let now = start + ms(t);
            edges.crossed_closed(EDGE, now);
            crossing += usize::from(!attempts(&mut edges, t, t + 100).is_empty());
        }
        assert!((9..=11).contains(&crossing), "{crossing} attempts in 10s");
    }

    #[test]
    fn refusing_peer_is_only_asked_when_there_is_a_reason() {
        let mut sim = Sim::new();
        sim.peer_refuses = true;
        sim.run(ms(60_000));
        assert_eq!(sim.attempts.len(), 1);
        // the peer connected to us
        sim.edges.want(PEER);
        sim.run(ms(10_000));
        assert_eq!(sim.attempts.len(), 2);
        // it was told to accept us and the user crosses
        sim.peer_refuses = false;
        sim.pushing = true;
        sim.run(ms(2_000));
        assert_eq!(sim.attempts.len(), 3);
        assert_eq!(sim.captures.len(), 1);
    }

    #[test]
    fn incoming_peer_behind_a_closed_edge_is_told_about_crossings() {
        let mut sim = Sim::new();
        sim.edges.add(INCOMING, EDGE, CaptureType::EnterOnly);
        sim.peer_up = false;
        sim.pushing = true;
        sim.run(ms(1_000));
        assert!(sim.captures.is_empty());
        assert!((5..=11).contains(&sim.notified), "{}", sim.notified);

        // without any outgoing peer as well, and never captured
        let mut edges = Edges::default();
        edges.add(INCOMING, EDGE, CaptureType::EnterOnly);
        assert!(!edges.open_at(EDGE));
        let (incoming, unreachable) = edges.crossed_closed(EDGE, Instant::now());
        assert_eq!((incoming, unreachable), (vec![INCOMING], vec![]));
        // other edges are not affected
        let (incoming, _) = edges.crossed_closed(Position::Right, Instant::now());
        assert!(incoming.is_empty());
    }

    #[test]
    fn being_stopped_ourselves_closes_edges_but_keeps_connections() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        assert!(sim.edges.is_open(PEER));
        sim.now += ms(20_000);
        sim.heartbeat(0);
        assert!(!sim.edges.is_open(PEER));
        assert!(sim.drops.is_empty());
        sim.run(ms(600));
        assert!(sim.edges.is_open(PEER));
        assert_eq!(sim.attempts.len(), 1);
    }

    #[test]
    fn answering_peer_stays_captured() {
        let mut sim = Sim::new();
        sim.run(ms(2_000));
        sim.pushing = true;
        sim.run(ms(60_000));
        assert_eq!(sim.captures.len(), 1);
        assert!(sim.releases.is_empty());
    }
}
