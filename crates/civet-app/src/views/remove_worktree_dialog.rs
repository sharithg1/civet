//! RemoveWorktreeDialog.tsx: "Remove <worktree>?" lists what would be lost
//! before anything is deleted. The first attempt is a plain removal (git
//! refuses a dirty worktree); after a refusal (remembered in the store's
//! `remove_refused`) the button becomes "Remove anyway" (force). Live agent
//! sessions are counted here. Confirming closes the dialog at once and the
//! removal runs in the background (the row shows "Removing…"). A locked
//! worktree can only be removed with force, so it starts there. Enter and
//! Escape cancel (Radix's alert dialog focuses Cancel).

use civet_proto::AgentStatus;
use gpui::prelude::*;
use gpui::{App, Context, FocusHandle, Focusable, KeyDownEvent, Subscription, Window, div, px};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonVariants as _};

use super::dialogs::{scrim, surface, title};
use crate::actions::Dismiss;
use crate::app_state::AppState;
use crate::logic::worktree_view::{split_branch, worktree_branch};
use crate::models::layout::WorktreeRef;
use crate::models::store::{Store, ws_key};
use crate::theme::ActivePalette as _;
use crate::views::dialogs::md_button;

/// One consequence line; `bad` ones are marked "!".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveNote {
    pub bad: bool,
    pub text: String,
}

/// What the dialog says and does for a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovePlan {
    /// "Remove <name>?"
    pub title: String,
    pub notes: Vec<RemoveNote>,
    /// "Remove anyway" (refused before, busy agents or locked).
    pub anyway: bool,
    /// Passed to the removal: refused before or locked.
    pub force: bool,
}

/// The dialog's content for `wt` (None: the worktree is gone).
pub fn remove_plan(store: &Store, host_id: &str, worktree: &str) -> Option<RemovePlan> {
    let (_, info) = store.worktree_info(host_id, worktree)?;
    let live: Vec<_> = store
        .panes_of_worktree(host_id, worktree)
        .into_iter()
        .filter(|p| !p.exited)
        .collect();
    let busy = live
        .iter()
        .filter(|p| {
            p.agent.is_some() && matches!(p.status, AgentStatus::Running | AgentStatus::NeedsInput)
        })
        .count();
    let refused = store.remove_refused.get(&ws_key(host_id, worktree));
    let mut notes = vec![RemoveNote {
        bad: false,
        text: format!(
            "Deletes the folder {}{}.",
            info.path,
            info.branch
                .as_ref()
                .map_or(String::new(), |b| format!("; the branch {b} is kept"))
        ),
    }];
    if busy > 0 {
        notes.push(RemoveNote {
            bad: true,
            text: format!(
                "{busy} agent session{} still working and will be stopped.",
                if busy == 1 { " is" } else { "s are" }
            ),
        });
    } else if !live.is_empty() {
        notes.push(RemoveNote {
            bad: false,
            text: format!(
                "Closes {} open session{}.",
                live.len(),
                if live.len() == 1 { "" } else { "s" }
            ),
        });
    }
    notes.push(match refused {
        Some(r) => RemoveNote {
            bad: true,
            text: format!("Git refused: {r}"),
        },
        None if info.locked => RemoveNote {
            bad: true,
            text: "Locked with git worktree lock.".into(),
        },
        None => RemoveNote {
            bad: false,
            text: "Git refuses if there are uncommitted changes.".into(),
        },
    });
    Some(RemovePlan {
        title: format!("Remove {}?", split_branch(&worktree_branch(info)).1),
        notes,
        anyway: refused.is_some() || busy > 0 || info.locked,
        force: refused.is_some() || info.locked,
    })
}

/// The dialog.
pub struct RemoveWorktreeDialog {
    state: AppState,
    target: WorktreeRef,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for RemoveWorktreeDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoveWorktreeDialog")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl RemoveWorktreeDialog {
    pub fn new(target: &WorktreeRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let subs = vec![cx.observe(&state.store, |_, _, cx| cx.notify())];
        Self {
            state,
            target: target.clone(),
            focus,
            _subs: subs,
        }
    }

    pub fn plan(&self, cx: &App) -> Option<RemovePlan> {
        remove_plan(
            self.state.store.read(cx),
            &self.target.host_id,
            &self.target.worktree,
        )
    }

    fn close(&self, cx: &mut App) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_remove_worktree(None, cx));
    }

    /// Closes the dialog and starts the removal in the background.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan(cx) else { return };
        self.close(cx);
        let t = self.target.clone();
        self.state
            .store
            .update(cx, |s, cx| {
                s.remove_worktree(&t.host_id, &t.worktree, plan.force, false, cx)
            })
            .detach();
    }
}

impl Focusable for RemoveWorktreeDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RemoveWorktreeDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let Some(plan) = self.plan(cx) else {
            return div().into_any_element();
        };
        let removing = self
            .state
            .store
            .read(cx)
            .is_removing(&self.target.host_id, &self.target.worktree);
        let notes = plan.notes.iter().map(|n| {
            if n.bad {
                div()
                    .flex()
                    .gap(px(9.))
                    .text_size(kit::theme::text::SM)
                    .line_height(kit::theme::text::SM_LINE)
                    .text_color(p.status_err_text)
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .font_family(kit::theme::MONO_FONT)
                            .child("!"),
                    )
                    .child(div().min_w_0().child(n.text.clone()))
            } else {
                div()
                    .text_size(kit::theme::text::SM)
                    .line_height(kit::theme::text::SM_LINE)
                    .text_color(p.soft)
                    .child(n.text.clone())
            }
        });
        // An alert dialog: a press outside does not close it.
        scrim("remove-worktree-scrim", |_, _| {}, cx)
            .child(
                surface("remove-worktree-dialog", 420., cx)
                    .gap(px(10.))
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        match e.keystroke.key.as_str() {
                            // Radix's alert dialog focuses Cancel: Enter cancels.
                            "escape" | "enter" if !e.keystroke.modifiers.modified() => {
                                this.close(cx)
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .child(title(plan.title.clone(), cx))
                    .children(notes)
                    .child(
                        div()
                            .mt(px(6.))
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                Button::new("remove-worktree-cancel")
                                    .map(md_button)
                                    .outline()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                            )
                            .child(
                                Button::new("remove-worktree-confirm")
                                    .map(md_button)
                                    .danger()
                                    .label(if plan.anyway {
                                        "Remove anyway"
                                    } else {
                                        "Remove worktree"
                                    })
                                    .disabled(removing)
                                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }
}
