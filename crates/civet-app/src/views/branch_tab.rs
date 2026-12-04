//! RightPanel.tsx's Branch tab: what the daemon knows about the worktree.
//! Its kind (Default / Locked / Worktree), branch → default branch, the
//! title (the task, "Default checkout" or the branch) with the short head
//! and Copy remote path, "Tracks …" / "In …" on the host, and the remote
//! path (click to copy).

use std::time::Duration;

use gpui::prelude::*;
use gpui::{App, ClipboardItem, Context, Entity, FontWeight, Subscription, Window, div, px};

use super::chrome::{IconName, icon, icon_button, tooltip};
use crate::app_state::AppState;
use crate::logic::worktree_view::{worktree_branch, worktree_task};
use crate::models::prefs::{Prefs, WorktreeLabel};
use crate::models::store::Store;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// What the tab shows (derived from the store; tests read it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchView {
    /// "Default", "Locked" or "Worktree".
    pub badge: &'static str,
    pub main: bool,
    pub branch: String,
    /// The default branch, shown after an arrow (not for the main checkout).
    pub default_branch: Option<String>,
    pub title: String,
    pub head: String,
    /// "Tracks main on devbox" / "In civet on devbox".
    pub line: String,
    /// The worktree's path on the host.
    pub path: String,
    /// `host:path`.
    pub remote: String,
}

/// The Branch tab's content for a worktree, if the store knows it.
pub fn branch_view(
    host: &str,
    worktree: &str,
    store: &Store,
    label: WorktreeLabel,
) -> Option<BranchView> {
    let (repo, info) = store.worktree_info(host, worktree)?;
    let host_label = store.host_label(host);
    let branch = worktree_branch(info);
    let panes = store.panes_of_worktree(host, worktree);
    let task = (!info.is_main)
        .then(|| worktree_task(info, panes))
        .flatten();
    let title = match task {
        Some(t) if label == WorktreeLabel::Task => t,
        _ if info.is_main => "Default checkout".into(),
        _ => branch.clone(),
    };
    let default = repo.repo.default_branch.clone();
    Some(BranchView {
        badge: if info.is_main {
            "Default"
        } else if info.locked {
            "Locked"
        } else {
            "Worktree"
        },
        main: info.is_main,
        default_branch: (!info.is_main).then(|| default.clone()).flatten(),
        head: info
            .head
            .as_deref()
            .map(|h| h.chars().take(7).collect())
            .unwrap_or_default(),
        line: if info.is_main {
            format!(
                "Tracks {} on {host_label}",
                default.as_deref().unwrap_or("the default branch")
            )
        } else {
            format!("In {} on {host_label}", repo.repo.name)
        },
        remote: format!("{host_label}:{}", info.path),
        path: info.path.clone(),
        branch,
        title,
    })
}

/// Copies the path, with a "Copied host:path" toast.
fn copy_path(path: &str, remote: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
    if let Some(s) = AppState::try_global(cx).cloned() {
        s.toaster
            .info(cx, format!("Copied {remote}"), Duration::from_millis(3200));
    }
}

/// The Branch tab of one worktree.
pub struct BranchTab {
    host: String,
    worktree: String,
    store: Entity<Store>,
    prefs: Entity<Prefs>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for BranchTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchTab")
            .field("worktree", &self.worktree)
            .finish_non_exhaustive()
    }
}

impl BranchTab {
    pub fn new(host: &str, worktree: &str, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
        ];
        Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            store: state.store,
            prefs: state.prefs,
            _subs: subs,
        }
    }

    pub fn view(&self, cx: &App) -> Option<BranchView> {
        let label = self.prefs.read(cx).get().worktree_label;
        branch_view(&self.host, &self.worktree, self.store.read(cx), label)
    }
}

impl Render for BranchTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(v) = self.view(cx) else {
            return div().flex_1().into_any_element();
        };
        let p = cx.palette().clone();
        let (path, remote) = (v.path.clone(), v.remote.clone());
        let copy =
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| copy_path(&path, &remote, cx);
        let copy2 = copy.clone();
        let (badge_bg, badge_fg) = if v.main {
            (p.muted, p.soft)
        } else {
            (p.status_run.opacity(0.15), p.link)
        };
        let hover = p.hover;
        div()
            .id("branch-tab")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .px(px(12.))
                    .pt(px(6.))
                    .pb(px(12.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .text_size(text::SM)
                            .child(
                                div()
                                    .flex_none()
                                    .rounded(px(5.))
                                    .px(px(6.))
                                    .py(px(1.))
                                    .bg(badge_bg)
                                    .text_color(badge_fg)
                                    .child(v.badge),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .text_size(text::XS)
                                    .text_color(p.soft)
                                    .child(v.branch.clone()),
                            )
                            .when_some(v.default_branch.clone(), |d, b| {
                                d.child(icon(IconName::ArrowRight, 12., p.dim)).child(
                                    div()
                                        .flex_none()
                                        .font_family(MONO_FONT)
                                        .text_size(text::XS)
                                        .text_color(p.quiet)
                                        .child(b),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(text::LG)
                                    .line_height(px(22.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.body)
                                    .child(v.title.clone())
                                    .child(
                                        div()
                                            .ml(px(4.))
                                            .font_family(MONO_FONT)
                                            .text_size(text::SM)
                                            .font_weight(FontWeight::NORMAL)
                                            .text_color(p.quiet)
                                            .child(v.head.clone()),
                                    )
                                    .flex()
                                    .flex_wrap()
                                    .items_baseline(),
                            )
                            .child(
                                icon_button(
                                    "copy-remote-path",
                                    IconName::Copy,
                                    14.,
                                    "Copy remote path",
                                    cx,
                                )
                                .mt(px(2.))
                                .on_click(copy),
                            ),
                    )
                    .child(
                        div()
                            .text_size(text::SM)
                            .text_color(p.quiet)
                            .child(v.line.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .pb(px(4.))
                    .child(
                        div()
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_b_1()
                            .border_color(p.border)
                            .px(px(12.))
                            .text_size(text::SM)
                            .text_color(p.quiet)
                            .child("Remote path"),
                    )
                    .child(
                        div().flex().flex_col().py(px(4.)).child(
                            div()
                                .id("remote-path")
                                .mx(px(6.))
                                .rounded(kit::theme::radius::MD)
                                .px(px(6.))
                                .py(px(6.))
                                .font_family(MONO_FONT)
                                .text_size(text::XS)
                                .line_height(text::XS_LINE)
                                .text_color(p.soft)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .tooltip(tooltip("Copy path"))
                                .on_click(copy2)
                                .child(v.remote.clone()),
                        ),
                    ),
            )
            .into_any_element()
    }
}
