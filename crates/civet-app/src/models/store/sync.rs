//! Loading the daemon's state: repos, worktrees, panes, pull requests.
//!
//! git (via civetd) is the source of truth for worktrees; the store
//! converges to it:
//! - one `list_worktrees` per repo at a time; requests that arrive meanwhile
//!   collapse into one trailing re-list (events come in bursts);
//! - every create / remove this client applies bumps the repo's epoch, and a
//!   list requested before the bump is dropped and re-listed. Why: a slow
//!   list taken before `git worktree add` finished would otherwise land
//!   after the new row and wipe it (and its selection) again.
//!
//! Pull requests: `gh pr list` on the host, at most once a minute per repo,
//! after worktree re-lists and on a timer. Failures (no gh, not logged in,
//! not a GitHub repo, older daemon) leave rows without a PR.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use civet_proto::{AgentStatus, PaneId, PullRequestInfo, RepoId, WorktreeInfo};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{Context, Task};

use super::{Pane, Store, Tab, is_folder_repo, on_host, ws_key, wt_key};

/// How often a repo's pull requests are re-listed at most.
pub const PR_REFRESH: Duration = Duration::from_secs(60);

/// A worktree re-list in flight (`wtRefreshing`).
#[derive(Debug)]
pub(super) struct Refreshing {
    again: bool,
    done: Shared<Task<()>>,
}

fn same_worktree(a: &WorktreeInfo, b: &WorktreeInfo) -> bool {
    a.id == b.id
        && a.path == b.path
        && a.branch == b.branch
        && a.head == b.head
        && a.is_main == b.is_main
        && a.locked == b.locked
}

impl Store {
    /// `refreshHost`: repos (then their worktrees) and panes.
    pub fn refresh_host(&mut self, host_id: String, cx: &mut Context<Self>) -> Task<()> {
        let repos = self.refresh_repos_inner(host_id.clone(), cx);
        let panes = self.refresh_panes(host_id.clone(), cx);
        cx.spawn(async move |this, cx| {
            let (r, p) = futures::join!(repos, panes);
            if let Err(err) = r.and(p) {
                let _ = this.update(cx, |s, cx| {
                    s.toaster
                        .error(cx, format!("Could not load {host_id}"), &err)
                });
            }
        })
    }

    /// `refreshRepos` (errors logged).
    pub fn refresh_repos(&mut self, host_id: String, cx: &mut Context<Self>) -> Task<()> {
        let t = self.refresh_repos_inner(host_id.clone(), cx);
        cx.spawn(async move |_, _| {
            if let Err(err) = t.await {
                tracing::warn!(host = %host_id, error = %err, "list_repos");
            }
        })
    }

    fn refresh_repos_inner(
        &mut self,
        host_id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), civet_client::error::CmdError>> {
        let generation = self.sync.repos_gen.get(&host_id).copied().unwrap_or(0);
        let h = host_id.clone();
        let list = self
            .client
            .call(move |m| async move { m.list_repos(&h).await });
        cx.spawn(async move |this, cx| {
            let repos = list.await?;
            let tasks = this
                .update(cx, |s, cx| {
                    // Why: a list taken before Stop tracking would bring the
                    // project back.
                    if s.sync.repos_gen.get(&host_id).copied().unwrap_or(0) != generation {
                        return Vec::new();
                    }
                    let ids: Vec<String> = repos.iter().map(|r| r.repo.id.0.clone()).collect();
                    s.repos.insert(host_id.clone(), repos);
                    cx.notify();
                    ids.into_iter()
                        .map(|r| s.refresh_worktrees(host_id.clone(), r, cx))
                        .collect()
                })
                .map_err(super::gone)?;
            futures::future::join_all(tasks).await;
            Ok(())
        })
    }

    pub(super) fn bump_worktree_epoch(&mut self, host_id: &str, repo: &str) {
        *self.sync.wt_epoch.entry(wt_key(host_id, repo)).or_default() += 1;
    }

    /// Still in the host's projects (Stop tracking may land mid-refresh)?
    fn tracked(&self, host_id: &str, repo: &str) -> bool {
        self.repos
            .get(host_id)
            .is_none_or(|list| list.iter().any(|r| r.repo.id.0 == repo))
    }

    /// `refreshWorktrees`: re-lists a repo's worktrees (coalesced, newest
    /// wins; see the module docs). Resolves when the list is applied.
    pub fn refresh_worktrees(
        &mut self,
        host_id: String,
        repo: String,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let k = wt_key(&host_id, &repo);
        if let Some(running) = self.sync.wt_refreshing.get_mut(&k) {
            running.again = true;
            let done = running.done.clone();
            return cx.spawn(async move |_, _| done.await);
        }
        let key = k.clone();
        let task = cx.spawn(async move |this, cx| {
            let result: Result<(), civet_client::error::CmdError> = async {
                loop {
                    let next = this
                        .update(cx, |s, _| {
                            let entry = s.sync.wt_refreshing.get_mut(&key)?;
                            if !entry.again {
                                return None;
                            }
                            entry.again = false;
                            if !s.tracked(&host_id, &repo) {
                                return None;
                            }
                            let epoch = s.sync.wt_epoch.get(&key).copied().unwrap_or(0);
                            let (h, r) = (host_id.clone(), repo.clone());
                            let list = s.client.call(move |m| async move {
                                m.list_worktrees(&h, RepoId(r)).await
                            });
                            Some((epoch, list))
                        })
                        .map_err(super::gone)?;
                    let Some((epoch, list)) = next else { break };
                    let list = list.await?;
                    let stop = this
                        .update(cx, |s, cx| {
                            if !s.tracked(&host_id, &repo) {
                                return true;
                            }
                            if s.sync.wt_epoch.get(&key).copied().unwrap_or(0) != epoch {
                                if let Some(e) = s.sync.wt_refreshing.get_mut(&key) {
                                    e.again = true;
                                }
                            } else {
                                s.apply_worktree_list(&host_id, &repo, list, cx);
                            }
                            false
                        })
                        .map_err(super::gone)?;
                    if stop {
                        return Ok(());
                    }
                }
                let _ = this.update(cx, |s, cx| s.refresh_pull_requests(&host_id, &repo, cx));
                Ok(())
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                s.sync.wt_refreshing.remove(&key);
                // A project untracked meanwhile has nothing left to list.
                if let Err(err) = result
                    && s.tracked(&host_id, &repo)
                {
                    s.toaster
                        .error(cx, format!("Could not list worktrees of {repo}"), &err);
                }
            });
        });
        let done = task.shared();
        self.sync.wt_refreshing.insert(
            k,
            Refreshing {
                again: true,
                done: done.clone(),
            },
        );
        cx.spawn(async move |_, _| done.await)
    }

    /// `applyWorktreeList`: replaces a repo's worktrees with git's list.
    /// Worktrees that are gone lose their tabs, unread badge and MRU entry,
    /// and if one was selected the selection moves to the repo's main
    /// worktree. Their panes keep running on the host.
    pub fn apply_worktree_list(
        &mut self,
        host_id: &str,
        repo: &str,
        list: Vec<WorktreeInfo>,
        cx: &mut Context<Self>,
    ) {
        let k = wt_key(host_id, repo);
        let prev = self.worktrees.get(&k).cloned().unwrap_or_default();
        if prev.len() == list.len() && prev.iter().zip(&list).all(|(a, b)| same_worktree(a, b)) {
            return;
        }
        let ids: HashSet<&str> = list.iter().map(|w| w.id.0.as_str()).collect();
        let gone: HashSet<String> = prev
            .iter()
            .filter(|w| !ids.contains(w.id.0.as_str()))
            .map(|w| ws_key(host_id, &w.id.0))
            .collect();
        for key in &gone {
            self.workspaces.remove(key);
            self.unread.remove(key);
        }
        self.mru.retain(|key| !gone.contains(key));
        if !gone.is_empty() {
            self.save_browser_tabs(cx);
        }
        let main = list.iter().find(|w| w.is_main).map(|w| w.id.0.clone());
        self.worktrees.insert(k, list);
        cx.notify();
        if let Some(key) = self.active_key()
            && gone.contains(&key)
        {
            match main {
                Some(main) => self.select_worktree(host_id, &main, cx),
                None => self.active = None,
            }
        }
    }

    /// `applyCreatedWorktree`: a worktree this client just created shows at
    /// once, then the repo is re-listed (upserted by id: WorktreesChanged
    /// may already have added it).
    pub fn apply_created_worktree(
        &mut self,
        host_id: &str,
        wt: WorktreeInfo,
        cx: &mut Context<Self>,
    ) {
        let repo = wt.repo.0.clone();
        self.bump_worktree_epoch(host_id, &repo);
        let list = self.worktrees.entry(wt_key(host_id, &repo)).or_default();
        if !list.iter().any(|w| w.id == wt.id) {
            list.push(wt);
        }
        cx.notify();
        self.refresh_worktrees(host_id.to_owned(), repo, cx)
            .detach();
    }

    /// `resyncWorktrees`: re-lists every repo of every connected host. Why:
    /// on an older civetd only Civet's own changes produce WorktreesChanged.
    pub fn resync_worktrees(&mut self, cx: &mut Context<Self>) {
        for (host, repo) in self.connected_repos() {
            self.refresh_worktrees(host, repo, cx).detach();
        }
    }

    fn connected_repos(&self) -> Vec<(String, String)> {
        self.hosts
            .values()
            .filter(|h| h.connected())
            .flat_map(|h| {
                self.repos
                    .get(&h.host_id)
                    .into_iter()
                    .flatten()
                    .map(|r| (h.host_id.clone(), r.repo.id.0.clone()))
            })
            .collect()
    }

    /// `refreshPullRequests`: at most once a minute per repo; not for
    /// folder projects.
    pub fn refresh_pull_requests(&mut self, host_id: &str, repo: &str, cx: &mut Context<Self>) {
        if is_folder_repo(self.repo(host_id, repo)) {
            return;
        }
        let k = wt_key(host_id, repo);
        let now = Instant::now();
        if self
            .sync
            .pr_fetched
            .get(&k)
            .is_some_and(|t| now.duration_since(*t) < PR_REFRESH)
        {
            return;
        }
        self.sync.pr_fetched.insert(k.clone(), now);
        let (h, r) = (host_id.to_owned(), repo.to_owned());
        let list = self
            .client
            .call(move |m| async move { m.list_pull_requests(&h, RepoId(r)).await });
        let (host_id, repo) = (host_id.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| match list.await {
            Ok(list) => {
                let mut by_branch: HashMap<String, PullRequestInfo> = HashMap::new();
                for pr in list {
                    // Newest first.
                    by_branch.entry(pr.branch.clone()).or_insert(pr);
                }
                let _ = this.update(cx, |s, cx| {
                    if s.pull_requests.get(&k) != Some(&by_branch) {
                        s.pull_requests.insert(k, by_branch);
                        cx.notify();
                    }
                });
            }
            Err(err) => tracing::debug!("list_pull_requests {repo} on {host_id}: {err}"),
        })
        .detach();
    }

    pub(super) fn resync_pull_requests(&mut self, cx: &mut Context<Self>) {
        for (host, repo) in self.connected_repos() {
            self.refresh_pull_requests(&host, &repo, cx);
        }
    }

    /// `openPullRequest`: in the browser. Only
    /// `https://<host>/<owner>/<repo>/pull/<number>`, the check the Tauri
    /// app's `open_pull_request` made: the URL comes from `gh` on the host.
    pub fn open_pull_request(&mut self, pr: &PullRequestInfo, cx: &mut Context<Self>) {
        if civet_client::open::is_pull_request_url(&pr.url) {
            cx.open_url(&pr.url);
        } else {
            self.toaster.error(
                cx,
                format!("Could not open PR #{}", pr.number),
                &"not a pull request URL",
            );
        }
    }

    /// `refreshPanes`: the host's panes (keeping session prompts); layout
    /// leaves of panes that no longer exist are dropped.
    pub(super) fn refresh_panes(
        &mut self,
        host_id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), civet_client::error::CmdError>> {
        let h = host_id.clone();
        let list = self
            .client
            .call(move |m| async move { m.list_panes(&h).await });
        cx.spawn(async move |this, cx| {
            let list = list.await?;
            this.update(cx, |s, cx| s.apply_pane_list(&host_id, list, cx))
                .map_err(super::gone)
        })
    }

    /// The second half of `refreshPanes`, given the list.
    pub fn apply_pane_list(
        &mut self,
        host_id: &str,
        list: Vec<civet_proto::PaneInfo>,
        cx: &mut Context<Self>,
    ) {
        let prev = self.panes.remove(host_id).unwrap_or_default();
        let map: BTreeMap<PaneId, Pane> = list
            .into_iter()
            .map(|p| {
                let prompt = prev.get(&p.id).and_then(|old| old.prompt.clone());
                (p.id, Pane { info: p, prompt })
            })
            .collect();
        let stale: Vec<PaneId> = self
            .workspaces
            .iter()
            .filter(|(k, _)| on_host(k, host_id))
            .flat_map(|(_, ws)| ws.tabs.iter().flat_map(|t| t.panes()))
            .filter(|p| match (map.get(p), prev.get(p)) {
                (None, _) => true,
                // Another pane took the id of a chat that is gone.
                (Some(new), Some(old)) => old.is_chat() && new.created_at_ms != old.created_at_ms,
                (Some(_), None) => false,
            })
            .collect();
        // Before the removals: they forget the prefs of panes not listed.
        self.panes.insert(host_id.to_owned(), map);
        for pane in stale {
            let reused = self.pane(host_id, pane).cloned();
            self.remove_pane_everywhere(host_id, pane, cx);
            if let (Some(p), Some(m)) = (reused, self.panes.get_mut(host_id)) {
                m.insert(pane, p);
            }
        }
        let gone: Vec<PaneId> = self
            .workspaces
            .values()
            .flat_map(|w| w.tabs.iter().filter_map(Tab::as_server))
            .filter(|t| t.host_id == host_id && self.pane(host_id, t.pane).is_none())
            .map(|t| t.pane)
            .collect();
        self.drop_server_tabs(|t| t.host_id == host_id && gone.contains(&t.pane), cx);
        self.prune_thread_prefs(host_id, cx);
        cx.notify();
    }

    /// `dropHostPanes`: the host's daemon restarted, none of its terminals
    /// exist any more. Drops them and their tab leaves now (file tabs stay).
    /// Chats come back with their id and start time, so they stay, with
    /// their tabs and prefs, until the new list says otherwise.
    /// Why: a new daemon numbers its panes from 1 again, so a leftover leaf
    /// would claim the next new pane with the same id.
    pub(super) fn drop_host_panes(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let mut chats = self.panes.remove(host_id).unwrap_or_default();
        let mut stale: HashSet<PaneId> = chats.keys().copied().collect();
        chats.retain(|_, p| p.is_chat());
        stale.retain(|p| !chats.contains_key(p));
        self.panes.insert(host_id.to_owned(), chats.clone());
        for (key, ws) in &self.workspaces {
            if on_host(key, host_id) {
                let tabs = ws.tabs.iter().flat_map(|t| t.panes());
                stale.extend(tabs.filter(|p| !chats.contains_key(p)));
            }
        }
        for pane in stale {
            self.remove_pane_everywhere(host_id, pane, cx);
        }
        self.sync.setup_panes.retain(|k, _| !on_host(k, host_id));
        self.prune_thread_prefs(host_id, cx);
        cx.notify();
    }

    /// `livePaneCount`: the panes a daemon restart would end, as the UI
    /// knows them, else the bootstrap's count.
    pub fn live_pane_count(&self, host_id: &str) -> usize {
        match self.panes.get(host_id) {
            // A chat at rest loses nothing in a restart.
            Some(m) => m
                .values()
                .filter(|p| {
                    !p.is_chat()
                        || matches!(p.status, AgentStatus::Running | AgentStatus::NeedsInput)
                })
                .count(),
            None => self
                .hosts
                .get(host_id)
                .and_then(|h| h.upgrade.as_ref())
                .map_or(0, |u| u.live_panes as usize),
        }
    }

    /// `upgradeSummary`: "civetd v0.1.1 running · v0.1.2 available · 3 live
    /// panes".
    pub fn upgrade_summary(&self, host_id: &str) -> Option<String> {
        let u = self.hosts.get(host_id)?.upgrade.as_ref()?;
        let n = self.live_pane_count(host_id);
        Some(format!(
            "civetd v{} running · v{} available · {n} live pane{}",
            u.running_version,
            u.available_version,
            if n == 1 { "" } else { "s" }
        ))
    }

    /// `announceUpgrade`: one toast per host and version pair (the banner
    /// and the host popover keep the action).
    pub(super) fn announce_upgrade(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let Some(h) = self.hosts.get(host_id) else {
            return;
        };
        let Some(u) = &h.upgrade else { return };
        let key = format!("{host_id}\0{}\0{}", u.running_version, u.available_version);
        if !self.sync.announced_upgrades.insert(key) {
            return;
        }
        let title = format!(
            "civetd v{} is available on {}",
            u.available_version, h.label
        );
        let body = format!(
            "v{} keeps running because it has live panes. Restart the daemon when convenient (from the banner or the host menu).",
            u.running_version
        );
        self.toaster.push(
            cx,
            crate::models::toasts::NewToast::info(title).body(body),
            Some(Duration::from_millis(9000)),
        );
    }
}
