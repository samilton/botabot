//! A small dark palette. Everything visual pulls from here.
use gpui::{Hsla, Rgba, rgb, rgba};

pub fn bg() -> Rgba { rgb(0x16181d) }
pub fn sidebar_bg() -> Rgba { rgb(0x1c1f26) }
pub fn panel_bg() -> Rgba { rgb(0x21252d) }
pub fn input_bg() -> Rgba { rgb(0x111317) }
pub fn hover_bg() -> Rgba { rgb(0x2a2f39) }
pub fn selected_bg() -> Rgba { rgb(0x2d3442) }
pub fn border() -> Rgba { rgb(0x323844) }
pub fn text() -> Rgba { rgb(0xe3e6ec) }
pub fn text_muted() -> Rgba { rgb(0x9aa3b2) }
pub fn text_faint() -> Rgba { rgb(0x5f6878) }
pub fn accent() -> Rgba { rgb(0xd97757) } // warm clay
pub fn accent_hover() -> Rgba { rgb(0xe58a6c) }
pub fn selection() -> Rgba { rgba(0xd9775740) }
pub fn green() -> Rgba { rgb(0x6cc58a) }
pub fn yellow() -> Rgba { rgb(0xe6c063) }
pub fn red() -> Rgba { rgb(0xe5676a) }
pub fn blue() -> Rgba { rgb(0x6ea8f0) }
pub fn user_bubble() -> Rgba { rgb(0x2b3140) }
pub fn tool_bg() -> Rgba { rgb(0x1a1d23) }

pub fn mono() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

pub fn with_alpha(c: Rgba, a: f32) -> Hsla {
    let mut h: Hsla = c.into();
    h.a = a;
    h
}

/// Dark mode for Ely's widgets, with the tokens its inputs read set to this palette.
pub fn install_ely(cx: &mut gpui::App) {
    use ely_core::theme::{Mode, Palette, Theme};
    let mut p = Palette::dark(false);
    p.bg = bg().into();
    p.surface = input_bg().into();
    p.sunken = input_bg().into();
    p.hover = hover_bg().into();
    p.border = border().into();
    p.border_strong = border().into();
    p.fg = text().into();
    p.fg_muted = text_muted().into();
    p.fg_subtle = text_faint().into();
    p.focus = accent().into();
    p.selection = selection().into();
    p.danger = red().into();
    Theme::set_palette(Mode::Dark, Some(p), cx);
    Theme::set_mode_now(Mode::Dark, cx);
}
