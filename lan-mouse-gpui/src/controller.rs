//! Connects the [`Model`] to the service and to the views. It outlives the
//! window, which can be closed while the menu bar item stays.

use std::{
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui_kit::{AppContext, Context, EventEmitter};
use lan_mouse_ipc::{ClientHandle, FrontendRequest};

use crate::{
    link::{LinkEvent, Requests},
    model::{Dialog, Effect, Model, Page, Service, Toast},
    recovery::{Action, DaemonStatus, Recovery},
    strings::Lang,
};

/// The service tells nobody when a connection to a device is made or lost, so
/// it has to be asked.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How often to look at the process of the service and at the time.
const TICK: Duration = Duration::from_millis(250);

/// The process of the service, as far as the frontend is responsible for it.
pub trait Daemon: Send {
    /// Starts it unless one is running. May take a few seconds.
    fn start(&mut self) -> io::Result<()>;
    /// Stops it if it was started here, and waits for that.
    fn stop(&mut self);
    /// Never waits. Reports an exit once.
    fn status(&mut self) -> DaemonStatus;
}

/// `None` once the program exits, so that nothing is started after that. Locked
/// for as long as the process is started or stopped.
pub type SharedDaemon = Arc<Mutex<Option<Box<dyn Daemon>>>>;

/// Whether the program is started when the user logs in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoginItem {
    On,
    Off,
    /// the user has to allow it in the system settings
    NeedsApproval,
}

#[derive(Clone, Debug)]
pub enum ControllerEvent {
    Toast(Toast),
    ShowWindow,
}

pub struct Controller {
    pub model: Model,
    pub lang: Lang,
    /// `None` if the system cannot do it
    pub login_item: Option<LoginItem>,
    pub log_dir: Option<PathBuf>,
    requests: Option<Requests>,
    daemon: Option<SharedDaemon>,
    recovery: Recovery,
}

impl EventEmitter<ControllerEvent> for Controller {}

impl Controller {
    pub fn new(model: Model, lang: Lang, daemon: Option<SharedDaemon>) -> Self {
        Self {
            model,
            lang,
            login_item: None,
            log_dir: None,
            requests: None,
            daemon,
            recovery: Recovery::default(),
        }
    }

    /// Follows the connection to the service.
    pub fn follow(&self, events: async_channel::Receiver<LinkEvent>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.on_link(event, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut last_poll = Instant::now();
            let mut last_problem = None;
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update(cx, |this, cx| {
                    let now = Instant::now();
                    this.recover(now, cx);
                    this.model.tick(now);
                    if last_poll.elapsed() >= POLL_INTERVAL {
                        last_poll = Instant::now();
                        this.request(FrontendRequest::Enumerate());
                    }
                    // some problems are only mentioned after a while
                    let problem = this.model.problem(now);
                    if std::mem::replace(&mut last_problem, problem) != problem {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn on_link(&mut self, event: LinkEvent, cx: &mut Context<Self>) {
        let effects = match event {
            LinkEvent::Connected(requests) => {
                log::info!("connected to the service");
                self.requests = Some(requests);
                self.recovery.connected(Instant::now());
                self.model.service_connected()
            }
            LinkEvent::Event(event) => self.model.apply(event, Instant::now()),
            LinkEvent::Lost => {
                self.requests = None;
                self.recovery.lost(Instant::now());
                self.model.service_lost(Instant::now());
                vec![]
            }
        };
        self.perform(effects, cx);
    }

    fn request(&self, request: FrontendRequest) {
        if let Some(requests) = &self.requests {
            // fails if the connection was just lost, which is reported anyway
            let _ = requests.send(request);
        }
    }

    pub fn perform(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Request(request) => self.request(request),
                Effect::Toast(toast) => cx.emit(ControllerEvent::Toast(toast)),
                Effect::ShowWindow => cx.emit(ControllerEvent::ShowWindow),
            }
        }
        cx.notify();
    }

    /// Changes the model on behalf of the user.
    pub fn act(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Model) -> Vec<Effect>) {
        let effects = f(&mut self.model);
        self.perform(effects, cx);
    }

    pub fn send(&mut self, request: FrontendRequest, cx: &mut Context<Self>) {
        self.perform(vec![Effect::Request(request)], cx);
    }

    pub fn open(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.model.dialog = Some(dialog);
        cx.notify();
    }

    pub fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        self.model.page = page;
        cx.notify();
    }

    pub fn select(&mut self, handle: ClientHandle, cx: &mut Context<Self>) {
        self.model.select(handle);
        cx.notify();
    }

    pub fn online(&self) -> bool {
        self.model.service == Service::Connected
    }

    /// Reacts to the exit of the service.
    fn recover(&mut self, now: Instant, cx: &mut Context<Self>) {
        let status = match &self.daemon {
            Some(daemon) => match daemon.try_lock() {
                Ok(mut daemon) => match &mut *daemon {
                    Some(daemon) => daemon.status(),
                    // about to exit
                    None => return,
                },
                // it is being started
                Err(_) => return,
            },
            None => return,
        };
        match self.recovery.step(status, now) {
            Some(Action::Start) => {
                log::warn!("the service is gone, starting it again");
                self.restart_service(cx);
            }
            Some(Action::Stop(why)) => {
                self.model.service_stopped(why, now);
                cx.notify();
            }
            None => {}
        }
    }

    /// Starts the service again after it stopped.
    pub fn restart_service(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.model.service_restarting(now);
        self.recovery.starting(now);
        cx.notify();
        let Some(daemon) = self.daemon.clone() else {
            return;
        };
        let start = cx.background_spawn(async move {
            match &mut *daemon.lock().expect("lock") {
                Some(daemon) => daemon.start(),
                None => Ok(()),
            }
        });
        cx.spawn(async move |this, cx| {
            if let Err(e) = start.await {
                log::error!("could not start the service: {e}");
                let _ = this.update(cx, |_, cx| {
                    cx.emit(ControllerEvent::Toast(Toast::Error(e.to_string())));
                });
            }
        })
        .detach();
    }

    pub fn set_login_item(&mut self, on: bool, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            use crate::macos::login_item;
            if let Err(e) = login_item::set(on) {
                log::warn!("could not change the login item: {e}");
                cx.emit(ControllerEvent::Toast(Toast::Error(e)));
            }
            self.login_item = login_item::state();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = on;
        cx.notify();
    }

    /// Stops the service before the program exits.
    pub fn stop_service(&mut self) {
        // it stops capturing even if it was not started here
        self.requests = None;
        if let Some(daemon) = &self.daemon {
            // waits for a start that is in progress and prevents another one
            if let Some(mut daemon) = daemon.lock().expect("lock").take() {
                daemon.stop();
            }
        }
    }
}
