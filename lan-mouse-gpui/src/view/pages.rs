//! Everything besides the desk: permissions, no devices, settings, and the
//! message above the page.

use gpui_kit::{
    component::{switch::Switch, *},
    prelude::FluentBuilder,
    *,
};
use lan_mouse_ipc::FrontendRequest;

use super::{MainView, widgets::*};
use crate::{
    controller::LoginItem,
    model::{Dialog, Page, Problem},
    release_bind::{common_side, key_caps as caps_of},
    theme::{RADIUS_M, TextStyles, colors},
    validate::short_fingerprint,
};

/// A page with its content in the middle.
fn centered(width: f32, content: Div, cx: &App) -> Stateful<Div> {
    div()
        .id("page")
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(colors(cx).desk)
        .overflow_y_scroll()
        .child(
            v_flex()
                .min_h_full()
                .w_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(content.w(px(width)).max_w_full()),
        )
}

fn intro(heading: &'static str, text: &'static str, cx: &App) -> Div {
    v_flex().gap(px(6.)).child(title(heading)).child(
        div()
            .body()
            .text_color(colors(cx).text_secondary)
            .child(text),
    )
}

/// One row of the settings.
fn setting(
    name: impl Into<SharedString>,
    detail: Option<AnyElement>,
    controls: Vec<AnyElement>,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_h(px(52.))
        .px_4()
        .py_2()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().body_strong().truncate().child(name.into()))
                .children(detail),
        )
        .child(h_flex().flex_none().gap_2().children(controls))
        .into_any_element()
}

fn section(name: &'static str, action: Option<AnyElement>, rows: Vec<AnyElement>, cx: &App) -> Div {
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .id(name)
                        .role(Role::Heading)
                        .aria_label(name)
                        .heading()
                        .child(name),
                )
                .children(action),
        )
        .child(rows_box(rows, cx))
}

impl MainView {
    pub(super) fn render_starting(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.controller.read(cx).lang;
        div()
            .flex_1()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(colors(cx).desk)
            .body()
            .text_color(colors(cx).text_secondary)
            .child(lang.starting())
    }

    pub(super) fn render_permissions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let lang = this.lang;
        let permissions = this.model.permissions;
        let row = |symbol: &str, name: &'static str, why: &'static str, action: AnyElement| {
            h_flex()
                .w_full()
                .p_4()
                .gap_3()
                .child(icon(symbol, 20., c.text_secondary).flex_none())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().body_strong().child(name))
                        .child(div().caption().text_color(c.text_secondary).child(why)),
                )
                .child(action)
                .into_any_element()
        };
        let allowed = || {
            h_flex()
                .gap_1()
                .flex_none()
                .child(icon("check", 14., c.ok))
                .child(div().body().text_color(c.ok).child(lang.allowed()))
                .into_any_element()
        };
        let accessibility = permissions.is_none_or(|p| p.accessibility);
        let input_monitoring = permissions.is_none_or(|p| p.input_monitoring);
        let rows = vec![
            row(
                "mouse-pointer-2",
                lang.accessibility(),
                lang.accessibility_why(),
                if accessibility {
                    allowed()
                } else {
                    primary("accessibility", lang.open_system_settings())
                        .accessibility_label(format!(
                            "{}: {}",
                            lang.accessibility(),
                            lang.open_system_settings()
                        ))
                        .on_click(|_, _, cx| cx.open_url(ACCESSIBILITY_SETTINGS))
                        .into_any_element()
                },
            ),
            row(
                "keyboard",
                lang.input_monitoring(),
                lang.input_monitoring_why(),
                if input_monitoring {
                    allowed()
                } else {
                    primary("input-monitoring", lang.open_system_settings())
                        .accessibility_label(format!(
                            "{}: {}",
                            lang.input_monitoring(),
                            lang.open_system_settings()
                        ))
                        .on_click(|_, _, cx| cx.open_url(INPUT_MONITORING_SETTINGS))
                        .into_any_element()
                },
            ),
        ];
        let content = v_flex()
            .gap_5()
            .child(intro(lang.permissions_title(), lang.permissions_text(), cx))
            .child(rows_box(rows, cx))
            .child(
                div()
                    .caption()
                    .text_color(c.text_secondary)
                    .child(lang.permissions_continue()),
            );
        centered(520., content, cx)
    }

    pub(super) fn render_no_devices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, online) = (this.lang, this.online());
        let nearby = &this.model.nearby;
        let add = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.open(Dialog::AddDevice, cx);
        });
        let content = v_flex().gap_5();
        let content = if nearby.is_empty() {
            content
                .child(intro(lang.empty_title(), lang.empty_text(), cx))
                .child(
                    h_flex().child(
                        primary("manual", lang.enter_address())
                            .disabled(!online)
                            .on_click(add),
                    ),
                )
        } else {
            content
                .child(intro(lang.empty_nearby_title(), lang.empty_text(), cx))
                .child(self.render_nearby(cx))
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .body()
                                .text_color(c.text_secondary)
                                .child(lang.not_listed()),
                        )
                        .child(ghost("manual", lang.enter_address(), cx).on_click(add)),
                )
        };
        centered(440., content, cx)
    }

    /// The devices found on the network. Nothing finds them yet (ZZ-540), so
    /// only the demo shows this.
    fn render_nearby(&self, cx: &mut Context<Self>) -> Div {
        let this = self.controller.read(cx);
        nearby_list(&this.model.nearby, this.lang, cx)
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model, online) = (this.lang, &this.model, this.online());
        let caption = |text: &str| {
            div()
                .caption()
                .text_color(c.text_secondary)
                .child(text.to_owned())
                .into_any_element()
        };
        let mono = |text: String, cx: &App| {
            div()
                .mono(cx)
                .text_color(c.text_secondary)
                .truncate()
                .child(text)
                .into_any_element()
        };

        let mut general = vec![];
        if let Some(login_item) = this.login_item {
            let toggle = Switch::new("login")
                .checked(login_item != LoginItem::Off)
                .accessibility_label(lang.launch_at_login())
                .on_click(cx.listener(|this, on: &bool, window, cx| {
                    this.set_login_item(*on, window, cx);
                }));
            let approval = login_item == LoginItem::NeedsApproval;
            general.push(setting(
                lang.launch_at_login(),
                approval.then(|| caption(lang.login_needs_approval())),
                vec![toggle.into_any_element()],
            ));
        }
        let caps = caps_of(model.release_bind.as_deref().unwrap_or_default());
        let side = common_side(&caps);
        let mut release = vec![key_caps(&caps, side.is_none(), lang, cx).into_any_element()];
        if CAN_RECORD_KEYS && model.release_bind.is_some() {
            release.push(
                secondary("release-bind", lang.change())
                    .accessibility_label(lang.release_bind_title())
                    .disabled(!online)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.act(cx, |model| {
                            model.record_release_bind();
                            vec![]
                        });
                    }))
                    .into_any_element(),
            );
        }
        general.push(setting(
            lang.take_back(),
            Some(caption(if caps.is_empty() {
                lang.release_bind_unknown()
            } else {
                lang.release_setting(side)
            })),
            release,
        ));
        let port = model.port.map(|port| port.to_string()).unwrap_or_default();
        general.push(setting(
            lang.port(),
            Some(caption(lang.port_text())),
            vec![
                div().mono(cx).child(port).into_any_element(),
                secondary("port", lang.change())
                    .accessibility_label(lang.port_title())
                    .disabled(!online)
                    .on_click(cx.listener(|this, _, _, cx| this.open(Dialog::Port, cx)))
                    .into_any_element(),
            ],
        ));

        let mut trusted: Vec<_> = model.trusted.iter().collect();
        trusted.sort_by_key(|(_, name)| name.to_lowercase());
        let mut trusted: Vec<_> = trusted
            .into_iter()
            .map(|(fingerprint, name)| {
                let name = match name.as_str() {
                    "" => lang.unnamed(),
                    name => name,
                };
                let remove = Dialog::RemoveTrusted(fingerprint.clone());
                setting(
                    name.to_owned(),
                    Some(mono(short_fingerprint(fingerprint), cx)),
                    vec![
                        caption(lang.trusted()),
                        danger(
                            SharedString::from(format!("remove-{fingerprint}")),
                            lang.remove(),
                            cx,
                        )
                        .accessibility_label(lang.remove_title(name))
                        .disabled(!online)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open(remove.clone(), cx);
                        }))
                        .into_any_element(),
                    ],
                )
            })
            .collect();
        if trusted.is_empty() {
            trusted.push(setting(lang.no_trusted_devices(), None, vec![]));
        }
        let add = ghost("add-fingerprint", lang.add_fingerprint(), cx)
            .disabled(!online)
            .on_click(cx.listener(|this, _, _, cx| this.open(Dialog::AddFingerprint, cx)))
            .into_any_element();

        let mut own = vec![setting(
            model.local_name.clone(),
            model
                .fingerprint
                .as_deref()
                .map(|f| mono(short_fingerprint(f), cx)),
            vec![
                secondary("copy", lang.copy_fingerprint())
                    .disabled(model.fingerprint.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.copy_fingerprint(window, cx)))
                    .into_any_element(),
            ],
        )];
        own.push(setting(
            lang.app_version(&model.version),
            None,
            self.log_button(cx).into_iter().collect(),
        ));

        let content = v_flex()
            .w(px(600.))
            .max_w_full()
            .gap_6()
            .child(section(lang.general(), None, general, cx))
            .child(section(lang.trusted_devices(), Some(add), trusted, cx))
            .child(section(lang.this_device(), None, own, cx));
        div()
            .id("settings-page")
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(c.desk)
            .overflow_y_scroll()
            .child(v_flex().w_full().items_center().p_5().child(content))
    }

    fn log_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let this = self.controller.read(cx);
        let dir = this.log_dir.clone()?;
        Some(
            secondary("log", this.lang.open_log())
                .on_click(move |_, _, cx| cx.open_with_system(&dir))
                .into_any_element(),
        )
    }

    pub(super) fn render_problem(
        &self,
        problem: Problem,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = colors(cx);
        let lang = self.controller.read(cx).lang;
        let (heading, text) = lang.problem(problem);
        let turn_on = |requests: Vec<FrontendRequest>| {
            primary("turn-on", lang.turn_on())
                .on_click(cx.listener(move |this, _, _, cx| {
                    for request in &requests {
                        this.request(request.clone(), cx);
                    }
                }))
                .into_any_element()
        };
        let action = match problem {
            Problem::ServiceStopped(_) => Some(
                primary("restart", lang.restart())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.controller
                            .update(cx, |this, cx| this.restart_service(cx));
                    }))
                    .into_any_element(),
            ),
            Problem::ServiceMissing => None,
            Problem::CaptureOff => Some(turn_on(vec![FrontendRequest::EnableCapture])),
            Problem::EmulationOff => Some(turn_on(vec![FrontendRequest::EnableEmulation])),
            Problem::BothOff => Some(turn_on(vec![
                FrontendRequest::EnableCapture,
                FrontendRequest::EnableEmulation,
            ])),
        };
        h_flex()
            .id("problem")
            .role(Role::Alert)
            .aria_label(heading)
            .aria_description(text)
            .w_full()
            .flex_none()
            .px_4()
            .py_3()
            .gap_3()
            .bg(c.warn_soft)
            .text_color(c.warn)
            .child(icon("triangle-alert", 18., c.warn).flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().body_strong().child(heading))
                    .child(div().caption().child(text)),
            )
            .when(matches!(problem, Problem::ServiceStopped(_)), |this| {
                this.children(self.log_button(cx))
            })
            .children(action)
    }

    pub(super) fn leave_settings(&mut self, cx: &mut Context<Self>) {
        self.controller
            .update(cx, |this, cx| this.show(Page::Desk, cx));
    }
}

const ACCESSIBILITY_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
const INPUT_MONITORING_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent";

/// Elsewhere the window does not learn which of two equal keys was pressed.
const CAN_RECORD_KEYS: bool = cfg!(target_os = "macos");

pub(super) fn nearby_list(
    nearby: &[crate::model::Nearby],
    lang: crate::strings::Lang,
    cx: &App,
) -> Div {
    let c = colors(cx);
    let rows = nearby.iter().map(|device| {
        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .child(icon("monitor", 18., c.text_secondary).flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().body_strong().truncate().child(device.name.clone()))
                    .child(
                        div()
                            .caption()
                            .text_color(c.text_secondary)
                            .truncate()
                            .child(device.detail.clone()),
                    ),
            )
            .child(
                secondary(
                    SharedString::from(format!("pair-{}", device.name)),
                    lang.pair(),
                )
                .accessibility_label(lang.pair_title(&device.name)),
            )
            .into_any_element()
    });
    rows_box(rows.collect(), cx).rounded(RADIUS_M)
}
