//! What a datagram contains.
//!
//! [`ProtoEvent`]s are understood by every version. Anything else is only sent
//! to a peer which announced the matching [`Capabilities`] on the same
//! connection:
//!
//! ```text
//!   listen side                                 connect side
//!        | ---- Hello(commit, capabilities) ----> |  may use what both support
//!        | <--- Hello(commit, capabilities) ----- |
//! ```
//!
//! - The capabilities follow the commit. Older versions ignore what comes after
//!   it, and what they send ends there.
//! - v0.11.0 does not know `Hello` at all. Its connect side ignores it, but its
//!   listen side drops the connection. So the listen side always begins, and
//!   the connect side stays silent until then.
//! - The commit says nothing about what a peer supports.
//!
//! With [`Capabilities::SESSIONS`], everything the connect side sends while it
//! captures input is a [`Frame`]. The listen side answers with
//! [`Message::Received`], and [`Message::Held`] is repeated all the time:
//!
//! ```text
//!        | <---- Frame 1: Enter ----------------- |
//!        | ----- Received(1) -------------------> |
//!        | <---- Frame 2: key down --- (lost)     |
//!        | <---- Frame after 2: motion ---------- |  waits for 2
//!        | <---- Frame 2: key down -------------- |  sent again
//!        | ----- Received(2) -------------------> |
//!        | <---- Held(2, keys) ------------------ |
//!        | <---- Frame 3: key up, 4: Leave ------ |
//!        | ----- Received(4, closed) -----------> |
//! ```
//!
//! If the connect side has to end a session without knowing what arrived of it,
//! it sends [`Message::Received`] with `closed` itself, which releases
//! everything:
//!
//! ```text
//!        | <---- Frame 5: key down --- (lost)     |  no reply for too long
//!        | <---- Received(5, closed) ------------ |  5 is ignored from now on
//!        | ----- Received(5, closed) -----------> |
//! ```
//!
//! Once the connect side has sent a [`Frame`], it never goes back to sending
//! `Enter`, `Leave` or input without one on the same connection. The listen side
//! ignores that as a late leftover from before the first session, without a reply
//! or a time limit. So a version which wants to stop using sessions has to
//! connect again, otherwise its user captures input which has no effect.
//!
//! With [`Capabilities::SCROLL`], frames may contain scrolling with the phase of the
//! gesture. Without it, only the older scroll events are sent.
//!
//! [`Capabilities::FINE_WHEEL`] says that this also works without a gesture, for
//! touchpads and wheels on Windows. Others get the same events for these as before.
//!
//! With [`Capabilities::LAYOUT`], the listen side tells about its displays, so that
//! the connect side can show them and knows where the cursor has to appear. The
//! connect side has to say where the cursor comes back, because only its user has
//! put the displays next to each other:
//!
//! ```text
//!        | ----- Displays ----------------------> |  again and again
//!        | <---- WayBack ------------------------ |  just before and with every Held
//!        | <---- Frame 1: EnterAt --------------- |
//!        | ----- LeaveAt -----------------------> |  instead of Leave
//! ```
//!
//! New kinds of events can be added to [`ProtoEvent`] and sent in frames, if
//! there is another capability for them.

use std::{
    fmt::{self, Debug, Formatter},
    ops::{BitAnd, BitOr, Deref},
};

use super::{EventType, MAX_EVENT_SIZE, Position, ProtoEvent, ProtocolError, finite};

/// Size of the buffer for receiving messages. Versions up to v0.12.0 close the
/// connection when they receive more than [`MAX_EVENT_SIZE`] bytes.
pub const MAX_MESSAGE_SIZE: usize = 128;

/// precedes the capabilities, in case something else is added to `Hello` elsewhere
const CAPABILITIES_MARKER: [u8; 2] = *b"LM";

// Types of messages which are not a [`ProtoEvent`]. Far away from the types of
// those, so that more of them can be added.
// 0x80 was used during development, together with the first capability.
const FRAME: u8 = 0x81;
const RECEIVED: u8 = 0x82;
const HELD: u8 = 0x83;
const DISPLAYS: u8 = 0x84;
const WAY_BACK: u8 = 0x85;

/// what a peer understands beyond [`ProtoEvent`]s
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities(u16);

impl Capabilities {
    pub const NONE: Self = Self(0);
    /// [`Message::Frame`], [`Message::Received`] and [`Message::Held`]
    pub const SESSIONS: Self = Self(1 << 1);
    /// [`PointerEvent::Scroll`](input_event::PointerEvent::Scroll) in a [`Frame`]
    pub const SCROLL: Self = Self(1 << 2);
    /// [`Message::Displays`], [`Message::WayBack`], [`ProtoEvent::EnterAt`] and
    /// [`ProtoEvent::LeaveAt`]
    pub const LAYOUT: Self = Self(1 << 3);
    /// [`PointerEvent::Scroll`](input_event::PointerEvent::Scroll) instead of
    /// [`PointerEvent::AxisDiscrete120`](input_event::PointerEvent::AxisDiscrete120)
    /// for a [`Wheel`](input_event::Wheel)
    pub const FINE_WHEEL: Self = Self(1 << 4);
    /// everything this version supports
    pub const ALL: Self =
        Self(Self::SESSIONS.0 | Self::SCROLL.0 | Self::LAYOUT.0 | Self::FINE_WHEEL.0);
    /// What this version supports on this system. Only macOS scrolls by anything finer
    /// than what a [`Wheel`](input_event::Wheel) consists of.
    pub const LOCAL: Self = match cfg!(target_os = "macos") {
        true => Self::ALL,
        false => Self(Self::ALL.0 & !Self::FINE_WHEEL.0),
    };

    pub fn contains(self, other: Self) -> bool {
        self & other == other
    }
}

impl BitAnd for Capabilities {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl BitOr for Capabilities {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Input of a session, which begins with [`ProtoEvent::Enter`] and ends with
/// [`ProtoEvent::Leave`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Increases with every session on a connection. Input of an older one is
    /// too late and has to be ignored.
    pub session: u32,
    /// Counts all frames of the session, so that the latest one is known.
    /// Does not change if a frame is sent again.
    pub number: u32,
    /// Counts the frames with an event, starting at 1. These are sent again until
    /// they are received, and take effect in this order. For a frame without an
    /// event, this is the last one before it.
    pub sequence: u32,
    /// when the frame was sent first, in microseconds of an arbitrary clock
    /// which wraps around
    pub sent: u32,
    /// Total motion since the session began, so that nothing is missing if a
    /// frame without an event gets lost.
    pub x: f64,
    pub y: f64,
    /// happens after the motion
    pub event: Option<ProtoEvent>,
}

/// evdev codes of keys and buttons. `Debug` only tells how many there are, so
/// that a log never contains what was typed.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Codes {
    codes: [u16; Self::MAX],
    len: usize,
}

impl Codes {
    /// more than anybody has fingers
    pub const MAX: usize = 32;

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.codes[..self.len].iter().map(|&code| code.into())
    }

    pub fn contains(&self, code: u32) -> bool {
        self.iter().any(|c| c == code)
    }
}

impl Debug for Codes {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{} held", self.len)
    }
}

/// Anything beyond [`Codes::MAX`] is ignored.
impl FromIterator<u32> for Codes {
    fn from_iter<T: IntoIterator<Item = u32>>(iter: T) -> Self {
        let mut codes = Self::default();
        let iter = iter.into_iter().filter_map(|code| code.try_into().ok());
        for (slot, code) in codes.codes.iter_mut().zip(iter) {
            *slot = code;
            codes.len += 1;
        }
        codes
    }
}

/// more than anybody has displays
pub const MAX_LIST_LEN: usize = 8;

/// a few items which fit into a message
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct List<T> {
    items: [T; MAX_LIST_LEN],
    len: usize,
}

impl<T> Deref for List<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.items[..self.len]
    }
}

/// Anything beyond [`MAX_LIST_LEN`] is ignored.
impl<T: Copy + Default> FromIterator<T> for List<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut list = Self::default();
        for (slot, item) in list.items.iter_mut().zip(iter) {
            *slot = item;
            list.len += 1;
        }
        list
    }
}

/// Bounds of a display. Not validated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

/// A part of one side of the displays. Not validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub pos: Position,
    pub from: i32,
    pub to: i32,
}

impl Default for Stretch {
    fn default() -> Self {
        Self {
            pos: Position::Left,
            from: 0,
            to: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Message {
    /// Understood by every version, except that [`ProtoEvent::Hello`] is
    /// always represented by [`Message::Hello`].
    Event(ProtoEvent),
    /// [`ProtoEvent::Hello`] with the capabilities of the sender
    Hello {
        commit: [u8; 8],
        capabilities: Capabilities,
    },
    /// input
    Frame(Frame),
    /// Reply to a [`Frame`] with an event: all up to this one were received.
    Received {
        session: u32,
        sequence: u32,
        /// The session is over, any further input is ignored. This is also the
        /// reply to everything belonging to such a session. The sender of the
        /// input may send this as well, to end the session at once.
        closed: bool,
    },
    /// Exactly these keys and buttons are held after the given event. Sent
    /// regularly, which also shows that the session is still going on.
    Held {
        session: u32,
        sequence: u32,
        codes: Codes,
    },
    /// The displays of the listen side. Repeated all the time, because it may get
    /// lost, and when they change.
    Displays(List<Display>),
    /// Where the cursor comes back from the listen side in this session: on these
    /// parts of the edges of its displays. Replaces what was said before.
    WayBack {
        session: u32,
        stretches: List<Stretch>,
    },
}

impl From<ProtoEvent> for Message {
    fn from(event: ProtoEvent) -> Self {
        match event {
            ProtoEvent::Hello { commit } => Self::Hello {
                commit,
                capabilities: Capabilities::NONE,
            },
            event => Self::Event(event),
        }
    }
}

/// An encoded message
#[derive(Clone, Copy)]
pub struct Encoded {
    buf: [u8; MAX_MESSAGE_SIZE],
    len: usize,
}

impl Encoded {
    fn new() -> Self {
        Self {
            buf: [0; MAX_MESSAGE_SIZE],
            len: 0,
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn put_event(&mut self, event: ProtoEvent) {
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        self.put(&buf[..len]);
    }
}

impl AsRef<[u8]> for Encoded {
    fn as_ref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// reads the parts of a message
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], ProtocolError> {
        let (bytes, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(ProtocolError::Truncated)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        self.take().map(u8::from_be_bytes)
    }

    fn u16(&mut self) -> Result<u16, ProtocolError> {
        self.take().map(u16::from_be_bytes)
    }

    fn f64(&mut self) -> Result<f64, ProtocolError> {
        finite(self.take().map(f64::from_be_bytes)?)
    }

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        self.take().map(u32::from_be_bytes)
    }

    fn i32(&mut self) -> Result<i32, ProtocolError> {
        self.take().map(i32::from_be_bytes)
    }

    fn list<T: Copy + Default>(
        &mut self,
        item: impl Fn(&mut Self) -> Result<T, ProtocolError>,
    ) -> Result<List<T>, ProtocolError> {
        let len = self.u8()?.into();
        let mut list = List {
            items: Default::default(),
            len,
        };
        for slot in list.items.get_mut(..len).ok_or(ProtocolError::TooMany)? {
            *slot = item(self)?;
        }
        Ok(list)
    }

    /// The rest has to be an event, possibly followed by something unknown.
    fn event(&mut self) -> Result<ProtoEvent, ProtocolError> {
        let mut buf = [0u8; MAX_EVENT_SIZE];
        let len = self.0.len().min(MAX_EVENT_SIZE);
        buf[..len].copy_from_slice(&self.0[..len]);
        let event = ProtoEvent::try_from(buf)?;
        let (_, encoded_len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        self.0 = self.0.get(encoded_len..).ok_or(ProtocolError::Truncated)?;
        Ok(event)
    }
}

impl Message {
    /// `bytes` must be exactly what was received, without the unused rest of a
    /// buffer.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let mut reader = Reader(bytes);
        match bytes.first() {
            None => Err(ProtocolError::Truncated),
            Some(&FRAME) => {
                reader.u8()?;
                Ok(Self::Frame(Frame {
                    session: reader.u32()?,
                    number: reader.u32()?,
                    sequence: reader.u32()?,
                    sent: reader.u32()?,
                    x: reader.f64()?,
                    y: reader.f64()?,
                    event: match reader.0 {
                        [] => None,
                        _ => Some(reader.event()?),
                    },
                }))
            }
            Some(&RECEIVED) => {
                reader.u8()?;
                Ok(Self::Received {
                    session: reader.u32()?,
                    sequence: reader.u32()?,
                    closed: reader.u8()? != 0,
                })
            }
            Some(&HELD) => {
                reader.u8()?;
                let (session, sequence) = (reader.u32()?, reader.u32()?);
                let len = reader.u8()?.into();
                let mut codes = [0; Codes::MAX];
                for slot in codes.get_mut(..len).ok_or(ProtocolError::Truncated)? {
                    *slot = reader.u16()?;
                }
                let codes = Codes { codes, len };
                Ok(Self::Held {
                    session,
                    sequence,
                    codes,
                })
            }
            Some(&DISPLAYS) => {
                reader.u8()?;
                let displays = reader.list(|r| {
                    Ok(Display {
                        x: r.i32()?,
                        y: r.i32()?,
                        width: r.u16()?,
                        height: r.u16()?,
                    })
                })?;
                Ok(Self::Displays(displays))
            }
            Some(&WAY_BACK) => {
                reader.u8()?;
                Ok(Self::WayBack {
                    session: reader.u32()?,
                    stretches: reader.list(|r| {
                        Ok(Stretch {
                            pos: r.u8()?.try_into()?,
                            from: r.i32()?,
                            to: r.i32()?,
                        })
                    })?,
                })
            }
            Some(_) => match reader.event()? {
                ProtoEvent::Hello { commit } => Ok(Self::Hello {
                    commit,
                    capabilities: match reader.take::<2>() {
                        Ok(CAPABILITIES_MARKER) => {
                            Capabilities(reader.take().map(u16::from_be_bytes).unwrap_or(0))
                        }
                        _ => Capabilities::NONE,
                    },
                }),
                event => Ok(Self::Event(event)),
            },
        }
    }

    pub fn encode(self) -> Encoded {
        let mut encoded = Encoded::new();
        match self {
            Self::Event(event) => encoded.put_event(event),
            Self::Hello {
                commit,
                capabilities,
            } => {
                encoded.put_event(ProtoEvent::Hello { commit });
                if capabilities != Capabilities::NONE {
                    encoded.put(&CAPABILITIES_MARKER);
                    encoded.put(&capabilities.0.to_be_bytes());
                }
            }
            Self::Frame(Frame {
                session,
                number,
                sequence,
                sent,
                x,
                y,
                event,
            }) => {
                encoded.put(&[FRAME]);
                for value in [session, number, sequence, sent] {
                    encoded.put(&value.to_be_bytes());
                }
                encoded.put(&x.to_be_bytes());
                encoded.put(&y.to_be_bytes());
                if let Some(event) = event {
                    encoded.put_event(event);
                }
            }
            Self::Received {
                session,
                sequence,
                closed,
            } => {
                encoded.put(&[RECEIVED]);
                encoded.put(&session.to_be_bytes());
                encoded.put(&sequence.to_be_bytes());
                encoded.put(&[closed.into()]);
            }
            Self::Held {
                session,
                sequence,
                codes,
            } => {
                encoded.put(&[HELD]);
                encoded.put(&session.to_be_bytes());
                encoded.put(&sequence.to_be_bytes());
                encoded.put(&[codes.len as u8]);
                for code in &codes.codes[..codes.len] {
                    encoded.put(&code.to_be_bytes());
                }
            }
            Self::Displays(displays) => {
                encoded.put(&[DISPLAYS, displays.len as u8]);
                for display in displays.iter() {
                    encoded.put(&display.x.to_be_bytes());
                    encoded.put(&display.y.to_be_bytes());
                    encoded.put(&display.width.to_be_bytes());
                    encoded.put(&display.height.to_be_bytes());
                }
            }
            Self::WayBack { session, stretches } => {
                encoded.put(&[WAY_BACK]);
                encoded.put(&session.to_be_bytes());
                encoded.put(&[stretches.len as u8]);
                for stretch in stretches.iter() {
                    encoded.put(&[stretch.pos as u8]);
                    encoded.put(&stretch.from.to_be_bytes());
                    encoded.put(&stretch.to.to_be_bytes());
                }
            }
        }
        encoded
    }
}

// the types of events and other messages must not overlap
const _: () = assert!((EventType::LeaveAt as u8) < 0x80);

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{Event, PointerEvent};

    const COMMIT: [u8; 8] = *b"deadbeef";

    fn motion() -> ProtoEvent {
        ProtoEvent::Input(Event::Pointer(PointerEvent::Motion {
            time: 1,
            dx: 1.5,
            dy: -2.25,
        }))
    }

    fn encode(event: ProtoEvent) -> Vec<u8> {
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        buf[..len].to_vec()
    }

    fn hello(capabilities: Capabilities) -> Message {
        Message::Hello {
            commit: COMMIT,
            capabilities,
        }
    }

    fn display() -> Display {
        Display {
            x: -1,
            y: 0x0102,
            width: 1280,
            height: 800,
        }
    }

    fn stretch() -> Stretch {
        Stretch {
            pos: Position::Right,
            from: -2,
            to: 9,
        }
    }

    /// every kind of message together with its encoding
    fn golden() -> Vec<(Message, Vec<u8>)> {
        let old_hello = encode(ProtoEvent::Hello { commit: COMMIT });
        let frame = |event| Frame {
            session: 1,
            number: 2,
            sequence: 3,
            sent: 0x0405_0607,
            x: 1.0,
            y: -2.0,
            event,
        };
        let header = vec![
            0x81, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 4, 5, 6, 7, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0,
            0xc0, 0, 0, 0, 0, 0, 0, 0,
        ];
        vec![
            (motion().into(), encode(motion())),
            (hello(Capabilities::NONE), old_hello.clone()),
            (
                hello(Capabilities::SESSIONS),
                [&old_hello[..], b"LM", &[0, 2]].concat(),
            ),
            (
                hello(Capabilities::ALL),
                [&old_hello[..], b"LM", &[0, 30]].concat(),
            ),
            (Message::Frame(frame(None)), header.clone()),
            (
                Message::Frame(frame(Some(ProtoEvent::Enter(crate::Position::Right)))),
                [&header[..], &[8, 1]].concat(),
            ),
            (
                Message::Received {
                    session: 1,
                    sequence: 0x0203,
                    closed: true,
                },
                vec![0x82, 0, 0, 0, 1, 0, 0, 2, 3, 1],
            ),
            (
                Message::Held {
                    session: 1,
                    sequence: 2,
                    codes: [30, input_event::BTN_LEFT].into_iter().collect(),
                },
                vec![0x83, 0, 0, 0, 1, 0, 0, 0, 2, 2, 0, 30, 1, 0x10],
            ),
            (
                Message::Displays([display()].into_iter().collect()),
                vec![0x84, 1, 0xff, 0xff, 0xff, 0xff, 0, 0, 1, 2, 5, 0, 3, 0x20],
            ),
            (
                Message::WayBack {
                    session: 7,
                    stretches: [stretch()].into_iter().collect(),
                },
                vec![0x85, 0, 0, 0, 7, 1, 1, 0xff, 0xff, 0xff, 0xfe, 0, 0, 0, 9],
            ),
        ]
    }

    #[test]
    fn messages_match_the_wire_format() {
        for (message, bytes) in golden() {
            assert_eq!(message.encode().as_ref(), bytes, "encoding of {message:?}");
            assert_eq!(Message::decode(&bytes).unwrap(), message);
        }
    }

    #[test]
    fn incomplete_messages_are_rejected() {
        for (message, bytes) in golden() {
            for len in 0..bytes.len() {
                let optional = match message {
                    // without the capabilities
                    Message::Hello { .. } => len >= 9,
                    // without the event
                    Message::Frame(_) => len == 33,
                    _ => false,
                };
                if optional {
                    continue;
                }
                assert!(Message::decode(&bytes[..len]).is_err(), "{message:?} {len}");
            }
        }
    }

    /// Linux gets the same wheel events from Windows as before.
    #[test]
    fn only_macos_takes_fine_scrolling_of_wheels() {
        let macos = cfg!(target_os = "macos");
        assert_eq!(
            Capabilities::LOCAL.contains(Capabilities::FINE_WHEEL),
            macos
        );
        let others = Capabilities::LOCAL | Capabilities::FINE_WHEEL;
        assert_eq!(others, Capabilities::ALL);
    }

    #[test]
    fn unknown_messages_and_capabilities() {
        assert!(Message::decode(&[0x7f; 30]).is_err());
        assert!(Message::decode(&[0xff; 30]).is_err());
        // whatever a later version adds
        let mut later = hello(Capabilities(0xffff)).encode();
        later.put(&[1, 2, 3]);
        let Ok(Message::Hello { capabilities, .. }) = Message::decode(later.as_ref()) else {
            panic!("not understood");
        };
        assert_eq!(capabilities & Capabilities::ALL, Capabilities::ALL);
        // something else which was added to `Hello`
        let other = [&[11][..], &COMMIT, &[1, 2, 3, 4]].concat();
        assert_eq!(Message::decode(&other).unwrap(), hello(Capabilities::NONE));
    }

    #[test]
    fn values_which_are_not_finite_are_rejected() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for (x, y, dx) in [(value, 0., 0.), (0., value, 0.), (0., 0., value)] {
                let motion = PointerEvent::Motion {
                    time: 0,
                    dx,
                    dy: 0.,
                };
                let message = Message::Frame(Frame {
                    session: 1,
                    number: 1,
                    sequence: 1,
                    sent: 0,
                    x,
                    y,
                    event: Some(ProtoEvent::Input(Event::Pointer(motion))),
                });
                let result = Message::decode(message.encode().as_ref());
                assert!(
                    matches!(result, Err(ProtocolError::NotFinite)),
                    "{message:?}"
                );
            }
        }
    }

    #[test]
    fn typed_keys_do_not_appear_in_logs() {
        let messages = |code: u32| {
            let event = ProtoEvent::Input(Event::Keyboard(input_event::KeyboardEvent::Key {
                time: 0,
                key: code,
                state: 1,
            }));
            let frame = Message::Frame(Frame {
                session: 1,
                number: 1,
                sequence: 1,
                sent: 0,
                x: 0.,
                y: 0.,
                event: Some(event),
            });
            let held = Message::Held {
                session: 1,
                sequence: 1,
                codes: [code].into_iter().collect(),
            };
            format!("{event} {:?} {frame:?} {held:?}", Message::from(event))
        };
        assert_eq!(messages(30), messages(48));
    }

    #[test]
    fn lists_are_limited() {
        let displays = Message::Displays([display(); 20].into_iter().collect());
        let stretches = [stretch(); 20].into_iter().collect();
        let way_back = Message::WayBack {
            session: 1,
            stretches,
        };
        assert_eq!(stretches.len(), MAX_LIST_LEN);
        // the longest ones fit into a datagram
        for (message, count) in [(displays, 1), (way_back, 5)] {
            let mut bytes = message.encode().as_ref().to_vec();
            assert_eq!(Message::decode(&bytes).unwrap(), message);
            for len in [9, 255] {
                bytes[count] = len;
                bytes.resize(4096, 0);
                let result = Message::decode(&bytes);
                assert!(matches!(result, Err(ProtocolError::TooMany)));
            }
        }
    }

    #[test]
    fn codes_are_limited() {
        let codes: Codes = (1..100).collect();
        assert!(codes.iter().eq(1..=32));
        assert!(codes.contains(32) && !codes.contains(33) && !codes.contains(0));
        let message = Message::Held {
            session: 1,
            sequence: 1,
            codes,
        };
        assert_eq!(Message::decode(message.encode().as_ref()).unwrap(), message);
        // more than that is not valid
        let mut bytes = message.encode().as_ref().to_vec();
        bytes[9] = 33;
        bytes.extend([0, 33]);
        assert!(Message::decode(&bytes).is_err());
    }

    /// v0.12.0 reads into a buffer of this size and ignores the rest of it.
    #[test]
    fn older_versions_understand_hello() {
        let encoded = hello(Capabilities::ALL).encode();
        let mut buf = [0u8; MAX_EVENT_SIZE];
        buf[..encoded.as_ref().len()].copy_from_slice(encoded.as_ref());
        assert_eq!(
            ProtoEvent::try_from(buf).unwrap(),
            ProtoEvent::Hello { commit: COMMIT }
        );
    }
}
