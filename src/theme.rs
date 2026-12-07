//! The app's palettes, light and dark. Everything visual pulls from here, and Ely's widgets
//! get palettes built from the same colors, so the two never drift apart.
//!
//! The accessors (`theme::bg()` and friends) read the palette for the current mode. It lives
//! in a thread-local because GPUI renders on one thread and the free helper functions that
//! build elements have no `cx`; [`sync`] is the only writer, and it redraws every window.
use std::cell::Cell;

use ely_core::theme::{Mode, Palette, Theme};
use gpui::{App, Global, Hsla, Rgba, Window, WindowAppearance, rgb, rgba};
use serde::{Deserialize, Serialize};

/// What the user picked: follow the OS, or force one mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn label(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }

    /// System → Light → Dark → System.
    pub fn next(self) -> Self {
        match self {
            Appearance::System => Appearance::Light,
            Appearance::Light => Appearance::Dark,
            Appearance::Dark => Appearance::System,
        }
    }
}

struct AppearanceSetting(Appearance);
impl Global for AppearanceSetting {}

#[derive(Clone, Copy)]
struct Colors {
    bg: Rgba,
    sidebar_bg: Rgba,
    panel_bg: Rgba,
    input_bg: Rgba,
    hover_bg: Rgba,
    selected_bg: Rgba,
    border: Rgba,
    text: Rgba,
    text_muted: Rgba,
    text_faint: Rgba,
    accent: Rgba,
    accent_hover: Rgba,
    /// Text on an accent-colored fill.
    on_accent: Rgba,
    selection: Rgba,
    green: Rgba,
    yellow: Rgba,
    red: Rgba,
    blue: Rgba,
    user_bubble: Rgba,
    tool_bg: Rgba,
}

impl Colors {
    fn dark() -> Self {
        Self {
            bg: rgb(0x16181d),
            sidebar_bg: rgb(0x1c1f26),
            panel_bg: rgb(0x21252d),
            input_bg: rgb(0x111317),
            hover_bg: rgb(0x2a2f39),
            selected_bg: rgb(0x2d3442),
            border: rgb(0x323844),
            text: rgb(0xe3e6ec),
            text_muted: rgb(0x9aa3b2),
            text_faint: rgb(0x5f6878),
            accent: rgb(0xd97757), // warm clay
            accent_hover: rgb(0xe58a6c),
            on_accent: rgb(0x16181d),
            selection: rgba(0xd9775740),
            green: rgb(0x6cc58a),
            yellow: rgb(0xe6c063),
            red: rgb(0xe5676a),
            blue: rgb(0x6ea8f0),
            user_bubble: rgb(0x2b3140),
            tool_bg: rgb(0x1a1d23),
        }
    }

    /// Warm paper greys to sit with Ely's light palette. The clay is a step darker than in
    /// dark mode so it holds up as text and under white labels.
    fn light() -> Self {
        Self {
            bg: rgb(0xfcfaf7),
            sidebar_bg: rgb(0xf4f1ed),
            panel_bg: rgb(0xffffff),
            input_bg: rgb(0xffffff),
            hover_bg: rgb(0xebe7e2),
            selected_bg: rgb(0xe4ddd5),
            border: rgb(0xdcd6cf),
            text: rgb(0x1c1a17),
            text_muted: rgb(0x5c5752),
            text_faint: rgb(0x77716b),
            accent: rgb(0xb14f2c),
            accent_hover: rgb(0x9b4425),
            on_accent: rgb(0xffffff),
            selection: rgba(0xb14f2c33),
            green: rgb(0x267b4c),
            yellow: rgb(0x9a5a10),
            red: rgb(0xb83b35),
            blue: rgb(0x2e69b2),
            user_bubble: rgb(0xf0e7de),
            tool_bg: rgb(0xf6f4f1),
        }
    }

    fn for_mode(mode: Mode) -> Self {
        match mode {
            Mode::Light => Self::light(),
            Mode::Dark => Self::dark(),
        }
    }

    /// Ely's palette for `mode`, with the tokens its widgets read set to these colors.
    fn ely_palette(&self, mode: Mode) -> Palette {
        let mut p = match mode {
            Mode::Light => Palette::light(false),
            Mode::Dark => Palette::dark(false),
        };
        p.bg = self.bg.into();
        // Ely fills inputs and cards with `surface`: keep them on the app's input color.
        p.surface = self.input_bg.into();
        p.sunken = self.input_bg.into();
        p.hover = self.hover_bg.into();
        p.active = self.selected_bg.into();
        p.border = self.border.into();
        p.border_strong = self.border.into();
        p.fg = self.text.into();
        p.fg_muted = self.text_muted.into();
        p.fg_subtle = self.text_faint.into();
        p.focus = self.accent.into();
        p.selection = self.selection.into();
        p.success = self.green.into();
        p.warning = self.yellow.into();
        p.danger = self.red.into();
        p.info = self.blue.into();
        p
    }
}

thread_local! {
    static MODE: Cell<Option<Mode>> = const { Cell::new(None) };
    static CURRENT: Cell<Colors> = Cell::new(Colors::dark());
}

fn current() -> Colors {
    CURRENT.with(Cell::get)
}

macro_rules! accessors {
    ($($name:ident),* $(,)?) => {
        $(pub fn $name() -> Rgba { current().$name })*
    };
}

accessors!(
    bg, sidebar_bg, panel_bg, input_bg, hover_bg, selected_bg, border, text, text_muted, text_faint,
    accent, accent_hover, on_accent, green, yellow, red, blue, user_bubble, tool_bg,
);

/// Gives Ely both palettes and loads the saved appearance. Call once, after `ely_core::init`;
/// the first [`sync`] sets the mode.
pub fn install(cx: &mut App) {
    for mode in [Mode::Light, Mode::Dark] {
        Theme::set_palette(mode, Some(Colors::for_mode(mode).ely_palette(mode)), cx);
    }
    cx.set_global(AppearanceSetting(crate::store::load_settings().appearance));
}

pub fn appearance(cx: &App) -> Appearance {
    cx.try_global::<AppearanceSetting>().map(|s| s.0).unwrap_or_default()
}

/// Saves `appearance` and applies it.
pub fn set_appearance(appearance: Appearance, window: &Window, cx: &mut App) {
    cx.set_global(AppearanceSetting(appearance));
    let mut settings = crate::store::load_settings();
    settings.appearance = appearance;
    crate::store::save_settings(&settings);
    sync(window, cx);
}

/// Applies the mode that the setting and `window`'s OS appearance call for, to the app and to
/// Ely, and redraws. Call at startup and whenever the OS appearance changes.
pub fn sync(window: &Window, cx: &mut App) {
    let mode = match appearance(cx) {
        Appearance::Light => Mode::Light,
        Appearance::Dark => Mode::Dark,
        Appearance::System => match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Mode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Mode::Light,
        },
    };
    if MODE.with(Cell::get) == Some(mode) {
        return;
    }
    log::info!("appearance: {:?} -> {mode:?}", appearance(cx));
    MODE.with(|m| m.set(Some(mode)));
    CURRENT.with(|c| c.set(Colors::for_mode(mode)));
    // At once, not faded: the app's own colors switch in one frame, so Ely's should too.
    Theme::set_mode_now(mode, cx);
    cx.refresh_windows();
}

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
