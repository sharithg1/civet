//! [`Changes`]: state/changes.ts, the git status of worktrees (right panel →
//! Changes).
//!
//! civetd has no push events for working-tree edits, so the status is
//! polled ([`ChangesPoller`]) while something shows it: often while the
//! Changes tab or a diff tab shows, slowly otherwise (the tab's count),
//! never while the host is not connected. Pollers of the same worktree share
//! fetches. The branch summary (`git_branch`: upstream, ahead / behind,
//! stashes) is fetched with each status; a daemon too old for it leaves the
//! git actions ([`super::git_actions`]) greyed out.
//!
//! The entity also holds what the git actions share per worktree: the label
//! of the one running (`busy`), the epoch open diff tabs refetch on
//! (`diff_epoch`) and the unsent commit message (`drafts`).
//!
//! Daemon calls go through a [`GitApi`] (the client's `HostManager` in the
//! app, a fake in tests). [`GitModels`] (this entity and
//! [`super::lifecycle::Lifecycle`]) is a lazily created global:
//! [`git_models`]`(cx)`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use civet_client::error::CmdError;
use civet_proto::{
    GitAction, GitBranchInfo, GitChangeKind, GitDiffInfo, GitDiscardSnapshot, GitFileChange,
    GitStatusInfo, RepoId, RepoLifecycle, UpdateStrategy, WorktreeId, WorktreeUpdate,
};
use futures::future::LocalBoxFuture;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};

use super::lifecycle::Lifecycle;
use super::store::ws_key;
use crate::app_state::AppState;
use crate::client::Client;
pub use crate::logic::change_selection::ChangeSide;
use crate::models::store::{DiffSide, DiffTarget};

/// Poll period while the Changes tab (or a diff tab) is showing.
pub const CHANGES_POLL: Duration = Duration::from_millis(2500);
/// Poll period while the panel shows another tab (keeps the count fresh).
pub const CHANGES_BACKGROUND_POLL: Duration = Duration::from_millis(15_000);
/// `git_diff`'s context lines (the Tauri backend's default).
pub const DIFF_CONTEXT_LINES: u32 = 3;

/// A daemon call's future (awaited on GPUI's executor).
pub type GitFuture<T> = LocalBoxFuture<'static, Result<T, CmdError>>;

/// The daemon calls the git models make (backend.ts's git methods).
pub trait GitApi {
    fn status(&self, host: &str, worktree: &str) -> GitFuture<GitStatusInfo>;
    fn branch(&self, host: &str, worktree: &str) -> GitFuture<GitBranchInfo>;
    fn diff(
        &self,
        host: &str,
        worktree: &str,
        path: &str,
        old_path: Option<&str>,
        staged: bool,
    ) -> GitFuture<GitDiffInfo>;
    fn action(
        &self,
        host: &str,
        worktree: &str,
        action: GitAction,
    ) -> GitFuture<Option<GitDiscardSnapshot>>;
    fn lifecycle(
        &self,
        host: &str,
        repo: &str,
        fetch: bool,
        review: bool,
    ) -> GitFuture<RepoLifecycle>;
    fn update(
        &self,
        host: &str,
        worktree: &str,
        strategy: UpdateStrategy,
    ) -> GitFuture<WorktreeUpdate>;
}

/// [`GitApi`] over the client's `HostManager`.
#[derive(Debug, Clone)]
pub struct ClientGit(pub Client);

impl GitApi for ClientGit {
    fn status(&self, host: &str, worktree: &str) -> GitFuture<GitStatusInfo> {
        let (h, w) = (host.to_owned(), WorktreeId::from(worktree));
        Box::pin(
            self.0
                .call(move |m| async move { m.git_status(&h, w).await }),
        )
    }

    fn branch(&self, host: &str, worktree: &str) -> GitFuture<GitBranchInfo> {
        let (h, w) = (host.to_owned(), WorktreeId::from(worktree));
        Box::pin(
            self.0
                .call(move |m| async move { m.git_branch(&h, w).await }),
        )
    }

    fn diff(
        &self,
        host: &str,
        worktree: &str,
        path: &str,
        old_path: Option<&str>,
        staged: bool,
    ) -> GitFuture<GitDiffInfo> {
        let (h, w) = (host.to_owned(), WorktreeId::from(worktree));
        let (p, o) = (path.to_owned(), old_path.map(str::to_owned));
        Box::pin(self.0.call(move |m| async move {
            m.git_diff(&h, w, p, o, staged, DIFF_CONTEXT_LINES).await
        }))
    }

    fn action(
        &self,
        host: &str,
        worktree: &str,
        action: GitAction,
    ) -> GitFuture<Option<GitDiscardSnapshot>> {
        let (h, w) = (host.to_owned(), WorktreeId::from(worktree));
        Box::pin(
            self.0
                .call(move |m| async move { m.git_action(&h, w, action).await }),
        )
    }

    fn lifecycle(
        &self,
        host: &str,
        repo: &str,
        fetch: bool,
        review: bool,
    ) -> GitFuture<RepoLifecycle> {
        let (h, r) = (host.to_owned(), RepoId(repo.to_owned()));
        Box::pin(
            self.0
                .call(move |m| async move { m.worktree_lifecycle(&h, r, fetch, review).await }),
        )
    }

    fn update(
        &self,
        host: &str,
        worktree: &str,
        strategy: UpdateStrategy,
    ) -> GitFuture<WorktreeUpdate> {
        let (h, w) = (host.to_owned(), WorktreeId::from(worktree));
        Box::pin(
            self.0
                .call(move |m| async move { m.update_worktree(&h, w, strategy).await }),
        )
    }
}

/// The git models, as one global (created on first use).
#[derive(Clone)]
pub struct GitModels {
    pub changes: Entity<Changes>,
    pub lifecycle: Entity<Lifecycle>,
}

impl Global for GitModels {}

impl std::fmt::Debug for GitModels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitModels").finish_non_exhaustive()
    }
}

/// The git models, created over the app's client the first time.
pub fn git_models(cx: &mut App) -> GitModels {
    if let Some(m) = cx.try_global::<GitModels>() {
        return m.clone();
    }
    let api: Rc<dyn GitApi> = Rc::new(ClientGit(AppState::global(cx).client.clone()));
    install_git_models(api, cx)
}

/// The git models, if created.
pub fn try_git_models(cx: &App) -> Option<GitModels> {
    cx.try_global::<GitModels>().cloned()
}

/// Creates the git models over `api` (tests: a fake) and installs them.
pub fn install_git_models(api: Rc<dyn GitApi>, cx: &mut App) -> GitModels {
    let changes = cx.new(|_| Changes::new(api.clone()));
    let lifecycle = cx.new(|_| Lifecycle::new(api));
    let m = GitModels { changes, lifecycle };
    cx.set_global(m.clone());
    m
}

/// Whether the daemon takes git actions: unknown until a `git_branch`
/// answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitActionSupport {
    #[default]
    Unknown,
    Supported,
    Unsupported,
}

/// One worktree's last status.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChangesEntry {
    pub status: Option<GitStatusInfo>,
    /// The last failure (cleared by the next success).
    pub error: Option<CmdError>,
    /// The last branch summary (kept across failed fetches).
    pub branch: Option<GitBranchInfo>,
    pub actions: GitActionSupport,
}

impl ChangesEntry {
    pub fn unsupported(&self) -> bool {
        self.error.as_ref().is_some_and(|e| e.code == "unsupported")
    }
}

/// The git status of worktrees and the git actions' shared state.
pub struct Changes {
    api: Rc<dyn GitApi>,
    /// wsKey → last status.
    pub by_worktree: HashMap<String, ChangesEntry>,
    /// wsKey → the label of the git action running there ("Pushing…").
    pub busy: HashMap<String, String>,
    /// wsKey → bumped after every git action (open diff tabs refetch).
    pub diff_epoch: HashMap<String, u64>,
    /// wsKey → unsent commit message.
    pub drafts: HashMap<String, String>,
    in_flight: HashSet<String>,
    /// Keys whose forced refresh arrived while a fetch ran: fetch again.
    queued: HashSet<String>,
    /// wsKey → when its last fetch started.
    fetched_at: HashMap<String, Instant>,
}

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("by_worktree", &self.by_worktree.len())
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl Changes {
    pub fn new(api: Rc<dyn GitApi>) -> Self {
        Self {
            api,
            by_worktree: HashMap::new(),
            busy: HashMap::new(),
            diff_epoch: HashMap::new(),
            drafts: HashMap::new(),
            in_flight: HashSet::new(),
            queued: HashSet::new(),
            fetched_at: HashMap::new(),
        }
    }

    pub fn api(&self) -> Rc<dyn GitApi> {
        self.api.clone()
    }

    pub fn entry(&self, host: &str, worktree: &str) -> Option<&ChangesEntry> {
        self.by_worktree.get(&ws_key(host, worktree))
    }

    pub fn busy(&self, host: &str, worktree: &str) -> Option<&str> {
        self.busy.get(&ws_key(host, worktree)).map(String::as_str)
    }

    pub fn epoch(&self, host: &str, worktree: &str) -> u64 {
        self.diff_epoch
            .get(&ws_key(host, worktree))
            .copied()
            .unwrap_or(0)
    }

    pub fn draft(&self, host: &str, worktree: &str) -> &str {
        self.drafts
            .get(&ws_key(host, worktree))
            .map_or("", String::as_str)
    }

    /// The changed-file count of a worktree (0 until known).
    pub fn count(&self, host: &str, worktree: &str) -> usize {
        changed_file_count(self.entry(host, worktree).and_then(|e| e.status.as_ref()))
    }

    pub fn set_draft(&mut self, host: &str, worktree: &str, text: String, cx: &mut Context<Self>) {
        let key = ws_key(host, worktree);
        if self.drafts.get(&key) != Some(&text) {
            self.drafts.insert(key, text);
            cx.notify();
        }
    }

    /// `setBusy`: labels (or with None clears) the git action running in a
    /// worktree.
    pub fn set_busy(&mut self, key: &str, label: Option<String>, cx: &mut Context<Self>) {
        match label {
            Some(l) => self.busy.insert(key.to_owned(), l),
            None => self.busy.remove(key),
        };
        cx.notify();
    }

    /// Open diff tabs of the worktree fetch again.
    pub fn bump_epoch(&mut self, key: &str, cx: &mut Context<Self>) {
        *self.diff_epoch.entry(key.to_owned()).or_default() += 1;
        cx.notify();
    }

    fn set_entry(&mut self, key: &str, entry: ChangesEntry, cx: &mut Context<Self>) {
        // Why: polls mostly return the same thing; nothing re-renders then.
        if self.by_worktree.get(key) != Some(&entry) {
            self.by_worktree.insert(key.to_owned(), entry);
            cx.notify();
        }
    }

    /// `refreshChanges`: fetch a worktree's status (and branch summary)
    /// once: a no-op while a fetch for it runs, or if one started less than
    /// `min_age` ago (pollers pass half their period). `force` (after a git
    /// action): if a fetch is running, fetch again once it is done, since
    /// it may predate the action.
    pub fn refresh(
        &mut self,
        host: &str,
        worktree: &str,
        min_age: Duration,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = ws_key(host, worktree);
        if self.in_flight.contains(&key) {
            if force {
                self.queued.insert(key);
            }
            return Task::ready(());
        }
        // The executor's clock (a test's fake one).
        let now = cx.background_executor().now();
        if self
            .fetched_at
            .get(&key)
            .is_some_and(|t| now.saturating_duration_since(*t) < min_age)
        {
            return Task::ready(());
        }
        self.fetched_at.insert(key.clone(), now);
        self.in_flight.insert(key.clone());
        let want_branch = self
            .by_worktree
            .get(&key)
            .is_none_or(|e| e.actions != GitActionSupport::Unsupported);
        let status = self.api.status(host, worktree);
        let branch = want_branch.then(|| self.api.branch(host, worktree));
        let (host, worktree) = (host.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let (status, branch) = match branch {
                Some(b) => {
                    let (s, b) = futures::join!(status, b);
                    (s, Some(b))
                }
                None => (status.await, None),
            };
            let _ = this.update(cx, |this, cx| {
                let prev = this.by_worktree.get(&key).cloned().unwrap_or_default();
                let (branch, actions) = match branch {
                    None => (None, GitActionSupport::Unsupported),
                    Some(Ok(b)) => (Some(b), GitActionSupport::Supported),
                    Some(Err(e)) if e.code == "unsupported" => {
                        (None, GitActionSupport::Unsupported)
                    }
                    Some(Err(_)) => (prev.branch.clone(), prev.actions),
                };
                let next = match status {
                    Ok(status) => ChangesEntry {
                        status: Some(status),
                        error: None,
                        branch,
                        actions,
                    },
                    Err(e) => ChangesEntry {
                        error: Some(e),
                        ..prev
                    },
                };
                this.set_entry(&key, next, cx);
                this.in_flight.remove(&key);
                if this.queued.remove(&key) {
                    this.refresh(&host, &worktree, Duration::ZERO, true, cx)
                        .detach();
                }
            });
        })
    }

    /// What a poller does when its host (re)connects: a verdict of
    /// "unsupported" is cleared (restarting the daemon is how it gets
    /// upgraded); returns whether one was.
    fn clear_unsupported(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(e) = self.by_worktree.get_mut(key) else {
            return false;
        };
        if !(e.unsupported() || e.actions == GitActionSupport::Unsupported) {
            return false;
        }
        e.error = None;
        e.actions = GitActionSupport::Unknown;
        cx.notify();
        true
    }
}

/// Whether the main window is on screen (`document.visibilityState`): set
/// by the right panel from the window's visibility. Pollers skip their
/// ticks while it is false and tick when it turns true. Unset: shown.
#[derive(Debug, Clone, Copy)]
pub struct WindowShown(pub bool);

impl Global for WindowShown {}

/// [`WindowShown`], true when unset.
pub fn window_shown(cx: &App) -> bool {
    cx.try_global::<WindowShown>().is_none_or(|s| s.0)
}

/// `useChangesPolling`: polls a worktree's status every `interval` while
/// it lives, the host is connected and the window is shown
/// ([`WindowShown`]), right away when the host connects, and when the
/// window shows again. Stops after an `unsupported` error (an older
/// civetd) until the host connects again. Drop it to stop.
pub struct ChangesPoller {
    _timer: Task<()>,
    _sub: Subscription,
    _shown: Subscription,
}

impl std::fmt::Debug for ChangesPoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangesPoller").finish_non_exhaustive()
    }
}

impl ChangesPoller {
    pub fn new(host: &str, worktree: &str, interval: Duration, cx: &mut App) -> Self {
        let changes = git_models(cx).changes;
        let store = AppState::global(cx).store.clone();
        let connected = Rc::new(std::cell::Cell::new(false));
        let (h, w) = (host.to_owned(), worktree.to_owned());
        let tick = {
            let changes = changes.clone();
            let (h, w) = (h.clone(), w.clone());
            move |now: bool, cx: &mut App| {
                if !window_shown(cx) {
                    return;
                }
                changes.update(cx, |c, cx| {
                    if c.entry(&h, &w).is_some_and(ChangesEntry::unsupported) {
                        return;
                    }
                    let min_age = if now { Duration::ZERO } else { interval / 2 };
                    c.refresh(&h, &w, min_age, false, cx).detach();
                })
            }
        };
        let on_connect = {
            let changes = changes.clone();
            let tick = tick.clone();
            let key = ws_key(host, worktree);
            move |cx: &mut App| {
                let retry = changes.update(cx, |c, cx| c.clear_unsupported(&key, cx));
                // Why: after clearing a verdict, ask again now rather than
                // show "unknown" until the next tick.
                tick(retry, cx);
            }
        };
        let is_connected = {
            let h = h.clone();
            move |store: &Entity<crate::models::store::Store>, cx: &App| {
                store.read(cx).is_connected(&h)
            }
        };
        if is_connected(&store, cx) {
            connected.set(true);
            on_connect(cx);
        }
        let c2 = connected.clone();
        let sub = cx.observe(&store, move |store, cx| {
            let now = is_connected(&store, cx);
            if now && !c2.get() {
                on_connect(cx);
            }
            c2.set(now);
        });
        let shown = {
            let (connected, tick) = (connected.clone(), tick.clone());
            let was = Rc::new(std::cell::Cell::new(window_shown(cx)));
            cx.observe_global::<WindowShown>(move |cx| {
                let now = window_shown(cx);
                if now && !was.get() && connected.get() {
                    tick(false, cx);
                }
                was.set(now);
            })
        };
        let timer = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(interval).await;
                if connected.get() {
                    cx.update(|cx| tick(false, cx));
                }
            }
        });
        Self {
            _timer: timer,
            _sub: sub,
            _shown: shown,
        }
    }
}

/// `changedFileCount`: changed paths (a file both staged and modified again
/// counts once).
pub fn changed_file_count(status: Option<&GitStatusInfo>) -> usize {
    let Some(s) = status else { return 0 };
    let mut paths = HashSet::new();
    for list in [&s.conflicted, &s.staged, &s.unstaged, &s.untracked] {
        for c in list {
            paths.insert(c.path.as_str());
        }
    }
    paths.len()
}

/// A group's list in a status.
pub fn side_list(status: &GitStatusInfo, side: ChangeSide) -> &[GitFileChange] {
    match side {
        ChangeSide::Staged => &status.staged,
        ChangeSide::Unstaged => &status.unstaged,
        ChangeSide::Untracked => &status.untracked,
        ChangeSide::Conflicted => &status.conflicted,
    }
}

/// `findChange`: the entry of `path` in group `side`.
pub fn find_change<'a>(
    status: Option<&'a GitStatusInfo>,
    side: ChangeSide,
    path: &str,
) -> Option<&'a GitFileChange> {
    side_list(status?, side).iter().find(|c| c.path == path)
}

/// The store's diff side of a group.
pub fn diff_side(side: ChangeSide) -> DiffSide {
    match side {
        ChangeSide::Staged => DiffSide::Staged,
        ChangeSide::Unstaged => DiffSide::Unstaged,
        ChangeSide::Untracked => DiffSide::Untracked,
        ChangeSide::Conflicted => DiffSide::Conflicted,
    }
}

/// The group of a diff tab's side.
pub fn change_side(side: DiffSide) -> ChangeSide {
    match side {
        DiffSide::Staged => ChangeSide::Staged,
        DiffSide::Unstaged => ChangeSide::Unstaged,
        DiffSide::Untracked => ChangeSide::Untracked,
        DiffSide::Conflicted => ChangeSide::Conflicted,
    }
}

/// A diff tab's target for a change of group `side`.
pub fn diff_target(side: ChangeSide, change: &GitFileChange) -> DiffTarget {
    DiffTarget {
        side: diff_side(side),
        old_path: change.old_path.clone(),
    }
}

/// Where the diff of `path` is: what isn't staged before what is.
pub fn find_diff(status: &GitStatusInfo, path: &str) -> Option<DiffTarget> {
    [
        ChangeSide::Conflicted,
        ChangeSide::Unstaged,
        ChangeSide::Untracked,
        ChangeSide::Staged,
    ]
    .into_iter()
    .find_map(|side| Some(diff_target(side, find_change(Some(status), side, path)?)))
}

/// `+a −d` totals over every group (the list header's counts).
pub fn total_counts(status: Option<&GitStatusInfo>) -> (u64, u64) {
    let Some(s) = status else { return (0, 0) };
    let mut out = (0, 0);
    for list in [&s.conflicted, &s.staged, &s.unstaged, &s.untracked] {
        for c in list {
            out.0 += c.additions.unwrap_or(0);
            out.1 += c.deletions.unwrap_or(0);
        }
    }
    out
}

/// A change's kind as the diff tab header names it.
pub fn kind_of(change: Option<&GitFileChange>, side: ChangeSide) -> Option<GitChangeKind> {
    change
        .map(|c| c.kind)
        .or((side == ChangeSide::Untracked).then_some(GitChangeKind::Untracked))
}

#[cfg(test)]
pub(crate) mod tests;
