//! Tests of every combination of this version with older ones, over an actual
//! connection on this machine.
//!
//! The older versions are represented by how they read datagrams, which is what
//! decides about compatibility:
//!
//! |                     | v0.11.0     | v0.12.0, b2ee547               |
//! |---------------------|-------------|--------------------------------|
//! | more than 21 bytes  | disconnects | disconnects                    |
//! | unknown, listening  | disconnects | ignored                        |
//! | unknown, connecting | ignored     | ignored                        |
//! | `Hello`             | unknown     | sent by the listener, answered |

use std::{
    cell::RefCell,
    collections::HashSet,
    future::Future,
    net::SocketAddr,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use input_event::{Event, KeyboardEvent, PointerEvent};
use lan_mouse_ipc::ClientHandle;
use lan_mouse_proto::{Capabilities, MAX_EVENT_SIZE, Message, Position, ProtoEvent};
use local_channel::mpsc::channel;
use tokio::{
    task::{LocalSet, spawn_local},
    time::{interval, timeout},
};
use webrtc_dtls::crypto::Certificate;
use webrtc_util::Conn;

use crate::{
    client::ClientManager,
    config::ConfigClient,
    connect::{LanMouseConnection, connect},
    emulation::{Emulation, EmulationEvent},
    listen::{
        LanMouseListener,
        tests::{accept, authorize, certificate, loopback},
    },
    session::{Outbox, Reply},
};

type ArcConn = Arc<dyn Conn + Send + Sync>;

const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Version {
    V0_11_0,
    /// b2ee547 does the same
    V0_12_0,
}

const VERSIONS: [Version; 2] = [Version::V0_11_0, Version::V0_12_0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Listening,
    Connecting,
}

#[derive(Debug, PartialEq)]
enum Read {
    Event(ProtoEvent),
    Ignored,
    Disconnected,
}

/// how an older version reads one datagram
async fn read(version: Version, role: Role, conn: &ArcConn) -> Read {
    let unknown = match (version, role) {
        (Version::V0_11_0, Role::Listening) => Read::Disconnected,
        _ => Read::Ignored,
    };
    let mut buf = [0u8; MAX_EVENT_SIZE];
    // fails if the datagram is larger
    if conn.recv(&mut buf).await.is_err() {
        return Read::Disconnected;
    }
    match ProtoEvent::try_from(buf) {
        Ok(ProtoEvent::Hello { .. }) if version == Version::V0_11_0 => unknown,
        Ok(event) => Read::Event(event),
        Err(_) => unknown,
    }
}

async fn send(conn: &ArcConn, event: ProtoEvent) {
    let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
    conn.send(&buf[..len]).await.expect("send");
}

/// without capabilities
const OLD_HELLO: ProtoEvent = ProtoEvent::Hello {
    commit: *b"01234567",
};

fn is_hello(read: &Read) -> bool {
    matches!(read, Read::Event(ProtoEvent::Hello { .. }))
}

/// what a capture consists of in the old format
fn capture() -> Vec<ProtoEvent> {
    let key = |state| {
        ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: 30,
            state,
        }))
    };
    let motion = ProtoEvent::Input(Event::Pointer(PointerEvent::Motion {
        time: 0,
        dx: 1.5,
        dy: -0.5,
    }));
    vec![
        ProtoEvent::Enter(Position::Left),
        motion,
        key(1),
        key(0),
        ProtoEvent::Leave(0),
    ]
}

async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let mut interval = interval(Duration::from_millis(5));
    let done = async {
        loop {
            interval.tick().await;
            if condition() {
                break;
            }
        }
    };
    timeout(TIMEOUT, done).await.expect(what);
}

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(LocalSet::new().run_until(test));
}

/// what the daemon uses to connect to other devices
fn connection(
    addr: SocketAddr,
    cert: Certificate,
    server: &Certificate,
) -> (LanMouseConnection, ClientHandle) {
    let clients = ClientManager::default();
    let handle = clients.add_with_config(ConfigClient {
        ips: HashSet::from([addr.ip()]),
        hostname: None,
        port: addr.port(),
        pos: lan_mouse_ipc::Position::Left,
        active: true,
        enter_hook: None,
        leave_hook: None,
        place: None,
        displays: vec![],
        room: None,
    });
    let (rejected_tx, _) = channel();
    let connection = LanMouseConnection::new(cert, clients, authorize(server), rejected_tx);
    assert!(connection.connect(handle));
    (connection, handle)
}

/// what the daemon uses to accept other devices, without emulating anything
fn emulation(listener: LanMouseListener) -> Emulation {
    let backend = Some(input_emulation::Backend::Dummy);
    Emulation::new(
        backend,
        listener,
        Default::default(),
        Arc::new(Mutex::new(None)),
        None,
    )
}

#[test]
fn older_listeners_understand_what_we_send() {
    for version in VERSIONS {
        run(async {
            let (client, server) = (certificate(), certificate());
            let (listener, addr) = loopback().await;
            let (connection, handle) = connection(addr, client.clone(), &server);
            let conn = accept(&listener, server, authorize(&client)).await;
            if version != Version::V0_11_0 {
                send(&conn, OLD_HELLO).await;
            }

            let received = Rc::new(RefCell::new(vec![]));
            let log = received.clone();
            spawn_local(async move {
                loop {
                    match read(version, Role::Listening, &conn).await {
                        Read::Event(ProtoEvent::Ping) => send(&conn, ProtoEvent::Pong(true)).await,
                        Read::Disconnected => {
                            log.borrow_mut().push(Read::Disconnected);
                            break;
                        }
                        read => log.borrow_mut().push(read),
                    }
                }
            });
            eventually("alive", || connection.link(handle).alive).await;
            for event in capture() {
                connection.send(event, handle).await.expect("send");
            }

            let last = Read::Event(ProtoEvent::Leave(0));
            eventually("everything received", || {
                let received = received.borrow();
                received.contains(&last) || received.contains(&Read::Disconnected)
            })
            .await;
            let (hellos, events): (Vec<_>, Vec<_>) =
                received.take().into_iter().partition(is_hello);
            let expected: Vec<_> = capture().into_iter().map(Read::Event).collect();
            assert_eq!(events, expected, "{version:?}");
            // our reply, but only to a version which knows what it is
            assert_eq!(hellos.len(), usize::from(version != Version::V0_11_0));
            assert_eq!(connection.capabilities(handle), Capabilities::NONE);
        });
    }
}

#[test]
fn older_senders_understand_what_we_reply() {
    for version in VERSIONS {
        run(async {
            let (client, server) = (certificate(), certificate());
            let (listener, addr) = loopback().await;
            let listener =
                LanMouseListener::with_listener(listener, server.clone(), authorize(&client));
            let mut emulation = emulation(listener);
            let Ok(connected) = connect(addr, client, authorize(&server)).await else {
                panic!("not connected");
            };
            let conn = connected.conn;

            for event in capture() {
                send(&conn, event).await;
            }
            // more often than `Hello` is repeated
            const PINGS: usize = 10;
            for _ in 0..PINGS {
                send(&conn, ProtoEvent::Ping).await;
            }
            // one for entering and one for leaving
            let acks = [0; 2].map(|serial| Read::Event(ProtoEvent::Ack(serial)));
            let mut replies = vec![];
            while replies.len() < acks.len() + PINGS {
                match timeout(TIMEOUT, read(version, Role::Connecting, &conn))
                    .await
                    .expect("no reply")
                {
                    Read::Ignored => assert_eq!(version, Version::V0_11_0),
                    hello if is_hello(&hello) => send(&conn, OLD_HELLO).await,
                    reply => replies.push(reply),
                }
            }
            let (first, pongs) = replies.split_at(acks.len());
            assert_eq!(first, acks);
            for pong in pongs {
                assert!(matches!(pong, Read::Event(ProtoEvent::Pong(_))), "{pong:?}");
            }

            // the capture was recognized
            let entered = async {
                while !matches!(emulation.event().await, EmulationEvent::Entered { .. }) {}
            };
            timeout(TIMEOUT, entered).await.expect("not entered");
            emulation.terminate().await;
        });
    }
}

#[test]
fn both_ends_of_this_version_use_sessions() {
    run(async {
        let (client, server) = (certificate(), certificate());
        let (listener, addr) = loopback().await;
        let listener =
            LanMouseListener::with_listener(listener, server.clone(), authorize(&client));
        let mut emulation = emulation(listener);
        let (mut connection, handle) = connection(addr, client, &server);
        eventually("negotiated", || {
            connection.capabilities(handle) == Capabilities::LOCAL && connection.link(handle).alive
        })
        .await;

        // the same events as with the older versions
        let now = Instant::now();
        let (mut outbox, enter) = Outbox::enter(1, Position::Left, now, 0);
        let mut frames = vec![enter];
        for event in capture() {
            if let ProtoEvent::Input(event) = event {
                frames.extend(outbox.input(event, now, 0));
            }
        }
        frames.extend(outbox.leave(now, 0));
        for frame in frames {
            let message = Message::Frame(frame);
            connection.send(message, handle).await.expect("send");
        }
        let mut replies = vec![];
        while replies.last() != Some(&Reply::Closed) {
            let (_, message) = timeout(TIMEOUT, connection.recv()).await.expect("no reply");
            let Message::Received {
                session,
                sequence,
                closed,
            } = message
            else {
                panic!("{message:?}");
            };
            replies.push(outbox.handle_reply(session, sequence, closed));
        }
        // entering, pressing and releasing a key, and leaving
        let nothing = Reply::Nothing;
        assert_eq!(replies, [Reply::Entered, nothing, nothing, Reply::Closed]);
        let entered =
            async { while !matches!(emulation.event().await, EmulationEvent::Entered { .. }) {} };
        timeout(TIMEOUT, entered).await.expect("not entered");

        // what it supports says nothing about the next connection
        connection.close(handle);
        assert_eq!(connection.capabilities(handle), Capabilities::NONE);
        emulation.terminate().await;
    });
}
