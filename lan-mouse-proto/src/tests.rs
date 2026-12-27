use super::*;

fn encode(event: ProtoEvent) -> Vec<u8> {
    let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
    buf[..len].to_vec()
}

fn decode(bytes: &[u8]) -> Result<ProtoEvent, ProtocolError> {
    let mut buf = [0u8; MAX_EVENT_SIZE];
    buf[..bytes.len()].copy_from_slice(bytes);
    ProtoEvent::try_from(buf)
}

fn pointer(e: PointerEvent) -> ProtoEvent {
    ProtoEvent::Input(InputEvent::Pointer(e))
}

fn keyboard(e: KeyboardEvent) -> ProtoEvent {
    ProtoEvent::Input(InputEvent::Keyboard(e))
}

/// One instance of every event variant, paired with its exact encoding.
/// These bytes are the wire format: if this test needs changing, peers
/// running older versions can no longer understand the new encoding.
fn golden() -> Vec<(ProtoEvent, Vec<u8>)> {
    vec![
        (
            pointer(PointerEvent::Motion {
                time: 1,
                dx: 1.0,
                dy: -2.0,
            }),
            vec![
                0, 0, 0, 0, 1, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0,
            ],
        ),
        (
            pointer(PointerEvent::Button {
                time: 2,
                button: input_event::BTN_LEFT,
                state: 1,
            }),
            vec![1, 0, 0, 0, 2, 0, 0, 0x01, 0x10, 0, 0, 0, 1],
        ),
        (
            pointer(PointerEvent::Axis {
                time: 3,
                axis: 1,
                value: 0.5,
            }),
            vec![2, 0, 0, 0, 3, 1, 0x3f, 0xe0, 0, 0, 0, 0, 0, 0],
        ),
        (
            pointer(PointerEvent::AxisDiscrete120 {
                axis: 0,
                value: -120,
            }),
            vec![3, 0, 0xff, 0xff, 0xff, 0x88],
        ),
        (
            pointer(PointerEvent::Scroll(Scroll {
                phase: ScrollPhase::MomentumBegan,
                dx: 1.0,
                dy: -7.0,
                lines_x: 0.5,
                // the smallest fraction macOS reports
                lines_y: -1.0 / 65536.0,
            })),
            vec![
                12, 6, 0x3f, 0x80, 0, 0, 0xc0, 0xe0, 0, 0, 0x3f, 0, 0, 0, 0xb7, 0x80, 0, 0,
            ],
        ),
        (
            keyboard(KeyboardEvent::Key {
                time: 4,
                key: 30,
                state: 1,
            }),
            vec![4, 0, 0, 0, 4, 0, 0, 0, 30, 1],
        ),
        (
            keyboard(KeyboardEvent::Modifiers {
                depressed: 1,
                latched: 2,
                locked: 3,
                group: 4,
            }),
            vec![5, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4],
        ),
        (ProtoEvent::Ping, vec![6]),
        (ProtoEvent::Pong(true), vec![7, 1]),
        (ProtoEvent::Pong(false), vec![7, 0]),
        (ProtoEvent::Enter(Position::Right), vec![8, 1]),
        (ProtoEvent::Leave(0x0102_0304), vec![9, 1, 2, 3, 4]),
        (ProtoEvent::Ack(7), vec![10, 0, 0, 0, 7]),
        (
            ProtoEvent::Hello {
                commit: *b"deadbeef",
            },
            vec![11, b'd', b'e', b'a', b'd', b'b', b'e', b'e', b'f'],
        ),
        (
            ProtoEvent::EnterAt {
                pos: Position::Bottom,
                x: 0x0102_0304,
                y: -2,
            },
            vec![13, 3, 1, 2, 3, 4, 0xff, 0xff, 0xff, 0xfe],
        ),
        (
            ProtoEvent::LeaveAt {
                session: 0x0506_0708,
                pos: Position::Left,
                x: -1,
                y: 5,
            },
            vec![14, 5, 6, 7, 8, 0, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 5],
        ),
    ]
}

#[test]
fn encoding_matches_wire_format() {
    for (event, bytes) in golden() {
        assert_eq!(encode(event), bytes, "encoding of {event:?}");
    }
}

#[test]
fn decoding_matches_wire_format() {
    for (event, bytes) in golden() {
        assert_eq!(decode(&bytes).unwrap(), event, "decoding of {bytes:?}");
    }
}

#[test]
fn round_trip_edge_values() {
    let events = [
        pointer(PointerEvent::Motion {
            time: u32::MAX,
            dx: f64::MAX,
            dy: f64::MIN,
        }),
        pointer(PointerEvent::Motion {
            time: 0,
            dx: f64::MIN_POSITIVE,
            dy: -0.0,
        }),
        pointer(PointerEvent::Axis {
            time: 0,
            axis: u8::MAX,
            value: f64::MAX,
        }),
        pointer(PointerEvent::AxisDiscrete120 {
            axis: 1,
            value: i32::MIN,
        }),
        pointer(PointerEvent::AxisDiscrete120 {
            axis: 1,
            value: i32::MAX,
        }),
        pointer(PointerEvent::Button {
            time: u32::MAX,
            button: u32::MAX,
            state: u32::MAX,
        }),
        keyboard(KeyboardEvent::Key {
            time: u32::MAX,
            key: u32::MAX,
            state: u8::MAX,
        }),
        keyboard(KeyboardEvent::Modifiers {
            depressed: u32::MAX,
            latched: 0,
            locked: u32::MAX,
            group: 0,
        }),
        ProtoEvent::Enter(Position::Left),
        ProtoEvent::Enter(Position::Top),
        ProtoEvent::Enter(Position::Bottom),
        ProtoEvent::Leave(u32::MAX),
        ProtoEvent::Ack(0),
        ProtoEvent::Hello { commit: [0xff; 8] },
    ];
    for event in events {
        let bytes = encode(event);
        assert!(bytes.len() <= MAX_EVENT_SIZE);
        assert_eq!(decode(&bytes).unwrap(), event);
    }
}

#[test]
fn round_trip_preserves_float_bits() {
    // -0.0 == 0.0 under PartialEq, so compare bit patterns explicitly.
    // NaN payloads are not checked: NaN never compares equal.
    let event = pointer(PointerEvent::Motion {
        time: 0,
        dx: -0.0,
        dy: f64::from_bits(1),
    });
    let ProtoEvent::Input(InputEvent::Pointer(PointerEvent::Motion { dx, dy, .. })) =
        decode(&encode(event)).unwrap()
    else {
        panic!("wrong variant");
    };
    assert_eq!(dx.to_bits(), (-0.0f64).to_bits());
    assert_eq!(dy.to_bits(), 1);
}

#[test]
fn rejects_scrolling_which_is_not_finite() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for i in 0..4 {
            let mut values = [0.; 4];
            values[i] = value;
            let [dx, dy, lines_x, lines_y] = values;
            let scroll = PointerEvent::Scroll(Scroll {
                phase: ScrollPhase::Changed,
                dx,
                dy,
                lines_x,
                lines_y,
            });
            let result = decode(&encode(pointer(scroll)));
            assert!(matches!(result, Err(ProtocolError::NotFinite)), "{i}");
        }
    }
}

#[test]
fn rejects_values_which_are_not_finite() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for event in [
            PointerEvent::Motion {
                time: 0,
                dx: value,
                dy: 0.,
            },
            PointerEvent::Motion {
                time: 0,
                dx: 0.,
                dy: value,
            },
            PointerEvent::Axis {
                time: 0,
                axis: 0,
                value,
            },
        ] {
            let result = decode(&encode(pointer(event)));
            assert!(matches!(result, Err(ProtocolError::NotFinite)), "{event:?}");
        }
    }
}

#[test]
fn scroll_phases_match_wire_format() {
    let phases = [
        ScrollPhase::None,
        ScrollPhase::MayBegin,
        ScrollPhase::Began,
        ScrollPhase::Changed,
        ScrollPhase::Ended,
        ScrollPhase::Cancelled,
        ScrollPhase::MomentumBegan,
        ScrollPhase::MomentumChanged,
        ScrollPhase::MomentumEnded,
    ];
    for (byte, phase) in (0..).zip(phases) {
        let scroll = pointer(PointerEvent::Scroll(Scroll {
            phase,
            ..Default::default()
        }));
        assert_eq!(encode(scroll)[1], byte);
        assert_eq!(decode(&encode(scroll)).unwrap(), scroll);
    }
    assert!(matches!(
        decode(&[12, 9]),
        Err(ProtocolError::InvalidScrollPhase(_))
    ));
}

#[test]
fn rejects_unknown_event_type() {
    assert!(matches!(
        // the first one which is not used
        decode(&[15]),
        Err(ProtocolError::InvalidEventId(_))
    ));
    assert!(matches!(
        decode(&[u8::MAX]),
        Err(ProtocolError::InvalidEventId(_))
    ));
}

#[test]
fn rejects_unknown_position() {
    assert!(matches!(
        decode(&[8, 4]),
        Err(ProtocolError::InvalidPosition(_))
    ));
}
