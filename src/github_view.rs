//! GitHub, in the sidebar's account box: link each organization's GitHub App to your own GitHub
//! account, so coding agents can use git and open pull requests as you. The token stays in the
//! cluster's git-broker; Botabot only shows GitHub's one-time code.

use std::time::Duration;

use gpui::{ClickEvent, ClipboardItem, Context, SharedString, Task, div, prelude::*};

use super::{Fleet, Kind, button};
use crate::backend::github_link::{self, OrgLink, Poll, Started};
use crate::theme;

#[derive(Default)]
pub enum State {
    #[default]
    Unknown,
    Loading,
    Loaded(Vec<OrgLink>),
    Failed(String),
}

#[derive(Default)]
pub struct Links {
    state: State,
    /// A link in progress: the organization and GitHub's code.
    pending: Option<(String, Started)>,
    error: Option<String>,
    _task: Option<Task<()>>,
}

impl Fleet {
    fn broker_url(&self, cx: &gpui::App) -> String {
        self.form.kagent_url.read(cx).value().trim().to_owned()
    }

    pub(super) fn refresh_github(&mut self, cx: &mut Context<Self>) {
        let url = self.broker_url(cx);
        if !matches!(self.github.state, State::Loaded(_)) {
            self.github.state = State::Loading;
        }
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { github_link::status(&url) }).await;
            let _ = this.update(cx, |this, cx| {
                this.github.state = match result {
                    Ok(orgs) => State::Loaded(orgs),
                    Err(e) => State::Failed(format!("{e:#}")),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn link_github(&mut self, org: String, cx: &mut Context<Self>) {
        let url = self.broker_url(cx);
        self.github.error = None;
        self.github._task = Some(cx.spawn(async move |this, cx| {
            let (u, o) = (url.clone(), org.clone());
            let started = match cx.background_executor().spawn(async move { github_link::start(&u, &o) }).await {
                Ok(s) => s,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.github.error = Some(format!("{e:#}"));
                        cx.notify();
                    });
                    return;
                }
            };
            let (link_id, interval) = (started.link_id.clone(), started.interval_secs);
            let _ = this.update(cx, |this, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(started.user_code.clone()));
                cx.open_url(&started.verification_uri);
                this.github.pending = Some((org.clone(), started));
                cx.notify();
            });
            // GitHub says how often to ask; the broker answers "pending" until the person approves.
            loop {
                cx.background_executor().timer(Duration::from_secs(interval)).await;
                let (u, o, id) = (url.clone(), org.clone(), link_id.clone());
                let result = cx.background_executor().spawn(async move { github_link::poll(&u, &o, &id) }).await;
                let done = |this: &mut Fleet, error: Option<String>, cx: &mut Context<Fleet>| {
                    this.github.pending = None;
                    this.github.error = error;
                    this.refresh_github(cx);
                };
                let stop = this
                    .update(cx, |this, cx| match result {
                        Ok(Poll::Pending) => false,
                        Ok(Poll::Linked(_)) => {
                            done(this, None, cx);
                            true
                        }
                        Ok(Poll::Denied) => {
                            done(this, Some("GitHub access was declined.".into()), cx);
                            true
                        }
                        Ok(Poll::Expired) => {
                            done(this, Some("The code expired; try Link again.".into()), cx);
                            true
                        }
                        Err(e) => {
                            done(this, Some(format!("{e:#}")), cx);
                            true
                        }
                    })
                    .unwrap_or(true);
                if stop {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn unlink_github(&mut self, org: String, cx: &mut Context<Self>) {
        let url = self.broker_url(cx);
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { github_link::unlink(&url, &org) }).await;
            let _ = this.update(cx, |this, cx| {
                this.github.error = result.err().map(|e| format!("{e:#}"));
                this.refresh_github(cx);
            });
        })
        .detach();
    }

    pub(super) fn render_github(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = |t: String| div().text_xs().text_color(theme::text_faint()).child(t).into_any_element();
        let mut col = div().flex().flex_col().gap_1().pt_1().child(
            div().text_xs().text_color(theme::text_muted()).child("GitHub (agents act as you)"),
        );
        if let Some((org, s)) = &self.github.pending {
            let code = s.user_code.clone();
            let uri = s.verification_uri.clone();
            col = col.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(theme::panel_bg())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().child(format!("Linking {org}: enter this code at GitHub")))
                    .child(div().text_lg().font_family(theme::mono()).child(code.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(button("gh-copy", "Copy code", Kind::Ghost).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()))
                            }))
                            .child(button("gh-open", "Open GitHub", Kind::Ghost).on_click(move |_, _, cx| cx.open_url(&uri)))
                            .child(button("gh-cancel", "Cancel", Kind::Ghost).on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.github.pending = None;
                                    this.github._task = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            );
        }
        col = match &self.github.state {
            State::Unknown | State::Loading => col.child(muted("Checking…".into())),
            State::Failed(e) => col.child(muted(crate::session::truncate(e, 160))),
            State::Loaded(orgs) if orgs.is_empty() => col.child(muted("No GitHub organizations are set up here yet.".into())),
            State::Loaded(orgs) => col.children(orgs.iter().map(|o| {
                let org = o.org.clone();
                let row = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(div().flex_1().min_w_0().truncate().child(o.org.clone()));
                if o.linked {
                    row.child(div().text_color(theme::green()).child(format!("@{}", o.login.clone().unwrap_or_default())))
                        .child(
                            button(SharedString::from(format!("gh-unlink-{org}")), "Unlink", Kind::Ghost)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.unlink_github(org.clone(), cx))),
                        )
                } else {
                    row.child(
                        button(SharedString::from(format!("gh-link-{org}")), "Link", Kind::Primary)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.link_github(org.clone(), cx))),
                    )
                }
            })),
        };
        col.when_some(self.github.error.clone(), |d, e| d.child(div().text_xs().text_color(theme::red()).child(e)))
            .into_any_element()
    }
}
