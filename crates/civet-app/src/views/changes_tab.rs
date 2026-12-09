//! ChangesTab.tsx: the right panel's Changes tab. The worktree's
//! uncommitted changes (`git status`, polled by [`ChangesCount`]) grouped
//! Conflicts / Staged / Changes / Untracked. Picking a file opens its diff
//! in a tab of the workspace (a preview tab; double click pins it);
//! ⌘ / ⇧-click selects several rows of a group.
//!
//! Git actions (`models::git_actions`): the commit box on top (⌘↵, Amend,
//! "Commit all" when nothing is staged), the branch bar with ahead / behind,
//! Pull / Push / Publish and the "More git actions" menu (fetch, undo last
//! commit, stash, "Discard all…"), "Update from main" while the branch is
//! behind the default branch, and stage / unstage per row, selection and
//! group (discard in a row's context or "…" menu, away from the safe
//! action). Everything greys out while an action runs, and on a civetd too
//! old for git actions.
//!
//! What the buttons and menus offer is decided by plain functions
//! ([`entry_buttons`], [`row_menu`], [`git_menu`], [`branch_sync`],
//! [`commit_state`]) the tests check without drawing.

use std::collections::BTreeSet;
use std::rc::Rc;

use civet_proto::{ConflictSide, GitAction, GitBranchInfo, GitFileChange, GitStatusInfo};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FontWeight, Modifiers,
    ScrollHandle, SharedString, Stateful, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::spinner::Spinner;
use gpui_component::{Disableable as _, Sizable as _};
use kit::checkbox::WithRem;

use super::chrome::{IconName, icon, tooltip};
use super::diff_view::{change_kind, counts};
use super::update_from_main::update_from_main_button;
use crate::app_state::AppState;
use crate::logic::change_selection::{ChangeSelection, SelectMod, select_change, selected_paths};
use crate::logic::diff::split_path;
use crate::models::changes::{
    CHANGES_BACKGROUND_POLL, CHANGES_POLL, ChangeSide, Changes, ChangesEntry, ChangesPoller,
    GitActionSupport, change_side, changed_file_count, diff_target, git_models, side_list,
    total_counts,
};
use crate::models::git_actions::{
    CommitOpts, Labels, accept_conflicts, change_paths, commit_changes, discard_all_paths,
    discard_changes, files, run_git_action, stage_changes,
};
use crate::models::layout::ConfirmRequest;
use crate::models::lifecycle::watch_repo;
use crate::models::prefs::RightTab;
use crate::models::store::{Store, Tab, ws_key};
use crate::theme::{ActivePalette as _, MONO_FONT, radius, text};

/// `GROUPS`: the list's groups, in order.
pub const GROUPS: [(ChangeSide, &str); 4] = [
    (ChangeSide::Conflicted, "Conflicts"),
    (ChangeSide::Staged, "Staged"),
    (ChangeSide::Unstaged, "Changes"),
    (ChangeSide::Untracked, "Untracked"),
];

/// The commit box's placeholder.
pub fn commit_placeholder(amend: bool) -> &'static str {
    if amend {
        "Message (empty keeps the last commit's)"
    } else {
        "Message (⌘↵ to commit)"
    }
}

// ── What the controls offer ─────────────────────────────────────────────

/// What a row / group button or row menu item does to its entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryAct {
    /// Stage; unstage in the Staged group; "Mark resolved" for conflicts.
    Stage,
    /// Discard (or delete, untracked).
    Discard,
    AcceptOurs,
    AcceptTheirs,
}

/// A row / group button, or a row menu item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryButton {
    pub label: String,
    pub icon: IconName,
    pub act: EntryAct,
    /// Shown in red (menu items).
    pub destructive: bool,
}

fn entry(label: String, icon: IconName, act: EntryAct) -> EntryButton {
    EntryButton {
        label,
        icon,
        act,
        destructive: false,
    }
}

/// `EntryActions`: the buttons of a row acting on `n` entries (one, or the
/// selection it is part of) or, with `all`, of a group header. A row
/// leaves out discard / delete (`no_discard`: they are in its menus).
pub fn entry_buttons(side: ChangeSide, n: usize, all: bool, no_discard: bool) -> Vec<EntryButton> {
    let label = |one: &str, many: &dyn Fn(String) -> String, every: &str| -> String {
        if all {
            every.to_owned()
        } else if n > 1 {
            many(files(n))
        } else {
            one.to_owned()
        }
    };
    match side {
        ChangeSide::Conflicted => vec![
            entry(
                label(
                    "Accept ours",
                    &|f| format!("Accept ours for {f}"),
                    "Accept ours for all",
                ),
                IconName::ArrowLeftToLine,
                EntryAct::AcceptOurs,
            ),
            entry(
                label(
                    "Accept theirs",
                    &|f| format!("Accept theirs for {f}"),
                    "Accept theirs for all",
                ),
                IconName::ArrowRightToLine,
                EntryAct::AcceptTheirs,
            ),
            entry(
                label(
                    "Mark resolved",
                    &|f| format!("Mark {f} resolved"),
                    "Mark all resolved",
                ),
                IconName::Check,
                EntryAct::Stage,
            ),
        ],
        ChangeSide::Staged => {
            let mut out = Vec::new();
            if !no_discard {
                out.push(entry(
                    label(
                        "Discard changes",
                        &|f| format!("Discard changes to {f}"),
                        "Discard all changes",
                    ),
                    IconName::Undo2,
                    EntryAct::Discard,
                ));
            }
            out.push(entry(
                label("Unstage", &|f| format!("Unstage {f}"), "Unstage all"),
                IconName::Minus,
                EntryAct::Stage,
            ));
            out
        }
        ChangeSide::Unstaged | ChangeSide::Untracked => {
            let mut out = Vec::new();
            if !no_discard {
                out.push(if side == ChangeSide::Untracked {
                    entry(
                        label("Delete", &|f| format!("Delete {f}"), "Delete all"),
                        IconName::Trash,
                        EntryAct::Discard,
                    )
                } else {
                    entry(
                        label(
                            "Discard changes",
                            &|f| format!("Discard changes to {f}"),
                            "Discard all changes",
                        ),
                        IconName::Undo2,
                        EntryAct::Discard,
                    )
                });
            }
            out.push(entry(
                label("Stage", &|f| format!("Stage {f}"), "Stage all"),
                IconName::Plus,
                EntryAct::Stage,
            ));
            out
        }
    }
}

/// `RowMenuItems`: a row's context / "…" menu (none for conflicts).
pub fn row_menu(side: ChangeSide, n: usize) -> Vec<EntryButton> {
    if side == ChangeSide::Conflicted {
        return Vec::new();
    }
    let what = if n > 1 {
        format!(" {n} files")
    } else {
        String::new()
    };
    let staged = side == ChangeSide::Staged;
    let untracked = side == ChangeSide::Untracked;
    vec![
        entry(
            format!("{}{what}", if staged { "Unstage" } else { "Stage" }),
            if staged {
                IconName::Minus
            } else {
                IconName::Plus
            },
            EntryAct::Stage,
        ),
        EntryButton {
            destructive: true,
            ..entry(
                if untracked {
                    format!("Delete{what}")
                } else if n > 1 {
                    format!("Discard{what}")
                } else {
                    "Discard changes".into()
                },
                if untracked {
                    IconName::Trash
                } else {
                    IconName::Undo2
                },
                EntryAct::Discard,
            )
        },
    ]
}

/// Runs a row / group action on `changes` of group `side`.
pub fn run_entry(
    host: &str,
    worktree: &str,
    side: ChangeSide,
    act: EntryAct,
    changes: Vec<GitFileChange>,
    cx: &mut App,
) {
    match act {
        EntryAct::Stage => stage_changes(host, worktree, side, &changes, cx).detach(),
        EntryAct::Discard => discard_changes(
            host,
            worktree,
            change_paths(side, &changes),
            side == ChangeSide::Staged,
            cx,
        )
        .detach(),
        EntryAct::AcceptOurs => {
            accept_conflicts(host, worktree, &changes, ConflictSide::Ours, cx).detach()
        }
        EntryAct::AcceptTheirs => {
            accept_conflicts(host, worktree, &changes, ConflictSide::Theirs, cx).detach()
        }
    }
}

/// An item of the "More git actions" menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitMenuAct {
    Fetch,
    Pull,
    Push,
    UndoCommit,
    StashAll,
    StashPop,
    DiscardAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitMenuItem {
    pub label: String,
    pub icon: IconName,
    pub disabled: bool,
    pub destructive: bool,
    pub act: GitMenuAct,
}

fn can_push(branch: &GitBranchInfo, can_act: bool) -> bool {
    can_act && branch.branch.is_some() && branch.has_remote
}

/// The "More git actions" menu; None is a separator.
pub fn git_menu(
    branch: &GitBranchInfo,
    status: Option<&GitStatusInfo>,
    can_act: bool,
) -> Vec<Option<GitMenuItem>> {
    let changes = status.map_or(0, |s| discard_all_paths(s).len());
    let item = |label: String, icon, disabled, act| {
        Some(GitMenuItem {
            label,
            icon,
            disabled,
            destructive: false,
            act,
        })
    };
    vec![
        item(
            "Fetch".into(),
            IconName::RefreshCw,
            !branch.has_remote,
            GitMenuAct::Fetch,
        ),
        item(
            "Pull".into(),
            IconName::ArrowDown,
            branch.upstream.is_none(),
            GitMenuAct::Pull,
        ),
        item(
            if branch.upstream.is_some() {
                "Push"
            } else {
                "Publish branch"
            }
            .into(),
            IconName::ArrowUp,
            !can_push(branch, can_act),
            GitMenuAct::Push,
        ),
        None,
        item(
            "Undo last commit".into(),
            IconName::Undo2,
            !branch.can_undo_commit || branch.head.is_none(),
            GitMenuAct::UndoCommit,
        ),
        item(
            "Stash all changes".into(),
            IconName::Archive,
            changes == 0,
            GitMenuAct::StashAll,
        ),
        item(
            if branch.stashes > 0 {
                format!("Pop latest stash ({})", branch.stashes)
            } else {
                "Pop latest stash".into()
            },
            IconName::ArchiveRestore,
            branch.stashes == 0,
            GitMenuAct::StashPop,
        ),
        None,
        Some(GitMenuItem {
            label: "Discard all changes…".into(),
            icon: IconName::Trash,
            disabled: changes == 0,
            destructive: true,
            act: GitMenuAct::DiscardAll,
        }),
    ]
}

fn branch_name(branch: &GitBranchInfo) -> &str {
    branch.branch.as_deref().unwrap_or("detached HEAD")
}

/// Push's (or, without an upstream, Publish's) labels.
pub fn push_labels(branch: &GitBranchInfo) -> Labels {
    let name = branch_name(branch);
    if branch.upstream.is_some() {
        Labels::new("Pushing…", "Push failed").done(format!("Pushed {name}"))
    } else {
        Labels::new("Publishing…", "Could not publish the branch").done(format!("Published {name}"))
    }
}

/// Pull's labels.
pub fn pull_labels(branch: &GitBranchInfo) -> Labels {
    Labels::new("Pulling…", "Pull failed").done(format!(
        "Pulled {}",
        branch.upstream.as_deref().unwrap_or("")
    ))
}

/// "Discard all changes?": every change but conflicts (files as listed:
/// a rename's source is not one more).
pub fn discard_all_request(host: &str, worktree: &str, status: &GitStatusInfo) -> ConfirmRequest {
    let paths = discard_all_paths(status);
    let n = status
        .staged
        .iter()
        .chain(&status.unstaged)
        .chain(&status.untracked)
        .map(|c| c.path.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    let (h, w) = (host.to_owned(), worktree.to_owned());
    ConfirmRequest {
        title: "Discard all changes?".into(),
        body: format!(
            "Every change in this worktree goes back to the last commit: {}, staged or not, \
             and untracked files are deleted. Undo is offered right after.",
            files(n)
        ),
        confirm_label: "Discard all".into(),
        on_confirm: Rc::new(move |_, cx| {
            discard_changes(&h, &w, paths.clone(), true, cx).detach();
        }),
        focus_cancel: true,
        safe: false,
    }
}

/// Runs a "More git actions" item.
pub fn run_git_menu(
    host: &str,
    worktree: &str,
    branch: &GitBranchInfo,
    status: Option<&GitStatusInfo>,
    act: GitMenuAct,
    cx: &mut App,
) {
    let run = |action, labels, cx: &mut App| {
        run_git_action(host, worktree, action, labels, cx).detach();
    };
    match act {
        GitMenuAct::Fetch => run(
            GitAction::Fetch,
            Labels::new("Fetching…", "Fetch failed"),
            cx,
        ),
        GitMenuAct::Pull => run(GitAction::Pull, pull_labels(branch), cx),
        GitMenuAct::Push => run(GitAction::Push, push_labels(branch), cx),
        GitMenuAct::UndoCommit => {
            if let Some(head) = branch.head.clone() {
                run(
                    GitAction::UndoCommit { head },
                    Labels::new("Undoing commit…", "Could not undo the last commit")
                        .done("Undid the last commit; its changes are staged"),
                    cx,
                );
            }
        }
        GitMenuAct::StashAll => run(
            GitAction::StashAll,
            Labels::new("Stashing…", "Could not stash").done("Stashed all changes"),
            cx,
        ),
        GitMenuAct::StashPop => run(
            GitAction::StashPop,
            Labels::new("Popping stash…", "Could not pop the stash")
                .done("Applied and dropped the latest stash"),
            cx,
        ),
        GitMenuAct::DiscardAll => {
            let Some(status) = status else { return };
            let req = discard_all_request(host, worktree, status);
            AppState::global(cx)
                .layout
                .clone()
                .update(cx, |l, cx| l.set_confirm(Some(req), cx));
        }
    }
}

/// The branch bar's sync controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchSync {
    /// An action runs: its label by a spinner.
    Busy(String),
    /// No upstream yet: "Publish".
    Publish { disabled: bool },
    /// Pull and Push icon buttons with their tooltips.
    PullPush {
        pull: String,
        pull_disabled: bool,
        push: String,
        push_disabled: bool,
    },
    /// No upstream and nowhere to publish.
    Nothing,
}

/// `BranchBar`'s Pull / Push / Publish (or the running action).
pub fn branch_sync(branch: &GitBranchInfo, busy: Option<&str>, can_act: bool) -> BranchSync {
    if let Some(b) = busy {
        return BranchSync::Busy(b.to_owned());
    }
    match &branch.upstream {
        None if branch.branch.is_some() && branch.has_remote => BranchSync::Publish {
            disabled: !can_push(branch, can_act),
        },
        Some(up) => BranchSync::PullPush {
            pull: if branch.behind > 0 {
                format!("Pull {} from {up}", branch.behind)
            } else {
                "Pull".into()
            },
            pull_disabled: !can_act,
            push: if branch.ahead > 0 {
                format!("Push {} to {up}", branch.ahead)
            } else {
                "Push".into()
            },
            push_disabled: !can_push(branch, can_act) || branch.ahead == 0,
        },
        None => BranchSync::Nothing,
    }
}

/// The commit button's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitState {
    pub label: &'static str,
    /// Nothing staged: stage everything first ("Commit all").
    pub all: bool,
    pub blocked: bool,
    pub tooltip: Option<String>,
}

/// `CommitBox`'s button.
pub fn commit_state(
    status: &GitStatusInfo,
    message: &str,
    amend: bool,
    disabled: bool,
) -> CommitState {
    let staged = status.staged.len();
    let others = status.unstaged.len() + status.untracked.len();
    let all = !amend && staged == 0 && others > 0;
    let empty = message.trim().is_empty();
    let blocked = disabled || (!amend && (empty || staged + others == 0));
    CommitState {
        label: if amend {
            "Amend"
        } else if all {
            "Commit all"
        } else {
            "Commit"
        },
        all,
        blocked,
        tooltip: all.then(|| {
            format!(
                "Nothing is staged: stage all {others} change{} and commit",
                if others == 1 { "" } else { "s" }
            )
        }),
    }
}

// ── Small controls ──────────────────────────────────────────────────────

type OnClick = Rc<dyn Fn(&mut Window, &mut App)>;

/// Runs a row action on the row's entries.
type EntryRun = Rc<dyn Fn(EntryAct, &mut App)>;

/// IconButton.tsx (`icon-xs`): a 24 px ghost icon button with a tooltip;
/// greyed and inert while disabled.
pub(crate) fn tool_button(
    id: impl Into<ElementId>,
    name: IconName,
    size: f32,
    label: impl Into<SharedString>,
    disabled: bool,
    cx: &App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    if disabled {
        let p = cx.palette();
        return div()
            .id(id)
            .flex_none()
            .size(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.5)
            .child(icon(name, size, p.quiet));
    }
    super::chrome::icon_button(id, name, size, label, cx).on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_click(window, cx);
    })
}

/// The `xs` button variants used here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonKind {
    Primary,
    Outline,
}

/// button.tsx at `size="xs"`: 24 px, a 12 px icon, text-xs.
pub(crate) fn xs_button(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    disabled: bool,
    cx: &App,
    on_click: OnClick,
) -> Stateful<Div> {
    let p = cx.palette();
    let (bg, fg, hover) = match kind {
        ButtonKind::Primary => (p.body, p.background, p.body.opacity(0.9)),
        ButtonKind::Outline => (gpui::transparent_black(), p.body, p.hover_strong),
    };
    div()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px(px(6.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(radius::MD)
        .bg(bg)
        .when(kind == ButtonKind::Outline, |d| {
            d.border_1().border_color(p.border)
        })
        .text_color(fg)
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(icon(name, 12., fg))
        .child(label.into())
        .when(disabled, |d| d.opacity(0.5))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(move |_, window, cx| on_click(window, cx))
        })
}

/// `Note`: a dashed box of faint text.
pub(crate) fn note(textual: impl Into<SharedString>, cx: &App) -> Div {
    let p = cx.palette();
    div()
        .rounded(px(5.))
        .border_1()
        .border_dashed()
        .border_color(p.border)
        .px(px(8.))
        .py(px(6.))
        .text_size(text::XS)
        .line_height(px(18.))
        .text_color(p.faint)
        .child(textual.into())
}

/// A menu row as the TS draws it: a 16 px icon, then the label (rows
/// about 26 px tall with the menu's padding); red for "Discard all changes…" / "Delete", dimmed
/// while disabled.
fn icon_item(label: String, name: IconName, destructive: bool, disabled: bool) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        let (fg, icon_fg) = if destructive {
            (p.destructive, p.destructive)
        } else {
            (p.body, p.quiet)
        };
        div()
            .flex_1()
            .h(px(24.))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(text::SM)
            .text_color(fg)
            .when(disabled, |d| d.opacity(0.5))
            .child(icon(name, 16., icon_fg))
            .child(div().flex_1().whitespace_nowrap().child(label.clone()))
    })
    .disabled(disabled)
}

/// Adds `items` to a menu, each running `run(act)`.
fn entry_menu(
    mut menu: PopupMenu,
    items: Vec<EntryButton>,
    disabled: bool,
    run: EntryRun,
) -> PopupMenu {
    for it in items {
        let run = run.clone();
        let act = it.act;
        let item = icon_item(it.label, it.icon, it.destructive, disabled);
        menu = menu.item(item.on_click(move |_, _, cx| run(act, cx)));
    }
    menu
}

// ── The tab ─────────────────────────────────────────────────────────────

/// The Changes tab of one worktree (the React component is keyed by the
/// worktree: make a new one when it changes; [`GitPanels`] does).
pub struct ChangesTab {
    host: String,
    worktree: String,
    store: Entity<Store>,
    changes: Entity<Changes>,
    sel: Option<ChangeSelection>,
    /// The row under the mouse: its buttons show (state, not a
    /// `group_hover` display switch, which GPUI can't lay out and paint
    /// consistently in one frame).
    hovered: Option<(ChangeSide, String)>,
    /// The row whose "…" menu was opened: its buttons stay meanwhile.
    menu_row: Option<(ChangeSide, String)>,
    amend: bool,
    message: Entity<TextareaState>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ChangesTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangesTab")
            .field("host", &self.host)
            .field("worktree", &self.worktree)
            .field("sel", &self.sel)
            .field("amend", &self.amend)
            .finish_non_exhaustive()
    }
}

impl ChangesTab {
    pub fn new(host: &str, worktree: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let git = git_models(cx);
        let draft = git.changes.read(cx).draft(host, worktree).to_owned();
        let message = cx.new(|cx| {
            let mut s = TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder(commit_placeholder(false));
            s.set_value(draft, window, cx);
            s
        });
        let subs = vec![
            cx.subscribe_in(
                &message,
                window,
                |this, input, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        let (h, w) = (this.host.clone(), this.worktree.clone());
                        this.changes
                            .update(cx, |c, cx| c.set_draft(&h, &w, text, cx));
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.commit(window, cx),
                    _ => {}
                },
            ),
            // The draft changes elsewhere too (a commit clears it).
            cx.observe_in(&git.changes, window, |this, changes, window, cx| {
                let draft = changes
                    .read(cx)
                    .draft(&this.host, &this.worktree)
                    .to_owned();
                if this.message.read(cx).value().as_ref() != draft {
                    this.message
                        .update(cx, |m, cx| m.set_value(draft, window, cx));
                }
                cx.notify();
            }),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&git.lifecycle, |_, _, cx| cx.notify()),
        ];
        Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            store: state.store,
            changes: git.changes,
            sel: None,
            hovered: None,
            menu_row: None,
            amend: false,
            message,
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn worktree(&self) -> &str {
        &self.worktree
    }

    pub fn selection(&self) -> Option<&ChangeSelection> {
        self.sel.as_ref()
    }

    pub fn amend(&self) -> bool {
        self.amend
    }

    /// The commit message's input.
    pub fn message_input(&self) -> &Entity<TextareaState> {
        &self.message
    }

    fn entry<'a>(&self, cx: &'a App) -> Option<&'a ChangesEntry> {
        self.changes.read(cx).entry(&self.host, &self.worktree)
    }

    fn connected(&self, cx: &App) -> bool {
        self.store.read(cx).is_connected(&self.host)
    }

    /// Whether the controls act: connected, a daemon with git actions,
    /// nothing running.
    pub fn can_act(&self, cx: &App) -> bool {
        let supported = self
            .entry(cx)
            .is_some_and(|e| e.actions == GitActionSupport::Supported);
        self.connected(cx)
            && supported
            && self
                .changes
                .read(cx)
                .busy(&self.host, &self.worktree)
                .is_none()
    }

    /// The commit button's state now.
    pub fn commit_state(&self, cx: &App) -> Option<CommitState> {
        let status = self.entry(cx)?.status.as_ref()?;
        let draft = self.changes.read(cx).draft(&self.host, &self.worktree);
        Some(commit_state(status, draft, self.amend, !self.can_act(cx)))
    }

    pub fn set_amend(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.amend = on;
        self.message.update(cx, |m, cx| {
            m.set_placeholder(commit_placeholder(on), window, cx)
        });
        cx.notify();
    }

    /// ⌘↵ / the commit button.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = self.commit_state(cx).filter(|s| !s.blocked) else {
            return;
        };
        let message = self
            .changes
            .read(cx)
            .draft(&self.host, &self.worktree)
            .to_owned();
        let task = commit_changes(
            &self.host,
            &self.worktree,
            CommitOpts {
                message,
                amend: self.amend,
                all: st.all,
            },
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if task.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let (h, w) = (this.host.clone(), this.worktree.clone());
                    this.changes
                        .update(cx, |c, cx| c.set_draft(&h, &w, String::new(), cx));
                    this.set_amend(false, window, cx);
                });
            }
        })
        .detach();
    }

    /// A row's click: ⌘ toggles it in the selection, ⇧ selects a range,
    /// a plain click opens its diff in a preview tab (a double click pins
    /// it).
    pub fn click_row(
        &mut self,
        side: ChangeSide,
        path: &str,
        mods: Modifiers,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = self.entry(cx).and_then(|e| e.status.clone()) else {
            return;
        };
        let list = side_list(&status, side);
        let order: Vec<String> = list.iter().map(|c| c.path.clone()).collect();
        let toggle = mods.platform || mods.control;
        let range = mods.shift;
        self.sel = select_change(
            self.sel.as_ref(),
            side,
            &order,
            path,
            SelectMod { toggle, range },
        );
        cx.notify();
        if toggle || range {
            return;
        }
        let Some(change) = list.iter().find(|c| c.path == path) else {
            return;
        };
        let target = diff_target(side, change);
        let (h, w, p) = (self.host.clone(), self.worktree.clone(), path.to_owned());
        let preview = click_count < 2;
        self.store
            .update(cx, |s, cx| s.open_diff_tab(&h, &w, &p, target, preview, cx));
    }

    /// What a row's buttons act on: the row, or the selection it is part of.
    pub fn targets(&self, side: ChangeSide, path: &str, cx: &App) -> Vec<GitFileChange> {
        let Some(status) = self.entry(cx).and_then(|e| e.status.as_ref()) else {
            return Vec::new();
        };
        let list = side_list(status, side);
        let order: Vec<String> = list.iter().map(|c| c.path.clone()).collect();
        let picked = selected_paths(self.sel.as_ref(), side, &order);
        if picked.len() > 1 && picked.iter().any(|p| p == path) {
            list.iter()
                .filter(|c| picked.contains(&c.path))
                .cloned()
                .collect()
        } else {
            list.iter().filter(|c| c.path == path).cloned().collect()
        }
    }

    /// The diff tab showing, as (side, path), to highlight its row.
    fn open_row(&self, cx: &App) -> Option<(ChangeSide, String)> {
        let s = self.store.read(cx);
        let ws = s.workspaces.get(&ws_key(&self.host, &self.worktree))?;
        match ws.active()? {
            Tab::File(f) => f
                .diff
                .as_ref()
                .map(|d| (change_side(d.side), f.path.clone())),
            Tab::Panes(_) | Tab::Browser(_) => None,
        }
    }

    // ── Rendering ───────────────────────────────────────────────────────

    fn commit_box(
        &self,
        status: &GitStatusInfo,
        branch: Option<&GitBranchInfo>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let draft = self.changes.read(cx).draft(&self.host, &self.worktree);
        let st = commit_state(status, draft, self.amend, disabled);
        let has_head = branch.is_some_and(|b| b.head.is_some());
        let this = cx.entity().downgrade();
        let amend = WithRem::new(
            px(14.),
            Checkbox::new("commit-amend")
                .checked(self.amend)
                .disabled(!has_head)
                .on_click(move |on, window, cx| {
                    let on = *on;
                    let _ = this.update(cx, |v, cx| v.set_amend(on, window, cx));
                }),
        );
        let this = cx.entity().downgrade();
        let button = xs_button(
            "commit-button",
            IconName::Check,
            st.label,
            ButtonKind::Primary,
            st.blocked,
            cx,
            Rc::new(move |window, cx| {
                let _ = this.update(cx, |v, cx| v.commit(window, cx));
            }),
        )
        .when_some(st.tooltip.clone(), |b, t| b.tooltip(tooltip(t)));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .border_b_1()
            .border_color(p.border)
            .px(px(12.))
            .pt(px(8.))
            .pb(px(10.))
            .child(
                Textarea::new(&self.message)
                    .appearance(true)
                    .bg(gpui::transparent_black())
                    .border_color(p.border)
                    .rounded(px(5.))
                    // `min-h-[52px]` (the input's own padding is `px-2
                    // py-1.5`'s; more here would add to it).
                    .min_h(px(52.))
                    .text_size(text::SM)
                    .text_color(p.soft),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(text::XS)
                            .text_color(p.quiet)
                            .when(!has_head, |d| d.opacity(0.5))
                            .child(amend)
                            .child("Amend"),
                    )
                    .child(div().flex_1())
                    .child(button),
            )
            .into_any_element()
    }

    fn branch_bar(
        &self,
        branch: &GitBranchInfo,
        status: Option<&GitStatusInfo>,
        busy: Option<&str>,
        can_act: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let name = branch_name(branch).to_owned();
        let (host, wt) = (self.host.clone(), self.worktree.clone());
        let mut bar = div()
            .id("branch-bar")
            .flex_none()
            .h(px(36.))
            .flex()
            .items_center()
            .gap(px(4.))
            .border_b_1()
            .border_color(p.border)
            .pr(px(6.))
            .pl(px(12.))
            .text_size(text::SM)
            .child(icon(IconName::GitBranch, 14., p.faint))
            .child(
                div()
                    .id("branch-name")
                    .min_w_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.soft)
                    .child(name.clone())
                    .tooltip(tooltip(name.clone())),
            );
        if let Some(up) = &branch.upstream
            && (branch.ahead > 0 || branch.behind > 0)
        {
            let mut t = Vec::new();
            if branch.ahead > 0 {
                t.push(format!("↑{}", branch.ahead));
            }
            if branch.behind > 0 {
                t.push(format!("↓{}", branch.behind));
            }
            bar = bar.child(
                div()
                    .id("branch-ahead-behind")
                    .flex_none()
                    .font_family(MONO_FONT)
                    .text_size(text::XXS)
                    .text_color(p.quiet)
                    .child(t.join(" "))
                    .tooltip(tooltip(format!(
                        "{} to push, {} to pull ({up})",
                        branch.ahead, branch.behind
                    ))),
            );
        }
        bar = bar.child(div().flex_1());
        if busy.is_none() {
            bar = bar.children(update_from_main_button(&host, &wt, !can_act, cx));
        }
        let b = branch.clone();
        let push = {
            let (h, w, b) = (host.clone(), wt.clone(), b.clone());
            move |_: &mut Window, cx: &mut App| {
                run_git_action(&h, &w, GitAction::Push, push_labels(&b), cx).detach()
            }
        };
        match branch_sync(branch, busy, can_act) {
            BranchSync::Busy(label) => {
                bar = bar.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(4.))
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .child(Spinner::new().with_size(px(12.)).color(p.quiet))
                        .child(label),
                );
            }
            BranchSync::Publish { disabled } => {
                bar = bar.child(xs_button(
                    "publish-branch",
                    IconName::CloudUpload,
                    "Publish",
                    ButtonKind::Outline,
                    disabled,
                    cx,
                    Rc::new(push),
                ));
            }
            BranchSync::PullPush {
                pull,
                pull_disabled,
                push: push_label,
                push_disabled,
            } => {
                let (h, w, b2) = (host.clone(), wt.clone(), b.clone());
                bar = bar
                    .child(tool_button(
                        "git-pull",
                        IconName::ArrowDown,
                        12.,
                        pull,
                        pull_disabled,
                        cx,
                        move |_, cx| {
                            run_git_action(&h, &w, GitAction::Pull, pull_labels(&b2), cx).detach()
                        },
                    ))
                    .child(tool_button(
                        "git-push",
                        IconName::ArrowUp,
                        12.,
                        push_label,
                        push_disabled,
                        cx,
                        push,
                    ));
            }
            BranchSync::Nothing => {}
        }
        let items = git_menu(branch, status, can_act);
        let status = status.cloned();
        let trigger = Button::new("more-git-actions")
            .ghost()
            .with_size(px(24.))
            .icon(icon(IconName::Ellipsis, 14., p.quiet))
            .disabled(!can_act)
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let mut menu = menu.min_w(px(224.));
                for it in &items {
                    let Some(it) = it else {
                        menu = menu.separator();
                        continue;
                    };
                    let (h, w, b, s, act) =
                        (host.clone(), wt.clone(), b.clone(), status.clone(), it.act);
                    let item = icon_item(it.label.clone(), it.icon, it.destructive, it.disabled);
                    menu =
                        menu.item(item.on_click(move |_, _, cx| {
                            run_git_menu(&h, &w, &b, s.as_ref(), act, cx)
                        }));
                }
                menu
            });
        bar.child(trigger).into_any_element()
    }

    fn list_header(
        &self,
        status: Option<&GitStatusInfo>,
        branch: Option<&GitBranchInfo>,
        busy: Option<&str>,
        can_act: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let count = changed_file_count(status);
        let (adds, dels) = total_counts(status);
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let changes = self.changes.clone();
        let connected = self.connected(cx);
        let label = if status.is_some() {
            format!("{count} changed file{}", if count == 1 { "" } else { "s" })
        } else {
            "Changes".into()
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .when_some(branch, |d, b| {
                d.child(self.branch_bar(b, status, busy, can_act, cx))
            })
            .child(
                div()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .text_size(text::SM)
                    .child(div().text_color(p.soft).child(label))
                    .when(count > 0, |d| d.child(counts(Some(adds), Some(dels), cx)))
                    .child(div().flex_1())
                    .child(tool_button(
                        "changes-refresh",
                        IconName::RefreshCw,
                        14.,
                        "Refresh",
                        !connected,
                        cx,
                        move |_, cx| {
                            changes.update(cx, |c, cx| {
                                c.refresh(&h, &w, std::time::Duration::ZERO, true, cx)
                                    .detach()
                            })
                        },
                    )),
            )
            .into_any_element()
    }

    fn group_header(
        &self,
        side: ChangeSide,
        title: &str,
        list: &[GitFileChange],
        disabled: bool,
        cx: &App,
    ) -> AnyElement {
        let p = cx.palette();
        let buttons = self.entry_actions(side, list.to_vec(), true, false, disabled, cx);
        div()
            .id(SharedString::from(format!("group-{side:?}")))
            .group("change-group")
            .debug_selector(move || format!("group-{side:?}"))
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(6.))
            .pr(px(10.))
            .pl(px(12.))
            .text_size(text::XS)
            .text_color(p.faint)
            .child(title.to_owned())
            .child(div().text_color(p.dim).child(format!("· {}", list.len())))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .invisible()
                    .group_hover("change-group", |s| s.visible())
                    .children(buttons),
            )
            .into_any_element()
    }

    fn entry_actions(
        &self,
        side: ChangeSide,
        changes: Vec<GitFileChange>,
        all: bool,
        no_discard: bool,
        disabled: bool,
        cx: &App,
    ) -> Vec<AnyElement> {
        let n = changes.len();
        let changes = Rc::new(changes);
        let scope = if all { "all" } else { "row" };
        entry_buttons(side, n, all, no_discard)
            .into_iter()
            .map(|b| {
                let (h, w, c, act) = (
                    self.host.clone(),
                    self.worktree.clone(),
                    changes.clone(),
                    b.act,
                );
                let id = SharedString::from(format!("{scope}-{side:?}-{act:?}"));
                tool_button(
                    id.clone(),
                    b.icon,
                    12.,
                    b.label,
                    disabled,
                    cx,
                    move |_, cx| run_entry(&h, &w, side, act, (*c).clone(), cx),
                )
                .debug_selector(move || id.to_string())
                .into_any_element()
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn file_row(
        &self,
        ix: usize,
        side: ChangeSide,
        change: &GitFileChange,
        active: bool,
        selected: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let (name, dir) = split_path(&change.path);
        let (letter, label, color) = change_kind(change.kind);
        let title = match &change.old_path {
            Some(old) => format!("{label}: {old} → {}", change.path),
            None => format!("{label}: {}", change.path),
        };
        let deleted = change.kind == civet_proto::GitChangeKind::Deleted;
        let path = change.path.clone();
        let targets = self.targets(side, &path, cx);
        let n = targets.len();
        let buttons = self.entry_actions(side, targets.clone(), false, true, disabled, cx);
        let run: EntryRun = {
            let (h, w, t) = (self.host.clone(), self.worktree.clone(), targets);
            Rc::new(move |act, cx| run_entry(&h, &w, side, act, t.clone(), cx))
        };
        let key = (side, path.clone());
        let show_actions =
            self.hovered.as_ref() == Some(&key) || self.menu_row.as_ref() == Some(&key);
        let more = (side != ChangeSide::Conflicted && show_actions).then(|| {
            let run = run.clone();
            let this = cx.entity().downgrade();
            let key = key.clone();
            Button::new(SharedString::from(format!("row-more-{side:?}-{ix}")))
                .ghost()
                .with_size(px(24.))
                .icon(icon(IconName::Ellipsis, 14., p.quiet))
                .tooltip("More actions")
                .disabled(disabled)
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, cx| {
                    let k = key.clone();
                    let _ = this.update(cx, |v, _| v.menu_row = Some(k));
                    entry_menu(
                        menu.min_w(px(224.)),
                        row_menu(side, n),
                        disabled,
                        run.clone(),
                    )
                })
        });
        let hover_key = key.clone();
        let (hover, card, strong) = (p.hover, p.card, p.hover_strong);
        let this = cx.entity().downgrade();
        let click_path = path.clone();
        let selector = format!("row-{side:?}-{}", change.path);
        let row = div()
            .id(SharedString::from(format!("row-{side:?}-{ix}")))
            .mx(px(6.))
            .h(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .rounded(radius::MD)
            .when(active, |d| d.bg(card))
            .when(!active && selected, |d| d.bg(strong))
            .when(!active && !selected, |d| d.hover(move |s| s.bg(hover)))
            .debug_selector(move || selector)
            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                let k = hover_key.clone();
                if *on {
                    if this.menu_row.as_ref().is_some_and(|m| *m != k) {
                        this.menu_row = None;
                    }
                    this.hovered = Some(k);
                } else if this.hovered.as_ref() == Some(&k) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .child(
                div()
                    .id(SharedString::from(format!("row-open-{side:?}-{ix}")))
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(6.))
                    .cursor_pointer()
                    .text_size(text::SM)
                    .tooltip(tooltip(title))
                    .on_click(move |e: &ClickEvent, _, cx| {
                        let (mods, count) = (e.modifiers(), e.click_count());
                        let _ = this
                            .update(cx, |v, cx| v.click_row(side, &click_path, mods, count, cx));
                    })
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .font_family(MONO_FONT)
                            .text_size(text::XS)
                            .text_color(color(&p))
                            .child(letter),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .when(deleted, |d| d.text_color(p.quiet).line_through())
                            .when(!deleted, |d| d.text_color(p.soft))
                            .child(name.to_owned()),
                    )
                    .child(
                        // rtl in the TS: a long directory loses its start,
                        // not the part next to the name.
                        div()
                            .min_w_0()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .text_size(text::XS)
                            .text_color(p.dim)
                            .child(dir.to_owned()),
                    )
                    .child(
                        div()
                            .pr(px(6.))
                            .child(counts(change.additions, change.deletions, cx)),
                    ),
            )
            .when(show_actions, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .pr(px(4.))
                        .children(buttons)
                        .children(more),
                )
            });
        if side == ChangeSide::Conflicted {
            return row.into_any_element();
        }
        row.context_menu(move |menu, _, _| {
            entry_menu(
                menu.min_w(px(224.)),
                row_menu(side, n),
                disabled,
                run.clone(),
            )
        })
        .into_any_element()
    }
}

impl Render for ChangesTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let entry = self.entry(cx).cloned();
        if entry
            .as_ref()
            .and_then(|e| e.error.as_ref())
            .is_some_and(|e| e.code == "unsupported")
        {
            return div()
                .flex_1()
                .px(px(12.))
                .py(px(8.))
                .child(note(
                    "The civetd on this host is too old to report git changes. Restart its \
                     daemon to upgrade.",
                    cx,
                ))
                .into_any_element();
        }
        let status = entry.as_ref().and_then(|e| e.status.clone());
        let branch = entry.as_ref().and_then(|e| e.branch.clone());
        let actions = entry
            .as_ref()
            .map_or(GitActionSupport::Unknown, |e| e.actions);
        let busy = self
            .changes
            .read(cx)
            .busy(&self.host, &self.worktree)
            .map(str::to_owned);
        let connected = self.connected(cx);
        let can_act = self.can_act(cx);
        let open = self.open_row(cx);

        let mut body = div()
            .id("changes-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .pb(px(12.));
        if let Some(e) = entry.as_ref().and_then(|e| e.error.as_ref()) {
            body = body.child(
                div()
                    .px(px(12.))
                    .pb(px(8.))
                    .text_size(text::XS)
                    .text_color(p.status_err_text)
                    .child(e.message.clone()),
            );
        }
        match &status {
            None => {
                if entry.as_ref().is_none_or(|e| e.error.is_none()) {
                    body = body.child(
                        div()
                            .px(px(12.))
                            .text_size(text::XS)
                            .text_color(p.faint)
                            .child(if connected {
                                "Reading git status…"
                            } else {
                                "Not connected."
                            }),
                    );
                }
            }
            Some(s) if changed_file_count(Some(s)) == 0 => {
                body = body.child(
                    div()
                        .px(px(12.))
                        .text_size(text::SM)
                        .text_color(p.quiet)
                        .child("No uncommitted changes."),
                );
            }
            Some(s) => {
                for (side, title) in GROUPS {
                    let list = side_list(s, side);
                    if list.is_empty() {
                        continue;
                    }
                    let order: Vec<String> = list.iter().map(|c| c.path.clone()).collect();
                    let picked = selected_paths(self.sel.as_ref(), side, &order);
                    let mut group = div()
                        .flex()
                        .flex_col()
                        .pb(px(4.))
                        .child(self.group_header(side, title, list, !can_act, cx));
                    for (ix, c) in list.iter().enumerate() {
                        let active = open
                            .as_ref()
                            .is_some_and(|(s2, p2)| *s2 == side && *p2 == c.path);
                        let selected = picked.len() > 1 && picked.contains(&c.path);
                        group =
                            group.child(self.file_row(ix, side, c, active, selected, !can_act, cx));
                    }
                    body = body.child(group);
                }
                if s.truncated {
                    body = body.child(div().px(px(12.)).py(px(8.)).child(note(
                        "Too many changed files; only the first ones are listed.",
                        cx,
                    )));
                }
            }
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when_some(
                status
                    .as_ref()
                    .filter(|_| actions == GitActionSupport::Supported),
                |d, s| d.child(self.commit_box(s, branch.as_ref(), !can_act, cx)),
            )
            .when(actions == GitActionSupport::Unsupported, |d| {
                d.child(div().px(px(12.)).pt(px(8.)).child(note(
                    "This host's civetd is too old for git actions (stage, commit, push…). \
                     Restart its daemon to upgrade.",
                    cx,
                )))
            })
            .child(self.list_header(
                status.as_ref(),
                branch.as_ref(),
                busy.as_deref(),
                can_act,
                cx,
            ))
            .child(body)
            .into_any_element()
    }
}

// ── The tab label's count ───────────────────────────────────────────────

/// `ChangesCount`: the Changes tab label's changed-file count. It polls the
/// worktree's status while it lives: every 2.5 s while the Changes tab
/// shows, every 15 s otherwise (render it whenever the right panel is
/// open, as the TS does).
pub struct ChangesCount {
    host: String,
    worktree: String,
    changes: Entity<Changes>,
    showing: bool,
    poller: Option<ChangesPoller>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ChangesCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangesCount")
            .field("worktree", &self.worktree)
            .field("showing", &self.showing)
            .finish_non_exhaustive()
    }
}

impl ChangesCount {
    pub fn new(host: &str, worktree: &str, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let changes = git_models(cx).changes;
        let showing = state.layout.read(cx).right_tab == RightTab::Changes;
        let subs = vec![
            cx.observe(&changes, |_, _, cx| cx.notify()),
            cx.observe(&state.layout, |this, layout, cx| {
                let showing = layout.read(cx).right_tab == RightTab::Changes;
                if showing != this.showing {
                    this.showing = showing;
                    this.poll(cx);
                }
            }),
        ];
        let mut this = Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            changes,
            showing,
            poller: None,
            _subs: subs,
        };
        this.poll(cx);
        this
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let interval = if self.showing {
            CHANGES_POLL
        } else {
            CHANGES_BACKGROUND_POLL
        };
        self.poller = None;
        self.poller = Some(ChangesPoller::new(&self.host, &self.worktree, interval, cx));
    }

    pub fn count(&self, cx: &App) -> usize {
        self.changes.read(cx).count(&self.host, &self.worktree)
    }
}

impl Render for ChangesCount {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.count(cx);
        let p = cx.palette();
        div().when(n > 0, |d| {
            d.flex_none()
                .font_family(MONO_FONT)
                .text_size(text::XS)
                .text_color(p.quiet)
                .child(n.to_string())
        })
    }
}

// ── The plug-in for the right panel ─────────────────────────────────────

/// The git views of the right panel: the Changes tab, its label's count
/// and the Branch tab of one worktree, each made again when asked for
/// another worktree (the React components are keyed by it). The right
/// panel (Phase 5a) holds one and asks for the part it draws:
///
/// ```ignore
/// // RightPanel::changes_count(host, wt, showing, cx)
/// Some(self.git.count_for(host, wt, cx).into_any_element())
/// // RightPanel::changes_body(host, wt, connected, window, cx)
/// self.git.changes_for(host, wt, window, cx).into_any_element()
/// // RightPanel::branch_body(host, wt, connected, window, cx)
/// self.git.branch_for(host, wt, cx).into_any_element()
/// ```
///
/// The count must render while the panel is open (it polls status, every
/// 2.5 s while the Changes tab shows, else 15 s). Not for folder
/// worktrees (no git). [`GitPanels::sync`] does all three for the active
/// worktree.
#[derive(Default)]
pub struct GitPanels {
    changes: Option<(WtKey, Entity<ChangesTab>)>,
    count: Option<(WtKey, Entity<ChangesCount>)>,
    branch: Option<(WtKey, Entity<super::branch_tab::BranchTab>)>,
}

/// A worktree: (host, worktree path).
type WtKey = (String, String);

fn wt_key_of(host: &str, worktree: &str) -> WtKey {
    (host.to_owned(), worktree.to_owned())
}

impl std::fmt::Debug for GitPanels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitPanels")
            .field("key", &self.count.as_ref().map(|(k, _)| k))
            .finish_non_exhaustive()
    }
}

impl GitPanels {
    /// Follows the active worktree (none, or a folder: no git views).
    pub fn sync(&mut self, window: &mut Window, cx: &mut App) {
        let key = {
            let s = AppState::global(cx).store.read(cx);
            s.active
                .as_ref()
                .filter(|a| !s.is_folder_worktree(&a.host_id, &a.worktree))
                .map(|a| (a.host_id.clone(), a.worktree.clone()))
        };
        let Some((h, w)) = key else {
            *self = Self::default();
            return;
        };
        self.count_for(&h, &w, cx);
        self.changes_for(&h, &w, window, cx);
        self.branch_for(&h, &w, cx);
    }

    /// The "Changes" label's count for the worktree (and a lifecycle watch
    /// of its repo).
    pub fn count_for(&mut self, host: &str, worktree: &str, cx: &mut App) -> Entity<ChangesCount> {
        let key = wt_key_of(host, worktree);
        if let Some((k, e)) = &self.count
            && *k == key
        {
            return e.clone();
        }
        let e = cx.new(|cx| ChangesCount::new(host, worktree, cx));
        self.count = Some((key, e.clone()));
        // "Update from main" needs the repo's lifecycle (the sidebar
        // watches shown repos too; watches are shared).
        let repo = AppState::global(cx)
            .store
            .read(cx)
            .worktree_info(host, worktree)
            .map(|(r, _)| r.repo.id.0.clone());
        if let Some(r) = repo {
            watch_repo(host, &r, cx);
        }
        e
    }

    /// The Changes tab of the worktree.
    pub fn changes_for(
        &mut self,
        host: &str,
        worktree: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ChangesTab> {
        let key = wt_key_of(host, worktree);
        if let Some((k, e)) = &self.changes
            && *k == key
        {
            return e.clone();
        }
        let e = cx.new(|cx| ChangesTab::new(host, worktree, window, cx));
        self.changes = Some((key, e.clone()));
        e
    }

    /// The Branch tab of the worktree.
    pub fn branch_for(
        &mut self,
        host: &str,
        worktree: &str,
        cx: &mut App,
    ) -> Entity<super::branch_tab::BranchTab> {
        let key = wt_key_of(host, worktree);
        if let Some((k, e)) = &self.branch
            && *k == key
        {
            return e.clone();
        }
        let e = cx.new(|cx| super::branch_tab::BranchTab::new(host, worktree, cx));
        self.branch = Some((key, e.clone()));
        e
    }

    pub fn changes_tab(&self) -> Option<&Entity<ChangesTab>> {
        self.changes.as_ref().map(|(_, e)| e)
    }

    pub fn count(&self) -> Option<&Entity<ChangesCount>> {
        self.count.as_ref().map(|(_, e)| e)
    }

    pub fn branch_tab(&self) -> Option<&Entity<super::branch_tab::BranchTab>> {
        self.branch.as_ref().map(|(_, e)| e)
    }

    /// The body for `tab`, if it is a git one.
    pub fn body(&self, tab: RightTab) -> Option<AnyElement> {
        match tab {
            RightTab::Changes => self.changes_tab().map(|v| v.clone().into_any_element()),
            RightTab::Branch => self.branch_tab().map(|v| v.clone().into_any_element()),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "changes_tab/tests.rs"]
mod tests;
