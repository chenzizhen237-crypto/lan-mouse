//! The panel at the right with everything about the selected device.

use gpui_kit::{
    component::{input::InputState, switch::Switch, *},
    prelude::FluentBuilder,
    *,
};
use lan_mouse_ipc::{ClientHandle, FrontendRequest, Position};

use super::{MainView, widgets::*};
use crate::{
    model::{CheckKind, CheckResult, Dialog, Failure, Status},
    theme::{DETAILS_WIDTH, RADIUS_M, RADIUS_S, TextStyles, colors},
    validate::InputError,
};

/// The text fields of the advanced options.
pub(super) struct AdvancedForm {
    pub handle: ClientHandle,
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub enter: Entity<InputState>,
    pub leave: Entity<InputState>,
    pub host_error: Option<InputError>,
    pub port_error: Option<InputError>,
    pub _subscriptions: Vec<Subscription>,
}

impl MainView {
    pub(super) fn render_details(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let c = colors(cx);
        let handle = self.controller.read(cx).model.selected()?;
        let content = if self.controller.read(cx).model.advanced {
            self.render_advanced(handle, cx).into_any_element()
        } else {
            self.render_overview(handle, window, cx).into_any_element()
        };
        Some(
            div()
                .id("details")
                .w(DETAILS_WIDTH)
                .h_full()
                .flex_none()
                .bg(c.window)
                .overflow_y_scroll()
                .child(div().min_h_full().flex().flex_col().p_5().child(content)),
        )
    }

    fn render_overview(
        &self,
        handle: ClientHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model, online) = (this.lang, &this.model, this.online());
        let device = &model.devices[&handle];
        let status = model.status(handle);
        let name = model.name(handle);
        let status_color = match status {
            Status::Here => c.accent_text,
            Status::Connected => c.ok,
            status if status.is_error() => c.bad,
            _ => c.text_secondary,
        };
        let status_line = lang.status_line(status, device.extra.latency_ms);
        let explanation = lang.explanation(status, &name, &device.address());
        let maybe_rejected = (status == Status::NotConnected)
            .then(|| model.last_rejected.clone())
            .flatten();
        let pos = device.config.pos;
        let active = device.state.active;
        let toggle = Switch::new("enabled")
            .checked(active)
            .disabled(!online)
            .accessibility_label(lang.enabled())
            .on_click(cx.listener(move |this, active: &bool, _, cx| {
                let active = *active;
                this.act(cx, |model| model.set_active(handle, active));
            }));
        let head = h_flex()
            .w_full()
            .gap_2()
            .justify_between()
            .child(
                v_flex()
                    .min_w_0()
                    .child(title(name.clone()).truncate())
                    .child(div().caption().text_color(status_color).child(status_line)),
            )
            .child(toggle);
        let content = v_flex().w_full().flex_1().gap_4().child(head);
        let content = if status.is_error() {
            content
                .children(explanation.map(|text| div().body().child(text)))
                // as wide as its label
                .children(
                    self.solution(handle, status, cx)
                        .map(|button| h_flex().child(button)),
                )
                .child(line(cx))
                .child(self.render_checks(handle, cx))
        } else {
            content
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .body()
                                .text_color(c.text_secondary)
                                .child(lang.position()),
                        )
                        .child(self.position_control(handle, pos, online, window, cx)),
                )
                .children(
                    explanation
                        .map(|text| div().caption().text_color(c.text_secondary).child(text)),
                )
                .children(maybe_rejected.map(|fingerprint| {
                    v_flex()
                        .gap_1()
                        .items_start()
                        .child(
                            div()
                                .caption()
                                .text_color(c.text_secondary)
                                .child(lang.maybe_rejected(&name)),
                        )
                        .child(self.review_button(fingerprint, cx))
                }))
                .child(line(cx))
                .child(self.render_facts(handle, cx))
        };
        content.child(div().flex_1()).child(
            h_flex()
                .w_full()
                .justify_between()
                .child(
                    ghost("advanced", lang.advanced(), cx)
                        .disabled(!online)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_advanced(handle, cx)),
                        ),
                )
                .child(
                    danger("remove", lang.remove(), cx)
                        .disabled(!online)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open(Dialog::RemoveDevice(handle), cx);
                        })),
                ),
        )
    }

    pub(super) fn open_advanced(&mut self, handle: ClientHandle, cx: &mut Context<Self>) {
        self.controller.update(cx, |this, cx| {
            this.model.select(handle);
            this.model.advanced = true;
            cx.notify();
        });
    }

    fn review_button(&self, fingerprint: String, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.controller.read(cx).lang;
        secondary("review", lang.review_peer())
            .on_click(cx.listener(move |this, _, _, cx| {
                let fingerprint = fingerprint.clone();
                this.act(cx, |model| {
                    model.review_peer(fingerprint);
                    vec![]
                });
            }))
            .into_any_element()
    }

    /// The button that helps most if a device cannot be reached.
    fn solution(
        &self,
        handle: ClientHandle,
        status: Status,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let this = self.controller.read(cx);
        let lang = this.lang;
        let device = &this.model.devices[&handle];
        Some(match status {
            Status::NotTrustedByPeer => primary("copy", lang.copy_fingerprint())
                .on_click(cx.listener(|this, _, window, cx| this.copy_fingerprint(window, cx)))
                .into_any_element(),
            Status::PeerNotTrusted => match &device.failure {
                Some(Failure::PeerNotTrusted { fingerprint }) => {
                    self.review_button(fingerprint.clone(), cx)
                }
                _ => return None,
            },
            Status::NoAddress if device.config.hostname.is_some() => {
                primary("resolve", lang.look_up_again())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.request(FrontendRequest::ResolveDns(handle), cx);
                    }))
                    .into_any_element()
            }
            Status::NoAddress | Status::NoAnswer => {
                primary("change-address", lang.change_address())
                    .on_click(cx.listener(move |this, _, _, cx| this.open_advanced(handle, cx)))
                    .into_any_element()
            }
            _ => return None,
        })
    }

    fn position_control(
        &self,
        handle: ClientHandle,
        current: Position,
        online: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = colors(cx);
        let lang = self.controller.read(cx).lang;
        let sides = [
            (Position::Left, "arrow-left"),
            (Position::Right, "arrow-right"),
            (Position::Top, "arrow-up"),
            (Position::Bottom, "arrow-down"),
        ];
        let buttons = sides.map(|(pos, symbol)| {
            let on = pos == current;
            let color = if on { c.accent_text } else { c.text_secondary };
            let button = v_flex()
                .id(symbol)
                .flex_1()
                .items_center()
                .gap(px(2.))
                .py(px(6.))
                .rounded(RADIUS_S)
                .role(Role::RadioButton)
                .aria_label(lang.side(pos))
                .aria_toggled(if on { Toggled::True } else { Toggled::False })
                .when(on, |this| this.bg(c.accent_soft))
                .child(icon(symbol, 16., color))
                .child(div().caption().text_color(color).child(lang.side(pos)))
                .when(online, |this| {
                    this.cursor_pointer()
                        .when(!on, |this| this.hover(|style| style.bg(c.muted)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.act(cx, |model| model.move_device(handle, pos));
                        }))
                });
            if online {
                focusable(button, symbol, window, cx)
            } else {
                button.opacity(0.5).into_any_element()
            }
        });
        h_flex()
            .id("position")
            .role(Role::RadioGroup)
            .aria_label(lang.position())
            .w_full()
            .p(px(2.))
            .gap(px(2.))
            .rounded(RADIUS_M)
            .border_1()
            .border_color(c.line)
            .children(buttons)
    }

    fn render_facts(&self, handle: ClientHandle, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model) = (this.lang, &this.model);
        let device = &model.devices[&handle];
        let row = |label: &'static str, value: AnyElement| {
            h_flex()
                .w_full()
                .h(px(32.))
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .body()
                        .text_color(c.text_secondary)
                        .child(label),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .justify_end()
                        .gap_2()
                        .child(value),
                )
        };
        let text = |text: String| div().body().truncate().child(text).into_any_element();
        let address = match device.ips().first() {
            Some(ip) => ip.to_string(),
            None => device.address(),
        };
        v_flex()
            .w_full()
            .child(row(
                lang.address(),
                div().mono(cx).truncate().child(address).into_any_element(),
            ))
            .children(
                device
                    .extra
                    .system
                    .clone()
                    .map(|system| row(lang.system(), text(system))),
            )
            .children(model.peer_version(handle).map(|version| {
                row(
                    lang.version(),
                    text(lang.peer_version(&model.version, &version)),
                )
            }))
            // both sides checked the certificate of the other one
            .children(device.connected().then(|| {
                row(
                    lang.mutual_trust(),
                    h_flex()
                        .gap_2()
                        .child(icon("check", 14., c.ok))
                        .child(div().body().child(lang.yes()))
                        .into_any_element(),
                )
            }))
    }

    fn render_checks(&self, handle: ClientHandle, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model) = (this.lang, &this.model);
        let device = &model.devices[&handle];
        let name = model.name(handle);
        let port = device.config.port;
        let address = match device.ips().first() {
            Some(ip) => ip.to_string(),
            None => device.address(),
        };
        let rows = model.checks(handle).map(|check| {
            let good = check.result == CheckResult::Good;
            let detail = match (check.kind, check.result) {
                (kind, CheckResult::Unchecked) => lang.unchecked(kind).to_owned(),
                (CheckKind::Address, _) => address.clone(),
                (CheckKind::Running, CheckResult::Good) => lang.answered(port),
                (CheckKind::Running, _) => lang.no_answer(port),
                (CheckKind::Trust, _) => lang.trust_detail(device.failure.as_ref(), &name),
                (CheckKind::Permission, _) => lang.permission_detail(good).to_owned(),
            };
            let (symbol, color) = match check.result {
                CheckResult::Good => ("check", c.ok),
                CheckResult::Bad => ("x", c.bad),
                CheckResult::Unchecked => ("minus", c.text_secondary),
            };
            h_flex()
                .items_start()
                .gap_2()
                .py(px(6.))
                .child(div().pt(px(2.)).child(icon(symbol, 16., color)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .body_strong()
                                .child(lang.check_title(check.kind, &name)),
                        )
                        .child(div().caption().text_color(c.text_secondary).child(detail)),
                )
        });
        v_flex()
            .gap(px(2.))
            .child(div().body_strong().child(lang.checks()))
            .children(rows)
    }

    fn render_advanced(&self, handle: ClientHandle, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, name) = (this.lang, this.model.name(handle));
        let back =
            ghost("back", lang.back_to(&name), cx).on_click(cx.listener(|this, _, _, cx| {
                this.controller.update(cx, |this, cx| {
                    this.model.advanced = false;
                    cx.notify();
                });
            }));
        let content = v_flex()
            .w_full()
            .gap_4()
            .child(h_flex().child(back))
            .child(title(lang.advanced()));
        let Some(form) = &self.advanced else {
            return content;
        };
        let error = |error: Option<InputError>| error.map(|e| lang.input_error(e));
        content
            .child(field(
                lang.host(),
                &form.host,
                error(form.host_error),
                true,
                cx,
            ))
            .child(
                // the message needs more space than the number
                field(lang.port(), &form.port, error(form.port_error), true, cx)
                    .when(form.port_error.is_none(), |this| this.w(px(100.))),
            )
            .child(line(cx))
            .child(field(
                lang.enter_command(&name),
                &form.enter,
                None,
                true,
                cx,
            ))
            .child(field(
                lang.leave_command(&name),
                &form.leave,
                None,
                true,
                cx,
            ))
            .child(
                div()
                    .caption()
                    .text_color(c.text_secondary)
                    .child(lang.command_note()),
            )
    }
}
