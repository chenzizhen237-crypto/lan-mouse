use crate::{
    arrangement::{self, Peer, Put, Route, Side},
    capture::{Capture, CaptureType, ICaptureEvent},
    client::ClientManager,
    config::{Config, ConfigClient},
    connect::LanMouseConnection,
    control::Control,
    crypto,
    dns::{DnsEvent, DnsResolver},
    emulation::{Emulation, EmulationEvent},
    listen::{LanMouseListener, ListenerCreationError},
};
use futures::StreamExt;
use input_event::scancode;
use lan_mouse_ipc::{
    AsyncFrontendListener, ClientHandle, FrontendEvent, FrontendRequest, IpcError,
    IpcListenerCreationError, MIN_RELEASE_BIND_KEYS, Position, Status,
    layout::{ASSUMED_SIZE, Point, Rect, valid_point},
};
use local_channel::mpsc::{Receiver, channel};
use log;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{process::Command, signal, sync::Notify, time::MissedTickBehavior};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error(transparent)]
    IpcListen(#[from] IpcListenerCreationError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    ListenError(#[from] ListenerCreationError),
    #[error("failed to load certificate: `{0}`")]
    Certificate(#[from] crypto::Error),
}

pub struct Service {
    /// configuration
    config: Config,
    /// input capture
    capture: Capture,
    /// input emulation
    emulation: Emulation,
    /// dns resolver
    resolver: DnsResolver,
    /// frontend listener
    frontend_listener: AsyncFrontendListener,
    /// authorized public key sha256 fingerprints
    authorized_keys: Arc<RwLock<HashMap<String, String>>>,
    /// (outgoing) client information
    client_manager: ClientManager,
    /// current port
    port: u16,
    /// the public key fingerprint for (D)TLS
    public_key_fingerprint: String,
    /// notify for pending frontend events
    frontend_event_pending: Notify,
    /// frontend events queued for sending
    pending_frontend_events: VecDeque<FrontendEvent>,
    /// status of input capture (enabled / disabled)
    capture_status: Status,
    /// status of input emulation (enabled / disabled)
    emulation_status: Status,
    /// keep track of registered connections to avoid duplicate barriers
    incoming_conns: HashSet<SocketAddr>,
    /// map from capture handle to connection info
    incoming_conn_info: HashMap<ClientHandle, Incoming>,
    next_trigger_handle: u64,
    /// fingerprints of peers we refused to connect to
    rejected_peers: Receiver<String>,
    capture_window_id: Arc<Mutex<Option<input_capture::WindowIdentifier>>>,
    emulation_window_id: Arc<Mutex<Option<input_emulation::WindowIdentifier>>>,
    /// triggered once the frontend reported its window id (or that it has none);
    /// a token instead of `Notify` so the signal is not lost if it arrives early
    notify_window_id: Option<CancellationToken>,
    /// the client that currently receives our input
    active_client: Option<ClientHandle>,
    /// our displays, empty if they are not known
    displays: Vec<Rect>,
    /// what the capture was told about each of its edges
    routes: HashMap<ClientHandle, Route>,
    /// what peers have told about their displays
    unsaved: Unsaved,
}

#[derive(Debug)]
struct Incoming {
    fingerprint: String,
    addr: SocketAddr,
    pos: Position,
    /// it controls this device
    entered: bool,
    /// where the cursor leads back, empty if it did not tell
    way_back: Vec<Side>,
}

/// how long to wait for the frontend to report its window identifier
/// before starting input capture / emulation without one
const WINDOW_ID_TIMEOUT: Duration = Duration::from_secs(5);

/// how often to look for changed displays, here and on other devices
const DISPLAYS_INTERVAL: Duration = Duration::from_millis(500);

/// How long the displays of the clients have to stay the same before they are saved,
/// and how often that happens at most. Peers decide when they change.
const STABLE: Duration = Duration::from_secs(5);
const MIN_SAVE_INTERVAL: Duration = Duration::from_secs(60);

/// when to save what peers have changed
#[derive(Default)]
struct Unsaved {
    changed: Option<Instant>,
    saved: Option<Instant>,
}

impl Unsaved {
    fn change(&mut self, now: Instant) {
        self.changed = Some(now);
    }

    /// Whether to save now, which is only said once.
    fn due(&mut self, now: Instant) -> bool {
        let over = |since: Instant, time| now.saturating_duration_since(since) >= time;
        let due = self.changed.is_some_and(|changed| over(changed, STABLE))
            && self
                .saved
                .is_none_or(|saved| over(saved, MIN_SAVE_INTERVAL));
        if due {
            self.changed = None;
            self.saved = Some(now);
        }
        due
    }
}

/// `None` if there is no portal backend that could make use of the identifier
fn to_emulation_window_id(
    handle: Option<lan_mouse_ipc::WindowIdentifier>,
) -> Option<input_emulation::WindowIdentifier> {
    #[cfg(any(libei_emulation, rdp_emulation))]
    return handle.map(|handle| match handle {
        lan_mouse_ipc::WindowIdentifier::Wayland(handle) => {
            input_emulation::WindowIdentifier::Wayland(handle)
        }
        lan_mouse_ipc::WindowIdentifier::X11(xid) => {
            input_emulation::WindowIdentifier::X11(xid.into())
        }
    });
    #[cfg(not(any(libei_emulation, rdp_emulation)))]
    handle.and(None)
}

/// `None` if there is no portal backend that could make use of the identifier
fn to_capture_window_id(
    handle: Option<lan_mouse_ipc::WindowIdentifier>,
) -> Option<input_capture::WindowIdentifier> {
    #[cfg(libei_capture)]
    return handle.map(|handle| match handle {
        lan_mouse_ipc::WindowIdentifier::Wayland(handle) => {
            input_capture::WindowIdentifier::Wayland(handle)
        }
        lan_mouse_ipc::WindowIdentifier::X11(xid) => {
            input_capture::WindowIdentifier::X11(xid.into())
        }
    });
    #[cfg(not(libei_capture))]
    handle.and(None)
}

impl Service {
    pub async fn new(config: Config) -> Result<Self, ServiceError> {
        let client_manager = ClientManager::default();
        for client in config.clients() {
            client_manager.add_with_config(client);
        }

        // load certificate
        let cert = crypto::load_or_generate_key_and_cert(config.cert_path())?;
        let public_key_fingerprint = crypto::certificate_fingerprint(&cert);

        // create frontend communication adapter, exit if already running
        let frontend_listener = AsyncFrontendListener::new().await?;

        let authorized_keys = Arc::new(RwLock::new(config.authorized_fingerprints()));
        // listener + connection
        let listener =
            LanMouseListener::new(config.port(), cert.clone(), authorized_keys.clone()).await?;
        let (rejected_tx, rejected_peers) = channel();
        let conn = LanMouseConnection::new(
            cert.clone(),
            client_manager.clone(),
            authorized_keys.clone(),
            rejected_tx,
        );

        // input capture + emulation
        let capture_backend = config.capture_backend().map(|b| b.into());
        let capture_window_id = Arc::new(Mutex::new(None));
        let emulation_window_id = Arc::new(Mutex::new(None));
        let notify_window_id = config.wait_for_window().then(CancellationToken::new);
        if let Some(startup) = notify_window_id.clone() {
            // fallback in case the frontend never reports a window id (e.g. it crashed)
            tokio::task::spawn_local(async move {
                tokio::select! {
                    _ = startup.cancelled() => {}
                    _ = tokio::time::sleep(WINDOW_ID_TIMEOUT) => {
                        log::warn!("no window identifier received after {WINDOW_ID_TIMEOUT:?}, starting without");
                        startup.cancel();
                    }
                }
            });
        }
        let control = Control::default();
        let capture = Capture::new(
            capture_backend,
            conn,
            control.clone(),
            config.release_bind(),
            Arc::clone(&capture_window_id),
            notify_window_id.clone(),
        );
        let emulation_backend = config.emulation_backend().map(|b| b.into());
        let emulation = Emulation::new(
            emulation_backend,
            listener,
            control,
            Arc::clone(&emulation_window_id),
            notify_window_id.clone(),
        );

        // create dns resolver
        let resolver = DnsResolver::new()?;

        let port = config.port();
        let service = Self {
            config,
            capture,
            emulation,
            frontend_listener,
            resolver,
            authorized_keys,
            public_key_fingerprint,
            client_manager,
            frontend_event_pending: Default::default(),
            port,
            pending_frontend_events: Default::default(),
            capture_status: Default::default(),
            emulation_status: Default::default(),
            incoming_conn_info: Default::default(),
            incoming_conns: Default::default(),
            next_trigger_handle: 0,
            rejected_peers,
            capture_window_id,
            emulation_window_id,
            notify_window_id,
            active_client: None,
            displays: vec![],
            routes: Default::default(),
            unsaved: Default::default(),
        };
        Ok(service)
    }

    pub async fn run(&mut self) -> Result<(), ServiceError> {
        self.check_displays();
        let active = self.client_manager.active_clients();
        for handle in active.iter() {
            // small hack: `activate_client()` checks, if the client
            // is already active in client_manager and does not create a
            // capture barrier in that case so we have to deactivate it first
            self.client_manager.deactivate_client(*handle);
        }

        for handle in active {
            self.activate_client(handle);
        }
        self.place_displaced();

        #[cfg(windows)]
        let close_requested = crate::close_request::listen()?;
        // other systems send signals
        #[cfg(not(windows))]
        let close_requested = CancellationToken::new();

        let mut check_displays = tokio::time::interval(DISPLAYS_INTERVAL);
        check_displays.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            // whatever has happened, this only does something if it matters
            self.arrange();
            tokio::select! {
                _ = check_displays.tick() => self.check_displays(),
                request = self.frontend_listener.next() => self.handle_frontend_request(request),
                _ = self.frontend_event_pending.notified() => self.handle_frontend_pending().await,
                event = self.emulation.event() => self.handle_emulation_event(event),
                event = self.capture.event() => self.handle_capture_event(event),
                event = self.resolver.event() => self.handle_resolver_event(event),
                Some(fingerprint) = self.rejected_peers.recv() => {
                    self.notify_frontend(FrontendEvent::ConnectionAttempt { fingerprint });
                }
                _ = self.config.changed() => self.handle_config_change(),
                r = signal::ctrl_c() => break r.expect("failed to wait for CTRL+C"),
                _ = close_requested.cancelled() => {
                    log::info!("asked to exit by the system");
                    break;
                }
            }
        }

        log::info!("terminating service ...");
        log::debug!("terminating capture ...");
        self.capture.terminate().await;
        log::debug!("terminating emulation ...");
        self.emulation.terminate().await;
        log::debug!("terminating dns resolver ...");
        self.resolver.terminate().await;
        if self.unsaved.changed.is_some() {
            self.save_config();
        }
        self.config.flush();

        Ok(())
    }

    fn handle_frontend_request(&mut self, request: Option<Result<FrontendRequest, IpcError>>) {
        let request = match request.expect("frontend listener closed") {
            Ok(r) => r,
            Err(e) => return log::error!("error receiving request: {e}"),
        };
        match request {
            FrontendRequest::Activate(handle, active) => {
                self.set_client_active(handle, active);
                self.save_config();
            }
            FrontendRequest::AuthorizeKey(desc, fp) => {
                self.add_authorized_key(desc, fp);
                self.save_config();
            }
            FrontendRequest::ChangePort(port) => self.change_port(port),
            FrontendRequest::Create => {
                self.add_client();
                self.save_config();
            }
            FrontendRequest::Delete(handle) => {
                let existed = self.client_manager.get_state(handle).is_some();
                self.remove_client(handle);
                if existed && self.client_manager.clients().is_empty() {
                    self.config.clear_clients();
                }
                self.save_config();
            }
            FrontendRequest::EnableCapture => self.capture.reenable(),
            FrontendRequest::EnableEmulation => self.emulation.reenable(),
            FrontendRequest::Enumerate() => self.enumerate(),
            FrontendRequest::UpdateFixIps(handle, fix_ips) => {
                self.update_fix_ips(handle, fix_ips);
                self.save_config();
            }
            FrontendRequest::UpdateHostname(handle, host) => {
                self.update_hostname(handle, host);
                self.save_config();
            }
            FrontendRequest::UpdatePort(handle, port) => {
                self.update_port(handle, port);
                self.save_config();
            }
            FrontendRequest::UpdatePosition(handle, pos) => {
                self.update_pos(handle, pos);
                self.save_config();
            }
            FrontendRequest::UpdatePlace(handle, place) => {
                self.update_place(handle, place);
                self.save_config();
            }
            FrontendRequest::ResolveDns(handle) => self.resolve(handle),
            FrontendRequest::Sync => self.sync_frontend(),
            FrontendRequest::RemoveAuthorizedKey(key) => {
                self.remove_authorized_key(key);
                self.save_config();
            }
            FrontendRequest::UpdateEnterHook(handle, enter_hook) => {
                self.update_enter_hook(handle, enter_hook)
            }
            FrontendRequest::UpdateLeaveHook(handle, leave_hook) => {
                self.update_leave_hook(handle, leave_hook)
            }
            FrontendRequest::SaveConfiguration => self.save_config(),
            FrontendRequest::WindowIdentifier(handle) => {
                log::info!("window identifier: {handle:?}");
                self.update_window_identifier(handle);
            }
            // the listener remembers which connection asked for it
            FrontendRequest::WatchControl => self.notify_control(),
            FrontendRequest::ReleaseCapture => self.capture.release(None),
            FrontendRequest::SetReleaseBind(keys) => self.set_release_bind(keys),
        }
    }

    /// tells frontends that asked for it who has the input and how to get it back
    fn notify_control(&mut self) {
        self.notify_frontend(FrontendEvent::ActiveClient(self.active_client));
        let release_bind = self.config.release_bind();
        let release_bind = release_bind.into_iter().map(|key| key as u32).collect();
        self.notify_frontend(FrontendEvent::ReleaseBind(release_bind));
        self.notify_frontend(FrontendEvent::Displays(self.displays.clone()));
    }

    /// Look for changes of our displays and those of the clients.
    fn check_displays(&mut self) {
        let displays = arrangement::our_displays();
        // there may be none for a moment while they are reconfigured
        if !displays.is_empty() && displays != self.displays {
            log::info!("{} displays", displays.len());
            self.displays.clone_from(&displays);
            self.emulation.set_displays(displays.clone());
            self.notify_frontend(FrontendEvent::Displays(displays));
        }
        for handle in self.client_manager.take_resized() {
            // it is needed when the client is offline
            self.unsaved.change(Instant::now());
            self.broadcast_client(handle);
        }
        if self.unsaved.due(Instant::now()) {
            self.save_config();
        }
    }

    /// Our displays. Without knowing them, only the side of a client has a meaning.
    fn screens(&self) -> Vec<Rect> {
        match self.displays[..] {
            [] => vec![Rect::new(0, 0, ASSUMED_SIZE.0, ASSUMED_SIZE.1)],
            _ => self.displays.clone(),
        }
    }

    /// Tell the capture where the clients are, as far as it does not know yet.
    fn arrange(&mut self) {
        let mut clients = self.client_manager.get_client_states();
        for (handle, room) in arrangement::grow(&self.screens(), &mut clients) {
            self.client_manager.set_room(handle, room);
            self.unsaved.change(Instant::now());
            self.broadcast_client(handle);
        }
        let incoming = self.incoming_conn_info.iter();
        let peers = incoming.map(|(&handle, incoming)| Peer {
            handle,
            client: self.client_manager.get_client(incoming.addr),
            entered: incoming.entered,
            way_back: &incoming.way_back,
            pos: incoming.pos,
        });
        let peers: Vec<_> = peers.collect();
        for (handle, route) in arrangement::routes(&self.displays, &clients, &peers) {
            if self.routes.get(&handle) != Some(&route) {
                self.capture.arrange(handle, route.clone());
                self.routes.insert(handle, route);
            }
        }
    }

    fn create_capture(&mut self, handle: ClientHandle, pos: Position, capture_type: CaptureType) {
        self.routes.remove(&handle);
        self.capture.create(handle, pos, capture_type);
    }

    fn destroy_capture(&mut self, handle: ClientHandle) {
        self.routes.remove(&handle);
        self.capture.destroy(handle);
    }

    fn incoming(&mut self, addr: SocketAddr) -> Option<&mut Incoming> {
        self.incoming_conn_info
            .values_mut()
            .find(|i| i.addr == addr)
    }

    fn set_release_bind(&mut self, keys: Vec<u32>) {
        match parse_release_bind(&keys) {
            Ok(release_bind) => {
                self.config.set_release_bind(release_bind.clone());
                self.capture.set_release_bind(release_bind);
                self.save_config();
            }
            Err(e) => {
                log::warn!("rejecting release bind {keys:?}: {e}");
                self.notify_frontend(FrontendEvent::Error(e));
            }
        }
        self.notify_control();
    }

    fn update_window_identifier(&self, handle: Option<lan_mouse_ipc::WindowIdentifier>) {
        // `None` clears a previous identifier, e.g. when the frontend window was closed
        // and its handle is no longer valid
        *self.capture_window_id.lock().unwrap() = to_capture_window_id(handle.clone());
        *self.emulation_window_id.lock().unwrap() = to_emulation_window_id(handle);
        // release capture / emulation even if no identifier is available
        if let Some(ref startup) = self.notify_window_id {
            startup.cancel();
        }
    }

    fn save_config(&mut self) {
        let clients = self.client_manager.clients();
        let clients = clients
            .into_iter()
            .map(|(c, s)| ConfigClient {
                ips: HashSet::from_iter(c.fix_ips),
                hostname: c.hostname,
                port: c.port,
                pos: c.pos,
                active: s.active,
                enter_hook: c.cmd,
                leave_hook: c.leave_cmd,
                place: c.place,
                displays: s.displays,
                room: s.room,
            })
            .collect();
        self.config.set_clients(clients);
        let authorized_keys = self.authorized_keys.read().expect("lock").clone();
        self.config.set_authorized_keys(authorized_keys);
        self.config.write_back();
    }

    fn handle_config_change(&mut self) {
        for h in self.client_manager.registered_clients() {
            self.remove_client(h);
        }
        for c in self.config.clients() {
            let handle = self.client_manager.add_with_config(c);
            log::info!("added client {handle}");
            let (c, s) = self.client_manager.get_state(handle).unwrap();
            if s.active {
                self.client_manager.deactivate_client(handle);
                self.activate_client(handle);
            }
            self.notify_frontend(FrontendEvent::Created(handle, c, s));
        }
        self.place_displaced();
        let release_bind = self.config.release_bind();
        self.capture.set_release_bind(release_bind);
        let authorized_keys = self.config.authorized_fingerprints();
        self.authorized_keys
            .write()
            .unwrap()
            .clone_from(&authorized_keys);
        self.sync_frontend();
    }

    async fn handle_frontend_pending(&mut self) {
        while let Some(event) = self.pending_frontend_events.pop_front() {
            self.frontend_listener.broadcast(event).await;
        }
    }

    fn handle_emulation_event(&mut self, event: EmulationEvent) {
        match event {
            EmulationEvent::ConnectionAttempt { fingerprint } => {
                self.notify_frontend(FrontendEvent::ConnectionAttempt { fingerprint });
            }
            EmulationEvent::Entered {
                addr,
                pos,
                fingerprint,
            } => {
                // check if already registered
                if !self.incoming_conns.contains(&addr) {
                    self.add_incoming(addr, pos, fingerprint.clone());
                    self.notify_frontend(FrontendEvent::DeviceEntered {
                        fingerprint,
                        addr,
                        pos,
                    });
                } else {
                    self.update_incoming(addr, pos, fingerprint);
                }
            }
            EmulationEvent::WayBack { addr, way_back } => {
                if let Some(incoming) = self.incoming(addr) {
                    incoming.way_back = way_back;
                }
            }
            EmulationEvent::Left { addr } => {
                if let Some(incoming) = self.incoming(addr) {
                    incoming.entered = false;
                }
            }
            EmulationEvent::Controls { addr } => {
                if let Some(incoming) = self.incoming(addr) {
                    incoming.entered = true;
                }
            }
            EmulationEvent::Disconnected { addr } => {
                if let Some(addr) = self.remove_incoming(addr) {
                    self.notify_frontend(FrontendEvent::IncomingDisconnected(addr));
                }
            }
            EmulationEvent::PortChanged(port) => match port {
                Ok(port) => {
                    let changed = self.port != port;
                    self.port = port;
                    self.notify_frontend(FrontendEvent::PortChanged(port, None));
                    // keep a port set in the window across restarts
                    if changed {
                        self.config.set_port(port);
                        self.save_config();
                    }
                }
                Err(e) => self
                    .notify_frontend(FrontendEvent::PortChanged(self.port, Some(format!("{e}")))),
            },
            EmulationEvent::EmulationDisabled => {
                self.emulation_status = Status::Disabled;
                self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
            }
            EmulationEvent::EmulationEnabled => {
                self.emulation_status = Status::Enabled;
                self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
            }
            EmulationEvent::ReleaseNotify { at } => {
                // it comes from the peer
                let ours = |&(x, y): &(i32, i32)| {
                    let point = Rect::new(x, y, 1, 1);
                    self.displays.iter().any(|d| d.overlaps(&point))
                };
                self.capture.release(at.filter(ours));
            }
            EmulationEvent::Connected { addr, fingerprint } => {
                // it is back, so do not wait until it is looked for again
                if let Some(handle) = self.client_manager.get_client(addr) {
                    self.capture.probe(handle);
                }
                self.notify_frontend(FrontendEvent::DeviceConnected { addr, fingerprint });
            }
            EmulationEvent::PeerHello { addr, commit } => {
                // Map the peer's source addr back to its client handle
                // and stamp the commit. Skip if we don't have an
                // outgoing client configured for this peer (incoming-
                // only setup) — there's nowhere to display the version
                // in that case anyway.
                if let Some(handle) = self.client_manager.get_client(addr) {
                    self.client_manager.set_peer_commit(handle, Some(commit));
                    self.broadcast_client(handle);
                }
            }
        }
    }

    fn handle_capture_event(&mut self, event: ICaptureEvent) {
        match event {
            ICaptureEvent::CaptureBegin(handle, at) => {
                // we entered the capture zone for an incoming connection
                // => notify it that its capture should be released
                if let Some(incoming) = self.incoming_conn_info.get(&handle) {
                    self.emulation.send_leave_event(incoming.addr, at);
                }
            }
            ICaptureEvent::CaptureDisabled => {
                self.capture_status = Status::Disabled;
                self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
            }
            ICaptureEvent::CaptureEnabled => {
                self.capture_status = Status::Enabled;
                self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
            }
            ICaptureEvent::ClientEntered(handle) => {
                log::info!("entering client {handle} ...");
                self.active_client = Some(handle);
                self.notify_control();
                self.spawn_hook_command(handle, HookKind::Enter);
            }
            ICaptureEvent::NeedsAddress(handle) => {
                // the startup lookup may have failed (e.g. network / mDNS
                // not ready yet) => retry instead of staying unreachable
                if let Some((_, s)) = self.client_manager.get_state(handle) {
                    if s.ips.is_empty() && !s.resolving {
                        self.resolve(handle);
                    }
                }
            }
            ICaptureEvent::Error(e) => self.notify_frontend(FrontendEvent::Error(e)),
            ICaptureEvent::ClientLeft(handle) => {
                log::info!("leaving client {handle} ...");
                if self.active_client == Some(handle) {
                    self.active_client = None;
                    self.notify_control();
                }
                self.spawn_hook_command(handle, HookKind::Leave);
            }
        }
    }

    fn handle_resolver_event(&mut self, event: DnsEvent) {
        let handle = match event {
            DnsEvent::Resolving(handle) => {
                self.client_manager.set_resolving(handle, true);
                handle
            }
            DnsEvent::Resolved(handle, hostname, ips) => {
                self.client_manager.set_resolving(handle, false);
                if let Err(e) = &ips {
                    log::warn!("could not resolve {hostname}: {e}");
                }
                let ips = ips.unwrap_or_default();
                self.client_manager.set_dns_ips(handle, ips);
                handle
            }
        };
        self.broadcast_client(handle);
    }

    fn resolve(&self, handle: ClientHandle) {
        if let Some(hostname) = self.client_manager.get_hostname(handle) {
            self.resolver.resolve(handle, hostname);
        }
    }

    fn sync_frontend(&mut self) {
        self.enumerate();
        self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
        self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
        self.notify_frontend(FrontendEvent::PortChanged(self.port, None));
        self.notify_frontend(FrontendEvent::PublicKeyFingerprint(
            self.public_key_fingerprint.clone(),
        ));
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
        self.notify_control();
    }

    const ENTER_HANDLE_BEGIN: u64 = u64::MAX / 2 + 1;

    fn add_incoming(&mut self, addr: SocketAddr, pos: Position, fingerprint: String) {
        let handle = Self::ENTER_HANDLE_BEGIN + self.next_trigger_handle;
        self.next_trigger_handle += 1;
        self.create_capture(handle, pos, CaptureType::EnterOnly);
        self.incoming_conns.insert(addr);
        self.incoming_conn_info.insert(
            handle,
            Incoming {
                fingerprint,
                addr,
                pos,
                entered: true,
                way_back: vec![],
            },
        );
    }

    fn update_incoming(&mut self, addr: SocketAddr, pos: Position, fingerprint: String) {
        let incoming = self
            .incoming_conn_info
            .iter_mut()
            .find(|(_, i)| i.addr == addr)
            .map(|(_, i)| i)
            .expect("no such client");
        incoming.entered = true;
        incoming.way_back.clear();
        let mut changed = false;
        if incoming.fingerprint != fingerprint {
            incoming.fingerprint = fingerprint.clone();
            changed = true;
        }
        if incoming.pos != pos {
            incoming.pos = pos;
            changed = true;
        }
        if changed {
            self.remove_incoming(addr);
            self.add_incoming(addr, pos, fingerprint.clone());
            self.notify_frontend(FrontendEvent::IncomingDisconnected(addr));
            self.notify_frontend(FrontendEvent::DeviceEntered {
                fingerprint,
                addr,
                pos,
            });
        }
    }

    fn remove_incoming(&mut self, addr: SocketAddr) -> Option<SocketAddr> {
        let handle = self
            .incoming_conn_info
            .iter()
            .find(|(_, incoming)| incoming.addr == addr)
            .map(|(k, _)| *k)?;
        self.destroy_capture(handle);
        self.incoming_conns.remove(&addr);
        self.incoming_conn_info
            .remove(&handle)
            .map(|incoming| incoming.addr)
    }

    fn notify_frontend(&mut self, event: FrontendEvent) {
        self.pending_frontend_events.push_back(event);
        self.frontend_event_pending.notify_one();
    }

    fn add_authorized_key(&mut self, desc: String, fp: String) {
        self.authorized_keys.write().expect("lock").insert(fp, desc);
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
    }

    fn remove_authorized_key(&mut self, fp: String) {
        self.authorized_keys.write().expect("lock").remove(&fp);
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
    }

    fn enumerate(&mut self) {
        let clients = self.client_manager.get_client_states();
        self.notify_frontend(FrontendEvent::Enumerate(clients));
    }

    fn add_client(&mut self) {
        let handle = self.client_manager.add_client();
        log::info!("added client {handle}");
        let (c, s) = self.client_manager.get_state(handle).unwrap();
        self.notify_frontend(FrontendEvent::Created(handle, c, s));
    }

    fn set_client_active(&mut self, handle: ClientHandle, active: bool) {
        if active {
            self.activate_client(handle);
            self.place_displaced();
        } else {
            self.deactivate_client(handle);
        }
    }

    fn deactivate_client(&mut self, handle: ClientHandle) {
        log::debug!("deactivating client {handle}");
        if self.client_manager.deactivate_client(handle) {
            self.destroy_capture(handle);
            self.broadcast_client(handle);
            log::info!("deactivated client {handle}");
        }
    }

    fn activate_client(&mut self, handle: ClientHandle) {
        log::debug!("activating client {handle}");

        /* resolve dns on activate */
        self.resolve(handle);

        let Some(pos) = self.client_manager.get_pos(handle) else {
            return;
        };

        /* If only whole sides lead to clients, there can be one on each of them:
         * deactivate potential other client at this position */
        if self.displays.is_empty() {
            if let Some(other) = self.client_manager.client_at(pos) {
                if other != handle {
                    self.deactivate_client(other);
                }
            }
        }

        /* activate the client */
        if self.client_manager.activate_client(handle) {
            /* notify capture and frontends */
            self.create_capture(handle, pos, CaptureType::Default);
            self.broadcast_client(handle);
            log::info!("activated client {handle} ({pos})");
        }
    }

    fn change_port(&mut self, port: u16) {
        if port == 0 {
            // binding to port 0 would listen on a random port chosen by the OS
            log::warn!("rejecting invalid listen port 0");
            self.notify_frontend(FrontendEvent::PortChanged(
                self.port,
                Some("port 0 is not a valid listen port".into()),
            ));
        } else if self.port != port {
            self.emulation.request_port_change(port);
        } else {
            self.notify_frontend(FrontendEvent::PortChanged(self.port, None));
        }
    }

    fn remove_client(&mut self, handle: ClientHandle) {
        if self
            .client_manager
            .remove_client(handle)
            .map(|(_, s)| s.active)
            .unwrap_or(false)
        {
            self.destroy_capture(handle);
        }
        self.notify_frontend(FrontendEvent::Deleted(handle));
    }

    fn update_fix_ips(&mut self, handle: ClientHandle, fix_ips: Vec<IpAddr>) {
        self.client_manager.set_fix_ips(handle, fix_ips);
        self.broadcast_client(handle);
    }

    fn update_hostname(&mut self, handle: ClientHandle, hostname: Option<String>) {
        log::info!("hostname changed: {hostname:?}");
        if self.client_manager.set_hostname(handle, hostname.clone()) {
            self.resolve(handle);
        }
        self.broadcast_client(handle);
    }

    fn update_port(&mut self, handle: ClientHandle, port: u16) {
        self.client_manager.set_port(handle, port);
        self.broadcast_client(handle);
    }

    /// Frontends which do not know about places choose a side. If it is another one, the
    /// client has no place anymore, and otherwise it keeps that.
    fn update_pos(&mut self, handle: ClientHandle, pos: Position) {
        if self.client_manager.get_pos(handle) != Some(pos) {
            self.client_manager.set_place(handle, None);
        }
        // update state in event input emulator & input capture
        if self.client_manager.set_pos(handle, pos) {
            self.deactivate_client(handle);
            self.activate_client(handle);
            self.place_displaced();
        }
        self.broadcast_client(handle);
    }

    fn update_place(&mut self, handle: ClientHandle, place: Point) {
        let clients = self.client_manager.get_client_states();
        let put = valid_point(place)
            .then(|| arrangement::put(&self.screens(), &clients, handle, place))
            .flatten();
        match put {
            Some(Put { pos, .. }) if self.displays.is_empty() => self.update_pos(handle, pos),
            Some(put) => self.put_client(handle, put),
            None => self.broadcast_client(handle),
        }
    }

    fn put_client(&mut self, handle: ClientHandle, Put { place, pos, rooms }: Put) {
        for (other, room) in rooms {
            if self.client_manager.set_room(other, room) && other != handle {
                self.broadcast_client(other);
            }
        }
        // The capture finds out in `arrange`. It must not be created again for this,
        // because that would end the connection.
        self.client_manager.set_place(handle, Some(place));
        self.client_manager.set_pos(handle, pos);
        self.broadcast_client(handle);
    }

    /// Clients were switched on. If another one does not fit on its side anymore, it
    /// stays reachable where it is shown now. Without knowing our displays, there is
    /// only one client on each side.
    fn place_displaced(&mut self) {
        if self.displays.is_empty() {
            return;
        }
        let clients = self.client_manager.get_client_states();
        for (handle, put) in arrangement::displaced(&self.displays, &clients) {
            log::info!("no space for client {handle} on its side ({})", put.pos);
            self.put_client(handle, put);
        }
    }

    fn update_enter_hook(&mut self, handle: ClientHandle, enter_hook: Option<String>) {
        self.client_manager.set_enter_hook(handle, enter_hook);
        self.broadcast_client(handle);
    }

    fn update_leave_hook(&mut self, handle: ClientHandle, leave_hook: Option<String>) {
        self.client_manager.set_leave_hook(handle, leave_hook);
        self.broadcast_client(handle);
    }

    fn broadcast_client(&mut self, handle: ClientHandle) {
        let event = self
            .client_manager
            .get_state(handle)
            .map(|(c, s)| FrontendEvent::State(handle, c, s))
            .unwrap_or(FrontendEvent::NoSuchClient(handle));
        self.notify_frontend(event);
    }

    fn spawn_hook_command(&self, handle: ClientHandle, kind: HookKind) {
        let cmd = match kind {
            HookKind::Enter => self.client_manager.get_enter_cmd(handle),
            HookKind::Leave => self.client_manager.get_leave_cmd(handle),
        };
        let Some(cmd) = cmd else { return };
        tokio::task::spawn_local(async move {
            log::info!("spawning {kind} hook for client {handle}");
            let mut command = Command::new("sh");
            command.arg("-c").arg(cmd.as_str());
            // without a console to share, the shell would open its own window
            #[cfg(windows)]
            if !crate::logging::has_stderr() {
                command.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
            }
            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("could not execute {kind} hook for client {handle}: {e}");
                    return;
                }
            };
            match child.wait().await {
                Ok(s) => {
                    if s.success() {
                        log::info!("{kind} hook for client {handle} ({cmd}) exited successfully");
                    } else {
                        log::warn!("{kind} hook for client {handle} ({cmd}) exited with {s}");
                    }
                }
                Err(e) => log::warn!("{kind} hook for client {handle} ({cmd}): {e}"),
            }
        });
    }
}

fn parse_release_bind(keys: &[u32]) -> Result<Vec<scancode::Linux>, String> {
    let mut release_bind = Vec::new();
    for &key in keys {
        let key = match scancode::Linux::try_from(key) {
            Ok(scancode::Linux::KeyReserved | scancode::Linux::Invalid) | Err(_) => {
                return Err(format!("unknown key code {key}"));
            }
            Ok(key) => key,
        };
        if !release_bind.contains(&key) {
            release_bind.push(key);
        }
    }
    if release_bind.len() < MIN_RELEASE_BIND_KEYS {
        return Err(format!(
            "the release bind needs at least {MIN_RELEASE_BIND_KEYS} different keys"
        ));
    }
    Ok(release_bind)
}

#[derive(Clone, Copy, Debug)]
enum HookKind {
    Enter,
    Leave,
}

impl std::fmt::Display for HookKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HookKind::Enter => f.write_str("enter"),
            HookKind::Leave => f.write_str("leave"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scancode::Linux::{KeyA, KeyLeftCtrl};

    #[test]
    fn changes_of_peers_are_saved_rarely() {
        let start = Instant::now();
        let mut unsaved = Unsaved::default();
        let mut saves = vec![];
        for second in 0..200 {
            let now = start + Duration::from_secs(second);
            // it alternates for a while, and then only from time to time
            if (10..30).contains(&second) || matches!(second, 40 | 50 | 120) {
                unsaved.change(now);
            }
            if unsaved.due(now) {
                saves.push(second);
            }
        }
        assert_eq!(saves, [34, 94, 154]);
        assert!(unsaved.changed.is_none());
    }

    #[test]
    fn release_bind_needs_two_different_known_keys() {
        let (ctrl, a) = (KeyLeftCtrl as u32, KeyA as u32);
        assert_eq!(parse_release_bind(&[ctrl, a]), Ok(vec![KeyLeftCtrl, KeyA]));
        assert_eq!(
            parse_release_bind(&[ctrl, a, ctrl]),
            Ok(vec![KeyLeftCtrl, KeyA])
        );
        assert!(parse_release_bind(&[]).is_err());
        assert!(parse_release_bind(&[ctrl]).is_err());
        assert!(parse_release_bind(&[ctrl, ctrl]).is_err());
        assert!(parse_release_bind(&[ctrl, u32::MAX]).is_err());
        assert!(parse_release_bind(&[ctrl, 0]).is_err());
    }
}
