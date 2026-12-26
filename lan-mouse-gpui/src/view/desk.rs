//! The cards of all devices, placed like the screens on the desk.

use gpui_kit::{component::*, prelude::FluentBuilder, *};
use lan_mouse_ipc::{ClientHandle, FrontendRequest, Position};

use super::{MainView, widgets::*};
use crate::{
    layout::{CardSize, Desk, GAP, Rect, desk, side_at},
    model::{Control, Status},
    release_bind::{common_side, key_caps as caps_of},
    theme::{BAR_HEIGHT, Colors, DETAILS_WIDTH, RADIUS_M, TextStyles, colors},
};

/// The device that is being dragged.
struct Dragged(ClientHandle);

/// What follows the cursor while a card is dragged.
struct DragPreview {
    name: SharedString,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        h_flex()
            .gap_2()
            .px_3()
            .h(px(36.))
            .max_w(px(176.))
            .rounded(RADIUS_M)
            .border_2()
            .border_color(c.accent)
            .bg(c.raised)
            .text_color(c.text)
            .child(icon("monitor", 16., c.text))
            .child(div().heading().truncate().child(self.name.clone()))
    }
}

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

fn card(
    id: ElementId,
    rect: &Rect,
    size: CardSize,
    style: CardStyle,
    name: SharedString,
    status: SharedString,
) -> Stateful<Div> {
    let padding = match size {
        CardSize::Full => 12.,
        CardSize::Small | CardSize::Flat => 8.,
        CardSize::Line => 6.,
    } - style.width;
    let symbol = icon(style.icon, 20., style.icon_color).flex_none();
    let name = div()
        .heading()
        .text_color(style.name)
        .truncate()
        .child(name);
    let status = div()
        .caption()
        .text_color(style.status)
        .truncate()
        .child(status);
    let card = div()
        .id(id)
        .absolute()
        .left(px(rect.x))
        .top(px(rect.y))
        .w(px(rect.width))
        .h(px(rect.height))
        .p(px(padding))
        .rounded(RADIUS_M)
        .border(px(style.width))
        .border_color(style.line)
        .when(style.dashed, |this| this.border_dashed())
        .bg(style.background)
        .flex();
    let stacked = matches!(size, CardSize::Full | CardSize::Small);
    if stacked {
        card.flex_col()
            .justify_between()
            .child(symbol)
            .child(v_flex().w_full().child(name).child(status))
    } else {
        card.items_center().gap_2().child(symbol).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(name)
                .when(size == CardSize::Flat, |this| this.child(status)),
        )
    }
}

/// Where a card would be put when it is dropped at a side.
fn slot(desk: &Desk, pos: Position) -> Rect {
    let mut rect = desk.local;
    match pos {
        Position::Left => rect.x -= rect.width + GAP,
        Position::Right => rect.x += rect.width + GAP,
        Position::Top => rect.y -= rect.height + GAP,
        Position::Bottom => rect.y += rect.height + GAP,
    }
    rect
}

fn dots(color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let mut y = 20.;
            while y < height {
                let mut x = 20.;
                while x < width {
                    let origin = bounds.origin + point(px(x), px(y));
                    window.paint_quad(fill(Bounds::new(origin, size(px(2.), px(2.))), color));
                    x += 24.;
                }
                y += 24.;
            }
        },
    )
    .absolute()
    .size_full()
}

impl MainView {
    pub(super) fn render_desk(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = colors(cx);
        let controller = self.controller.clone();
        let available = self.desk_size.get().unwrap_or_else(|| {
            // not measured yet
            let window = window.viewport_size();
            size(
                window.width - DETAILS_WIDTH - px(1.),
                window.height - BAR_HEIGHT * 2. - px(2.),
            )
        });
        let (lang, local, devices) = {
            let this = controller.read(cx);
            let devices: Vec<_> = this
                .model
                .devices
                .iter()
                .map(|(&handle, device)| (handle, device.config.pos))
                .collect();
            (this.lang, this.model.local_name.clone(), devices)
        };
        let positions: Vec<_> = devices.iter().map(|(_, pos)| *pos).collect();
        let desk = desk(
            f32::from(available.width),
            f32::from(available.height),
            &positions,
        );

        let here = controller.read(cx).model.local_has_input();
        let local_status = match (here, desk.card) {
            (true, CardSize::Full) => lang.local_here(),
            (true, _) => lang.here(),
            (false, _) => lang.local(),
        };
        let local_label = lang.card_label(&local, None, local_status);
        let mut cards = vec![
            card(
                "local".into(),
                &desk.local,
                desk.card,
                card_style(None, here, false, &c),
                local.into(),
                local_status.into(),
            )
            .role(Role::Group)
            .aria_label(local_label)
            .into_any_element(),
        ];
        for ((handle, _), rect) in devices.iter().zip(&desk.devices) {
            cards.push(self.device_card(*handle, rect, desk.card, window, cx));
        }

        if !cx.has_active_drag() {
            self.drop_side = None;
        }
        let target = self.drop_side.map(|pos| {
            let rect = slot(&desk, pos);
            div()
                .absolute()
                .left(px(rect.x - 3.))
                .top(px(rect.y - 3.))
                .w(px(rect.width + 6.))
                .h(px(rect.height + 6.))
                .rounded(RADIUS_M)
                .border_2()
                .border_dashed()
                .border_color(c.accent)
        });

        let (measured, view) = (self.desk_size.clone(), cx.entity().downgrade());
        let bounds = self.desk_bounds.clone();
        let local_rect = desk.local;
        let inner = div()
            .id("cards")
            .relative()
            .w_full()
            .h(px(desk.height))
            .role(Role::Group)
            .aria_label(lang.desk())
            .child(dots(c.dot))
            .child(
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .children(cards)
            .children(target)
            .on_drag_move::<Dragged>(cx.listener(
                move |this, event: &DragMoveEvent<Dragged>, _, cx| {
                    let position = event.event.position;
                    let side = event.bounds.contains(&position).then(|| {
                        let at = position - event.bounds.origin;
                        side_at(&local_rect, f32::from(at.x), f32::from(at.y))
                    });
                    if this.drop_side != side {
                        this.drop_side = side;
                        cx.notify();
                    }
                },
            ))
            .on_drop::<Dragged>(cx.listener(move |this, dragged: &Dragged, window, cx| {
                let at = window.mouse_position() - this.desk_bounds.get().origin;
                let pos = side_at(&local_rect, f32::from(at.x), f32::from(at.y));
                this.drop_side = None;
                this.act(cx, |model| model.move_device(dragged.0, pos));
            }));
        div()
            .id("desk")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(c.desk)
            .overflow_y_scroll()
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
            .child(inner)
    }

    fn device_card(
        &self,
        handle: ClientHandle,
        rect: &Rect,
        size: CardSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let this = self.controller.read(cx);
        let (lang, model) = (this.lang, &this.model);
        let status = model.status(handle);
        let selected = model.selected() == Some(handle);
        let name = SharedString::from(model.name(handle));
        let pos = model.devices[&handle].config.pos;
        let text = lang.status(status);
        let label = lang.card_label(&name, Some(pos), text);
        let id = ElementId::NamedInteger("device".into(), handle);
        let preview = name.clone();
        let mut style = card_style(Some(status), status == Status::Here, selected, &c);
        if status.is_error() {
            style.width = if selected { 2. } else { 1. };
        }
        let card = card(id.clone(), rect, size, style, name, text.into())
            .role(Role::Button)
            .aria_label(label)
            .aria_description(lang.card_hint())
            .aria_selected(selected)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.controller
                    .update(cx, |this, cx| this.select(handle, cx));
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let pos = match event.keystroke.key.as_str() {
                    _ if !event.keystroke.modifiers.alt => return,
                    "left" => Position::Left,
                    "right" => Position::Right,
                    "up" => Position::Top,
                    "down" => Position::Bottom,
                    _ => return,
                };
                cx.stop_propagation();
                this.act(cx, |model| {
                    model.select(handle);
                    model.move_device(handle, pos)
                });
            }))
            .on_drag(Dragged(handle), move |_, _, _, cx| {
                let name = preview.clone();
                cx.new(|_| DragPreview { name })
            });
        focusable(card, id, window, cx)
    }

    /// The line below the cards: how to take the input back.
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
