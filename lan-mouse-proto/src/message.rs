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

use std::ops::BitAnd;

use super::{EventType, MAX_EVENT_SIZE, ProtoEvent, ProtocolError};

/// Size of the buffer for receiving messages. Versions up to v0.12.0 close the
/// connection when they receive more than [`MAX_EVENT_SIZE`] bytes.
pub const MAX_MESSAGE_SIZE: usize = 128;

/// precedes the capabilities, in case something else is added to `Hello` elsewhere
const CAPABILITIES_MARKER: [u8; 2] = *b"LM";

// Types of messages which are not a [`ProtoEvent`]. Far away from the types of
// those, so that more of them can be added.
const TIMED: u8 = 0x80;

/// what a peer understands beyond [`ProtoEvent`]s
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities(u16);

impl Capabilities {
    pub const NONE: Self = Self(0);
    /// [`Message::Timed`]
    pub const TIMED: Self = Self(1 << 0);
    /// everything this version supports
    pub const ALL: Self = Self(Self::TIMED.0);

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
    /// an event and when it was sent, in microseconds of an arbitrary clock
    /// which wraps around
    Timed { sent: u32, event: ProtoEvent },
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

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        self.take().map(u32::from_be_bytes)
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
            Some(&TIMED) => {
                reader.take::<1>()?;
                Ok(Self::Timed {
                    sent: reader.u32()?,
                    event: reader.event()?,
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
            Self::Timed { sent, event } => {
                encoded.put(&[TIMED]);
                encoded.put(&sent.to_be_bytes());
                encoded.put_event(event);
            }
        }
        encoded
    }
}

/// first byte of the message types a [`ProtoEvent`] may have
const _: () = assert!((EventType::Hello as u8) < TIMED);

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

    /// every kind of message together with its encoding
    fn golden() -> Vec<(Message, Vec<u8>)> {
        let old_hello = encode(ProtoEvent::Hello { commit: COMMIT });
        vec![
            (motion().into(), encode(motion())),
            (hello(Capabilities::NONE), old_hello.clone()),
            (
                hello(Capabilities::TIMED),
                [&old_hello[..], b"LM", &[0, 1]].concat(),
            ),
            (
                Message::Timed {
                    sent: 0x0102_0304,
                    event: motion(),
                },
                [&[0x80, 1, 2, 3, 4][..], &encode(motion())].concat(),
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
            // without its last part this is the old `Hello`
            let complete = match message {
                Message::Hello { .. } => 9,
                _ => bytes.len(),
            };
            for len in 0..complete {
                assert!(Message::decode(&bytes[..len]).is_err(), "{message:?} {len}");
            }
        }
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
