//! The experimental threads view (`threadsSidebar` pref): every agent
//! session across hosts and projects as a card, grouped by
//! `logic::threads`: Pinned (the user's order; drag a pin, or Move up /
//! down in its menu), Threads (newest meaningful interaction first, never
//! reordered by what an agent does), then a collapsed "Settled (N)".
//!
//! On top: New thread (⌥N: the new-thread composer in the work area,
//! `views::new_thread`, or an agent tab in a folder project), Search (⌘K),
//! then the project selector: a searchable picker (`project_picker`) of
//! every project, threads or not, recent ones first, that filters the
//! threads to one (or All projects) and remembers it across launches
//! (`thread_filter` pref), with Add project… at its foot. The sidebar
//! answers "what am I working on", not "what repositories do I have": no
//! standing list of projects. A thread the composer is preparing is listed
//! first, until it is ready. A card shows its
//! project (pin, age on the right, in the accent colour when it wants the
//! user), its title, and its branch with the PR number and a status glyph.
//! A click focuses the pane, as a notification does (`Store::reveal_pane`),
//! and doesn't count as an interaction; a click on the thread already in
//! focus does nothing. A right-click offers rename (the title turns into a
//! field), pin / unpin, snooze, Ask / Task, archive, its PR and branch,
//! and deleting the thread (its pane) or its worktree
//! (`menus::thread_menu`). Snoozed and archived threads leave the list;
//! the footer's Snoozed (N) and Archived (N) list them instead
//! ([`ThreadView`]). Archiving leaves the session running; restoring
//! brings the thread back on top.
//!
//! An Ask (`logic::threads::ThreadKind`) is a question, not work: ⇧⌘N
//! opens a one-line prompt on top of the list for the filtered project
//! (else the current pane's); ↩ starts the agent read-only in its main
//! checkout or workspace root (`Store::start_ask`), Esc closes it. An Ask's
//! card shows an "Ask" marker where a Task's shows its branch and PR (a
//! Task in the main checkout says so). "Mark as Ask" / "Mark as Task" in
//! a card's menu changes a thread's kind.

use civet_proto::PaneId;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Div, Entity, KeyDownEvent, SharedString, Stateful, Subscription,
    Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::popover::Popover;
use gpui_component::spinner::Spinner;

use super::project_picker::{PickerEvent, ProjectPicker};
use super::{DragAt, Ghost, Sidebar, drop_line_el, insertion_index, nav_item};
use crate::app_state::AppState;
use crate::logic::project_picker::{ChoiceKind, ProjectChoice};
use crate::logic::reorder::drop_line;
use crate::logic::threads::{self, Groups, ThreadFacts, ThreadKind, ThreadStatus, thread_key};
use crate::logic::worktree_view::{agent_name, agent_title, ago, now_ms, worktree_branch};
use crate::models::layout::{AddProjectRequest, NewWorktreeRequest};
use crate::models::prefs::{AgentKind, PrefValues, ThreadProject};
use crate::models::store::{Store, is_folder_repo, is_workspace_repo, ws_key, wt_key};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{DotKind, IconName, agent_logo, icon, project_tile, status_dot};
use crate::views::sidebar::menus::{self, PinMoves, ThreadMenuCtx};

/// What the threads view's list shows: the threads, or (from the footer)
/// the snoozed or the archived ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadView {
    #[default]
    List,
    Snoozed,
    Archived,
}

/// A pinned thread while dragged (by its `thread_key`): it drops among
/// the pins only.
#[derive(Debug, Clone)]
pub struct PinDrag(pub String);

/// A thread's title while it is being renamed.
pub struct Renaming {
    pub key: String,
    pub input: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for Renaming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renaming").field("key", &self.key).finish()
    }
}

/// What "New thread" does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewThread {
    /// The new-thread composer, for this project (or to pick one).
    Worktree(NewWorktreeRequest),
    /// A Claude tab in a folder project's or workspace's root.
    AgentTab { host_id: String, worktree: String },
}

impl NewThread {
    pub fn start(&self, cx: &mut App) {
        let Some(state) = AppState::try_global(cx).cloned() else {
            return;
        };
        match self {
            Self::Worktree(req) => {
                let req = req.clone();
                state
                    .layout
                    .update(cx, |l, cx| l.set_new_thread(Some(req), cx));
            }
            Self::AgentTab { host_id, worktree } => state.store.update(cx, |s, cx| {
                s.select_worktree(host_id, worktree, cx);
                s.new_agent_tab(host_id, worktree, AgentKind::Claude, cx)
                    .detach();
            }),
        }
    }
}

/// Hides the new-thread composer (its draft stays): the user went to a
/// thread or a project.
fn close_composer(cx: &mut App) {
    if let Some(state) = AppState::try_global(cx).cloned() {
        state.layout.update(cx, |l, cx| l.set_new_thread(None, cx));
    }
}

/// A new thread in one project: the composer for it, or (a
/// folder project or a workspace, which have no worktrees to add) a Claude
/// tab in its root. None while its host is not connected.
pub fn project_thread_target(store: &Store, host_id: &str, repo: &str) -> Option<NewThread> {
    if !store.is_connected(host_id) {
        return None;
    }
    let r = store.repo(host_id, repo);
    if is_folder_repo(r) || is_workspace_repo(r) {
        let root = store.worktrees.get(&wt_key(host_id, repo))?.first()?;
        return Some(NewThread::AgentTab {
            host_id: host_id.to_owned(),
            worktree: root.id.0.clone(),
        });
    }
    Some(NewThread::Worktree(NewWorktreeRequest {
        host_id: host_id.to_owned(),
        repo: Some(repo.to_owned()),
    }))
}

/// The checkout a project row opens: its main worktree (a folder project's
/// or workspace's root), else its first.
pub fn project_home(store: &Store, host_id: &str, repo: &str) -> Option<String> {
    let wts = store.worktrees.get(&wt_key(host_id, repo))?;
    wts.iter()
        .find(|w| w.is_main)
        .or_else(|| wts.first())
        .map(|w| w.id.0.clone())
}

/// Where a project's Ask runs: its main checkout (a folder project's or
/// workspace's root). None while its host is not connected.
pub fn ask_target(store: &Store, host_id: &str, repo: &str) -> Option<String> {
    store
        .is_connected(host_id)
        .then(|| project_home(store, host_id, repo))
        .flatten()
}

/// A Task thread working or waiting in `worktree`, by title: what a new
/// Task there would share the checkout with. Asks (read-only) don't count.
pub fn busy_task(
    store: &Store,
    prefs: &PrefValues,
    host_id: &str,
    worktree: &str,
) -> Option<String> {
    if !store.is_connected(host_id) {
        return None;
    }
    let mut panes = store.panes_of_worktree(host_id, worktree);
    panes.sort_by_key(|p| p.id);
    panes.into_iter().find_map(|p| {
        let thread =
            threads::is_thread(p.agent.as_deref(), p.prompt.as_deref(), p.status, p.exited);
        let busy = !p.exited
            && matches!(
                p.status,
                civet_proto::AgentStatus::Running | civet_proto::AgentStatus::NeedsInput
            );
        let kind = prefs.thread_kind(&thread_key(host_id, p.id, p.created_at_ms));
        (thread && busy && kind == ThreadKind::Task)
            .then(|| threads::thread_title(agent_title(p), p.prompt.clone(), &agent_name(p)))
    })
}

/// The Quick Ask prompt (⇧⌘N): a question about one project.
pub struct QuickAsk {
    pub host_id: String,
    pub repo: String,
    pub input: Entity<InputState>,
    /// The agent is being started.
    pub starting: bool,
    pub error: Option<String>,
    _sub: Subscription,
}

impl std::fmt::Debug for QuickAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickAsk")
            .field("host_id", &self.host_id)
            .field("repo", &self.repo)
            .field("starting", &self.starting)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// A project the list can be filtered to: (host, repo).
pub type ProjectFilter = Option<(String, String)>;

/// One thread card's data, read from the store and prefs.
#[derive(Debug, Clone)]
pub struct ThreadCard {
    pub host_id: String,
    pub worktree: String,
    pub pane: PaneId,
    pub project: String,
    /// The host's label, when more than one host is listed.
    pub host_label: Option<String>,
    pub title: String,
    pub branch: String,
    /// A linked worktree (not the project's main checkout).
    pub linked: bool,
    pub pr: Option<u64>,
    pub pull: Option<civet_proto::PullRequestInfo>,
    pub agent: Option<String>,
    pub kind: ThreadKind,
    /// It runs in a git project's main checkout (not a worktree of its
    /// own): its card says so.
    pub main_checkout: bool,
    /// Its `thread_key` (snoozes, kinds, pins, archive, name).
    pub snooze_key: String,
    /// Its pane has the focus now (a click on it does nothing).
    pub focused: bool,
    /// When it wakes, while snoozed.
    pub snoozed_until: Option<u64>,
    pub facts: ThreadFacts,
}

impl ThreadCard {
    /// `thread:<host>:<pane>`: its element id and debug selector.
    pub fn selector(&self) -> String {
        format!("thread:{}:{}", self.host_id, self.pane.0)
    }
}

impl Sidebar {
    /// Every thread (optionally of one project), grouped and sorted.
    pub fn thread_groups(&self, cx: &App) -> Groups<ThreadCard> {
        let store = self.state.store.read(cx);
        let prefs = self.state.prefs.read(cx).get();
        let focused = store.focused_pane();
        let hosts = self.host_ids(cx);
        let many_hosts = hosts.len() > 1;
        let now = now_ms();
        let filter = self.thread_filter(cx);
        let mut cards = Vec::new();
        for host_id in &hosts {
            let connected = store.is_connected(host_id);
            for repo in store.sorted_repos(host_id, cx) {
                let repo_id = &repo.repo.id.0;
                if filter
                    .as_ref()
                    .is_some_and(|(h, r)| h != host_id || r != repo_id)
                {
                    continue;
                }
                let k = wt_key(host_id, repo_id);
                let hidden = prefs.hidden_repos.contains_key(&k);
                for wt in store.worktrees.get(&k).into_iter().flatten() {
                    let key = ws_key(host_id, &wt.id.0);
                    let archived = prefs.archived_worktrees.contains_key(&key);
                    let unread = store.unread.get(&key).copied();
                    let pull = store.worktree_pull_request(host_id, wt).cloned();
                    // Its PR merged: the work is done, the thread settles.
                    let merged = pull
                        .as_ref()
                        .is_some_and(|p| p.state == civet_proto::PullRequestState::Merged);
                    let mut panes = store.panes_of_worktree(host_id, &wt.id.0);
                    panes.sort_by_key(|p| p.id);
                    for p in panes {
                        if !threads::is_thread(
                            p.agent.as_deref(),
                            p.prompt.as_deref(),
                            p.status,
                            p.exited,
                        ) {
                            continue;
                        }
                        let snooze_key = thread_key(host_id, p.id, p.created_at_ms);
                        let kind = prefs.thread_kind(&snooze_key);
                        let status =
                            ThreadStatus::of(p.status, p.exited, p.exit_code, unread, connected)
                                .of_kind(kind);
                        // The thread's own interactions, never its
                        // worktree's (a selection stamps that).
                        let last = prefs
                            .thread_activity
                            .get(&snooze_key)
                            .copied()
                            .unwrap_or(0)
                            .max(p.created_at_ms);
                        let is_focused = focused
                            .as_ref()
                            .is_some_and(|(h, id)| h == host_id && *id == p.id);
                        let snoozed_until = prefs
                            .snoozed_threads
                            .get(&snooze_key)
                            .copied()
                            .filter(|t| *t > now);
                        cards.push(ThreadCard {
                            host_id: host_id.clone(),
                            worktree: wt.id.0.clone(),
                            pane: p.id,
                            project: repo.repo.name.clone(),
                            host_label: many_hosts.then(|| store.host_label(host_id)),
                            title: prefs
                                .thread_titles
                                .get(&snooze_key)
                                .cloned()
                                .unwrap_or_else(|| {
                                    threads::thread_title(
                                        agent_title(p),
                                        p.prompt.clone(),
                                        &agent_name(p),
                                    )
                                }),
                            branch: worktree_branch(wt),
                            linked: !wt.is_main
                                && !is_folder_repo(Some(repo))
                                && !is_workspace_repo(Some(repo)),
                            pr: pull.as_ref().map(|p| p.number),
                            pull: pull.clone(),
                            agent: p.agent.clone(),
                            kind,
                            main_checkout: wt.is_main && !is_folder_repo(Some(repo)),
                            focused: is_focused,
                            snoozed_until,
                            facts: ThreadFacts {
                                status,
                                last,
                                pin: prefs.pinned_threads.iter().position(|k| *k == snooze_key),
                                shelved: hidden || archived,
                                merged,
                                selected: is_focused,
                                snoozed: snoozed_until.is_some(),
                                archived: prefs.archived_threads.get(&snooze_key).copied(),
                                ask: kind == ThreadKind::Ask,
                                quiet_since: store.pane_quiet_since(host_id, p),
                            },
                            snooze_key,
                        });
                    }
                }
            }
        }
        self.select_current_thread(&mut cards, store.active.as_ref());
        threads::group(cards, |c| c.facts, now)
    }

    /// The selected card stays on the thread the user is in while another
    /// tab of its worktree (a terminal, a file) has the focus: the last
    /// thread focused there (remembered as panes take the focus), else its
    /// newest thread.
    fn select_current_thread(
        &self,
        cards: &mut [ThreadCard],
        active: Option<&crate::models::layout::WorktreeRef>,
    ) {
        if let Some(c) = cards.iter().find(|c| c.facts.selected) {
            self.last_thread
                .borrow_mut()
                .insert(ws_key(&c.host_id, &c.worktree), c.pane);
            return;
        }
        let Some(a) = active else {
            return;
        };
        let in_active = |c: &ThreadCard| c.host_id == a.host_id && c.worktree == a.worktree;
        let remembered = self
            .last_thread
            .borrow()
            .get(&ws_key(&a.host_id, &a.worktree))
            .copied();
        let pick = cards
            .iter()
            .position(|c| in_active(c) && Some(c.pane) == remembered)
            .or_else(|| {
                cards
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| in_active(c))
                    .max_by_key(|(_, c)| c.facts.last)
                    .map(|(i, _)| i)
            });
        if let Some(i) = pick {
            cards[i].facts.selected = true;
        }
    }

    /// Every project the picker offers, in sidebar order, with its newest
    /// thread's activity (for "Recent").
    pub fn project_choices(&self, cx: &App) -> Vec<ProjectChoice> {
        let store = self.state.store.read(cx);
        let prefs = self.state.prefs.read(cx).get();
        let mut out = Vec::new();
        for host_id in self.host_ids(cx) {
            let host = store.host_label(&host_id);
            for repo in store.sorted_repos(&host_id, cx) {
                let repo_id = &repo.repo.id.0;
                let mut last = 0;
                for wt in store
                    .worktrees
                    .get(&wt_key(&host_id, repo_id))
                    .into_iter()
                    .flatten()
                {
                    let stamp = prefs
                        .worktree_activity
                        .get(&ws_key(&host_id, &wt.id.0))
                        .copied()
                        .unwrap_or(0);
                    for p in store.panes_of_worktree(&host_id, &wt.id.0) {
                        if threads::is_thread(
                            p.agent.as_deref(),
                            p.prompt.as_deref(),
                            p.status,
                            p.exited,
                        ) {
                            last = last.max(p.created_at_ms.max(stamp));
                        }
                    }
                }
                out.push(ProjectChoice {
                    host_id: host_id.clone(),
                    repo: repo_id.clone(),
                    name: repo.repo.name.clone(),
                    host: host.clone(),
                    kind: if is_workspace_repo(Some(repo)) {
                        ChoiceKind::Workspace
                    } else if is_folder_repo(Some(repo)) {
                        ChoiceKind::Folder
                    } else {
                        ChoiceKind::Git
                    },
                    last,
                });
            }
        }
        out
    }

    /// The project the threads are filtered to: the saved one while its
    /// host lists it (until then, and once it's gone, all projects; the
    /// pref stays, so it comes back when the host does).
    pub fn thread_filter(&self, cx: &App) -> ProjectFilter {
        let f = self.state.prefs.read(cx).get().thread_filter.clone()?;
        self.state
            .store
            .read(cx)
            .repo(&f.host_id, &f.repo)
            .is_some()
            .then_some((f.host_id, f.repo))
    }

    pub fn set_thread_filter(&mut self, filter: ProjectFilter, cx: &mut Context<Self>) {
        let saved = filter.map(|(host_id, repo)| ThreadProject { host_id, repo });
        self.state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.thread_filter = saved));
        cx.notify();
    }

    /// The selector's label: the filtered project (with its host when more
    /// than one host is listed), else "All projects".
    fn filter_label(&self, cx: &App) -> String {
        let Some((h, r)) = self.thread_filter(cx) else {
            return "All projects".into();
        };
        let store = self.state.store.read(cx);
        let name = store
            .repo(&h, &r)
            .map_or_else(|| r.clone(), |r| r.repo.name.clone());
        if self.host_ids(cx).len() > 1 {
            format!("{name} · {}", store.host_label(&h))
        } else {
            name
        }
    }

    /// The open project picker.
    pub fn picker(&self) -> Option<&gpui::Entity<ProjectPicker>> {
        self.picker.as_ref().map(|(p, _)| p)
    }

    /// Opens the project picker (the selector's popover).
    pub fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let choices = self.project_choices(cx);
        let current = self.thread_filter(cx);
        let recent = self.state.prefs.read(cx).get().recent_count as usize;
        let picker = cx.new(|cx| ProjectPicker::new(choices, current, recent, window, cx));
        let sub = cx.subscribe(&picker, |this, _, e: &PickerEvent, cx| {
            match e {
                PickerEvent::Pick(f) => this.set_thread_filter(f.clone(), cx),
                PickerEvent::AddProject => {
                    let host_id = this.add_project_host(cx);
                    this.state.layout.update(cx, |l, cx| {
                        l.set_add_project(Some(AddProjectRequest { host_id }), cx)
                    });
                }
                PickerEvent::Dismiss => {}
            }
            this.close_picker(cx);
        });
        self.picker = Some((picker, sub));
        cx.notify();
    }

    pub fn close_picker(&mut self, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            cx.notify();
        }
    }

    pub fn toggle_settled(&mut self, cx: &mut Context<Self>) {
        self.settled_open = !self.settled_open;
        cx.notify();
    }

    pub fn settled_open(&self) -> bool {
        self.settled_open
    }

    /// What the list shows (the footer's Snoozed / Archived).
    pub fn thread_view(&self) -> ThreadView {
        self.thread_view
    }

    /// Shows the snoozed or archived threads, or (the same again, or
    /// `List`) the threads.
    pub fn set_thread_view(&mut self, view: ThreadView, cx: &mut Context<Self>) {
        self.thread_view = if self.thread_view == view {
            ThreadView::List
        } else {
            view
        };
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// The thread being renamed, if any.
    pub fn renaming(&self) -> Option<&Renaming> {
        self.renaming.as_ref()
    }

    /// "Rename…": the card's title turns into a field holding its name;
    /// ↩ or leaving it saves, Esc cancels.
    pub fn start_rename(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let g = self.thread_groups(cx);
        let Some(card) = [&g.pinned, &g.threads, &g.settled, &g.snoozed, &g.archived]
            .into_iter()
            .flatten()
            .find(|c| c.snooze_key == key)
        else {
            return;
        };
        let title = card.title.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let subs =
            vec![
                cx.subscribe_in(&input, window, |this, _, e: &InputEvent, _, cx| match e {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(cx),
                    _ => {}
                }),
            ];
        input.update(cx, |i, cx| i.focus(window, cx));
        self.renaming = Some(Renaming {
            key,
            input,
            _subs: subs,
        });
        cx.notify();
    }

    /// Saves the name being edited (an empty one gives the thread back its
    /// own).
    pub fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.renaming.take() else {
            return;
        };
        let title = r.input.read(cx).value().to_string();
        self.state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.rename_thread(&r.key, &title))
        });
        cx.notify();
    }

    pub fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            cx.notify();
        }
    }

    /// A pin dragged over the `i`th of the `n` pins shown.
    fn pin_drag_move(
        &mut self,
        i: usize,
        n: usize,
        e: &gpui::DragMoveEvent<PinDrag>,
        cx: &mut Context<Self>,
    ) {
        let Some(to) = insertion_index(e.event.position.y, e.bounds, i, n) else {
            return;
        };
        let at = DragAt {
            id: e.drag(cx).0.clone(),
            to,
        };
        if self.pin_drag.as_ref() != Some(&at) {
            self.pin_drag = Some(at);
            cx.notify();
        }
    }

    /// Drops a dragged pin where its line shows, among the `shown` pins:
    /// in front of the one there, or after the last one shown.
    fn drop_pin(&mut self, d: &PinDrag, shown: &[String], cx: &mut Context<Self>) {
        let Some(at) = self.pin_drag.take().filter(|a| a.id == d.0) else {
            return;
        };
        let order = self.state.prefs.read(cx).get().pinned_threads.clone();
        let before = match shown.get(at.to) {
            Some(k) => Some(k.clone()),
            None => shown
                .last()
                .and_then(|last| order.iter().position(|k| k == last))
                .and_then(|i| order.get(i + 1).cloned()),
        };
        self.state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.move_thread_pin(&d.0, before.as_deref()))
        });
        cx.notify();
    }

    /// Redraws when the next snoozed thread wakes, so it comes back on its
    /// own (called on each render of the threads view).
    pub(super) fn schedule_snooze_wake(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let next = self
            .state
            .prefs
            .read(cx)
            .get()
            .snoozed_threads
            .values()
            .copied()
            .filter(|t| *t > now)
            .min();
        if self.snooze_wake.as_ref().map(|w| w.0) == next {
            return;
        }
        self.snooze_wake = next.map(|at| {
            let wait = std::time::Duration::from_millis(at - now);
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |s, cx| {
                    s.snooze_wake = None;
                    cx.notify();
                });
            });
            (at, task)
        });
    }

    /// The host "Add project" offers first: the filtered project's, else
    /// the selected worktree's.
    fn add_project_host(&self, cx: &App) -> Option<String> {
        self.thread_filter(cx).map(|(h, _)| h).or_else(|| {
            self.state
                .store
                .read(cx)
                .active
                .as_ref()
                .map(|a| a.host_id.clone())
        })
    }

    /// Where a new thread starts (the button and ⌥N while this view is
    /// on): the filtered project, else the selected worktree's, else the
    /// first connected host (pick a project there). A folder project or a
    /// workspace has no worktrees to add: the thread is an agent tab in its
    /// root, never another project.
    pub fn new_thread_target(&self, cx: &App) -> Option<NewThread> {
        let store = self.state.store.read(cx);
        let in_project = |host_id: &str, repo: &str| project_thread_target(store, host_id, repo);
        if let Some((h, r)) = &self.thread_filter(cx) {
            return in_project(h, r);
        }
        if let Some(a) = &store.active
            && store.is_connected(&a.host_id)
        {
            return match store.worktree(&a.host_id, &a.worktree) {
                Some(w) => in_project(&a.host_id, &w.repo.0),
                None => Some(NewThread::Worktree(NewWorktreeRequest {
                    host_id: a.host_id.clone(),
                    repo: None,
                })),
            };
        }
        // The project the last thread started in, else a connected host
        // (the composer picks its first project).
        if let Some(last) = &self.state.prefs.read(cx).get().last_thread_project
            && store.is_connected(&last.host_id)
            && store.repo(&last.host_id, &last.repo).is_some()
        {
            return in_project(&last.host_id, &last.repo);
        }
        self.host_ids(cx)
            .into_iter()
            .find(|h| store.is_connected(h))
            .map(|host_id| {
                NewThread::Worktree(NewWorktreeRequest {
                    host_id,
                    repo: None,
                })
            })
    }

    // ── Quick Ask ───────────────────────────────────────────────────────

    /// The project ⇧⌘N asks about: the filtered one, else the current
    /// pane's, else the last thread's, else the first connected host's
    /// first project.
    pub fn quick_ask_project(&self, cx: &App) -> Option<(String, String)> {
        let store = self.state.store.read(cx);
        if let Some(f) = self.thread_filter(cx) {
            return Some(f);
        }
        if let Some(a) = &store.active
            && let Some(w) = store.worktree(&a.host_id, &a.worktree)
        {
            return Some((a.host_id.clone(), w.repo.0.clone()));
        }
        if let Some(ThreadProject { host_id, repo }) =
            &self.state.prefs.read(cx).get().last_thread_project
            && store.repo(host_id, repo).is_some()
        {
            return Some((host_id.clone(), repo.clone()));
        }
        self.host_ids(cx)
            .into_iter()
            .filter(|h| store.is_connected(h))
            .find_map(|h| {
                let r = store.sorted_repos(&h, cx).first()?.repo.id.0.clone();
                Some((h, r))
            })
    }

    /// ⇧⌘N: opens (or refocuses) the Quick Ask prompt on
    /// [`Self::quick_ask_project`]. False when there is none.
    pub fn open_quick_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((host_id, repo)) = self.quick_ask_project(cx) else {
            return false;
        };
        let name = self
            .state
            .store
            .read(cx)
            .repo(&host_id, &repo)
            .map_or_else(|| repo.clone(), |r| r.repo.name.clone());
        let placeholder = format!("Ask about {name}…");
        // Its card is on the list, not in the Snoozed / Archived views.
        self.thread_view = ThreadView::List;
        match &mut self.quick_ask {
            Some(q) => {
                q.host_id = host_id;
                q.repo = repo;
                q.error = None;
                q.input
                    .update(cx, |i, cx| i.set_placeholder(placeholder, window, cx));
            }
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                let sub = cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = e {
                        this.submit_quick_ask(window, cx);
                    }
                });
                self.quick_ask = Some(QuickAsk {
                    host_id,
                    repo,
                    input,
                    starting: false,
                    error: None,
                    _sub: sub,
                });
            }
        }
        if let Some(q) = &self.quick_ask {
            q.input.update(cx, |i, cx| i.focus(window, cx));
        }
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
        true
    }

    pub fn close_quick_ask(&mut self, cx: &mut Context<Self>) {
        if self.quick_ask.take().is_some() {
            cx.notify();
        }
    }

    pub fn quick_ask(&self) -> Option<&QuickAsk> {
        self.quick_ask.as_ref()
    }

    /// ↩: starts the Ask; the prompt closes once its agent runs (an error
    /// stays in it, with the question).
    pub fn submit_quick_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = &mut self.quick_ask else {
            return;
        };
        let text = q.input.read(cx).value().trim().to_owned();
        if text.is_empty() || q.starting {
            return;
        }
        let store = self.state.store.clone();
        let Some(worktree) = ask_target(store.read(cx), &q.host_id, &q.repo) else {
            q.error = Some(format!(
                "{} is not connected",
                store.read(cx).host_label(&q.host_id)
            ));
            cx.notify();
            return;
        };
        q.starting = true;
        q.error = None;
        let host_id = q.host_id.clone();
        let task = store.update(cx, |s, cx| {
            s.start_ask(&host_id, &worktree, AgentKind::Claude, &text, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| match r {
                Ok(_) => {
                    this.quick_ask = None;
                    close_composer(cx);
                    cx.notify();
                }
                Err(e) => {
                    if let Some(q) = &mut this.quick_ask {
                        q.starting = false;
                        q.error = Some(e.message);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// The Quick Ask prompt, on top of the list.
    fn quick_ask_card(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let q = self.quick_ask.as_ref()?;
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let name = store
            .repo(&q.host_id, &q.repo)
            .map_or_else(|| q.repo.clone(), |r| r.repo.name.clone());
        let label = if self.host_ids(cx).len() > 1 {
            format!("{name} · {}", store.host_label(&q.host_id))
        } else {
            name
        };
        Some(
            div()
                .id("quick-ask")
                .debug_selector(|| "quick-ask".into())
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_quick_ask(cx);
                    }
                }))
                .mx(px(8.))
                .mb(px(4.))
                .px(px(8.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .rounded(kit::theme::radius::LG)
                .border_1()
                .border_color(p.border_strong)
                .bg(p.card)
                .child(
                    div()
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(kit::theme::text::SM)
                        .text_color(p.quiet)
                        .child(icon(IconName::MessageCircleQuestionMark, 12., p.quiet))
                        .child(div().flex_none().text_color(p.soft).child("Ask"))
                        .child(div().min_w_0().flex_1().truncate().child(label))
                        .when(q.starting, |d| {
                            d.child(Spinner::new().xsmall().color(p.quiet))
                        })
                        .when(!q.starting, |d| {
                            d.child(div().flex_none().text_color(p.dim).child("esc"))
                        }),
                )
                .child(
                    div()
                        .debug_selector(|| "quick-ask-input".into())
                        .child(Input::new(&q.input).small().disabled(q.starting)),
                )
                .children(q.error.clone().map(|e| {
                    div()
                        .debug_selector(|| "quick-ask-error".into())
                        .text_size(kit::theme::text::XS)
                        .text_color(p.status_err_text)
                        .child(e)
                })),
        )
    }

    /// New thread, Search, then the project filter.
    fn threads_nav(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let target = self.new_thread_target(cx);
        let new_thread = nav_item(
            "threads-new",
            IconName::SquarePen,
            "New thread",
            Some("⌥N"),
            target.is_none(),
            move |cx| {
                if let Some(t) = &target {
                    t.start(cx);
                }
            },
            cx,
        );
        let layout = self.state.layout.clone();
        let search = nav_item(
            "nav-search",
            IconName::Search,
            "Search",
            Some("⌘K"),
            false,
            move |cx| layout.update(cx, |l, cx| l.set_switcher_open(true, cx)),
            cx,
        );

        let label = self.filter_label(cx);
        let open = self.picker.is_some();
        let picker = self.picker().cloned();
        let this = cx.entity().downgrade();
        let trigger = Button::new("threads-filter")
            .ghost()
            .w_full()
            .h(px(30.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(kit::theme::text::BASE)
                    .text_color(p.soft)
                    .child(icon(IconName::Folder, 16., p.quiet))
                    .child(div().min_w_0().flex_1().truncate().child(label))
                    .child(icon(IconName::ChevronDown, 14., p.dim)),
            );
        let filter = Popover::new("threads-filter-popover")
            .anchor(gpui::Anchor::TopLeft)
            .offset(px(4.))
            .w(px(280.))
            .p_0()
            .open(open)
            .on_open_change(move |open, window, cx| {
                let _ = this.update(cx, |s, cx| {
                    if *open {
                        s.open_picker(window, cx);
                    } else {
                        s.close_picker(cx);
                    }
                });
            })
            .trigger(trigger)
            .trigger_style(gpui::StyleRefinement::default().w_full())
            .content(move |_, _, _| div().w_full().children(picker.clone()));

        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(1.))
            .px(px(8.))
            .pt(px(4.))
            .child(new_thread)
            .child(search)
            .child(
                div()
                    .debug_selector(|| "threads-filter-row".into())
                    .child(filter),
            )
    }

    /// A thread's card; `pins`: its place among the pins shown (it drags
    /// among them).
    fn thread_card(
        &self,
        c: &ThreadCard,
        pins: Option<(usize, &[String])>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let now = now_ms();
        let f = c.facts;
        let bright = f.selected || f.status.is_live();
        let hover = p.hover;
        let age_color = if f.status.wants_attention() {
            p.status_wait
        } else {
            p.dim
        };
        let project = match &c.host_label {
            Some(h) => format!("{} · {h}", c.project),
            None => c.project.clone(),
        };
        let head = div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .child(project_tile(&c.project, 12., cx))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(p.quiet)
                    .child(project),
            )
            .when(f.pin.is_some(), |d| {
                d.child(
                    div()
                        .debug_selector({
                            let s = format!("{}:pin", c.selector());
                            move || s
                        })
                        .child(icon(IconName::Pin, 12., p.dim)),
                )
            })
            .child(match c.snoozed_until {
                Some(t) => div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_color(p.dim)
                    .child(icon(IconName::AlarmClock, 12., p.dim))
                    .child(threads::wake_label(t, now)),
                None => div()
                    .flex_none()
                    .text_color(age_color)
                    .child(ago(f.last, now)),
            });
        let renaming = self
            .renaming
            .as_ref()
            .filter(|r| r.key == c.snooze_key)
            .map(|r| r.input.clone());
        let title = match &renaming {
            Some(input) => div()
                .debug_selector({
                    let s = format!("{}:rename", c.selector());
                    move || s
                })
                .child(Input::new(input).small())
                .into_any_element(),
            None => div()
                .min_w_0()
                .truncate()
                .text_size(kit::theme::text::BASE)
                .line_height(kit::theme::text::BASE_LINE)
                .when(bright, |d| {
                    d.text_color(p.body).font_weight(gpui::FontWeight::MEDIUM)
                })
                .when(!bright, |d| d.text_color(p.quiet))
                .child(c.title.clone())
                .into_any_element(),
        };
        let glyph: AnyElement = match f.status {
            ThreadStatus::Working => Spinner::new().xsmall().color(p.quiet).into_any_element(),
            ThreadStatus::NeedsInput => status_dot(DotKind::Wait, 6., cx).into_any_element(),
            ThreadStatus::Failed => status_dot(DotKind::Err, 6., cx).into_any_element(),
            ThreadStatus::Finished => status_dot(DotKind::Ok, 6., cx).into_any_element(),
            ThreadStatus::Offline => status_dot(DotKind::Disc, 6., cx).into_any_element(),
            ThreadStatus::Idle => agent_logo(c.agent.as_deref(), 12., cx).unwrap_or_else(|| {
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(p.ghost)
                    .into_any_element()
            }),
        };
        let sel = c.selector();
        let foot = div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .text_color(p.dim);
        let foot = match c.kind {
            // A question: no branch or PR to show, just what it is.
            ThreadKind::Ask => foot.child(
                div()
                    .debug_selector({
                        let s = format!("{sel}:ask");
                        move || s
                    })
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(kit::theme::text::XS)
                    .child(icon(IconName::MessageCircleQuestionMark, 12., p.dim))
                    .child("Ask"),
            ),
            ThreadKind::Task => foot
                .when(c.linked, |d| d.child(icon(IconName::GitBranch, 12., p.dim)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .when(c.main_checkout, |d| {
                            d.child(
                                div()
                                    .debug_selector({
                                        let s = format!("{sel}:main-checkout");
                                        move || s
                                    })
                                    .flex_none()
                                    .text_size(kit::theme::text::XS)
                                    .child("main checkout ·"),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(kit::theme::MONO_FONT)
                                .text_size(kit::theme::text::XS)
                                .child(c.branch.clone()),
                        ),
                )
                .children(
                    c.pr.map(|n| div().flex_none().text_color(p.quiet).child(format!("#{n}"))),
                ),
        };
        let foot = foot.child(
            div()
                .id(SharedString::from(format!("{sel}:status")))
                .debug_selector({
                    let s = format!("{sel}:status:{:?}", f.status);
                    move || s
                })
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .tooltip(crate::views::chrome::tooltip(f.status.label()))
                .child(glyph),
        );
        let (h, w, pane) = (c.host_id.clone(), c.worktree.clone(), c.pane);
        let focused = c.focused;
        let pin_moves = pins.map(|(i, shown)| {
            let order = &self.state.prefs.read(cx).get().pinned_threads;
            PinMoves {
                up: threads::pin_target(order, shown, i, -1),
                down: threads::pin_target(order, shown, i, 1),
            }
        });
        let dragging = self.pin_drag.as_ref().is_some_and(|d| d.id == c.snooze_key);
        let card = div()
            .id(SharedString::from(sel.clone()))
            .debug_selector(move || sel)
            .mx(px(8.))
            .px(px(8.))
            .py(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(kit::theme::radius::LG)
            .cursor_pointer()
            .when(f.selected, |d| d.bg(p.muted))
            .when(!f.selected, |d| d.hover(move |s| s.bg(hover)))
            .when(dragging, |d| d.opacity(0.5))
            .when(renaming.is_some(), |d| {
                d.on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.cancel_rename(cx);
                    }
                }))
            })
            .when(renaming.is_none(), |d| {
                d.on_click(move |_, _, cx| {
                    // The thread in focus and shown already: nothing to
                    // do (the composer or the host stats over it aside).
                    let covered = AppState::try_global(cx).is_some_and(|s| {
                        let l = s.layout.read(cx);
                        l.new_thread.is_some() || l.stats_open
                    });
                    if focused && !covered {
                        return;
                    }
                    close_composer(cx);
                    if let Some(s) = AppState::try_store(cx) {
                        s.update(cx, |s, cx| s.reveal_pane(&h, Some(&w), pane, cx));
                    }
                })
            })
            .child(head)
            .child(title)
            .child(foot);
        let card = match pins {
            Some(_) => card.on_drag(PinDrag(c.snooze_key.clone()), |_, _, _, cx| {
                cx.new(|_| Ghost)
            }),
            None => card,
        };
        let card = card.context_menu(self.row_menu(menus::thread_menu(&ThreadMenuCtx {
            host_id: c.host_id.clone(),
            worktree: c.worktree.clone(),
            pane: c.pane,
            snooze_key: c.snooze_key.clone(),
            snoozed: c.snoozed_until.is_some(),
            archived: f.archived.is_some(),
            pin: pin_moves,
            kind: c.kind,
            pr: c.pull.clone(),
            branch: c.linked.then(|| c.branch.clone()),
        })));
        let Some((i, shown)) = pins else {
            return card.into_any_element();
        };
        // A pin drags among the pins: a line where it would go.
        let n = shown.len();
        let line = self
            .pin_drag
            .as_ref()
            .and_then(|d| drop_line(shown, &d.id, d.to, i));
        let shown = shown.to_vec();
        div()
            .id(SharedString::from(format!("pin:{}", c.selector())))
            .relative()
            .on_drag_move(
                cx.listener(move |this, e: &gpui::DragMoveEvent<PinDrag>, _, cx| {
                    this.pin_drag_move(i, n, e, cx)
                }),
            )
            .on_drop(cx.listener(move |this, d: &PinDrag, _, cx| this.drop_pin(d, &shown, cx)))
            .children(drop_line_el(line, cx))
            .child(card)
            .into_any_element()
    }

    /// The footer's Snoozed (N) and Archived (N): each shows those threads
    /// in place of the list (again: back to it). Snoozed is in the
    /// attention colour while a snoozed thread needs the user. Each shows
    /// once it has threads (or is open).
    fn threads_footer(&self, g: &Groups<ThreadCard>, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let wants = g.snoozed.iter().any(|c| c.facts.status.wants_attention());
        let row = |id: &'static str,
                   view: ThreadView,
                   name: IconName,
                   label: &'static str,
                   n: usize,
                   cx: &mut Context<Self>| {
            let open = self.thread_view == view;
            let (hover, body) = (p.hover, p.body);
            let color = if view == ThreadView::Snoozed && wants {
                p.status_wait
            } else {
                p.soft
            };
            (open || n > 0).then(|| {
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(kit::theme::radius::MD)
                    .px(px(8.))
                    .text_size(kit::theme::text::SM)
                    .text_color(color)
                    .cursor_pointer()
                    .when(open, |d| d.bg(p.muted).text_color(body))
                    .hover(move |s| s.bg(hover).text_color(body))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_thread_view(view, cx)))
                    .child(icon(name, 14., p.quiet))
                    .child(div().min_w_0().flex_1().truncate().child(label))
                    .child(div().flex_none().text_color(p.dim).child(n.to_string()))
            })
        };
        let snoozed = row(
            "threads-footer-snoozed",
            ThreadView::Snoozed,
            IconName::AlarmClock,
            "Snoozed",
            g.snoozed.len(),
            cx,
        );
        let archived = row(
            "threads-footer-archived",
            ThreadView::Archived,
            IconName::Archive,
            "Archived",
            g.archived.len(),
            cx,
        );
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(1.))
            .px(px(8.))
            .when(snoozed.is_some() || archived.is_some(), |d| {
                d.pt(px(6.)).border_t_1().border_color(p.border_subtle)
            })
            .children(snoozed)
            .children(archived)
    }

    /// The snoozed or archived threads (the footer's views): a way back,
    /// then their cards.
    fn shelf_list(&self, g: &Groups<ThreadCard>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = cx.palette().clone();
        let (cards, label, none) = match self.thread_view {
            ThreadView::Snoozed => (&g.snoozed, "Snoozed", "No snoozed threads."),
            _ => (&g.archived, "Archived", "No archived threads."),
        };
        let (hover, quiet) = (p.hover, p.quiet);
        let mut out = vec![
            div()
                .id("threads-view-back")
                .debug_selector(|| "threads-view-back".into())
                .mx(px(8.))
                .mb(px(4.))
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(kit::theme::radius::MD)
                .px(px(8.))
                .text_size(kit::theme::text::SM)
                .text_color(p.dim)
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(quiet))
                .on_click(cx.listener(|this, _, _, cx| this.set_thread_view(ThreadView::List, cx)))
                .child(icon(IconName::ChevronLeft, 14., p.dim))
                .child(
                    div()
                        .flex_none()
                        .child(format!("{label} ({})", cards.len())),
                )
                .child(div().flex_1().h(px(1.)).bg(p.border_subtle))
                .into_any_element(),
        ];
        if cards.is_empty() {
            out.push(
                div()
                    .debug_selector(|| "threads-view-empty".into())
                    .mx(px(8.))
                    .px(px(8.))
                    .py(px(8.))
                    .text_size(kit::theme::text::SM)
                    .text_color(p.dim)
                    .child(none)
                    .into_any_element(),
            );
        }
        for c in cards {
            out.push(self.thread_card(c, None, cx));
        }
        out
    }

    /// The "Settled (N)" row: a rule and a chevron; toggles the group.
    fn settled_row(&self, n: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = cx.palette().clone();
        let (hover, quiet) = (p.hover, p.quiet);
        div()
            .id("threads-settled")
            .debug_selector(|| "threads-settled".into())
            .group("threads-settled")
            .mx(px(8.))
            .mt(px(8.))
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(kit::theme::radius::MD)
            .px(px(8.))
            .text_size(kit::theme::text::SM)
            .text_color(p.dim)
            .cursor_pointer()
            .hover(move |s| s.bg(hover).text_color(quiet))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_settled(cx)))
            .child(div().flex_none().child(format!("Settled ({n})")))
            .child(div().flex_1().h(px(1.)).bg(p.border_subtle))
            .child(icon(
                if self.settled_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                14.,
                p.dim,
            ))
    }

    /// The scrolling list: Pinned, a rule, Threads, then Settled (or the
    /// footer's snoozed / archived threads).
    fn threads_list(&self, g: &Groups<ThreadCard>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.thread_view != ThreadView::List {
            return self.shelf_list(g, cx);
        }
        let p = cx.palette().clone();
        let mut out: Vec<AnyElement> = Vec::new();
        let ask = self.quick_ask_card(cx);
        out.extend(ask.map(IntoElement::into_any_element));
        let pending = self.pending_card(cx);
        let has_pending = pending.is_some() || self.quick_ask.is_some();
        out.extend(pending.map(IntoElement::into_any_element));
        if g.listed() == 0 && has_pending {
            return out;
        }
        if g.is_empty() {
            out.push(self.empty_threads(cx).into_any_element());
            return out;
        }
        if g.listed() == 0 {
            out.push(
                div()
                    .debug_selector(|| "threads-all-away".into())
                    .mx(px(8.))
                    .px(px(8.))
                    .py(px(8.))
                    .text_size(kit::theme::text::SM)
                    .text_color(p.dim)
                    .child("Every thread here is snoozed or archived (below).")
                    .into_any_element(),
            );
            return out;
        }
        let shown: Vec<String> = g.pinned.iter().map(|c| c.snooze_key.clone()).collect();
        for (i, c) in g.pinned.iter().enumerate() {
            out.push(self.thread_card(c, Some((i, &shown)), cx));
        }
        if !g.pinned.is_empty() && !g.threads.is_empty() {
            out.push(
                div()
                    .debug_selector(|| "threads-pinned-rule".into())
                    .mx(px(16.))
                    .my(px(6.))
                    .h(px(1.))
                    .bg(p.border_subtle)
                    .into_any_element(),
            );
        }
        for c in &g.threads {
            out.push(self.thread_card(c, None, cx));
        }
        if !g.settled.is_empty() {
            out.push(self.settled_row(g.settled.len(), cx).into_any_element());
            if self.settled_open {
                for c in &g.settled {
                    out.push(self.thread_card(c, None, cx));
                }
            }
        }
        out
    }

    /// No threads (in the filtered project): a hint, and for a project a
    /// link to its main checkout, so one without threads is still a click
    /// or two away.
    fn empty_threads(&self, cx: &App) -> Div {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let (text, open) = match &self.thread_filter(cx) {
            Some((h, r)) => {
                let name = store
                    .repo(h, r)
                    .map(|r| r.repo.name.clone())
                    .unwrap_or_else(|| r.clone());
                let open = project_home(store, h, r).map(|wt| (h.clone(), wt));
                (format!("No agent threads in {name}."), open)
            }
            None => (
                "No agent threads yet. A thread is a Claude Code or Codex session in \
                 any project: start one with New thread (⌥N) above."
                    .to_owned(),
                None,
            ),
        };
        let (quiet, body) = (p.soft, p.body);
        div()
            .debug_selector(|| "threads-empty".into())
            .mx(px(8.))
            .px(px(8.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .line_height(kit::theme::text::SM_LINE)
            .text_color(p.dim)
            .child(text)
            .when_some(open, |d, (h, wt)| {
                d.child(
                    div()
                        .id("threads-empty-open")
                        .debug_selector(|| "threads-empty-open".into())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .text_color(quiet)
                        .hover(move |s| s.text_color(body))
                        .child(icon(IconName::Folder, 12., p.dim))
                        .child("Open its main checkout")
                        .on_click(move |_, _, cx| {
                            close_composer(cx);
                            if let Some(s) = AppState::try_store(cx) {
                                s.update(cx, |s, cx| s.select_worktree(&h, &wt, cx));
                            }
                        }),
                )
            })
    }

    /// The thread the composer is preparing (`Layout::pending_thread`), on
    /// top: a click shows its progress (or its error).
    fn pending_card(&self, cx: &App) -> Option<Stateful<Div>> {
        let t = self.state.layout.read(cx).pending_thread.clone()?;
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let project = store
            .repo(&t.host_id, &t.repo)
            .map_or_else(|| t.repo.clone(), |r| r.repo.name.clone());
        let label = if self.host_ids(cx).len() > 1 {
            format!("{project} · {}", store.host_label(&t.host_id))
        } else {
            project.clone()
        };
        let shown = self.state.layout.read(cx).new_thread.is_some();
        let glyph: AnyElement = if t.failed {
            status_dot(DotKind::Err, 6., cx).into_any_element()
        } else {
            Spinner::new().xsmall().color(p.quiet).into_any_element()
        };
        let hover = p.hover;
        let req = NewWorktreeRequest {
            host_id: t.host_id.clone(),
            repo: Some(t.repo.clone()),
        };
        let layout = self.state.layout.clone();
        Some(
            div()
                .id("thread-pending")
                .debug_selector(|| "thread-pending".into())
                .mx(px(8.))
                .px(px(8.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .rounded(kit::theme::radius::LG)
                .cursor_pointer()
                .when(shown, |d| d.bg(p.muted))
                .when(!shown, |d| d.hover(move |s| s.bg(hover)))
                .on_click(move |_, _, cx| {
                    let req = req.clone();
                    layout.update(cx, |l, cx| l.set_new_thread(Some(req), cx));
                })
                .child(
                    div()
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(kit::theme::text::SM)
                        .child(project_tile(&project, 12., cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(p.quiet)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(if t.failed { p.status_err_text } else { p.dim })
                                .child(if t.failed { "failed" } else { "starting" }),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(kit::theme::text::BASE)
                        .line_height(kit::theme::text::BASE_LINE)
                        .text_color(p.body)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(t.title.clone()),
                )
                .child(
                    div()
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_color(p.dim)
                        .child(icon(IconName::GitBranch, 12., p.dim))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_family(kit::theme::MONO_FONT)
                                .text_size(kit::theme::text::XS)
                                .child(t.branch.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .size(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(glyph),
                        ),
                ),
        )
    }

    /// The threads view's body between the top bar and the footer: the
    /// nav, the list, and the footer's Snoozed / Archived.
    pub(super) fn threads_body(&self, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let g = self.thread_groups(cx);
        let list = self.threads_list(&g, cx);
        [
            self.threads_nav(cx).into_any_element(),
            div()
                .id("sidebar-scroll")
                .debug_selector(|| "sidebar-scroll".into())
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .pt(px(8.))
                .pb(px(12.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(list)
                .into_any_element(),
            self.threads_footer(&g, cx).into_any_element(),
        ]
    }
}
