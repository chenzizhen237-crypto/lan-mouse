//! Colors, text styles and sizes of the design (`design/ui/01-tokens.js`).
//! The rest of the interface contains no literal colors.

use gpui_kit::{component::*, *};

/// The colors of one appearance. The names are those of the design.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub window: Hsla,
    pub desk: Hsla,
    pub raised: Hsla,
    pub muted: Hsla,
    pub scrim: Hsla,
    pub dot: Hsla,
    pub line: Hsla,
    pub line_strong: Hsla,
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub on_accent: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_text: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub warn_soft: Hsla,
    pub bad: Hsla,
    pub bad_soft: Hsla,
}

fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

impl Colors {
    pub fn light() -> Self {
        Self {
            window: color(0xffffff),
            desk: color(0xf3f4f6),
            raised: color(0xffffff),
            muted: color(0xeceef1),
            scrim: rgba(0x11131866).into(),
            dot: color(0xd3d7dd),
            line: color(0xdde0e5),
            line_strong: color(0xb9bec7),
            text: color(0x17181b),
            text_secondary: color(0x555b66),
            on_accent: color(0xffffff),
            accent: color(0x2457d6),
            accent_soft: color(0xe4ecff),
            accent_text: color(0x1f4cbd),
            ok: color(0x17683b),
            warn: color(0x7f4f00),
            warn_soft: color(0xfff0d2),
            bad: color(0xae2727),
            bad_soft: color(0xfde6e4),
        }
    }

    pub fn dark() -> Self {
        Self {
            window: color(0x1d1e21),
            desk: color(0x141517),
            raised: color(0x2a2b30),
            muted: color(0x303238),
            scrim: rgba(0x00000099).into(),
            dot: color(0x2c2e33),
            line: color(0x3a3c43),
            line_strong: color(0x565a64),
            text: color(0xf1f2f4),
            text_secondary: color(0xadb2bc),
            on_accent: color(0x0d1428),
            accent: color(0x86a6ff),
            accent_soft: color(0x25345c),
            accent_text: color(0xa9c0ff),
            ok: color(0x6ad59a),
            warn: color(0xf0bf6a),
            warn_soft: color(0x40310f),
            bad: color(0xff9c96),
            bad_soft: color(0x4a2322),
        }
    }
}

/// The colors of the current appearance.
pub fn colors(cx: &App) -> Colors {
    if cx.theme().is_dark() {
        Colors::dark()
    } else {
        Colors::light()
    }
}

pub const RADIUS_S: Pixels = px(6.);
pub const RADIUS_M: Pixels = px(8.);
pub const RADIUS_L: Pixels = px(12.);
pub const CONTROL_HEIGHT: Pixels = px(32.);
pub const INPUT_HEIGHT: Pixels = px(34.);
pub const BAR_HEIGHT: Pixels = px(48.);
pub const DETAILS_WIDTH: Pixels = px(304.);

/// Gives the components of the library the colors of the design.
pub fn apply(dark: bool, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);
    let c = colors(cx);
    Theme::update(cx, |theme| {
        theme.radius = RADIUS_M;
        theme.radius_lg = RADIUS_L;
        let t = &mut theme.colors;
        t.background = c.window;
        t.foreground = c.text;
        t.border = c.line;
        t.input = c.line_strong;
        t.ring = c.accent;
        t.caret = c.text;
        t.selection = c.accent.opacity(0.3);
        t.muted = c.muted;
        t.muted_foreground = c.text_secondary;
        t.accent = c.muted;
        t.accent_foreground = c.text;
        t.primary = c.accent;
        t.primary_hover = c.accent.opacity(0.9);
        t.primary_active = c.accent.opacity(0.8);
        t.primary_foreground = c.on_accent;
        t.button_primary = t.primary;
        t.button_primary_hover = t.primary_hover;
        t.button_primary_active = t.primary_active;
        t.button_primary_foreground = t.primary_foreground;
        t.button = c.raised;
        t.button_hover = c.muted;
        t.button_active = c.line;
        t.button_foreground = c.text;
        t.secondary = c.raised;
        t.secondary_hover = c.muted;
        t.secondary_active = c.line;
        t.secondary_foreground = c.text;
        t.danger = c.bad;
        t.danger_foreground = c.on_accent;
        t.popover = c.raised;
        t.popover_foreground = c.text;
        t.overlay = c.scrim;
        t.switch = c.line_strong;
        t.switch_thumb = c.raised;
        t.title_bar = c.window;
        t.title_bar_border = c.line;
        t.success = c.ok;
        t.warning = c.warn;
        t.info = c.accent;
        t.scrollbar_thumb = c.line_strong;
        t.scrollbar_thumb_hover = c.text_secondary;
    });
}

/// The text styles of the design.
pub trait TextStyles: Styled + Sized {
    fn title(self) -> Self {
        self.text_size(px(20.))
            .font_weight(FontWeight::BOLD)
            .line_height(relative(1.4))
    }

    fn heading(self) -> Self {
        self.text_size(px(15.))
            .font_weight(FontWeight::BOLD)
            .line_height(relative(1.4))
    }

    fn body(self) -> Self {
        self.text_size(px(13.))
            .font_weight(FontWeight::NORMAL)
            .line_height(relative(1.55))
    }

    fn body_strong(self) -> Self {
        self.body().font_weight(FontWeight::MEDIUM)
    }

    fn caption(self) -> Self {
        self.text_size(px(12.))
            .font_weight(FontWeight::NORMAL)
            .line_height(relative(1.5))
    }

    /// addresses and fingerprints
    fn mono(self, cx: &App) -> Self {
        self.caption()
            .font_family(cx.theme().mono_font_family.clone())
    }

    fn code(self, cx: &App) -> Self {
        self.text_size(px(40.))
            .font_weight(FontWeight::MEDIUM)
            .line_height(relative(1.2))
            .font_family(cx.theme().mono_font_family.clone())
    }
}

impl<T: Styled> TextStyles for T {}

#[cfg(test)]
mod tests {
    // the glob would replace `#[test]` with the one of gpui
    use super::{Colors, Hsla};

    /// WCAG 2 contrast of two opaque colors
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let luminance = |color: Hsla| {
            let c = color.to_rgb();
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable() {
        for c in [Colors::light(), Colors::dark()] {
            for (text, background) in [
                (c.text, c.window),
                (c.text, c.desk),
                (c.text, c.muted),
                (c.text_secondary, c.window),
                (c.text_secondary, c.desk),
                (c.text_secondary, c.raised),
                (c.on_accent, c.accent),
                (c.accent_text, c.accent_soft),
                (c.accent_text, c.window),
                (c.ok, c.raised),
                (c.warn, c.warn_soft),
                (c.bad, c.bad_soft),
                (c.bad, c.window),
            ] {
                assert!(contrast(text, background) >= 4.5, "{text} on {background}");
            }
        }
    }
}
