//! The window.

mod desk;
mod details;
mod dialogs;
mod pages;
mod widgets;

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        dialog::DialogId,
        input::{InputEvent, InputState},
        notification::Notification,
        *,
    },
    *,
};
use lan_mouse_ipc::{ClientHandle, FrontendRequest};

use crate::{
    controller::{Controller, ControllerEvent},
    model::{Dialog, Effect, Model, Page, Screen, Toast},
    theme::{BAR_HEIGHT, TextStyles, colors},
};
use desk::Drag;
use details::AdvancedForm;
use dialogs::DialogView;
pub use widgets::AppAssets;
use widgets::{ghost, icon, line, secondary};

pub struct MainView {
    pub controller: Entity<Controller>,
    /// the dialog that is open and the state of the model it belongs to
    dialog: Option<(DialogId, Dialog)>,
    advanced: Option<AdvancedForm>,
    desk_size: Rc<Cell<Option<gpui_kit::Size<Pixels>>>>,
    /// the device that is being dragged
    drag: Option<Drag>,
    _subscriptions: Vec<Subscription>,
}

pub fn window_options(size: gpui_kit::Size<Pixels>, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        window_min_size: Some(self::size(px(760.), px(560.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Lan Mouse".into()),
            traffic_light_position: Some(point(px(16.), px(18.))),
            ..TitleBar::title_bar_options()
        }),
        app_id: Some("de.feschber.LanMouse".into()),
        ..TitleBar::window_options()
    }
}

impl MainView {
    pub fn new(
        controller: Entity<Controller>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.entity().downgrade();
        let own_window = window.window_handle();
        let subscriptions = vec![
            // wherever the focus is
            cx.intercept_keystrokes(move |event, window, cx| {
                if event.keystroke.key == "escape" && window.window_handle() == own_window {
                    let _ = view.update(cx, |this, cx| this.cancel_drag(window, cx));
                }
            }),
            cx.observe_in(&controller, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&controller, window, |this, _, event, window, cx| {
                if let ControllerEvent::Toast(toast) = event {
                    this.show_toast(toast, window, cx);
                }
            }),
        ];
        // the window has no `WindowState` before the first frame
        cx.on_next_frame(window, |this, window, cx| this.sync(window, cx));
        Self {
            controller,
            dialog: None,
            advanced: None,
            desk_size: Default::default(),
            drag: None,
            _subscriptions: subscriptions,
        }
    }

    fn act(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Model) -> Vec<Effect>) {
        self.controller.update(cx, |this, cx| this.act(cx, f));
    }

    fn request(&self, request: FrontendRequest, cx: &mut Context<Self>) {
        self.controller
            .update(cx, |this, cx| this.send(request, cx));
    }

    fn open(&self, dialog: Dialog, cx: &mut Context<Self>) {
        self.controller.update(cx, |this, cx| this.open(dialog, cx));
    }

    /// Makes the window show the dialog and the form the model asks for.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = &self.controller.read(cx).model;
        let wanted = model.dialog.as_ref().map(dialogs::identity);
        let advanced = model.advanced.then(|| model.selected()).flatten();
        if self.dialog.as_ref().map(|(_, dialog)| dialog) != wanted.as_ref() {
            if let Some((id, _)) = self.dialog.take() {
                window.close_dialog_by_id(id, cx);
            }
            self.dialog =
                wanted.map(|dialog| (self.open_dialog(dialog.clone(), window, cx), dialog));
        }
        if self.advanced.as_ref().map(|form| form.handle) != advanced {
            self.advanced = advanced.map(|handle| self.advanced_form(handle, window, cx));
        }
    }

    fn open_dialog(&self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) -> DialogId {
        let controller = self.controller.clone();
        let width = dialogs::width(&dialog);
        // a click next to it must not discard what was typed
        let closable = matches!(dialog, Dialog::RemoveDevice(_) | Dialog::RemoveTrusted(_));
        let content = {
            let (controller, dialog) = (controller.clone(), dialog.clone());
            cx.new(|cx| DialogView::new(controller, dialog, window, cx))
        };
        let focused = Rc::new(Cell::new(false));
        window.open_dialog(cx, move |this, window, cx| {
            if !focused.replace(true) {
                let content = content.clone();
                window.defer(cx, move |window, cx| {
                    content.update(cx, |this, cx| this.focus(window, cx))
                });
            }
            let (controller, dialog) = (controller.clone(), dialog.clone());
            this.w(px(width))
                .p_6()
                .bg(colors(cx).raised)
                .centered()
                .close_button(false)
                .overlay_closable(closable)
                .child(content.clone())
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| {
                    controller.update(cx, |this, cx| {
                        let current = this.model.dialog.as_ref().map(dialogs::identity);
                        if current.as_ref() == Some(&dialog) {
                            this.model.close_dialog(Some(Instant::now()));
                            cx.notify();
                        }
                    });
                })
        })
    }

    fn advanced_form(
        &self,
        handle: ClientHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AdvancedForm {
        let this = self.controller.read(cx);
        let lang = this.lang;
        let device = &this.model.devices[&handle];
        let (address, port) = (device.address(), device.config.port.to_string());
        let enter = device.config.cmd.clone().unwrap_or_default();
        let leave = device.config.leave_cmd.clone().unwrap_or_default();
        let mut input = |value: String, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let host = input(address, lang.host_example());
        let port = input(port, "");
        let enter = input(enter, lang.command_empty());
        let leave = input(leave, lang.command_empty());
        let subscriptions = [&host, &port, &enter, &leave]
            .map(|input| {
                cx.subscribe_in(input, window, |this, input, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        this.save_advanced(input, cx);
                    }
                })
            })
            .into();
        AdvancedForm {
            handle,
            host,
            port,
            enter,
            leave,
            host_error: None,
            port_error: None,
            _subscriptions: subscriptions,
        }
    }

    /// Saves one field of the advanced options when it was edited.
    fn save_advanced(&mut self, input: &Entity<InputState>, cx: &mut Context<Self>) {
        let Some(form) = &mut self.advanced else {
            return;
        };
        let (value, handle) = (input.read(cx).value(), form.handle);
        let error = |result: Result<Vec<Effect>, _>, target: &mut Option<_>| {
            *target = result.as_ref().err().copied();
            result.unwrap_or_default()
        };
        self.controller.update(cx, |this, cx| {
            this.act(cx, |model| {
                if *input == form.host {
                    error(model.set_address(handle, &value), &mut form.host_error)
                } else if *input == form.port {
                    error(model.set_device_port(handle, &value), &mut form.port_error)
                } else if *input == form.enter {
                    model.set_enter_command(handle, &value)
                } else {
                    model.set_leave_command(handle, &value)
                }
            });
        });
        cx.notify();
    }

    fn show_toast(&self, toast: &Toast, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.controller.read(cx).lang.toast(toast);
        let notification = match toast {
            Toast::Error(_) | Toast::PortFailed(_) => Notification::error(text),
            _ => Notification::info(text),
        };
        window.push_notification(notification, cx);
    }

    fn copy_fingerprint(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = self.controller.read(cx);
        let lang = this.lang;
        if let Some(fingerprint) = this.model.fingerprint.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(fingerprint));
            window.push_notification(Notification::success(lang.fingerprint_copied()), cx);
        }
    }

    fn set_login_item(&self, on: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.controller
            .update(cx, |this, cx| this.set_login_item(on, cx));
    }

    fn render_title_bar(&self, screen: Screen, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, online) = (this.lang, this.online());
        let text = match screen {
            Screen::Settings => lang.settings(),
            _ => "Lan Mouse",
        };
        // space for the buttons of the window
        let left = h_flex()
            .w(px(220.))
            .pl(px(if cfg!(target_os = "macos") { 84. } else { 12. }));
        let left = match screen {
            Screen::Settings => left.child(
                ghost("back", lang.back(), cx)
                    .on_click(cx.listener(|this, _, _, cx| this.leave_settings(cx))),
            ),
            _ => left,
        };
        let right = h_flex().w(px(220.)).pr_3().gap_2().justify_end();
        let settings = Button::new("settings")
            .ghost()
            .icon(icon("settings", 16., c.text))
            .size(px(32.))
            .accessibility_label(lang.settings())
            .tooltip(lang.settings())
            .on_click(cx.listener(|this, _, _, cx| {
                this.controller
                    .update(cx, |this, cx| this.show(Page::Settings, cx));
            }));
        let add = secondary("add", lang.add_device())
            .disabled(!online)
            .on_click(cx.listener(|this, _, _, cx| this.open(Dialog::AddDevice, cx)));
        let right = match screen {
            Screen::Desk => right.child(add).child(settings),
            Screen::NoDevices | Screen::Starting => right.child(settings),
            Screen::Permissions | Screen::Settings => right,
        };
        TitleBar::new()
            .h(BAR_HEIGHT)
            .px_0()
            .flex_none()
            .bg(c.window)
            .border_b_1()
            .border_color(c.line)
            .child(
                h_flex()
                    .flex_1()
                    .h_full()
                    .child(left)
                    .child(
                        h_flex()
                            .flex_1()
                            .justify_center()
                            .child(div().body_strong().text_color(c.text).child(text)),
                    )
                    .child(right),
            )
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let model = &self.controller.read(cx).model;
        let (screen, problem) = (model.screen(), model.banner(Instant::now()));
        let page = match screen {
            Screen::Starting => self.render_starting(cx).into_any_element(),
            Screen::Permissions => self.render_permissions(cx).into_any_element(),
            Screen::NoDevices => self.render_no_devices(cx).into_any_element(),
            Screen::Settings => self.render_settings(cx).into_any_element(),
            Screen::Desk => h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_desk(window, cx))
                        .child(line(cx))
                        .child(self.render_hint(cx)),
                )
                .child(div().w(px(1.)).h_full().flex_none().bg(c.line))
                .children(self.render_details(cx))
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(c.window)
            .text_color(c.text)
            .body()
            .child(self.render_title_bar(screen, cx))
            .children(problem.map(|problem| {
                v_flex()
                    .w_full()
                    .flex_none()
                    .child(self.render_problem(problem, cx))
                    .child(line(cx))
            }))
            .child(page)
    }
}

#[cfg(test)]
mod tests;
