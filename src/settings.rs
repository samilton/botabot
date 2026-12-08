//! The Settings window (⌘, / Ctrl-,) and the list of keyboard shortcuts shown in the shortcuts panel.

use std::cell::RefCell;

use ely_core::buttons::SegmentedControl;
use ely_core::forms::{Input, TextInput};
use ely_editor::{Setting, SettingValue, SettingsEditor};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, FontWeight, SharedString, TitlebarOptions,
    Window, WindowBounds, WindowHandle, WindowOptions, div, prelude::*, px, size,
};

use crate::fleet::{Kind, button};
use crate::theme::{self, Appearance};
use crate::{auth, server, store};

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
                    SettingsView::new(window, cx)
                })
            },
        )
        .expect("failed to open the Settings window");
    WINDOW.with(|w| *w.borrow_mut() = Some(handle));
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    General,
    Server,
}

enum ServerStatus {
    NotSignedIn,
    Working(&'static str),
    SignedIn(server::Me),
    Failed(String),
}

pub struct SettingsView {
    tab: Tab,
    section: usize,
    server_url: Entity<TextInput>,
    status: ServerStatus,
}

impl SettingsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = store::load_settings().server_url;
        let server_url = cx.new(|cx| {
            let mut input = TextInput::new(window, cx).placeholder("https://botabot.example.org");
            if let Some(url) = &saved {
                input.set_text(url.clone(), cx);
            }
            input
        });
        let mut this = Self { tab: Tab::General, section: 0, server_url, status: ServerStatus::NotSignedIn };
        if let (Some(url), Some(_)) = (saved, auth::account()) {
            this.refresh(url, cx);
        }
        this
    }

    /// Asks the server who we are, with the token we already hold.
    fn refresh(&mut self, url: String, cx: &mut Context<Self>) {
        self.status = ServerStatus::Working("Checking your sign-in…");
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { server::check(&url) }).await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(me) => ServerStatus::SignedIn(me),
                    Err(e) => ServerStatus::Failed(format!("{e:#}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Discovery, then the browser sign-in, then `/me`.
    fn connect(&mut self, cx: &mut Context<Self>) {
        let url = server::normalize_url(self.server_url.read(cx).text());
        if url.is_empty() {
            self.status = ServerStatus::Failed("Enter the server's URL".into());
            cx.notify();
            return;
        }
        let mut settings = store::load_settings();
        settings.server_url = Some(url.clone());
        store::save_settings(&settings);
        self.status = ServerStatus::Working("Contacting the server…");
        cx.notify();

        cx.spawn(async move |this, cx| {
            let fail = |this: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp, e: anyhow::Error| {
                let _ = this.update(cx, |this, cx| {
                    this.status = ServerStatus::Failed(format!("{e:#}"));
                    cx.notify();
                });
            };
            let u = url.clone();
            let discovery = match cx.background_executor().spawn(async move { server::discover(&u) }).await {
                Ok(d) => d,
                Err(e) => return fail(&this, cx, e),
            };
            let pending = match auth::begin_sign_in(discovery.auth_config()) {
                Ok(p) => p,
                Err(e) => return fail(&this, cx, e),
            };
            let _ = this.update(cx, |this, cx| {
                cx.open_url(&pending.url);
                this.status = ServerStatus::Working("Finish signing in in your browser…");
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move {
                    pending.finish()?;
                    server::check(&url)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(me) => ServerStatus::SignedIn(me),
                    Err(e) => ServerStatus::Failed(format!("{e:#}")),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        auth::sign_out();
        self.status = ServerStatus::NotSignedIn;
        cx.notify();
    }

    fn render_general(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = Setting {
            key: "appearance".into(),
            title: "Appearance".into(),
            description: "Follow the system, or always use light or dark.".into(),
            value: choice(appearance_key(theme::appearance(cx))),
            default: choice(appearance_key(Appearance::System)),
        };
        let this = cx.entity().downgrade();
        SettingsEditor::new("settings", [("General", vec![appearance])])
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
            })
    }

    fn render_server(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = matches!(self.status, ServerStatus::Working(_));
        let status: AnyElement = match &self.status {
            ServerStatus::NotSignedIn => div().text_color(theme::text_muted()).child("Not signed in.").into_any_element(),
            ServerStatus::Working(what) => div().text_color(theme::text_muted()).child(*what).into_any_element(),
            ServerStatus::Failed(e) => div().text_color(theme::red()).child(e.clone()).into_any_element(),
            ServerStatus::SignedIn(me) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size_2().rounded_full().bg(theme::green()))
                        .child(format!(
                            "Signed in as {}",
                            me.name.clone().or_else(|| me.username.clone()).unwrap_or_else(|| "you".into())
                        )),
                )
                .when_some(me.username.clone(), |d, u| d.child(div().text_xs().text_color(theme::text_muted()).child(u)))
                .when(!me.roles.is_empty(), |d| {
                    d.child(div().text_xs().text_color(theme::text_muted()).child(format!("Roles: {}", me.roles.join(", "))))
                })
                .into_any_element(),
        };
        let signed_in = matches!(self.status, ServerStatus::SignedIn(_));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .max_w(px(520.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Botabot server"))
                    .child(div().text_xs().text_color(theme::text_muted()).child(
                        "Your organization's Botabot server runs your agents and keeps your sessions. \
                         Enter its address and sign in with your work account.",
                    )),
            )
            .child(Input::new(&self.server_url))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("connect", if signed_in { "Sign in again" } else { "Connect and sign in" }, Kind::Primary)
                            .when(!busy, |b| b.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.connect(cx)))),
                    )
                    .when(signed_in, |d| {
                        d.child(
                            button("signout", "Sign out", Kind::Ghost)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_out(cx))),
                        )
                    }),
            )
            .child(status)
    }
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
        let this = cx.entity().downgrade();
        let tabs = SegmentedControl::new("settings-tab", if self.tab == Tab::General { "general" } else { "server" })
            .segment("general", "General", None)
            .segment("server", "Server", None)
            .on_change(move |key, _, cx| {
                let tab = if key.as_ref() == "server" { Tab::Server } else { Tab::General };
                let _ = this.update(cx, |this, cx| {
                    this.tab = tab;
                    cx.notify();
                });
            });
        let page: AnyElement = match self.tab {
            Tab::General => self.render_general(cx).into_any_element(),
            Tab::Server => self.render_server(cx).into_any_element(),
        };
        div()
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_sm()
            .child(div().flex().child(tabs))
            .child(div().flex_1().min_h(px(0.)).child(page))
    }
}
