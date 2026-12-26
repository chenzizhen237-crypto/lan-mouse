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
    test::{TestAppContextExt, TestEventExt, TestWindowExt},
};
use lan_mouse_ipc::{
    ClientConfig, ClientState, FrontendEvent, FrontendRequest, Position, Status,
    layout::{Point as Place, Rect},
};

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
        // without an address there is an error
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
            FrontendEvent::Displays(vec![Rect::new(0, 0, 1500, 1000)]),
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

    fn place(&self, handle: ClientHandle, cx: &TestAppContext) -> Rect {
        self.controller
            .read_with(cx, |this, _| this.model.arrangement()[&handle])
    }

    /// Holds a device in the middle and moves it by this many pixels.
    fn hold(&self, handle: ClientHandle, x: f32, y: f32, cx: &mut TestAppContext) {
        self.with(cx, |window, cx| {
            let from = window.find(card(handle)).bounds().center();
            window.pointer_move(from, None, cx);
            window.pointer_down(from, MouseButton::Left, cx);
            for step in 1..=4 {
                let part = step as f32 / 4.;
                let to = from + point(px(x * part), px(y * part));
                window.pointer_move(to, Some(MouseButton::Left), cx);
            }
        });
    }

    fn release(&self, cx: &mut TestAppContext) {
        self.with(cx, |window, cx| {
            window.pointer_up(window.mouse_position(), MouseButton::Left, cx);
        });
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
async fn arrow_keys_move_a_device(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    // its size is not known, so it is 1920x1080 and centred
    assert_eq!(ui.place(0, cx).origin(), Place { x: 1500, y: -40 });
    ui.with(cx, |window, cx| {
        window.click(card(0), cx);
        window.press("down", cx);
        window.press("down", cx);
        // that is something else
        window.press("alt-down", cx);
    });
    assert_eq!(
        ui.sent(),
        [
            Req::UpdatePlace(0, Place { x: 1500, y: 0 }),
            Req::UpdatePlace(0, Place { x: 1500, y: 40 }),
        ]
    );
    ui.with(cx, |window, _| {
        let card = window.find(card(0));
        assert_eq!(card.role(), Some(Role::Button));
        assert_eq!(card.selected(), Some(true));
    });
}

#[gpui_kit::test]
async fn dragging_moves_a_device_when_it_is_released(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.hold(0, 20., 40., cx);
    ui.with(cx, |window, _| {
        assert!(window.try_find("landing").is_some());
    });
    // nothing happens before
    assert_eq!(ui.sent(), []);
    assert_eq!(ui.place(0, cx).y, -40);
    ui.release(cx);
    let place = ui.place(0, cx);
    assert_eq!(ui.sent(), [Req::UpdatePlace(0, place.origin())]);
    // the offset is kept, and it still touches the display
    assert_eq!(place.x, 1500);
    assert!((200..460).contains(&place.y), "{place:?}");
    ui.with(cx, |window, _| {
        assert!(window.try_find("landing").is_none());
    });
}

#[gpui_kit::test]
async fn dragging_next_to_the_aligned_place_aligns(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.hold(0, 0., 5., cx);
    ui.release(cx);
    assert_eq!(ui.sent(), [Req::UpdatePlace(0, Place { x: 1500, y: 0 })]);
}

#[gpui_kit::test]
async fn devices_do_not_overlap_when_dropped_on_each_other(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.with(cx, |window, cx| window.drag_to(card(0), card(1), cx));
    let (studio, desktop) = (ui.place(0, cx), ui.place(1, cx));
    assert_eq!(ui.sent(), [Req::UpdatePlace(0, studio.origin())]);
    assert!(!studio.overlaps(&desktop));
    assert_eq!(desktop.origin(), Place { x: -1920, y: -40 });
}

#[gpui_kit::test]
async fn escape_cancels_a_drag(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    ui.hold(0, 0., 60., cx);
    ui.with(cx, |window, cx| window.press("escape", cx));
    ui.with(cx, |window, cx| {
        assert!(!cx.has_active_drag());
        assert!(window.try_find("landing").is_none());
    });
    ui.release(cx);
    assert_eq!(ui.sent(), []);
    assert_eq!(ui.place(0, cx).y, -40);
}

#[gpui_kit::test]
async fn dropping_outside_of_the_arrangement_does_nothing(cx: &mut TestAppContext) {
    let ui = Ui::new(cx).await;
    // over the details
    ui.hold(0, 250., 0., cx);
    ui.with(cx, |window, _| {
        assert!(window.try_find("landing").is_none());
    });
    ui.release(cx);
    assert_eq!(ui.sent(), []);
}

#[gpui_kit::test]
async fn dragging_swaps_sides_if_the_displays_are_not_known(cx: &mut TestAppContext) {
    let mut ui = Ui::new(cx).await;
    ui.receive(LinkEvent::Event(FrontendEvent::Displays(vec![])), cx);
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
