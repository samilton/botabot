//! The Settings window (⌘, / Ctrl-,) and the list of keyboard shortcuts shown in the shortcuts panel.

use std::cell::RefCell;

use ely_editor::{Setting, SettingValue, SettingsEditor};
use gpui::{
    App, Bounds, Context, SharedString, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, div, prelude::*, px, size,
};

use crate::theme::{self, Appearance};

/// Every shortcut, in gpui key syntax (`secondary` is ⌘ on macOS, Ctrl elsewhere), and what it does.
pub const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Sessions",
        &[
            ("secondary-n", "New session"),
            ("alt-down", "Next session"),
            ("alt-up", "Previous session"),
            ("secondary-.", "Interrupt the running turn"),
        ],
    ),
    ("Prompt", &[("enter", "Send"), ("shift-enter", "New line")]),
    (
        "App",
        &[
            ("secondary-,", "Settings"),
            ("secondary-/", "Keyboard shortcuts"),
            ("secondary-q", "Quit"),
        ],
    ),
];

thread_local! {
    static WINDOW: RefCell<Option<WindowHandle<SettingsView>>> = const { RefCell::new(None) };
}

/// Brings the Settings window forward, opening it if needed.
pub fn open(cx: &mut App) {
    if let Some(handle) = WINDOW.with(|w| *w.borrow()) {
        if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(720.), px(480.)), cx);
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Settings".into()), ..Default::default() }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    cx.observe_window_appearance(window, |_, window, cx| theme::sync(window, cx)).detach();
                    SettingsView { section: 0 }
                })
            },
        )
        .expect("failed to open the Settings window");
    WINDOW.with(|w| *w.borrow_mut() = Some(handle));
}

pub struct SettingsView {
    section: usize,
}

fn appearance_key(a: Appearance) -> SharedString {
    a.label().to_lowercase().into()
}

fn choice(value: SharedString) -> SettingValue {
    SettingValue::Choice {
        value,
        choices: [Appearance::System, Appearance::Light, Appearance::Dark].map(appearance_key).to_vec(),
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = Setting {
            key: "appearance".into(),
            title: "Appearance".into(),
            description: "Follow the system, or always use light or dark.".into(),
            value: choice(appearance_key(theme::appearance(cx))),
            default: choice(appearance_key(Appearance::System)),
        };
        let this = cx.entity().downgrade();
        let editor = SettingsEditor::new("settings", [("General", vec![appearance])])
            .section(self.section)
            .on_section(move |ix, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.section = ix;
                    cx.notify();
                });
            })
            .on_change(|key, value, window, cx| {
                if let ("appearance", SettingValue::Choice { value, .. }) = (key.as_ref(), value) {
                    let a = [Appearance::System, Appearance::Light, Appearance::Dark]
                        .into_iter()
                        .find(|a| appearance_key(*a) == value)
                        .unwrap_or_default();
                    theme::set_appearance(a, window, cx);
                }
            });
        div()
            .size_full()
            .p_4()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_sm()
            .child(editor)
    }
}
