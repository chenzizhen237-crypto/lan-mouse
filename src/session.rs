//! Reliable input on top of a network which may lose, repeat and reorder it.
//!
//! [`Outbox`] is the sending end of a capture, [`Inbox`] the receiving end of a
//! connection. See [`lan_mouse_proto::Message`] for what they exchange.
//!
//! - Keys, buttons, scrolling, `Enter` and `Leave` are sent again until they are
//!   received, and take effect once and in order.
//! - Motion is not sent again: the next frame contains it as well. It waits for
//!   the events before it, so that a click does not end up somewhere else.
//! - A session which is over never comes back. Whatever arrives late is ignored,
//!   and the sender is told so.
//! - After leaving, input which is older than [`LATE`] does not take effect
//!   anymore. The session is abandoned then, which only releases what is held.
//! - All of this is limited in time. The sender gives up after [`GIVE_UP`], the
//!   receiver releases everything after [`SESSION_TIMEOUT`] without a sign of the
//!   session, even if the peer itself still responds.
//!
//! None of this counts as a sign of life of the peer. Only what it sends does,
//! see [`crate::peer_health`].
//!
//! The caller provides the clock and the network.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

use input_event::{Event, KeyboardEvent, PointerEvent};
use lan_mouse_proto::{Frame, Message, ProtoEvent};

/// Send an event again if it was not acknowledged after this time. Most replies
/// take 6ms and nearly all less than this.
const RESEND_INTERVAL: Duration = Duration::from_millis(100);
/// how many events are sent again at the same time
const MAX_RESEND: usize = 16;
/// An event which was not acknowledged for this long never will be.
const GIVE_UP: Duration = Duration::from_secs(1);
/// Nobody expects input to have an effect after this time, if they do something
/// else in the meantime. This is enough to send an event three times.
pub(crate) const LATE: Duration = Duration::from_millis(300);
/// limits how many events may be on their way
const WINDOW: usize = 1024;
/// End a session after this much silence. The sender reports what is held every
/// 100ms.
const SESSION_TIMEOUT: Duration = Duration::from_millis(1200);

/// The peer does not acknowledge what we send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GaveUp;

/// code of a key or button, and whether it was pressed
fn transition(event: &Event) -> Option<(u32, bool)> {
    match *event {
        Event::Keyboard(KeyboardEvent::Key { key, state, .. }) => Some((key, state != 0)),
        Event::Pointer(PointerEvent::Button { button, state, .. }) => Some((button, state != 0)),
        _ => None,
    }
}

fn release(code: u32) -> Event {
    // the codes of buttons begin here, there are more keys after them
    const BUTTONS: std::ops::Range<u32> = 0x100..0x160;
    if BUTTONS.contains(&code) {
        Event::Pointer(PointerEvent::Button {
            time: 0,
            button: code,
            state: 0,
        })
    } else {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: code,
            state: 0,
        })
    }
}

#[derive(Debug)]
struct Unacknowledged {
    frame: Frame,
    first_sent: Instant,
    last_sent: Instant,
}

/// sending end of a session
#[derive(Debug)]
pub(crate) struct Outbox {
    session: u32,
    number: u32,
    sequence: u32,
    x: f64,
    y: f64,
    /// in the order of their sequence
    unacknowledged: VecDeque<Unacknowledged>,
    held: BTreeSet<u32>,
    entered: bool,
    left: bool,
    abandoned: Option<Abandoned>,
}

#[derive(Debug)]
struct Abandoned {
    since: Instant,
    last_sent: Instant,
}

/// what a reply means for a session
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// it belongs to another session, or is nothing new
    Nothing,
    /// the peer accepted the session
    Entered,
    /// the session is over
    Closed,
}

impl Outbox {
    /// `clock` is the time to tell the peer, `now` the same time for ourselves.
    pub(crate) fn enter(
        session: u32,
        enter: impl Into<ProtoEvent>,
        now: Instant,
        clock: u32,
    ) -> (Self, Frame) {
        let mut outbox = Self {
            session,
            number: 0,
            sequence: 0,
            x: 0.,
            y: 0.,
            unacknowledged: VecDeque::new(),
            held: BTreeSet::new(),
            entered: false,
            left: false,
            abandoned: None,
        };
        let frame = outbox.reliable(enter.into(), now, clock);
        (outbox, frame)
    }

    fn frame(&mut self, event: Option<ProtoEvent>, clock: u32) -> Frame {
        self.number += 1;
        Frame {
            session: self.session,
            number: self.number,
            sequence: self.sequence,
            sent: clock,
            x: self.x,
            y: self.y,
            event,
        }
    }

    fn reliable(&mut self, event: ProtoEvent, now: Instant, clock: u32) -> Frame {
        self.sequence += 1;
        let frame = self.frame(Some(event), clock);
        self.unacknowledged.push_back(Unacknowledged {
            frame,
            first_sent: now,
            last_sent: now,
        });
        frame
    }

    /// The frame for an event, `None` if the peer does not have to know about it:
    /// keys which are held down repeat, but the peer does that itself.
    pub(crate) fn input(&mut self, event: Event, now: Instant, clock: u32) -> Option<Frame> {
        if let Event::Pointer(PointerEvent::Motion { dx, dy, .. }) = event {
            self.x += dx;
            self.y += dy;
            return Some(self.frame(None, clock));
        }
        let changed = match transition(&event) {
            Some((code, true)) => self.held.insert(code),
            Some((code, false)) => self.held.remove(&code),
            None => true,
        };
        changed.then(|| self.reliable(ProtoEvent::Input(event), now, clock))
    }

    /// End the session. Nothing is held afterwards. Everything before still
    /// takes effect, unless it takes longer than [`LATE`].
    pub(crate) fn leave(&mut self, now: Instant, clock: u32) -> Vec<Frame> {
        self.left = true;
        let releases = std::mem::take(&mut self.held).into_iter().map(release);
        releases
            .map(ProtoEvent::Input)
            .chain([ProtoEvent::Leave(0)])
            .map(|event| self.reliable(event, now, clock))
            .collect()
    }

    /// End the session at once: the peer releases everything, and ignores what
    /// it has not received or what still waits for something else.
    pub(crate) fn abandon(&mut self, now: Instant) -> Message {
        self.unacknowledged.clear();
        self.held.clear();
        self.abandoned = Some(Abandoned {
            since: now,
            last_sent: now,
        });
        closed(self.session, self.sequence)
    }

    /// What to send again right before another session begins, because it is too
    /// late afterwards.
    pub(crate) fn last_chance(&self, now: Instant) -> Vec<Message> {
        let frames = self.unacknowledged.iter().take(MAX_RESEND);
        frames
            .take_while(|u| now.saturating_duration_since(u.first_sent) < LATE)
            .map(|u| Message::Frame(u.frame))
            .collect()
    }

    pub(crate) fn handle_reply(&mut self, session: u32, sequence: u32, closed: bool) -> Reply {
        if session != self.session {
            return Reply::Nothing;
        }
        if closed {
            return Reply::Closed;
        }
        while self
            .unacknowledged
            .front()
            .is_some_and(|u| u.frame.sequence <= sequence)
        {
            self.unacknowledged.pop_front();
        }
        if sequence > 0 && !self.entered {
            self.entered = true;
            return Reply::Entered;
        }
        Reply::Nothing
    }

    /// when to call [`Outbox::resend`]
    pub(crate) fn due(&self) -> Option<Instant> {
        let resend = self.unacknowledged.iter().take(MAX_RESEND);
        let abandoned = self.abandoned.iter().map(|a| a.last_sent);
        let last_sent = resend.map(|u| u.last_sent).chain(abandoned).min();
        last_sent.map(|last_sent| last_sent + RESEND_INTERVAL)
    }

    /// what to send again now
    pub(crate) fn resend(&mut self, now: Instant) -> Result<Vec<Message>, GaveUp> {
        if let Some(abandoned) = &mut self.abandoned {
            if now.saturating_duration_since(abandoned.since) >= GIVE_UP {
                return Err(GaveUp);
            }
            if now.saturating_duration_since(abandoned.last_sent) < RESEND_INTERVAL {
                return Ok(vec![]);
            }
            abandoned.last_sent = now;
            return Ok(vec![closed(self.session, self.sequence)]);
        }
        let Some(oldest) = self.unacknowledged.front() else {
            return Ok(vec![]);
        };
        let age = now.saturating_duration_since(oldest.first_sent);
        if self.left && age >= LATE {
            return Ok(vec![self.abandon(now)]);
        }
        if age >= GIVE_UP || self.unacknowledged.len() > WINDOW {
            return Err(GaveUp);
        }
        Ok(self
            .unacknowledged
            .iter_mut()
            .take(MAX_RESEND)
            .filter(|u| now.saturating_duration_since(u.last_sent) >= RESEND_INTERVAL)
            .map(|u| {
                u.last_sent = now;
                Message::Frame(u.frame)
            })
            .collect())
    }

    /// what is held, to be sent regularly
    pub(crate) fn held(&self) -> Message {
        Message::Held {
            session: self.session,
            sequence: self.sequence,
            codes: self.held.iter().copied().collect(),
        }
    }
}

/// An event which takes effect now
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Delivery {
    pub(crate) event: ProtoEvent,
    /// when the peer sent it, see [`Frame::sent`]
    pub(crate) sent: u32,
}

#[derive(Debug)]
struct Session {
    /// sequence of the last event which took effect
    delivered: u32,
    /// events which arrived before an earlier one
    early: BTreeMap<u32, Frame>,
    /// latest motion which arrived before an earlier event
    early_motion: Option<Frame>,
    /// latest frame whose motion took effect
    number: u32,
    x: f64,
    y: f64,
    last_heard: Instant,
}

impl Session {
    fn move_to(&mut self, frame: &Frame, out: &mut Vec<Delivery>) {
        if frame.number <= self.number {
            return;
        }
        self.number = frame.number;
        let (dx, dy) = (frame.x - self.x, frame.y - self.y);
        (self.x, self.y) = (frame.x, frame.y);
        if (dx, dy) != (0., 0.) {
            let motion = PointerEvent::Motion { time: 0, dx, dy };
            out.push(Delivery {
                event: ProtoEvent::Input(Event::Pointer(motion)),
                sent: frame.sent,
            });
        }
    }

    /// Returns whether the session goes on.
    fn receive(&mut self, frame: Frame, out: &mut Vec<Delivery>) -> bool {
        if frame.event.is_none() {
            if self.early_motion.is_none_or(|m| m.number < frame.number) {
                self.early_motion = Some(frame);
            }
        } else if frame.sequence > self.delivered
            && frame.sequence - self.delivered <= WINDOW as u32
        {
            self.early.insert(frame.sequence, frame);
        }
        while let Some(frame) = self.early.remove(&(self.delivered + 1)) {
            self.delivered += 1;
            self.move_to(&frame, out);
            if let Some(event) = frame.event {
                out.push(Delivery {
                    event,
                    sent: frame.sent,
                });
                if matches!(event, ProtoEvent::Leave(_)) {
                    return false;
                }
            }
        }
        if let Some(motion) = self.early_motion.filter(|m| m.sequence <= self.delivered) {
            self.early_motion = None;
            self.move_to(&motion, out);
        }
        true
    }
}

/// receiving end of all sessions of a connection
#[derive(Debug, Default)]
pub(crate) struct Inbox {
    /// the latest session
    session: u32,
    /// `None` if it is over
    open: Option<Session>,
}

impl Inbox {
    /// Add what takes effect now to `out` and return the reply.
    pub(crate) fn receive(
        &mut self,
        frame: Frame,
        now: Instant,
        out: &mut Vec<Delivery>,
    ) -> Option<Message> {
        if frame.session > self.session {
            // Only the beginning starts a session. If something else arrives
            // first, it is sent again.
            if !frame.event.is_some_and(|e| e.is_enter()) || frame.sequence != 1 {
                return None;
            }
            if self.close() {
                out.push(Delivery {
                    event: ProtoEvent::Leave(0),
                    sent: frame.sent,
                });
            }
            self.session = frame.session;
            self.open = Some(Session {
                delivered: 0,
                early: BTreeMap::new(),
                early_motion: None,
                number: 0,
                x: 0.,
                y: 0.,
                last_heard: now,
            });
        }
        let Some(session) = self.current(frame.session) else {
            return Some(closed(frame.session, frame.sequence));
        };
        session.last_heard = now;
        let open = session.receive(frame, out);
        let sequence = session.delivered;
        if !open {
            self.open = None;
        }
        // motion needs no reply
        frame.event.map(|_| Message::Received {
            session: self.session,
            sequence,
            closed: !open,
        })
    }

    fn current(&mut self, session: u32) -> Option<&mut Session> {
        self.open.as_mut().filter(|_| session == self.session)
    }

    /// Handle [`Message::Held`]. Returns the reply, and whether everything but
    /// the reported keys has to be released.
    pub(crate) fn held(
        &mut self,
        session: u32,
        sequence: u32,
        now: Instant,
    ) -> (Option<Message>, bool) {
        if session > self.session {
            return (None, false);
        }
        match self.current(session) {
            Some(session) => {
                session.last_heard = now;
                // otherwise it is about something in the past or in the future
                (None, session.delivered == sequence)
            }
            None => (Some(closed(session, sequence)), false),
        }
    }

    /// End the session if nothing was heard of it for too long. Returns whether
    /// that is the case, everything has to be released then.
    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        let expired = self.open.as_ref().is_some_and(|session| {
            now.saturating_duration_since(session.last_heard) > SESSION_TIMEOUT
        });
        expired && self.close()
    }

    /// The peer has abandoned a session, see [`Outbox::abandon`]. Returns the
    /// reply, and whether everything has to be released.
    pub(crate) fn abandoned(&mut self, session: u32, sequence: u32) -> (Message, bool) {
        let ended = session >= self.session && self.close();
        // even if the beginning of it still arrives
        self.session = self.session.max(session);
        (closed(session, sequence), ended)
    }

    /// the latest one
    pub(crate) fn session(&self) -> u32 {
        self.session
    }

    /// Whether there has been a session.
    pub(crate) fn used(&self) -> bool {
        self.session > 0
    }

    /// End the session, if there is one. Returns whether there was.
    pub(crate) fn close(&mut self) -> bool {
        self.open.take().is_some()
    }
}

/// The session is over.
pub(crate) fn closed(session: u32, sequence: u32) -> Message {
    Message::Received {
        session,
        sequence,
        closed: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{BTN_LEFT, Scroll, ScrollPhase, scancode};
    use lan_mouse_proto::Position;

    const MS: Duration = Duration::from_millis(1);
    const ENTER: ProtoEvent = ProtoEvent::Enter(Position::Left);
    const LEAVE: ProtoEvent = ProtoEvent::Leave(0);
    const A: u32 = scancode::Linux::KeyA as u32;
    const LEFT_SHIFT: u32 = scancode::Linux::KeyLeftShift as u32;
    const RIGHT_SHIFT: u32 = scancode::Linux::KeyRightShift as u32;

    fn key(key: u32, state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        })
    }

    fn button(state: u32) -> Event {
        Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state,
        })
    }

    fn motion(dx: f64, dy: f64) -> Event {
        Event::Pointer(PointerEvent::Motion { time: 0, dx, dy })
    }

    fn scroll() -> Event {
        Event::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: 120,
        })
    }

    /// what happens to the packets of one direction, over and over again
    #[derive(Clone, Copy)]
    enum Fate {
        /// arrives after this many milliseconds
        Arrives(u32),
        /// arrives twice
        Repeated(u32, u32),
        Lost,
    }
    use Fate::*;

    struct Direction {
        script: Vec<Fate>,
        /// loses everything
        down: bool,
        sent: usize,
        /// time of arrival, order of sending, number of the copy
        packets: BTreeMap<(Instant, usize, u8), Message>,
    }

    impl Direction {
        fn new(script: &[Fate]) -> Self {
            Self {
                script: script.to_vec(),
                down: false,
                sent: 0,
                packets: BTreeMap::new(),
            }
        }

        /// Loses a tenth of all packets, repeats some, and delays some by up to
        /// 93ms, so that they also arrive in another order.
        fn bad(seed: u32) -> Vec<Fate> {
            let mut state = seed;
            let mut random = |range: u32| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 16) % range
            };
            let mut latency = move || match random(5) {
                0 => random(89) + 5,
                _ => 5,
            };
            (0..1009)
                .map(|i| match (i * 7 + seed) % 20 {
                    0 | 9 => Lost,
                    3 => Repeated(latency(), latency()),
                    _ => Arrives(latency()),
                })
                .collect()
        }

        fn send(&mut self, message: Message, now: Instant) {
            // what arrives is what was encoded
            let message = Message::decode(message.encode().as_ref()).expect("valid");
            let fate = self.script[self.sent % self.script.len()];
            self.sent += 1;
            if self.down {
                return;
            }
            let mut arrive = |ms: u32, copy: u8| {
                self.packets
                    .insert((now + MS * ms, self.sent, copy), message);
            };
            match fate {
                Arrives(ms) => arrive(ms, 0),
                Repeated(first, second) => {
                    arrive(first, 0);
                    arrive(second, 1);
                }
                Lost => {}
            }
        }

        fn receive(&mut self, now: Instant) -> Option<Message> {
            let (&(at, ..), _) = self.packets.first_key_value()?;
            (at <= now).then(|| self.packets.pop_first().expect("first").1)
        }
    }

    /// both ends and the network, in steps of a millisecond
    struct Sim {
        start: Instant,
        now: Instant,
        outbox: Option<Outbox>,
        /// left, but not acknowledged
        leaving: Vec<Outbox>,
        next_session: u32,
        inbox: Inbox,
        there: Direction,
        back: Direction,
        /// everything which took effect
        delivered: Vec<ProtoEvent>,
        /// what the receiver holds down
        held: BTreeSet<u32>,
        entered: bool,
        gave_up: Option<u32>,
        closed: usize,
    }

    impl Sim {
        fn new(there: &[Fate], back: &[Fate]) -> Self {
            let start = Instant::now();
            Self {
                start,
                now: start,
                outbox: None,
                leaving: vec![],
                next_session: 1,
                inbox: Inbox::default(),
                there: Direction::new(there),
                back: Direction::new(back),
                delivered: vec![],
                held: BTreeSet::new(),
                entered: false,
                gave_up: None,
                closed: 0,
            }
        }

        fn elapsed(&self) -> u32 {
            (self.now - self.start).as_millis() as u32
        }

        fn enter(&mut self) {
            for outbox in std::mem::take(&mut self.leaving) {
                for message in outbox.last_chance(self.now) {
                    self.there.send(message, self.now);
                }
            }
            let session = self.next_session;
            self.next_session += 1;
            let (outbox, frame) = Outbox::enter(session, Position::Left, self.now, 0);
            self.outbox = Some(outbox);
            self.entered = false;
            self.there.send(Message::Frame(frame), self.now);
        }

        fn input(&mut self, event: Event) {
            let clock = self.elapsed() * 1000;
            let outbox = self.outbox.as_mut().expect("entered");
            if let Some(frame) = outbox.input(event, self.now, clock) {
                self.there.send(Message::Frame(frame), self.now);
            }
        }

        fn leave(&mut self) {
            let mut outbox = self.outbox.take().expect("entered");
            for frame in outbox.leave(self.now, 0) {
                self.there.send(Message::Frame(frame), self.now);
            }
            self.leaving.push(outbox);
        }

        fn abandon(&mut self) {
            let mut outbox = self.outbox.take().expect("entered");
            self.there.send(outbox.abandon(self.now), self.now);
            self.leaving.push(outbox);
        }

        /// The network does not transport anything in either direction.
        fn set_down(&mut self, down: bool) {
            (self.there.down, self.back.down) = (down, down);
        }

        fn run(&mut self, ms: u32) {
            for _ in 0..ms {
                self.now += MS;
                self.step();
            }
        }

        fn step(&mut self) {
            while let Some(message) = self.back.receive(self.now) {
                let Message::Received {
                    session,
                    sequence,
                    closed,
                } = message
                else {
                    panic!("{message:?}");
                };
                self.leaving
                    .retain_mut(|o| o.handle_reply(session, sequence, closed) != Reply::Closed);
                let outbox = self.outbox.as_mut();
                match outbox.map(|o| o.handle_reply(session, sequence, closed)) {
                    Some(Reply::Entered) => self.entered = true,
                    Some(Reply::Closed) => {
                        self.outbox = None;
                        self.closed += 1;
                    }
                    _ => {}
                }
            }
            let mut again = vec![];
            for outbox in self.outbox.iter_mut().chain(&mut self.leaving) {
                if outbox.due().is_some_and(|due| due <= self.now) {
                    match outbox.resend(self.now) {
                        Ok(messages) => again.extend(messages),
                        Err(GaveUp) => self.gave_up = Some(outbox.session),
                    }
                }
            }
            if let Some(session) = self.gave_up {
                self.leaving.retain(|o| o.session != session);
                self.outbox.take_if(|o| o.session == session);
            }
            if self.elapsed().is_multiple_of(100) {
                self.there_held();
            }
            for message in again {
                self.there.send(message, self.now);
            }
            while let Some(message) = self.there.receive(self.now) {
                self.receive(message);
            }
            if self.inbox.expire(self.now) {
                self.apply(LEAVE);
            }
        }

        fn there_held(&mut self) {
            if let Some(outbox) = &self.outbox {
                self.there.send(outbox.held(), self.now);
            }
        }

        fn receive(&mut self, message: Message) {
            let reply = match message {
                Message::Frame(frame) => {
                    let mut out = vec![];
                    let reply = self.inbox.receive(frame, self.now, &mut out);
                    for delivery in out {
                        self.apply(delivery.event);
                    }
                    reply
                }
                Message::Held {
                    session,
                    sequence,
                    codes,
                } => {
                    let (reply, reconcile) = self.inbox.held(session, sequence, self.now);
                    if reconcile {
                        self.held.retain(|&code| codes.contains(code));
                    }
                    reply
                }
                Message::Received {
                    session,
                    sequence,
                    closed: true,
                } => {
                    let (reply, ended) = self.inbox.abandoned(session, sequence);
                    if ended {
                        self.apply(LEAVE);
                    }
                    Some(reply)
                }
                message => panic!("{message:?}"),
            };
            if let Some(reply) = reply {
                self.back.send(reply, self.now);
            }
        }

        fn apply(&mut self, event: ProtoEvent) {
            self.delivered.push(event);
            match event {
                ProtoEvent::Leave(_) => self.held.clear(),
                ProtoEvent::Input(event) => match transition(&event) {
                    Some((code, true)) => assert!(self.held.insert(code), "pressed twice"),
                    Some((code, false)) => {
                        self.held.remove(&code);
                    }
                    None => {}
                },
                _ => {}
            }
        }

        /// everything but motion
        fn events(&self) -> Vec<ProtoEvent> {
            let is_motion = |e: &ProtoEvent| {
                matches!(
                    e,
                    ProtoEvent::Input(Event::Pointer(PointerEvent::Motion { .. }))
                )
            };
            self.delivered
                .iter()
                .copied()
                .filter(|e| !is_motion(e))
                .collect()
        }

        /// where the pointer is at each event which is not motion
        fn positions(&self) -> Vec<(f64, f64)> {
            let (mut x, mut y) = (0., 0.);
            let mut positions = vec![];
            for event in &self.delivered {
                match event {
                    ProtoEvent::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. })) => {
                        x += dx;
                        y += dy;
                    }
                    _ => positions.push((x, y)),
                }
            }
            positions.push((x, y));
            positions
        }
    }

    fn input(event: Event) -> ProtoEvent {
        ProtoEvent::Input(event)
    }

    const GOOD: &[Fate] = &[Arrives(5)];

    /// typing, clicking, scrolling and dragging
    fn session() -> Vec<Event> {
        vec![
            motion(10., 1.),
            key(LEFT_SHIFT, 1),
            key(A, 1),
            key(A, 0),
            motion(5., 0.),
            button(1),
            motion(2.5, 0.25),
            key(LEFT_SHIFT, 0),
            button(0),
            motion(1., 0.),
            scroll(),
            scroll(),
            key(A, 1),
            key(A, 0),
        ]
    }

    fn play_session(sim: &mut Sim, pause: u32) {
        sim.enter();
        for event in session() {
            sim.input(event);
            sim.run(pause);
        }
        // otherwise it is too late for some of it if the network is bad enough
        sim.run(900);
        sim.leave();
        sim.run(1500);
    }

    #[test]
    fn bad_network_changes_nothing() {
        for pause in [0, 1, 7, 30] {
            let mut good = Sim::new(GOOD, GOOD);
            play_session(&mut good, pause);
            let mut expected = vec![ENTER];
            expected.extend(session().into_iter().map(input));
            expected.push(LEAVE);
            expected.retain(|e| {
                !matches!(
                    e,
                    ProtoEvent::Input(Event::Pointer(PointerEvent::Motion { .. }))
                )
            });
            assert_eq!(good.events(), expected);

            for seed in 0..20 {
                let there = Direction::bad(seed);
                for back in [GOOD, &Direction::bad(seed + 100)] {
                    let mut bad = Sim::new(&there, back);
                    play_session(&mut bad, pause);
                    assert_eq!(bad.events(), expected, "pause {pause}, seed {seed}");
                    // clicks are where they belong, and no motion is missing
                    assert_eq!(bad.positions(), good.positions());
                    assert!(bad.held.is_empty() && bad.leaving.is_empty());
                    assert_eq!((bad.gave_up, bad.closed), (None, 0));
                }
            }
        }
    }

    fn gesture(phase: ScrollPhase) -> Event {
        Event::Pointer(PointerEvent::Scroll(Scroll {
            phase,
            dy: -3.,
            lines_y: -0.375,
            ..Default::default()
        }))
    }

    #[test]
    fn scroll_phases_arrive_once_and_in_order() {
        use ScrollPhase::*;
        let phases = [
            MayBegin,
            Began,
            Changed,
            Changed,
            Ended,
            MomentumBegan,
            MomentumChanged,
            MomentumChanged,
            MomentumEnded,
        ];
        for seed in 0..20 {
            let mut sim = Sim::new(&Direction::bad(seed), &Direction::bad(seed + 100));
            sim.enter();
            for phase in phases {
                sim.input(gesture(phase));
                sim.run(8);
            }
            sim.run(900);
            let phases = phases.into_iter().map(|phase| input(gesture(phase)));
            let expected: Vec<_> = [ENTER].into_iter().chain(phases).collect();
            assert_eq!(sim.events(), expected, "seed {seed}");
        }
    }

    /// The keys wait for all of the scrolling before them, but not longer than for
    /// a single lost event.
    #[test]
    fn key_after_a_lot_of_lost_scrolling_is_not_late() {
        const COUNT: usize = 36;
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.run(50);
        sim.set_down(true);
        for _ in 0..COUNT {
            sim.input(gesture(ScrollPhase::MomentumChanged));
            sim.run(8);
        }
        sim.input(key(A, 1));
        sim.set_down(false);
        sim.run(150);
        let events = sim.events();
        assert_eq!(events.len(), 1 + COUNT + 1);
        assert_eq!(events.last(), Some(&input(key(A, 1))));
    }

    #[test]
    fn good_network_repeats_nothing() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.run(20);
        assert!(sim.entered);
        for event in session() {
            sim.input(event);
        }
        sim.run(20);
        assert_eq!(sim.outbox.as_ref().unwrap().due(), None);
        // a frame per event
        assert_eq!(sim.there.sent, 1 + session().len());
    }

    #[test]
    fn repeating_keys_are_only_sent_once() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        for state in [1, 1, 1, 0] {
            sim.input(key(A, state));
        }
        // held since before the capture
        sim.input(key(LEFT_SHIFT, 0));
        sim.run(20);
        assert_eq!(sim.events(), [ENTER, input(key(A, 1)), input(key(A, 0))]);
    }

    #[test]
    fn left_and_right_modifiers_are_distinct() {
        let mut sim = Sim::new(&Direction::bad(1), &Direction::bad(2));
        sim.enter();
        sim.input(key(LEFT_SHIFT, 1));
        sim.input(key(RIGHT_SHIFT, 1));
        sim.input(key(LEFT_SHIFT, 0));
        sim.run(900);
        assert_eq!(sim.held, BTreeSet::from([RIGHT_SHIFT]));
        // and released when leaving
        sim.there.script = GOOD.to_vec();
        sim.leave();
        sim.run(900);
        assert!(sim.held.is_empty());
        assert_eq!(
            sim.events()[3..],
            [input(key(LEFT_SHIFT, 0)), input(key(RIGHT_SHIFT, 0)), LEAVE]
        );
    }

    #[test]
    fn drag_waits_for_the_lost_click() {
        // `Enter` arrives, the click does not at first
        let mut sim = Sim::new(
            &[Arrives(5), Lost, Arrives(5), Arrives(5), Arrives(5)],
            GOOD,
        );
        sim.enter();
        sim.run(10);
        sim.input(button(1));
        sim.input(motion(30., 0.));
        sim.run(50);
        assert_eq!(sim.delivered, [ENTER]);
        sim.run(100);
        assert_eq!(
            sim.delivered,
            [ENTER, input(button(1)), input(motion(30., 0.))]
        );
    }

    #[test]
    fn lost_motion_is_part_of_the_next() {
        let mut sim = Sim::new(&[Arrives(5), Lost, Lost, Arrives(5)], GOOD);
        sim.enter();
        for _ in 0..3 {
            sim.input(motion(0.5, -1.));
        }
        sim.run(10);
        assert_eq!(sim.delivered, [ENTER, input(motion(1.5, -3.))]);
    }

    #[test]
    fn late_and_repeated_input_does_nothing_after_leaving() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.input(key(A, 1));
        sim.input(key(A, 0));
        // everything that is on its way arrives once more, much later
        let late: Vec<_> = sim.there.packets.values().copied().collect();
        sim.run(20);
        sim.leave();
        sim.run(20);
        let before = sim.delivered.clone();
        for &message in &late {
            sim.receive(message);
        }
        assert_eq!(sim.delivered, before);

        // nor in the next session
        sim.enter();
        sim.run(20);
        for &message in &late {
            sim.receive(message);
        }
        assert_eq!(sim.delivered[before.len()..], [ENTER]);
        // which is not affected by the replies either
        sim.run(20);
        assert!(sim.outbox.is_some());
        assert_eq!(sim.closed, 0);
    }

    /// something of everything which must not happen late
    fn type_and_click(sim: &mut Sim) {
        for event in [key(A, 1), key(A, 0), button(1), button(0), scroll()] {
            sim.input(event);
        }
    }

    #[test]
    fn input_before_leaving_takes_effect() {
        // everything but `Enter` gets lost once
        let mut script = vec![Arrives(5); 100];
        script[1..7].fill(Lost);
        let mut sim = Sim::new(&script, GOOD);
        sim.enter();
        sim.run(10);
        type_and_click(&mut sim);
        sim.leave();
        sim.run(120);
        assert_eq!(
            sim.events(),
            [
                ENTER,
                input(key(A, 1)),
                input(key(A, 0)),
                input(button(1)),
                input(button(0)),
                input(scroll()),
                LEAVE
            ]
        );
        assert!(sim.leaving.is_empty());
    }

    #[test]
    fn nothing_takes_effect_long_after_leaving() {
        // left this long after the last input
        for pause in [0, 50, 250, 550] {
            let mut sim = Sim::new(GOOD, GOOD);
            sim.enter();
            sim.input(key(RIGHT_SHIFT, 1));
            sim.run(20);
            sim.set_down(true);
            type_and_click(&mut sim);
            sim.run(pause);
            sim.leave();
            sim.run(800 - pause);
            sim.set_down(false);
            // before the receiver ends the session on its own
            sim.run(120);
            assert_eq!(
                sim.events(),
                [ENTER, input(key(RIGHT_SHIFT, 1)), LEAVE],
                "{pause}"
            );
            assert!(sim.held.is_empty() && sim.leaving.is_empty());
        }
    }

    #[test]
    fn abandoned_session_only_releases() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.input(key(RIGHT_SHIFT, 1));
        sim.run(20);
        sim.set_down(true);
        type_and_click(&mut sim);
        sim.run(650);
        sim.abandon();
        sim.run(150);
        sim.set_down(false);
        sim.run(120);
        assert_eq!(sim.events(), [ENTER, input(key(RIGHT_SHIFT, 1)), LEAVE]);
        assert!(sim.held.is_empty() && sim.leaving.is_empty());
        sim.run(1500);
        assert_eq!(sim.events().len(), 3);
    }

    #[test]
    fn abandoned_session_drops_what_waits_for_something_lost() {
        // the first event after `Enter` gets lost, the others arrive
        let mut script = vec![Arrives(5); 100];
        script[1] = Lost;
        let mut sim = Sim::new(&script, GOOD);
        sim.enter();
        sim.run(10);
        type_and_click(&mut sim);
        sim.run(10);
        sim.abandon();
        sim.run(500);
        assert_eq!(sim.events(), [ENTER, LEAVE]);
        assert!(sim.leaving.is_empty());
    }

    #[test]
    fn abandoned_session_does_not_begin_late() {
        let mut script = vec![Arrives(5); 100];
        script[0] = Arrives(200);
        let mut sim = Sim::new(&script, GOOD);
        sim.enter();
        sim.abandon();
        sim.run(500);
        assert_eq!(sim.delivered, []);
        // the next one does
        sim.enter();
        sim.run(10);
        assert_eq!(sim.delivered, [ENTER]);
    }

    #[test]
    fn abandoned_session_does_not_affect_the_next_one() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.run(20);
        sim.abandon();
        let late: Vec<_> = sim.there.packets.values().copied().collect();
        sim.enter();
        sim.input(key(A, 1));
        sim.run(20);
        for message in late {
            sim.receive(message);
        }
        assert_eq!(sim.events(), [ENTER, LEAVE, ENTER, input(key(A, 1))]);
        assert_eq!(sim.held, BTreeSet::from([A]));
    }

    #[test]
    fn lost_input_is_repeated_before_entering_again() {
        // everything after `Enter` until the next one gets lost
        let mut script = vec![Arrives(5); 100];
        script[1..4].fill(Lost);
        let mut sim = Sim::new(&script, GOOD);
        sim.enter();
        sim.run(10);
        sim.input(key(A, 1));
        sim.input(key(A, 0));
        sim.leave();
        sim.run(30);
        sim.enter();
        sim.run(10);
        assert_eq!(
            sim.events(),
            [ENTER, input(key(A, 1)), input(key(A, 0)), LEAVE, ENTER]
        );
    }

    #[test]
    fn new_session_ends_the_previous_one() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.input(key(A, 1));
        sim.run(20);
        // `Leave` got lost, and the sender does not know the old session anymore
        sim.outbox = None;
        sim.enter();
        sim.run(20);
        assert_eq!(sim.events(), [ENTER, input(key(A, 1)), LEAVE, ENTER]);
        assert!(sim.held.is_empty());
    }

    #[test]
    fn vanished_sender_does_not_leave_a_key_held() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.input(key(A, 1));
        sim.run(500);
        assert_eq!(sim.held.len(), 1);
        // no word about the session anymore
        sim.outbox = None;
        sim.run(1_000);
        assert_eq!(sim.held.len(), 1);
        sim.run(300);
        assert!(sim.held.is_empty());
    }

    #[test]
    fn ended_session_releases_the_capture() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.run(20);
        // the receiver released everything for another reason
        assert!(sim.inbox.close());
        let before = sim.delivered.len();
        sim.input(key(A, 1));
        sim.run(20);
        assert_eq!(sim.closed, 1);
        assert_eq!(sim.delivered.len(), before);

        // also if there is no input
        sim.enter();
        sim.run(20);
        assert!(sim.inbox.close());
        sim.run(120);
        assert_eq!(sim.closed, 2);
    }

    #[test]
    fn sender_gives_up_in_time() {
        for (there, back) in [(&[Lost][..], GOOD), (GOOD, &[Lost][..])] {
            let mut sim = Sim::new(there, back);
            sim.enter();
            sim.run(990);
            assert_eq!(sim.gave_up, None);
            sim.run(110);
            assert_eq!(sim.gave_up, Some(1));
            // no more than ten times
            assert!(sim.there.sent <= 20, "{}", sim.there.sent);
        }
    }

    #[test]
    fn wrong_state_is_corrected_without_pressing_anything() {
        let mut sim = Sim::new(GOOD, GOOD);
        sim.enter();
        sim.input(key(A, 1));
        sim.input(key(RIGHT_SHIFT, 1));
        sim.run(20);
        // held for whatever reason, while something else is missing
        sim.held.insert(LEFT_SHIFT);
        sim.held.remove(&A);
        sim.run(120);
        assert_eq!(sim.held, BTreeSet::from([RIGHT_SHIFT]));
    }

    #[test]
    fn outdated_state_is_not_used() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let (mut outbox, enter) = Outbox::enter(1, Position::Left, now, 0);
        let press = outbox.input(key(A, 1), now, 0).unwrap();
        let mut out = vec![];
        inbox.receive(enter, now, &mut out);
        // reported before and after the key was pressed
        assert_eq!(inbox.held(1, 2, now), (None, false));
        assert_eq!(inbox.held(1, 1, now), (None, true));
        inbox.receive(press, now, &mut out);
        assert_eq!(inbox.held(1, 1, now), (None, false));
        assert_eq!(inbox.held(1, 2, now), (None, true));
        // another session
        assert_eq!(inbox.held(2, 2, now), (None, false));
        inbox.close();
        assert_eq!(inbox.held(1, 2, now), (Some(closed(1, 2)), false));
    }

    #[test]
    fn number_of_early_events_is_limited() {
        let now = Instant::now();
        let mut inbox = Inbox::default();
        let (mut outbox, enter) = Outbox::enter(1, Position::Left, now, 0);
        let mut out = vec![];
        inbox.receive(enter, now, &mut out);
        // never arrives
        outbox.input(scroll(), now, 0);
        for _ in 0..WINDOW * 2 {
            let frame = outbox.input(scroll(), now, 0).unwrap();
            inbox.receive(frame, now, &mut out);
        }
        assert!(inbox.open.as_ref().unwrap().early.len() <= WINDOW);
        assert_eq!(outbox.resend(now), Err(GaveUp));
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn buttons_and_keys_are_released_as_such() {
        assert_eq!(release(BTN_LEFT), button(0));
        assert_eq!(release(A), key(A, 0));
        // KEY_OK follows after the buttons
        assert_eq!(release(0x160), key(0x160, 0));
    }
}
