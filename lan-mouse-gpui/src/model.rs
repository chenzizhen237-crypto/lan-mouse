//! The state behind the window. Everything here works without a window: events
//! of the service change the state, and actions of the user are turned into
//! requests to the service.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, FrontendEvent, FrontendRequest, Position,
    layout::{self, ASSUMED_SIZE, Block, Point, Rect},
};

use crate::{
    release_bind::Recorder,
    validate::{self, Address, InputError},
};

/// how long to wait for capture and emulation to start before reporting them
const START_GRACE: Duration = Duration::from_secs(3);
/// how long the service may be missing before this is mentioned
const CONNECT_GRACE: Duration = Duration::from_secs(2);
/// How long to wait for the service before it is considered stopped. This is
/// longer than the watchdog waits before it starts a new one.
const RESTART_TIME: Duration = Duration::from_secs(15);
/// how far an arrow key moves a device
const NUDGE: i32 = 40;
/// how long a peer the user did not trust is not asked about again
const DISMISS_TIME: Duration = Duration::from_secs(60);

/// The background service as seen by the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    /// not reachable (yet) since
    Connecting(Instant),
    Connected,
    Stopped(Stop),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    /// it did not come back, for whatever reason
    Gone,
    /// it froze repeatedly, so the watchdog does not start it again
    Frozen,
}

/// Who has the keyboard and mouse.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Control {
    /// the service does not report it
    #[default]
    Unknown,
    Local,
    Device(ClientHandle),
}

/// Why a device cannot be reached. The current events only prove
/// [`Failure::PeerNotTrusted`]; the others are for ZZ-541.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Failure {
    /// the peer rejected the certificate of this device
    #[cfg_attr(not(feature = "demo"), allow(dead_code))]
    NotTrustedByPeer,
    /// this device rejected the certificate of the peer
    PeerNotTrusted { fingerprint: String },
    /// nothing answers at the address
    #[allow(dead_code)]
    NoAnswer,
}

/// Facts the service does not provide. They stay hidden while they are `None`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Extra {
    pub latency_ms: Option<u32>,
    pub system: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub config: ClientConfig,
    pub state: ClientState,
    pub failure: Option<Failure>,
    pub extra: Extra,
    /// The connection was there in the previous update already. Whether the
    /// peer accepts input is only known shortly after connecting.
    settled: bool,
    moving: Option<Moving>,
}

/// The user has moved a device, but the service has not answered to all of it yet.
#[derive(Clone, Debug)]
struct Moving {
    /// what was requested, the oldest first
    requested: VecDeque<Point>,
    /// what the service has last said
    told: (Option<Point>, Position),
    /// since when nothing is requested anymore, as far as `tick` knows
    since: Option<Instant>,
}

/// after this, what the service has last said counts
const ANSWER_TIME: Duration = Duration::from_secs(2);

impl Device {
    pub fn new(config: ClientConfig, state: ClientState) -> Self {
        Self {
            config,
            state,
            failure: None,
            extra: Default::default(),
            settled: false,
            moving: None,
        }
    }

    fn update(&mut self, mut config: ClientConfig, state: ClientState) {
        self.settled = self.connected() && state.active_addr == self.state.active_addr;
        if self.is_older(&config) {
            config.place = self.config.place;
            config.pos = self.config.pos;
        } else {
            self.moving = None;
        }
        self.config = config;
        self.state = state;
        if self.connected() {
            self.failure = None;
        }
    }

    /// Whether the service had not seen the last request yet when it sent this.
    fn is_older(&mut self, config: &ClientConfig) -> bool {
        let Some(moving) = &mut self.moving else {
            return false;
        };
        let answered = moving
            .requested
            .iter()
            .position(|place| Some(*place) == config.place);
        let older = match answered {
            Some(i) => {
                moving.requested.drain(..=i);
                !moving.requested.is_empty()
            }
            // Something else has changed. If it is another place, the service knows
            // better.
            None => moving.told.0 == config.place,
        };
        moving.told = (config.place, config.pos);
        older
    }

    fn move_to(&mut self, place: Point, pos: Position) {
        let told = (self.config.place, self.config.pos);
        let moving = self.moving.get_or_insert_with(|| Moving {
            requested: Default::default(),
            told,
            since: None,
        });
        moving.requested.push_back(place);
        moving.since = None;
        self.config.place = Some(place);
        self.config.pos = pos;
    }

    fn tick(&mut self, now: Instant) {
        let Some(moving) = &mut self.moving else {
            return;
        };
        let since = *moving.since.get_or_insert(now);
        if now.saturating_duration_since(since) >= ANSWER_TIME {
            (self.config.place, self.config.pos) = moving.told;
            self.moving = None;
        }
    }

    pub fn connected(&self) -> bool {
        self.state.active_addr.is_some()
    }

    /// connected, but the peer does not accept input
    fn blocked(&self) -> bool {
        self.connected() && self.settled && !self.state.alive
    }

    /// The addresses it is looked for at, the one in use first.
    pub fn ips(&self) -> Vec<IpAddr> {
        let mut ips: Vec<IpAddr> = self.state.ips.iter().copied().collect();
        ips.sort();
        if let Some(active) = self.state.active_addr {
            ips.retain(|ip| *ip != active.ip());
            ips.insert(0, active.ip());
        }
        ips
    }

    /// The host name or addresses as entered by the user.
    pub fn address(&self) -> String {
        match &self.config.hostname {
            Some(host) => host.clone(),
            None => {
                let ips: Vec<_> = self.config.fix_ips.iter().map(IpAddr::to_string).collect();
                ips.join(", ")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// switched off by the user
    Off,
    /// the service is not running
    Stopped,
    /// has the keyboard and mouse
    Here,
    Connected,
    /// looking up the host name
    Resolving,
    /// The service only connects when the cursor gets there, so this is not
    /// an error.
    NotConnected,
    NoAddress,
    /// connected, but it does not accept input
    Blocked,
    NotTrustedByPeer,
    PeerNotTrusted,
    NoAnswer,
}

impl Status {
    pub fn is_error(self) -> bool {
        matches!(
            self,
            Self::NoAddress
                | Self::Blocked
                | Self::NotTrustedByPeer
                | Self::PeerNotTrusted
                | Self::NoAnswer
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckKind {
    Address,
    Running,
    Trust,
    Permission,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckResult {
    Good,
    Bad,
    /// nothing is known about it
    Unchecked,
}

/// One line of the connection check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Check {
    pub kind: CheckKind,
    pub result: CheckResult,
}

/// Whether the peer runs the same build.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeerVersion {
    Same,
    Other(String),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Page {
    #[default]
    Desk,
    Settings,
}

/// What the window shows below the title bar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    /// waiting for the service for the first time
    Starting,
    Permissions,
    NoDevices,
    Desk,
    Settings,
}

/// Something that keeps sharing from working, shown above the desk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    ServiceStopped(Stop),
    /// it may come back by itself
    ServiceMissing,
    CaptureOff,
    EmulationOff,
    BothOff,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Permissions {
    pub accessibility: bool,
    pub input_monitoring: bool,
}

/// A device found on the network. Empty until discovery exists (ZZ-540).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Nearby {
    pub name: String,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Dialog {
    AddDevice,
    /// Decide about a peer that was rejected. `name` is a suggestion.
    TrustPeer {
        fingerprint: String,
        name: String,
    },
    /// enter the fingerprint of a peer by hand
    AddFingerprint,
    /// Compare numbers on both devices. Only the demo opens it (ZZ-540).
    #[cfg_attr(not(feature = "demo"), allow(dead_code))]
    PairingCode {
        name: String,
        code: String,
    },
    ReleaseBind(Recorder),
    Port,
    RemoveDevice(ClientHandle),
    RemoveTrusted(String),
}

/// A short message about something that happened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Toast {
    /// text of the service, which is not translated
    Error(String),
    PortChanged(u16),
    PortFailed(String),
    PeerConnected(String),
    PeerEntered(String),
    PeerDisconnected(String),
    /// another device was switched off, as only one can be on at a side
    SwitchedOff(String),
    /// all sides are taken by devices that are on
    AddedSwitchedOff,
    Trusted(String),
}

/// What an event asks the application to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    Request(FrontendRequest),
    Toast(Toast),
    /// the user has to decide something: bring up the window
    ShowWindow,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NewDevice {
    address: Address,
    port: u16,
}

#[derive(Debug)]
pub struct Model {
    local_commit: [u8; 8],
    pub local_name: String,
    pub version: String,
    pub service: Service,
    /// the list of devices is known
    synced: bool,
    pub devices: BTreeMap<ClientHandle, Device>,
    /// The displays of this device, empty if the service does not know them. Then
    /// there are only whole sides, with one device that is on at each.
    displays: Vec<Rect>,
    selected: Option<ClientHandle>,
    pub control: Control,
    /// `None` if the service does not report it
    pub release_bind: Option<Vec<u32>>,
    pub port: Option<u16>,
    /// description of each trusted fingerprint
    pub trusted: BTreeMap<String, String>,
    pub fingerprint: Option<String>,
    capture: Option<bool>,
    emulation: Option<bool>,
    /// since when capture or emulation is off
    off_since: Option<Instant>,
    /// `None` on systems that do not have them
    pub permissions: Option<Permissions>,
    pub page: Page,
    pub advanced: bool,
    pub dialog: Option<Dialog>,
    pub nearby: Vec<Nearby>,
    adding: Option<NewDevice>,
    /// certificate seen at an address
    peers: HashMap<IpAddr, String>,
    /// rejected peers the user has not decided about
    undecided: VecDeque<String>,
    dismissed: HashMap<String, Instant>,
    /// the last peer that was rejected and is still not trusted
    pub last_rejected: Option<String>,
}

impl Model {
    pub fn new(local_name: String, version: String, local_commit: [u8; 8], now: Instant) -> Self {
        Self {
            local_commit,
            local_name,
            version,
            service: Service::Connecting(now),
            synced: false,
            devices: Default::default(),
            displays: vec![],
            selected: None,
            control: Default::default(),
            release_bind: None,
            port: None,
            trusted: Default::default(),
            fingerprint: None,
            capture: None,
            emulation: None,
            off_since: None,
            permissions: None,
            page: Default::default(),
            advanced: false,
            dialog: None,
            nearby: vec![],
            adding: None,
            peers: Default::default(),
            undecided: Default::default(),
            dismissed: Default::default(),
            last_rejected: None,
        }
    }

    // ---- the service ----

    /// The service accepted the connection. It sends its state by itself.
    pub fn service_connected(&mut self) -> Vec<Effect> {
        self.service = Service::Connected;
        // a new service numbers the devices anew
        for handle in self.devices.keys().copied().collect::<Vec<_>>() {
            self.remove_device(handle);
        }
        self.synced = false;
        [
            // The service waits for this before it starts capturing. There is
            // no window handle that a portal could use.
            FrontendRequest::WindowIdentifier(None),
            FrontendRequest::WatchControl,
        ]
        .map(Effect::Request)
        .into()
    }

    /// The connection is gone, and with it everything that was only true for
    /// the running service. The devices stay visible.
    pub fn service_lost(&mut self, now: Instant) {
        if !matches!(self.service, Service::Stopped(_)) {
            self.service = Service::Connecting(now);
        }
        self.control = Control::Unknown;
        self.capture = None;
        self.emulation = None;
        self.off_since = None;
        self.adding = None;
        for device in self.devices.values_mut() {
            device.state.active_addr = None;
            device.state.resolving = false;
        }
    }

    /// The service will not come back by itself.
    pub fn service_stopped(&mut self, why: Stop, now: Instant) {
        self.service_lost(now);
        self.service = Service::Stopped(why);
    }

    /// To be called from time to time.
    pub fn tick(&mut self, now: Instant) {
        for device in self.devices.values_mut() {
            device.tick(now);
        }
        match self.service {
            Service::Connecting(since) if now.saturating_duration_since(since) >= RESTART_TIME => {
                self.service_stopped(Stop::Gone, now);
            }
            _ => {}
        }
    }

    /// The user asked to start the service again.
    pub fn service_restarting(&mut self, now: Instant) {
        self.service = Service::Connecting(now);
    }

    pub fn apply(&mut self, event: FrontendEvent, now: Instant) -> Vec<Effect> {
        let mut effects = vec![];
        match event {
            FrontendEvent::Created(handle, config, state) => {
                let is_new = config.hostname.is_none() && config.fix_ips.is_empty();
                self.update_device(handle, config, state);
                if let Some(device) = is_new.then(|| self.adding.take()).flatten() {
                    effects = self.set_up_new_device(handle, device);
                }
            }
            FrontendEvent::State(handle, config, state) => {
                self.update_device(handle, config, state);
            }
            FrontendEvent::NoSuchClient(handle) | FrontendEvent::Deleted(handle) => {
                self.remove_device(handle);
            }
            FrontendEvent::Enumerate(clients) => {
                self.synced = true;
                let handles: Vec<_> = clients.iter().map(|(handle, ..)| *handle).collect();
                let gone: Vec<_> = self.devices.keys().copied().collect();
                for handle in gone.into_iter().filter(|h| !handles.contains(h)) {
                    self.remove_device(handle);
                }
                for (handle, config, state) in clients {
                    self.update_device(handle, config, state);
                }
            }
            FrontendEvent::PortChanged(port, error) => {
                let changed = self.port.replace(port).is_some_and(|old| old != port);
                match error {
                    Some(e) => effects.push(Effect::Toast(Toast::PortFailed(e))),
                    None if changed => effects.push(Effect::Toast(Toast::PortChanged(port))),
                    None => {}
                }
            }
            FrontendEvent::Error(e) => effects.push(Effect::Toast(Toast::Error(e))),
            FrontendEvent::CaptureStatus(status) => {
                self.capture = Some(status.into());
                self.update_off_since(now);
            }
            FrontendEvent::EmulationStatus(status) => {
                self.emulation = Some(status.into());
                self.update_off_since(now);
            }
            FrontendEvent::AuthorizedUpdated(keys) => {
                self.trusted = keys.into_iter().collect();
                self.forget_decided();
            }
            FrontendEvent::PublicKeyFingerprint(fingerprint) => {
                self.fingerprint = Some(fingerprint);
            }
            FrontendEvent::DeviceConnected { addr, fingerprint } => {
                self.peers.insert(addr.ip(), fingerprint);
                effects.push(Effect::Toast(Toast::PeerConnected(self.peer_name(addr))));
            }
            FrontendEvent::DeviceEntered {
                fingerprint, addr, ..
            } => {
                self.peers.insert(addr.ip(), fingerprint);
                effects.push(Effect::Toast(Toast::PeerEntered(self.peer_name(addr))));
            }
            FrontendEvent::IncomingDisconnected(addr) => {
                effects.push(Effect::Toast(Toast::PeerDisconnected(self.peer_name(addr))));
            }
            FrontendEvent::ConnectionAttempt { fingerprint } => {
                effects.extend(self.peer_rejected(fingerprint, now));
            }
            FrontendEvent::ActiveClient(handle) => {
                self.control = handle.map_or(Control::Local, Control::Device);
            }
            FrontendEvent::ReleaseBind(keys) => self.release_bind = Some(keys),
            FrontendEvent::Displays(displays) => self.displays = displays,
        }
        effects
    }

    fn update_device(&mut self, handle: ClientHandle, config: ClientConfig, state: ClientState) {
        match self.devices.get_mut(&handle) {
            Some(device) => device.update(config, state),
            None => {
                self.devices.insert(handle, Device::new(config, state));
            }
        }
    }

    fn remove_device(&mut self, handle: ClientHandle) {
        self.devices.remove(&handle);
        if self.selected == Some(handle) {
            self.selected = None;
            self.advanced = false;
        }
        if self.control == Control::Device(handle) {
            self.control = Control::Unknown;
        }
        if self.dialog == Some(Dialog::RemoveDevice(handle)) {
            self.close_dialog(None);
        }
    }

    fn update_off_since(&mut self, now: Instant) {
        if self.capture == Some(false) || self.emulation == Some(false) {
            self.off_since.get_or_insert(now);
        } else {
            self.off_since = None;
        }
    }

    // ---- trust ----

    fn peer_rejected(&mut self, fingerprint: String, now: Instant) -> Option<Effect> {
        if self.trusted.contains_key(&fingerprint) {
            return None;
        }
        self.last_rejected = Some(fingerprint.clone());
        for device in self.devices.values_mut() {
            let known = |ip| self.peers.get(ip) == Some(&fingerprint);
            if !device.connected() && device.state.ips.iter().any(known) {
                device.failure = Some(Failure::PeerNotTrusted {
                    fingerprint: fingerprint.clone(),
                });
            }
        }
        let dismissed = |at: &Instant| now.saturating_duration_since(*at) < DISMISS_TIME;
        let shown = matches!(&self.dialog,
            Some(Dialog::TrustPeer { fingerprint: shown, .. }) if *shown == fingerprint);
        if shown
            || self.undecided.contains(&fingerprint)
            || self.dismissed.get(&fingerprint).is_some_and(dismissed)
        {
            return None;
        }
        self.undecided.push_back(fingerprint);
        self.ask_about_next_peer().then_some(Effect::ShowWindow)
    }

    /// Never replaces a dialog the user is working on.
    fn ask_about_next_peer(&mut self) -> bool {
        if self.dialog.is_some() {
            return false;
        }
        let Some(fingerprint) = self.undecided.pop_front() else {
            return false;
        };
        self.review_peer(fingerprint);
        true
    }

    /// Asks whether to trust a peer that was rejected.
    pub fn review_peer(&mut self, fingerprint: String) {
        self.undecided.retain(|f| *f != fingerprint);
        let name = self
            .devices
            .iter()
            .find(|(_, device)| {
                let known = |ip| self.peers.get(ip) == Some(&fingerprint);
                device.state.ips.iter().any(known)
            })
            .map(|(&handle, _)| self.name(handle))
            .unwrap_or_default();
        self.dialog = Some(Dialog::TrustPeer { fingerprint, name });
    }

    fn forget_decided(&mut self) {
        let trusted = &self.trusted;
        self.undecided.retain(|f| !trusted.contains_key(f));
        if self
            .last_rejected
            .as_ref()
            .is_some_and(|f| trusted.contains_key(f))
        {
            self.last_rejected = None;
        }
        for device in self.devices.values_mut() {
            if matches!(&device.failure,
                Some(Failure::PeerNotTrusted { fingerprint }) if trusted.contains_key(fingerprint))
            {
                device.failure = None;
            }
        }
        let decided = match &self.dialog {
            Some(Dialog::TrustPeer { fingerprint, .. }) => trusted.contains_key(fingerprint),
            Some(Dialog::RemoveTrusted(fingerprint)) => !trusted.contains_key(fingerprint),
            _ => false,
        };
        if decided {
            self.close_dialog(None);
        }
    }

    /// `fingerprint` and `name` are what the user entered or confirmed.
    pub fn trust(&mut self, fingerprint: &str, name: &str) -> Result<Vec<Effect>, InputError> {
        let fingerprint = validate::fingerprint(fingerprint, self.fingerprint.as_deref())?;
        let name = validate::name(name)?;
        self.undecided.retain(|f| *f != fingerprint);
        self.close_dialog(None);
        Ok(vec![
            Effect::Request(FrontendRequest::AuthorizeKey(name.clone(), fingerprint)),
            Effect::Toast(Toast::Trusted(name)),
        ])
    }

    // ---- dialogs ----

    /// Closes the dialog without doing what it offers. `now` is given if the
    /// user decided so.
    pub fn close_dialog(&mut self, now: Option<Instant>) {
        if let (Some(Dialog::TrustPeer { fingerprint, .. }), Some(now)) = (self.dialog.take(), now)
        {
            self.dismissed.insert(fingerprint, now);
        }
        self.ask_about_next_peer();
    }

    pub fn record_release_bind(&mut self) {
        let current = self.release_bind.clone().unwrap_or_default();
        self.dialog = Some(Dialog::ReleaseBind(Recorder::new(current)));
    }

    pub fn save_release_bind(&mut self) -> Vec<Effect> {
        let Some(Dialog::ReleaseBind(recorder)) = &self.dialog else {
            return vec![];
        };
        if !recorder.can_save() {
            return vec![];
        }
        let keys = recorder.combination().to_vec();
        self.close_dialog(None);
        vec![Effect::Request(FrontendRequest::SetReleaseBind(keys))]
    }

    pub fn change_port(&mut self, port: &str) -> Result<Vec<Effect>, InputError> {
        let port = validate::port(port)?;
        self.close_dialog(None);
        Ok(match self.port {
            Some(current) if current == port => vec![],
            _ => vec![Effect::Request(FrontendRequest::ChangePort(port))],
        })
    }

    // ---- devices ----

    /// The device whose details are shown.
    pub fn selected(&self) -> Option<ClientHandle> {
        self.selected.or_else(|| {
            let on = self.devices.iter().find(|(_, d)| d.state.active);
            on.or(self.devices.iter().next()).map(|(&h, _)| h)
        })
    }

    pub fn select(&mut self, handle: ClientHandle) {
        if self.selected() != Some(handle) {
            self.advanced = false;
        }
        self.selected = Some(handle);
    }

    /// The host name without domain, the name of its certificate, or the address.
    pub fn name(&self, handle: ClientHandle) -> String {
        let Some(device) = self.devices.get(&handle) else {
            return String::new();
        };
        if let Some(host) = &device.config.hostname {
            return host.split('.').next().unwrap_or(host).to_owned();
        }
        let ips = device.ips();
        let trusted = |ip| self.peers.get(ip).and_then(|f| self.trusted.get(f));
        match ips.iter().find_map(trusted) {
            Some(name) if !name.is_empty() => name.clone(),
            _ => device.address(),
        }
    }

    fn peer_name(&self, addr: SocketAddr) -> String {
        let device = self
            .devices
            .iter()
            .find(|(_, device)| device.state.ips.contains(&addr.ip()))
            .map(|(&handle, _)| self.name(handle));
        let trusted = || self.trusted.get(self.peers.get(&addr.ip())?).cloned();
        device
            .or_else(trusted)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| addr.ip().to_string())
    }

    pub fn status(&self, handle: ClientHandle) -> Status {
        let Some(device) = self.devices.get(&handle) else {
            return Status::Off;
        };
        if self.service != Service::Connected {
            return Status::Stopped;
        }
        if !device.state.active {
            return Status::Off;
        }
        if self.control == Control::Device(handle) {
            return Status::Here;
        }
        if device.blocked() {
            return Status::Blocked;
        }
        if device.connected() {
            return Status::Connected;
        }
        if device.state.resolving {
            return Status::Resolving;
        }
        if device.state.ips.is_empty() {
            return Status::NoAddress;
        }
        match device.failure {
            Some(Failure::NotTrustedByPeer) => Status::NotTrustedByPeer,
            Some(Failure::PeerNotTrusted { .. }) => Status::PeerNotTrusted,
            Some(Failure::NoAnswer) => Status::NoAnswer,
            None => Status::NotConnected,
        }
    }

    /// What is known about each step of connecting to a device.
    pub fn checks(&self, handle: ClientHandle) -> [Check; 4] {
        use CheckResult::*;
        let status = self.status(handle);
        let device = self.devices.get(&handle);
        let connected = device.is_some_and(Device::connected);
        let has_address = device.is_some_and(|device| !device.state.ips.is_empty());
        let address = match status {
            Status::NoAddress => Bad,
            _ if has_address || connected => Good,
            _ => Unchecked,
        };
        // a peer has to answer before anyone can reject a certificate
        let running = match status {
            _ if connected => Good,
            Status::NotTrustedByPeer | Status::PeerNotTrusted => Good,
            Status::NoAnswer => Bad,
            _ => Unchecked,
        };
        // both sides check the certificate before the connection exists
        let trust = match status {
            _ if connected => Good,
            Status::NotTrustedByPeer | Status::PeerNotTrusted => Bad,
            _ => Unchecked,
        };
        let permission = match status {
            Status::Blocked => Bad,
            _ if connected && device.is_some_and(|device| device.state.alive) => Good,
            _ => Unchecked,
        };
        let check = |kind, result| Check { kind, result };
        [
            check(CheckKind::Address, address),
            check(CheckKind::Running, running),
            check(CheckKind::Trust, trust),
            check(CheckKind::Permission, permission),
        ]
    }

    pub fn peer_version(&self, handle: ClientHandle) -> Option<PeerVersion> {
        let commit = self.devices.get(&handle)?.state.peer_commit?;
        Some(if commit == self.local_commit {
            PeerVersion::Same
        } else {
            PeerVersion::Other(String::from_utf8_lossy(&commit).into_owned())
        })
    }

    // ---- the arrangement ----

    /// The displays of this device, or one of the usual shape if they are not known.
    pub fn screens(&self) -> Vec<Rect> {
        match self.displays[..] {
            [] => vec![Rect::new(0, 0, ASSUMED_SIZE.0, ASSUMED_SIZE.1)],
            _ => self.displays.clone(),
        }
    }

    /// Where the devices stand. The service comes to the same result.
    pub fn arrangement(&self) -> BTreeMap<ClientHandle, Rect> {
        self.arrange(|_, device| device.config.pos)
    }

    fn arrange(
        &self,
        side: impl Fn(ClientHandle, &Device) -> Position,
    ) -> BTreeMap<ClientHandle, Rect> {
        let mut blocks = self.blocks();
        for (block, (&handle, device)) in blocks.iter_mut().zip(&self.devices) {
            block.side = side(handle, device);
        }
        let places = layout::arrange(&self.screens(), &blocks);
        self.devices.keys().copied().zip(places).collect()
    }

    fn blocks(&self) -> Vec<Block> {
        let devices = self.devices.values();
        devices.map(|d| Block::of(&d.config, &d.state)).collect()
    }

    pub fn side(&self, place: &Rect) -> Position {
        layout::side_of(&self.screens(), place)
    }

    /// Whether a device is reached from anywhere on its side: nobody has placed it,
    /// or the service does not know the displays on both ends.
    pub fn whole_side(&self, handle: ClientHandle) -> bool {
        self.displays.is_empty()
            || self.devices.get(&handle).is_none_or(|device| {
                device.config.place.is_none() || device.state.displays.is_empty()
            })
    }

    /// Where a device ends up if it is dropped at `wish`. Within `pull`, it is
    /// aligned with something else.
    pub fn landing(&self, handle: ClientHandle, wish: Point, pull: i32) -> Option<Rect> {
        let mut others = self.arrangement();
        others.remove(&handle)?;
        let device = &self.devices[&handle];
        let size = Block::of(&device.config, &device.state).size;
        if self.displays.is_empty() {
            let side = self.side(&layout::snap(&self.screens(), &[], size, wish, 0));
            let moved = self.sides_after(handle, side);
            let side = |h, device: &Device| {
                let moved = moved.iter().find(|(moved, _)| *moved == h);
                moved.map_or(device.config.pos, |(_, side)| *side)
            };
            return self.arrange(side).remove(&handle);
        }
        let others: Vec<_> = others.into_values().collect();
        Some(layout::snap(&self.screens(), &others, size, wish, pull))
    }

    /// Puts a device where [`Self::landing`] says.
    pub fn put_device(&mut self, handle: ClientHandle, place: Rect) -> Vec<Effect> {
        let pos = self.side(&place);
        if self.displays.is_empty() {
            return self.move_device(handle, pos);
        }
        if self.service != Service::Connected || self.arrangement().get(&handle) == Some(&place) {
            return vec![];
        }
        let Some(i) = self.devices.keys().position(|&h| h == handle) else {
            return vec![];
        };
        // do not wait for the answer, so that it does not jump back until then
        let mut blocks = self.blocks();
        layout::put(&self.displays, &mut blocks, i, place.origin());
        for (device, block) in self.devices.values_mut().zip(blocks) {
            device.state.room = Some(block.room);
        }
        if let Some(device) = self.devices.get_mut(&handle) {
            device.move_to(place.origin(), pos);
        }
        let request = FrontendRequest::UpdatePlace(handle, place.origin());
        vec![Effect::Request(request)]
    }

    /// Moves a device a bit, around corners and past others if necessary.
    pub fn nudge_device(&mut self, handle: ClientHandle, to: Position) -> Vec<Effect> {
        if self.displays.is_empty() {
            return self.move_device(handle, to);
        }
        let mut others = self.arrangement();
        let Some(place) = others.remove(&handle) else {
            return vec![];
        };
        let others: Vec<_> = others.into_values().collect();
        let place = layout::nudge(&self.displays, &others, place, to, NUDGE);
        self.put_device(handle, place)
    }

    /// The device that is switched on at a side. The service allows one.
    fn active_at(&self, pos: Position, except: ClientHandle) -> Option<ClientHandle> {
        self.devices
            .iter()
            .find(|(&h, d)| h != except && d.state.active && d.config.pos == pos)
            .map(|(&h, _)| h)
    }

    /// The new sides if a device is moved. If both devices are on, the one that is
    /// there takes the place of the moved one; the service would switch it off.
    fn sides_after(&self, handle: ClientHandle, pos: Position) -> Vec<(ClientHandle, Position)> {
        let device = self.devices.get(&handle);
        let swapped = device
            .filter(|device| device.state.active && device.config.pos != pos)
            .and_then(|device| Some((self.active_at(pos, handle)?, device.config.pos)));
        swapped.into_iter().chain([(handle, pos)]).collect()
    }

    /// Moves a device to another side, if there are only sides.
    fn move_device(&mut self, handle: ClientHandle, pos: Position) -> Vec<Effect> {
        let Some(device) = self.devices.get(&handle) else {
            return vec![];
        };
        if device.config.pos == pos || self.service != Service::Connected {
            return vec![];
        }
        let sides = self.sides_after(handle, pos);
        let mut requests: Vec<_> = sides
            .iter()
            .map(|&(handle, pos)| FrontendRequest::UpdatePosition(handle, pos))
            .collect();
        if sides.len() > 1 {
            // the first one has switched off the moved device, which was still there
            requests.push(FrontendRequest::Activate(handle, true));
        }
        requests.into_iter().map(Effect::Request).collect()
    }

    pub fn set_active(&mut self, handle: ClientHandle, active: bool) -> Vec<Effect> {
        let Some(device) = self.devices.get(&handle) else {
            return vec![];
        };
        let mut effects = vec![Effect::Request(FrontendRequest::Activate(handle, active))];
        if active && self.displays.is_empty() {
            if let Some(other) = self.active_at(device.config.pos, handle) {
                effects.push(Effect::Toast(Toast::SwitchedOff(self.name(other))));
            }
        }
        effects
    }

    pub fn add_device(&mut self, address: &str, port: &str) -> Result<Vec<Effect>, InputError> {
        let address = validate::address(address)?;
        let port = validate::port(port)?;
        self.adding = Some(NewDevice { address, port });
        self.close_dialog(None);
        // the service answers with a new, empty device
        Ok(vec![Effect::Request(FrontendRequest::Create)])
    }

    fn set_up_new_device(&mut self, handle: ClientHandle, device: NewDevice) -> Vec<Effect> {
        use Position::*;
        self.select(handle);
        self.page = Page::Desk;
        let mut effects = vec![
            Effect::Request(match device.address {
                Address::Host(host) => FrontendRequest::UpdateHostname(handle, Some(host)),
                Address::Ips(ips) => FrontendRequest::UpdateFixIps(handle, ips),
            }),
            Effect::Request(FrontendRequest::UpdatePort(handle, device.port)),
        ];
        let sides = [Right, Left, Top, Bottom];
        if self.displays.is_empty() {
            let mut sides = sides.into_iter();
            let free = sides.find(|&pos| self.active_at(pos, handle).is_none());
            effects.push(Effect::Request(FrontendRequest::UpdatePosition(
                handle,
                free.unwrap_or(Right),
            )));
            effects.push(match free {
                Some(_) => Effect::Request(FrontendRequest::Activate(handle, true)),
                None => Effect::Toast(Toast::AddedSwitchedOff),
            });
            return effects;
        }
        let mut others = self.arrangement();
        others.remove(&handle);
        let taken: Vec<_> = others.values().map(|place| self.side(place)).collect();
        let free = sides.into_iter().find(|side| !taken.contains(side));
        let places = self.arrange(|h, device| match h == handle {
            true => free.unwrap_or(Right),
            false => device.config.pos,
        });
        if let Some(place) = places.get(&handle) {
            let request = FrontendRequest::UpdatePlace(handle, place.origin());
            effects.push(Effect::Request(request));
        }
        effects.push(Effect::Request(FrontendRequest::Activate(handle, true)));
        effects
    }

    pub fn delete_device(&mut self, handle: ClientHandle) -> Vec<Effect> {
        self.close_dialog(None);
        vec![Effect::Request(FrontendRequest::Delete(handle))]
    }

    /// Replaces what [`Device::address`] shows.
    pub fn set_address(
        &mut self,
        handle: ClientHandle,
        input: &str,
    ) -> Result<Vec<Effect>, InputError> {
        let address = validate::address(input)?;
        let Some(device) = self.devices.get(&handle) else {
            return Ok(vec![]);
        };
        let config = &device.config;
        let mut requests = vec![];
        match address {
            Address::Host(host) if config.hostname.as_ref() != Some(&host) => {
                if config.hostname.is_none() && !config.fix_ips.is_empty() {
                    // the addresses that were shown are replaced
                    requests.push(FrontendRequest::UpdateFixIps(handle, vec![]));
                }
                requests.push(FrontendRequest::UpdateHostname(handle, Some(host)));
            }
            Address::Ips(ips) if config.hostname.is_some() || config.fix_ips != ips => {
                if config.hostname.is_some() {
                    requests.push(FrontendRequest::UpdateHostname(handle, None));
                }
                requests.push(FrontendRequest::UpdateFixIps(handle, ips));
            }
            _ => {}
        }
        Ok(requests.into_iter().map(Effect::Request).collect())
    }

    pub fn set_device_port(
        &mut self,
        handle: ClientHandle,
        port: &str,
    ) -> Result<Vec<Effect>, InputError> {
        let port = validate::port(port)?;
        Ok(match self.devices.get(&handle) {
            Some(device) if device.config.port != port => {
                vec![Effect::Request(FrontendRequest::UpdatePort(handle, port))]
            }
            _ => vec![],
        })
    }

    pub fn set_enter_command(&mut self, handle: ClientHandle, input: &str) -> Vec<Effect> {
        let command = validate::command(input);
        match self.devices.get(&handle) {
            Some(device) if device.config.cmd != command => {
                save(FrontendRequest::UpdateEnterHook(handle, command))
            }
            _ => vec![],
        }
    }

    pub fn set_leave_command(&mut self, handle: ClientHandle, input: &str) -> Vec<Effect> {
        let command = validate::command(input);
        match self.devices.get(&handle) {
            Some(device) if device.config.leave_cmd != command => {
                save(FrontendRequest::UpdateLeaveHook(handle, command))
            }
            _ => vec![],
        }
    }

    // ---- what is shown ----

    pub fn screen(&self) -> Screen {
        if self.permission_missing() {
            Screen::Permissions
        } else if self.page == Page::Settings {
            Screen::Settings
        } else if !self.devices.is_empty() {
            Screen::Desk
        } else if self.synced {
            Screen::NoDevices
        } else {
            Screen::Starting
        }
    }

    /// Accessibility usually includes input monitoring, even if the system
    /// does not say so. It is only missing if capturing does not work either.
    pub fn permission_missing(&self) -> bool {
        self.permissions
            .is_some_and(|p| !p.accessibility || !p.input_monitoring && self.capture == Some(false))
    }

    pub fn problem(&self, now: Instant) -> Option<Problem> {
        match self.service {
            Service::Stopped(why) => return Some(Problem::ServiceStopped(why)),
            Service::Connecting(since) => {
                let late = now.saturating_duration_since(since) >= CONNECT_GRACE;
                return late.then_some(Problem::ServiceMissing);
            }
            Service::Connected => {}
        }
        if now.saturating_duration_since(self.off_since?) < START_GRACE {
            return None;
        }
        Some(match (self.capture, self.emulation) {
            (Some(false), Some(false)) => Problem::BothOff,
            (Some(false), _) => Problem::CaptureOff,
            _ => Problem::EmulationOff,
        })
    }

    /// The problem to show above the current screen. The page about missing
    /// permissions explains by itself why nothing can be controlled.
    pub fn banner(&self, now: Instant) -> Option<Problem> {
        self.problem(now).filter(|problem| {
            let explained = matches!(
                problem,
                Problem::CaptureOff | Problem::EmulationOff | Problem::BothOff
            );
            !(explained && self.screen() == Screen::Permissions)
        })
    }

    /// The keyboard and mouse are certainly at this device.
    pub fn local_has_input(&self) -> bool {
        match self.service {
            Service::Connected => self.control == Control::Local,
            // nothing is captured without the service
            Service::Stopped(_) => true,
            Service::Connecting(_) => false,
        }
    }
}

/// Changed commands are only kept if the service is told to save them.
fn save(request: FrontendRequest) -> Vec<Effect> {
    vec![
        Effect::Request(request),
        Effect::Request(FrontendRequest::SaveConfiguration),
    ]
}

#[cfg(test)]
mod tests;
