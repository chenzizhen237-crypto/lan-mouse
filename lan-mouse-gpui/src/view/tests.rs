//! The main flows, operated through a window that is not shown.

// the macro of gpui expands to `#[test]`, which a glob import would shadow
use core::prelude::v1::test;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, ElementId, TestAppContext, Window,
    base::Root,
    test::{TestAppContextExt, TestWindowExt},
};
use lan_mouse_ipc::{ClientConfig, ClientState, FrontendEvent, FrontendRequest, Position, Status};

use super::*;
use crate::{
    controller::Daemon,
    link::LinkEvent,
    model::{Service, Stop},
    recovery::{DaemonExit, DaemonStatus},
    strings::Lang,
};
use FrontendRequest as Req;

struct Ui {
    window: AnyWindowHandle,
    controller: Entity<Controller>,
    link: async_channel::Sender<LinkEvent>,
    requests: mpsc::Receiver<FrontendRequest>,
}

fn card(handle: ClientHandle) -> ElementId {
    ElementId::NamedInteger("device".into(), handle)
}

fn client(host: &str, pos: Position) -> (ClientConfig, ClientState) {
    let config = ClientConfig {
        hostname: Some(host.into()),
        pos,
        ..Default::default()
    };
    let state = ClientState {
        active: true,
        // without an address there is an error instead of the position control
        ips: [std::net::Ipv4Addr::LOCALHOST.into()].into(),
        ..Default::default()
    };
    (config, state)
}

impl Ui {
    /// connected to a service with studio at the right and desktop at the left
    async fn new(cx: &mut TestAppContext) -> Self {
        let (link, events) = async_channel::unbounded();
        let (sender, requests) = mpsc::channel();
        let controller = cx.update(|cx| {
            crate::app::init(cx);
            // the tests must not depend on the progress of animations
            cx.set_reduce_motion(true);
            let model = Model::new("mac".into(), "1.0.0".into(), *b"abcd1234", Instant::now());
            cx.new(|cx| {
                let this = Controller::new(model, Lang::En, None);
                this.follow(events, cx);
                this
            })
        });
        let window = cx.open_window(size(px(880.), px(600.)), |window, cx| {
            let view = cx.new(|cx| MainView::new(controller.clone(), window, cx));
            Root::new(view, window, cx)
        });
        let mut ui = Self {
            window: window.into(),
            controller,
            link,
            requests,
        };
        ui.receive(LinkEvent::Connected(sender), cx);
        let (studio, desktop) = (
            client("studio", Position::Right),
            client("desktop", Position::Left),
        );
        for event in [
            FrontendEvent::CaptureStatus(Status::Enabled),
            FrontendEvent::EmulationStatus(Status::Enabled),
            FrontendEvent::Enumerate(vec![(0, studio.0, studio.1), (1, desktop.0, desktop.1)]),
        ] {
            ui.receive(LinkEvent::Event(event), cx);
        }
        ui.wait(cx, |window, _| window.try_find(card(1)).is_some())
            .await;
        ui.sent();
        ui
    }

    fn receive(&mut self, event: LinkEvent, cx: &mut TestAppContext) {
        self.link.try_send(event).unwrap();
        cx.run_until_parked();
    }

    async fn wait(&self, cx: &mut TestAppContext, f: impl FnMut(&mut Window, &mut App) -> bool) {
        cx.wait_for(self.window, Duration::from_secs(1), f).await;
    }

    async fn wait_for(&self, id: &'static str, cx: &mut TestAppContext) {
        self.wait(cx, |window, _| window.try_find(id).is_some())
            .await;
    }

    fn with(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            f(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// what was requested since the last call, except for the regular updates
    fn sent(&self) -> Vec<FrontendRequest> {
        self.requests
            .try_iter()
            .filter(|request| !matches!(request, FrontendRequest::Enumerate()))
            .collect()
    }

    /// what the service answers when a device is at another side
    fn moved(&mut self, handle: ClientHandle, pos: Position, cx: &mut TestAppContext) {
        let (config, state) = client(["studio", "desktop"][handle as usize], pos);
        self.receive(
            LinkEvent::Event(FrontendEvent::State(handle, config, state)),
            cx,
        );
    }

    fn position(&self, handle: ClientHandle, cx: &TestAppContext) -> Position {
        self.controller
            .read_with(cx, |this, _| this.model.devices[&handle].config.pos)
    }

    fn dialog(&self, cx: &TestAppContext) -> Option<Dialog> {
        self.controller
            .read_with(cx, |this, _| this.model.dialog.clone())
    }
}

#[gpui_kit::test]
async fn adding_a_device_needs_an_address(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.with(cx, |window, cx| window.click("add", cx));
    ui.wait_for("confirm", cx).await;

    ui.with(cx, |window, cx| window.click("confirm", cx));
    assert_eq!(ui.dialog(cx), Some(Dialog::AddDevice));
    assert!(ui.sent().is_empty());

    // the address field has the focus from the start
    ui.with(cx, |window, cx| {
        window.press("shift-tab", cx);
        window.press("tab", cx);
    });
    ui.with(cx, |window, cx| window.click("cancel", cx));
    assert_eq!(ui.dialog(cx), None);

    ui.with(cx, |window, cx| window.click("add", cx));
    ui.wait_for("confirm", cx).await;
    ui.with(cx, |window, cx| window.input("studio.local", cx));
    ui.with(cx, |window, cx| window.click("confirm", cx));
    assert!(matches!(ui.sent()[..], [FrontendRequest::Create, ..]));
}

#[gpui_kit::test]
async fn keyboard_moves_a_device_and_swaps_sides(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx).await;
    ui.with(cx, |window, cx| {
        window.click(card(0), cx);
        window.press("alt-up", cx);
    });
    assert_eq!(ui.sent(), [Req::UpdatePosition(0, Position::Top)]);
    // only the service decides where it is
    assert_eq!(ui.position(0, cx), Position::Right);
    ui.moved(0, Position::Top, cx);
    assert_eq!(ui.position(0, cx), Position::Top);

    ui.with(cx, |window, cx| window.press("alt-left", cx));
    assert_eq!(
        ui.sent(),
        [
            // the side that studio comes from
            Req::UpdatePosition(1, Position::Top),
            Req::UpdatePosition(0, Position::Left),
            Req::Activate(0, true),
        ]
    );
    ui.moved(1, Position::Top, cx);
    ui.moved(0, Position::Left, cx);
    assert_eq!(ui.position(0, cx), Position::Left);
    assert_eq!(ui.position(1, cx), Position::Top);
}

#[gpui_kit::test]
async fn position_control_moves_the_selected_device(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx).await;
    ui.with(cx, |window, cx| window.click(card(1), cx));
    ui.with(cx, |window, cx| window.click("arrow-down", cx));
    assert_eq!(ui.sent(), [Req::UpdatePosition(1, Position::Bottom)]);
    ui.moved(1, Position::Bottom, cx);
    assert_eq!(ui.position(1, cx), Position::Bottom);
    // it is there already
    ui.with(cx, |window, cx| window.click("arrow-down", cx));
    assert_eq!(ui.sent(), []);
}

#[gpui_kit::test]
async fn dragging_a_card_moves_the_device(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    // desktop is at the left, so the devices change places
    ui.with(cx, |window, cx| window.drag_to(card(0), card(1), cx));
    assert_eq!(
        ui.sent(),
        [
            Req::UpdatePosition(1, Position::Right),
            Req::UpdatePosition(0, Position::Left),
            Req::Activate(0, true),
        ]
    );
}

#[gpui_kit::test]
async fn input_can_be_taken_back(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx).await;
    ui.with(cx, |window, _| {
        assert!(window.try_find("take-back").is_none());
    });
    let event = FrontendEvent::ActiveClient(Some(0));
    ui.receive(LinkEvent::Event(event), cx);
    ui.with(cx, |window, cx| window.click("take-back", cx));
    assert!(matches!(ui.sent()[..], [FrontendRequest::ReleaseCapture]));
}

#[gpui_kit::test]
async fn malformed_fingerprints_are_not_saved(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.controller
        .update(cx, |this, cx| this.open(Dialog::AddFingerprint, cx));
    ui.wait_for("confirm", cx).await;
    ui.with(cx, |window, cx| {
        window.input("studio", cx);
        window.press("tab", cx);
        window.input("ab:cd", cx);
        window.click("confirm", cx);
    });
    assert_eq!(ui.dialog(cx), Some(Dialog::AddFingerprint));
    assert!(ui.sent().is_empty());
}

#[gpui_kit::test]
async fn lost_service_can_be_started_again(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx).await;
    ui.receive(LinkEvent::Lost, cx);
    ui.controller.update(cx, |this, cx| {
        let late = Instant::now() + Duration::from_secs(60);
        this.model.tick(late);
        cx.notify();
    });
    ui.wait_for("restart", cx).await;
}

/// Counts how often it is started.
struct FakeDaemon {
    starts: Arc<AtomicUsize>,
    status: Arc<Mutex<DaemonStatus>>,
}

impl Daemon for FakeDaemon {
    fn start(&mut self) -> std::io::Result<()> {
        self.starts.fetch_add(1, SeqCst);
        *self.status.lock().unwrap() = DaemonStatus::Running;
        Ok(())
    }
    fn stop(&mut self) {
        *self.status.lock().unwrap() = DaemonStatus::None;
    }
    fn status(&mut self) -> DaemonStatus {
        let mut status = self.status.lock().unwrap();
        match *status {
            DaemonStatus::Exited(_) => std::mem::replace(&mut *status, DaemonStatus::None),
            status => status,
        }
    }
}

#[gpui_kit::test]
async fn exit_of_the_service_is_handled_without_waiting(cx: &mut TestAppContext) {
    let starts = Arc::new(AtomicUsize::new(0));
    let status = Arc::new(Mutex::new(DaemonStatus::None));
    let daemon = FakeDaemon {
        starts: starts.clone(),
        status: status.clone(),
    };
    let (_link, events) = async_channel::unbounded();
    let controller = cx.update(|cx| {
        let model = Model::new("mac".into(), "1.0.0".into(), *b"abcd1234", Instant::now());
        let daemon = Arc::new(Mutex::new(Some(Box::new(daemon) as Box<dyn Daemon>)));
        cx.new(|cx| {
            let mut this = Controller::new(model, Lang::En, Some(daemon));
            this.follow(events, cx);
            this.restart_service(cx);
            this
        })
    });
    let tick = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
    };
    let service = |cx: &TestAppContext| controller.read_with(cx, |this, _| this.model.service);
    tick(cx);
    assert_eq!(starts.load(SeqCst), 1);

    // started again once
    *status.lock().unwrap() = DaemonStatus::Exited(DaemonExit::Other);
    tick(cx);
    assert_eq!(starts.load(SeqCst), 2);
    assert!(matches!(service(cx), Service::Connecting(_)));
    *status.lock().unwrap() = DaemonStatus::Exited(DaemonExit::Other);
    tick(cx);
    assert_eq!(starts.load(SeqCst), 2);
    assert_eq!(service(cx), Service::Stopped(Stop::Gone));

    // the user can always do that
    controller.update(cx, |this, cx| this.restart_service(cx));
    tick(cx);
    assert_eq!(starts.load(SeqCst), 3);
    *status.lock().unwrap() = DaemonStatus::Exited(DaemonExit::Frozen);
    tick(cx);
    assert_eq!(service(cx), Service::Stopped(Stop::Frozen));

    // nothing is started once the program exits
    controller.update(cx, |this, cx| {
        this.stop_service();
        this.restart_service(cx);
    });
    tick(cx);
    assert_eq!(starts.load(SeqCst), 3);
}
