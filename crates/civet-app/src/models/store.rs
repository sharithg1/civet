//! [`Store`]: state/store.ts, the mirror of the connected daemons plus the
//! UI-only workspaces (tabs and split layouts per worktree), as one entity.
//!
//! One entity rather than several because nearly every store.ts action
//! touches both halves (a closed pane leaves `panes` and every tab tree; a
//! worktree gone from git loses its tabs, unread badge and the selection),
//! and GPUI can't re-enter an entity being updated. Observe it and read the
//! public fields; change it only through its methods (they keep the
//! invariants the TS functions keep). UI chrome lives in
//! [`super::layout::Layout`], preferences in [`super::prefs::Prefs`].
//!
//! The methods are split by topic, one `impl Store` per file:
//!
//! - [`events`](self::events): `initApp`, host state / bootstrap / daemon
//!   event / attention / ports handlers.
//! - [`sync`](self::sync): loading repos, worktrees (coalesced, epoch-checked
//!   re-lists), panes and pull requests.
//! - [`hosts`](self::hosts): connect, reconnect, restart daemon, disconnect.
//! - [`tabs`](self::tabs): selecting worktrees, tabs (pane, file, diff,
//!   preview), splits, closing panes.
//! - [`worktrees`](self::worktrees): projects, new worktrees and agents,
//!   removal, archive / clear label, sidebar order and navigation.
//!
//! Daemon calls go to `civet_client::hosts::HostManager` through
//! [`Client::call`] (the tokio runtime) and come back with `cx.spawn`. The
//! async methods return a `Task` the caller may await or `detach`; errors a
//! TS function reported with `reportError` are toasted here too.
//!
//! Keys are the TS's strings: [`ws_key`] `host\0worktree`, [`wt_key`]
//! `host\0repo` (the same keys the prefs use).

mod chats;
mod events;
mod hosts;
mod sync;
mod tabs;
mod working_set;
mod worktrees;

use std::collections::{BTreeMap, HashMap, HashSet};

use civet_client::error::CmdError;
use civet_client::events::{
    DaemonEventPayload, DaemonUpgrade, ForwardView, ForwardsEvent, HostState, HostSummary,
    PortsEvent, ProgressStep, RepoKind, RepoView,
};
use civet_proto::{AgentStatus, PaneId, PaneInfo, PullRequestInfo, TermSize, WorktreeInfo};
use civet_transport::TransportKind;
use gpui::{Context, Entity, EventEmitter};

pub use self::hosts::target_host_id;
pub use self::sync::PR_REFRESH;
pub use self::working_set::shows_worktree_tabs;
pub use self::worktrees::{
    AgentChoice, CreateProgress, CreateStage, CreateWorktree, MAX_BRANCH_SUFFIX, StageState,
};
use super::layout::Layout;
pub use super::layout::WorktreeRef;
use super::prefs::Prefs;
use super::saved_hosts::SavedHosts;
use super::toasts::Toaster;
use crate::client::Client;
use crate::logic::agent_status::aggregate_status;
use crate::logic::pane_tree::{NodePath, PaneNode};
use crate::logic::servers::ServerKind;
pub use crate::logic::worktree_view::Pane;

/// Size used for spawns before the pane is measured (it resizes on mount).
pub const DEFAULT_SPAWN_SIZE: TermSize = TermSize {
    cols: 120,
    rows: 32,
    pixel_width: 0,
    pixel_height: 0,
};

/// `wtKey`: a repo of a host.
pub fn wt_key(host_id: &str, repo: &str) -> String {
    format!("{host_id}\0{repo}")
}

/// `wsKey`: a worktree of a host.
pub fn ws_key(host_id: &str, worktree: &str) -> String {
    format!("{host_id}\0{worktree}")
}

/// (host, id) of a [`ws_key`] / [`wt_key`].
pub fn split_key(key: &str) -> (&str, &str) {
    key.split_once('\0').unwrap_or((key, ""))
}

fn on_host(key: &str, host_id: &str) -> bool {
    split_key(key).0 == host_id && key.len() > host_id.len()
}

/// A tab's id (`tab-N`), unique in the app's lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "tab-{}", self.0)
    }
}

/// Which side of a git change a diff tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffSide {
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

/// A diff tab's change (`ChangesDiffTarget`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffTarget {
    pub side: DiffSide,
    /// Source of a rename / copy, diffed as a pair.
    pub old_path: Option<String>,
}

/// A tab of panes in a split layout.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneTab {
    pub id: TabId,
    pub root: PaneNode,
    pub focused: PaneId,
}

/// A read-only view of a worktree file (`path` relative to its root), or
/// with `diff` its changes. A `preview` tab is replaced by the next
/// single-click open, until pinned.
#[derive(Debug, Clone, PartialEq)]
pub struct FileTab {
    pub id: TabId,
    pub path: String,
    pub diff: Option<DiffTarget>,
    pub preview: bool,
}

/// A web page in an embedded browser (`views::browser`). Only the app
/// knows of it: no daemon state.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserTab {
    pub id: TabId,
    /// The URL the tab was last asked to load (opened with, or sent to by
    /// [`Store::navigate_browser_tab`]); the page may have moved on since.
    pub url: String,
    /// Bumped with each load request after the first: the tab's view loads
    /// `url` again when it changes.
    pub load_seq: u64,
    /// What the page shows now (its view reports it), if it has loaded.
    pub page_url: Option<String>,
    /// The page's title, if it has one.
    pub title: Option<String>,
    /// Restored at launch on a remote host's loopback URL: its port is
    /// forwarded again (`Ports::reach`) before the page loads.
    pub needs_forward: bool,
}

impl BrowserTab {
    pub fn new(id: TabId, url: &str) -> Self {
        Self {
            id,
            url: url.to_owned(),
            load_seq: 0,
            page_url: None,
            title: None,
            needs_forward: false,
        }
    }

    /// The page's URL, else the requested one.
    pub fn current_url(&self) -> &str {
        self.page_url.as_deref().unwrap_or(&self.url)
    }

    /// The tab strip's label: the page title, else host:port.
    pub fn label(&self) -> String {
        crate::logic::browser::tab_title(self.title.as_deref(), self.current_url())
    }
}

/// The live thread's Backend or UI (`models::servers`): its pane belongs to
/// no worktree and may be on another host than the tab's worktree. Closing
/// the tab leaves the server running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTab {
    pub id: TabId,
    pub kind: ServerKind,
    pub host_id: String,
    pub pane: PaneId,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Tab {
    Panes(PaneTab),
    File(FileTab),
    Browser(BrowserTab),
    Server(ServerTab),
}

impl Tab {
    pub fn id(&self) -> TabId {
        match self {
            Tab::Panes(t) => t.id,
            Tab::File(t) => t.id,
            Tab::Browser(t) => t.id,
            Tab::Server(t) => t.id,
        }
    }

    /// `tabPanes`: the worktree's panes in a tab (none for a file or
    /// browser tab, nor a server's, which isn't the worktree's).
    pub fn panes(&self) -> Vec<PaneId> {
        match self {
            Tab::Panes(t) => t.root.leaves(),
            Tab::File(_) | Tab::Browser(_) | Tab::Server(_) => Vec::new(),
        }
    }

    pub fn as_panes(&self) -> Option<&PaneTab> {
        match self {
            Tab::Panes(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_file(&self) -> Option<&FileTab> {
        match self {
            Tab::File(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_browser(&self) -> Option<&BrowserTab> {
        match self {
            Tab::Browser(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_server(&self) -> Option<&ServerTab> {
        match self {
            Tab::Server(t) => Some(t),
            _ => None,
        }
    }
}

/// A worktree's tabs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active_tab: Option<TabId>,
}

impl Workspace {
    pub fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| Some(t.id()) == self.active_tab)
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id() == id)
    }
}

/// A bootstrap step in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bootstrap {
    pub step: ProgressStep,
    pub message: Option<String>,
}

/// A host as the UI shows it (`HostView`): the summary plus link details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostView {
    pub host_id: String,
    pub label: String,
    pub state: HostState,
    pub transport: Option<TransportKind>,
    pub daemon_version: Option<String>,
    pub instance_id: Option<String>,
    pub upgrade: Option<DaemonUpgrade>,
    pub rtt_ms: Option<u32>,
    pub message: Option<String>,
    pub bootstrap: Option<Bootstrap>,
    /// Code of the last failed connect (`daemonBusy` offers a restart).
    pub error_code: Option<String>,
}

impl HostView {
    pub fn from_summary(s: &HostSummary) -> Self {
        Self {
            host_id: s.host_id.clone(),
            label: s.label.clone(),
            state: s.state,
            transport: s.transport,
            daemon_version: s.daemon_version.clone(),
            instance_id: s.instance_id.clone(),
            upgrade: s.upgrade.clone(),
            rtt_ms: None,
            message: None,
            bootstrap: None,
            error_code: None,
        }
    }

    fn apply_summary(&mut self, s: &HostSummary) {
        self.label = s.label.clone();
        self.state = s.state;
        self.transport = s.transport;
        self.daemon_version = s.daemon_version.clone();
        self.instance_id = s.instance_id.clone();
        self.upgrade = s.upgrade.clone();
    }

    pub fn connected(&self) -> bool {
        self.state == HostState::Connected
    }
}

/// A floating workspace: a daemon-owned folder with links to its roots.
pub fn is_workspace_repo(repo: Option<&RepoView>) -> bool {
    repo.is_some_and(|r| r.kind == RepoKind::Workspace)
}

/// A project without git (a plain folder or a floating workspace).
pub fn is_folder_repo(repo: Option<&RepoView>) -> bool {
    repo.is_some_and(|r| matches!(r.kind, RepoKind::Folder | RepoKind::Workspace))
}

/// What the store emits besides `notify` (for the later models: ports,
/// prompts, changes…).
#[derive(Debug, Clone)]
pub enum StoreEvent {
    /// A host's state changed (`prev` None: a new host).
    HostState {
        host_id: String,
        prev: Option<HostState>,
        state: HostState,
    },
    /// Every daemon event, after the store applied it.
    Daemon(DaemonEventPayload),
    /// `civet://ports` (stored in [`Store::ports`]).
    Ports(PortsEvent),
    /// `civet://forwards` (stored in [`Store::forwards`]).
    Forwards(ForwardsEvent),
}

/// The bookkeeping of store.ts's module-level maps.
#[derive(Debug, Default)]
struct SyncState {
    /// hostId → bumped when a project is untracked.
    repos_gen: HashMap<String, u64>,
    /// wtKey → bumped by every create / remove applied locally.
    wt_epoch: HashMap<String, u64>,
    /// wtKey → a re-list is running; `again` asks for one more.
    wt_refreshing: HashMap<String, sync::Refreshing>,
    /// wtKey → when its last `list_pull_requests` started.
    pr_fetched: HashMap<String, std::time::Instant>,
    /// wsKey(host, pane) → a setup pane started from this window.
    setup_panes: HashMap<String, worktrees::SetupPane>,
    /// `host\0running\0available` upgrades already toasted.
    announced_upgrades: HashSet<String>,
    tab_seq: u64,
}

/// The daemon mirror and the workspaces. Fields are read-only for views:
/// change them through the methods.
#[derive(Debug)]
pub struct Store {
    pub client: Client,
    pub prefs: Entity<Prefs>,
    pub saved_hosts: Entity<SavedHosts>,
    pub layout: Entity<Layout>,
    pub toaster: Toaster,
    pub hosts: HashMap<String, HostView>,
    /// Hosts in the order they appeared.
    pub host_order: Vec<String>,
    pub repos: HashMap<String, Vec<RepoView>>,
    /// wtKey → the repo's worktrees, in git's order.
    pub worktrees: HashMap<String, Vec<WorktreeInfo>>,
    /// wtKey → head branch → its newest PR.
    pub pull_requests: HashMap<String, HashMap<String, PullRequestInfo>>,
    /// host → its panes (absent until listed).
    pub panes: HashMap<String, BTreeMap<PaneId, Pane>>,
    /// wsKey → tabs.
    pub workspaces: HashMap<String, Workspace>,
    pub active: Option<WorktreeRef>,
    /// wsKey → an agent wanted attention outside the active worktree.
    pub unread: HashMap<String, AgentStatus>,
    /// wsKeys whose removal is in flight.
    pub removing: HashSet<String>,
    /// wsKey → git's refusal of the last removal ("Remove anyway").
    pub remove_refused: HashMap<String, String>,
    /// wsKeys, most recently selected first (at most 50).
    pub mru: Vec<String>,
    /// The servers whose tab the user closed (pane host, pane): it isn't
    /// opened again by itself.
    pub closed_servers: Vec<(String, PaneId)>,
    /// wsKey → when it was last left / selected (ms).
    pub seen: HashMap<String, u64>,
    /// host → `running>available` upgrade postponed ("Later").
    pub dismissed_upgrades: HashMap<String, String>,
    /// host → its listening ports (for the ports model, Phase 5).
    pub ports: HashMap<String, PortsEvent>,
    /// host → its port forwards.
    pub forwards: HashMap<String, Vec<ForwardView>>,
    /// `fileKey`s (wsKey + `\0` + path) of files with unsaved edits (kept
    /// by [`crate::models::files::Files`]): their tabs show a dot and ask
    /// before closing.
    pub dirty_files: HashSet<String>,
    /// When this app session saw a pane's agent status change or the pane
    /// exit (ms), by `wsKey(host, pane)`: when an Ask went quiet.
    pub status_at: HashMap<String, u64>,
    /// The time (`at_ms`, the daemon's) of the last prompt-submit hook
    /// seen per pane, by `wsKey(host, pane)`: a newer one while the agent
    /// is already running is another prompt; the same one is a replay.
    pub prompt_at: HashMap<String, u64>,
    sync: SyncState,
}

impl EventEmitter<StoreEvent> for Store {}

/// An entity gone while a task ran: the app is closing.
pub(crate) fn gone(_: anyhow::Error) -> CmdError {
    CmdError::new("internal", "the window is closing")
}

impl Store {
    pub fn new(
        client: Client,
        prefs: Entity<Prefs>,
        saved_hosts: Entity<SavedHosts>,
        layout: Entity<Layout>,
        toaster: Toaster,
    ) -> Self {
        Self {
            client,
            prefs,
            saved_hosts,
            layout,
            toaster,
            hosts: HashMap::new(),
            host_order: Vec::new(),
            repos: HashMap::new(),
            worktrees: HashMap::new(),
            pull_requests: HashMap::new(),
            panes: HashMap::new(),
            workspaces: HashMap::new(),
            active: None,
            unread: HashMap::new(),
            removing: HashSet::new(),
            remove_refused: HashMap::new(),
            mru: Vec::new(),
            closed_servers: Vec::new(),
            seen: HashMap::new(),
            dismissed_upgrades: HashMap::new(),
            ports: HashMap::new(),
            forwards: HashMap::new(),
            dirty_files: HashSet::new(),
            status_at: HashMap::new(),
            prompt_at: HashMap::new(),
            sync: SyncState::default(),
        }
    }

    // ── Selectors ─────────────────────────────────────────────────────────

    pub fn host(&self, host_id: &str) -> Option<&HostView> {
        self.hosts.get(host_id)
    }

    pub fn is_connected(&self, host_id: &str) -> bool {
        self.hosts.get(host_id).is_some_and(HostView::connected)
    }

    /// The host's label, else its id.
    pub fn host_label(&self, host_id: &str) -> String {
        self.hosts
            .get(host_id)
            .map_or_else(|| host_id.to_owned(), |h| h.label.clone())
    }

    /// The active worktree's wsKey.
    pub fn active_key(&self) -> Option<String> {
        self.active
            .as_ref()
            .map(|a| ws_key(&a.host_id, &a.worktree))
    }

    /// The active worktree's workspace.
    pub fn active_workspace(&self) -> Option<&Workspace> {
        self.workspaces.get(&self.active_key()?)
    }

    /// The pane focused in the active worktree's active tab.
    pub fn focused_pane(&self) -> Option<(String, PaneId)> {
        let a = self.active.as_ref()?;
        let tab = self.active_workspace()?.active()?.as_panes()?;
        Some((a.host_id.clone(), tab.focused))
    }

    /// The browser tab to show: the active worktree's active tab, while
    /// nothing `covered` it (the stats view, the New thread page). Every other browser
    /// tab's web view stays alive but unpainted, which hides it.
    pub fn shown_browser_tab(&self, covered: bool) -> Option<&BrowserTab> {
        if covered {
            return None;
        }
        self.active_workspace()?.active()?.as_browser()
    }

    /// Every browser tab of every worktree (their web views live on while
    /// hidden; the rest are dropped).
    pub fn browser_tabs(&self) -> impl Iterator<Item = &BrowserTab> {
        self.browser_tabs_by_host().map(|(_, t)| t)
    }

    /// [`Self::browser_tabs`] with the host each is on.
    pub fn browser_tabs_by_host(&self) -> impl Iterator<Item = (&str, &BrowserTab)> {
        self.workspaces.iter().flat_map(|(key, w)| {
            let host = split_key(key).0;
            w.tabs
                .iter()
                .filter_map(Tab::as_browser)
                .map(move |t| (host, t))
        })
    }

    /// `isRemoving`: no new tabs or panes there.
    pub fn is_removing(&self, host_id: &str, worktree: &str) -> bool {
        self.removing.contains(&ws_key(host_id, worktree))
    }

    pub fn pane(&self, host_id: &str, pane: PaneId) -> Option<&Pane> {
        self.panes.get(host_id)?.get(&pane)
    }

    /// `worktreesOf`: every worktree of a host, by repo.
    pub fn worktrees_of(&self, host_id: &str) -> Vec<&WorktreeInfo> {
        self.repos
            .get(host_id)
            .into_iter()
            .flatten()
            .flat_map(|r| {
                self.worktrees
                    .get(&wt_key(host_id, &r.repo.id.0))
                    .into_iter()
                    .flatten()
            })
            .collect()
    }

    pub fn worktree(&self, host_id: &str, worktree: &str) -> Option<&WorktreeInfo> {
        self.worktrees_of(host_id)
            .into_iter()
            .find(|w| w.id.0 == worktree)
    }

    /// `useWorktreeInfo`: the repo and info of a worktree.
    pub fn worktree_info(
        &self,
        host_id: &str,
        worktree: &str,
    ) -> Option<(&RepoView, &WorktreeInfo)> {
        self.repos.get(host_id)?.iter().find_map(|repo| {
            let info = self
                .worktrees
                .get(&wt_key(host_id, &repo.repo.id.0))?
                .iter()
                .find(|w| w.id.0 == worktree)?;
            Some((repo, info))
        })
    }

    pub fn repo(&self, host_id: &str, repo: &str) -> Option<&RepoView> {
        self.repos
            .get(host_id)?
            .iter()
            .find(|r| r.repo.id.0 == repo)
    }

    /// `isFolderWorktree`: the worktree is a folder project's root.
    pub fn is_folder_worktree(&self, host_id: &str, worktree: &str) -> bool {
        self.worktree_info(host_id, worktree)
            .is_some_and(|(r, _)| is_folder_repo(Some(r)))
    }

    /// `panesOfWorktree`, by id.
    pub fn panes_of_worktree(&self, host_id: &str, worktree: &str) -> Vec<&Pane> {
        self.panes
            .get(host_id)
            .into_iter()
            .flat_map(|m| m.values())
            .filter(|p| p.worktree.as_ref().is_some_and(|w| w.0 == worktree))
            .collect()
    }

    /// `worktreeStatus`.
    pub fn worktree_status(&self, host_id: &str, worktree: &str) -> AgentStatus {
        aggregate_status(
            self.panes_of_worktree(host_id, worktree)
                .into_iter()
                .map(|p| p.status),
        )
    }

    /// `worktreePullRequest`: the newest PR of a worktree's branch, unless
    /// it is on the default branch.
    pub fn worktree_pull_request(
        &self,
        host_id: &str,
        wt: &WorktreeInfo,
    ) -> Option<&PullRequestInfo> {
        let branch = wt.branch.as_deref()?;
        let default = self
            .repo(host_id, &wt.repo.0)
            .and_then(|r| r.repo.default_branch.as_deref());
        if Some(branch) == default {
            return None;
        }
        self.pull_requests
            .get(&wt_key(host_id, &wt.repo.0))?
            .get(branch)
    }

    /// "Later" on the upgrade banner: hides it until another version pair.
    pub fn dismiss_upgrade(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let Some(u) = self.hosts.get(host_id).and_then(|h| h.upgrade.as_ref()) else {
            return;
        };
        let pair = format!("{}>{}", u.running_version, u.available_version);
        self.dismissed_upgrades.insert(host_id.to_owned(), pair);
        cx.notify();
    }

    /// Whether the upgrade line shows for a host (not postponed).
    pub fn upgrade_banner(&self, host_id: &str) -> Option<&DaemonUpgrade> {
        let u = self.hosts.get(host_id)?.upgrade.as_ref()?;
        let pair = format!("{}>{}", u.running_version, u.available_version);
        (self.dismissed_upgrades.get(host_id) != Some(&pair)).then_some(u)
    }

    // ── Internal helpers ──────────────────────────────────────────────────

    fn next_tab_id(&mut self) -> TabId {
        self.sync.tab_seq += 1;
        TabId(self.sync.tab_seq)
    }

    /// `upsertHost`: merges `summary` over the host (new: defaults), then
    /// `extra` on top; appends new hosts to `host_order`.
    fn upsert_host(
        &mut self,
        summary: &HostSummary,
        extra: impl FnOnce(&mut HostView),
        cx: &mut Context<Self>,
    ) {
        let prev = self.hosts.get(&summary.host_id).map(|h| h.state);
        let h = self
            .hosts
            .entry(summary.host_id.clone())
            .or_insert_with(|| HostView::from_summary(summary));
        h.apply_summary(summary);
        extra(h);
        let state = h.state;
        if !self.host_order.contains(&summary.host_id) {
            self.host_order.push(summary.host_id.clone());
        }
        if prev != Some(state) {
            cx.emit(StoreEvent::HostState {
                host_id: summary.host_id.clone(),
                prev,
                state,
            });
        }
        cx.notify();
    }

    /// Changes a host already known.
    fn patch_host(&mut self, host_id: &str, f: impl FnOnce(&mut HostView), cx: &mut Context<Self>) {
        let Some(h) = self.hosts.get_mut(host_id) else {
            return;
        };
        let prev = h.state;
        f(h);
        let state = h.state;
        if prev != state {
            cx.emit(StoreEvent::HostState {
                host_id: host_id.to_owned(),
                prev: Some(prev),
                state,
            });
        }
        cx.notify();
    }

    /// When a pane's status last changed in this app session (ms), else
    /// when it started.
    pub fn pane_quiet_since(&self, host_id: &str, pane: &PaneInfo) -> u64 {
        self.status_at
            .get(&ws_key(host_id, &pane.id.0.to_string()))
            .copied()
            .unwrap_or(pane.created_at_ms)
    }

    /// Forgets what is kept per thread (kind, activity, pin, archive,
    /// name) for a host's panes that are gone (keyed by pane and start
    /// time, so it never passes to a new pane).
    pub(super) fn prune_thread_prefs(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let prefix = format!("{host_id}\0");
        let live: HashSet<String> = self
            .panes
            .get(host_id)
            .into_iter()
            .flat_map(|m| m.values())
            .map(|p| crate::logic::threads::thread_key(host_id, p.id, p.created_at_ms))
            .collect();
        let stale = |k: &String| k.starts_with(&prefix) && !live.contains(k);
        let mut v = self.prefs.read(cx).get().clone();
        if !v.prune_threads(stale) {
            return;
        }
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.prune_threads(stale);
            })
        });
    }

    /// `addPaneSnapshot`: a pane from a command reply. An entry that exists
    /// came from events at least as new, so it is kept.
    pub fn add_pane_snapshot(&mut self, host_id: &str, pane: PaneInfo, cx: &mut Context<Self>) {
        let panes = self.panes.entry(host_id.to_owned()).or_default();
        if let std::collections::btree_map::Entry::Vacant(e) = panes.entry(pane.id) {
            e.insert(Pane::new(pane));
            cx.notify();
        }
    }

    fn patch_pane(
        &mut self,
        host_id: &str,
        pane: PaneId,
        f: impl FnOnce(&mut Pane),
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = self.panes.get_mut(host_id).and_then(|m| m.get_mut(&pane)) {
            f(p);
            cx.notify();
        }
    }

    /// Changes a worktree's tabs (creating its workspace). When it is the
    /// active worktree and its active tab changed, the stats view closes
    /// (store.ts's second subscription).
    fn update_workspace(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Workspace),
        cx: &mut Context<Self>,
    ) {
        let ws = self.workspaces.entry(key.to_owned()).or_default();
        let before = ws.active_tab;
        f(ws);
        let after = ws.active_tab;
        if before != after && self.active_key().as_deref() == Some(key) {
            self.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
        }
        self.save_browser_tabs(cx);
        cx.notify();
    }

    /// Every worktree's browser tabs (their current URLs), as the prefs
    /// keep them for the next launch.
    pub fn browser_tab_urls(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        self.workspaces
            .iter()
            .filter_map(|(key, w)| {
                let urls: Vec<String> = w
                    .tabs
                    .iter()
                    .filter_map(Tab::as_browser)
                    .map(|b| b.current_url().to_owned())
                    .collect();
                (!urls.is_empty()).then(|| (key.clone(), urls))
            })
            .collect()
    }

    /// Writes [`Self::browser_tab_urls`] to the prefs when it changed.
    pub(crate) fn save_browser_tabs(&self, cx: &mut Context<Self>) {
        let urls = self.browser_tab_urls();
        if self.prefs.read(cx).get().browser_tabs != urls {
            self.prefs
                .update(cx, |p, cx| p.update(cx, |v| v.browser_tabs = urls));
        }
    }

    /// At launch: the browser tabs the prefs kept, at the end of their
    /// worktrees' tabs, not active (a pane tab is, once the host's panes
    /// arrive). Their pages load when first shown; a remote host's dev
    /// server after its port is forwarded again (forwards don't outlive
    /// the app unless pinned).
    pub fn restore_browser_tabs(&mut self, cx: &mut Context<Self>) {
        let saved = self.prefs.read(cx).get().browser_tabs.clone();
        for (key, urls) in saved {
            let remote = !super::fileops::is_local_host(split_key(&key).0);
            for url in urls {
                let id = self.next_tab_id();
                let mut tab = BrowserTab::new(id, &url);
                tab.needs_forward = remote && crate::logic::browser::opens_in_civet(&url);
                self.workspaces
                    .entry(key.clone())
                    .or_default()
                    .tabs
                    .push(Tab::Browser(tab));
            }
        }
        cx.notify();
    }

    /// A restored browser tab's port is forwarded (or that failed, and a
    /// toast said so): its page may load.
    pub fn browser_tab_forwarded(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_of_browser_tab(tab) else {
            return;
        };
        self.update_workspace(
            &key,
            |w| {
                if let Some(Tab::Browser(b)) = w.tabs.iter_mut().find(|t| t.id() == tab) {
                    b.needs_forward = false;
                }
            },
            cx,
        );
    }

    /// Drops a pane from `panes` and from every tab of its host; tabs left
    /// empty close (`removePaneEverywhere`).
    fn remove_pane_everywhere(&mut self, host_id: &str, pane: PaneId, cx: &mut Context<Self>) {
        if let Some(m) = self.panes.get_mut(host_id) {
            m.remove(&pane);
        }
        self.status_at.remove(&ws_key(host_id, &pane.0.to_string()));
        self.prompt_at.remove(&ws_key(host_id, &pane.0.to_string()));
        self.prune_thread_prefs(host_id, cx);
        self.drop_server_tabs(|t| t.host_id == host_id && t.pane == pane, cx);
        let keys: Vec<String> = self
            .workspaces
            .keys()
            .filter(|k| on_host(k, host_id))
            .cloned()
            .collect();
        for key in keys {
            let Some(ws) = self.workspaces.get(&key) else {
                continue;
            };
            if !ws.tabs.iter().any(|t| t.panes().contains(&pane)) {
                continue;
            }
            let before = ws.tabs.clone();
            let mut tabs = Vec::new();
            for t in &before {
                match t {
                    Tab::File(_) | Tab::Browser(_) | Tab::Server(_) => tabs.push(t.clone()),
                    Tab::Panes(pt) => {
                        let Some(root) = crate::logic::pane_tree::remove_leaf(&pt.root, pane)
                        else {
                            continue;
                        };
                        let leaves = root.leaves();
                        let focused = if leaves.contains(&pt.focused) {
                            pt.focused
                        } else {
                            leaves[0]
                        };
                        tabs.push(Tab::Panes(PaneTab {
                            id: pt.id,
                            root,
                            focused,
                        }));
                    }
                }
            }
            let active = surviving_active(&before, &tabs, ws.active_tab);
            self.update_workspace(
                &key,
                |w| {
                    w.tabs = tabs;
                    w.active_tab = active;
                },
                cx,
            );
        }
        cx.notify();
    }

    /// Sets a split ratio in a tab (SplitLayout's divider drag).
    pub fn set_split_ratio(
        &mut self,
        key: &str,
        tab: TabId,
        path: &NodePath,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        self.update_workspace(
            key,
            |w| {
                for t in &mut w.tabs {
                    if let Tab::Panes(pt) = t
                        && pt.id == tab
                    {
                        pt.root = crate::logic::pane_tree::set_ratio(&pt.root, path, ratio);
                    }
                }
            },
            cx,
        );
    }
}

/// The tab to activate once `active` is gone from `before`: its left
/// neighbour, else the first.
pub(crate) fn surviving_active(
    before: &[Tab],
    after: &[Tab],
    active: Option<TabId>,
) -> Option<TabId> {
    if after.iter().any(|t| Some(t.id()) == active) {
        return active;
    }
    let i = before
        .iter()
        .position(|t| Some(t.id()) == active)
        .map_or(0, |i| i.saturating_sub(1));
    after.get(i).or_else(|| after.first()).map(Tab::id)
}

#[cfg(test)]
pub(crate) mod tests;
