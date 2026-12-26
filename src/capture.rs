use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::StreamExt;
use input_capture::{
    CaptureError, CaptureEvent, CaptureHandle, InputCapture, InputCaptureError, Position,
    WindowIdentifier,
};
use input_event::{Event, KeyboardEvent, scancode};
use lan_mouse_proto::{Capabilities, Frame, Message, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use tokio::{
    task::{JoinHandle, spawn_local},
    time::MissedTickBehavior,
};
use tokio_util::sync::CancellationToken;

use crate::{
    connect::LanMouseConnection,
    edges::{Action, Edges},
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
    /// a client was entered
    CaptureBegin(CaptureHandle),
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
    /// capture must release the mouse
    Release,
    /// add a capture client
    Create(CaptureHandle, Position, CaptureType),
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
            conn,
            outbox: None,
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

    pub(crate) fn destroy(&self, handle: CaptureHandle) {
        self.request_tx
            .send(CaptureRequest::Destroy(handle))
            .expect("channel closed");
    }

    pub(crate) fn release(&self) {
        self.request_tx
            .send(CaptureRequest::Release)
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

struct CaptureTask {
    active_client: Option<CaptureHandle>,
    /// when the active client was entered
    active_since: Instant,
    backend: Option<input_capture::Backend>,
    cancellation_token: CancellationToken,
    conn: LanMouseConnection,
    /// what the active client was sent, if it supports sessions
    outbox: Option<Outbox>,
    /// sessions whose end was not acknowledged yet
    leaving: Vec<(CaptureHandle, Outbox)>,
    next_session: u32,
    /// all captures and whether they may be used
    edges: Edges,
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
        self.leaving.retain(|&(h, _)| h != handle);
    }

    /// Tell the backend at which positions it may capture.
    fn sync_open(&self, capture: &mut InputCapture) {
        for pos in [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ] {
            capture.set_open(pos, self.edges.open_at(pos));
        }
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
                        CaptureRequest::Destroy(h) => self.remove_capture(h),
                        CaptureRequest::Release | CaptureRequest::Probe(_) => {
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
                _ = heartbeat.tick() => self.heartbeat(capture).await?,
                event = capture.next() => match event {
                    Some(event) => self.handle_capture_event(capture, event?).await?,
                    None => return Ok(()),
                },
                (handle, message) = self.conn.recv() => {
                    self.handle_message(capture, handle, message).await?
                },
                _ = sleep_until(resend) => self.resend(capture).await?,
                e = self.request_rx.recv() => match e.expect("channel closed") {
                    CaptureRequest::Reenable => { /* already active */ },
                    CaptureRequest::Release => self.release_capture(capture).await?,
                    CaptureRequest::Create(h, p, t) => {
                        self.edges.add(h, p, t);
                        capture.create(h, p).await?;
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
            self.leaving.retain_mut(|(h, outbox)| {
                *h != handle || outbox.handle_reply(session, sequence, closed) != Reply::Closed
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
                let outbox = self.outbox.as_mut();
                match outbox.map(|o| o.handle_reply(session, sequence, closed)) {
                    Some(Reply::Entered) => {
                        log::info!("client {handle} acknowledged the connection!");
                        self.state = State::Sending;
                    }
                    Some(Reply::Closed) => {
                        log::warn!(
                            "releasing capture: client {handle} does not take input anymore"
                        );
                        self.release_capture_with(capture, false).await?;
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
            _ => {}
        }
        Ok(())
    }

    /// when input has to be sent again
    fn next_resend(&self) -> Option<Instant> {
        let leaving = self.leaving.iter().map(|(_, outbox)| outbox);
        let outboxes = self.outbox.iter().chain(leaving);
        outboxes.filter_map(Outbox::due).min()
    }

    async fn resend(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        let now = Instant::now();
        for (handle, mut outbox) in std::mem::take(&mut self.leaving) {
            // the client releases everything on its own if this fails
            let sent = match outbox.resend(now) {
                Ok(frames) => self.send_frames(frames, handle).await,
                Err(GaveUp) => false,
            };
            if sent {
                self.leaving.push((handle, outbox));
            } else {
                log::debug!("client {handle} did not acknowledge the end of a capture");
            }
        }
        let Some((handle, outbox)) = self.active_client.zip(self.outbox.as_mut()) else {
            return Ok(());
        };
        let sent = match outbox.resend(now) {
            Ok(frames) => self.send_frames(frames, handle).await,
            Err(GaveUp) => false,
        };
        if !sent {
            log::warn!("releasing capture: client {handle} does not receive input");
            return self.release_failed(capture, handle).await;
        }
        Ok(())
    }

    /// Returns whether all of them were sent.
    async fn send_frames(&self, frames: Vec<Frame>, handle: CaptureHandle) -> bool {
        for frame in frames {
            if let Err(e) = self.conn.send(Message::Frame(frame), handle).await {
                log::debug!("failed to send to client {handle}: {e}");
                return false;
            }
        }
        true
    }

    async fn heartbeat(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        let now = Instant::now();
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
                self.release_capture(capture).await?;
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
        self.sync_open(capture);
        // Not earlier, so that nothing is captured before the edges are closed
        // when we continue after having been stopped.
        capture.renew_lease();

        let Some(handle) = self.active_client else {
            return Ok(());
        };
        let held = self.outbox.as_ref().map(Outbox::held);
        for message in [Some(ProtoEvent::Ping.into()), held].into_iter().flatten() {
            if let Err(e) = self.conn.send(message, handle).await {
                log::warn!("releasing capture: {e}");
                return self.release_failed(capture, handle).await;
            }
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

        if event == CaptureEvent::Crossed {
            self.crossed_closed(pos);
            return Ok(());
        }

        // Backends which do not know about closed edges capture there as well,
        // and any backend may have done so just before the edge was closed.
        if event == CaptureEvent::Begin && !self.edges.open_at(pos) {
            self.crossed_closed(pos);
            return self.release_capture(capture).await;
        }

        // enter only capture (for incoming connections)
        if !self.edges.is_outgoing(handle) {
            if event == CaptureEvent::Begin {
                self.event_tx
                    .send(ICaptureEvent::CaptureBegin(handle))
                    .expect("channel closed");
            }
            // we dont care about other events from incoming handles
            return Ok(());
        }

        let opposite_pos = to_proto_pos(pos.opposite());

        let sessions = self
            .conn
            .capabilities(handle)
            .contains(Capabilities::SESSIONS);
        let (now, clock) = (Instant::now(), latency::clock_micros());
        let mut entered = None;
        let message = match event {
            CaptureEvent::Released | CaptureEvent::Crossed => unreachable!("handled above"),
            CaptureEvent::Begin if sessions => {
                let session = self.next_session;
                self.next_session += 1;
                let (outbox, frame) = Outbox::enter(session, opposite_pos, now, clock);
                entered = Some(outbox);
                Message::Frame(frame)
            }
            CaptureEvent::Begin => ProtoEvent::Enter(opposite_pos).into(),
            // left over from a capture which was released in the meantime
            CaptureEvent::Input(_) if self.active_client != Some(handle) => return Ok(()),
            CaptureEvent::Input(e) => match (&mut self.outbox, self.state) {
                // `Enter` is sent again until it is received, and before the input
                (Some(outbox), _) => match outbox.input(e, now, clock) {
                    Some(frame) => Message::Frame(frame),
                    None => return Ok(()),
                },
                // connection not acknowledged, repeat `Enter` event
                (None, State::WaitingForAck) => ProtoEvent::Enter(opposite_pos).into(),
                (None, State::Sending) => ProtoEvent::Input(e).into(),
            },
        };

        if let Err(e) = self.conn.send(message, handle).await {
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
            self.leaving.retain(|&(h, _)| h != handle);
            self.outbox = entered;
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

    /// The user pushed against an edge at which nothing may be captured.
    fn crossed_closed(&mut self, pos: Position) {
        let (incoming, unreachable) = self.edges.crossed_closed(pos, Instant::now());
        for handle in incoming {
            self.event_tx
                .send(ICaptureEvent::CaptureBegin(handle))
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
        self.release_capture_with(capture, false).await
    }

    async fn release_capture(&mut self, capture: &mut InputCapture) -> Result<(), CaptureError> {
        self.release_capture_with(capture, true).await
    }

    async fn release_capture_with(
        &mut self,
        capture: &mut InputCapture,
        notify_peer: bool,
    ) -> Result<(), CaptureError> {
        let outbox = self.outbox.take();
        // If we have an active client, notify them we're leaving
        if let Some(handle) = self.active_client.take() {
            // Surface the leave to the service layer so it can fire
            // the per-client leave_hook. Sent before the network
            // teardown below so we never race against the peer
            // disappearing.
            self.event_tx
                .send(ICaptureEvent::ClientLeft(handle))
                .expect("channel closed");
            if !notify_peer {
                capture.take_pressed_keys();
                return capture.release().await;
            }
            if let Some(mut outbox) = outbox {
                // This releases what is held. Repeated in the background until
                // the client has received it, local input does not wait for that.
                capture.take_pressed_keys();
                log::info!("sending Leave event to client {handle}");
                let frames = outbox.leave(Instant::now(), latency::clock_micros());
                if self.send_frames(frames, handle).await {
                    self.leaving.push((handle, outbox));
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

fn to_capture_pos(pos: lan_mouse_ipc::Position) -> input_capture::Position {
    match pos {
        lan_mouse_ipc::Position::Left => input_capture::Position::Left,
        lan_mouse_ipc::Position::Right => input_capture::Position::Right,
        lan_mouse_ipc::Position::Top => input_capture::Position::Top,
        lan_mouse_ipc::Position::Bottom => input_capture::Position::Bottom,
    }
}

fn to_proto_pos(pos: input_capture::Position) -> lan_mouse_proto::Position {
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
