use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::StreamExt;
use input_capture::{
    CaptureError, CaptureEvent, CaptureHandle, CrossedAt, Edge, InputCapture, InputCaptureError,
    Position, WindowIdentifier,
};
use input_event::{Event, KeyboardEvent, PointerEvent, scancode};
use lan_mouse_ipc::layout::Point;
use lan_mouse_proto::{Capabilities, Message, ProtoEvent, Stretch};
use local_channel::mpsc::{Receiver, Sender, channel};
use tokio::{
    task::{JoinHandle, spawn_local},
    time::MissedTickBehavior,
};
use tokio_util::sync::CancellationToken;

use crate::{
    arrangement::Route,
    connect::{ConnectionId, LanMouseConnection},
    control::Control,
    edges::{Action, Crossed, Edges},
    latency::{self, Stage},
    peer_health::HEARTBEAT_INTERVAL,
    recovery::{Exit, Recovery},
    session::{GaveUp, Outbox, Reply},
};

pub(crate) struct Capture {
    cancellation_token: CancellationToken,
    request_tx: Sender<CaptureRequest>,
    task: JoinHandle<()>,
    event_rx: Receiver<ICaptureEvent>,
}

pub(crate) enum ICaptureEvent {
    /// a client was entered, there if that is known
    CaptureBegin(CaptureHandle, Option<CrossedAt>),
    /// capture disabled
    CaptureDisabled,
    /// capture disabled
    CaptureEnabled,
    /// A (new) client was entered.
    /// In contrast to [`ICaptureEvent::CaptureBegin`] this
    /// event is only triggered when the capture was
    /// explicitly released in the meantime by
    /// either the remote client leaving its device region,
    /// a new device entering the screen or the release bind.
    ClientEntered(u64),
    /// The previously active client was left, i.e. capture
    /// was released for the given handle. Mirrors
    /// [`ICaptureEvent::ClientEntered`] for the leave side
    /// and fires on every release path (release-bind chord,
    /// remote `Leave`, explicit `Release` request, send
    /// failure, or destroy of the active capture).
    ClientLeft(u64),
    /// something the user has to know about
    Error(String),
    /// there is no known address to connect to for this client
    NeedsAddress(CaptureHandle),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureType {
    /// a normal input capture
    Default,
    /// A capture only interested in [`CaptureEvent::Begin`] events.
    /// The capture is released immediately, if there is no
    /// Default capture at the same position.
    EnterOnly,
}

#[derive(Clone, Debug)]
enum CaptureRequest {
    /// Capture must release the mouse. If it had it, the cursor has to be at this
    /// place afterwards.
    Release(Option<(i32, i32)>),
    /// add a capture client
    Create(CaptureHandle, Position, CaptureType),
    /// change where a capture begins
    Arrange(CaptureHandle, Route),
    /// destory a capture client
    Destroy(CaptureHandle),
    /// reenable input capture
    Reenable,
    /// set release bind
    SetReleaseBind(Vec<scancode::Linux>),
    /// the peer of this client was just seen on the network
    Probe(CaptureHandle),
}

impl Capture {
    pub(crate) fn new(
        backend: Option<input_capture::Backend>,
        conn: LanMouseConnection,
        control: Control,
        release_bind: Vec<scancode::Linux>,
        window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let cancellation_token = CancellationToken::new();
        let capture_task = CaptureTask {
            active_client: None,
            active_since: Instant::now(),
            backend,
            cancellation_token: cancellation_token.clone(),
            edges: Default::default(),
            routes: Default::default(),
            arranged: Default::default(),
            conn,
            control,
            session: None,
            leaving: vec![],
            next_session: 1,
            event_tx,
            request_rx,
            release_bind: Rc::new(RefCell::new(release_bind)),
            state: Default::default(),
            window_identifier,
            notify_startup,
        };
        let task = spawn_local(capture_task.run());
        Self {
            cancellation_token,
            request_tx,
            task,
            event_rx,
        }
    }

    pub(crate) fn reenable(&self) {
        self.request_tx
            .send(CaptureRequest::Reenable)
            .expect("channel closed");
    }

    pub(crate) async fn terminate(&mut self) {
        self.cancellation_token.cancel();
        log::debug!("terminating capture");
        if let Err(e) = (&mut self.task).await {
            log::warn!("{e}");
        }
    }

    pub(crate) fn create(
        &self,
        handle: CaptureHandle,
        pos: lan_mouse_ipc::Position,
        capture_type: CaptureType,
    ) {
        let pos = to_capture_pos(pos);
        self.request_tx
            .send(CaptureRequest::Create(handle, pos, capture_type))
            .expect("channel closed");
    }

    /// Change where a capture begins. Until then, it is the whole side.
    pub(crate) fn arrange(&self, handle: CaptureHandle, route: Route) {
        self.request_tx
            .send(CaptureRequest::Arrange(handle, route))
            .expect("channel closed");
    }

    pub(crate) fn destroy(&self, handle: CaptureHandle) {
        self.request_tx
            .send(CaptureRequest::Destroy(handle))
            .expect("channel closed");
    }

    pub(crate) fn release(&self, at: Option<(i32, i32)>) {
        self.request_tx
            .send(CaptureRequest::Release(at))
            .expect("channel closed");
    }

    /// The peer of this client is reachable: connect to it now, if necessary.
    pub(crate) fn probe(&self, handle: CaptureHandle) {
        self.request_tx
            .send(CaptureRequest::Probe(handle))
            .expect("channel closed");
    }

    pub(crate) async fn event(&mut self) -> ICaptureEvent {
        self.event_rx.recv().await.expect("channel closed")
    }

    pub(crate) fn set_release_bind(&mut self, bind: Vec<scancode::Linux>) {
        let _ = self.request_tx.send(CaptureRequest::SetReleaseBind(bind));
    }
}

/// debounce a statement `$st`, i.e. the statement is executed only if the
/// time since the previous execution is at least `$dur`.
/// `$prev` is used to keep track of this timestamp
macro_rules! debounce {
    ($prev:ident, $dur:expr, $st:stmt) => {
        let exec = match $prev.get() {
            None => true,
            Some(instant) if instant.elapsed() > $dur => true,
            _ => false,
        };
        if exec {
            $prev.replace(Some(Instant::now()));
            $st
        }
    };
}

/// a session and the connection it belongs to
struct Session {
    id: u32,
    handle: CaptureHandle,
    connection: ConnectionId,
    outbox: Outbox,
    /// whether the client supports [`PointerEvent::Scroll`]
    gestures: bool,
    /// whether it supports that for a [`Wheel`](input_event::Wheel)
    fine_wheel: bool,
    /// whether the client was told where the cursor appears and comes back
    placed: bool,
}

/// what a client is told when the capture is released
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Farewell {
    /// Everything before the end still takes effect.
    Leave,
    /// It did not respond, so what it did not receive yet is too late.
    Abandon,
    /// nothing, it knows or cannot be reached
    None,
}

struct CaptureTask {
    active_client: Option<CaptureHandle>,
    /// when the active client was entered
    active_since: Instant,
    backend: Option<input_capture::Backend>,
    cancellation_token: CancellationToken,
    conn: LanMouseConnection,
    /// who has just controlled this device
    control: Control,
    /// what the active client was sent, if it supports sessions
    session: Option<Session>,
    /// sessions whose end was not acknowledged yet
    leaving: Vec<Session>,
    next_session: u32,
    /// all captures and whether they may be used
    edges: Edges,
    /// what is behind each of them
    routes: HashMap<CaptureHandle, Route>,
    /// what the backend knows about that
    arranged: HashMap<CaptureHandle, Edge>,
    event_tx: Sender<ICaptureEvent>,
    release_bind: Rc<RefCell<Vec<scancode::Linux>>>,
    request_rx: Receiver<CaptureRequest>,
    state: State,
    window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    notify_startup: Option<CancellationToken>,
}

impl CaptureTask {
    fn remove_capture(&mut self, handle: CaptureHandle) {
        if self.edges.is_outgoing(handle) {
            self.conn.forget(handle);
        }
        self.edges.remove(handle);
        self.routes.remove(&handle);
        self.arranged.remove(&handle);
        self.leaving.retain(|session| session.handle != handle);
    }

    /// Tell the backend which edges it may capture.
    fn sync_open(&self, capture: &mut InputCapture) {
        for (handle, _) in self.edges.positions() {
            capture.set_open(handle, self.edges.is_open(handle));
        }
    }

    /// Whether the client knows what to do with a place.
    fn supports_places(&self, handle: CaptureHandle) -> bool {
        let needed = [Capabilities::SESSIONS, Capabilities::LAYOUT];
        let capabilities = self.conn.capabilities(handle);
        needed.iter().all(|&c| capabilities.contains(c))
            && self.routes.get(&handle).is_some_and(|r| r.link.is_some())
    }

    /// Tell the backend where the edges are. This also depends on the version of the
    /// clients: older ones are entered and left at a whole side.
    fn sync_edges(&mut self, capture: &mut InputCapture) {
        for (handle, _) in self.edges.positions() {
            let Some(route) = self.routes.get(&handle) else {
                continue;
            };
            let mut edge = route.edge.clone();
            if !self.supports_places(handle) {
                edge.whole = edge.whole.or(route.fallback.map(to_capture_pos));
            }
            if self.arranged.get(&handle) != Some(&edge) {
                capture.arrange(handle, edge.clone());
                self.arranged.insert(handle, edge);
            }
        }
    }

    /// Where the cursor comes back from this client.
    fn way_back(&self, handle: CaptureHandle, session: u32) -> Option<Message> {
        let link = self.routes.get(&handle)?.link.as_ref()?;
        let stretches = link.way_back().iter().map(|stretch| Stretch {
            pos: to_proto_pos(to_capture_pos(stretch.side)),
            from: stretch.from,
            to: stretch.to,
        });
        Some(Message::WayBack {
            session,
            stretches: stretches.collect(),
        })
    }

    /// Where the cursor appears on this client.
    fn entrance(&self, handle: CaptureHandle, crossed: CrossedAt) -> Option<ProtoEvent> {
        if !self.supports_places(handle) {
            return None;
        }
        let link = self.routes.get(&handle)?.link.as_ref()?;
        let point = Point {
            x: crossed.x,
            y: crossed.y,
        };
        let Point { x, y } = link.enter(to_ipc_pos(crossed.pos), point);
        let pos = to_proto_pos(crossed.pos.opposite());
        Some(ProtoEvent::EnterAt { pos, x, y })
    }

    async fn run(mut self) {
        if let Some(startup) = self.notify_startup.clone() {
            tokio::select! {
                _ = startup.cancelled() => {}
                _ = self.cancellation_token.cancelled() => return,
            }
        }
        let mut recovery = Recovery::default();
        loop {
            let started = Instant::now();
            let mut retry = None;
            if let Err(e) = self.do_capture().await {
                log::warn!("input capture exited: {e}");
                let exit = Exit::from(&e);
                retry = recovery.on_exit(exit, started.elapsed());
                if exit == Exit::PermissionMissing {
                    let message = format!("input capture stopped: {e}. Grant it and reenable.");
                    self.event_tx
                        .send(ICaptureEvent::Error(message))
                        .expect("channel closed");
                }
            }
            let retry = async move {
                match retry {
                    Some(delay) => {
                        log::info!("restarting input capture in {delay:?}");
                        tokio::time::sleep(delay).await
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(retry);
            loop {
                tokio::select! {
                    _ = &mut retry => break,
                    r = self.request_rx.recv() => match r.expect("channel closed") {
                        CaptureRequest::Reenable => {
                            recovery.reset();
                            break;
                        }
                        CaptureRequest::Create(h, p, t) => self.edges.add(h, p, t),
                        CaptureRequest::Arrange(h, route) => {
                            self.routes.insert(h, route);
                        }
                        CaptureRequest::Destroy(h) => self.remove_capture(h),
                        CaptureRequest::Release(_) | CaptureRequest::Probe(_) => {
                            /* nothing to do */
                        }
                        CaptureRequest::SetReleaseBind(bind) => {
                            self.release_bind.borrow_mut().clone_from(&bind);
                        }
                    },
                    _ = self.cancellation_token.cancelled() => return,
                }
            }
        }
    }

    async fn do_capture(&mut self) -> Result<(), InputCaptureError> {
        /* allow cancelling capture request */
        let mut capture = tokio::select! {
            r = InputCapture::new(self.backend, self.window_identifier.clone()) => r?,
            _ = self.cancellation_token.cancelled() => return Ok(()),
        };

        let _capture_guard = DropGuard::new(
            self.event_tx.clone(),
            ICaptureEvent::CaptureEnabled,
            ICaptureEvent::CaptureDisabled,
        );

        /* create barriers for active clients */
        let r = self.create_captures(&mut capture).await;
        if let Err(e) = r {
            capture.terminate().await?;
            return Err(e.into());
        }

        let r = self.do_capture_session(&mut capture).await;

        // however the session ended, the peer must not keep anything held
        if let Err(e) = self.release_capture(&mut capture).await {
            log::warn!("failed to release capture: {e}");
        }

        // FIXME replace with async drop when stabilized
        capture.terminate().await?;

        r
    }

    async fn create_captures(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        self.arranged.clear();
        for (handle, pos) in self.edges.positions() {
            tokio::select! {
                r = capture.create(handle, pos) => r?,
                _ = self.cancellation_token.cancelled() => return Ok(()),
            }
        }
        Ok(())
    }

    async fn do_capture_session(
        &mut self,
        capture: &mut InputCapture,
    ) -> Result<(), InputCaptureError> {
        capture.set_release_bind(&self.release_bind.borrow());
        capture.measure(latency::enabled());
        // Renewing the capture lease from this very loop proves that it still
        // consumes and sends events.
        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let resend = self.next_resend();
            tokio::select! {
                _ = heartbeat.tick() => self.heartbeat(capture, Instant::now()).await?,
                event = capture.next() => match event {
                    Some(event) => self.handle_capture_event(capture, event?).await?,
                    None => return Ok(()),
                },
                (handle, message) = self.conn.recv() => {
                    self.handle_message(capture, handle, message).await?
                },
                _ = sleep_until(resend) => self.resend(capture, Instant::now()).await?,
                e = self.request_rx.recv() => match e.expect("channel closed") {
                    CaptureRequest::Reenable => { /* already active */ },
                    CaptureRequest::Release(at) => self.release_at(capture, at).await?,
                    CaptureRequest::Create(h, p, t) => {
                        self.edges.add(h, p, t);
                        capture.create(h, p).await?;
                    }
                    CaptureRequest::Arrange(h, route) => {
                        self.routes.insert(h, route);
                        self.sync_edges(capture);
                    }
                    CaptureRequest::Probe(h) => self.edges.want(h),
                    CaptureRequest::Destroy(h) => {
                        // If the capture we're tearing down is the
                        // currently-active one, treat this as a
                        // release for hook purposes. The release_capture
                        // path also clears active_client and flushes
                        // pressed-key state to the peer; without this,
                        // `cli deactivate` (or a hostname change
                        // re-creating the client) would skip leave_hook.
                        if self.active_client == Some(h) {
                            self.release_capture(capture).await?;
                        }
                        self.remove_capture(h);
                        self.sync_open(capture);
                        capture.destroy(h).await?;
                    }
                    CaptureRequest::SetReleaseBind(bind) => {
                        self.release_bind.borrow_mut().clone_from(&bind);
                        capture.set_release_bind(&bind);
                    }
                },
                _ = self.cancellation_token.cancelled() => break,
            }
        }
        Ok(())
    }

    async fn handle_message(
        &mut self,
        capture: &mut InputCapture,
        handle: CaptureHandle,
        message: Message,
    ) -> Result<(), CaptureError> {
        if let Message::Received {
            session,
            sequence,
            closed,
        } = message
        {
            self.leaving.retain_mut(|s| {
                s.handle != handle
                    || s.outbox.handle_reply(session, sequence, closed) != Reply::Closed
            });
        }
        if self.active_client.is_some_and(|active| active != handle) {
            // we only care about events coming from the client we are currently connected to
            // only `Ack` and `Leave` are relevant
            return Ok(());
        }

        match message {
            // connection acknowlegded => set state to Sending
            Message::Event(ProtoEvent::Ack(_)) => {
                log::info!("client {handle} acknowledged the connection!");
                self.state = State::Sending;
            }
            Message::Received {
                session,
                sequence,
                closed,
            } => {
                let outbox = self.session.as_mut().map(|s| &mut s.outbox);
                match outbox.map(|o| o.handle_reply(session, sequence, closed)) {
                    Some(Reply::Entered) => {
                        log::info!("client {handle} acknowledged the connection!");
                        self.state = State::Sending;
                    }
                    Some(Reply::Closed) => {
                        log::warn!(
                            "releasing capture: client {handle} does not take input anymore"
                        );
                        self.release_capture_with(capture, Farewell::None, Instant::now())
                            .await?;
                    }
                    Some(Reply::Nothing) | None => {}
                }
            }
            // client disconnected. Before the `Ack`, this can
            // only be a leftover of an earlier capture.
            Message::Event(ProtoEvent::Leave(_))
                if self.active_client.is_some() && self.state == State::Sending =>
            {
                log::info!("releasing capture: left remote client device region");
                self.release_capture(capture).await?;
            }
            // the same, and the cursor continues at the matching place
            Message::Event(ProtoEvent::LeaveAt { session, pos, x, y })
                if self.session.as_ref().is_some_and(|s| s.id == session)
                    && self.active_client == Some(handle)
                    && self.state == State::Sending =>
            {
                log::info!("releasing capture: left remote client device region");
                let link = self.routes.get(&handle).and_then(|r| r.link.as_ref());
                let point = link.map(|link| link.back(from_proto_pos(pos), Point { x, y }));
                self.release_capture(capture).await?;
                if let Some(Point { x, y }) = point {
                    capture.place_cursor(x, y);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// when input has to be sent again
    fn next_resend(&self) -> Option<Instant> {
        let sessions = self.session.iter().chain(&self.leaving);
        sessions.filter_map(|session| session.outbox.due()).min()
    }

    async fn resend(
        &mut self,
        capture: &mut InputCapture,
        now: Instant,
    ) -> Result<(), CaptureError> {
        for mut session in std::mem::take(&mut self.leaving) {
            // the client releases everything on its own if this fails
            let sent = match session.outbox.resend(now) {
                Ok(messages) => self.send_all(messages, &session).await,
                Err(GaveUp) => false,
            };
            if sent {
                self.leaving.push(session);
            } else {
                let handle = session.handle;
                log::debug!("client {handle} did not acknowledge the end of a capture");
            }
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let handle = session.handle;
        let messages = session.outbox.resend(now);
        let sent = match (messages, &self.session) {
            (Ok(messages), Some(session)) => self.send_all(messages, session).await,
            _ => false,
        };
        if !sent {
            log::warn!("releasing capture: client {handle} does not receive input");
            return self.release_failed(capture, handle).await;
        }
        Ok(())
    }

    /// Returns whether all of them were sent.
    async fn send_all(&self, messages: Vec<Message>, session: &Session) -> bool {
        let handle = session.handle;
        for message in messages {
            let sent = self.conn.send_on(session.connection, message, handle);
            if let Err(e) = sent.await {
                log::debug!("failed to send to client {handle}: {e}");
                return false;
            }
        }
        true
    }

    async fn heartbeat(
        &mut self,
        capture: &mut InputCapture,
        now: Instant,
    ) -> Result<(), CaptureError> {
        self.edges.begin_check(now);
        for handle in self.edges.outgoing() {
            let captured = self.active_client == Some(handle);
            let captured_since = captured.then_some(self.active_since);
            let link = self.conn.link(handle);
            let action = self.edges.check(handle, link, captured_since, now);
            if captured && !self.edges.is_open(handle) {
                log::warn!("releasing capture: client {handle} stopped responding");
                // local input first, then what may take longer
                self.sync_open(capture);
                self.release_capture_with(capture, Farewell::Abandon, now)
                    .await?;
            }
            match action {
                Action::None => {}
                Action::Connect => {
                    if !self.conn.connect(handle) {
                        self.event_tx
                            .send(ICaptureEvent::NeedsAddress(handle))
                            .expect("channel closed");
                    }
                }
                Action::Drop => self.conn.close(handle),
            }
        }
        self.sync_edges(capture);
        self.sync_open(capture);
        // Not earlier, so that nothing is captured before the edges are closed
        // when we continue after having been stopped.
        capture.renew_lease();

        let Some(handle) = self.active_client else {
            return Ok(());
        };
        let mut sent = self.conn.send(ProtoEvent::Ping, handle).await;
        if let (Ok(()), Some(session)) = (&sent, &self.session) {
            let held = session.outbox.held();
            sent = self.conn.send_on(session.connection, held, handle).await;
            // It may have been lost, or the displays have changed.
            let way_back = self.way_back(handle, session.id);
            if let (Ok(()), true, Some(way_back)) = (&sent, session.placed, way_back) {
                sent = self
                    .conn
                    .send_on(session.connection, way_back, handle)
                    .await;
            }
        }
        if let Err(e) = sent {
            log::warn!("releasing capture: {e}");
            return self.release_failed(capture, handle).await;
        }
        Ok(())
    }

    async fn handle_capture_event(
        &mut self,
        capture: &mut InputCapture,
        event: (CaptureHandle, CaptureEvent),
    ) -> Result<(), CaptureError> {
        let (handle, event) = event;
        log::trace!("({handle}): {event:?}");

        match event {
            CaptureEvent::Input(Event::Pointer(PointerEvent::Scroll(scroll)))
                if !self.session.as_ref().is_some_and(|s| s.gestures) =>
            {
                for axis in scroll.into_axis_events() {
                    let event = CaptureEvent::Input(Event::Pointer(axis));
                    self.forward(capture, handle, event).await?;
                }
                Ok(())
            }
            CaptureEvent::Wheel(wheel) => {
                let fine = self.session.as_ref().is_some_and(|s| s.fine_wheel);
                let event = match fine {
                    true => wheel.into_event(),
                    false => wheel.into_discrete(),
                };
                let event = CaptureEvent::Input(Event::Pointer(event));
                self.forward(capture, handle, event).await
            }
            event => self.forward(capture, handle, event).await,
        }
    }

    async fn forward(
        &mut self,
        capture: &mut InputCapture,
        handle: CaptureHandle,
        event: CaptureEvent,
    ) -> Result<(), CaptureError> {
        if event == CaptureEvent::Released {
            log::info!("capture was released locally");
            return self.release_capture(capture).await;
        }

        if capture.keys_pressed(&self.release_bind.borrow()) {
            log::info!("releasing capture: release-bind pressed");
            return self.release_capture(capture).await;
        }

        let Some(pos) = self.edges.pos(handle) else {
            return Ok(());
        };
        let crossed_at = capture.crossed_at();
        let pos = crossed_at.map_or(pos, |crossed| crossed.pos);
        let crossed = match capture.is_exact() {
            true => Crossed::Capture(handle),
            false => Crossed::Side(pos),
        };

        if event == CaptureEvent::Crossed {
            self.crossed_closed(crossed, crossed_at);
            return Ok(());
        }

        // Backends which do not know about closed edges capture there as well,
        // and any backend may have done so just before the edge was closed.
        if event == CaptureEvent::Begin && !self.edges.open_at(crossed) {
            self.crossed_closed(crossed, crossed_at);
            return self.release_capture(capture).await;
        }

        // enter only capture (for incoming connections)
        if !self.edges.is_outgoing(handle) {
            if event == CaptureEvent::Begin {
                self.event_tx
                    .send(ICaptureEvent::CaptureBegin(handle, crossed_at))
                    .expect("channel closed");
            }
            // we dont care about other events from incoming handles
            return Ok(());
        }

        if event == CaptureEvent::Begin {
            // Other backends do not tell where it was. They may have captured because of
            // the user, so nothing changes for them.
            let peer = self.conn.fingerprint(handle);
            let is_taken = peer.is_some_and(|peer| self.control.is_taken(&peer, Instant::now()));
            if crossed_at.is_some() && is_taken {
                log::info!("not entering client {handle}, which has just controlled this device");
                return self.release_capture(capture).await;
            }
            log::debug!("client {handle} is entered at {crossed_at:?}");
        }

        let opposite_pos = to_proto_pos(pos.opposite());

        let capabilities = self.conn.capabilities(handle);
        let sessions = capabilities.contains(Capabilities::SESSIONS);
        let connection = self.conn.id(handle).filter(|_| sessions);
        let (now, clock) = (Instant::now(), latency::clock_micros());
        let mut entered = None;
        // `None` for the old format
        let mut on = None;
        let message: Message = match event {
            CaptureEvent::Released | CaptureEvent::Crossed | CaptureEvent::Wheel(_) => {
                unreachable!("handled above")
            }
            CaptureEvent::Begin => match connection {
                Some(connection) => {
                    self.repeat_before_entering(handle, now).await;
                    let session = self.next_session;
                    self.next_session += 1;
                    let entrance = crossed_at.and_then(|at| self.entrance(handle, at));
                    let way_back = self.way_back(handle, session);
                    if let (Some(_), Some(way_back)) = (entrance, way_back) {
                        // if this fails, the next one does as well
                        let _ = self.conn.send_on(connection, way_back, handle).await;
                    }
                    let enter = entrance.unwrap_or(ProtoEvent::Enter(opposite_pos));
                    let (outbox, frame) = Outbox::enter(session, enter, now, clock);
                    entered = Some(Session {
                        id: session,
                        placed: entrance.is_some(),
                        handle,
                        connection,
                        outbox,
                        gestures: capabilities.contains(Capabilities::SCROLL),
                        fine_wheel: capabilities
                            .contains(Capabilities::SCROLL | Capabilities::FINE_WHEEL),
                    });
                    on = Some(connection);
                    Message::Frame(frame)
                }
                None => ProtoEvent::Enter(opposite_pos).into(),
            },
            // left over from a capture which was released in the meantime
            CaptureEvent::Input(_) if self.active_client != Some(handle) => return Ok(()),
            CaptureEvent::Input(e) => match (&mut self.session, self.state) {
                // `Enter` is sent again until it is received, and before the input
                (Some(session), _) => match session.outbox.input(e, now, clock) {
                    Some(frame) => {
                        on = Some(session.connection);
                        Message::Frame(frame)
                    }
                    None => return Ok(()),
                },
                // connection not acknowledged, repeat `Enter` event
                (None, State::WaitingForAck) => ProtoEvent::Enter(opposite_pos).into(),
                (None, State::Sending) => ProtoEvent::Input(e).into(),
            },
        };

        let sent = match on {
            Some(connection) => self.conn.send_on(connection, message, handle).await,
            None => self.conn.send(message, handle).await,
        };
        if let Err(e) = sent {
            const DUR: Duration = Duration::from_millis(500);
            debounce!(PREV_LOG, DUR, log::warn!("releasing capture: {e}"));
            return self.release_failed(capture, handle).await;
        }
        if matches!(event, CaptureEvent::Input(_)) {
            latency::record(Stage::CaptureToSend, capture.captured_at());
        }

        // activated a new client, now that it was told
        let activated = Some(handle) != self.active_client;
        if event == CaptureEvent::Begin && (activated || entered.is_some()) {
            // it does not have to release anything of an earlier session anymore
            self.leaving.retain(|session| session.handle != handle);
            self.session = entered;
            self.state = State::WaitingForAck;
            self.active_client.replace(handle);
            self.active_since = Instant::now();
            if activated {
                self.event_tx
                    .send(ICaptureEvent::ClientEntered(handle))
                    .expect("channel closed");
            }
        }
        Ok(())
    }

    /// A new session ends the previous one, so what got lost of it has to be sent
    /// again before.
    async fn repeat_before_entering(&self, handle: CaptureHandle, now: Instant) {
        for session in self.leaving.iter().filter(|s| s.handle == handle) {
            let messages = session.outbox.last_chance(now);
            self.send_all(messages, session).await;
        }
    }

    /// The user pushed against an edge at which nothing may be captured.
    fn crossed_closed(&mut self, crossed: Crossed, at: Option<CrossedAt>) {
        let (incoming, unreachable) = self.edges.crossed_closed(crossed, Instant::now());
        for handle in incoming {
            self.event_tx
                .send(ICaptureEvent::CaptureBegin(handle, at))
                .expect("channel closed");
        }
        for handle in unreachable {
            self.conn.crossed(handle);
        }
    }

    /// Release after sending to `handle` failed. Skips the key-up and `Leave`
    /// messages, since they would fail the same way.
    async fn release_failed(
        &mut self,
        capture: &mut InputCapture,
        handle: CaptureHandle,
    ) -> Result<(), CaptureError> {
        self.edges.fail(handle, Instant::now());
        self.sync_open(capture);
        self.release_capture_with(capture, Farewell::None, Instant::now())
            .await
    }

    async fn release_capture(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        self.release_capture_with(capture, Farewell::Leave, Instant::now())
            .await
    }

    /// A peer has entered here, maybe while we were entering it. Then its cursor was
    /// already placed, but our capture has kept it at the edge.
    async fn release_at(
        &mut self,
        capture: &mut InputCapture,
        at: Option<(i32, i32)>,
    ) -> Result<(), CaptureError> {
        let captured = self.active_client.is_some();
        self.release_capture(capture).await?;
        if let (true, Some((x, y))) = (captured, at) {
            capture.place_cursor(x, y);
        }
        Ok(())
    }

    async fn release_capture_with(
        &mut self,
        capture: &mut InputCapture,
        farewell: Farewell,
        now: Instant,
    ) -> Result<(), CaptureError> {
        let session = self.session.take();
        // If we have an active client, notify them we're leaving
        if let Some(handle) = self.active_client.take() {
            // Surface the leave to the service layer so it can fire
            // the per-client leave_hook. Sent before the network
            // teardown below so we never race against the peer
            // disappearing.
            self.event_tx
                .send(ICaptureEvent::ClientLeft(handle))
                .expect("channel closed");
            if farewell == Farewell::None {
                capture.take_pressed_keys();
                return capture.release().await;
            }
            if let Some(mut session) = session {
                // This releases what is held. Repeated in the background until
                // the client has received it, local input does not wait for that.
                capture.take_pressed_keys();
                log::info!("telling client {handle} that the capture is over ({farewell:?})");
                let messages = match farewell {
                    Farewell::Abandon => vec![session.outbox.abandon(now)],
                    _ => {
                        let frames = session.outbox.leave(now, latency::clock_micros());
                        frames.into_iter().map(Message::Frame).collect()
                    }
                };
                if self.send_all(messages, &session).await {
                    self.leaving.push(session);
                }
                return capture.release().await;
            }
            // Synthesize key-up events for every key still held in the
            // capture's pressed_keys set BEFORE sending Leave. Without
            // this, pressing the release-bind chord (typically all four
            // modifiers) leaves the peer with phantom held modifiers:
            // the down events were forwarded while capture was active,
            // but the matching up events arrive after the local tap
            // flips to passthrough and never reach the peer. The peer
            // then runs every subsequent keystroke through those held
            // mods until its watchdog times out (1+ s) or our Leave
            // arrives — and Leave can be lost over UDP/DTLS.
            for key in capture.take_pressed_keys() {
                let key_up = ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key: key as u32,
                    state: 0,
                }));
                if let Err(e) = self.conn.send(key_up, handle).await {
                    log::warn!("failed to send key-up to client {handle}: {e}");
                }
            }
            // Reset the modifier mask too. The peer's input-emulation
            // layer keeps a separate XKB-style modifier state that's
            // updated by KeyboardEvent::Modifiers, distinct from the
            // pressed_keys set drained above. Without this, an
            // already-locked CapsLock would survive the release.
            let mods_zero = ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Modifiers {
                depressed: 0,
                latched: 0,
                locked: 0,
                group: 0,
            }));
            if let Err(e) = self.conn.send(mods_zero, handle).await {
                log::warn!("failed to reset modifiers on client {handle}: {e}");
            }

            log::info!("sending Leave event to client {handle}");
            if let Err(e) = self.conn.send(ProtoEvent::Leave(0), handle).await {
                log::warn!("failed to send Leave to client {handle}: {e}");
            }
        }
        capture.release().await
    }
}

thread_local! {
    static PREV_LOG: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    WaitingForAck,
    Sending,
}

pub(crate) fn to_capture_pos(pos: lan_mouse_ipc::Position) -> input_capture::Position {
    match pos {
        lan_mouse_ipc::Position::Left => input_capture::Position::Left,
        lan_mouse_ipc::Position::Right => input_capture::Position::Right,
        lan_mouse_ipc::Position::Top => input_capture::Position::Top,
        lan_mouse_ipc::Position::Bottom => input_capture::Position::Bottom,
    }
}

pub(crate) fn to_ipc_pos(pos: input_capture::Position) -> lan_mouse_ipc::Position {
    match pos {
        input_capture::Position::Left => lan_mouse_ipc::Position::Left,
        input_capture::Position::Right => lan_mouse_ipc::Position::Right,
        input_capture::Position::Top => lan_mouse_ipc::Position::Top,
        input_capture::Position::Bottom => lan_mouse_ipc::Position::Bottom,
    }
}

pub(crate) fn from_proto_pos(pos: lan_mouse_proto::Position) -> lan_mouse_ipc::Position {
    match pos {
        lan_mouse_proto::Position::Left => lan_mouse_ipc::Position::Left,
        lan_mouse_proto::Position::Right => lan_mouse_ipc::Position::Right,
        lan_mouse_proto::Position::Top => lan_mouse_ipc::Position::Top,
        lan_mouse_proto::Position::Bottom => lan_mouse_ipc::Position::Bottom,
    }
}

pub(crate) fn to_proto_pos(pos: input_capture::Position) -> lan_mouse_proto::Position {
    match pos {
        input_capture::Position::Left => lan_mouse_proto::Position::Left,
        input_capture::Position::Right => lan_mouse_proto::Position::Right,
        input_capture::Position::Top => lan_mouse_proto::Position::Top,
        input_capture::Position::Bottom => lan_mouse_proto::Position::Bottom,
    }
}

/// never if there is nothing to wait for
pub(crate) async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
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
    use crate::{listen::tests::received, session::Inbox};
    use input_event::{Scroll, ScrollPhase, Wheel, WheelKind};
    use lan_mouse_ipc::layout::{Link, Rect};
    use std::future::Future;
    use tokio::task::LocalSet;
    use webrtc_util::Conn;

    const MS: Duration = Duration::from_millis(1);
    const A: u32 = scancode::Linux::KeyA as u32;

    type ArcConn = Arc<dyn Conn + Send + Sync>;

    /// The real task with a capture which does nothing, and a connection without
    /// a network.
    struct Test {
        task: CaptureTask,
        capture: InputCapture,
        handle: CaptureHandle,
        start: Instant,
        /// other end of the connection
        peer: ArcConn,
        _events: Receiver<ICaptureEvent>,
        _requests: Sender<CaptureRequest>,
    }

    impl Test {
        async fn new() -> Self {
            Self::with(Capabilities::ALL).await
        }

        /// The peer supports only this.
        async fn with(capabilities: Capabilities) -> Self {
            let backend = Some(input_capture::Backend::Dummy);
            let window = Arc::new(Mutex::new(None));
            let mut capture = InputCapture::new(backend, window.clone())
                .await
                .expect("dummy");
            let (conn, handle) = LanMouseConnection::unconnected();
            let start = Instant::now();
            let peer = conn.replace_with(handle, start, capabilities);
            capture.create(handle, Position::Left).await.unwrap();
            let mut edges = Edges::default();
            edges.add(handle, Position::Left, CaptureType::Default);
            let (event_tx, _events) = channel();
            let (_requests, request_rx) = channel();
            let mut test = Self {
                task: CaptureTask {
                    active_client: None,
                    active_since: start,
                    backend,
                    cancellation_token: CancellationToken::new(),
                    conn,
                    control: Default::default(),
                    session: None,
                    leaving: vec![],
                    next_session: 1,
                    edges,
                    routes: Default::default(),
                    arranged: Default::default(),
                    event_tx,
                    release_bind: Rc::new(RefCell::new(vec![scancode::Linux::KeyLeftCtrl])),
                    request_rx,
                    state: Default::default(),
                    window_identifier: window,
                    notify_startup: None,
                },
                capture,
                handle,
                start,
                peer,
                _events,
                _requests,
            };
            // the peer has responded, so this opens the edge
            test.heartbeat(0).await;
            test
        }

        async fn heartbeat(&mut self, ms: u32) {
            let now = self.start + MS * ms;
            self.task.heartbeat(&mut self.capture, now).await.unwrap();
        }

        async fn resend(&mut self, ms: u32) {
            let now = self.start + MS * ms;
            self.task.resend(&mut self.capture, now).await.unwrap();
        }

        async fn event(&mut self, event: CaptureEvent) {
            let event = (self.handle, event);
            let capture = &mut self.capture;
            self.task
                .handle_capture_event(capture, event)
                .await
                .unwrap();
        }

        async fn enter(&mut self) {
            self.event(CaptureEvent::Begin).await;
            assert_eq!(self.task.active_client, Some(self.handle));
            self.task.active_since = self.start;
        }

        async fn key(&mut self, state: u8) {
            let key = KeyboardEvent::Key {
                time: 0,
                key: A,
                state,
            };
            self.event(CaptureEvent::Input(Event::Keyboard(key))).await;
        }

        async fn release(&mut self) {
            self.task.release_capture(&mut self.capture).await.unwrap();
        }

        /// where the capture has put the cursor
        fn cursor(&self) -> (i32, i32) {
            let at = self.capture.crossed_at().expect("dummy");
            (at.x, at.y)
        }

        async fn reply(&mut self, message: Message) {
            let capture = &mut self.capture;
            self.task
                .handle_message(capture, self.handle, message)
                .await
                .unwrap();
        }
    }

    /// the events of all frames
    fn events(messages: &[Message]) -> Vec<Option<ProtoEvent>> {
        let frames = messages.iter().filter_map(|m| match m {
            Message::Frame(frame) => Some(frame.event),
            _ => None,
        });
        frames.collect()
    }

    #[test]
    fn scrolling_depends_on_what_the_peer_supports() {
        let scroll = |phase, dx, dy| {
            Event::Pointer(PointerEvent::Scroll(Scroll {
                phase,
                dx,
                dy,
                lines_x: dx / 8.,
                lines_y: dy / 8.,
            }))
        };
        let axis = |axis, value| {
            Event::Pointer(PointerEvent::Axis {
                time: 0,
                axis,
                value,
            })
        };
        let gesture = [
            scroll(ScrollPhase::Began, 0., 1.),
            scroll(ScrollPhase::Changed, -2., 3.),
            scroll(ScrollPhase::Ended, 0., 0.),
            scroll(ScrollPhase::MomentumBegan, 4., 0.),
        ];
        let before = [axis(0, 1.), axis(0, 3.), axis(1, -2.), axis(1, 4.)];
        for (capabilities, expected) in [
            (Capabilities::ALL, &gesture),
            // 50073f5, 7309f51 and 40c1699
            (Capabilities::SESSIONS, &before),
            // v0.11.0, v0.12.0 and b2ee547
            (Capabilities::NONE, &before),
        ] {
            run(async {
                let mut test = Test::with(capabilities).await;
                test.enter().await;
                // as if it was acknowledged
                test.task.state = State::Sending;
                received(&test.peer);
                for event in gesture {
                    test.event(CaptureEvent::Input(event)).await;
                }
                let events = received(&test.peer)
                    .into_iter()
                    .map(|message| match message {
                        Message::Frame(frame) if capabilities != Capabilities::NONE => frame.event,
                        Message::Event(event) if capabilities == Capabilities::NONE => Some(event),
                        message => panic!("{message:?}"),
                    });
                let expected = expected.iter().map(|&e| Some(ProtoEvent::Input(e)));
                assert!(events.eq(expected), "{capabilities:?}");
            });
        }
    }

    #[test]
    fn scrolling_on_windows_depends_on_what_the_peer_supports() {
        let wheel = |horizontal, delta, kind| Wheel {
            horizontal,
            delta,
            kind,
        };
        let touchpad = WheelKind::Fine { inverted: true };
        let wheels = [
            wheel(false, 120, WheelKind::Notches),
            wheel(false, 6, touchpad),
            wheel(true, 6, touchpad),
        ];
        let discrete = |axis, value| Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value });
        let fine = |dx, dy, lines_x, lines_y| {
            Event::Pointer(PointerEvent::Scroll(Scroll {
                phase: ScrollPhase::None,
                dx,
                dy,
                lines_x,
                lines_y,
            }))
        };
        let all = [
            discrete(0, -120),
            fine(0., -5., 0., -0.15),
            fine(5., 0., 0.15, 0.),
        ];
        let before = [discrete(0, -120), discrete(0, -6), discrete(1, 6)];
        let aacd1ff = Capabilities::SESSIONS | Capabilities::SCROLL;
        for (capabilities, expected) in [
            // macOS
            (Capabilities::ALL, all),
            // Linux and Windows, and 3ace091
            (aacd1ff | Capabilities::LAYOUT, before),
            (aacd1ff, before),
            // 40c1699
            (Capabilities::SESSIONS, before),
            // v0.12.0
            (Capabilities::NONE, before),
        ] {
            run(async {
                let mut test = Test::with(capabilities).await;
                test.enter().await;
                // as if it was acknowledged
                test.task.state = State::Sending;
                received(&test.peer);
                for wheel in wheels {
                    test.event(CaptureEvent::Wheel(wheel)).await;
                }
                let events = received(&test.peer).into_iter().map(|m| match m {
                    Message::Frame(frame) => frame.event,
                    Message::Event(event) => Some(event),
                    message => panic!("{message:?}"),
                });
                let expected = expected.map(|event| Some(ProtoEvent::Input(event)));
                assert!(events.eq(expected), "{capabilities:?}");
            });
        }
    }

    fn run(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(LocalSet::new().run_until(test));
    }

    #[test]
    fn old_input_is_not_sent_after_a_release_because_of_silence() {
        run(async {
            let mut test = Test::new().await;
            let mut inbox = Inbox::default();
            let mut delivered = vec![];
            test.enter().await;
            for message in received(&test.peer) {
                let Message::Frame(frame) = message else {
                    panic!("{message:?}");
                };
                let reply = inbox.receive(frame, test.start, &mut delivered);
                test.reply(reply.expect("reply")).await;
            }
            assert_eq!(delivered.len(), 1);

            // the network stops working, so this is lost
            test.key(1).await;
            test.key(0).await;
            assert_eq!(events(&received(&test.peer)).len(), 2);
            test.heartbeat(700).await;
            assert_eq!(test.task.active_client, None);

            // and works again
            let mut released = false;
            for ms in (700..1_600).step_by(100) {
                test.resend(ms).await;
                for message in received(&test.peer) {
                    match message {
                        Message::Received {
                            session,
                            sequence,
                            closed: true,
                        } => {
                            let (reply, ended) = inbox.abandoned(session, sequence);
                            released |= ended;
                            test.reply(reply).await;
                        }
                        Message::Event(ProtoEvent::Ping) => {}
                        message => panic!("sent after the release: {message:?}"),
                    }
                }
            }
            assert!(released && test.task.leaving.is_empty());
        });
    }

    #[test]
    fn end_of_a_session_is_not_sent_on_another_connection() {
        run(async {
            let mut test = Test::new().await;
            test.enter().await;
            test.key(1).await;
            test.release().await;
            assert_eq!(test.task.leaving.len(), 1);
            let peer = test.task.conn.replace(test.handle, test.start);
            // everything is due
            test.resend(600).await;
            assert_eq!(received(&peer), []);
            assert!(test.task.leaving.is_empty());
        });
    }

    #[test]
    fn session_does_not_go_on_with_another_connection() {
        run(async {
            for heartbeat in [false, true] {
                let mut test = Test::new().await;
                test.enter().await;
                let peer = test.task.conn.replace(test.handle, test.start);
                match heartbeat {
                    true => test.heartbeat(100).await,
                    false => test.key(1).await,
                }
                assert_eq!(test.task.active_client, None);
                let ping = Message::Event(ProtoEvent::Ping);
                assert!(received(&peer).iter().all(|&message| message == ping));
            }
        });
    }

    #[test]
    fn lost_input_is_repeated_before_entering_again() {
        run(async {
            let mut test = Test::new().await;
            test.enter().await;
            test.key(1).await;
            test.key(0).await;
            test.event(CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                time: 0,
                dx: 1.,
                dy: 0.,
            })))
            .await;
            test.release().await;
            let mut before = events(&received(&test.peer));
            // motion is part of the frame after it
            before.retain(Option::is_some);
            assert_eq!(before.len(), 4);

            test.enter().await;
            let after = events(&received(&test.peer));
            assert_eq!(after[..4], before);
            assert_eq!(after[4..], before[..1], "the new session");
            assert!(test.task.leaving.is_empty());
        });
    }

    /// The displays of the peer are to the left of ours, 40 further down.
    fn route() -> Route {
        let ours = [Rect::new(0, 0, 1500, 1000)];
        let theirs = [Rect::new(-50, 10, 2000, 1200)];
        let block = Rect::new(-2000, 40, 2000, 1200);
        Route {
            edge: Edge::default(),
            fallback: Some(lan_mouse_ipc::Position::Left),
            link: Some(Link::placed(&ours, &theirs, &block)),
        }
    }

    #[test]
    fn cursor_appears_at_the_matching_place_and_comes_back_there() {
        run(async {
            let mut test = Test::new().await;
            test.task.routes.insert(test.handle, route());
            test.enter().await;
            let messages = received(&test.peer);
            let [way_back, Message::Frame(enter)] = messages[..] else {
                panic!("{messages:?}");
            };
            let Message::WayBack { session, stretches } = way_back else {
                panic!("{way_back:?}");
            };
            assert_eq!(session, enter.session);
            // in the coordinates of the peer
            let stretch = Stretch {
                pos: lan_mouse_proto::Position::Right,
                from: 10,
                to: 970,
            };
            assert_eq!(stretches[..], [stretch]);
            let at = ProtoEvent::EnterAt {
                pos: lan_mouse_proto::Position::Right,
                x: 1948,
                y: 70,
            };
            assert_eq!(enter.event, Some(at));

            // it may get lost
            test.heartbeat(100).await;
            assert!(received(&test.peer).contains(&way_back));

            let leave = |session| ProtoEvent::LeaveAt {
                session,
                pos: lan_mouse_proto::Position::Right,
                x: 1949,
                y: 70,
            };
            // left over from an earlier capture
            test.reply(leave(enter.session).into()).await;
            assert_eq!(test.task.active_client, Some(test.handle));
            test.task.state = State::Sending;
            test.reply(leave(enter.session - 1).into()).await;
            assert_eq!(test.task.active_client, Some(test.handle));
            assert_eq!(test.cursor(), (0, 100));
            test.reply(leave(enter.session).into()).await;
            assert_eq!(test.task.active_client, None);
            // just inside of the edge which was crossed, at the same height
            assert_eq!(test.cursor(), (1, 100));
        });
    }

    #[test]
    fn keys_are_released_when_the_cursor_comes_back() {
        run(async {
            let mut test = Test::new().await;
            test.task.routes.insert(test.handle, route());
            test.enter().await;
            test.key(1).await;
            test.task.state = State::Sending;
            let mut inbox = Inbox::default();
            let mut delivered = vec![];
            let mut session = 0;
            for message in received(&test.peer) {
                if let Message::Frame(frame) = message {
                    session = frame.session;
                    inbox.receive(frame, test.start, &mut delivered);
                }
            }
            assert_eq!(delivered.len(), 2, "entered with a key down");
            let leave = ProtoEvent::LeaveAt {
                session,
                pos: lan_mouse_proto::Position::Right,
                x: 1949,
                y: 70,
            };
            test.reply(leave.into()).await;
            assert_eq!(test.task.active_client, None);
            delivered.clear();
            for message in received(&test.peer) {
                if let Message::Frame(frame) = message {
                    inbox.receive(frame, test.start, &mut delivered);
                }
            }
            let released = |event: &ProtoEvent| {
                let ProtoEvent::Input(Event::Keyboard(key)) = event else {
                    return false;
                };
                matches!(
                    key,
                    KeyboardEvent::Key {
                        key: A,
                        state: 0,
                        ..
                    }
                )
            };
            assert!(delivered.iter().any(|d| released(&d.event)));
            let last = delivered.last().map(|d| d.event);
            assert!(matches!(last, Some(ProtoEvent::Leave(_))), "{last:?}");
        });
    }

    #[test]
    fn cursor_of_a_peer_which_enters_at_the_same_time_is_not_kept_at_the_edge() {
        run(async {
            let mut test = Test::new().await;
            let at = Some((700, 800));
            // nothing was captured, so it is already there, or even further
            test.task.release_at(&mut test.capture, at).await.unwrap();
            assert_eq!(test.cursor(), (0, 100));
            for (at, expected) in [(None, (0, 100)), (at, (700, 800))] {
                test.enter().await;
                test.task.release_at(&mut test.capture, at).await.unwrap();
                assert_eq!(test.task.active_client, None);
                assert_eq!(test.cursor(), expected);
            }
        });
    }

    #[test]
    fn two_devices_never_enter_each_other_at_the_same_time() {
        run(async {
            let mut test = Test::new().await;
            let begin = CaptureEvent::Begin;
            let (peer, other) = ("fingerprint", "another");
            let now = Instant::now();
            // The peer has entered while the cursor crosses the edge here, or has just
            // left. An hour in the future, so that a slow test does not matter.
            let hour = MS * 3_600_000;
            test.task.control.taken(peer, now + hour);
            received(&test.peer);
            test.event(begin).await;
            assert_eq!(test.task.active_client, None);
            assert_eq!(received(&test.peer), []);
            // something else controls this device
            test.task.control = Default::default();
            test.task.control.taken(other, now + hour);
            test.event(begin).await;
            assert_eq!(test.task.active_client, Some(test.handle));
            // the peer enters nevertheless, because it did not know: this gives way
            test.task
                .release_at(&mut test.capture, Some((700, 800)))
                .await
                .unwrap();
            assert_eq!(test.task.active_client, None);

            // soon after, it can be entered again
            let control = Control::default();
            control.taken(peer, now);
            let is_taken = |ms: u32| control.is_taken(peer, now + MS * ms);
            assert!(is_taken(0) && is_taken(100) && !is_taken(200));
        });
    }

    #[test]
    fn whole_side_is_used_if_the_peer_does_not_know_places() {
        let before = Capabilities::SESSIONS | Capabilities::SCROLL;
        for (capabilities, whole) in [
            // aacd1ff
            (before, true),
            // 40c1699
            (Capabilities::SESSIONS, true),
            // b2ee547, v0.12.0 and v0.11.0
            (Capabilities::NONE, true),
            (Capabilities::ALL, false),
        ] {
            run(async {
                let mut test = Test::with(capabilities).await;
                test.task.routes.insert(test.handle, route());
                test.heartbeat(100).await;
                let edge = &test.task.arranged[&test.handle];
                assert_eq!(edge.whole.is_some(), whole, "{capabilities:?}");
                received(&test.peer);
                test.enter().await;
                let enter = ProtoEvent::Enter(lan_mouse_proto::Position::Right);
                let messages = received(&test.peer);
                let plain = messages.iter().all(|message| match message {
                    Message::Frame(frame) => frame.event == Some(enter),
                    message => *message == enter.into(),
                });
                assert_eq!(plain, whole, "{capabilities:?} {messages:?}");
            });
        }
    }
}
