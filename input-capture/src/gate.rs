//! Decides whether local input may be captured, independently of any OS API.
//!
//! The thread that intercepts local input must never wait: not for a lock, a
//! channel or the task that consumes its events. Everything it shares with the
//! rest of the program lives here, in atomics and a non-blocking queue.
//!
//! Capture is only possible while the consumer keeps renewing a lease. When it
//! stops, whoever notices first (the interception callback or a watchdog
//! thread) releases the capture without the consumer's help.
//!
//! There is a [`Slot`] for each capture. It is closed until the consumer opens it.
//! Crossing the edge of a closed one is reported, but leaves local input alone.
//!
//! Every capture session has a generation, so that events and release requests
//! belonging to an older session cannot affect a newer one.
//!
//! All times are milliseconds of an arbitrary monotonic clock and are passed in
//! by the caller.

use std::{
    sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::SeqCst},
    task::{Context, Poll},
    time::Instant,
};

use futures::task::AtomicWaker;
use input_event::{Event, PointerEvent, ScrollPhase};
use tokio::sync::mpsc::{Receiver, Sender};

use crate::{CaptureEvent, CrossedAt, Position};

/// how long a capture survives without the consumer renewing the lease
pub(crate) const LEASE_TTL_MS: u64 = 500;
/// how often the watchdog looks for an expired lease
pub(crate) const WATCHDOG_INTERVAL_MS: u64 = 50;
/// number of events that may be in flight to the consumer
pub(crate) const QUEUE_CAPACITY: usize = 256;

/// enough bits for every evdev key and button code
const KEY_WORDS: usize = 12;

pub(crate) trait Cursor: Send + Sync {
    /// hide the cursor when a capture starts
    fn hide(&self);
    /// make the cursor visible and movable again
    fn show(&self);
    /// move the cursor
    fn warp(&self, x: f64, y: f64);
}

/// why the interception stopped working for good
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// the interception was disabled and has to be created anew
    TapDisabled = 1,
    /// the permission to intercept input was withdrawn
    PermissionRevoked = 2,
}

pub(crate) struct Queued {
    generation: u64,
    slot: Slot,
    event: CaptureEvent,
    /// only if somebody wants to know, see [`Gate::measure`]
    captured_at: Option<Instant>,
}

/// Number of a capture. Each of them is opened, captured and reported on its own, so
/// that one whose peer does not respond never affects the others.
pub(crate) type Slot = u8;

/// there cannot be more captures than this
pub(crate) const SLOTS: Slot = 64;

const SLOT_BITS: u32 = SLOTS.trailing_zeros();

/// flag of a slot in a set of slots
fn bit(slot: Slot) -> u64 {
    1 << (slot % SLOTS)
}

fn encode(generation: u64, slot: Slot) -> u64 {
    generation << SLOT_BITS | u64::from(slot % SLOTS)
}

fn decode(session: u64) -> Option<(u64, Slot)> {
    let slot = (session % u64::from(SLOTS)) as Slot;
    (session != 0).then_some((session >> SLOT_BITS, slot))
}

/// A crossing as a single number, so that it is never seen half changed.
fn pack(CrossedAt { pos, x, y }: CrossedAt) -> u64 {
    let bits = |value: i32| u64::from(value as u32 & 0x7fff_ffff);
    let side = match pos {
        Position::Left => 0,
        Position::Right => 1,
        Position::Top => 2,
        Position::Bottom => 3,
    };
    side << 62 | bits(x) << 31 | bits(y)
}

fn unpack(crossing: u64) -> CrossedAt {
    // the sign is the highest of 31 bits
    let value = |bits: u64| (bits as u32) << 1;
    CrossedAt {
        pos: match crossing >> 62 {
            0 => Position::Left,
            1 => Position::Right,
            2 => Position::Top,
            _ => Position::Bottom,
        },
        x: value(crossing >> 31) as i32 >> 1,
        y: value(crossing) as i32 >> 1,
    }
}

pub(crate) struct Gate {
    cursor: Box<dyn Cursor>,
    /// the active capture session, 0 if there is none
    session: AtomicU64,
    last_generation: AtomicU64,
    lease_deadline: AtomicU64,
    /// session which was released without the consumer asking for it
    released: AtomicU64,
    /// events of this generation and older ones are discarded
    stale: AtomicU64,
    /// newest generation the consumer has received an event of
    delivered: AtomicU64,
    failure: AtomicU8,
    failure_reported: AtomicBool,
    /// slots which may be captured
    open: AtomicU64,
    /// closed slots crossed since the consumer last asked
    crossed: AtomicU64,
    /// where the last crossing was, see [`pack`]
    crossed_at: AtomicU64,
    release_bind: [AtomicU64; KEY_WORDS],
    /// whether to remember when events were captured
    measure: AtomicBool,
    waker: AtomicWaker,
}

impl Gate {
    pub(crate) fn new(cursor: Box<dyn Cursor>) -> Self {
        Self {
            cursor,
            session: Default::default(),
            last_generation: Default::default(),
            lease_deadline: Default::default(),
            released: Default::default(),
            stale: Default::default(),
            delivered: Default::default(),
            failure: Default::default(),
            failure_reported: Default::default(),
            open: Default::default(),
            crossed: Default::default(),
            crossed_at: Default::default(),
            release_bind: Default::default(),
            measure: Default::default(),
            waker: Default::default(),
        }
    }

    /// Called by the consumer to prove that it is still making progress. An
    /// expired lease releases the capture before a new one begins.
    pub(crate) fn renew(&self, now: u64) {
        self.expire(now);
        self.lease_deadline.store(now + LEASE_TTL_MS, SeqCst);
    }

    fn lease_valid(&self, now: u64) -> bool {
        now < self.lease_deadline.load(SeqCst)
    }

    /// release the capture if the lease ran out
    pub(crate) fn expire(&self, now: u64) {
        if !self.lease_valid(now) && self.release() {
            log::warn!("capture lease expired: releasing local input");
        }
    }

    /// Start a capture session. Refused without a valid lease, so that a hung
    /// consumer cannot capture local input in the first place, and for a closed
    /// slot.
    ///
    /// Must only be called from the interception thread.
    pub(crate) fn grab(&self, slot: Slot, now: u64) -> Option<u64> {
        if !self.lease_valid(now)
            || self.failure.load(SeqCst) != 0
            || self.session.load(SeqCst) != 0
            || !self.is_open(slot)
        {
            return None;
        }
        let generation = self.last_generation.fetch_add(1, SeqCst) + 1;
        // hide before publishing the session: whoever releases it shows the
        // cursor again, which must happen after this
        self.cursor.hide();
        self.publish(generation, slot)
    }

    /// `close` clears the flag before it looks for a session, this stores the
    /// session before it looks at the flag. So at least one of the two notices
    /// if a slot is closed while it is being grabbed.
    fn publish(&self, generation: u64, slot: Slot) -> Option<u64> {
        self.session.store(encode(generation, slot), SeqCst);
        if self.is_open(slot) {
            Some(generation)
        } else {
            self.release();
            None
        }
    }

    pub(crate) fn session(&self) -> Option<(u64, Slot)> {
        decode(self.session.load(SeqCst))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn warp_cursor(&self, x: f64, y: f64) {
        self.cursor.warp(x, y);
    }

    /// Release the capture without the consumer having asked for it. The
    /// consumer is told through [`Gate::poll`], which does not depend on free
    /// space in the event queue.
    pub(crate) fn release(&self) -> bool {
        let session = self.session.swap(0, SeqCst);
        let Some((generation, _)) = decode(session) else {
            return false;
        };
        self.stale.fetch_max(generation, SeqCst);
        self.released.store(session, SeqCst);
        self.cursor.show();
        self.waker.wake();
        true
    }

    /// Release on behalf of the consumer. A session the consumer has not heard
    /// of yet is left alone: the request was meant for an older one.
    pub(crate) fn release_by_consumer(&self) {
        let session = self.session.load(SeqCst);
        let delivered = self.delivered.load(SeqCst);
        match decode(session) {
            Some((generation, _)) if generation <= delivered => {
                if self
                    .session
                    .compare_exchange(session, 0, SeqCst, SeqCst)
                    .is_ok()
                {
                    self.stale.fetch_max(generation, SeqCst);
                    self.cursor.show();
                }
            }
            Some(_) => {}
            None => {
                self.stale.fetch_max(delivered, SeqCst);
            }
        }
    }

    pub(crate) fn fail(&self, failure: Failure) {
        let _ = self
            .failure
            .compare_exchange(0, failure as u8, SeqCst, SeqCst);
        self.release();
        self.waker.wake();
    }

    pub(crate) fn is_open(&self, slot: Slot) -> bool {
        self.open.load(SeqCst) & bit(slot) != 0
    }

    pub(crate) fn set_open(&self, slot: Slot, open: bool) {
        if open {
            self.open.fetch_or(bit(slot), SeqCst);
        } else {
            self.open.fetch_and(!bit(slot), SeqCst);
            // even if the consumer has not heard of this session yet
            if matches!(self.session(), Some((_, s)) if s == slot) {
                self.release();
            }
        }
    }

    /// Tell the consumer that the edge of a closed slot was crossed. Repeated crossings
    /// are merged until it takes notice.
    pub(crate) fn report_crossing(&self, slot: Slot) {
        self.crossed.fetch_or(bit(slot), SeqCst);
        self.waker.wake();
    }

    fn take_crossing(&self) -> Option<Slot> {
        let crossed = self.crossed.load(SeqCst);
        let slot = (0..SLOTS).find(|&slot| crossed & bit(slot) != 0)?;
        self.crossed.fetch_and(!bit(slot), SeqCst);
        Some(slot)
    }

    /// Remember where the cursor crosses an edge, before it is grabbed or reported.
    /// While something is captured, nothing else can be crossed.
    pub(crate) fn set_crossed_at(&self, crossing: CrossedAt) {
        self.crossed_at.store(pack(crossing), SeqCst);
    }

    /// where the last crossing was
    pub(crate) fn crossed_at(&self) -> CrossedAt {
        unpack(self.crossed_at.load(SeqCst))
    }

    pub(crate) fn set_release_bind(&self, codes: impl IntoIterator<Item = u32>) {
        let mut bind = Keys::default();
        codes.into_iter().for_each(|c| bind.insert(c));
        for (word, value) in self.release_bind.iter().zip(bind.0) {
            word.store(value, SeqCst);
        }
    }

    /// Remember when events are captured from now on.
    pub(crate) fn measure(&self, measure: bool) {
        self.measure.store(measure, SeqCst);
    }

    /// next item for the consumer
    pub(crate) fn poll(
        &self,
        cx: &mut Context<'_>,
        consumer: &mut Consumer,
    ) -> Poll<Option<Result<(Slot, CaptureEvent), Failure>>> {
        // register first, so that nothing happening below is missed
        self.waker.register(cx.waker());
        if let Some((_, slot)) = decode(self.released.swap(0, SeqCst)) {
            return Poll::Ready(Some(Ok((slot, CaptureEvent::Released))));
        }
        let failure = match self.failure.load(SeqCst) {
            0 => None,
            1 => Some(Failure::TapDisabled),
            _ => Some(Failure::PermissionRevoked),
        };
        if let Some(failure) = failure {
            return match self.failure_reported.swap(true, SeqCst) {
                false => Poll::Ready(Some(Err(failure))),
                true => Poll::Pending,
            };
        }
        if let Some(slot) = self.take_crossing() {
            return Poll::Ready(Some(Ok((slot, CaptureEvent::Crossed))));
        }
        loop {
            match consumer.poll_recv(cx) {
                Poll::Ready(Some(q)) if q.generation <= self.stale.load(SeqCst) => continue,
                Poll::Ready(Some(mut q)) => {
                    consumer.coalesce(&mut q);
                    self.delivered.fetch_max(q.generation, SeqCst);
                    consumer.captured_at = q.captured_at;
                    return Poll::Ready(Some(Ok((q.slot, q.event))));
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Add `next` to the event before it, if nothing gets lost by that. Returns
/// whether that is the case.
fn merge(event: &mut PointerEvent, next: &CaptureEvent) -> bool {
    let CaptureEvent::Input(Event::Pointer(next)) = next else {
        return false;
    };
    match (event, next) {
        (PointerEvent::Motion { dx, dy, .. }, PointerEvent::Motion { dx: x, dy: y, .. }) => {
            *dx += x;
            *dy += y;
            true
        }
        (PointerEvent::Scroll(scroll), PointerEvent::Scroll(next)) => scroll.merge(next),
        _ => false,
    }
}

/// receiving half of the event queue
pub(crate) struct Consumer {
    rx: Receiver<Queued>,
    /// already taken from the queue
    next: Option<Queued>,
    /// when the last event was captured, see [`Gate::measure`]
    pub(crate) captured_at: Option<Instant>,
}

impl Consumer {
    pub(crate) fn new(rx: Receiver<Queued>) -> Self {
        Self {
            rx,
            next: None,
            captured_at: None,
        }
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Queued>> {
        match self.next.take() {
            Some(queued) => Poll::Ready(Some(queued)),
            None => self.rx.poll_recv(cx),
        }
    }

    /// Add all motion or scrolling directly following in the queue. It never waits
    /// for more, so this only happens if the consumer was busy in the meantime.
    fn coalesce(&mut self, queued: &mut Queued) {
        let CaptureEvent::Input(Event::Pointer(event)) = &mut queued.event else {
            return;
        };
        if !matches!(event, PointerEvent::Motion { .. } | PointerEvent::Scroll(_)) {
            return;
        }
        while let Ok(next) = self.rx.try_recv() {
            if next.generation != queued.generation || !merge(event, &next.event) {
                self.next = Some(next);
                break;
            }
        }
    }
}

/// sending half of the event queue, owned by the interception thread
pub(crate) struct Producer {
    tx: Sender<Queued>,
    /// motion which did not fit into the queue: generation, dx, dy
    motion: Option<(u64, f64, f64)>,
}

impl Producer {
    pub(crate) fn new(tx: Sender<Queued>) -> Self {
        Self { tx, motion: None }
    }

    /// Queue an event without ever blocking. If the queue is full, motion is
    /// coalesced and scrolling dropped, except for the beginning and the end of a
    /// gesture. Losing anything else would leave the peer in a wrong state, so
    /// the capture is released instead.
    pub(crate) fn send(
        &mut self,
        gate: &Gate,
        generation: u64,
        slot: Slot,
        mut event: CaptureEvent,
    ) {
        let pending = self.motion.take().filter(|m| m.0 == generation);
        let captured_at = gate.measure.load(SeqCst).then(Instant::now);
        let queue = |event| Queued {
            generation,
            slot,
            event,
            captured_at,
        };

        if let CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. })) = &mut event
        {
            if let Some((_, x, y)) = pending {
                *dx += x;
                *dy += y;
            }
            let (dx, dy) = (*dx, *dy);
            if self.tx.try_send(queue(event)).is_err() {
                self.motion = Some((generation, dx, dy));
            }
            return;
        }

        // keep the order of motion relative to clicks
        if let Some((_, dx, dy)) = pending {
            let motion = PointerEvent::Motion { time: 0, dx, dy };
            let motion = queue(CaptureEvent::Input(Event::Pointer(motion)));
            if self.tx.try_send(motion).is_err() {
                self.motion = pending;
            }
        }

        let droppable = match event {
            CaptureEvent::Input(Event::Pointer(event)) => match event {
                PointerEvent::Axis { .. } | PointerEvent::AxisDiscrete120 { .. } => true,
                PointerEvent::Scroll(scroll) => scroll.phase.continues(),
                _ => false,
            },
            _ => false,
        };
        if self.tx.try_send(queue(event)).is_err() && !droppable && gate.release() {
            log::warn!("event queue full: releasing local input");
        }
    }
}

/// a set of evdev key and button codes
#[derive(Clone, Copy, Debug, Default)]
struct Keys([u64; KEY_WORDS]);

impl Keys {
    fn bit(code: u32) -> Option<(usize, u64)> {
        let word = code as usize / 64;
        (word < KEY_WORDS).then(|| (word, 1 << (code % 64)))
    }

    fn insert(&mut self, code: u32) {
        if let Some((w, b)) = Self::bit(code) {
            self.0[w] |= b;
        }
    }

    fn remove(&mut self, code: u32) -> bool {
        let Some((w, b)) = Self::bit(code) else {
            return false;
        };
        let was_set = self.0[w] & b != 0;
        self.0[w] &= !b;
        was_set
    }

    fn contains(&self, code: u32) -> bool {
        Self::bit(code).is_some_and(|(w, b)| self.0[w] & b != 0)
    }
}

/// Which side saw each held key go down, so that the matching release goes to
/// the same one, even if the capture started or ended in between.
#[derive(Debug, Default)]
pub(crate) struct Held {
    /// keys whose press reached the local system
    local: Keys,
    /// keys whose press was withheld from the local system
    swallowed: Keys,
}

impl Held {
    /// returns whether the press must be withheld from the local system
    pub(crate) fn press(&mut self, code: u32, capturing: bool, repeat: bool) -> bool {
        if capturing {
            if !(repeat && self.local.contains(code)) {
                self.swallowed.insert(code);
            }
            true
        } else if repeat && self.swallowed.contains(code) {
            true
        } else {
            self.swallowed.remove(code);
            self.local.insert(code);
            false
        }
    }

    /// Returns whether the release must be withheld from the local system.
    ///
    /// Modifier changes describe the current state of the keyboard, so outside
    /// of a capture they are always passed on.
    pub(crate) fn release(&mut self, code: u32, capturing: bool, modifier: bool) -> bool {
        let swallowed = self.swallowed.remove(code);
        let local = self.local.remove(code);
        if capturing {
            !local
        } else {
            swallowed && !modifier
        }
    }

    /// whether every key of the release bind is held down
    pub(crate) fn release_bind_held(&self, gate: &Gate) -> bool {
        let mut any = false;
        let all = gate.release_bind.iter().enumerate().all(|(i, word)| {
            let bind = word.load(SeqCst);
            any |= bind != 0;
            (self.local.0[i] | self.swallowed.0[i]) & bind == bind
        });
        any && all
    }
}

/// Which side sees the fingers and the momentum of a scroll gesture. That does not
/// change if the capture starts or ends in between: the rest scrolls neither side
/// then. The two are separate, because the momentum of the previous gesture may end
/// after the next one has begun.
///
/// `None` if there was no beginning. Some devices never send one, so whatever they
/// send is treated like a wheel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gesture {
    fingers: Option<Owner>,
    momentum: Option<Owner>,
    /// where the fingers were lifted, momentum may follow
    lifted: Option<Owner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Local,
    /// the capture of this generation
    Captured(u64),
    /// neither side
    Nobody,
}

/// where a scroll event goes
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Local,
    /// with this phase
    Peer(ScrollPhase),
    Nowhere,
}

impl Gesture {
    /// `capture` is the generation of the current capture, if there is one.
    pub(crate) fn route(&mut self, phase: ScrollPhase, capture: Option<u64>) -> Route {
        use ScrollPhase::*;
        let current = capture.map_or(Owner::Local, Owner::Captured);
        let to_current = |phase| match capture {
            Some(_) => Route::Peer(phase),
            Option::None => Route::Local,
        };
        let part = match phase {
            None => return to_current(None),
            MayBegin | Began => {
                self.fingers = Some(current);
                &mut self.fingers
            }
            Changed | Ended | Cancelled => &mut self.fingers,
            MomentumBegan => {
                // goes on where the fingers were lifted, or nowhere
                let lifted = self.lifted.take();
                self.momentum = lifted.map(|owner| match owner == current {
                    true => owner,
                    false => Owner::Nobody,
                });
                &mut self.momentum
            }
            MomentumChanged | MomentumEnded => &mut self.momentum,
        };
        let Some(owner) = *part else {
            return to_current(None);
        };
        if phase.ends() {
            *part = Option::None;
        }
        if phase == Ended {
            self.lifted = Some(owner);
        }
        if owner == current {
            to_current(phase)
        } else if owner == Owner::Local && phase.ends() {
            // the local system saw the beginning, so it must see the end
            Route::Local
        } else {
            Route::Nowhere
        }
    }

    /// Events were missed and the capture is over: what is left of a gesture which
    /// did not belong to the local side must not scroll it.
    pub(crate) fn interrupted(self) -> Self {
        let nobody = |owner: Option<Owner>| {
            owner
                .filter(|&owner| owner != Owner::Local)
                .map(|_| Owner::Nobody)
        };
        let (fingers, lifted) = (nobody(self.fingers), nobody(self.lifted));
        Self {
            fingers,
            // its beginning may be among what was missed
            momentum: nobody(self.momentum).or(lifted).or(fingers),
            lifted: lifted.or(fingers),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{BTN_LEFT, KeyboardEvent, Scroll};
    use std::{
        sync::{Arc, atomic::AtomicI64},
        task::{Wake, Waker},
    };
    use tokio::sync::mpsc;

    const LEFT: Slot = 0;
    const TOP: Slot = SLOTS - 1;

    #[derive(Clone, Default)]
    struct FakeCursor(Arc<AtomicI64>);

    impl Cursor for FakeCursor {
        fn hide(&self) {
            self.0.fetch_add(1, SeqCst);
        }
        fn show(&self) {
            self.0.fetch_sub(1, SeqCst);
        }
        fn warp(&self, _: f64, _: f64) {}
    }

    impl FakeCursor {
        /// hide calls not yet balanced by a show call
        fn hidden(&self) -> i64 {
            self.0.load(SeqCst)
        }
    }

    #[derive(Default)]
    struct Woken(AtomicBool);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, SeqCst);
        }
    }

    type Item = Poll<Option<Result<(Slot, CaptureEvent), Failure>>>;

    struct Fixture {
        gate: Gate,
        cursor: FakeCursor,
        producer: Producer,
        consumer: Consumer,
        woken: Arc<Woken>,
    }

    impl Fixture {
        fn new(capacity: usize) -> Self {
            let cursor = FakeCursor::default();
            let gate = Gate::new(Box::new(cursor.clone()));
            gate.set_open(LEFT, true);
            let (tx, rx) = mpsc::channel(capacity);
            Self {
                gate,
                cursor,
                producer: Producer::new(tx),
                consumer: Consumer::new(rx),
                woken: Default::default(),
            }
        }

        fn poll(&mut self) -> Item {
            let waker = Waker::from(self.woken.clone());
            self.gate
                .poll(&mut Context::from_waker(&waker), &mut self.consumer)
        }

        fn grab(&mut self, now: u64) -> u64 {
            let generation = self.gate.grab(LEFT, now).expect("grab");
            self.send(generation, CaptureEvent::Begin);
            generation
        }

        fn send(&mut self, generation: u64, event: CaptureEvent) {
            self.producer.send(&self.gate, generation, LEFT, event);
        }
    }

    fn ready(event: CaptureEvent) -> Item {
        Poll::Ready(Some(Ok((LEFT, event))))
    }

    fn key(key: u32, state: u8) -> CaptureEvent {
        CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        }))
    }

    fn motion(dx: f64, dy: f64) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { time: 0, dx, dy }))
    }

    #[test]
    fn nothing_is_captured_before_the_first_renewal() {
        let f = Fixture::new(8);
        assert_eq!(f.gate.grab(LEFT, 0), None);
        assert_eq!(f.cursor.hidden(), 0);
    }

    #[test]
    fn renewed_lease_keeps_the_capture() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.grab(1);
        for now in (100..5_000).step_by(100) {
            f.gate.expire(now);
            f.gate.renew(now);
        }
        assert!(f.gate.session().is_some());
        assert_eq!(f.cursor.hidden(), 1);
    }

    #[test]
    fn stopped_consumer_loses_the_capture_within_the_lease() {
        let mut f = Fixture::new(8);
        f.gate.renew(1_000);
        f.grab(1_001);
        // the consumer never runs again, only the watchdog does
        let released = (1_000..)
            .step_by(WATCHDOG_INTERVAL_MS as usize)
            .find(|&now| {
                f.gate.expire(now);
                f.gate.session().is_none()
            })
            .expect("released");
        assert!(released - 1_000 <= LEASE_TTL_MS + WATCHDOG_INTERVAL_MS);
        assert_eq!(f.cursor.hidden(), 0);
        // and nothing gets captured again
        assert_eq!(f.gate.grab(LEFT, released + 10), None);
    }

    #[test]
    fn late_renewal_does_not_revive_an_expired_capture() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.grab(1);
        f.gate.renew(LEASE_TTL_MS + 1);
        assert_eq!(f.gate.session(), None);
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn full_queue_releases_on_a_lost_key_event() {
        let mut f = Fixture::new(2);
        f.gate.renew(0);
        let generation = f.grab(1);
        f.send(generation, key(30, 1));
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.send(generation, key(31, 1));
        assert!(f.gate.session().is_some());
        // does not fit
        f.send(generation, key(30, 0));
        assert_eq!(f.gate.session(), None);
        assert_eq!(f.cursor.hidden(), 0);
        // the release arrives although the queue is full, and what is still
        // queued of that session is discarded
        assert!(f.woken.0.load(SeqCst));
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn full_queue_coalesces_motion_and_drops_scrolling() {
        let mut f = Fixture::new(1);
        f.gate.renew(0);
        let generation = f.grab(1);
        f.send(generation, motion(1.0, 2.0));
        f.send(generation, motion(3.0, 4.0));
        f.send(
            generation,
            CaptureEvent::Input(Event::Pointer(PointerEvent::AxisDiscrete120 {
                axis: 0,
                value: 120,
            })),
        );
        assert!(f.gate.session().is_some());
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.send(generation, motion(1.0, 1.0));
        assert_eq!(f.poll(), ready(motion(5.0, 7.0)));
    }

    #[test]
    fn queued_motion_is_coalesced_in_order() {
        let mut f = Fixture::new(16);
        f.gate.renew(0);
        let generation = f.grab(1);
        for event in [
            motion(1.5, 0.0),
            motion(2.0, -0.25),
            key(30, 1),
            motion(1.0, 1.0),
            motion(0.5, 1.0),
            key(30, 0),
        ] {
            f.send(generation, event);
        }
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        assert_eq!(f.poll(), ready(motion(3.5, -0.25)));
        assert_eq!(f.poll(), ready(key(30, 1)));
        assert_eq!(f.poll(), ready(motion(1.5, 2.0)));
        assert_eq!(f.poll(), ready(key(30, 0)));
        assert_eq!(f.poll(), Poll::Pending);
    }

    fn scroll(phase: ScrollPhase, dy: f32) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Scroll(Scroll {
            phase,
            dx: 0.,
            dy,
            lines_x: 0.,
            lines_y: dy / 8.,
        })))
    }

    #[test]
    fn queued_scrolling_is_only_coalesced_within_a_phase() {
        use ScrollPhase::*;
        let mut f = Fixture::new(16);
        f.gate.renew(0);
        let generation = f.grab(1);
        for event in [
            scroll(Began, 1.),
            scroll(Changed, 2.),
            scroll(Changed, 3.),
            key(30, 1),
            scroll(Changed, 4.),
            scroll(Ended, 0.),
            scroll(MomentumBegan, 5.),
            scroll(MomentumChanged, 6.),
            scroll(MomentumChanged, 7.),
            scroll(MomentumEnded, 0.),
        ] {
            f.send(generation, event);
        }
        for event in [
            CaptureEvent::Begin,
            scroll(Began, 1.),
            scroll(Changed, 5.),
            key(30, 1),
            scroll(Changed, 4.),
            scroll(Ended, 0.),
            scroll(MomentumBegan, 5.),
            scroll(MomentumChanged, 13.),
            scroll(MomentumEnded, 0.),
        ] {
            assert_eq!(f.poll(), ready(event));
        }
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn full_queue_never_loses_the_end_of_a_gesture() {
        let mut f = Fixture::new(1);
        f.gate.renew(0);
        let generation = f.grab(1);
        f.send(generation, scroll(ScrollPhase::Changed, 1.));
        assert!(f.gate.session().is_some());
        // the peer ends the gesture when it is told about the release
        f.send(generation, scroll(ScrollPhase::Ended, 0.));
        assert_eq!(f.gate.session(), None);
    }

    /// Checks where each phase goes, with or without a capture.
    fn check_routes(gesture: &mut Gesture, events: &[(ScrollPhase, Option<u64>, Route)]) {
        for (i, &(phase, capture, route)) in events.iter().enumerate() {
            assert_eq!(gesture.route(phase, capture), route, "event {i}: {phase:?}");
        }
    }

    const LOCAL: Option<u64> = None;

    #[test]
    fn momentum_does_not_scroll_the_local_side_after_a_capture() {
        use {Route::*, ScrollPhase::*};
        let events = [
            (MayBegin, Some(1), Peer(MayBegin)),
            (Began, Some(1), Peer(Began)),
            (Changed, Some(1), Peer(Changed)),
            (Ended, Some(1), Peer(Ended)),
            (MomentumBegan, Some(1), Peer(MomentumBegan)),
            (MomentumChanged, LOCAL, Nowhere),
            // back on the peer, which has ended the gesture
            (MomentumChanged, Some(2), Nowhere),
            (MomentumEnded, LOCAL, Nowhere),
            // a wheel is not affected
            (None, LOCAL, Local),
            (Began, LOCAL, Local),
            (Changed, LOCAL, Local),
        ];
        check_routes(&mut Gesture::default(), &events);
        // left before the fingers were lifted, or before the momentum began
        let events = [
            (Began, Some(1), Peer(Began)),
            (Changed, LOCAL, Nowhere),
            (Ended, LOCAL, Nowhere),
            (MomentumBegan, LOCAL, Nowhere),
            (MomentumChanged, LOCAL, Nowhere),
            (MomentumEnded, LOCAL, Nowhere),
            (Began, Some(2), Peer(Began)),
            (Ended, Some(2), Peer(Ended)),
            (MomentumBegan, LOCAL, Nowhere),
            (MomentumChanged, LOCAL, Nowhere),
            (MomentumEnded, LOCAL, Nowhere),
        ];
        check_routes(&mut Gesture::default(), &events);
    }

    #[test]
    fn local_gesture_ends_locally_when_a_capture_begins() {
        use {Route::*, ScrollPhase::*};
        let events = [
            (Began, LOCAL, Local),
            (Changed, Some(1), Nowhere),
            (None, Some(1), Peer(None)),
            (Ended, Some(1), Local),
            (MomentumBegan, Some(1), Nowhere),
            (MomentumChanged, LOCAL, Nowhere),
            (MomentumEnded, LOCAL, Nowhere),
            (Began, LOCAL, Local),
            (Ended, LOCAL, Local),
            (MomentumBegan, LOCAL, Local),
            (MomentumChanged, Some(2), Nowhere),
            (MomentumEnded, Some(2), Local),
            (Began, Some(2), Peer(Began)),
        ];
        check_routes(&mut Gesture::default(), &events);
    }

    #[test]
    fn old_momentum_may_end_after_the_next_gesture_began() {
        use {Route::*, ScrollPhase::*};
        let momentum = [
            (Began, LOCAL, Local),
            (Ended, LOCAL, Local),
            (MomentumBegan, LOCAL, Local),
        ];
        for capture in [LOCAL, Some(1)] {
            let route = |phase| match capture {
                Some(_) => Peer(phase),
                Option::None => Local,
            };
            // the end of the local momentum is always local
            let end = (MomentumEnded, capture, Local);
            let next = [Began, Changed, Ended, MomentumBegan, MomentumEnded]
                .map(|phase| (phase, capture, route(phase)));
            for position in 0..=3 {
                let mut events = next.to_vec();
                events.insert(position, end);
                let events = [&momentum[..], &events].concat();
                check_routes(&mut Gesture::default(), &events);
            }
            let touch = [
                (MayBegin, capture, route(MayBegin)),
                end,
                (Cancelled, capture, route(Cancelled)),
            ];
            check_routes(&mut Gesture::default(), &[&momentum[..], &touch].concat());
        }
    }

    #[test]
    fn device_which_never_sends_a_beginning_always_scrolls() {
        use {Route::*, ScrollPhase::*};
        let phases = [Changed, Ended, MomentumChanged, MomentumEnded, Changed];
        let mut gesture = Gesture::default();
        for capture in [LOCAL, Some(1), LOCAL, Some(2), LOCAL] {
            // without the phase, because the peer would wait for a beginning
            let route = capture.map_or(Local, |_| Peer(None));
            check_routes(&mut gesture, &phases.map(|phase| (phase, capture, route)));
            // momentum, but no fingers
            let phases = [MomentumBegan, MomentumChanged, MomentumEnded];
            check_routes(&mut gesture, &phases.map(|phase| (phase, capture, route)));
        }
    }

    #[test]
    fn interrupted_gesture_does_not_scroll_the_local_side() {
        use {Route::*, ScrollPhase::*};
        let captured = [Began, Ended, MomentumBegan];
        // how much was seen before, and what is seen afterwards
        for (before, after) in [
            (1, &[Changed, Ended, MomentumBegan, MomentumChanged][..]),
            (1, &[MomentumChanged, MomentumEnded]),
            (2, &[MomentumBegan, MomentumChanged, MomentumEnded]),
            (2, &[MomentumChanged, MomentumEnded]),
            (3, &[MomentumChanged, MomentumEnded]),
        ] {
            let mut gesture = Gesture::default();
            for &phase in &captured[..before] {
                gesture.route(phase, Some(1));
            }
            let mut gesture = gesture.interrupted();
            for &phase in after {
                assert_eq!(gesture.route(phase, LOCAL), Nowhere, "{before} {phase:?}");
            }
            check_routes(
                &mut gesture,
                &[(Began, LOCAL, Local), (Changed, LOCAL, Local)],
            );
        }
        // a local one simply goes on
        let mut gesture = Gesture::default();
        gesture.route(Began, LOCAL);
        assert_eq!(gesture.interrupted(), Gesture::default());
    }

    #[test]
    fn motion_is_not_coalesced_with_the_next_capture() {
        let mut f = Fixture::new(16);
        f.gate.renew(0);
        let old = f.grab(1);
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.send(old, motion(1.0, 0.0));
        f.send(old, motion(1.0, 0.0));
        f.send(old, key(30, 1));
        // the key is already taken from the queue when the capture ends
        assert_eq!(f.poll(), ready(motion(2.0, 0.0)));
        f.gate.release();
        let new = f.grab(2);
        f.send(new, motion(4.0, 0.0));
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        assert_eq!(f.poll(), ready(motion(4.0, 0.0)));
    }

    #[test]
    fn capture_times_are_only_taken_on_request() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        let generation = f.grab(1);
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        assert_eq!(f.consumer.captured_at, None);
        f.gate.measure(true);
        f.send(generation, key(30, 1));
        assert_eq!(f.poll(), ready(key(30, 1)));
        assert!(f.consumer.captured_at.is_some());
    }

    #[test]
    fn full_queue_releases_on_a_lost_button_event() {
        let mut f = Fixture::new(1);
        f.gate.renew(0);
        let generation = f.grab(1);
        f.send(
            generation,
            CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: 0,
            })),
        );
        assert_eq!(f.gate.session(), None);
    }

    #[test]
    fn events_of_an_old_capture_do_not_reach_the_consumer() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        let old = f.grab(1);
        f.gate.release();
        f.grab(2);
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        // only the new `Begin` is left
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        // a straggler from the old session
        f.send(old, key(30, 1));
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn stale_release_request_does_not_affect_a_new_capture() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.grab(1);
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.gate.release();
        f.grab(2);
        // the consumer still answers to the first session
        f.gate.release_by_consumer();
        assert!(f.gate.session().is_some());
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.gate.release_by_consumer();
        assert_eq!(f.gate.session(), None);
        assert_eq!(f.cursor.hidden(), 0);
        // the consumer asked for this one, so it is not reported back
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn events_queued_before_a_consumer_release_are_discarded() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        let generation = f.grab(1);
        f.send(generation, key(30, 1));
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.gate.release_by_consumer();
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn closed_position_reports_crossings_without_capturing() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.gate.set_open(LEFT, false);
        assert_eq!(f.poll(), Poll::Pending);
        for now in 1..100 {
            assert_eq!(f.gate.grab(LEFT, now), None);
            f.gate.report_crossing(LEFT);
        }
        assert_eq!(f.cursor.hidden(), 0);
        assert!(f.woken.0.load(SeqCst));
        // merged into one
        assert_eq!(f.poll(), ready(CaptureEvent::Crossed));
        assert_eq!(f.poll(), Poll::Pending);
        // and usable again once opened
        f.gate.set_open(LEFT, true);
        f.grab(100);
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
    }

    #[test]
    fn closing_releases_a_capture_the_consumer_has_not_heard_of() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.grab(1);
        f.gate.set_open(LEFT, false);
        assert_eq!(f.gate.session(), None);
        assert_eq!(f.cursor.hidden(), 0);
        // its `Begin` never arrives
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn position_closed_in_the_middle_of_a_grab_is_not_captured() {
        let f = Fixture::new(8);
        // the grab has passed all checks and hidden the cursor ...
        f.gate.cursor.hide();
        // ... when the consumer closes the position and finds no session
        f.gate.set_open(LEFT, false);
        assert_eq!(f.gate.publish(1, LEFT), None);
        assert_eq!(f.gate.session(), None);
        assert_eq!(f.cursor.hidden(), 0);
    }

    #[test]
    fn concurrent_closing_never_leaves_a_capture_behind() {
        let cursor = FakeCursor::default();
        let gate = Arc::new(Gate::new(Box::new(cursor.clone())));
        gate.renew(0);
        for _ in 0..500 {
            gate.set_open(LEFT, true);
            std::thread::scope(|s| {
                s.spawn(|| gate.grab(LEFT, 1));
                s.spawn(|| gate.set_open(LEFT, false));
            });
            assert_eq!(gate.session(), None);
            assert_eq!(cursor.hidden(), 0);
        }
    }

    #[test]
    fn slots_do_not_affect_each_other() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        // the peer behind this one does not respond
        f.gate.set_open(TOP, false);
        assert_eq!(f.gate.grab(TOP, 1), None);
        f.gate.report_crossing(TOP);
        f.grab(1);
        assert_eq!(
            f.poll(),
            Poll::Ready(Some(Ok((TOP, CaptureEvent::Crossed))))
        );
        assert_eq!(f.poll(), ready(CaptureEvent::Begin));
        f.gate.set_open(TOP, false);
        assert!(f.gate.session().is_some());
        f.gate.set_open(LEFT, false);
        assert_eq!(f.gate.session(), None);
    }

    #[test]
    fn crossings_keep_their_place() {
        let gate = Gate::new(Box::new(FakeCursor::default()));
        for pos in [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ] {
            for (x, y) in [(0, 0), (-1, 1), (1512, -982), (-200_000, 200_000)] {
                let crossing = CrossedAt { pos, x, y };
                gate.set_crossed_at(crossing);
                assert_eq!(gate.crossed_at(), crossing);
            }
        }
    }

    #[test]
    fn failure_releases_and_is_reported_after_the_release() {
        let mut f = Fixture::new(8);
        f.gate.renew(0);
        f.grab(1);
        f.gate.fail(Failure::TapDisabled);
        assert_eq!(f.cursor.hidden(), 0);
        assert_eq!(f.gate.grab(LEFT, 2), None);
        assert_eq!(f.poll(), ready(CaptureEvent::Released));
        assert_eq!(f.poll(), Poll::Ready(Some(Err(Failure::TapDisabled))));
        assert_eq!(f.poll(), Poll::Pending);
    }

    #[test]
    fn release_bind_is_detected_without_the_consumer() {
        let f = Fixture::new(8);
        let mut held = Held::default();
        // an empty bind never matches
        assert!(!held.release_bind_held(&f.gate));
        f.gate.set_release_bind([29, 42, 125]);
        // one of the keys was already held before the capture started
        held.press(29, false, false);
        held.press(42, true, false);
        assert!(!held.release_bind_held(&f.gate));
        held.press(125, true, false);
        assert!(held.release_bind_held(&f.gate));
        held.release(42, true, true);
        assert!(!held.release_bind_held(&f.gate));
    }

    #[test]
    fn key_held_across_a_release_leaves_no_orphan() {
        let mut held = Held::default();
        // pressed while capturing: the local system never saw it
        assert!(held.press(30, true, false));
        // capture released, key repeats and is then let go
        assert!(held.press(30, false, true));
        assert!(held.release(30, false, false));
        // the next press is a normal one again
        assert!(!held.press(30, false, false));
        assert!(!held.release(30, false, false));
    }

    #[test]
    fn key_held_into_a_capture_is_not_left_stuck() {
        let mut held = Held::default();
        assert!(!held.press(30, false, false));
        // capture starts, the key repeats towards the peer only
        assert!(held.press(30, true, true));
        // the local system saw it go down, so it must see it go up
        assert!(!held.release(30, true, false));
    }

    #[test]
    fn a_missed_key_up_does_not_swallow_the_next_press() {
        let mut held = Held::default();
        held.press(30, true, false);
        // the release was never intercepted, e.g. during secure input
        assert!(!held.press(30, false, false));
        assert!(!held.release(30, false, false));
    }

    #[test]
    fn modifier_changes_are_never_withheld_outside_a_capture() {
        let mut held = Held::default();
        assert!(held.press(29, true, false));
        assert!(!held.release(29, false, true));
    }
}
