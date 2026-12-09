//! The root view: fleet sidebar + the selected session (or the new-session form).

use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight,
    KeyBinding, PathPromptOptions, Rgba, SharedString, Stateful, Subscription, Task, Window,
    actions, div, prelude::*, px,
};

use crate::backend::{BackendKind, PermissionMode, SessionConfig};
use crate::session::{Entry, Session, Status, truncate};
use crate::history::{self, PastSession};
use gpui_component::clipboard::Clipboard;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::text::TextView;
use crate::{auth, store, theme};

actions!(fleet, [NewSession, NextSession, PrevSession, InterruptSession, Quit, OpenSettings, ShowShortcuts]);

/// The platform's primary modifier on `key`: cmd on macOS, ctrl elsewhere.
macro_rules! secondary {
    ($key:literal) => {
        if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) }
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("n"), NewSession, None),
        KeyBinding::new("alt-down", NextSession, None),
        KeyBinding::new("alt-up", PrevSession, None),
        KeyBinding::new(secondary!("."), InterruptSession, None),
        KeyBinding::new(secondary!("q"), Quit, None),
        KeyBinding::new(secondary!(","), OpenSettings, None),
        KeyBinding::new(secondary!("/"), ShowShortcuts, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &OpenSettings, cx| crate::settings::open(cx));
}

struct NewSessionForm {
    name: Entity<InputState>,
    cwd: Entity<InputState>,
    model: Entity<InputState>,
    kagent_url: Entity<InputState>,
    kagent_agent: Entity<InputState>,
    first_prompt: Entity<TextareaState>,
    backend: BackendKind,
    mode: PermissionMode,
    error: Option<String>,
    /// The agents the kagent controller offers, as `namespace/name`.
    agents: AgentList,
    /// Agents picked in the list; Start opens one session for each.
    picked: Vec<String>,
}

/// Your earlier sessions with the one picked agent, from kagent.
enum KagentPast {
    /// No single agent picked.
    Idle,
    Loading,
    Loaded(Vec<crate::backend::kagent::PastKagentSession>),
    Failed(String),
}

enum AgentList {
    Loading,
    Loaded(Vec<String>),
    /// Couldn't list them: the free-text field takes over.
    Failed(String),
}

pub struct Fleet {
    sessions: Vec<Entity<Session>>,
    selected: Option<usize>,
    composing: bool,
    prompt: Entity<TextareaState>,
    form: NewSessionForm,
    focus: FocusHandle,
    /// Claude Code sessions previously run in the composer's working directory.
    past: Vec<PastSession>,
    past_loading: bool,
    /// Entra sign-in state (only shown when auth.json exists in the config folder).
    auth_configured: bool,
    account: Option<auth::Account>,
    signing_in: bool,
    auth_error: Option<String>,
    shortcuts_open: bool,
    _past_task: Option<Task<()>>,
    _agents_task: Option<Task<()>>,
    kagent_past: KagentPast,
    _kagent_past_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
    _ticker: gpui::Task<()>,
}

impl Focusable for Fleet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Fleet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Message this session…  (Enter to send, Shift-Enter for a new line)")
        });
        let mk = |ph: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let form = NewSessionForm {
            name: mk("e.g. api-refactor", window, cx),
            cwd: mk("~/Projects/my-repo", window, cx),
            model: mk("default (e.g. opus, sonnet, haiku)", window, cx),
            kagent_url: mk("http://127.0.0.1:8083", window, cx),
            kagent_agent: mk("namespace/name (kubectl get agents -A)", window, cx),
            first_prompt: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 10)
                    .placeholder("Optional first prompt  (⌘/Ctrl-Enter to start)")
            }),
            backend: BackendKind::ClaudeCli,
            mode: PermissionMode::Default,
            error: None,
            agents: AgentList::Loading,
            picked: Vec::new(),
        };
        if let Ok(cwd) = std::env::current_dir() {
            form.cwd.update(cx, |i, cx| i.set_value(cwd.display().to_string(), window, cx));
        }

        // Enter sends; Shift-Enter adds a line.
        let mut subs = vec![cx.subscribe_in(&prompt, window, |this, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { shift: false, .. }) {
                this.send_prompt(window, cx)
            }
        })];
        // In the form, Enter in a one-line field starts the session; in the first prompt, ⌘/Ctrl-Enter.
        for input in [&form.name, &form.cwd, &form.model, &form.kagent_url, &form.kagent_agent] {
            subs.push(cx.subscribe_in(input, window, |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.create_session(window, cx)
                }
            }));
        }
        subs.push(cx.subscribe_in(&form.first_prompt, window, |this, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { secondary: true, .. }) {
                this.create_session(window, cx)
            }
        }));

        subs.push(cx.subscribe(&form.kagent_url, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.refresh_agents(cx)
            }
        }));
        subs.push(cx.subscribe(&form.cwd, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.refresh_past(cx)
            }
        }));

        theme::sync(window, cx);
        subs.push(cx.observe_window_appearance(window, |_, window, cx| theme::sync(window, cx)));

        // Repaint once a second so "working 12s" style timers advance.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });

        let mut fleet = Self {
            sessions: Vec::new(),
            selected: None,
            composing: false,
            prompt,
            form,
            focus: cx.focus_handle(),
            past: Vec::new(),
            past_loading: false,
            auth_configured: auth::config().is_some(),
            account: auth::account(),
            signing_in: false,
            auth_error: None,
            shortcuts_open: false,
            _past_task: None,
            _agents_task: None,
            kagent_past: KagentPast::Idle,
            _kagent_past_task: None,
            _subs: subs,
            _ticker: ticker,
        };
        let saved = store::load();
        // Start the form on the kagent controller used last, so it needn't be retyped.
        if let Some(url) = saved.iter().rev().map(|c| c.kagent_url.trim()).find(|u| !u.is_empty()) {
            let url = url.to_owned();
            fleet.form.kagent_url.update(cx, |i, cx| i.set_value(url, window, cx));
        }
        for config in saved {
            fleet.add_session(config, cx);
        }
        fleet.refresh_past(cx);
        if fleet.sessions.is_empty() {
            fleet.open_composer(window, cx);
        } else {
            fleet.select(0, window, cx);
        }
        fleet
    }

    fn add_session(&mut self, config: SessionConfig, cx: &mut Context<Self>) -> Entity<Session> {
        let session = cx.new(|_| Session::new(config));
        self._subs.push(cx.observe(&session, |_, _, cx| cx.notify()));
        self._subs.push(cx.subscribe(&session, |this, _, _: &crate::session::ConfigChanged, cx| this.save(cx)));
        session.update(cx, |s, cx| s.load_history(cx));
        self.sessions.push(session.clone());
        session
    }

    /// Rescan ~/.claude/projects for the composer's folder (debounced; typing restarts it).
    fn refresh_past(&mut self, cx: &mut Context<Self>) {
        let cwd = self.form.cwd.read(cx).value().trim().to_owned();
        self.past_loading = true;
        self._past_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let past = cx.background_executor().spawn(async move { history::list(&cwd) }).await;
            let _ = this.update(cx, |this, cx| {
                this.past = past;
                this.past_loading = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Asks the kagent controller which agents it has (after a pause, so typing a URL
    /// doesn't fire a request per key).
    fn refresh_agents(&mut self, cx: &mut Context<Self>) {
        let url = self.form.kagent_url.read(cx).value().trim().to_owned();
        self.form.agents = AgentList::Loading;
        self._agents_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let result = cx
                .background_executor()
                .spawn(async move { crate::backend::kagent::list_agents(&url) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.form.agents = match result {
                    Ok(agents) => {
                        this.form.picked.retain(|p| agents.contains(p));
                        if agents.len() == 1 && this.form.picked.is_empty() {
                            this.form.picked = agents.clone();
                        }
                        AgentList::Loaded(agents)
                    }
                    Err(e) => AgentList::Failed(format!("{e:#}")),
                };
                this.refresh_kagent_past(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// With exactly one agent picked, asks kagent for your earlier sessions with it.
    fn refresh_kagent_past(&mut self, cx: &mut Context<Self>) {
        let agent = match self.form.picked.as_slice() {
            [one] if self.form.backend == BackendKind::Kagent => one.clone(),
            _ => {
                self.kagent_past = KagentPast::Idle;
                self._kagent_past_task = None;
                return;
            }
        };
        let url = self.form.kagent_url.read(cx).value().trim().to_owned();
        self.kagent_past = KagentPast::Loading;
        self._kagent_past_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::backend::kagent::list_sessions(&url, &agent) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.kagent_past = match result {
                    Ok(list) => KagentPast::Loaded(list),
                    Err(e) => KagentPast::Failed(format!("{e:#}")),
                };
                cx.notify();
            });
        }));
    }

    /// Add an earlier kagent session to the fleet (or jump to it if it's already there).
    fn resume_kagent(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let KagentPast::Loaded(list) = &self.kagent_past else { return };
        let Some(past) = list.get(ix).cloned() else { return };
        let Some(agent) = self.form.picked.first().cloned() else { return };
        if let Some(existing) = self
            .sessions
            .iter()
            .position(|s| s.read(cx).config.resume.as_deref() == Some(past.id.as_str()))
        {
            self.select(existing, window, cx);
            return;
        }
        let f = &self.form;
        let text = |e: &Entity<InputState>, cx: &App| e.read(cx).value().trim().to_owned();
        let config = SessionConfig {
            name: truncate(&past.title, 40),
            backend: BackendKind::Kagent,
            cwd: text(&f.cwd, cx),
            model: text(&f.model, cx),
            permission_mode: f.mode,
            resume: Some(past.id.clone()),
            kagent_url: text(&f.kagent_url, cx),
            kagent_agent: agent,
        };
        let session = self.add_session(config, cx);
        session.update(cx, |s, cx| s.start(cx));
        self.save(cx);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(config) = auth::config() else { return };
        let pending = match auth::begin_sign_in(config) {
            Ok(p) => p,
            Err(e) => {
                self.auth_error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        cx.open_url(&pending.url);
        self.signing_in = true;
        self.auth_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { pending.finish() }).await;
            let _ = this.update(cx, |this, cx| {
                this.signing_in = false;
                match result {
                    Ok(acct) => this.account = Some(acct),
                    Err(e) => this.auth_error = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        auth::sign_out();
        self.account = None;
        cx.notify();
    }

    fn render_shortcuts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let groups = crate::settings::SHORTCUTS.iter().map(|(group, keys)| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::text_muted()).child(*group))
                .children(keys.iter().map(|(keys, what)| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_6()
                        .py_0p5()
                        .child(*what)
                        .child(div().px_1p5().rounded_sm().border_1().border_color(theme::border()).text_xs().font_family(theme::mono()).child(key_label(keys)))
                }))
        });
        // A centered panel over a dimmed backdrop; clicking the backdrop or ⌘/ closes it.
        div()
            .id("shortcuts-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0., 0., 0., 0.4))
            .on_click(move |_, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.shortcuts_open = false;
                    cx.notify();
                });
            })
            .child(
                div()
                    .id("shortcuts")
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .min_w(px(380.))
                    .p_5()
                    .rounded_lg()
                    .bg(theme::panel_bg())
                    .border_1()
                    .border_color(theme::border())
                    .text_sm()
                    .text_color(theme::text())
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Keyboard shortcuts"))
                    .children(groups),
            )
    }

    fn render_account(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match (&self.account, self.signing_in) {
            (_, true) => div()
                .text_xs()
                .text_color(theme::text_muted())
                .child("Finish signing in in your browser…")
                .into_any_element(),
            (Some(acct), false) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(dot(theme::green()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_xs().truncate().child(acct.name.clone()))
                        .child(div().text_xs().text_color(theme::text_faint()).truncate().child(acct.username.clone())),
                )
                .child(
                    button("signout", "Sign out", Kind::Ghost)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_out(cx))),
                )
                .into_any_element(),
            (None, false) => button("signin", "Sign in with Entra ID", Kind::Ghost)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.sign_in(cx)))
                .into_any_element(),
        };
        div()
            .mx_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(theme::text_muted()).child("kagent identity"))
            .child(body)
            .when_some(self.auth_error.clone(), |d, e| {
                d.child(div().text_xs().text_color(theme::red()).child(truncate(&e, 300)))
            })
    }

    fn browse_cwd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose working directory".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(dir) = paths.into_iter().next() {
                        this.form.cwd.update(cx, |i, cx| i.set_value(dir.display().to_string(), window, cx));
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => {
                    this.form.error = Some(format!("Folder picker unavailable: {e:#}"));
                    cx.notify();
                }
                Err(_) => {}
            });
        })
        .detach();
    }

    /// Add a past Claude Code session to the fleet (or jump to it if it's already there).
    fn resume_past(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(past) = self.past.get(ix).cloned() else { return };
        if let Some(existing) = self
            .sessions
            .iter()
            .position(|s| s.read(cx).config.resume.as_deref() == Some(past.id.as_str()))
        {
            self.select(existing, window, cx);
            return;
        }
        let f = &self.form;
        let text = |e: &Entity<InputState>, cx: &App| e.read(cx).value().trim().to_owned();
        let backend = if f.backend == BackendKind::Kagent { BackendKind::ClaudeCli } else { f.backend };
        let config = SessionConfig {
            name: truncate(&past.title, 40),
            backend,
            cwd: text(&f.cwd, cx),
            model: text(&f.model, cx),
            permission_mode: f.mode,
            resume: Some(past.id.clone()),
            kagent_url: String::new(),
            kagent_agent: String::new(),
        };
        let session = self.add_session(config, cx);
        session.update(cx, |s, cx| s.start(cx));
        self.save(cx);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn save(&self, cx: &App) {
        let configs: Vec<SessionConfig> = self.sessions.iter().map(|s| s.read(cx).config.clone()).collect();
        store::save(&configs);
    }

    fn current(&self) -> Option<&Entity<Session>> {
        self.selected.and_then(|i| self.sessions.get(i))
    }

    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.sessions.len() {
            return;
        }
        self.selected = Some(ix);
        self.composing = false;
        self.sessions[ix].update(cx, |s, _| {
            s.unread = false;
            s.scroll.scroll_to_bottom();
        });
        window.focus(&self.prompt.focus_handle(cx), cx);
        cx.notify();
    }

    fn open_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composing = true;
        self.form.error = None;
        if self.form.backend == BackendKind::Kagent {
            self.refresh_agents(cx);
        }
        window.focus(&self.form.name.focus_handle(cx), cx);
        cx.notify();
    }

    fn create_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = &self.form;
        let text = |e: &Entity<InputState>, cx: &App| e.read(cx).value().trim().to_owned();
        let mut name = text(&f.name, cx);
        if name.is_empty() {
            name = format!("session-{}", self.sessions.len() + 1);
        }
        let base = SessionConfig {
            name: name.clone(),
            backend: f.backend,
            cwd: text(&f.cwd, cx),
            model: text(&f.model, cx),
            permission_mode: f.mode,
            resume: None,
            kagent_url: text(&f.kagent_url, cx),
            kagent_agent: String::new(),
        };
        let mut configs = Vec::new();
        if base.backend == BackendKind::Kagent {
            // Picked agents when the list loaded; otherwise whatever was typed.
            let agents = match &f.agents {
                AgentList::Loaded(_) => f.picked.clone(),
                _ => Some(text(&f.kagent_agent, cx)).filter(|a| !a.is_empty()).into_iter().collect(),
            };
            if agents.is_empty() {
                self.form.error = Some("Pick at least one agent".into());
                cx.notify();
                return;
            }
            let named = !text(&f.name, cx).is_empty();
            let several = agents.len() > 1;
            for agent in agents {
                let short = agent.rsplit('/').next().unwrap_or(&agent).to_owned();
                let name = match (named, several) {
                    (true, false) => name.clone(),
                    (true, true) => format!("{name}-{short}"),
                    (false, _) => short,
                };
                configs.push(SessionConfig { name, kagent_agent: agent, ..base.clone() });
            }
        } else {
            configs.push(base);
        }
        let first = f.first_prompt.read(cx).value().trim().to_owned();
        for config in configs {
            let session = self.add_session(config, cx);
            session.update(cx, |s, cx| {
                s.start(cx);
                if !first.is_empty() {
                    s.send_prompt(first.clone(), cx);
                }
            });
        }
        self.form.name.update(cx, |i, cx| i.set_value("", window, cx));
        self.form.first_prompt.update(cx, |i, cx| i.set_value("", window, cx));
        self.save(cx);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn remove_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selected else { return };
        let session = self.sessions.remove(ix);
        session.update(cx, |s, cx| s.stop(cx));
        self.save(cx);
        if self.sessions.is_empty() {
            self.selected = None;
            self.open_composer(window, cx);
        } else {
            self.select(ix.min(self.sessions.len() - 1), window, cx);
        }
    }

    fn send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.prompt.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let Some(session) = self.current().cloned() else { return };
        session.update(cx, |s, cx| s.send_prompt(text, cx));
        self.prompt.update(cx, |i, cx| i.set_value("", window, cx));
    }

    fn on_new(&mut self, _: &NewSession, window: &mut Window, cx: &mut Context<Self>) {
        self.open_composer(window, cx);
    }

    fn on_next(&mut self, _: &NextSession, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sessions.is_empty() {
            let ix = self.selected.map_or(0, |i| (i + 1) % self.sessions.len());
            self.select(ix, window, cx);
        }
    }

    fn on_prev(&mut self, _: &PrevSession, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sessions.is_empty() {
            let n = self.sessions.len();
            let ix = self.selected.map_or(0, |i| (i + n - 1) % n);
            self.select(ix, window, cx);
        }
    }

    fn on_shortcuts(&mut self, _: &ShowShortcuts, _: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts_open = !self.shortcuts_open;
        cx.notify();
    }

    fn on_interrupt(&mut self, _: &InterruptSession, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.current().cloned() {
            s.update(cx, |s, cx| s.interrupt(cx));
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Primary,
    Ghost,
    Danger,
}

pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: Kind) -> Stateful<gpui::Div> {
    let (bg, hover, fg) = match kind {
        Kind::Primary => (theme::accent(), theme::accent_hover(), theme::on_accent()),
        Kind::Ghost => (theme::panel_bg(), theme::hover_bg(), theme::text()),
        Kind::Danger => (theme::panel_bg(), theme::hover_bg(), theme::red()),
    };
    div()
        .id(id.into())
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .bg(bg)
        .text_color(fg)
        .border_1()
        .border_color(theme::border())
        .hover(move |s| s.bg(hover))
        .child(label.into())
}

pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .border_1()
        .border_color(if active { theme::accent() } else { theme::border() })
        .bg(if active { theme::with_alpha(theme::accent(), 0.15) } else { theme::panel_bg().into() })
        .text_color(if active { theme::accent() } else { theme::text_muted() })
        .hover(|s| s.bg(theme::hover_bg()))
        .child(label.into())
}

fn status_color(status: Status) -> Rgba {
    match status {
        Status::Stopped => theme::text_faint(),
        Status::Idle => theme::green(),
        Status::Working => theme::blue(),
        Status::NeedsInput => theme::yellow(),
        Status::Error => theme::red(),
    }
}

fn dot(color: Rgba) -> gpui::Div {
    div().size(px(8.)).rounded_full().bg(color).flex_none()
}

fn cost(usd: f64) -> String {
    if usd < 1.0 { format!("${usd:.4}") } else { format!("${usd:.2}") }
}

fn ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        _ => format!("{}h", s / 3600),
    }
}

fn field(label: &'static str, input: &Entity<InputState>) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(theme::text_muted()).child(label))
        .child(Input::new(input))
}

impl Fleet {
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut running = 0;
        let mut waiting = 0;
        let mut total_cost = 0.0;
        let cards: Vec<AnyElement> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(ix, entity)| {
                let s = entity.read(cx);
                if s.is_running() {
                    running += 1;
                }
                if s.status == Status::NeedsInput {
                    waiting += 1;
                }
                total_cost += s.cost_usd;
                let selected = self.selected == Some(ix) && !self.composing;
                let subtitle = match s.config.backend {
                    BackendKind::Kagent => s.config.kagent_agent.clone(),
                    _ => s.config.cwd.clone(),
                };
                let status_text = match s.status {
                    Status::Working => format!("working · {}", ago(s.last_activity.elapsed())),
                    other => other.label().to_owned(),
                };
                div()
                    .id(("session", ix))
                    .min_w(px(0.))
                    .overflow_hidden()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if selected { theme::selected_bg() } else { theme::sidebar_bg() })
                    .hover(|st| st.bg(theme::hover_bg()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select(ix, window, cx)))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(dot(status_color(s.status)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_sm()
                                    .font_weight(if s.unread && !selected { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                    .child(s.config.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme::panel_bg())
                                    .text_color(theme::text_muted())
                                    .child(s.config.backend.short()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(div().flex_none().text_color(status_color(s.status)).child(status_text))
                            .child(div().flex_1().min_w(px(0.)).truncate().child(subtitle)),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .w(px(280.))
            .flex_none()
            .overflow_hidden()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::sidebar_bg())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_lg().font_weight(FontWeight::BOLD).child("Botabot"))
                    .child(
                        button("new", "+ New", Kind::Primary)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_composer(window, cx))),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_3()
                    .text_xs()
                    .text_color(theme::text_muted())
                    .child(format!(
                        "{} sessions · {running} running · {waiting} need you · {}",
                        self.sessions.len(),
                        cost(total_cost)
                    )),
            )
            .child(
                div()
                    .id("session-list")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(cards),
            )
            // Sign-in sits at the very bottom. Settings (⌘,) and shortcuts (⌘/) are in the app menu.
            .when(self.auth_configured, |d| d.child(self.render_account(cx)))
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        let backends = BackendKind::ALL.iter().enumerate().map(|(i, &b)| {
            chip(("backend", i), b.label(), f.backend == b)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.form.backend = b;
                    if b == BackendKind::Kagent {
                        this.refresh_agents(cx);
                    }
                    window.focus(&this.form.name.focus_handle(cx), cx);
                    cx.notify();
                }))
        });
        let modes = PermissionMode::ALL.iter().enumerate().map(|(i, &m)| {
            chip(("mode", i), m.label(), f.mode == m).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.form.mode = m;
                window.focus(&this.form.first_prompt.focus_handle(cx), cx);
                cx.notify();
            }))
        });
        let is_kagent = f.backend == BackendKind::Kagent;
        let hint = match f.backend {
            BackendKind::ClaudeCli => "Spawns `claude -p` with the stream-json protocol. Permission prompts come back here.",
            BackendKind::AgentSdk => "Runs sidecar/sdk-bridge.mjs with @anthropic-ai/claude-agent-sdk (needs Node + `npm install` in sidecar/).",
            BackendKind::Kagent => "Talks A2A to a kagent Agent. Port-forward first: kubectl -n kagent port-forward svc/kagent-controller 8083",
        };

        div()
            .id("composer")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(48.))
            .child(
                div()
                    .w(px(560.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_6()
                    .rounded_lg()
                    .bg(theme::panel_bg())
                    .border_1()
                    .border_color(theme::border())
                    .child(div().text_xl().font_weight(FontWeight::BOLD).child("New session"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(theme::text_muted()).child("Backend"))
                            .child(div().flex().gap_2().children(backends))
                            .child(div().text_xs().text_color(theme::text_faint()).child(hint)),
                    )
                    .child(field("Name", &f.name))
                    .when(!is_kagent, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(theme::text_muted()).child("Working directory"))
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .items_center()
                                        .child(div().flex_1().min_w(px(0.)).child(f.cwd.clone()))
                                        .child(
                                            button("browse", "Browse…", Kind::Ghost)
                                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.browse_cwd(window, cx))),
                                        ),
                                ),
                        )
                            .child(field("Model", &f.model))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(div().text_xs().text_color(theme::text_muted()).child("Permissions"))
                                    .child(div().flex().gap_2().children(modes)),
                            )
                    })
                    .when(is_kagent, |d| {
                        d.child(field("kagent controller URL", &f.kagent_url))
                            .child(self.render_agent_picker(cx))
                            .child(self.render_kagent_past(cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(theme::text_muted()).child("First prompt"))
                            .child(Textarea::new(&f.first_prompt)),
                    )
                    .when(!is_kagent, |d| d.child(self.render_past(cx)))
                    .when_some(f.error.clone(), |d, e| d.child(div().text_sm().text_color(theme::red()).child(e)))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .when(!self.sessions.is_empty(), |d| {
                                d.child(button("cancel", "Cancel", Kind::Ghost).on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        let ix = this.selected.unwrap_or(0);
                                        this.select(ix, window, cx)
                                    },
                                )))
                            })
                            .child(
                                button("create", "Start session", Kind::Primary)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.create_session(window, cx))),
                            ),
                    ),
            )
    }

    fn render_agent_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        let label = |t: String| div().text_xs().text_color(theme::text_muted()).child(t);
        let note = |t: String| div().text_xs().text_color(theme::text_faint()).child(t);
        let col = div().flex().flex_col().gap_1();
        match &f.agents {
            AgentList::Loading => col.child(label("Agents".into())).child(note("Asking kagent for its agents…".into())),
            AgentList::Failed(e) => col
                .child(field("Agent (namespace/name)", &f.kagent_agent))
                .child(note(format!("Couldn't list agents: {e}"))),
            AgentList::Loaded(agents) if agents.is_empty() => {
                col.child(label("Agents".into())).child(note("This kagent has no agents yet.".into()))
            }
            AgentList::Loaded(agents) => {
                let chips = agents.iter().enumerate().map(|(i, agent)| {
                    let on = f.picked.contains(agent);
                    let agent = agent.clone();
                    chip(("agent", i), SharedString::from(agent.clone()), on).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let picked = &mut this.form.picked;
                            match picked.iter().position(|p| *p == agent) {
                                Some(ix) => {
                                    picked.remove(ix);
                                }
                                None => picked.push(agent.clone()),
                            }
                            this.form.error = None;
                            this.refresh_kagent_past(cx);
                            cx.notify();
                        },
                    ))
                });
                let n = f.picked.len();
                col.child(label("Agents".into()))
                    .child(div().flex().flex_wrap().gap_2().children(chips))
                    .child(note(match n {
                        0 => "Pick one or more; each gets its own session.".into(),
                        1 => "1 agent picked.".into(),
                        n => format!("{n} agents picked: Start opens a session for each."),
                    }))
            }
        }
    }

    fn render_past(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let in_fleet: Vec<String> =
            self.sessions.iter().filter_map(|s| s.read(cx).config.resume.clone()).collect();
        let header = if self.past_loading {
            "Previous sessions in this folder · scanning…".to_owned()
        } else if self.past.is_empty() {
            "No previous Claude Code sessions in this folder".to_owned()
        } else {
            format!("Previous sessions in this folder ({})", self.past.len())
        };
        let rows = self.past.iter().take(8).enumerate().map(|(ix, p)| {
            let age = p.modified.elapsed().unwrap_or_default();
            let already = in_fleet.contains(&p.id);
            let meta = [
                Some(format!("{} ago", ago(age))),
                Some(format!("{} msgs", p.messages)),
                p.git_branch.clone(),
                Some(truncate(&p.id, 8)),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            div()
                .id(("past", ix))
                .px_3()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .bg(theme::input_bg())
                .hover(|s| s.bg(theme::hover_bg()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.resume_past(ix, window, cx)))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_sm().truncate().child(p.title.clone()))
                        .when_some(p.last_prompt.clone().filter(|lp| *lp != p.title), |d, lp| {
                            d.child(div().text_xs().text_color(theme::text_muted()).truncate().child(lp))
                        })
                        .child(div().text_xs().text_color(theme::text_faint()).child(meta)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if already { theme::text_muted() } else { theme::accent() })
                        .child(if already { "Open" } else { "Resume →" }),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(theme::text_muted()).child(header))
            .children(rows)
            .when(self.past.len() > 8, |d| {
                d.child(div().text_xs().text_color(theme::text_faint()).child(format!("…and {} older", self.past.len() - 8)))
            })
    }

    fn render_kagent_past(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let note = |t: String| div().text_xs().text_color(theme::text_faint()).child(t);
        let header = |t: String| div().text_xs().text_color(theme::text_muted()).child(t);
        let col = div().flex().flex_col().gap_1();
        let list = match &self.kagent_past {
            KagentPast::Idle => return col,
            KagentPast::Loading => return col.child(header("Your earlier sessions · loading…".into())),
            KagentPast::Failed(e) => return col.child(note(format!("Couldn't list earlier sessions: {e}"))),
            KagentPast::Loaded(list) if list.is_empty() => {
                return col.child(note("No earlier sessions of yours with this agent.".into()));
            }
            KagentPast::Loaded(list) => list,
        };
        let in_fleet: Vec<String> =
            self.sessions.iter().filter_map(|s| s.read(cx).config.resume.clone()).collect();
        let rows = list.iter().take(8).enumerate().map(|(ix, p)| {
            let already = in_fleet.contains(&p.id);
            let age = p.updated.elapsed().unwrap_or_default();
            let meta = [
                Some(format!("{} ago", ago(age))),
                (p.turns > 0).then(|| format!("{} turns", p.turns)),
                Some(truncate(&p.id, 8)),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            div()
                .id(("kagent-past", ix))
                .px_3()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .bg(theme::input_bg())
                .hover(|s| s.bg(theme::hover_bg()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.resume_kagent(ix, window, cx)))
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(div().text_sm().truncate().child(p.title.clone()))
                        .when_some(p.last_prompt.clone(), |d, lp| {
                            d.child(div().text_xs().text_color(theme::text_muted()).truncate().child(lp))
                        })
                        .child(div().text_xs().text_color(theme::text_faint()).child(meta)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if already { theme::text_muted() } else { theme::accent() })
                        .child(if already { "Open" } else { "Resume →" }),
                )
        });
        col.child(header(format!("Your earlier sessions ({})", list.len()))).children(rows)
    }

    fn render_session(&self, session: &Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Entries first: rendering them needs `cx`, which the read below then borrows.
        let sid = session.entity_id().as_u64();
        let entries: Vec<AnyElement> = session.update(cx, |s, cx| {
            s.transcript.iter().enumerate().map(|(ix, e)| render_entry(sid, ix, e, window, cx)).collect()
        });
        let s = session.read(cx);
        let running = s.is_running();
        let meta = [
            Some(s.config.backend.label().to_owned()),
            s.model.clone().or_else(|| (!s.config.model.is_empty()).then(|| s.config.model.clone())),
            (s.config.backend != BackendKind::Kagent).then(|| s.config.permission_mode.label().to_owned()),
            (s.cost_usd > 0.0).then(|| cost(s.cost_usd)),
            s.config.resume.as_ref().map(|id| format!("id {}", truncate(id, 8))),
            Some(match s.config.backend {
                BackendKind::Kagent => s.config.kagent_agent.clone(),
                _ => s.config.cwd.clone(),
            }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");

        let header = div()
            .px_5()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(theme::border())
            .child(dot(status_color(s.status)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(s.config.name.clone()))
                            .child(div().text_sm().text_color(status_color(s.status)).child(s.status.label())),
                    )
                    .child(div().text_xs().text_color(theme::text_muted()).truncate().child(meta)),
            )
            .when(running, |d| {
                let a = session.clone();
                let b = session.clone();
                d.child(button("interrupt", "Interrupt", Kind::Ghost).on_click(move |_, _, cx| {
                    a.update(cx, |s, cx| s.interrupt(cx))
                }))
                .child(button("stop", "Stop", Kind::Ghost).on_click(move |_, _, cx| b.update(cx, |s, cx| s.stop(cx))))
            })
            .when(!running, |d| {
                let a = session.clone();
                let label = if s.config.resume.is_some() { "Resume" } else { "Start" };
                d.child(button("start", label, Kind::Primary).on_click(move |_, _, cx| a.update(cx, |s, cx| s.start(cx))))
            })
            .child(
                button("remove", "Remove", Kind::Danger)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.remove_current(window, cx))),
            );

        let transcript = div()
            .id("transcript")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&s.scroll)
            .child(
                div()
                    .px_5()
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(entries)
                    .when(s.transcript.is_empty(), |d| {
                        d.child(div().text_color(theme::text_faint()).child("No messages yet. Say hello below."))
                    }),
            );

        let permission = s.pending.front().map(|req| {
            let allow = session.clone();
            let deny = session.clone();
            div()
                .mx_5()
                .mb_3()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(theme::yellow())
                .bg(theme::with_alpha(theme::yellow(), 0.08))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .text_sm()
                        .child(div().text_color(theme::yellow()).font_weight(FontWeight::SEMIBOLD).child("Permission needed"))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(req.tool_name.clone()))
                        .when(s.pending.len() > 1, |d| {
                            d.child(div().text_color(theme::text_muted()).child(format!("(+{} more)", s.pending.len() - 1)))
                        }),
                )
                .when_some(req.description.clone(), |d, desc| {
                    d.child(div().text_sm().text_color(theme::text_muted()).child(desc))
                })
                .child(
                    div()
                        .font_family(theme::mono())
                        .text_xs()
                        .p_2()
                        .rounded_md()
                        .bg(theme::tool_bg())
                        .child(truncate(
                            &serde_json::to_string_pretty(&req.input).unwrap_or_else(|_| req.summary.clone()),
                            1500,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("allow", "Allow", Kind::Primary).on_click(move |_, _, cx| {
                            allow.update(cx, |s, cx| s.answer_permission(true, cx))
                        }))
                        .child(button("deny", "Deny", Kind::Danger).on_click(move |_, _, cx| {
                            deny.update(cx, |s, cx| s.answer_permission(false, cx))
                        })),
                )
        });

        let composer = div()
            .px_5()
            .pb_4()
            .pt_2()
            .flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().child(Textarea::new(&self.prompt)))
            .child(button("send", "Send", Kind::Primary).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_prompt(window, cx))));

        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(transcript)
            .children(permission)
            .child(composer)
    }
}

/// Most of a tool result the card shows; Claude's own transcript has the rest.
const TOOL_RESULT_LIMIT: usize = 8_000;

/// `sid` and `ix` key each entry's element state (an open tool card stays open) per session.
/// Messages are selectable text views: one selection can run across the whole transcript.
fn render_entry(sid: u64, ix: usize, entry: &Entry, window: &mut Window, cx: &mut App) -> AnyElement {
    let id = SharedString::from(format!("entry-{sid}-{ix}"));
    let text_view = |key: &str, text: &str| {
        TextView::markdown(SharedString::from(format!("{id}-{key}")), text.to_owned()).selectable(true)
    };
    match entry {
        Entry::User(text) => div()
            .group(id.clone())
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap_1()
            .child(
                div()
                    .max_w(relative_w())
                    .min_w(px(0.))
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::user_bubble())
                    .child(text_view("text", text)),
            )
            .child(hover_copy(&id, text.clone().into()))
            .into_any_element(),
        Entry::Assistant(text) => div()
            .group(id.clone())
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_1()
            .text_color(theme::text())
            .child(text_view("text", text))
            .child(hover_copy(&id, text.clone().into()))
            .into_any_element(),
        Entry::Tool { name, summary, result, .. } => tool_card(&id, name, summary, result.as_ref(), window, cx),
        Entry::Notice(text) => div()
            .text_xs()
            .text_color(theme::text_faint())
            .child(text_view("text", text))
            .into_any_element(),
        Entry::Error(text) => div()
            .px_3()
            .py_2()
            .rounded_md()
            .text_sm()
            .text_color(theme::red())
            .bg(theme::with_alpha(theme::red(), 0.08))
            .child(text_view("text", &truncate(text, 2000)))
            .into_any_element(),
        Entry::TurnEnd { is_error, cost_usd, duration_ms } => {
            let mut parts = vec![if *is_error { "turn failed".to_owned() } else { "turn complete".to_owned() }];
            if let Some(ms) = duration_ms {
                parts.push(format!("{:.1}s", *ms as f64 / 1000.0));
            }
            if let Some(c) = cost_usd {
                parts.push(format!("{} total", cost(*c)));
            }
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(if *is_error { theme::red() } else { theme::text_faint() })
                .child(div().h(px(1.)).flex_1().bg(theme::border()))
                .child(parts.join(" · "))
                .child(div().h(px(1.)).flex_1().bg(theme::border()))
                .into_any_element()
        }
    }
}

/// A copy button that shows while the pointer is over its message (the `group` named `id`).
fn hover_copy(id: &SharedString, text: SharedString) -> impl IntoElement {
    div()
        .invisible()
        .group_hover(id.clone(), |s| s.visible())
        .child(Clipboard::new(SharedString::from(format!("{id}-copy"))).value(text))
}

/// A tool call: status, name and summary on one line; click to show its result.
fn tool_card(
    id: &SharedString,
    name: &str,
    summary: &str,
    result: Option<&(bool, String)>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let open = window.use_keyed_state(SharedString::from(format!("{id}-open")), cx, |_, _| false);
    let is_open = *open.read(cx);
    let (mark, color) = match result {
        None => ("…", theme::text_muted()),
        Some((false, _)) => ("✓", theme::green()),
        Some((true, _)) => ("✕", theme::red()),
    };
    let body = result.map(|(_, t)| t.trim()).filter(|t| !t.is_empty()).map(|t| truncate(t, TOOL_RESULT_LIMIT));
    let has_body = body.is_some();
    div()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::tool_bg())
        .text_sm()
        .child(
            div()
                .id(SharedString::from(format!("{id}-head")))
                .px_3()
                .py_1p5()
                .flex()
                .items_center()
                .gap_2()
                .when(has_body, |d| {
                    d.cursor_pointer().hover(|s| s.bg(theme::hover_bg())).on_click(move |_, _, cx| {
                        open.update(cx, |o, cx| {
                            *o = !*o;
                            cx.notify();
                        })
                    })
                })
                .child(div().w(px(14.)).text_color(color).child(mark))
                .child(div().font_weight(FontWeight::MEDIUM).child(name.to_owned()))
                .child(div().flex_1().min_w(px(0.)).truncate().text_color(theme::text_muted()).child(summary.to_owned()))
                .when(has_body, |d| d.child(div().text_xs().text_color(theme::text_faint()).child(if is_open { "▾" } else { "▸" }))),
        )
        .when_some(body.filter(|_| is_open), |d, body| {
            d.child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .font_family(theme::mono())
                    .text_xs()
                    .child(TextView::markdown(SharedString::from(format!("{id}-result")), format!("```\n{body}\n```")).selectable(true)),
            )
        })
        .into_any_element()
}

/// `secondary-n` as the platform shows it: ⌘N on macOS, Ctrl+N elsewhere.
fn key_label(keys: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let parts: Vec<String> = keys
        .split('-')
        .map(|k| match k {
            "secondary" if mac => "⌘".into(),
            "secondary" => "Ctrl".into(),
            "alt" if mac => "⌥".into(),
            "alt" => "Alt".into(),
            "shift" if mac => "⇧".into(),
            "shift" => "Shift".into(),
            "enter" => "Enter".into(),
            "down" => "↓".into(),
            "up" => "↑".into(),
            k => k.to_uppercase(),
        })
        .collect();
    parts.join(if mac { "" } else { "+" })
}

fn relative_w() -> gpui::DefiniteLength {
    gpui::relative(0.8)
}

impl Render for Fleet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main: AnyElement = match (self.composing, self.current().cloned()) {
            (false, Some(session)) => self.render_session(&session, window, cx).into_any_element(),
            _ => self.render_composer(cx).into_any_element(),
        };
        div()
            .key_context("Fleet")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_new))
            .on_action(cx.listener(Self::on_next))
            .on_action(cx.listener(Self::on_prev))
            .on_action(cx.listener(Self::on_interrupt))
            .on_action(cx.listener(Self::on_shortcuts))
            .relative()
            .size_full()
            .flex()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_sm()
            .child(self.render_sidebar(cx))
            .child(main)
            .when(self.shortcuts_open, |d| d.child(self.render_shortcuts(cx)))
    }
}
