//! The sidebar's menus as data: the host "…" menu, a project's (pin, show /
//! hide all sessions, hide, stop tracking) and a workspace's
//! right-click menu, a worktree row's and a thread card's right-click
//! menus. Built
//! from the store (pure, so tests check the items), turned into
//! `PopupMenu`s by [`build`], and run by [`run`].

use civet_client::events::HostState;
use civet_proto::{PaneId, PullRequestInfo, WorktreeInfo};
use gpui::prelude::*;
use gpui::{App, Context, Window, div, px};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use super::stubs::{self, UpdateMode, WorktreeLifecycle};
use crate::app_state::AppState;
use crate::logic::threads::{Snooze, ThreadKind};
use crate::logic::worktree_view::{ClearedLabel, now_ms};
use crate::models::floating::has_floating_workspaces;
use crate::models::layout::{AddProjectRequest, WorktreeRef};
use crate::models::store::{HostView, ws_key};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{IconName, icon};

/// What a menu item does.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    AddProject(String),
    NewWorkspace(String),
    ConnectHost,
    Reconnect(String),
    RestartDaemon(String),
    Disconnect(String),
    /// "Stop tracking project…" / "Remove workspace…" (`requestRemoveProject`).
    RemoveProject {
        host_id: String,
        repo: String,
    },
    EditRoots {
        host_id: String,
        repo: String,
    },
    /// "Pin project" / "Unpin project".
    SetPinned {
        host_id: String,
        repo: String,
        pinned: bool,
    },
    /// "Hide from sidebar" / "Show in sidebar".
    SetHidden {
        host_id: String,
        repo: String,
        hidden: bool,
    },
    /// "Show all sessions" / "Hide all sessions": the lists under every
    /// worktree of a project.
    ShowSessions {
        host_id: String,
        repo: String,
        show: bool,
    },
    SendPrompt(String),
    OpenPullRequest(PullRequestInfo),
    ClearLabel {
        host_id: String,
        worktree: String,
        label: ClearedLabel,
    },
    SetArchived {
        host_id: String,
        worktree: String,
        archived: bool,
    },
    UpdateFromMain {
        host_id: String,
        worktree: String,
        mode: UpdateMode,
    },
    Cleanup {
        host_id: String,
        repo: String,
    },
    RemoveWorktree {
        host_id: String,
        worktree: String,
    },
    /// Snoozes a thread (the time is taken on the click), or (None)
    /// wakes it.
    SnoozeThread {
        /// `logic::threads::thread_key`.
        key: String,
        snooze: Option<Snooze>,
    },
    /// "Mark as Ask" / "Mark as Task": a thread's kind (by
    /// `logic::threads::thread_key`; a Task is the default, not stored).
    SetThreadKind {
        key: String,
        kind: ThreadKind,
    },
    /// "Pin thread" / "Unpin thread" (by `logic::threads::thread_key`).
    PinThread {
        key: String,
        pinned: bool,
    },
    /// "Move up" / "Move down" among the pins: in front of `before`
    /// (None: to the end).
    MovePin {
        key: String,
        before: Option<String>,
    },
    /// "Archive thread" / "Restore thread".
    ArchiveThread {
        key: String,
        archived: bool,
    },
    /// "Rename…": the card's title turns into a field.
    RenameThread(String),
    /// "Resume a conversation…" in the thread's worktree.
    ResumeChat {
        host_id: String,
        worktree: String,
    },
    /// Closes a thread's pane (asking first while its agent works).
    DeleteThread {
        host_id: String,
        pane: PaneId,
    },
    CopyText(String),
    /// A disabled line that only informs ("Up to date with main").
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MenuItem {
    pub label: String,
    pub icon: Option<IconName>,
    pub disabled: bool,
    pub destructive: bool,
    pub action: MenuAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

fn item(label: impl Into<String>, icon: Option<IconName>, action: MenuAction) -> MenuEntry {
    MenuEntry::Item(MenuItem {
        label: label.into(),
        icon,
        disabled: false,
        destructive: false,
        action,
    })
}

fn disabled(mut e: MenuEntry, off: bool) -> MenuEntry {
    if let MenuEntry::Item(i) = &mut e {
        i.disabled = off;
    }
    e
}

fn destructive(mut e: MenuEntry) -> MenuEntry {
    if let MenuEntry::Item(i) = &mut e {
        i.destructive = true;
    }
    e
}

/// The labels of a menu's items (tests).
pub fn labels(entries: &[MenuEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| match e {
            MenuEntry::Item(i) if i.disabled => format!("({})", i.label),
            MenuEntry::Item(i) => i.label.clone(),
            MenuEntry::Separator => "---".into(),
        })
        .collect()
}

/// The host header's "…" menu.
pub fn host_menu(host: &HostView) -> Vec<MenuEntry> {
    let id = host.host_id.clone();
    let mut m = vec![item(
        "Add project…",
        None,
        MenuAction::AddProject(id.clone()),
    )];
    if has_floating_workspaces(Some(host)) {
        m.push(item(
            "New workspace…",
            None,
            MenuAction::NewWorkspace(id.clone()),
        ));
    }
    m.push(item("Connect another host…", None, MenuAction::ConnectHost));
    if matches!(host.state, HostState::Failed | HostState::Disconnected) {
        m.push(item("Reconnect", None, MenuAction::Reconnect(id.clone())));
    }
    if host.state == HostState::Connected
        || host.upgrade.is_some()
        || host.error_code.as_deref() == Some("daemonBusy")
    {
        let label = match &host.upgrade {
            Some(u) => format!("Restart daemon (v{})…", u.available_version),
            None => "Restart daemon…".into(),
        };
        m.push(item(label, None, MenuAction::RestartDaemon(id.clone())));
    }
    m.push(item("Disconnect", None, MenuAction::Disconnect(id)));
    m
}

/// What a project's menu depends on.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectMenuCtx {
    pub connected: bool,
    pub pinned: bool,
    pub hidden: bool,
    /// A folder project (one row, no worktrees to expand).
    pub folder: bool,
    /// Whether its worktrees list their tabs: Some(all / none), None:
    /// only the selected one (the `sidebarTabs` default).
    pub tabs: Option<bool>,
}

/// A project's (or folder project's) right-click menu (`ProjectMenu`).
pub fn project_menu(host_id: &str, repo: &str, c: &ProjectMenuCtx) -> Vec<MenuEntry> {
    let (h, r) = (host_id.to_owned(), repo.to_owned());
    let mut m = vec![item(
        if c.pinned {
            "Unpin project"
        } else {
            "Pin project"
        },
        Some(if c.pinned {
            IconName::PinOff
        } else {
            IconName::Pin
        }),
        MenuAction::SetPinned {
            host_id: h.clone(),
            repo: r.clone(),
            pinned: !c.pinned,
        },
    )];
    if !c.folder {
        m.push(MenuEntry::Separator);
        for (label, glyph, show) in [
            ("Show all sessions", IconName::ChevronsUpDown, true),
            ("Hide all sessions", IconName::ChevronsDownUp, false),
        ] {
            m.push(disabled(
                item(
                    label,
                    Some(glyph),
                    MenuAction::ShowSessions {
                        host_id: h.clone(),
                        repo: r.clone(),
                        show,
                    },
                ),
                c.tabs == Some(show),
            ));
        }
    }
    m.push(MenuEntry::Separator);
    m.push(item(
        if c.hidden {
            "Show in sidebar"
        } else {
            "Hide from sidebar"
        },
        Some(if c.hidden {
            IconName::Eye
        } else {
            IconName::EyeOff
        }),
        MenuAction::SetHidden {
            host_id: h.clone(),
            repo: r.clone(),
            hidden: !c.hidden,
        },
    ));
    m.push(disabled(
        item(
            "Stop tracking project…",
            Some(IconName::FolderMinus),
            MenuAction::RemoveProject {
                host_id: h,
                repo: r,
            },
        ),
        !c.connected,
    ));
    m
}

/// A floating workspace row's right-click menu.
pub fn workspace_menu(host_id: &str, repo: &str, connected: bool) -> Vec<MenuEntry> {
    vec![
        disabled(
            item(
                "Edit roots…",
                Some(IconName::SquarePen),
                MenuAction::EditRoots {
                    host_id: host_id.into(),
                    repo: repo.into(),
                },
            ),
            !connected,
        ),
        MenuEntry::Separator,
        destructive(disabled(
            item(
                "Remove workspace…",
                Some(IconName::Trash),
                MenuAction::RemoveProject {
                    host_id: host_id.into(),
                    repo: repo.into(),
                },
            ),
            !connected,
        )),
    ]
}

/// What a worktree row's menu depends on besides the worktree.
#[derive(Debug, Clone, Default)]
pub struct WorktreeMenuCtx {
    pub pr: Option<PullRequestInfo>,
    pub archived: bool,
    /// What "Clear label" hides; None: nothing to clear.
    pub label: Option<ClearedLabel>,
    pub life: Option<WorktreeLifecycle>,
    pub lifecycle_supported: bool,
    /// A git action runs there (Changes tab).
    pub busy: bool,
    pub default_branch: Option<String>,
}

/// `WorktreeMenu`: send prompt, its PR, clear label, archive, update from
/// the default branch, clean up, remove.
pub fn worktree_menu(host_id: &str, wt: &WorktreeInfo, c: &WorktreeMenuCtx) -> Vec<MenuEntry> {
    let (h, w) = (host_id.to_owned(), wt.id.0.clone());
    let mut m = vec![item(
        "Send prompt…",
        Some(IconName::Send),
        MenuAction::SendPrompt(ws_key(host_id, &wt.id.0)),
    )];
    if let Some(pr) = &c.pr {
        m.push(item(
            format!("Open PR #{} on GitHub", pr.number),
            Some(IconName::ExternalLink),
            MenuAction::OpenPullRequest(pr.clone()),
        ));
    }
    m.push(MenuEntry::Separator);
    m.push(disabled(
        item(
            "Clear label",
            Some(IconName::Eraser),
            MenuAction::ClearLabel {
                host_id: h.clone(),
                worktree: w.clone(),
                label: c.label.clone().unwrap_or_default(),
            },
        ),
        c.label.is_none(),
    ));
    m.push(disabled(
        item(
            if c.archived { "Unarchive" } else { "Archive" },
            Some(if c.archived {
                IconName::ArchiveRestore
            } else {
                IconName::Archive
            }),
            MenuAction::SetArchived {
                host_id: h.clone(),
                worktree: w.clone(),
                archived: !c.archived,
            },
        ),
        wt.is_main,
    ));
    if c.lifecycle_supported {
        let base = c
            .life
            .as_ref()
            .and_then(|l| l.base.clone())
            .or_else(|| c.default_branch.clone())
            .unwrap_or_else(|| "main".into());
        // Why not the main worktree: it is usually on the default branch
        // (Pull updates that), and a feature branch there is rare.
        let can_update = c.life.is_some()
            && wt.branch.is_some()
            && wt.branch != c.default_branch
            && !wt.is_main
            && !c.busy;
        let behind = c.life.as_ref().map_or(0, |l| l.behind);
        m.push(MenuEntry::Separator);
        if can_update && behind == 0 {
            m.push(disabled(
                item(
                    format!("Up to date with {base}"),
                    Some(IconName::GitBranchPlus),
                    MenuAction::Nothing,
                ),
                true,
            ));
        } else {
            m.push(disabled(
                item(
                    format!("Rebase onto {base}"),
                    Some(IconName::GitBranchPlus),
                    MenuAction::UpdateFromMain {
                        host_id: h.clone(),
                        worktree: w.clone(),
                        mode: UpdateMode::Rebase,
                    },
                ),
                !can_update,
            ));
            m.push(disabled(
                item(
                    format!("Merge {base}"),
                    Some(IconName::GitMerge),
                    MenuAction::UpdateFromMain {
                        host_id: h.clone(),
                        worktree: w.clone(),
                        mode: UpdateMode::Merge,
                    },
                ),
                !can_update,
            ));
        }
        m.push(item(
            "Clean up worktrees…",
            Some(IconName::Brush),
            MenuAction::Cleanup {
                host_id: h.clone(),
                repo: wt.repo.0.clone(),
            },
        ));
    }
    m.push(MenuEntry::Separator);
    m.push(destructive(disabled(
        item(
            "Remove worktree…",
            Some(IconName::Trash),
            MenuAction::RemoveWorktree {
                host_id: h,
                worktree: w,
            },
        ),
        wt.is_main,
    )));
    m
}

/// What a thread card's menu needs.
#[derive(Debug, Clone)]
pub struct ThreadMenuCtx {
    pub host_id: String,
    pub worktree: String,
    pub pane: PaneId,
    /// Its `logic::threads::thread_key`.
    pub snooze_key: String,
    pub snoozed: bool,
    pub archived: bool,
    /// Pinned: where Move up / Move down put it (None: it can't move that
    /// way); not pinned: None.
    pub pin: Option<PinMoves>,
    pub kind: ThreadKind,
    /// A chat: Ask or Task is what it was started as.
    pub chat: bool,
    /// Its host runs chats: past conversations can be resumed.
    pub resume: bool,
    pub pr: Option<PullRequestInfo>,
    /// Its own worktree's branch (None: the main checkout or a folder).
    pub branch: Option<String>,
}

/// Where a pinned thread's Move up / Move down put it: in front of that
/// pin (None: the end); None when it can't move that way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinMoves {
    pub up: Option<Option<String>>,
    pub down: Option<Option<String>>,
}

/// A thread card's right-click menu: rename, pin (and move it among the
/// pins), snooze (or wake), its kind (Ask / Task), archive (or restore),
/// its PR and branch, then delete the thread, or its whole worktree.
pub fn thread_menu(c: &ThreadMenuCtx) -> Vec<MenuEntry> {
    let (h, pane) = (c.host_id.clone(), c.pane);
    let key = c.snooze_key.clone();
    let mut m = vec![item(
        "Rename…",
        Some(IconName::Pencil),
        MenuAction::RenameThread(key.clone()),
    )];
    if c.archived {
        m.push(item(
            "Restore thread",
            Some(IconName::ArchiveRestore),
            MenuAction::ArchiveThread {
                key: key.clone(),
                archived: false,
            },
        ));
    } else {
        m.push(item(
            if c.pin.is_some() {
                "Unpin thread"
            } else {
                "Pin thread"
            },
            Some(if c.pin.is_some() {
                IconName::PinOff
            } else {
                IconName::Pin
            }),
            MenuAction::PinThread {
                key: key.clone(),
                pinned: c.pin.is_none(),
            },
        ));
        if let Some(moves) = &c.pin {
            for (label, icon, to) in [
                ("Move up", IconName::ArrowUp, &moves.up),
                ("Move down", IconName::ArrowDown, &moves.down),
            ] {
                m.push(disabled(
                    item(
                        label,
                        Some(icon),
                        MenuAction::MovePin {
                            key: key.clone(),
                            before: to.clone().flatten(),
                        },
                    ),
                    to.is_none(),
                ));
            }
        }
    }
    m.push(MenuEntry::Separator);
    if c.archived {
        // Out of the list already: no snoozing.
    } else if c.snoozed {
        m.push(item(
            "Unsnooze",
            Some(IconName::AlarmClockOff),
            MenuAction::SnoozeThread {
                key: c.snooze_key.clone(),
                snooze: None,
            },
        ));
    } else {
        for s in Snooze::ALL {
            m.push(item(
                s.label(),
                Some(IconName::AlarmClock),
                MenuAction::SnoozeThread {
                    key: c.snooze_key.clone(),
                    snooze: Some(s),
                },
            ));
        }
    }
    let (label, kind) = match c.kind {
        ThreadKind::Task => ("Mark as Ask", ThreadKind::Ask),
        ThreadKind::Ask => ("Mark as Task", ThreadKind::Task),
    };
    if !c.archived {
        m.push(MenuEntry::Separator);
    }
    if !c.chat {
        m.push(item(
            label,
            Some(match kind {
                ThreadKind::Ask => IconName::MessageCircleQuestionMark,
                ThreadKind::Task => IconName::SquarePen,
            }),
            MenuAction::SetThreadKind {
                key: c.snooze_key.clone(),
                kind,
            },
        ));
    }
    if !c.archived {
        m.push(item(
            "Archive thread",
            Some(IconName::Archive),
            MenuAction::ArchiveThread {
                key: key.clone(),
                archived: true,
            },
        ));
    }
    if c.resume {
        m.push(MenuEntry::Separator);
        m.push(item(
            "Resume a conversation…",
            Some(IconName::RotateCcwClock),
            MenuAction::ResumeChat {
                host_id: h.clone(),
                worktree: c.worktree.clone(),
            },
        ));
    }
    if c.pr.is_some() || c.branch.is_some() {
        m.push(MenuEntry::Separator);
    }
    if let Some(pr) = &c.pr {
        m.push(item(
            format!("Open PR #{} on GitHub", pr.number),
            Some(IconName::ExternalLink),
            MenuAction::OpenPullRequest(pr.clone()),
        ));
    }
    if let Some(b) = &c.branch {
        m.push(item(
            "Copy branch name",
            Some(IconName::Copy),
            MenuAction::CopyText(b.clone()),
        ));
    }
    m.push(MenuEntry::Separator);
    m.push(destructive(item(
        "Delete thread",
        Some(IconName::Trash),
        MenuAction::DeleteThread {
            host_id: h.clone(),
            pane,
        },
    )));
    if c.branch.is_some() {
        m.push(destructive(item(
            "Remove worktree…",
            Some(IconName::FolderMinus),
            MenuAction::RemoveWorktree {
                host_id: h,
                worktree: c.worktree.clone(),
            },
        )));
    }
    m
}

/// Runs a menu action.
pub fn run(action: &MenuAction, cx: &mut App) {
    let Some(state) = AppState::try_global(cx).cloned() else {
        return;
    };
    let (store, layout) = (state.store.clone(), state.layout.clone());
    match action.clone() {
        MenuAction::AddProject(h) => layout.update(cx, |l, cx| {
            l.set_add_project(Some(AddProjectRequest { host_id: Some(h) }), cx)
        }),
        MenuAction::ResumeChat { host_id, worktree } => layout.update(cx, |l, cx| {
            l.set_resume_chat(Some(WorktreeRef { host_id, worktree }), cx)
        }),
        MenuAction::NewWorkspace(h) => state.floating.update(cx, |f, cx| f.open(Some(h), None, cx)),
        MenuAction::ConnectHost => layout.update(cx, |l, cx| l.set_show_connect(true, cx)),
        MenuAction::Reconnect(h) => store.update(cx, |s, cx| s.reconnect_host(&h, cx).detach()),
        MenuAction::RestartDaemon(h) => store.update(cx, |s, cx| s.request_restart_daemon(&h, cx)),
        MenuAction::Disconnect(h) => store.update(cx, |s, cx| s.disconnect_host(&h, cx).detach()),
        MenuAction::RemoveProject { host_id, repo } => {
            store.update(cx, |s, cx| s.request_remove_project(&host_id, &repo, cx))
        }
        MenuAction::EditRoots { host_id, repo } => state
            .floating
            .update(cx, |f, cx| f.open(Some(host_id), Some(repo), cx)),
        MenuAction::SetPinned {
            host_id,
            repo,
            pinned,
        } => store.update(cx, |s, cx| s.set_repo_pinned(&host_id, &repo, pinned, cx)),
        MenuAction::SetHidden {
            host_id,
            repo,
            hidden,
        } => store.update(cx, |s, cx| s.set_repo_hidden(&host_id, &repo, hidden, cx)),
        MenuAction::ShowSessions {
            host_id,
            repo,
            show,
        } => store.update(cx, |s, cx| {
            s.set_repo_sessions_shown(&host_id, &repo, show, cx)
        }),
        MenuAction::SendPrompt(key) => stubs::open_send_prompt(vec![key], cx),
        MenuAction::OpenPullRequest(pr) => store.update(cx, |s, cx| s.open_pull_request(&pr, cx)),
        MenuAction::ClearLabel {
            host_id,
            worktree,
            label,
        } => store.update(cx, |s, cx| {
            s.set_worktree_label_cleared(&host_id, &worktree, Some(label), cx)
        }),
        MenuAction::SetArchived {
            host_id,
            worktree,
            archived,
        } => store.update(cx, |s, cx| {
            s.set_worktree_archived(&host_id, &worktree, archived, cx)
        }),
        MenuAction::UpdateFromMain {
            host_id,
            worktree,
            mode,
        } => stubs::update_from_main(&host_id, &worktree, mode, cx),
        MenuAction::Cleanup { host_id, repo } => stubs::open_cleanup(&host_id, &repo, cx),
        MenuAction::RemoveWorktree { host_id, worktree } => layout.update(cx, |l, cx| {
            l.set_remove_worktree(Some(WorktreeRef { host_id, worktree }), cx)
        }),
        MenuAction::SnoozeThread { key, snooze } => {
            let now = now_ms();
            let until = snooze.map(Snooze::until_ms);
            state.prefs.update(cx, |p, cx| {
                p.update(cx, |v| {
                    // Woken ones go, so the map stays small.
                    v.snoozed_threads.retain(|_, t| *t > now);
                    match until {
                        Some(t) => v.snoozed_threads.insert(key, t),
                        None => v.snoozed_threads.remove(&key),
                    };
                })
            });
        }
        MenuAction::SetThreadKind { key, kind } => state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| match kind {
                ThreadKind::Task => {
                    v.thread_kinds.remove(&key);
                }
                ThreadKind::Ask => {
                    v.thread_kinds.insert(key, kind);
                }
            })
        }),
        MenuAction::PinThread { key, pinned } => state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.pin_thread(&key, pinned))),
        MenuAction::MovePin { key, before } => state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.move_thread_pin(&key, before.as_deref()))
        }),
        MenuAction::ArchiveThread { key, archived } => {
            let now = now_ms();
            state.prefs.update(cx, |p, cx| {
                p.update(cx, |v| v.archive_thread(&key, archived, now))
            });
        }
        MenuAction::RenameThread(key) => {
            layout.update(cx, |l, cx| l.set_rename_thread(Some(key), cx))
        }
        MenuAction::DeleteThread { host_id, pane } => {
            store.update(cx, |s, cx| s.close_panes(&host_id, vec![pane], cx))
        }
        MenuAction::CopyText(text) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
        MenuAction::Nothing => {}
    }
}

/// The rows' pitch in the TS menus (shadcn items, no gap between them).
const ROW_PITCH: f32 = 26.;
/// gpui-component's `PopupMenu` puts `gap_y_0p5` (0.125 rem; the rem is
/// 13 px) between its items.
const MENU_ITEM_GAP: f32 = 13. * 0.125;

/// A row's opacity: `data-[disabled]:opacity-50`. The row paints its own
/// colours, so `PopupMenuItem::disabled` alone leaves it looking enabled.
pub(crate) fn disabled_opacity(disabled: bool) -> f32 {
    if disabled { 0.5 } else { 1. }
}

/// A menu row as the shadcn menus draw it: 26 px apart, a 16 px icon,
/// 13 px text; destructive rows in the error colour.
fn row(i: &MenuItem) -> PopupMenuItem {
    menu_row(i.label.clone(), i.icon, i.destructive, i.disabled)
}

/// [`row`] for menus built elsewhere (the title bar's "…" menu): shadcn's
/// `DropdownMenuItem` / `ContextMenuItem` share the look.
pub fn menu_row(
    label: impl Into<String>,
    glyph: Option<IconName>,
    bad: bool,
    disabled: bool,
) -> PopupMenuItem {
    let label: String = label.into();
    let opacity = disabled_opacity(disabled);
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        let color = if bad { p.destructive } else { p.body };
        div()
            .debug_selector({
                let s = format!("menu:{label}");
                move || s
            })
            .flex_1()
            .h(px(ROW_PITCH - MENU_ITEM_GAP))
            .opacity(opacity)
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(kit::theme::text::SM)
            .line_height(kit::theme::text::SM_LINE)
            .text_color(color)
            .children(glyph.map(|g| icon(g, 16., if bad { p.destructive } else { p.quiet })))
            .child(div().flex_1().whitespace_nowrap().child(label.clone()))
    })
}

/// The entries as a `PopupMenu` of `width` px.
pub fn build(
    entries: &[MenuEntry],
    width: f32,
    menu: PopupMenu,
    _window: &mut Window,
    _cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let mut menu = menu.min_w(px(width));
    for e in entries {
        menu = match e {
            MenuEntry::Separator => menu.separator(),
            MenuEntry::Item(i) => {
                let action = i.action.clone();
                menu.item(
                    row(i)
                        .disabled(i.disabled)
                        .on_click(move |_, _, cx| run(&action, cx)),
                )
            }
        };
    }
    menu
}
