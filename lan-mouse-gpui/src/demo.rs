//! Shows every screen of the design with made-up data, for development only.
//!
//! The service is replaced by one that only exists in memory. Nothing is
//! captured, emulated, saved or sent.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::mpsc,
    time::{Duration, Instant},
};

use gpui_kit::*;
use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, DEFAULT_PORT, DEFAULT_RELEASE_BIND, FrontendEvent,
    FrontendRequest, Position, Status,
    layout::{self, Block, Point, Rect},
};

use crate::{
    app,
    controller::{Controller, LoginItem},
    link::LinkEvent,
    model::{Device, Dialog, Extra, Failure, Model, Nearby, Page, Permissions, Stop},
    release_bind::Recorder,
    strings::Lang,
};

const COMMIT: [u8; 8] = *b"0000demo";
const OWN: &str = "11:22:33:44:01:02:03:04:05:06:07:08:09:10:11:12:13:14:15:16:17:18:19:20:21:22:23:24:55:66:77:88";
const STUDIO: &str = "a1:b2:c3:d4:01:02:03:04:05:06:07:08:09:10:11:12:13:14:15:16:17:18:19:20:21:22:23:24:e5:f6:a7:b8";
const STUDIO_HANDLE: ClientHandle = 1;

pub struct Args {
    /// number of the screen in the design
    pub screen: String,
    pub dark: bool,
    pub lang: Option<String>,
    /// overrides the size of the window
    pub size: Option<(f32, f32)>,
}

pub fn run(args: Args) {
    app::application().run(move |cx| {
        app::init(cx);
        cx.set_window_appearance(Some(if args.dark {
            WindowAppearance::Dark
        } else {
            WindowAppearance::Light
        }));
        crate::theme::apply(args.dark, cx);
        let lang = match &args.lang {
            Some(lang) => Lang::from_locale(lang),
            None => Lang::Zh,
        };
        component::set_locale(lang.locale());
        let now = Instant::now();
        let model = Model::new("macbook".into(), "0.12.0".into(), COMMIT, now);
        let controller = cx.new(|cx| {
            let this = Controller::new(model, lang, None);
            if args.screen != "09" {
                this.follow(service(&args.screen), cx);
            }
            this
        });
        app::install(controller.clone(), cx);
        let size = args.size.unwrap_or(match args.screen.as_str() {
            "13" => (760., 560.),
            _ => (880., 600.),
        });
        // does not take the focus from what the developer is doing
        app::open_window(gpui_kit::size(px(size.0), px(size.1)), false, cx).detach();
        cx.spawn(async move |cx| {
            let ready = |cx: &mut AsyncApp| {
                let answered = |this: &Controller| this.model.release_bind.is_some();
                args.screen == "09" || controller.read_with(cx, |this, _| answered(this))
            };
            for _ in 0..100 {
                if ready(cx) {
                    break;
                }
                let timer = cx.background_executor().timer(Duration::from_millis(50));
                timer.await;
            }
            controller.update(cx, |this, cx| {
                this.login_item = Some(LoginItem::On);
                prepare(&args.screen, &mut this.model);
                cx.notify();
            });
            if args.screen == "drag" {
                hold_studio(cx).await;
            }
        })
        .detach();
    });
}

/// Holds a device in the air. These events only exist in this window, the cursor of the
/// user stays where it is.
async fn hold_studio(cx: &mut AsyncApp) {
    let position = |step: f32| point(px(440. - 35. * step), px(290. - 28. * step));
    for step in 0..=4 {
        // there has to be a frame with what was changed by the last one
        let shown = Duration::from_millis(250);
        cx.background_executor().timer(shown).await;
        let position = position(step as f32);
        let event = match step {
            0 => PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            _ => PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            }),
        };
        cx.update(|cx| {
            if let Some(window) = cx.windows().first() {
                let _ = window.update(cx, |_, window, cx| window.dispatch_event(event, cx));
            }
        });
    }
}

/// Puts the model into the state of a screen. This includes facts that the
/// real service does not provide yet.
fn prepare(screen: &str, model: &mut Model) {
    let now = Instant::now();
    if screen == "09" {
        for (handle, config, state) in Fake::new(screen).clients() {
            model.apply(FrontendEvent::Created(handle, config, state), now);
        }
        model.apply(
            FrontendEvent::ReleaseBind(DEFAULT_RELEASE_BIND.to_vec()),
            now,
        );
        model.service_stopped(Stop::Frozen, now);
    }
    if let Some(addr) = model.devices.get(&STUDIO_HANDLE).map(Device::ips) {
        // tells the name if there is only an address
        let addr = SocketAddr::new(addr[0], DEFAULT_PORT);
        let fingerprint = STUDIO.into();
        model.apply(FrontendEvent::DeviceConnected { addr, fingerprint }, now);
    }
    if let Some(studio) = model.devices.get_mut(&STUDIO_HANDLE) {
        studio.extra = Extra {
            latency_ms: Some(2),
            system: Some("macOS".into()),
        };
        if screen == "07" {
            studio.failure = Some(Failure::NotTrustedByPeer);
        }
    }
    model.select(STUDIO_HANDLE);
    if matches!(screen, "04" | "05" | "06") {
        model.nearby = [
            ("studio", "macOS，192.168.1.21"),
            ("desktop", "Windows，192.168.1.22"),
        ]
        .map(|(name, detail)| Nearby {
            name: name.into(),
            detail: detail.into(),
        })
        .into();
    }
    match screen {
        "03" => {
            model.permissions = Some(Permissions {
                accessibility: true,
                input_monitoring: false,
            });
        }
        // what 04 and 05 look like until there is discovery
        "05" | "05-manual" => model.dialog = Some(Dialog::AddDevice),
        "06" => {
            model.dialog = Some(Dialog::PairingCode {
                name: "studio".into(),
                code: "427 819".into(),
            });
        }
        "06-trust" => {
            let fingerprint = STUDIO.into();
            model.trusted.clear();
            model.dialog = Some(Dialog::TrustPeer {
                fingerprint,
                name: "studio".into(),
            });
        }
        "fingerprint" => model.dialog = Some(Dialog::AddFingerprint),
        "remove" => model.dialog = Some(Dialog::RemoveDevice(STUDIO_HANDLE)),
        "08" => model.page = Page::Settings,
        "11" => model.advanced = true,
        "12" => model.dialog = Some(Dialog::ReleaseBind(Recorder::new(vec![29, 56, 125]))),
        "port" => {
            model.page = Page::Settings;
            model.dialog = Some(Dialog::Port);
        }
        _ => {}
    }
}

/// Answers like the service, but only keeps everything in memory.
struct Fake {
    clients: BTreeMap<ClientHandle, (ClientConfig, ClientState)>,
    trusted: std::collections::HashMap<String, String>,
    active: Option<ClientHandle>,
    capture: Status,
    /// those of this device
    displays: Vec<Rect>,
}

fn service(screen: &str) -> async_channel::Receiver<LinkEvent> {
    let (tx, rx) = async_channel::unbounded();
    let (requests, queue) = mpsc::channel();
    let mut fake = Fake::new(screen);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(LinkEvent::Connected(requests));
        let mut events = fake.sync();
        loop {
            for event in events {
                if tx.send_blocking(LinkEvent::Event(event)).is_err() {
                    return;
                }
            }
            let Ok(request) = queue.recv() else {
                return;
            };
            events = fake.answer(request);
        }
    });
    rx
}

impl Fake {
    fn new(screen: &str) -> Self {
        let client = |host: &str, ip: &str, pos, active, connected: bool| {
            let ip = ip.parse().expect("valid address");
            let config = ClientConfig {
                hostname: (host != "studio").then(|| host.to_owned()),
                fix_ips: vec![ip],
                pos,
                ..Default::default()
            };
            let state = ClientState {
                active,
                active_addr: connected.then(|| SocketAddr::new(ip, DEFAULT_PORT)),
                alive: connected,
                ips: [ip].into(),
                peer_commit: connected.then_some(COMMIT),
                ..Default::default()
            };
            (config, state)
        };
        let mut clients = BTreeMap::new();
        if !matches!(
            screen,
            "03" | "04" | "05" | "06" | "04-manual" | "05-manual" | "06-trust"
        ) {
            let connected = !matches!(screen, "07" | "09");
            let desktop = client("desktop", "192.168.1.22", Position::Left, true, false);
            let mut studio = client(
                "studio.local",
                "192.168.1.21",
                Position::Right,
                true,
                connected,
            );
            if screen == "11" {
                // the design shows the address, not the host name
                studio.0.hostname = None;
            }
            clients.insert(0, desktop);
            clients.insert(STUDIO_HANDLE, studio);
        }
        let place = |client: Option<&mut (ClientConfig, ClientState)>, x, y, displays: &[Rect]| {
            if let Some((config, state)) = client {
                config.place = Some(Point { x, y });
                state.displays = displays.to_vec();
                state.room = layout::bounds(displays).map(|all| all.size());
            }
        };
        const LAPTOP: Rect = Rect::new(0, 0, 1512, 982);
        const DESK: Rect = Rect::new(0, 0, 2560, 1440);
        let mut displays = vec![LAPTOP];
        match screen {
            // two displays here, and studio in the corner between them
            "displays" => {
                displays.push(Rect::new(-400, -1440, 2560, 1440));
                let pair = [DESK, Rect::new(2560, 200, 1080, 1920)];
                place(clients.get_mut(&STUDIO_HANDLE), 1512, 0, &pair);
                place(clients.get_mut(&0), -1920, -300, &[]);
            }
            // both at the same side
            "side" => {
                place(clients.get_mut(&STUDIO_HANDLE), 1512, -900, &[DESK]);
                let desktop = clients.get_mut(&0);
                place(desktop, 1512, 540, &[Rect::new(0, 0, 1920, 1080)]);
            }
            // an older service, or a system on which they are not known
            "unknown" => displays.clear(),
            _ => place(clients.get_mut(&STUDIO_HANDLE), 1512, -300, &[DESK]),
        }
        if screen == "many" {
            for i in 0..12 {
                let pos = match i {
                    0..8 => Position::Right,
                    8..11 => Position::Top,
                    _ => Position::Bottom,
                };
                let name = format!("a-device-with-a-very-long-name-{i}");
                clients.insert(2 + i, client(&name, "192.168.1.23", pos, i % 3 == 0, false));
            }
        }
        Self {
            clients,
            trusted: [(STUDIO.to_owned(), "studio".to_owned())].into(),
            active: (screen == "02").then_some(STUDIO_HANDLE),
            capture: if matches!(screen, "off" | "03") {
                Status::Disabled
            } else {
                Status::Enabled
            },
            displays,
        }
    }

    fn clients(&self) -> Vec<(ClientHandle, ClientConfig, ClientState)> {
        self.clients
            .iter()
            .map(|(&handle, (config, state))| (handle, config.clone(), state.clone()))
            .collect()
    }

    fn sync(&self) -> Vec<FrontendEvent> {
        vec![
            FrontendEvent::Enumerate(self.clients()),
            FrontendEvent::CaptureStatus(self.capture),
            FrontendEvent::EmulationStatus(Status::Enabled),
            FrontendEvent::PortChanged(DEFAULT_PORT, None),
            FrontendEvent::PublicKeyFingerprint(OWN.into()),
            FrontendEvent::AuthorizedUpdated(self.trusted.clone()),
            FrontendEvent::ActiveClient(self.active),
            FrontendEvent::Displays(self.displays.clone()),
            // the last one: then everything is known
            FrontendEvent::ReleaseBind(DEFAULT_RELEASE_BIND.to_vec()),
        ]
    }

    /// Puts a device at the nearest place that is free, like the service.
    fn place(&mut self, handle: ClientHandle, wish: Point) -> Vec<FrontendEvent> {
        let blocks = self.clients.values().map(|(c, s)| Block::of(c, s));
        let mut blocks: Vec<_> = blocks.collect();
        let i = self.clients.keys().position(|&h| h == handle);
        let put = i.and_then(|i| layout::put(&self.displays, &mut blocks, i, wish));
        if put.is_none() {
            return vec![FrontendEvent::NoSuchClient(handle)];
        }
        for ((config, state), block) in self.clients.values_mut().zip(&blocks) {
            state.room = Some(block.room);
            config.place = block.place;
            config.pos = block.side;
        }
        vec![FrontendEvent::Enumerate(self.clients())]
    }

    fn update(
        &mut self,
        handle: ClientHandle,
        f: impl FnOnce(&mut ClientConfig, &mut ClientState),
    ) -> Vec<FrontendEvent> {
        match self.clients.get_mut(&handle) {
            Some((config, state)) => {
                f(config, state);
                vec![FrontendEvent::State(handle, config.clone(), state.clone())]
            }
            None => vec![FrontendEvent::NoSuchClient(handle)],
        }
    }

    /// Only one device can be on at each side, if there are only sides.
    fn switch_off_others(&mut self, handle: ClientHandle) -> Vec<FrontendEvent> {
        if !self.displays.is_empty() {
            return vec![];
        }
        let pos = match self.clients.get(&handle) {
            Some((config, state)) if state.active => config.pos,
            _ => return vec![],
        };
        let others = self
            .clients
            .iter_mut()
            .filter(|(&h, (config, state))| h != handle && state.active && config.pos == pos);
        others
            .map(|(&h, (config, state))| {
                state.active = false;
                FrontendEvent::State(h, config.clone(), state.clone())
            })
            .collect()
    }

    fn answer(&mut self, request: FrontendRequest) -> Vec<FrontendEvent> {
        use FrontendRequest::*;
        match request {
            Activate(handle, active) => {
                let mut events = self.update(handle, |_, state| state.active = active);
                events.extend(self.switch_off_others(handle));
                events
            }
            Create => {
                let handle = self.clients.keys().last().map_or(0, |last| last + 1);
                self.clients.insert(handle, Default::default());
                let (config, state) = self.clients[&handle].clone();
                vec![FrontendEvent::Created(handle, config, state)]
            }
            ChangePort(port) => vec![FrontendEvent::PortChanged(port, None)],
            Delete(handle) => {
                self.clients.remove(&handle);
                vec![FrontendEvent::Deleted(handle)]
            }
            Enumerate() => vec![FrontendEvent::Enumerate(self.clients())],
            UpdateHostname(handle, host) => self.update(handle, |c, _| c.hostname = host),
            UpdatePort(handle, port) => self.update(handle, |c, _| c.port = port),
            UpdatePosition(handle, pos) => {
                let mut events = self.update(handle, |c, _| c.pos = pos);
                events.extend(self.switch_off_others(handle));
                events
            }
            UpdatePlace(handle, place) => self.place(handle, place),
            UpdateFixIps(handle, ips) => self.update(handle, |config, state| {
                state.ips = ips.iter().copied().collect();
                config.fix_ips = ips;
            }),
            UpdateEnterHook(handle, command) => self.update(handle, |c, _| c.cmd = command),
            UpdateLeaveHook(handle, command) => self.update(handle, |c, _| c.leave_cmd = command),
            AuthorizeKey(name, fingerprint) => {
                self.trusted.insert(fingerprint, name);
                vec![FrontendEvent::AuthorizedUpdated(self.trusted.clone())]
            }
            RemoveAuthorizedKey(fingerprint) => {
                self.trusted.remove(&fingerprint);
                vec![FrontendEvent::AuthorizedUpdated(self.trusted.clone())]
            }
            ReleaseCapture => {
                self.active = None;
                vec![FrontendEvent::ActiveClient(None)]
            }
            SetReleaseBind(keys) => vec![FrontendEvent::ReleaseBind(keys)],
            EnableCapture => {
                self.capture = Status::Enabled;
                vec![FrontendEvent::CaptureStatus(self.capture)]
            }
            Sync => self.sync(),
            _ => vec![],
        }
    }
}
