use crate::arrangement::{self, Side};
use crate::capture::{from_proto_pos, sleep_until, to_proto_pos};
use crate::config::local_commit;
use crate::control::Control;
use crate::latency::{self, Arrivals, Stage};
use crate::listen::{LanMouseListener, ListenEvent, ListenerCreationError};
use crate::pacer::{Pacer, Timing};
use crate::peer_health::{PeerSilence, SilenceAction};
use crate::session::{Delivery, Inbox, LATE, closed};
use futures::StreamExt;
use input_capture::CrossedAt;
use input_emulation::{EmulationHandle, InputEmulation, InputEmulationError, WindowIdentifier};
use input_event::{Event, PointerEvent};
use lan_mouse_ipc::layout::Rect;
use lan_mouse_proto::{
    Capabilities, Codes, DisplayBounds, Frame, List, Message, ProtoEvent, Stretch,
};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::{
    cell::Cell,
    collections::HashMap,
    net::SocketAddr,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{
    select,
    task::{JoinHandle, spawn_local},
    time::MissedTickBehavior,
};
use tokio_util::sync::CancellationToken;

/// how often to look for peers which stopped sending
const SILENCE_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// Emulation taking longer than this for a single event counts as hung.
const EMULATION_TIMEOUT: Duration = Duration::from_millis(300);
/// How often to send `Hello` again to a peer which has not replied to it. v0.11.0
/// never does.
const HELLO_RETRIES: u8 = 5;

/// A connection which is in use is never quiet for this long, unless something got
/// lost: every version sends a ping every 500ms.
const PING_GAP: Duration = Duration::from_millis(700);

/// how often peers are told about our displays, in case it got lost
const DISPLAYS_INTERVAL: Duration = Duration::from_secs(2);

/// Whoever controls this device sends motion all the time while the cursor is pushed
/// against an edge. After this much silence, it was somebody else.
const IDLE: Duration = Duration::from_millis(500);

/// emulation handling events received from a listener
pub(crate) struct Emulation {
    task: JoinHandle<()>,
    request_tx: Sender<EmulationRequest>,
    event_rx: Receiver<EmulationEvent>,
}

pub(crate) enum EmulationEvent {
    Connected {
        addr: SocketAddr,
        fingerprint: String,
    },
    ConnectionAttempt {
        fingerprint: String,
    },
    /// new connection
    Entered {
        /// address of the connection
        addr: SocketAddr,
        /// position of the connection
        pos: lan_mouse_ipc::Position,
        /// certificate fingerprint of the connection
        fingerprint: String,
    },
    /// Where the cursor leads back to a peer which has entered. Until this is known,
    /// and with older versions, it is the whole side.
    WayBack {
        addr: SocketAddr,
        way_back: Vec<Side>,
    },
    /// A peer does not control this device anymore ...
    Left {
        addr: SocketAddr,
    },
    /// ... or it still does, without having entered again.
    Controls {
        addr: SocketAddr,
    },
    /// connection closed
    Disconnected {
        addr: SocketAddr,
    },
    /// the port of the listener has changed
    PortChanged(Result<u16, ListenerCreationError>),
    /// emulation was disabled
    EmulationDisabled,
    /// emulation was enabled
    EmulationEnabled,
    /// The capture should be released. The cursor is `at` this place then.
    ReleaseNotify {
        at: Option<(i32, i32)>,
    },
    /// peer sent us a Hello with its build commit hash. Used to
    /// populate `client_manager.peer_commit` from the listen side
    /// too — without this, peer-version visibility silently fails
    /// whenever the outgoing connection in the *other* direction is
    /// broken (one-way setups, asymmetric NAT, peer's TCP listener
    /// down). The connect-side path stays as the primary source;
    /// this is the defensive fallback.
    PeerHello {
        addr: SocketAddr,
        commit: [u8; 8],
    },
}

enum EmulationRequest {
    Reenable,
    Release(SocketAddr, Option<CrossedAt>),
    SetDisplays(Vec<Rect>),
    ChangePort(u16),
    Terminate,
}

impl Emulation {
    pub(crate) fn new(
        backend: Option<input_emulation::Backend>,
        listener: LanMouseListener,
        control: Control,
        window_id: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
        let emulation_proxy = EmulationProxy::new(backend, window_id, notify_startup);
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let emulation_task = ListenTask {
            listener,
            emulation_proxy,
            request_rx,
            event_tx,
            connections: HashMap::new(),
            peers: HashMap::new(),
            deliveries: vec![],
            control,
            displays: Default::default(),
            displays_sent: None,
        };
        let task = spawn_local(emulation_task.run());
        Self {
            task,
            request_tx,
            event_rx,
        }
    }

    /// The cursor has left our displays there.
    pub(crate) fn send_leave_event(&self, addr: SocketAddr, at: Option<CrossedAt>) {
        self.request_tx
            .send(EmulationRequest::Release(addr, at))
            .expect("channel closed");
    }

    /// What peers are told about our displays, empty if they are not known.
    pub(crate) fn set_displays(&self, displays: Vec<Rect>) {
        self.request_tx
            .send(EmulationRequest::SetDisplays(displays))
            .expect("channel closed");
    }

    pub(crate) fn reenable(&self) {
        self.request_tx
            .send(EmulationRequest::Reenable)
            .expect("channel closed");
    }

    pub(crate) fn request_port_change(&self, port: u16) {
        self.request_tx
            .send(EmulationRequest::ChangePort(port))
            .expect("channel closed")
    }

    pub(crate) async fn event(&mut self) -> EmulationEvent {
        self.event_rx.recv().await.expect("channel closed")
    }

    /// wait for termination
    pub(crate) async fn terminate(&mut self) {
        log::debug!("terminating emulation");
        self.request_tx
            .send(EmulationRequest::Terminate)
            .expect("channel closed");
        if let Err(e) = (&mut self.task).await {
            log::warn!("{e}");
        }
    }
}

/// an accepted connection
struct Connection {
    fingerprint: String,
    arrivals: Arrivals,
    hello_retries: u8,
    /// input of peers which support sessions
    inbox: Inbox,
    /// When a peer without sessions has left. Its input is late for a while.
    ///
    /// Not until it enters again: `Enter` may have overtaken `Leave`, or it was
    /// lost and the peer took the reply to `Leave` for the one to `Enter`. It
    /// captures input in both cases, and would never notice that we ignore it.
    left: Option<Instant>,
    superseded: Superseded,
    capabilities: Capabilities,
    /// The session in which the peer has entered at a place, so it also wants to know
    /// where the cursor leaves.
    placed: Option<u32>,
    /// The last [`Message::WayBack`]. It arrives before the session begins.
    way_back: Option<(u32, List<Stretch>)>,
    last_input: Option<Instant>,
    /// Whether the last thing which was reported is that it controls this device.
    controls: bool,
}

/// Has the peer connected again after this connection?
///
/// Then what arrives here was usually delayed in the network. But a peer which
/// knows several addresses of this device tries all of them at the same time,
/// and does not necessarily use the one we accepted last. It keeps sending pings
/// in that case, while what was delayed arrives at once or with gaps. Only a ping
/// ends this state, so that no input takes effect by being late enough.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Superseded {
    #[default]
    No,
    /// and nothing was heard since
    Silent,
    /// and something was heard since, without a gap from `first` to `last`
    Heard { first: Instant, last: Instant },
}

impl Connection {
    fn new(fingerprint: String) -> Self {
        Self {
            fingerprint,
            arrivals: Default::default(),
            hello_retries: HELLO_RETRIES,
            inbox: Default::default(),
            left: None,
            superseded: Superseded::No,
            capabilities: Capabilities::NONE,
            placed: None,
            way_back: None,
            last_input: None,
            controls: false,
        }
    }

    /// Something was received. Returns whether it is late.
    fn is_late(&mut self, message: &Message, now: Instant) -> bool {
        let is_ping = matches!(message, Message::Event(ProtoEvent::Ping));
        self.superseded = match self.superseded {
            Superseded::No => Superseded::No,
            Superseded::Heard { first, last } if now.saturating_duration_since(last) < PING_GAP => {
                if is_ping && now.saturating_duration_since(first) >= LATE {
                    Superseded::No
                } else {
                    Superseded::Heard { first, last: now }
                }
            }
            // begins again after a gap
            Superseded::Silent | Superseded::Heard { .. } => Superseded::Heard {
                first: now,
                last: now,
            },
        };
        self.superseded != Superseded::No
    }
}

fn hello() -> Message {
    Message::Hello {
        commit: local_commit(),
        capabilities: Capabilities::LOCAL,
    }
}

struct ListenTask {
    listener: LanMouseListener,
    emulation_proxy: EmulationProxy,
    request_rx: Receiver<EmulationRequest>,
    event_tx: Sender<EmulationEvent>,
    connections: HashMap<SocketAddr, Connection>,
    /// peers which were heard of recently
    peers: HashMap<SocketAddr, PeerSilence>,
    deliveries: Vec<Delivery>,
    /// tells the capture whose input takes effect
    control: Control,
    displays: List<DisplayBounds>,
    displays_sent: Option<Instant>,
}

impl ListenTask {
    async fn run(mut self) {
        let mut interval = tokio::time::interval(SILENCE_CHECK_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut rejected_connections = HashMap::new();
        loop {
            select! {
                e = self.listener.next() => {match e {
                    Some(ListenEvent::Msg { message, addr, received }) => {
                        self.handle_message(message, addr, received, Instant::now()).await;
                    }
                    Some(ListenEvent::Accept { addr, fingerprint }) => self.accept(addr, fingerprint).await,
                    Some(ListenEvent::Closed { addr }) => {
                        let connection = self.connections.remove(&addr);
                        if connection.is_some_and(|mut c| c.inbox.close()) {
                            self.left(addr);
                        }
                    }
                    Some(ListenEvent::Rejected { fingerprint }) => {
                        if rejected_connections.insert(fingerprint.clone(), Instant::now())
                            .is_none_or(|i| i.elapsed() >= Duration::from_secs(2)) {
                                self.event_tx.send(EmulationEvent::ConnectionAttempt { fingerprint }).expect("channel closed");
                            }
                    }
                    None => break
                }}
                event = self.emulation_proxy.event() => {
                    self.event_tx.send(event).expect("channel closed");
                }
                request = self.request_rx.recv() => match request.expect("channel closed") {
                    // reenable emulation
                    EmulationRequest::Reenable => self.emulation_proxy.reenable(),
                    // notify the other end that we hit a barrier (should release capture)
                    EmulationRequest::Release(addr, at) => self.release(addr, at, Instant::now()).await,
                    EmulationRequest::SetDisplays(displays) => {
                        self.displays = arrangement::to_proto(&displays);
                        self.send_displays(Instant::now()).await;
                    }
                    EmulationRequest::ChangePort(port) => {
                        self.listener.request_port_change(port);
                        let result = self.listener.port_changed().await;
                        self.event_tx.send(EmulationEvent::PortChanged(result)).expect("channel closed");
                    }
                    EmulationRequest::Terminate => break,
                },
                _ = interval.tick() => {
                    latency::report();
                    let now = Instant::now();
                    if self.displays_sent.is_none_or(|sent| now.saturating_duration_since(sent) >= DISPLAYS_INTERVAL) {
                        self.send_displays(now).await;
                    }
                    let connections = self.connections.iter_mut();
                    let expired: Vec<_> = connections
                        .filter_map(|(&addr, c)| c.inbox.expire(now).then_some(addr))
                        .collect();
                    for addr in expired {
                        log::warn!("releasing keys: {addr} does not send input anymore!");
                        self.left(addr);
                    }
                    self.peers.retain(|&addr, peer| match peer.check(now) {
                        None => true,
                        Some(SilenceAction::ReleaseKeys) => {
                            log::warn!("releasing keys: {addr} not responding!");
                            // created again by the next input event
                            self.emulation_proxy.remove(addr);
                            true
                        }
                        Some(SilenceAction::Disconnect) => {
                            log::warn!("{addr} is gone");
                            self.emulation_proxy.remove(addr);
                            self.event_tx.send(EmulationEvent::Disconnected { addr }).expect("channel closed");
                            false
                        }
                    });
                }
            }
        }
        self.listener.terminate().await;
        self.emulation_proxy.terminate().await;
    }

    /// The peer does not control this device anymore: release everything.
    fn left(&mut self, addr: SocketAddr) {
        self.emulation_proxy.remove(addr);
        self.set_controls(addr, false);
    }

    /// Say whether the peer controls this device, if that is new.
    fn set_controls(&mut self, addr: SocketAddr, controls: bool) {
        let event = match controls {
            true => EmulationEvent::Controls { addr },
            false => EmulationEvent::Left { addr },
        };
        match self.connections.get_mut(&addr) {
            Some(connection) if connection.controls == controls => return,
            Some(connection) => connection.controls = controls,
            // the connection is gone
            None => {}
        }
        self.event_tx.send(event).expect("channel closed");
    }

    /// The cursor has left our displays, so the peer should release its capture.
    async fn release(&mut self, addr: SocketAddr, at: Option<CrossedAt>, now: Instant) {
        // the pointer has arrived, it must not go on from here
        self.emulation_proxy.flush(addr);
        let connection = self.connections.get(&addr);
        let leave = match at.zip(connection.and_then(|c| c.placed)) {
            Some((CrossedAt { pos, x, y }, session)) => {
                let pos = to_proto_pos(pos);
                ProtoEvent::LeaveAt { session, pos, x, y }
            }
            None => ProtoEvent::Leave(0),
        };
        self.listener.reply(addr, leave).await;
        let idle = connection
            .and_then(|c| c.last_input)
            .is_none_or(|last| now.saturating_duration_since(last) >= IDLE);
        if idle {
            // Somebody else moves the cursor. The peer may not even know that it is
            // still here, and must not be in the way of others.
            self.set_controls(addr, false);
        }
    }

    async fn send_displays(&mut self, now: Instant) {
        self.displays_sent = Some(now);
        for (&addr, connection) in &self.connections {
            if connection.capabilities.contains(Capabilities::LAYOUT) {
                self.listener
                    .reply(addr, Message::Displays(self.displays))
                    .await;
            }
        }
    }

    async fn accept(&mut self, addr: SocketAddr, fingerprint: String) {
        // The peer has reconnected, so nothing it held before is held anymore.
        let mut superseded = vec![];
        for (&old, connection) in &mut self.connections {
            if connection.fingerprint == fingerprint {
                connection.inbox.close();
                connection.superseded = Superseded::Silent;
                superseded.push(old);
            }
        }
        for old in superseded {
            self.left(old);
        }
        self.connections
            .insert(addr, Connection::new(fingerprint.clone()));
        // Initiate the version handshake from the listen side: v0.11.0
        // connect-side receive_loop silently skips unknown EventType::Hello,
        // whereas v0.11.0 listeners would drop the connection (#559).
        self.listener.reply(addr, hello()).await;
        self.event_tx
            .send(EmulationEvent::Connected { addr, fingerprint })
            .expect("channel closed");
    }

    async fn handle_message(
        &mut self,
        message: Message,
        addr: SocketAddr,
        received: Option<Instant>,
        now: Instant,
    ) {
        log::trace!("{message:?} <-<-<-<-<- {addr}");
        self.peers
            .entry(addr)
            .and_modify(|silence| silence.heard(now))
            .or_insert_with(|| PeerSilence::new(now));
        let Some(connection) = self.connections.get_mut(&addr) else {
            return;
        };
        let late = connection.is_late(&message, now);
        match message {
            // A peer which still uses this connection has to release its capture.
            Message::Frame(Frame {
                session, sequence, ..
            })
            | Message::Held {
                session, sequence, ..
            } if late => self.listener.reply(addr, closed(session, sequence)).await,
            Message::Frame(frame) => {
                connection.last_input = Some(now);
                connection.arrivals.record(frame.sent, received);
                let mut deliveries = std::mem::take(&mut self.deliveries);
                let reply = connection.inbox.receive(frame, now, &mut deliveries);
                if let Some(reply) = reply {
                    self.listener.reply(addr, reply).await;
                }
                for Delivery { event, sent } in deliveries.drain(..) {
                    let timing = Timing {
                        sent: Some(sent),
                        received,
                    };
                    self.handle_event(event, addr, timing).await;
                }
                // keep the allocation
                self.deliveries = deliveries;
            }
            Message::Held {
                session,
                sequence,
                codes,
            } => {
                let (reply, reconcile) = connection.inbox.held(session, sequence, now);
                if reconcile {
                    self.emulation_proxy.reconcile(addr, codes);
                }
                if let Some(reply) = reply {
                    self.listener.reply(addr, reply).await;
                }
            }
            // Peer's version handshake reply (or proactive Hello from an older
            // main build). We already sent our own Hello on Accept, so record
            // the peer's commit without echoing again.
            Message::Hello {
                commit,
                capabilities,
            } => {
                connection.hello_retries = 0;
                connection.capabilities = capabilities & Capabilities::ALL;
                if connection.capabilities.contains(Capabilities::LAYOUT) {
                    self.listener
                        .reply(addr, Message::Displays(self.displays))
                        .await;
                }
                self.event_tx
                    .send(EmulationEvent::PeerHello { addr, commit })
                    .expect("channel closed");
            }
            Message::Event(ProtoEvent::Ping) => {
                if connection.hello_retries > 0 {
                    connection.hello_retries -= 1;
                    self.listener.reply(addr, hello()).await;
                }
                // This also keeps older versions from capturing input for a
                // connection on which we ignore it.
                let responsive = !late && self.emulation_proxy.responsive();
                self.listener
                    .reply(addr, ProtoEvent::Pong(responsive))
                    .await;
            }
            // A peer which has begun to use sessions never stops to do so. This
            // was sent before, and must not affect the session.
            Message::Event(_) if late || connection.inbox.used() => {}
            // without sessions
            Message::Event(event) => {
                match event {
                    ProtoEvent::Enter(_) => {
                        connection.left = None;
                        self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                    }
                    ProtoEvent::Leave(_) => {
                        connection.left = Some(now);
                        self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                    }
                    _ if connection
                        .left
                        .is_some_and(|left| now.saturating_duration_since(left) < LATE) =>
                    {
                        return;
                    }
                    _ => {}
                }
                connection.last_input = Some(now);
                let timing = Timing {
                    sent: None,
                    received,
                };
                self.handle_event(event, addr, timing).await;
            }
            // the peer has abandoned a session
            Message::Received {
                session,
                sequence,
                closed: true,
            } => {
                let (reply, ended) = connection.inbox.abandoned(session, sequence);
                if ended {
                    self.left(addr);
                }
                self.listener.reply(addr, reply).await;
            }
            Message::WayBack { session, stretches } => {
                let known = connection.way_back;
                // it may have been delayed
                if late || known.is_some_and(|(last, _)| session < last) {
                    return;
                }
                connection.way_back = Some((session, stretches));
                if connection.placed.is_some() && known != connection.way_back {
                    self.tell_way_back(addr);
                }
            }
            // only the listen side sends its displays
            Message::Received { .. } | Message::Displays(_) => {}
        }
    }

    /// where the cursor leads back to this peer
    fn tell_way_back(&self, addr: SocketAddr) {
        let connection = self.connections.get(&addr);
        let Some((_, stretches)) = connection.and_then(|c| c.way_back) else {
            return;
        };
        let way_back = stretches
            .iter()
            .map(|s| (from_proto_pos(s.pos), s.from, s.to))
            .collect();
        self.event_tx
            .send(EmulationEvent::WayBack { addr, way_back })
            .expect("channel closed");
    }

    /// An event which takes effect now.
    async fn handle_event(&mut self, event: ProtoEvent, addr: SocketAddr, timing: Timing) {
        if !matches!(event, ProtoEvent::Leave(_)) {
            // before any of it can come back through the capture
            if let Some(connection) = self.connections.get(&addr) {
                self.control.taken(&connection.fingerprint, Instant::now());
            }
        }
        match event {
            ProtoEvent::Enter(pos) | ProtoEvent::EnterAt { pos, .. } => {
                let Some(connection) = self.connections.get_mut(&addr) else {
                    return;
                };
                connection.controls = true;
                let at = match event {
                    ProtoEvent::EnterAt { x, y, .. } => Some((x, y)),
                    _ => None,
                };
                connection.placed = at.map(|_| connection.inbox.session());
                log::info!("releasing capture: {addr} entered this device");
                self.emulation_proxy.flush(addr);
                if let Some((x, y)) = at {
                    self.emulation_proxy.place(x, y);
                }
                self.event_tx
                    .send(EmulationEvent::ReleaseNotify { at })
                    .expect("channel closed");
                self.event_tx
                    .send(EmulationEvent::Entered {
                        addr,
                        pos: from_proto_pos(pos),
                        fingerprint: connection.fingerprint.clone(),
                    })
                    .expect("channel closed");
                if connection.placed.is_some() {
                    self.tell_way_back(addr);
                }
            }
            ProtoEvent::Leave(_) => self.left(addr),
            ProtoEvent::Input(event) => {
                // it always needs a way back while its input takes effect
                self.set_controls(addr, true);
                self.emulation_proxy.consume(event, addr, timing)
            }
            _ => {}
        }
    }
}

/// proxy handling the actual input emulation,
/// discarding events when it is disabled
pub(crate) struct EmulationProxy {
    emulation_active: Rc<Cell<bool>>,
    /// since when the current event is being emulated
    busy_since: Rc<Cell<Option<Instant>>>,
    exit_requested: Rc<Cell<bool>>,
    request_tx: Sender<ProxyRequest>,
    event_rx: Receiver<EmulationEvent>,
    task: JoinHandle<()>,
}

enum ProxyRequest {
    Input(Event, SocketAddr, Timing),
    /// Release everything the peer does not hold.
    Reconcile(SocketAddr, Codes),
    /// The peer enters or is about to leave: do not hold back its motion.
    Flush(SocketAddr),
    /// Put the cursor there.
    Place(i32, i32),
    Remove(SocketAddr),
    Terminate,
    Reenable,
}

impl EmulationProxy {
    fn new(
        backend: Option<input_emulation::Backend>,
        window_id: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let emulation_active = Rc::new(Cell::new(false));
        let exit_requested = Rc::new(Cell::new(false));
        let busy_since = Rc::new(Cell::new(None));
        let emulation_task = EmulationTask {
            backend,
            busy_since: busy_since.clone(),
            exit_requested: exit_requested.clone(),
            request_rx,
            event_tx,
            handles: Default::default(),
            next_id: 0,
            window_id,
            notify_startup,
        };
        let task = spawn_local(emulation_task.run());
        Self {
            emulation_active,
            busy_since,
            exit_requested,
            request_tx,
            task,
            event_rx,
        }
    }

    /// whether events sent to us are currently being emulated
    fn responsive(&self) -> bool {
        self.emulation_active.get()
            && self
                .busy_since
                .get()
                .is_none_or(|since| since.elapsed() < EMULATION_TIMEOUT)
    }

    async fn event(&mut self) -> EmulationEvent {
        let event = self.event_rx.recv().await.expect("channel closed");
        if let EmulationEvent::EmulationEnabled = event {
            self.emulation_active.replace(true);
        }
        if let EmulationEvent::EmulationDisabled = event {
            self.emulation_active.replace(false);
        }
        event
    }

    fn consume(&self, event: Event, addr: SocketAddr, timing: Timing) {
        // ignore events if emulation is currently disabled
        if self.emulation_active.get() {
            self.request_tx
                .send(ProxyRequest::Input(event, addr, timing))
                .expect("channel closed");
        }
    }

    fn reconcile(&self, addr: SocketAddr, held: Codes) {
        self.request_tx
            .send(ProxyRequest::Reconcile(addr, held))
            .expect("channel closed");
    }

    fn flush(&self, addr: SocketAddr) {
        self.request_tx
            .send(ProxyRequest::Flush(addr))
            .expect("channel closed");
    }

    fn place(&self, x: i32, y: i32) {
        self.request_tx
            .send(ProxyRequest::Place(x, y))
            .expect("channel closed");
    }

    fn remove(&self, addr: SocketAddr) {
        self.request_tx
            .send(ProxyRequest::Remove(addr))
            .expect("channel closed");
    }

    fn reenable(&self) {
        self.request_tx
            .send(ProxyRequest::Reenable)
            .expect("channel closed");
    }

    async fn terminate(&mut self) {
        self.exit_requested.replace(true);
        self.request_tx
            .send(ProxyRequest::Terminate)
            .expect("channel closed");
        let _ = (&mut self.task).await;
    }
}

struct EmulationTask {
    backend: Option<input_emulation::Backend>,
    busy_since: Rc<Cell<Option<Instant>>>,
    exit_requested: Rc<Cell<bool>>,
    request_rx: Receiver<ProxyRequest>,
    event_tx: Sender<EmulationEvent>,
    handles: HashMap<SocketAddr, EmulationHandle>,
    next_id: EmulationHandle,
    window_id: Arc<Mutex<Option<input_emulation::WindowIdentifier>>>,
    notify_startup: Option<CancellationToken>,
}

impl EmulationTask {
    async fn run(mut self) {
        if let Some(startup) = self.notify_startup.clone() {
            tokio::select! {
                _ = startup.cancelled() => {}
                // emulation is not active yet -> other requests are ignored
                _ = wait_for_termination(&mut self.request_rx) => return,
            }
        }
        loop {
            if let Err(e) = self.do_emulation().await {
                log::warn!("input emulation exited: {e}");
            }
            if self.exit_requested.get() {
                break;
            }
            // wait for reenable request
            loop {
                match self.request_rx.recv().await.expect("channel closed") {
                    ProxyRequest::Reenable => break,
                    ProxyRequest::Terminate => return,
                    // emulation inactive => ignore
                    ProxyRequest::Input(..)
                    | ProxyRequest::Reconcile(..)
                    | ProxyRequest::Flush(..)
                    | ProxyRequest::Place(..)
                    | ProxyRequest::Remove(..) => {}
                }
            }
        }
    }

    async fn do_emulation(&mut self) -> Result<(), InputEmulationError> {
        log::info!("creating input emulation ...");
        let mut emulation = tokio::select! {
            r = InputEmulation::new(self.backend, self.window_id.clone()) => r?,
            // allow termination event while requesting input emulation
            _ = wait_for_termination(&mut self.request_rx) => return Ok(()),
        };

        // used to send enabled and disabled events
        let _emulation_guard = DropGuard::new(
            self.event_tx.clone(),
            EmulationEvent::EmulationEnabled,
            EmulationEvent::EmulationDisabled,
        );

        // create active handles
        if let Err(e) = self.create_clients(&mut emulation).await {
            emulation.terminate().await;
            return Err(e);
        }

        let res = self.do_emulation_session(&mut emulation).await;
        // FIXME replace with async drop when stabilized
        emulation.terminate().await;
        res
    }

    async fn create_clients(
        &mut self,
        emulation: &mut InputEmulation,
    ) -> Result<(), InputEmulationError> {
        for handle in self.handles.values() {
            tokio::select! {
                _ = emulation.create(*handle) => {},
                _ = wait_for_termination(&mut self.request_rx) => return Ok(()),
            }
        }
        Ok(())
    }

    async fn do_emulation_session(
        &mut self,
        emulation: &mut InputEmulation,
    ) -> Result<(), InputEmulationError> {
        // Only one peer is paced at a time, usually there is no other. This is
        // dropped with the session, so nothing is played after the end of it.
        let mut paced: Option<(EmulationHandle, Pacer)> = None;
        let mut events = vec![];
        loop {
            let due = paced.as_ref().and_then(|(_, pacer)| pacer.due());
            tokio::select! {
                _ = sleep_until(due) => {
                    if let Some((handle, pacer)) = &mut paced {
                        pacer.play(Instant::now(), &mut events);
                        self.emulate(emulation, &mut events, *handle, pacer).await?;
                    }
                }
                e = self.request_rx.recv() => match e.expect("channel closed") {
                    ProxyRequest::Input(event, addr, timing) => {
                        let handle = match self.handles.get(&addr) {
                            Some(&handle) => handle,
                            None => {
                                let handle = self.next_id;
                                self.next_id += 1;
                                emulation.create(handle).await;
                                self.handles.insert(addr, handle);
                                handle
                            }
                        };
                        if let Some((previous, pacer)) = paced.as_mut().filter(|p| p.0 != handle) {
                            pacer.flush(Instant::now(), &mut events);
                            self.emulate(emulation, &mut events, *previous, pacer).await?;
                            paced = None;
                        }
                        let (_, pacer) = paced.get_or_insert_with(|| (handle, Pacer::default()));
                        pacer.push(event, timing, Instant::now(), &mut events);
                        if !matches!(event, Event::Pointer(PointerEvent::Motion { .. })) {
                            latency::record(Stage::ReceiveToEmulate, timing.received);
                        }
                        self.emulate(emulation, &mut events, handle, pacer).await?;
                    },
                    ProxyRequest::Reconcile(addr, held) => {
                        if let Some(&handle) = self.handles.get(&addr) {
                            emulation.release_except(handle, |code| held.contains(code)).await?;
                        }
                    }
                    request @ (ProxyRequest::Flush(addr) | ProxyRequest::Remove(addr)) => {
                        emulation.resync();
                        let Some(&handle) = self.handles.get(&addr) else {
                            continue;
                        };
                        if let Some((_, pacer)) = paced.as_mut().filter(|p| p.0 == handle) {
                            pacer.flush(Instant::now(), &mut events);
                            self.emulate(emulation, &mut events, handle, pacer).await?;
                        }
                        if matches!(request, ProxyRequest::Remove(_)) {
                            self.handles.remove(&addr);
                            emulation.destroy(handle).await;
                        }
                    }
                    ProxyRequest::Place(x, y) => emulation.place(x, y),
                    ProxyRequest::Terminate => break Ok(()),
                    ProxyRequest::Reenable => continue,
                },
            }
        }
    }

    /// Emulate `events`, which came from `pacer`.
    async fn emulate(
        &self,
        emulation: &mut InputEmulation,
        events: &mut Vec<Event>,
        handle: EmulationHandle,
        pacer: &mut Pacer,
    ) -> Result<(), InputEmulationError> {
        while let Some(received) = pacer.completed() {
            latency::record(Stage::ReceiveToEmulate, Some(received));
        }
        for event in events.drain(..) {
            self.busy_since.set(Some(Instant::now()));
            let start = latency::start();
            let result = emulation.consume(event, handle).await;
            latency::record(Stage::Emulate, start);
            self.busy_since.set(None);
            result?;
        }
        Ok(())
    }
}

async fn wait_for_termination(rx: &mut Receiver<ProxyRequest>) {
    loop {
        match rx.recv().await.expect("channel closed") {
            ProxyRequest::Terminate => return,
            ProxyRequest::Input(..) | ProxyRequest::Reconcile(..) | ProxyRequest::Flush(_) => {
                continue;
            }
            ProxyRequest::Remove(_) | ProxyRequest::Place(..) => continue,
            ProxyRequest::Reenable => continue,
        }
    }
}

struct DropGuard<T> {
    tx: Sender<T>,
    on_drop: Option<T>,
}

impl<T> DropGuard<T> {
    fn new(tx: Sender<T>, on_new: T, on_drop: T) -> Self {
        tx.send(on_new).expect("channel closed");
        let on_drop = Some(on_drop);
        Self { tx, on_drop }
    }
}

impl<T> Drop for DropGuard<T> {
    fn drop(&mut self) {
        self.tx
            .send(self.on_drop.take().expect("item"))
            .expect("channel closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{listen::tests::received, session::Outbox};
    use futures::FutureExt;
    use input_event::KeyboardEvent;
    use std::future::Future;
    use tokio::task::LocalSet;
    use webrtc_util::{Conn, conn::conn_pipe::pipe};

    use lan_mouse_proto::Position;

    const MS: Duration = Duration::from_millis(1);
    const ENTER: Message = Message::Event(ProtoEvent::Enter(Position::Left));
    const LEAVE: Message = Message::Event(ProtoEvent::Leave(0));
    const PING: Message = Message::Event(ProtoEvent::Ping);
    const ACK: Message = Message::Event(ProtoEvent::Ack(0));

    type ArcConn = Arc<dyn Conn + Send + Sync>;

    fn key(state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: 30,
            state,
        })
    }

    fn input(state: u8) -> Message {
        Message::Event(ProtoEvent::Input(key(state)))
    }

    fn pong(alive: bool) -> Message {
        Message::Event(ProtoEvent::Pong(alive))
    }

    /// what the emulation is asked to do
    #[derive(Debug, PartialEq)]
    enum Request {
        Input(Event),
        Remove,
    }

    /// The real task, without a network and with nothing behind the proxy.
    struct Test {
        task: ListenTask,
        requests: Receiver<ProxyRequest>,
        events: Receiver<EmulationEvent>,
        start: Instant,
        /// two connections of the same peer
        addrs: [SocketAddr; 2],
        peers: [ArcConn; 2],
        _request_tx: Sender<EmulationRequest>,
        _proxy_event_tx: Sender<EmulationEvent>,
    }

    impl Test {
        /// The first connection is accepted.
        async fn new() -> Self {
            let addrs = [1, 2].map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
            let mut conns = vec![];
            let peers = addrs.map(|addr| {
                let (conn, peer) = pipe();
                conns.push((addr, Arc::new(conn) as ArcConn));
                Arc::new(peer) as ArcConn
            });
            let (request_tx, requests) = channel();
            let (_proxy_event_tx, event_rx) = channel();
            let (event_tx, events) = channel();
            let (_request_tx, request_rx) = channel();
            let mut test = Self {
                task: ListenTask {
                    listener: LanMouseListener::without_network(conns),
                    emulation_proxy: EmulationProxy {
                        emulation_active: Rc::new(Cell::new(true)),
                        busy_since: Default::default(),
                        exit_requested: Default::default(),
                        request_tx,
                        event_rx,
                        task: spawn_local(async {}),
                    },
                    request_rx,
                    event_tx,
                    connections: HashMap::new(),
                    peers: HashMap::new(),
                    deliveries: vec![],
                    control: Default::default(),
                    displays: Default::default(),
                    displays_sent: None,
                },
                requests,
                events,
                start: Instant::now(),
                addrs,
                peers,
                _request_tx,
                _proxy_event_tx,
            };
            test.accept(0).await;
            // it has answered `Hello`, so that is not repeated
            let hello = Message::Hello {
                commit: *b"01234567",
                capabilities: Capabilities::NONE,
            };
            assert_eq!(test.send(0, 0, hello).await, []);
            test
        }

        async fn accept(&mut self, connection: usize) {
            let addr = self.addrs[connection];
            self.task.accept(addr, "fingerprint".to_owned()).await;
            assert_eq!(received(&self.peers[connection]), [hello()]);
        }

        /// Returns the replies.
        async fn send(&mut self, ms: u32, connection: usize, message: Message) -> Vec<Message> {
            let addr = self.addrs[connection];
            let now = self.start + MS * ms;
            self.task.handle_message(message, addr, None, now).await;
            received(&self.peers[connection])
        }

        /// what the emulation was asked to do since the last time
        fn requests(&mut self) -> Vec<Request> {
            let mut requests = vec![];
            while let Some(Some(request)) = self.requests.recv().now_or_never() {
                match request {
                    ProxyRequest::Input(event, ..) => requests.push(Request::Input(event)),
                    ProxyRequest::Remove(_) => requests.push(Request::Remove),
                    _ => {}
                }
            }
            requests
        }

        /// whether a peer has entered since the last time
        fn entered(&mut self) -> bool {
            let mut entered = false;
            while let Some(Some(event)) = self.events.recv().now_or_never() {
                entered |= matches!(event, EmulationEvent::Entered { .. });
            }
            entered
        }
    }

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(LocalSet::new().run_until(test));
    }

    /// The sender captures input after each of these, because it has received an
    /// `Ack` after sending `Enter`.
    #[test]
    fn input_of_older_versions_is_not_ignored_for_long() {
        run(async {
            for messages in [
                // the second `Enter` has overtaken `Leave`
                vec![ENTER, input(1), input(0), ENTER, LEAVE],
                // the second `Enter` was lost, and the reply to `Leave` was late
                vec![ENTER, input(1), input(0), LEAVE],
            ] {
                let mut test = Test::new().await;
                for message in messages {
                    let replies = test.send(0, 0, message).await;
                    let acked = matches!(message, ENTER | LEAVE);
                    assert_eq!(replies, if acked { vec![ACK] } else { vec![] });
                }
                test.requests();
                // this could still be from before `Leave`
                test.send(299, 0, input(1)).await;
                assert_eq!(test.requests(), []);
                test.send(300, 0, input(1)).await;
                assert_eq!(test.requests(), [Request::Input(key(1))]);
            }
        });
    }

    #[test]
    fn older_versions_can_enter_again_at_once() {
        run(async {
            let mut test = Test::new().await;
            for message in [ENTER, LEAVE, ENTER, input(1)] {
                test.send(0, 0, message).await;
            }
            assert_eq!(test.requests(), [Request::Remove, Request::Input(key(1))]);
        });
    }

    #[test]
    fn capture_knows_at_once_who_controls_this_device() {
        run(async {
            for (message, taken) in [(ENTER, true), (input(1), true), (LEAVE, false)] {
                let mut test = Test::new().await;
                test.send(0, 0, message).await;
                // as of then, so that a slow test does not matter
                let is_taken = |peer| test.task.control.is_taken(peer, test.start);
                assert_eq!(is_taken("fingerprint"), taken, "{message:?}");
                assert!(!is_taken("another"));
            }
        });
    }

    #[test]
    fn late_input_on_an_old_connection_is_ignored() {
        run(async {
            let mut test = Test::new().await;
            // so this connection has seen a session which is over
            let now = test.start;
            let (mut outbox, enter) = Outbox::enter(4, Position::Left, now, 0);
            test.send(0, 0, Message::Frame(enter)).await;
            for frame in outbox.leave(now, 0) {
                test.send(0, 0, Message::Frame(frame)).await;
            }
            assert!(test.entered());
            test.requests();

            test.accept(1).await;
            assert_eq!(test.requests(), [Request::Remove]);

            let (mut outbox, enter) = Outbox::enter(5, Position::Left, now, 0);
            let press = outbox.input(key(1), now, 0).expect("frame");
            // however long it took
            for (ms, frame) in [(2_000, enter), (2_001, press)] {
                let replies = test.send(ms, 0, Message::Frame(frame)).await;
                assert_eq!(replies, [closed(5, frame.sequence)]);
            }
            let replies = test.send(2_002, 0, outbox.held()).await;
            assert_eq!(replies, [closed(5, 2)]);
            assert_eq!(test.requests(), []);
            assert!(!test.entered());

            // the new connection works
            let (_, enter) = Outbox::enter(6, Position::Left, now, 0);
            test.send(2_003, 1, Message::Frame(enter)).await;
            assert!(test.entered());
        });
    }

    #[test]
    fn late_input_of_older_versions_on_an_old_connection_is_ignored() {
        run(async {
            let mut test = Test::new().await;
            for message in [ENTER, input(1)] {
                test.send(0, 0, message).await;
            }
            test.entered();
            test.requests();
            test.accept(1).await;
            // releases the key
            assert_eq!(test.requests(), [Request::Remove]);
            for message in [ENTER, input(1), LEAVE] {
                assert_eq!(test.send(1, 0, message).await, []);
            }
            assert_eq!(test.requests(), []);
            assert!(!test.entered());
        });
    }

    #[test]
    fn late_messages_with_gaps_do_not_make_an_old_connection_work() {
        run(async {
            // when something arrives before the input
            for pings in [
                &[0][..],
                &[1_700],
                // regular, but the input comes instead of the next one
                &[1_500, 1_750],
                // the gap does not count
                &[0, 1_990, 1_999],
            ] {
                for sessions in [false, true] {
                    let mut test = Test::new().await;
                    let now = test.start;
                    test.accept(1).await;
                    test.requests();
                    for &ms in pings {
                        assert_eq!(test.send(ms, 0, PING).await, [pong(false)]);
                    }
                    let (mut outbox, enter) = Outbox::enter(5, Position::Left, now, 0);
                    let press = outbox.input(key(1), now, 0).expect("frame");
                    let messages = match sessions {
                        true => [Message::Frame(enter), Message::Frame(press), outbox.held()],
                        false => [ENTER, input(1), input(0)],
                    };
                    for message in messages {
                        let replies = test.send(2_000, 0, message).await;
                        assert_eq!(replies.is_empty(), !sessions, "{replies:?}");
                    }
                    assert_eq!(test.requests(), [], "{pings:?} {sessions}");
                    assert!(!test.entered());
                }
            }
        });
    }

    #[test]
    fn connection_works_again_with_the_pings_of_every_version() {
        run(async {
            // when pings arrive, the last one has to be enough
            for pings in [
                // idle, and v0.11.0 and v0.12.0 always
                vec![0, 500],
                // as late as it gets
                vec![0, 595],
                // one was lost
                vec![0, 1_000, 1_500],
                // b2ee547 and this version while they capture input
                vec![0, 100, 200, 300],
            ] {
                // with and without input in between
                for capturing in [false, true] {
                    let mut test = Test::new().await;
                    test.accept(1).await;
                    test.requests();
                    let (last, before) = pings.split_last().expect("pings");
                    for &ms in before {
                        // so the sender releases its capture
                        assert_eq!(test.send(ms, 0, PING).await, [pong(false)]);
                        if capturing {
                            assert_eq!(test.send(ms + 1, 0, input(1)).await, []);
                        }
                    }
                    assert_eq!(test.requests(), []);
                    assert_eq!(test.send(*last, 0, PING).await, [pong(true)], "{pings:?}");
                    assert_eq!(test.send(last + 1, 0, ENTER).await, [ACK]);
                    test.send(last + 2, 0, input(1)).await;
                    assert_eq!(test.requests(), [Request::Input(key(1))]);
                }
            }
        });
    }

    /// A peer may use another connection than the one which was accepted last.
    #[test]
    fn older_connection_which_is_still_used_works_again() {
        run(async {
            let mut test = Test::new().await;
            test.accept(1).await;
            // it is told not to capture anything in the meantime
            assert_eq!(test.send(0, 0, PING).await, [pong(false)]);
            assert_eq!(test.send(299, 0, PING).await, [pong(false)]);
            assert_eq!(test.send(500, 0, PING).await, [pong(true)]);
            test.requests();
            assert_eq!(test.send(501, 0, ENTER).await, [ACK]);
            test.send(502, 0, input(1)).await;
            assert_eq!(test.requests(), [Request::Input(key(1))]);
        });
    }

    #[test]
    fn late_messages_in_the_old_format_do_not_affect_a_session() {
        run(async {
            for late in [ENTER, LEAVE, input(1)] {
                let mut test = Test::new().await;
                let now = test.start;
                let (mut outbox, enter) = Outbox::enter(1, Position::Left, now, 0);
                let press = outbox.input(key(1), now, 0).expect("frame");
                for frame in [enter, press] {
                    test.send(0, 0, Message::Frame(frame)).await;
                }
                assert_eq!(test.requests(), [Request::Input(key(1))]);

                assert_eq!(test.send(10, 0, late).await, []);
                assert_eq!(test.requests(), []);
                // the session goes on
                assert_eq!(test.send(20, 0, outbox.held()).await, []);
                let release = outbox.input(key(0), now, 0).expect("frame");
                test.send(30, 0, Message::Frame(release)).await;
                assert_eq!(test.requests(), [Request::Input(key(0))]);
            }
        });
    }

    #[test]
    fn abandoned_session_releases_everything_once() {
        run(async {
            let mut test = Test::new().await;
            let now = test.start;
            let (mut outbox, enter) = Outbox::enter(1, Position::Left, now, 0);
            let press = outbox.input(key(1), now, 0).expect("frame");
            for frame in [enter, press] {
                test.send(0, 0, Message::Frame(frame)).await;
            }
            test.requests();
            let abandon = outbox.abandon(now);
            assert_eq!(test.send(10, 0, abandon).await, [closed(1, 2)]);
            assert_eq!(test.requests(), [Request::Remove]);
            assert_eq!(test.send(20, 0, abandon).await, [closed(1, 2)]);
            assert_eq!(test.requests(), []);
        });
    }

    fn hello_with(capabilities: Capabilities) -> Message {
        Message::Hello {
            commit: *b"01234567",
            capabilities,
        }
    }

    fn way_back(session: u32, to: i32) -> Message {
        let stretch = Stretch {
            pos: Position::Left,
            from: 0,
            to,
        };
        Message::WayBack {
            session,
            stretches: [stretch].into_iter().collect(),
        }
    }

    /// The way back, `Err` if there is none because the peer has left.
    fn ways(test: &mut Test) -> Vec<Result<i32, bool>> {
        let mut ways = vec![];
        while let Some(Some(event)) = test.events.recv().now_or_never() {
            match event {
                EmulationEvent::WayBack { way_back, .. } => ways.push(Ok(way_back[0].2)),
                EmulationEvent::Left { .. } => ways.push(Err(false)),
                EmulationEvent::Controls { .. } => ways.push(Err(true)),
                _ => {}
            }
        }
        ways
    }

    #[test]
    fn only_peers_which_support_it_are_told_about_displays() {
        run(async {
            let displays = [Rect::new(-10, 0, 1500, 1000)];
            let expected = Message::Displays(arrangement::to_proto(&displays));
            let before = Capabilities::SESSIONS | Capabilities::SCROLL;
            for (capabilities, told) in [
                (Capabilities::ALL, vec![expected]),
                (before, vec![]),
                (Capabilities::NONE, vec![]),
            ] {
                let mut test = Test::new().await;
                test.task.displays = arrangement::to_proto(&displays);
                assert_eq!(test.send(0, 0, hello_with(capabilities)).await, told);
                // and when they change
                test.task.send_displays(test.start).await;
                assert_eq!(received(&test.peers[0]), told);
            }
        });
    }

    #[test]
    fn peer_says_where_the_cursor_comes_back() {
        run(async {
            let mut test = Test::new().await;
            let now = test.start;
            // nothing happens before it enters
            test.send(0, 0, way_back(1, 100)).await;
            assert_eq!(ways(&mut test), []);
            let at = ProtoEvent::EnterAt {
                pos: Position::Left,
                x: 1,
                y: 50,
            };
            let (mut outbox, enter) = Outbox::enter(1, at, now, 0);
            test.send(0, 0, Message::Frame(enter)).await;
            assert_eq!(ways(&mut test), [Ok(100)]);
            // repeated, changed, and one which was delayed
            for (session, to) in [(1, 100), (1, 200), (0, 100)] {
                test.send(10, 0, way_back(session, to)).await;
            }
            assert_eq!(ways(&mut test), [Ok(200)]);
            let crossed = CrossedAt {
                pos: input_capture::Position::Left,
                x: 0,
                y: 60,
            };
            let addr = test.addrs[0];
            test.task.release(addr, Some(crossed), now).await;
            let leave = ProtoEvent::LeaveAt {
                session: 1,
                pos: Position::Left,
                x: 0,
                y: 60,
            };
            assert_eq!(received(&test.peers[0]), [leave.into()]);
            assert_eq!(ways(&mut test), []);
            for frame in outbox.leave(now, 0) {
                test.send(20, 0, Message::Frame(frame)).await;
            }
            assert_eq!(ways(&mut test), [Err(false)]);

            // without a place, it does not know the answer to it either
            let (_, enter) = Outbox::enter(2, Position::Left, now, 0);
            test.send(30, 0, Message::Frame(enter)).await;
            received(&test.peers[0]);
            test.task.release(addr, Some(crossed), now).await;
            assert_eq!(received(&test.peers[0]), [LEAVE]);
            assert_eq!(ways(&mut test), []);
        });
    }

    #[test]
    fn peer_always_has_a_way_back_while_its_input_takes_effect() {
        run(async {
            let mut test = Test::new().await;
            for message in [ENTER, input(1), LEAVE] {
                test.send(0, 0, message).await;
            }
            assert_eq!(ways(&mut test), [Err(false)]);
            // `Enter` has overtaken `Leave`, or was lost
            test.send(300, 0, input(0)).await;
            test.send(301, 0, input(1)).await;
            assert_eq!(ways(&mut test), [Err(true)]);
            // somebody else uses this device, the peer is not in the way
            let addr = test.addrs[0];
            test.task.release(addr, None, test.start + MS * 700).await;
            test.task.release(addr, None, test.start + MS * 900).await;
            assert_eq!(ways(&mut test), [Err(false)]);
        });
    }
}
