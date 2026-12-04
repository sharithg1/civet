//! [`Lifecycle`]: state/lifecycle.ts. Each worktree's ahead / behind
//! against the default branch (sidebar), "Clean up worktrees" (stale ones:
//! merged, remote branch deleted, PR merged or closed) and "Update from
//! main" (rebase or merge).
//!
//! The sidebar's counts come from a cheap `worktree_lifecycle` (no fetch,
//! no gh) per visible repo ([`RepoLifecycleWatch`]): when the repo group
//! mounts, whenever its worktree list changes and once a minute. The Clean
//! up dialog asks again with `fetch` and `review`. A daemon older than
//! civetd 0.4.1 answers `unsupported`; that host is then left alone (no
//! counts, no Clean up) while it runs that same daemon version. Removal goes
//! through the store's `remove_worktree`, one at a time, so git still
//! refuses a dirty worktree and the sessions there are closed only after it
//! succeeded.
//!
//! The sidebar's API (Phase 3, `views/sidebar/stubs.rs`):
//! - counts: [`watch_repo`] per shown repo (idempotent; or hold a
//!   [`RepoLifecycleWatch`]), then [`position`] / [`Lifecycle::worktree`]
//!   (ahead / behind, base) and [`ahead_behind_title`]; [`stale_count`]
//!   for the project row; [`supported`] to show the lifecycle menu items;
//! - "Rebase onto / Merge": [`update_from_main`];
//! - "Clean up worktrees…": [`open_cleanup`] (the dialog is
//!   `views::cleanup_worktrees_dialog`, mounted by the root view);
//! - archive / remove: `Store::set_worktree_archived` /
//!   `Store::remove_worktree` (unchanged).

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::Duration;

use civet_proto::{
    AgentStatus, PaneId, PullRequestState, RepoLifecycle, StaleReason, UpdateOutcome,
    UpdateStrategy, WorktreeLifecycle, WorktreeUpdate,
};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Context, Entity, Subscription, Task};
use kit::toasts::{NewToast, ToastKind};

use super::changes::{GitApi, git_models, try_git_models};
use super::git_actions::{DONE_TOAST, FAILED_TOAST, WAIT_TOAST, git_error_message};
use super::prefs::RightTab;
use super::store::{Pane, Store, ws_key, wt_key};
use crate::app_state::AppState;

/// The sidebar's refresh period per visible repo.
pub const LIFECYCLE_REFRESH: Duration = Duration::from_millis(60_000);
/// A conflict toast's TTL (it carries an action).
pub const CONFLICT_TOAST: Duration = Duration::from_millis(15_000);

/// A refresh running for a repo: `again` asks for one more round.
#[derive(Debug, Default)]
struct Running {
    again: bool,
    waiters: Vec<oneshot::Sender<()>>,
}

/// The Clean up dialog's request (its repository).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRequest {
    pub host_id: String,
    pub repo: String,
}

/// Every repo's last cheap lifecycle, and the Clean up dialog request.
pub struct Lifecycle {
    api: Rc<dyn GitApi>,
    /// wtKey(host, repo) → last cheap answer (no fetch, no review).
    pub by_repo: HashMap<String, RepoLifecycle>,
    /// host → the version of the daemon that answered `unsupported` (None:
    /// not known when it answered, so it is asked again).
    pub unsupported: HashMap<String, Option<String>>,
    /// The Clean up dialog's repository, while it is open.
    pub cleanup: Option<CleanupRequest>,
    running: HashMap<String, Running>,
    /// [`watch_repo`]'s watches, by wtKey(host, repo).
    watches: HashMap<String, RepoLifecycleWatch>,
}

impl std::fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifecycle")
            .field("by_repo", &self.by_repo.len())
            .field("unsupported", &self.unsupported)
            .field("cleanup", &self.cleanup)
            .finish_non_exhaustive()
    }
}

impl Lifecycle {
    pub fn new(api: Rc<dyn GitApi>) -> Self {
        Self {
            api,
            by_repo: HashMap::new(),
            unsupported: HashMap::new(),
            cleanup: None,
            running: HashMap::new(),
            watches: HashMap::new(),
        }
    }

    pub fn api(&self) -> Rc<dyn GitApi> {
        self.api.clone()
    }

    /// `lifecycleSupported`: false while the host runs the daemon version
    /// that answered `unsupported` (unknown versions and upgrades are asked
    /// again).
    pub fn supported(&self, host: &str, cx: &App) -> bool {
        match self.unsupported.get(host) {
            None | Some(None) => true,
            Some(Some(v)) => {
                let store = AppState::global(cx).store.read(cx);
                store.host(host).and_then(|h| h.daemon_version.as_ref()) != Some(v)
            }
        }
    }

    /// `useWorktreeLifecycle`: the base and the last known lifecycle of one
    /// worktree.
    pub fn worktree(
        &self,
        host: &str,
        repo: &str,
        worktree: &str,
    ) -> Option<(Option<&str>, &WorktreeLifecycle)> {
        let l = self.by_repo.get(&wt_key(host, repo))?;
        let info = l.worktrees.iter().find(|w| w.worktree.0 == worktree)?;
        Some((l.base.as_deref(), info))
    }

    /// `useStaleCount`: worktrees of a project that look stale, from the
    /// daemon's lifecycle (merged, remote branch deleted) or their PR's
    /// state (merged, closed).
    pub fn stale_count(&self, host: &str, repo: &str, store: &Store) -> usize {
        let k = wt_key(host, repo);
        let Some(life) = self.by_repo.get(&k) else {
            return 0;
        };
        let prs = store.pull_requests.get(&k);
        let list = store.worktrees.get(&k);
        let default = store
            .repo(host, repo)
            .and_then(|r| r.repo.default_branch.as_deref());
        life.worktrees
            .iter()
            .filter(|w| {
                if !w.stale.is_empty() {
                    return true;
                }
                let Some(branch) = w.branch.as_deref() else {
                    return false;
                };
                if Some(branch) == default {
                    return false;
                }
                if list
                    .and_then(|l| l.iter().find(|x| x.id == w.worktree))
                    .is_some_and(|x| x.is_main)
                {
                    return false;
                }
                prs.and_then(|p| p.get(branch)).is_some_and(|pr| {
                    matches!(
                        pr.state,
                        PullRequestState::Merged | PullRequestState::Closed
                    )
                })
            })
            .count()
    }

    /// Opens (or with None closes) the Clean up dialog.
    pub fn set_cleanup(&mut self, req: Option<CleanupRequest>, cx: &mut Context<Self>) {
        if self.cleanup != req {
            self.cleanup = req;
            cx.notify();
        }
    }

    /// "Clean up worktrees…" for a repo.
    pub fn open_cleanup(&mut self, host: &str, repo: &str, cx: &mut Context<Self>) {
        self.set_cleanup(
            Some(CleanupRequest {
                host_id: host.to_owned(),
                repo: repo.to_owned(),
            }),
            cx,
        );
    }

    /// `refreshLifecycle`: re-asks the cheap lifecycle of a repo (coalesced:
    /// one at a time, newest wins). Resolves once the round that covers
    /// this call is done.
    pub fn refresh(&mut self, host: &str, repo: &str, cx: &mut Context<Self>) -> Task<()> {
        if !self.supported(host, cx) {
            return Task::ready(());
        }
        let k = wt_key(host, repo);
        if let Some(r) = self.running.get_mut(&k) {
            r.again = true;
            let (tx, rx) = oneshot::channel();
            r.waiters.push(tx);
            return cx.background_spawn(async move {
                let _ = rx.await;
            });
        }
        self.running.insert(k.clone(), Running::default());
        // The first round's call goes out now, as the TS's async function
        // runs up to its first await: a refresh asked meanwhile is one more.
        let first = self.api.lifecycle(host, repo, false, false);
        let (host, repo) = (host.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| {
            let mut call = first;
            loop {
                let result = call.await;
                let ok = this.update(cx, |l, cx| match result {
                    Ok(answer) => {
                        l.by_repo.insert(k.clone(), answer);
                        cx.notify();
                        true
                    }
                    Err(e) if e.code == "unsupported" => {
                        let version = AppState::global(cx)
                            .store
                            .read(cx)
                            .host(&host)
                            .and_then(|h| h.daemon_version.clone());
                        l.unsupported.insert(host.clone(), version);
                        cx.notify();
                        false
                    }
                    Err(e) => {
                        tracing::debug!("worktree_lifecycle {repo} on {host}: {e}");
                        false
                    }
                });
                if !matches!(ok, Ok(true)) {
                    break;
                }
                let next = this.update(cx, |l, _| {
                    let r = l.running.get_mut(&k)?;
                    if !r.again {
                        return None;
                    }
                    r.again = false;
                    Some(l.api.lifecycle(&host, &repo, false, false))
                });
                match next {
                    Ok(Some(next)) => call = next,
                    _ => break,
                }
            }
            let _ = this.update(cx, |l, _| {
                if let Some(r) = l.running.remove(&k) {
                    for w in r.waiters {
                        let _ = w.send(());
                    }
                }
            });
        })
    }
}

/// `useRepoLifecycle`: keeps a repo's lifecycle fresh while it lives and
/// the host is connected: now, on every change of its worktree list and
/// once a minute. The sidebar holds one per shown repo group.
pub struct RepoLifecycleWatch {
    _timer: Task<()>,
    _sub: Subscription,
}

impl std::fmt::Debug for RepoLifecycleWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoLifecycleWatch").finish_non_exhaustive()
    }
}

impl RepoLifecycleWatch {
    pub fn new(host: &str, repo: &str, cx: &mut App) -> Self {
        let lifecycle = git_models(cx).lifecycle;
        let store = AppState::global(cx).store.clone();
        let (h, r) = (host.to_owned(), repo.to_owned());
        let k = wt_key(host, repo);
        let snapshot = {
            let (h, k) = (h.clone(), k.clone());
            move |s: &Store| (s.is_connected(&h), s.worktrees.get(&k).cloned())
        };
        let refresh = {
            let (lifecycle, h, r) = (lifecycle.clone(), h.clone(), r.clone());
            move |cx: &mut App| {
                lifecycle.update(cx, |l, cx| l.refresh(&h, &r, cx).detach());
            }
        };
        let mut last = snapshot(store.read(cx));
        if last.0 {
            refresh(cx);
        }
        let r2 = refresh.clone();
        let sub = cx.observe(&store, move |store, cx| {
            let now = snapshot(store.read(cx));
            if now != last {
                if now.0 {
                    r2(cx);
                }
                last = now;
            }
        });
        let timer = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(LIFECYCLE_REFRESH).await;
                cx.update(|cx| {
                    if store.read(cx).is_connected(&h) {
                        refresh(cx);
                    }
                });
            }
        });
        Self {
            _timer: timer,
            _sub: sub,
        }
    }
}

/// `aheadBehindTitle`: "2 ahead of, 5 behind origin/main" for a tooltip.
pub fn ahead_behind_title(ahead: u64, behind: u64, base: &str) -> String {
    if ahead == 0 && behind == 0 {
        return format!("Even with {base}");
    }
    let mut parts = Vec::new();
    if ahead > 0 {
        parts.push(format!("{ahead} ahead of"));
    }
    if behind > 0 {
        parts.push(format!("{behind} behind"));
    }
    format!("{} {base}", parts.join(", "))
}

/// `defaultUpdateStrategy`: rebase a branch nobody else has seen yet (never
/// pushed, or its remote branch is gone); merge into a pushed one so the
/// next push needs no force.
pub fn default_update_strategy(l: Option<&WorktreeLifecycle>) -> UpdateStrategy {
    match l {
        Some(l) if l.upstream.is_some() && !l.upstream_gone => UpdateStrategy::Merge,
        _ => UpdateStrategy::Rebase,
    }
}

/// A toast's content (`updateToast`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastText {
    pub kind: ToastKind,
    pub title: String,
    pub body: Option<String>,
}

/// `updateToast`: what `update_worktree` did; `branch` names the
/// worktree's branch.
pub fn update_toast(u: &WorktreeUpdate, strategy: UpdateStrategy, branch: &str) -> ToastText {
    let files = u.conflicts.join(", ");
    let n = u.conflicts.len();
    let count = format!("{n} file{}", if n == 1 { "" } else { "s" });
    let base = &u.base;
    let (kind, title, body) = match u.outcome {
        UpdateOutcome::UpToDate => (
            ToastKind::Info,
            format!("{branch} is up to date with {base}"),
            None,
        ),
        UpdateOutcome::Updated => (
            ToastKind::Info,
            match strategy {
                UpdateStrategy::Rebase => format!("Rebased {branch} onto {base}"),
                UpdateStrategy::Merge => format!("Merged {base} into {branch}"),
            },
            None,
        ),
        UpdateOutcome::RebaseConflicts => (
            ToastKind::Error,
            format!("Rebase onto {base} would conflict in {count}"),
            Some(format!(
                "Nothing was changed. Conflicts: {files}. Merge instead to resolve them in Changes."
            )),
        ),
        UpdateOutcome::MergeConflicts => (
            ToastKind::Error,
            format!("Merging {base} stopped with conflicts in {count}"),
            Some(format!(
                "Resolve them in Changes and commit (or run git merge --abort): {files}"
            )),
        ),
    };
    ToastText { kind, title, body }
}

fn to_toast(t: ToastText) -> NewToast {
    let toast = NewToast::new(t.kind, t.title);
    match t.body {
        Some(b) => toast.body(b),
        None => toast,
    }
}

/// `updateFromMain`: brings the default branch into a worktree's branch.
/// Shares the Changes tab's one-action-at-a-time `busy` label, so its
/// controls grey out meanwhile. Conflicts arrive as a toast: a refused
/// rebase offers to merge instead, a stopped merge opens Changes.
pub fn update_from_main(
    host: &str,
    worktree: &str,
    strategy: UpdateStrategy,
    cx: &mut App,
) -> Task<Option<WorktreeUpdate>> {
    let models = git_models(cx);
    let state = AppState::global(cx).clone();
    let key = ws_key(host, worktree);
    let wt = state
        .store
        .read(cx)
        .worktrees
        .values()
        .flatten()
        .find(|w| w.id.0 == worktree)
        .cloned();
    let branch = wt
        .as_ref()
        .and_then(|w| w.branch.clone())
        .unwrap_or_else(|| "this worktree".into());
    let what = match strategy {
        UpdateStrategy::Rebase => "Rebase",
        UpdateStrategy::Merge => "Merge",
    };
    if let Some(busy) = models.changes.read(cx).busy.get(&key).cloned() {
        state.toaster.info(
            cx,
            format!("{what} from main: wait for \"{busy}\" to finish"),
            WAIT_TOAST,
        );
        return Task::ready(None);
    }
    let label = match strategy {
        UpdateStrategy::Rebase => "Rebasing onto main…",
        UpdateStrategy::Merge => "Merging main…",
    };
    let call = models.changes.update(cx, |c, cx| {
        c.set_busy(&key, Some(label.into()), cx);
        c.api().update(host, worktree, strategy)
    });
    let (host, worktree) = (host.to_owned(), worktree.to_owned());
    cx.spawn(async move |cx| {
        let result = call.await;
        cx.update(|cx| {
            let toaster = state.toaster.clone();
            let out = match result {
                Ok(u) => {
                    let t = to_toast(update_toast(&u, strategy, &branch));
                    match u.outcome {
                        UpdateOutcome::RebaseConflicts => {
                            let (h, w) = (host.clone(), worktree.clone());
                            let t = t.action("Merge instead", move |_, cx| {
                                update_from_main(&h, &w, UpdateStrategy::Merge, cx).detach();
                            });
                            toaster.push(cx, t, Some(CONFLICT_TOAST));
                        }
                        UpdateOutcome::MergeConflicts => {
                            let (h, w) = (host.clone(), worktree.clone());
                            let t = t.action("Show changes", move |_, cx| {
                                let Some(s) = AppState::try_global(cx).cloned() else {
                                    return;
                                };
                                s.store.update(cx, |s, cx| s.select_worktree(&h, &w, cx));
                                s.layout
                                    .update(cx, |l, cx| l.show_right_tab(RightTab::Changes, cx));
                            });
                            toaster.push(cx, t, Some(CONFLICT_TOAST));
                        }
                        _ => {
                            toaster.push(cx, t, Some(DONE_TOAST));
                        }
                    }
                    Some(u)
                }
                Err(e) => {
                    tracing::error!("[civet] {what} from main failed: {e}");
                    toaster.push(
                        cx,
                        NewToast::error(format!("Could not update {branch}"))
                            .body(git_error_message(&e.message)),
                        Some(FAILED_TOAST),
                    );
                    None
                }
            };
            models.changes.update(cx, |c, cx| {
                c.set_busy(&key, None, cx);
                c.bump_epoch(&key, cx);
                c.refresh(&host, &worktree, Duration::ZERO, true, cx)
                    .detach();
            });
            if let Some(wt) = &wt {
                models
                    .lifecycle
                    .update(cx, |l, cx| l.refresh(&host, &wt.repo.0, cx).detach());
            }
            out
        })
    })
}

// ── Clean up worktrees ───────────────────────────────────────────────────

/// `STALE_LABEL`.
pub fn stale_label(r: StaleReason) -> &'static str {
    match r {
        StaleReason::Merged => "Merged",
        StaleReason::UpstreamGone => "Remote branch deleted",
        StaleReason::PullRequestMerged => "PR merged",
        StaleReason::PullRequestClosed => "PR closed",
    }
}

/// CleanupWorktreesDialog.tsx `reasonText`: a chip's text.
pub fn reason_text(r: StaleReason, w: &WorktreeLifecycle, base: Option<&str>) -> String {
    match (r, &w.pull_request) {
        (StaleReason::Merged, _) => {
            format!("Merged into {}", base.unwrap_or("the default branch"))
        }
        (StaleReason::PullRequestMerged, Some(pr)) => format!("PR #{} merged", pr.number),
        (StaleReason::PullRequestClosed, Some(pr)) => format!("PR #{} closed", pr.number),
        _ => stale_label(r).into(),
    }
}

/// One stale worktree as the Clean up dialog lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupCandidate {
    pub info: WorktreeLifecycle,
    /// Why it can't be removed from here (it would need force).
    pub blocked: Option<String>,
    /// Reasons to look before removing it (unpushed commits, sessions).
    pub warnings: Vec<String>,
    /// Checked when the dialog opens.
    pub preselect: bool,
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// `cleanupCandidates`: the stale worktrees of a review, with what stands
/// in the way. Blocked: uncommitted changes (git refuses without force),
/// an agent still working, a lock. Not preselected: commits that are on no
/// remote, unless a merged PR or merge says they landed.
pub fn cleanup_candidates(
    l: &RepoLifecycle,
    panes: Option<&BTreeMap<PaneId, Pane>>,
    locked: impl Fn(&str) -> bool,
) -> Vec<CleanupCandidate> {
    l.worktrees
        .iter()
        .filter(|w| !w.stale.is_empty())
        .map(|info| {
            let live: Vec<&Pane> = panes
                .into_iter()
                .flat_map(|m| m.values())
                .filter(|p| p.worktree.as_ref() == Some(&info.worktree) && !p.exited)
                .collect();
            let busy = live
                .iter()
                .filter(|p| {
                    p.agent.is_some()
                        && matches!(p.status, AgentStatus::Running | AgentStatus::NeedsInput)
                })
                .count();
            let dirty = info.dirty.unwrap_or(0) as usize;
            let blocked = if dirty > 0 {
                Some(plural(dirty, "uncommitted change"))
            } else if busy > 0 {
                Some(format!("{} still working", plural(busy, "agent")))
            } else if locked(&info.worktree.0) {
                Some("Locked with git worktree lock".into())
            } else {
                None
            };
            let landed = info.stale.contains(&StaleReason::Merged)
                || info.stale.contains(&StaleReason::PullRequestMerged);
            let mut warnings = Vec::new();
            if info.unpushed > 0 && !landed {
                warnings.push(format!(
                    "{} on no remote branch",
                    plural(info.unpushed as usize, "commit")
                ));
            }
            if !live.is_empty() {
                warnings.push(format!("{} will be closed", plural(live.len(), "session")));
            }
            CleanupCandidate {
                preselect: blocked.is_none() && (landed || info.unpushed == 0),
                info: info.clone(),
                blocked,
                warnings,
            }
        })
        .collect()
}

/// Removes one worktree; resolves true once it went.
pub type RemoveFn = Rc<dyn Fn(&str, &mut App) -> Task<bool>>;

/// `cleanUpWorktrees`: removes the chosen worktrees one after another
/// (the store's `remove_worktree`: no force, so git still refuses a dirty
/// one; its sessions close only after it went). Failures are reported
/// there; one summary toast for the rest.
pub fn clean_up_worktrees(host: &str, worktrees: Vec<String>, cx: &mut App) -> Task<usize> {
    let store = AppState::global(cx).store.clone();
    let h = host.to_owned();
    let remove: RemoveFn =
        Rc::new(move |w, cx| store.update(cx, |s, cx| s.remove_worktree(&h, w, false, true, cx)));
    clean_up_with(host, worktrees, remove, cx)
}

/// [`clean_up_worktrees`] with the removal given (tests).
pub fn clean_up_with(
    host: &str,
    worktrees: Vec<String>,
    remove: RemoveFn,
    cx: &mut App,
) -> Task<usize> {
    let host = host.to_owned();
    cx.spawn(async move |cx| {
        let mut removed = 0;
        for w in worktrees {
            let task = cx.update(|cx| remove(&w, cx));
            if task.await {
                removed += 1;
            }
        }
        if removed > 0 {
            cx.update(|cx| {
                let state = AppState::global(cx).clone();
                let label = state.store.read(cx).host_label(&host);
                state.toaster.info(
                    cx,
                    format!("Removed {} on {label}", plural(removed, "worktree")),
                    DONE_TOAST,
                );
            });
        }
        removed
    })
}

/// The Clean up dialog's review of a repo (`fetch` and `review`).
pub fn review_repo(host: &str, repo: &str, cx: &mut App) -> Task<Result<RepoLifecycle, String>> {
    let call = git_models(cx)
        .lifecycle
        .read(cx)
        .api()
        .lifecycle(host, repo, true, true);
    cx.spawn(async move |_| call.await.map_err(|e| e.message))
}

// ── The sidebar's entry points (`views/sidebar/stubs.rs`) ──────────────

/// `useLifecycleSupported` for a host: [`Lifecycle::supported`] (true
/// until a daemon answered `unsupported`).
pub fn supported(host: &str, cx: &App) -> bool {
    try_git_models(cx).is_none_or(|m| m.lifecycle.read(cx).supported(host, cx))
}

/// A worktree's position against its project's default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    /// The branch it is compared with (`life.base`).
    pub base: Option<String>,
    pub ahead: u64,
    pub behind: u64,
}

/// `useWorktreeLifecycle` as the sidebar shows it (None until the repo's
/// lifecycle came, see [`watch_repo`]).
pub fn position(host: &str, repo: &str, worktree: &str, cx: &App) -> Option<Position> {
    let models = try_git_models(cx)?;
    let life = models.lifecycle.read(cx);
    let (base, info) = life.worktree(host, repo, worktree)?;
    Some(Position {
        base: base.map(str::to_owned),
        ahead: info.ahead,
        behind: info.behind,
    })
}

/// `useRepoLifecycle`: keeps a repo's lifecycle fresh (see
/// [`RepoLifecycleWatch`]; it polls only while the host is connected).
/// Idempotent: call it while the repo shows; [`unwatch_repo`] stops it.
pub fn watch_repo(host: &str, repo: &str, cx: &mut App) {
    let lifecycle = git_models(cx).lifecycle;
    let k = wt_key(host, repo);
    if lifecycle.read(cx).watches.contains_key(&k) {
        return;
    }
    let watch = RepoLifecycleWatch::new(host, repo, cx);
    lifecycle.update(cx, |l, _| {
        l.watches.insert(k, watch);
    });
}

/// Stops [`watch_repo`]'s polling of a repo (it no longer shows).
pub fn unwatch_repo(host: &str, repo: &str, cx: &mut App) {
    if let Some(m) = try_git_models(cx) {
        m.lifecycle.update(cx, |l, _| {
            l.watches.remove(&wt_key(host, repo));
        });
    }
}

/// `useStaleCount`: [`Lifecycle::stale_count`] (0 before any lifecycle).
pub fn stale_count(host: &str, repo: &str, cx: &App) -> usize {
    let (Some(m), Some(state)) = (try_git_models(cx), AppState::try_global(cx)) else {
        return 0;
    };
    m.lifecycle
        .read(cx)
        .stale_count(host, repo, state.store.read(cx))
}

/// "Clean up worktrees…": opens the Clean up dialog on a repo.
pub fn open_cleanup(host: &str, repo: &str, cx: &mut App) {
    git_models(cx)
        .lifecycle
        .update(cx, |l, cx| l.open_cleanup(host, repo, cx));
}

/// The lifecycle entity (created on first use).
pub fn lifecycle(cx: &mut App) -> Entity<Lifecycle> {
    git_models(cx).lifecycle
}

#[cfg(test)]
pub(crate) mod tests;
