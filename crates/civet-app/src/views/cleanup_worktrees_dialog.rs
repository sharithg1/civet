//! CleanupWorktreesDialog.tsx: "Clean up worktrees", the stale worktrees
//! of one project (branch merged, remote branch deleted, PR merged or
//! closed) with why each looks stale and what stands in the way. Opening
//! it fetches (`--prune`) and asks gh, so the answer is current.
//! Uncommitted changes, a working agent or a lock block a row (remove
//! those one at a time); unpushed commits that did not land are listed but
//! left unchecked. Removing closes the dialog and runs the removals one
//! after another in the background, through the store's `remove_worktree`.
//!
//! It opens on `Lifecycle::cleanup` (`Lifecycle::open_cleanup`, the
//! sidebar's "Clean up worktrees…").

use std::collections::BTreeSet;

use civet_proto::{RepoLifecycle, StaleReason};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, SharedString, Subscription, Task, Window, div, px,
};
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::Button;
use gpui_component::checkbox::Checkbox;
use gpui_component::spinner::Spinner;

use super::chrome::{IconName, icon};
use crate::app_state::AppState;
use crate::models::changes::git_models;
use crate::models::lifecycle::{
    CleanupCandidate, CleanupRequest, Lifecycle, clean_up_worktrees, cleanup_candidates,
    reason_text, review_repo,
};
use crate::models::store::wt_key;
use crate::theme::{ActivePalette as _, MONO_FONT, radius, text};

/// The dialog's review.
#[derive(Debug, Clone, PartialEq)]
pub enum Review {
    Loading,
    Failed(String),
    Ready(RepoLifecycle),
}

/// The Clean up dialog.
pub struct CleanupWorktreesDialog {
    lifecycle: Entity<Lifecycle>,
    /// The request the state below is for.
    req: Option<CleanupRequest>,
    review: Review,
    /// The user's picks (None: the preselection).
    picked: Option<BTreeSet<String>>,
    focus: FocusHandle,
    _fetch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for CleanupWorktreesDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanupWorktreesDialog")
            .field("req", &self.req)
            .field("picked", &self.picked)
            .finish_non_exhaustive()
    }
}

impl CleanupWorktreesDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let lifecycle = git_models(cx).lifecycle;
        let subs = vec![
            cx.observe_in(&lifecycle, window, |this, _, window, cx| {
                this.sync(window, cx)
            }),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            lifecycle,
            req: None,
            review: Review::Loading,
            picked: None,
            focus: cx.focus_handle(),
            _fetch: None,
            _subs: subs,
        };
        this.sync(window, cx);
        this
    }

    pub fn is_open(&self) -> bool {
        self.req.is_some()
    }

    pub fn review(&self) -> &Review {
        &self.review
    }

    /// Starts over for a new request (the React body is keyed by it).
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let req = self.lifecycle.read(cx).cleanup.clone();
        if req == self.req {
            return;
        }
        self.req = req.clone();
        self.review = Review::Loading;
        self.picked = None;
        self._fetch = None;
        if let Some(r) = req {
            window.focus(&self.focus, cx);
            let task = review_repo(&r.host_id, &r.repo, cx);
            self._fetch = Some(cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |d, cx| {
                    d.review = match result {
                        Ok(l) => Review::Ready(l),
                        Err(e) => Review::Failed(e),
                    };
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.lifecycle.update(cx, |l, cx| l.set_cleanup(None, cx));
    }

    /// The listed worktrees.
    pub fn candidates(&self, cx: &App) -> Vec<CleanupCandidate> {
        let (Some(req), Review::Ready(review)) = (&self.req, &self.review) else {
            return Vec::new();
        };
        let store = AppState::global(cx).store.read(cx);
        let list = store.worktrees.get(&wt_key(&req.host_id, &req.repo));
        let locked = |id: &str| {
            list.and_then(|l| l.iter().find(|w| w.id.0 == id))
                .is_some_and(|w| w.locked)
        };
        cleanup_candidates(review, store.panes.get(&req.host_id), locked)
    }

    /// The checked worktrees (preselected until the user picks).
    pub fn selected(&self, cx: &App) -> BTreeSet<String> {
        let candidates = self.candidates(cx);
        let picked = self.picked.clone().unwrap_or_else(|| {
            candidates
                .iter()
                .filter(|c| c.preselect)
                .map(|c| c.info.worktree.0.clone())
                .collect()
        });
        candidates
            .iter()
            .filter(|c| c.blocked.is_none() && picked.contains(&c.info.worktree.0))
            .map(|c| c.info.worktree.0.clone())
            .collect()
    }

    pub fn toggle(&mut self, worktree: &str, on: bool, cx: &mut Context<Self>) {
        let mut next = self.selected(cx);
        if on {
            next.insert(worktree.to_owned());
        } else {
            next.remove(worktree);
        }
        self.picked = Some(next);
        cx.notify();
    }

    /// "Remove N worktrees": closes, then removes them one by one and asks
    /// for the repo's lifecycle again.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.req.clone() else { return };
        let ids: Vec<String> = self.selected(cx).into_iter().collect();
        if ids.is_empty() {
            return;
        }
        self.close(cx);
        let task = clean_up_worktrees(&req.host_id, ids, cx);
        let lifecycle = self.lifecycle.clone();
        cx.spawn(async move |_, cx| {
            task.await;
            cx.update(|cx| {
                lifecycle
                    .update(cx, |l, cx| l.refresh(&req.host_id, &req.repo, cx))
                    .detach()
            });
        })
        .detach();
    }

    fn row(
        &self,
        c: &CleanupCandidate,
        base: Option<&str>,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let w = &c.info;
        let id = w.worktree.0.clone();
        let name = w.branch.clone().unwrap_or_else(|| id.clone());
        let blocked = c.blocked.is_some();
        let this = cx.entity().downgrade();
        let wid = id.clone();
        let check = kit::checkbox::sized(
            Checkbox::new(SharedString::from(format!("cleanup-{id}")))
                .checked(checked)
                .disabled(blocked)
                .on_click(move |on, _, cx| {
                    let on = *on;
                    let _ = this.update(cx, |d, cx| d.toggle(&wid, on, cx));
                }),
        );
        let mut ab = Vec::new();
        if w.ahead > 0 {
            ab.push(format!("↑{}", w.ahead));
        }
        if w.behind > 0 {
            ab.push(format!("↓{}", w.behind));
        }
        let chips = w.stale.iter().map(|r| {
            let merged = matches!(r, StaleReason::Merged | StaleReason::PullRequestMerged);
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .bg(p.hover_strong)
                .px(px(6.))
                .py(px(1.))
                .text_size(text::XXS)
                .line_height(text::XXS_LINE)
                .text_color(p.soft)
                .when(merged, |d| {
                    d.child(icon(IconName::GitMerge, 12., p.pr_merged))
                })
                .child(reason_text(*r, w, base))
        });
        let hover = p.hover;
        div()
            .id(SharedString::from(format!("cleanup-row-{id}")))
            .flex()
            .gap(px(10.))
            .rounded(radius::MD)
            .px(px(8.))
            .py(px(6.))
            .when(blocked, |d| d.opacity(0.7))
            .when(!blocked, |d| d.hover(move |s| s.bg(hover)))
            .debug_selector(move || format!("cleanup-row-{id}"))
            .child(div().mt(px(2.)).child(check))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .text_size(text::SM)
                                    .text_color(p.body)
                                    .child(name),
                            )
                            .when(!ab.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .font_family(MONO_FONT)
                                        .text_size(text::XXS)
                                        .text_color(p.quiet)
                                        .child(ab.join(" ")),
                                )
                            }),
                    )
                    .child(div().flex().flex_wrap().gap(px(4.)).children(chips))
                    .when(blocked || !c.warnings.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .text_size(text::XS)
                                .when_some(c.blocked.clone(), |d, b| {
                                    d.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .text_color(p.status_err_text)
                                            .child(icon(
                                                IconName::TriangleAlert,
                                                12.,
                                                p.status_err_text,
                                            ))
                                            .child(format!("{b}: remove it on its own")),
                                    )
                                })
                                .children(
                                    c.warnings
                                        .iter()
                                        .map(|t| div().text_color(p.quiet).child(t.clone())),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn surface(&self, req: &CleanupRequest, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let name = AppState::global(cx)
            .store
            .read(cx)
            .repo(&req.host_id, &req.repo)
            .map_or_else(|| req.repo.clone(), |r| r.repo.name.clone());
        let candidates = self.candidates(cx);
        let selected = self.selected(cx);
        let n = selected.len();
        let body: AnyElement = match &self.review {
            Review::Failed(e) => div()
                .text_size(text::SM)
                .text_color(p.status_err_text)
                .child(e.clone())
                .into_any_element(),
            Review::Loading => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(24.))
                .text_size(text::SM)
                .text_color(p.quiet)
                .child(Spinner::new().with_size(px(14.)).color(p.quiet))
                .child("Fetching and checking pull requests…")
                .into_any_element(),
            Review::Ready(_) if candidates.is_empty() => div()
                .py(px(24.))
                .flex()
                .justify_center()
                .text_size(text::SM)
                .text_color(p.quiet)
                .child("Nothing to clean up: no worktree looks finished with.")
                .into_any_element(),
            Review::Ready(review) => {
                let base = review.base.clone();
                let rows: Vec<AnyElement> = candidates
                    .iter()
                    .map(|c| {
                        let checked = selected.contains(&c.info.worktree.0);
                        self.row(c, base.as_deref(), checked, cx)
                    })
                    .collect();
                div()
                    .id("cleanup-list")
                    .mx(px(-4.))
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(rows)
                    .into_any_element()
            }
        };
        let mut notes = Vec::new();
        if let Review::Ready(r) = &self.review {
            if let Some(e) = &r.fetch_error {
                notes.push(format!("Could not fetch, so this may be out of date: {e}"));
            }
            if let Some(e) = &r.pull_requests_error {
                notes.push(format!(
                    "No pull requests (gh: {e}); merged and deleted branches still show."
                ));
            }
        }
        let this = cx.entity().downgrade();
        let cancel = Button::new("cleanup-cancel")
            .outline()
            // The TS `size="md"` dialog button: 30 px, SM text.
            .h(px(30.))
            .px(px(14.))
            .text_size(text::SM)
            .label(if candidates.is_empty() {
                "Close"
            } else {
                "Cancel"
            })
            .on_click(move |_, _, cx| {
                let _ = this.update(cx, |d, cx| d.close(cx));
            });
        let this = cx.entity().downgrade();
        let remove = (!candidates.is_empty()).then(|| {
            let label = format!("Remove {n} worktree{}", if n == 1 { "" } else { "s" });
            destructive_button("cleanup-remove", label, n == 0, cx).on_click(move |_, _, cx| {
                if n > 0 {
                    let _ = this.update(cx, |d, cx| d.run(cx));
                }
            })
        });
        div()
            .id("cleanup-dialog")
            .track_focus(&self.focus)
            .w(px(560.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(radius::XL)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .px(px(18.))
            .py(px(16.))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(text::BASE)
                    .line_height(text::BASE_LINE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.body)
                    .child(icon(IconName::Brush, 16., p.quiet))
                    .child(format!("Clean up {name}")),
            )
            .child(
                div()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.quiet)
                    .child(
                        "Worktrees whose branch was merged, whose remote branch was deleted, \
                         or whose pull request was merged or closed.",
                    ),
            )
            .child(body)
            .children(
                notes
                    .into_iter()
                    .map(|n| div().text_size(text::XS).text_color(p.quiet).child(n)),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(cancel)
                    .children(remove),
            )
            .into_any_element()
    }
}

/// The TS `variant="destructive" size="md"` button: solid red, white
/// text (gpui-component's `danger()` takes kit's soft danger tokens).
fn destructive_button(
    id: &'static str,
    label: String,
    disabled: bool,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let p = cx.palette();
    let (bg, hover) = (p.destructive, p.destructive.opacity(0.9));
    div()
        .id(id)
        .h(px(30.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(bg)
        .text_size(text::SM)
        .font_weight(FontWeight::MEDIUM)
        .text_color(gpui::white())
        .whitespace_nowrap()
        .when(disabled, |d| d.opacity(0.5))
        .when(!disabled, |d| {
            d.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .child(label)
}

/// `CIVET_DEV_CLEANUP=1` (feature `dev-hooks`): opens the dialog for the
/// active worktree's repo once there is one, for review shots (the
/// sidebar's "Clean up worktrees…" item comes with Phase 3).
#[cfg(feature = "dev-hooks")]
pub fn dev_open_on_start(cx: &mut gpui::App) {
    let store = AppState::global(cx).store.clone();
    let done = std::rc::Rc::new(std::cell::Cell::new(false));
    cx.observe(&store, move |store, cx| {
        if done.get() {
            return;
        }
        let target = {
            let s = store.read(cx);
            s.active.as_ref().and_then(|a| {
                s.worktree_info(&a.host_id, &a.worktree)
                    .map(|(r, _)| (a.host_id.clone(), r.repo.id.0.clone()))
            })
        };
        let Some((host, repo)) = target else { return };
        done.set(true);
        git_models(cx)
            .lifecycle
            .update(cx, |l, cx| l.open_cleanup(&host, &repo, cx));
    })
    .detach();
}

impl Focusable for CleanupWorktreesDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CleanupWorktreesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(req) = self.req.clone() else {
            return div().into_any_element();
        };
        let p = cx.palette().clone();
        let surface = self.surface(&req, cx);
        let this = cx.entity().downgrade();
        let scrim_close = this.clone();
        div()
            .id("cleanup-scrim")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .bg(p.scrim)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                let _ = scrim_close.update(cx, |d, cx| d.close(cx));
            })
            .on_key_down(move |e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    let _ = this.update(cx, |d, cx| d.close(cx));
                    cx.stop_propagation();
                }
            })
            .child(surface)
            .into_any_element()
    }
}
