use crate::capture::sleep_until;
use crate::config::local_commit;
use crate::latency::{self, Arrivals, Stage};
use crate::listen::{LanMouseListener, ListenEvent, ListenerCreationError};
use crate::pacer::{Pacer, Timing};
use crate::peer_health::{PeerSilence, SilenceAction};
use crate::session::{Delivery, Inbox};
use futures::StreamExt;
use input_emulation::{EmulationHandle, InputEmulation, InputEmulationError, WindowIdentifier};
use input_event::{Event, PointerEvent};
use lan_mouse_proto::{Capabilities, Codes, Message, Position, ProtoEvent};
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
    /// capture should be released
    ReleaseNotify,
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
    Release(SocketAddr),
    ChangePort(u16),
    Terminate,
}

impl Emulation {
    pub(crate) fn new(
        backend: Option<input_emulation::Backend>,
        listener: LanMouseListener,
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
        };
        let task = spawn_local(emulation_task.run());
        Self {
            task,
            request_tx,
            event_rx,
        }
    }

    pub(crate) fn send_leave_event(&self, addr: SocketAddr) {
        self.request_tx
            .send(EmulationRequest::Release(addr))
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
    /// A peer without sessions has left. Its input is late until it enters again.
    left: bool,
}

impl Connection {
    fn new(fingerprint: String) -> Self {
        Self {
            fingerprint,
            arrivals: Default::default(),
            hello_retries: HELLO_RETRIES,
            inbox: Default::default(),
            left: false,
        }
    }
}

fn hello() -> Message {
    Message::Hello {
        commit: local_commit(),
        capabilities: Capabilities::ALL,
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
                        self.handle_message(message, addr, received).await;
                    }
                    Some(ListenEvent::Accept { addr, fingerprint }) => {
                        // The peer has reconnected. What still arrives on its
                        // old connection is late.
                        for (&old, connection) in &mut self.connections {
                            if connection.fingerprint == fingerprint && connection.inbox.close() {
                                self.emulation_proxy.remove(old);
                            }
                        }
                        self.connections.insert(addr, Connection::new(fingerprint.clone()));
                        // Initiate the version handshake from the listen side: v0.11.0
                        // connect-side receive_loop silently skips unknown EventType::Hello,
                        // whereas v0.11.0 listeners would drop the connection (#559).
                        self.listener.reply(addr, hello()).await;
                        self.event_tx.send(EmulationEvent::Connected { addr, fingerprint }).expect("channel closed");
                    }
                    Some(ListenEvent::Closed { addr }) => {
                        let connection = self.connections.remove(&addr);
                        if connection.is_some_and(|mut c| c.inbox.close()) {
                            self.emulation_proxy.remove(addr);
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
                    EmulationRequest::Release(addr) => {
                        // the pointer has arrived, it must not go on from here
                        self.emulation_proxy.flush(addr);
                        self.listener.reply(addr, ProtoEvent::Leave(0)).await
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
                    for (&addr, connection) in &mut self.connections {
                        if connection.inbox.expire(now) {
                            log::warn!("releasing keys: {addr} does not send input anymore!");
                            self.emulation_proxy.remove(addr);
                        }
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

    async fn handle_message(
        &mut self,
        message: Message,
        addr: SocketAddr,
        received: Option<Instant>,
    ) {
        log::trace!("{message:?} <-<-<-<-<- {addr}");
        let now = Instant::now();
        self.peers
            .entry(addr)
            .and_modify(|silence| silence.heard(now))
            .or_insert_with(|| PeerSilence::new(now));
        let Some(connection) = self.connections.get_mut(&addr) else {
            return;
        };
        match message {
            Message::Frame(frame) => {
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
            Message::Hello { commit, .. } => {
                connection.hello_retries = 0;
                self.event_tx
                    .send(EmulationEvent::PeerHello { addr, commit })
                    .expect("channel closed");
            }
            Message::Event(ProtoEvent::Ping) => {
                if connection.hello_retries > 0 {
                    connection.hello_retries -= 1;
                    self.listener.reply(addr, hello()).await;
                }
                let responsive = self.emulation_proxy.responsive();
                self.listener
                    .reply(addr, ProtoEvent::Pong(responsive))
                    .await;
            }
            // without sessions
            Message::Event(event) => {
                match event {
                    ProtoEvent::Enter(_) => {
                        connection.inbox.close();
                        connection.left = false;
                        self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                    }
                    ProtoEvent::Leave(_) => {
                        connection.left = true;
                        self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                    }
                    _ if connection.left => return,
                    _ => {}
                }
                let timing = Timing {
                    sent: None,
                    received,
                };
                self.handle_event(event, addr, timing).await;
            }
            Message::Received { .. } => {}
        }
    }

    /// An event which takes effect now.
    async fn handle_event(&mut self, event: ProtoEvent, addr: SocketAddr, timing: Timing) {
        match event {
            ProtoEvent::Enter(pos) => {
                let Some(connection) = self.connections.get(&addr) else {
                    return;
                };
                log::info!("releasing capture: {addr} entered this device");
                self.emulation_proxy.flush(addr);
                self.event_tx
                    .send(EmulationEvent::ReleaseNotify)
                    .expect("channel closed");
                self.event_tx
                    .send(EmulationEvent::Entered {
                        addr,
                        pos: to_ipc_pos(pos),
                        fingerprint: connection.fingerprint.clone(),
                    })
                    .expect("channel closed");
            }
            ProtoEvent::Leave(_) => self.emulation_proxy.remove(addr),
            ProtoEvent::Input(event) => self.emulation_proxy.consume(event, addr, timing),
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

fn to_ipc_pos(pos: Position) -> lan_mouse_ipc::Position {
    match pos {
        Position::Left => lan_mouse_ipc::Position::Left,
        Position::Right => lan_mouse_ipc::Position::Right,
        Position::Top => lan_mouse_ipc::Position::Top,
        Position::Bottom => lan_mouse_ipc::Position::Bottom,
    }
}

async fn wait_for_termination(rx: &mut Receiver<ProxyRequest>) {
    loop {
        match rx.recv().await.expect("channel closed") {
            ProxyRequest::Terminate => return,
            ProxyRequest::Input(..) | ProxyRequest::Reconcile(..) | ProxyRequest::Flush(_) => {
                continue;
            }
            ProxyRequest::Remove(_) => continue,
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
