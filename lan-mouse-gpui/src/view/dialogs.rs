//! The content of every dialog.

use std::time::Instant;

use gpui_kit::{
    component::{
        input::{InputEvent, InputState},
        *,
    },
    *,
};
use lan_mouse_ipc::{ClientHandle, DEFAULT_PORT, DEFAULT_RELEASE_BIND, FrontendRequest};

use super::{pages::nearby_list, widgets::*};
use crate::{
    controller::Controller,
    model::{Dialog, Effect, Model},
    release_bind::{Recorder, key_caps as caps_of},
    strings::Lang,
    theme::{RADIUS_M, TextStyles, colors},
    validate::{InputError, fingerprint_lines},
};

pub struct DialogView {
    controller: Entity<Controller>,
    dialog: Dialog,
    /// address, name or port
    first: Entity<InputState>,
    /// port or fingerprint
    second: Entity<InputState>,
    first_error: Option<InputError>,
    second_error: Option<InputError>,
    /// has the keyboard while a combination is recorded
    capture: FocusHandle,
    #[cfg(target_os = "macos")]
    _monitor: Option<crate::macos::key_monitor::KeyMonitor>,
    _subscriptions: Vec<Subscription>,
}

/// The dialog without the state that changes while it is open.
pub fn identity(dialog: &Dialog) -> Dialog {
    match dialog {
        Dialog::ReleaseBind(_) => Dialog::ReleaseBind(Recorder::default()),
        dialog => dialog.clone(),
    }
}

pub fn width(dialog: &Dialog) -> f32 {
    match dialog {
        Dialog::AddDevice | Dialog::TrustPeer { .. } | Dialog::AddFingerprint => 480.,
        Dialog::PairingCode { .. } => 440.,
        _ => 420.,
    }
}

impl DialogView {
    pub fn new(
        controller: Entity<Controller>,
        dialog: Dialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = controller.read(cx);
        let lang = this.lang;
        let port = this.model.port.unwrap_or(DEFAULT_PORT).to_string();
        let (first, second) = match &dialog {
            Dialog::AddDevice => (
                (String::new(), lang.host_example()),
                (DEFAULT_PORT.to_string(), ""),
            ),
            Dialog::TrustPeer { name, .. } => {
                ((name.clone(), lang.name_example()), (String::new(), ""))
            }
            Dialog::AddFingerprint => (
                (String::new(), lang.name_example()),
                (String::new(), "ab:cd:…"),
            ),
            Dialog::Port => ((port, ""), (String::new(), "")),
            _ => Default::default(),
        };
        let mut input = |(value, placeholder): (String, &'static str)| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let (first, second) = (input(first), input(second));
        let mut subscriptions = vec![cx.observe(&controller, |_, _, cx| cx.notify())];
        for input in [&first, &second] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        this.first_error = None;
                        this.second_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.submit(cx),
                    _ => {}
                },
            ));
        }
        let capture = cx.focus_handle().tab_stop(true).tab_index(0);
        #[cfg(target_os = "macos")]
        let monitor = matches!(dialog, Dialog::ReleaseBind(_)).then(|| {
            subscriptions.push(cx.on_blur(&capture, window, |this, _, cx| {
                this.record(cx, Recorder::release_all);
            }));
            crate::macos::key_monitor::KeyMonitor::new(
                capture.clone(),
                controller.clone(),
                window,
                cx,
            )
        });
        Self {
            controller,
            dialog,
            first,
            second,
            first_error: None,
            second_error: None,
            capture,
            #[cfg(target_os = "macos")]
            _monitor: monitor.flatten(),
            _subscriptions: subscriptions,
        }
    }

    /// Focuses what the user is going to use first.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self.dialog {
            Dialog::AddDevice
            | Dialog::TrustPeer { .. }
            | Dialog::AddFingerprint
            | Dialog::Port => {
                self.first.update(cx, |input, cx| input.focus(window, cx));
            }
            Dialog::ReleaseBind(_) => self.capture.focus(window, cx),
            _ => {}
        }
    }

    fn act(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Model) -> Vec<Effect>) {
        self.controller.update(cx, |this, cx| this.act(cx, f));
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn record(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Recorder)) {
        self.controller.update(cx, |this, cx| {
            if let Some(Dialog::ReleaseBind(recorder)) = &mut this.model.dialog {
                f(recorder);
                cx.notify();
            }
        });
    }

    /// Does what the dialog offers, or shows what is missing.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let first = self.first.read(cx).value();
        let second = self.second.read(cx).value();
        let (mut first_error, mut second_error) = (None, None);
        let mut check = |result: Result<Vec<Effect>, InputError>| {
            result.unwrap_or_else(|e| {
                match e {
                    InputError::PortInvalid if matches!(self.dialog, Dialog::AddDevice) => {
                        second_error = Some(e)
                    }
                    InputError::FingerprintMissing
                    | InputError::FingerprintInvalid
                    | InputError::FingerprintOwn => second_error = Some(e),
                    _ => first_error = Some(e),
                }
                vec![]
            })
        };
        self.controller.update(cx, |this, cx| {
            this.act(cx, |model| match &self.dialog {
                Dialog::AddDevice => check(model.add_device(&first, &second)),
                Dialog::TrustPeer { fingerprint, .. } => check(model.trust(fingerprint, &first)),
                Dialog::AddFingerprint => check(model.trust(&second, &first)),
                Dialog::Port => check(model.change_port(&first)),
                Dialog::ReleaseBind(_) => model.save_release_bind(),
                Dialog::RemoveDevice(handle) => model.delete_device(*handle),
                Dialog::RemoveTrusted(fingerprint) => {
                    model.close_dialog(None);
                    vec![Effect::Request(FrontendRequest::RemoveAuthorizedKey(
                        fingerprint.clone(),
                    ))]
                }
                Dialog::PairingCode { .. } => {
                    model.close_dialog(None);
                    vec![]
                }
            })
        });
        self.first_error = first_error;
        self.second_error = second_error;
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.act(cx, |model| {
            model.close_dialog(Some(Instant::now()));
            vec![]
        });
    }

    fn buttons(
        &self,
        cancel: &'static str,
        confirm: &'static str,
        destructive: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = colors(cx);
        let confirm = if destructive {
            secondary("confirm", confirm)
                .text_color(c.bad)
                .border_color(c.bad)
        } else {
            primary("confirm", confirm)
        };
        h_flex()
            .w_full()
            .justify_end()
            .gap_2()
            .child(
                secondary("cancel", cancel).on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .child(
                confirm
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            )
    }

    fn text(&self, text: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .body()
            .text_color(colors(cx).text_secondary)
            .child(text.into())
    }

    fn intro(&self, heading: SharedString, text: impl Into<SharedString>, cx: &App) -> Div {
        v_flex()
            .gap(px(6.))
            .child(title(heading))
            .child(self.text(text, cx))
    }

    fn confirm_removal(
        &self,
        name: String,
        text: &'static str,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .gap_4()
            .child(self.intro(lang.remove_title(&name).into(), text, cx))
            .child(self.buttons(lang.cancel(), lang.remove(), true, true, cx))
    }

    fn device_name(&self, handle: ClientHandle, cx: &App) -> String {
        self.controller.read(cx).model.name(handle)
    }
}

impl Render for DialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let lang = self.controller.read(cx).lang;
        let error = |error: Option<InputError>| error.map(|e| lang.input_error(e));
        let (first_error, second_error) = (error(self.first_error), error(self.second_error));
        let content = v_flex().gap_4().text_color(c.text);
        match self.dialog.clone() {
            Dialog::AddDevice => {
                let nearby = &self.controller.read(cx).model.nearby;
                let nearby = (!nearby.is_empty()).then(|| nearby_list(nearby, lang, cx));
                let fields = h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(field(
                        lang.host(),
                        &self.first,
                        first_error,
                        true,
                        cx,
                    )))
                    .child(div().w(px(88.)).flex_none().child(field(
                        lang.port(),
                        &self.second,
                        second_error,
                        true,
                        cx,
                    )));
                let content = content.child(title(lang.add_device()));
                match nearby {
                    Some(nearby) => content
                        .child(
                            v_flex()
                                .gap_2()
                                .child(div().body_strong().child(lang.nearby()))
                                .child(nearby),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .child(div().body_strong().child(lang.manual()))
                                .child(fields),
                        ),
                    None => content
                        .child(self.text(lang.empty_text(), cx))
                        .child(fields),
                }
                .child(self.buttons(
                    lang.cancel(),
                    lang.connect(),
                    false,
                    true,
                    cx,
                ))
            }
            Dialog::TrustPeer { fingerprint, .. } => content
                .child(self.intro(lang.trust_title().into(), lang.trust_text(), cx))
                .child(
                    div()
                        .id("fingerprint")
                        .role(Role::Label)
                        .aria_label(format!("{}: {fingerprint}", lang.fingerprint()))
                        .w_full()
                        .p_3()
                        .rounded(RADIUS_M)
                        .bg(c.muted)
                        .mono(cx)
                        .children(fingerprint_lines(&fingerprint)),
                )
                .child(field(lang.name(), &self.first, first_error, false, cx))
                .child(self.text(lang.trust_risk(), cx))
                .child(self.buttons(lang.not_now(), lang.trust(), false, true, cx)),
            Dialog::AddFingerprint => content
                .child(self.intro(
                    lang.add_fingerprint().into(),
                    lang.add_fingerprint_text(),
                    cx,
                ))
                .child(field(lang.name(), &self.first, first_error, false, cx))
                .child(field(
                    lang.fingerprint(),
                    &self.second,
                    second_error,
                    true,
                    cx,
                ))
                .child(self.text(lang.trust_risk(), cx))
                .child(self.buttons(lang.cancel(), lang.trust(), false, true, cx)),
            Dialog::PairingCode { name, code } => content
                .child(self.intro(lang.pair_title(&name).into(), lang.pair_question(&name), cx))
                .child(
                    h_flex()
                        .w_full()
                        .h(px(96.))
                        .justify_center()
                        .rounded(RADIUS_M)
                        .bg(c.muted)
                        .code(cx)
                        .child(code),
                )
                .child(self.text(lang.pair_note(&name), cx))
                .child(self.buttons(lang.code_different(), lang.code_same(), false, true, cx)),
            Dialog::ReleaseBind(_) => {
                let recorder = match &self.controller.read(cx).model.dialog {
                    Some(Dialog::ReleaseBind(recorder)) => recorder.clone(),
                    _ => Recorder::default(),
                };
                let caps = caps_of(recorder.combination());
                let names: Vec<_> = caps
                    .iter()
                    .map(|cap| lang.sided_key(cap.side, &cap.symbol))
                    .collect();
                let focused = self.capture.is_focused(window);
                let capture = self.capture.clone();
                content
                    .child(self.intro(
                        lang.release_bind_title().into(),
                        lang.release_bind_text(),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .id("capture")
                            .track_focus(&self.capture)
                            .on_click(move |_, window, cx| capture.focus(window, cx))
                            .role(Role::Button)
                            .aria_label(lang.release_bind_field())
                            .aria_value(names.join(" "))
                            .w_full()
                            .h(px(80.))
                            .justify_center()
                            .rounded(RADIUS_M)
                            .border_1()
                            .border_color(if focused { c.accent } else { c.line_strong })
                            .child(key_caps(&caps, true, lang, cx).gap_2()),
                    )
                    .children((recorder.combination().len() < 2).then(|| {
                        div()
                            .caption()
                            .text_color(c.text_secondary)
                            .child(lang.release_bind_few())
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .child(ghost("default", lang.restore_default(), cx).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.record(cx, |recorder| {
                                        *recorder = Recorder::new(DEFAULT_RELEASE_BIND.to_vec());
                                    });
                                }),
                            ))
                            .child(self.buttons(
                                lang.cancel(),
                                lang.save(),
                                false,
                                recorder.can_save(),
                                cx,
                            )),
                    )
            }
            Dialog::Port => content
                .child(self.intro(lang.port_title().into(), lang.port_dialog_text(), cx))
                .child(field(lang.port(), &self.first, first_error, true, cx))
                .child(self.buttons(lang.cancel(), lang.save(), false, true, cx)),
            Dialog::RemoveDevice(handle) => {
                let name = self.device_name(handle, cx);
                self.confirm_removal(name, lang.remove_device_text(), lang, cx)
            }
            Dialog::RemoveTrusted(fingerprint) => {
                let trusted = &self.controller.read(cx).model.trusted;
                let name = match trusted.get(&fingerprint).map(String::as_str) {
                    None | Some("") => lang.unnamed().to_owned(),
                    Some(name) => name.to_owned(),
                };
                self.confirm_removal(name, lang.remove_trusted_text(), lang, cx)
            }
        }
    }
}
