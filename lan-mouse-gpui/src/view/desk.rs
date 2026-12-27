//! The displays of all devices, as they stand on the desk.

use gpui_kit::{
    component::{tooltip::Tooltip, *},
    prelude::FluentBuilder,
    *,
};
use lan_mouse_ipc::{
    ClientHandle, FrontendRequest, Position,
    layout::{self, Rect},
};

use super::{MainView, widgets::*};
use crate::{
    layout::{Area, Fit, Room},
    model::{Control, Status},
    release_bind::{common_side, key_caps as caps_of},
    theme::{BAR_HEIGHT, Colors, DETAILS_WIDTH, RADIUS_S, TextStyles, colors},
};

/// how close to an aligned place a device is aligned, in pixels
const PULL: f32 = 8.;

/// the value of gpui for a device that is being dragged
struct Dragged;

pub(super) struct Drag {
    handle: ClientHandle,
    /// where the cursor holds it, relative to its corner
    grip: Point<Pixels>,
    /// Where it lands, `None` next to the arrangement.
    landing: Option<Rect>,
}

/// What follows the cursor.
struct Lifted {
    area: Area,
    name: SharedString,
}

impl Render for Lifted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let style = CardStyle {
            background: c.raised,
            line: c.accent,
            width: 2.,
            dashed: false,
            icon: "monitor",
            icon_color: c.text,
            name: c.text,
            status: c.text_secondary,
        };
        let area = Area {
            x: 0.,
            y: 0.,
            ..self.area
        };
        // positioned by gpui
        div()
            .relative()
            .w(px(area.width))
            .h(px(area.height))
            .opacity(0.9)
            .child(card("lifted".into(), &area, style, self.name.clone(), None))
    }
}

#[derive(Clone, Copy)]
struct CardStyle {
    background: Hsla,
    line: Hsla,
    width: f32,
    dashed: bool,
    icon: &'static str,
    icon_color: Hsla,
    name: Hsla,
    status: Hsla,
}

fn card_style(status: Option<Status>, here: bool, selected: bool, c: &Colors) -> CardStyle {
    let normal = CardStyle {
        background: c.raised,
        line: if selected { c.text } else { c.line_strong },
        width: if selected { 2. } else { 1. },
        dashed: false,
        icon: "monitor",
        icon_color: c.text,
        name: c.text,
        status: c.text_secondary,
    };
    match status {
        _ if here => CardStyle {
            background: c.accent_soft,
            line: c.accent,
            width: 2.,
            icon: "mouse-pointer-2",
            icon_color: c.accent_text,
            status: c.accent_text,
            ..normal
        },
        None => CardStyle {
            icon: "laptop",
            ..normal
        },
        Some(Status::Connected) => CardStyle {
            status: c.ok,
            ..normal
        },
        Some(status) if status.is_error() => CardStyle {
            background: c.bad_soft,
            line: c.bad,
            icon: "monitor-x",
            status: c.bad,
            ..normal
        },
        Some(_) => CardStyle {
            background: c.desk,
            dashed: !selected,
            icon: "monitor-off",
            icon_color: c.text_secondary,
            name: c.text_secondary,
            ..normal
        },
    }
}

/// `None` as the status if it is not shown.
fn card(
    id: ElementId,
    area: &Area,
    style: CardStyle,
    name: SharedString,
    status: Option<SharedString>,
) -> Stateful<Div> {
    let room = Room::of(area);
    let padding = match room {
        Room::Full => 10.,
        Room::Text => 6.,
        Room::Name | Room::Icon | Room::Nothing => 3.,
    };
    let symbol = |size| icon(style.icon, size, style.icon_color).flex_none();
    let name = div().w_full().text_color(style.name).truncate().child(name);
    let status = status.map(|status| {
        div()
            .w_full()
            .caption()
            .text_color(style.status)
            .truncate()
            .child(status)
    });
    // The gap makes it possible to tell displays which touch from each other.
    let card = div()
        .id(id)
        .absolute()
        .left(px(area.x + 1.))
        .top(px(area.y + 1.))
        .w(px((area.width - 2.).max(1.)))
        .h(px((area.height - 2.).max(1.)))
        .p(px(padding))
        .rounded(RADIUS_S)
        .border(px(style.width))
        .border_color(style.line)
        .when(style.dashed, |this| this.border_dashed())
        .bg(style.background)
        .overflow_hidden()
        .flex()
        .flex_col();
    match room {
        Room::Full => card
            .justify_between()
            .child(symbol(20.))
            .child(v_flex().w_full().child(name.heading()).children(status)),
        Room::Text => card
            .justify_center()
            .child(name.body_strong())
            .children(status),
        Room::Name => card.justify_center().child(name.caption()),
        Room::Icon => card.items_center().justify_center().child(symbol(12.)),
        Room::Nothing => card,
    }
}

/// Several displays which are moved together. The largest one has the name.
fn card_of_several(
    id: ElementId,
    area: &Area,
    style: CardStyle,
    parts: &[Area],
    name: SharedString,
    status: SharedString,
) -> Stateful<Div> {
    let size = |i: &usize| parts[*i].width * parts[*i].height;
    let largest = (0..parts.len()).max_by(|a, b| size(a).total_cmp(&size(b)));
    let cards = parts.iter().enumerate().map(|(i, part)| {
        let id = ElementId::NamedInteger("part".into(), i as u64);
        match Some(i) == largest {
            true => card(id, part, style, name.clone(), Some(status.clone())),
            false => card(id, part, style, "".into(), None),
        }
    });
    div()
        .id(id)
        .absolute()
        .left(px(area.x))
        .top(px(area.y))
        .w(px(area.width))
        .h(px(area.height))
        .rounded(RADIUS_S)
        .bg(style.line.opacity(0.1))
        .children(cards)
}

impl MainView {
    pub(super) fn cancel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() && cx.stop_active_drag(window) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn render_desk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = colors(cx);
        let available = self.desk_size.get().unwrap_or_else(|| {
            // not measured yet
            let window = window.viewport_size();
            size(
                window.width - DETAILS_WIDTH - px(1.),
                window.height - BAR_HEIGHT * 2. - px(2.),
            )
        });
        if !cx.has_active_drag() {
            self.drag = None;
        }
        let this = self.controller.read(cx);
        let (lang, model) = (this.lang, &this.model);
        let (screens, places) = (model.screens(), model.arrangement());
        let devices: Vec<_> = places.values().copied().collect();
        let fit = Fit::new(
            f32::from(available.width),
            f32::from(available.height),
            &screens,
            &devices,
        );

        let here = model.local_has_input();
        let local = SharedString::from(model.local_name.clone());
        let main = main_display(&screens);
        let mut cards = vec![];
        for (i, screen) in screens.iter().enumerate() {
            let area = fit.area(screen);
            let id = ElementId::NamedInteger("local".into(), i as u64);
            let mut style = card_style(None, here, false, &c);
            if i != main {
                style.icon = "monitor";
                let area = card(id, &area, style, "".into(), None);
                let area = area.role(Role::Group).aria_label(lang.other_display());
                cards.push(area.into_any_element());
                continue;
            }
            let status = match (here, Room::of(&area)) {
                (true, Room::Full) => lang.local_here(),
                (true, _) => lang.here(),
                (false, _) => lang.local(),
            };
            let label = SharedString::from(lang.card_label(&local, None, status));
            cards.push(
                card(id, &area, style, local.clone(), Some(status.into()))
                    .role(Role::Group)
                    .aria_label(label.clone())
                    .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                    .into_any_element(),
            );
        }
        for (&handle, place) in &places {
            cards.push(self.device_card(handle, place, &fit, window, cx));
        }

        let landing = self.drag.as_ref().and_then(|drag| drag.landing);
        let landing = landing.map(|landing| {
            let area = fit.area(&landing);
            div()
                .id("landing")
                .absolute()
                .left(px(area.x + 1.))
                .top(px(area.y + 1.))
                .w(px(area.width - 2.))
                .h(px(area.height - 2.))
                .rounded(RADIUS_S)
                .border_2()
                .border_dashed()
                .border_color(c.accent)
                .bg(c.accent_soft)
                .test_support()
        });

        let (measured, view) = (self.desk_size.clone(), cx.entity().downgrade());
        div()
            .id("desk")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(c.desk)
            .overflow_hidden()
            .role(Role::Group)
            .aria_label(lang.desk())
            .child(
                canvas(
                    move |b, window, _| {
                        if measured.replace(Some(b.size)) != Some(b.size) {
                            window.on_next_frame(move |_, cx| {
                                let _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(landing)
            .children(cards)
            .on_drag_move::<Dragged>(cx.listener(
                move |this, event: &DragMoveEvent<Dragged>, _, cx| {
                    let Some(drag) = &mut this.drag else {
                        return;
                    };
                    let position = event.event.position;
                    let model = &this.controller.read(cx).model;
                    let landing = event.bounds.contains(&position).then(|| {
                        let corner = position - drag.grip - event.bounds.origin;
                        let wish = fit.point(f32::from(corner.x), f32::from(corner.y));
                        model.landing(drag.handle, wish, fit.length(PULL))
                    });
                    let landing = landing.flatten();
                    if drag.landing != landing {
                        drag.landing = landing;
                        cx.notify();
                    }
                },
            ))
            .on_drop::<Dragged>(cx.listener(|this, _: &Dragged, _, cx| {
                let Some(drag) = this.drag.take() else {
                    return;
                };
                if let Some(landing) = drag.landing {
                    this.act(cx, |model| {
                        model.select(drag.handle);
                        model.put_device(drag.handle, landing)
                    });
                }
            }))
    }

    fn device_card(
        &self,
        handle: ClientHandle,
        place: &Rect,
        fit: &Fit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model, online) = (this.lang, &this.model, this.online());
        let status = model.status(handle);
        let selected = model.selected() == Some(handle);
        let name = SharedString::from(model.name(handle));
        let text = lang.status(status);
        let label = SharedString::from(lang.card_label(&name, Some(model.side(place)), text));
        let id = ElementId::NamedInteger("device".into(), handle);
        let area = fit.area(place);
        let mut style = card_style(Some(status), status == Status::Here, selected, &c);
        if status.is_error() {
            style.width = if selected { 2. } else { 1. };
        }
        let parts = display_parts(&model.devices[&handle].state.displays, place, fit);
        let moving = self.drag.as_ref().is_some_and(|drag| drag.handle == handle);
        let lifted = name.clone();
        let tooltip = label.clone();
        let view = cx.entity().downgrade();
        let card = match parts.is_empty() {
            true => card(id.clone(), &area, style, name, Some(text.into())),
            false => card_of_several(id.clone(), &area, style, &parts, name, text.into()),
        };
        let card = card
            .when(moving, |this| this.opacity(0.4))
            .role(Role::Button)
            .aria_label(label)
            .aria_description(lang.card_hint())
            .aria_selected(selected)
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.controller
                    .update(cx, |this, cx| this.select(handle, cx));
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let to = match event.keystroke.key.as_str() {
                    _ if event.keystroke.modifiers.modified() => return,
                    "left" => Position::Left,
                    "right" => Position::Right,
                    "up" => Position::Top,
                    "down" => Position::Bottom,
                    _ => return,
                };
                cx.stop_propagation();
                this.act(cx, |model| {
                    model.select(handle);
                    model.nudge_device(handle, to)
                });
            }))
            .when(online, |this| {
                this.cursor_grab().on_drag(Dragged, move |_, grip, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.drag = Some(Drag {
                            handle,
                            // the card is a bit smaller than its area
                            grip: grip + point(px(1.), px(1.)),
                            landing: None,
                        });
                        cx.notify();
                    });
                    let name = lifted.clone();
                    cx.new(|_| Lifted { area, name })
                })
            });
        focusable(card, id, window, cx)
    }

    /// The line below the displays: how to take the input back.
    pub(super) fn render_hint(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model, online) = (this.lang, &this.model, this.online());
        let caps = caps_of(model.release_bind.as_deref().unwrap_or_default());
        let side = common_side(&caps);
        let keys = key_caps(&caps, side.is_none(), lang, cx);
        let hint = h_flex()
            .h(BAR_HEIGHT)
            .w_full()
            .flex_none()
            .px_4()
            .gap_2()
            .bg(c.window);
        if let Control::Device(handle) = model.control {
            let text = lang.controlling(&model.name(handle));
            return hint
                .child(icon("mouse-pointer-2", 16., c.accent_text).flex_none())
                .child(
                    div()
                        .flex_1()
                        .body_strong()
                        .text_color(c.accent_text)
                        .truncate()
                        .child(text),
                )
                .child(keys)
                .child(primary("take-back", lang.take_back()).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.request(FrontendRequest::ReleaseCapture, cx);
                    },
                )));
        }
        let text = match caps.is_empty() {
            false => lang.release_hint(side),
            true if online => lang.no_release_bind(),
            // nothing has the input
            true => "",
        };
        hint.child(
            div()
                .min_w_0()
                .caption()
                .text_color(c.text_secondary)
                .truncate()
                .child(text),
        )
        .child(keys)
    }
}

/// The one which gets the name: that with the menu bar is at the origin.
fn main_display(screens: &[Rect]) -> usize {
    let main = screens.iter().position(|s| (s.x, s.y) == (0, 0));
    main.unwrap_or(0)
}

/// The displays of a device relative to all of them together, if there are several.
fn display_parts(displays: &[Rect], place: &Rect, fit: &Fit) -> Vec<Area> {
    let Some(bounds) = layout::bounds(displays).filter(|_| displays.len() > 1) else {
        return vec![];
    };
    let whole = fit.area(place);
    // there may be less space than they need
    let x = |x: i32| (x - bounds.x) * place.width / bounds.width;
    let y = |y: i32| (y - bounds.y) * place.height / bounds.height;
    let part = |display: &Rect| {
        let (left, top) = (x(display.x), y(display.y));
        let width = x(display.x + display.width) - left;
        let height = y(display.y + display.height) - top;
        let area = fit.area(&Rect::new(place.x + left, place.y + top, width, height));
        Area {
            x: area.x - whole.x,
            y: area.y - whole.y,
            ..area
        }
    };
    displays.iter().map(part).collect()
}
