//! The parts that several screens are made of.

use std::borrow::Cow;

use gpui_kit::{
    assets::{Assets, icon_assets},
    component::{
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::{Input, InputState},
        *,
    },
    prelude::FluentBuilder,
    *,
};

use crate::{
    release_bind::KeyCap,
    strings::Lang,
    theme::{CONTROL_HEIGHT, INPUT_HEIGHT, RADIUS_M, RADIUS_S, TextStyles, colors},
};

icon_assets!(
    ExtraIcons,
    [
        Keyboard,
        Laptop,
        Monitor,
        MonitorOff,
        MonitorX,
        MousePointer2,
        X
    ]
);

/// The icons of the component library and those that only this program uses.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Assets.list(path)
    }
}

/// `name` is that of a lucide icon.
pub fn icon(name: &str, size: f32, color: Hsla) -> Icon {
    Icon::default()
        .path(format!("icons/{name}.svg"))
        .with_size(px(size))
        .text_color(color)
}

/// The library has fixed text sizes for labels, which are not those of the design.
fn button(id: impl Into<ElementId>, label: SharedString) -> Button {
    Button::new(id)
        .accessibility_label(label.clone())
        .child(div().body_strong().child(label))
        .h(CONTROL_HEIGHT)
        .px_3()
        .flex_none()
}

pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button(id, label.into()).primary()
}

pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button(id, label.into())
}

/// A button without a surface.
fn quiet(id: impl Into<ElementId>, label: SharedString, color: Hsla, cx: &App) -> Button {
    let c = colors(cx);
    let variant = ButtonCustomVariant::new(cx)
        .color(transparent_black())
        .foreground(color)
        .hover_foreground(color)
        .hover(c.muted)
        .active(c.line)
        .shadow(false);
    button(id, label).custom(variant).px_1()
}

pub fn ghost(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    quiet(id, label.into(), colors(cx).accent_text, cx)
}

pub fn danger(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    quiet(id, label.into(), colors(cx).bad, cx)
}

pub fn line(cx: &App) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(colors(cx).line)
}

pub fn key_cap(text: impl Into<SharedString>, cx: &App) -> Div {
    let c = colors(cx);
    h_flex()
        .h(px(26.))
        .min_w(px(26.))
        .px_2()
        .flex_none()
        .justify_center()
        .rounded(RADIUS_S)
        .border_1()
        .border_color(c.line_strong)
        .bg(c.muted)
        .text_color(c.text)
        .body_strong()
        .child(text.into())
}

/// `sided` adds on which side of the keyboard each key is.
pub fn key_caps(caps: &[KeyCap], sided: bool, lang: Lang, cx: &App) -> Div {
    h_flex()
        .gap_1()
        .flex_none()
        .children(caps.iter().map(|cap| {
            let side = cap.side.filter(|_| sided);
            key_cap(lang.sided_key(side, &cap.symbol), cx)
        }))
}

/// A labeled text field with the reason why its content is not accepted.
pub fn field(
    label: impl Into<SharedString>,
    input: &Entity<InputState>,
    error: Option<&'static str>,
    mono: bool,
    cx: &App,
) -> Div {
    let c = colors(cx);
    let label = label.into();
    v_flex()
        .gap_1()
        .w_full()
        .child(
            div()
                .caption()
                .text_color(c.text_secondary)
                .child(label.clone()),
        )
        .child(
            Input::new(input)
                .aria_label(label.clone())
                .h(INPUT_HEIGHT)
                .px_3()
                .rounded(RADIUS_M)
                .bg(c.window)
                .text_size(px(13.))
                .when(mono, |input| {
                    input
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(12.))
                })
                .when(error.is_some(), |input| input.border_color(c.bad)),
        )
        .children(error.map(|error| {
            div()
                .id(label)
                .role(Role::Alert)
                .aria_label(error)
                .caption()
                .text_color(c.bad)
                .child(error)
        }))
}

/// A bordered list with lines between its rows.
pub fn rows_box(rows: Vec<AnyElement>, cx: &App) -> Div {
    let c = colors(cx);
    let mut list = v_flex()
        .w_full()
        .rounded(RADIUS_M)
        .border_1()
        .border_color(c.line)
        .bg(c.raised)
        .overflow_hidden();
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            list = list.child(line(cx));
        }
        list = list.child(row);
    }
    list
}

pub fn title(text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(text.clone())
        .role(Role::Heading)
        .aria_label(text.clone())
        .title()
        .child(text)
}

/// Lets the keyboard reach an element that is not a control of the library.
pub fn focusable(
    element: Stateful<Div>,
    id: impl Into<ElementId>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let handle = window
        .use_keyed_state(id, cx, |_, cx| {
            cx.focus_handle().tab_stop(true).tab_index(0)
        })
        .read(cx)
        .clone();
    let visible = handle.is_focused(window) && window.last_input_was_keyboard();
    let element = if visible {
        element.focus_ring_style(window, cx)
    } else {
        element
    };
    element
        .test_support()
        .track_focus(&handle)
        .into_any_element()
}
