//! Starts the frontend and keeps it running without a window.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui_kit::*;
#[cfg(target_os = "macos")]
use lan_mouse_ipc::FrontendRequest;

use crate::{
    controller::{Controller, ControllerEvent, Daemon},
    link,
    model::{Model, Page},
    strings::Lang,
    theme,
    view::{AppAssets, MainView, window_options},
};

actions!(lan_mouse, [CloseWindow, Minimize, OpenSettings, Quit]);

/// What the frontend has to know about the program it is part of.
pub struct Options {
    pub version: String,
    pub local_commit: [u8; 8],
    /// `None` if nothing is logged to a file
    pub log_dir: Option<PathBuf>,
    pub daemon: Box<dyn Daemon>,
}

/// The parts that live as long as the application.
struct Frontend {
    controller: Entity<Controller>,
    window: Option<AnyWindowHandle>,
    _subscriptions: Vec<Subscription>,
    #[cfg(target_os = "macos")]
    status_item: Option<crate::macos::status_item::StatusItem>,
}

impl Global for Frontend {}

/// Starts the daemon if necessary and shows the window until the user quits.
///
/// On macOS this never returns: the application exits when the user quits, after
/// the daemon has been stopped.
pub fn run(options: Options) {
    let app = application();
    // clicking the application again while it runs without a window
    app.on_reopen(present);
    app.run(move |cx| {
        let hidden = std::env::var_os("LAN_MOUSE_HIDDEN").is_some();
        #[cfg(target_os = "macos")]
        let hidden = hidden || crate::macos::launched_at_login();
        init(cx);
        let daemon = Arc::new(Mutex::new(Some(options.daemon)));
        let model = Model::new(
            hostname(),
            options.version,
            options.local_commit,
            Instant::now(),
        );
        let controller = cx.new(|cx| {
            let mut this = Controller::new(model, Lang::of_system(), Some(daemon));
            this.log_dir = options.log_dir;
            this.follow(link::start(), cx);
            this.restart_service(cx);
            this
        });
        install(controller.clone(), cx);
        cx.on_app_quit(move |cx| {
            // the application exits right after this
            controller.update(cx, |this, _| this.stop_service());
            async {}
        })
        .detach();
        #[cfg(target_os = "macos")]
        watch_permissions(cx);
        if !hidden {
            present(cx);
        }
    });
}

pub(crate) fn application() -> Application {
    let app = gpui_kit::application().with_assets(AppAssets);
    if cfg!(target_os = "macos") {
        // there is a menu bar item instead of the Dock icon
        app.with_quit_mode(QuitMode::Explicit)
            .with_windowing(WindowingRequest::Headless)
    } else {
        app
    }
}

fn hostname() -> String {
    let name = hostname::get().unwrap_or_default();
    let name = name.to_string_lossy();
    name.split('.').next().unwrap_or_default().to_owned()
}

pub(crate) fn init(cx: &mut App) {
    gpui_kit::init(cx);
    component::set_locale(Lang::of_system().locale());
    follow_appearance(cx);
    #[cfg(target_os = "macos")]
    const KEYS: [&str; 4] = ["cmd-w", "cmd-m", "cmd-,", "cmd-q"];
    #[cfg(not(target_os = "macos"))]
    const KEYS: [&str; 4] = ["ctrl-w", "ctrl-m", "ctrl-,", "ctrl-q"];
    cx.bind_keys([
        KeyBinding::new(KEYS[0], CloseWindow, None),
        KeyBinding::new(KEYS[1], Minimize, None),
        KeyBinding::new(KEYS[2], OpenSettings, None),
        KeyBinding::new(KEYS[3], Quit, None),
    ]);
    cx.on_action(|_: &CloseWindow, cx| {
        with_window(cx, |window, _| window.remove_window());
    });
    cx.on_action(|_: &Minimize, cx| {
        with_window(cx, |window, _| window.minimize_window());
    });
    cx.on_action(|_: &OpenSettings, cx| show_settings(cx));
    cx.on_action(|_: &Quit, cx| cx.quit());
}

pub(crate) fn follow_appearance(cx: &mut App) {
    let dark = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    theme::apply(dark, cx);
}

/// Makes the application use a controller, and adds the menu bar item.
pub(crate) fn install(controller: Entity<Controller>, cx: &mut App) {
    #[allow(unused_mut)]
    let mut subscriptions = vec![cx.subscribe(&controller, |_, event, cx| {
        if matches!(event, ControllerEvent::ShowWindow) {
            present(cx);
        }
    })];
    #[cfg(target_os = "macos")]
    let status_item = {
        use crate::macos::{login_item, status_item::StatusItem};
        controller.update(cx, |this, _| this.login_item = login_item::state());
        subscriptions.push(cx.observe(&controller, |_, cx| update_status_item(cx)));
        StatusItem::new().map(|(item, chosen)| {
            cx.spawn(async move |cx| {
                while let Ok(index) = chosen.recv().await {
                    cx.update(|cx| on_menu(index, cx));
                }
            })
            .detach();
            item
        })
    };
    cx.set_global(Frontend {
        controller,
        window: None,
        _subscriptions: subscriptions,
        #[cfg(target_os = "macos")]
        status_item,
    });
    #[cfg(target_os = "macos")]
    update_status_item(cx);
}

fn with_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) -> bool {
    let Some(window) = cx.global::<Frontend>().window else {
        return false;
    };
    window.update(cx, |_, window, cx| f(window, cx)).is_ok()
}

/// Shows the window, a new one if it was closed.
pub(crate) fn present(cx: &mut App) {
    if cx.try_global::<Frontend>().is_none() {
        return;
    }
    if with_window(cx, |window, _| window.activate_window()) {
        cx.activate(true);
        return;
    }
    open_window(size(px(880.), px(600.)), true, cx).detach();
}

pub(crate) fn open_window(size: Size<Pixels>, activate: bool, cx: &mut App) -> Task<()> {
    let controller = cx.global::<Frontend>().controller.clone();
    let options = WindowOptions {
        focus: activate,
        ..window_options(size, cx)
    };
    let window = gpui_kit::open_window(options, cx, move |window, cx| {
        window
            .observe_window_appearance(|_, cx| follow_appearance(cx))
            .detach();
        cx.new(|cx| MainView::new(controller, window, cx))
    });
    cx.spawn(async move |cx| match window.await {
        Ok((window, _)) => cx.update(|cx| {
            cx.global_mut::<Frontend>().window = Some(window);
            if activate {
                let _ = window.update(cx, |_, window, _| window.activate_window());
                cx.activate(true);
            }
        }),
        Err(e) => log::error!("could not open the window: {e}"),
    })
}

fn show_settings(cx: &mut App) {
    let controller = cx.global::<Frontend>().controller.clone();
    controller.update(cx, |this, cx| this.show(Page::Settings, cx));
    present(cx);
}

#[cfg(target_os = "macos")]
fn update_status_item(cx: &mut App) {
    let this = cx.global::<Frontend>().controller.read(cx);
    let menu = crate::menu::menu(&this.model, this.lang);
    if let Some(item) = &mut cx.global_mut::<Frontend>().status_item {
        item.show(menu);
    }
}

#[cfg(target_os = "macos")]
fn on_menu(index: usize, cx: &mut App) {
    use crate::menu::Action;
    let frontend = cx.global::<Frontend>();
    let controller = frontend.controller.clone();
    let action = frontend.status_item.as_ref().and_then(|i| i.action(index));
    match action {
        None => {}
        Some(Action::TakeBack) => controller.update(cx, |this, cx| {
            this.send(FrontendRequest::ReleaseCapture, cx);
        }),
        Some(Action::Toggle(handle, on)) => controller.update(cx, |this, cx| {
            this.act(cx, |model| model.set_active(handle, on));
        }),
        Some(Action::Restart) => controller.update(cx, |this, cx| this.restart_service(cx)),
        Some(Action::Open) => present(cx),
        Some(Action::Settings) => show_settings(cx),
        Some(Action::Quit) => cx.quit(),
    }
}

/// Asks for missing permissions once and follows whether they are granted.
#[cfg(target_os = "macos")]
fn watch_permissions(cx: &mut App) {
    use crate::model::Permissions;
    use lan_mouse_macos::*;

    fire_initial_prompts();
    let current = || Permissions {
        accessibility: accessibility_granted(),
        input_monitoring: input_monitoring_granted(),
    };
    let controller = cx.global::<Frontend>().controller.clone();
    let mut last = current();
    controller.update(cx, |this, _| this.model.permissions = Some(last));
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let now = current();
            if now == last {
                continue;
            }
            log::info!("permissions changed: {last:?} -> {now:?}");
            let before = std::mem::replace(&mut last, now);
            cx.update(|cx| {
                controller.update(cx, |this, cx| {
                    this.model.permissions = Some(now);
                    cx.notify();
                });
                match (before.accessibility, now.accessibility) {
                    (true, false) => {
                        // An event tap that is active without the permission can
                        // block all input until its process is gone.
                        log::warn!(
                            "Accessibility revoked — quitting to avoid wedging system input"
                        );
                        cx.quit();
                    }
                    (false, true) => {
                        // the running processes do not get the permission
                        match relaunch_bundle() {
                            Ok(()) => cx.quit(),
                            Err(e) => {
                                log::warn!("cannot relaunch: {e}");
                                controller.update(cx, |this, cx| {
                                    this.send(FrontendRequest::EnableCapture, cx);
                                    this.send(FrontendRequest::EnableEmulation, cx);
                                });
                                present(cx);
                            }
                        }
                    }
                    _ => {}
                }
            });
        }
    })
    .detach();
}
