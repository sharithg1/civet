//! Selecting worktrees, their tabs (panes, files, diffs, previews), splits
//! and closing panes.

use std::rc::Rc;

use civet_client::error::CmdError;
use civet_proto::{AgentStatus, KillSignal, PaneId, PaneInfo, SpawnPaneRequest, WorktreeId};
use gpui::{Context, Task};

use super::{
    BrowserTab, DEFAULT_SPAWN_SIZE, DiffTarget, FileTab, PaneTab, ServerTab, Store, Tab, TabId,
    Workspace, gone, is_workspace_repo, on_host, surviving_active, ws_key, wt_key,
};
use crate::logic::pane_tree::{SplitDirection, leaf, split_leaf};
use crate::logic::servers::ServerKind;
use crate::logic::working_set::Section;
use crate::logic::worktree_view::now_ms;
use crate::models::layout::{ConfirmRequest, WorktreeRef};

/// How many worktrees the MRU keeps.
pub const MRU_MAX: usize = 50;

/// `path` is `root` or inside it (worktree-relative paths).
fn is_under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_busy_agent(p: Option<&super::Pane>) -> bool {
    p.is_some_and(|p| {
        !p.exited && matches!(p.status, AgentStatus::Running | AgentStatus::NeedsInput)
    })
}

impl Store {
    /// `selectWorktree`: reveals it in the sidebar, clears its unread
    /// badge, stamps `seen` (and the one left), moves it to the front of
    /// the MRU, closes the switcher and the stats view. On a first visit a
    /// tab opens for every pane already running there.
    pub fn select_worktree(&mut self, host_id: &str, worktree: &str, cx: &mut Context<Self>) {
        self.note_worktree_interaction(host_id, worktree, cx);
        self.select_worktree_as(host_id, worktree, true, cx);
        self.leave_new_thread(&ws_key(host_id, worktree), cx);
    }

    /// A tab of worktree `key` was brought to the front: if that worktree
    /// shows, the New thread page over it closes (its draft stays).
    fn leave_new_thread(&self, key: &str, cx: &mut Context<Self>) {
        if self.active_key().as_deref() == Some(key) {
            self.layout.update(cx, |l, cx| l.set_new_thread(None, cx));
        }
    }

    /// [`Self::select_worktree`] without stamping an interaction or opening
    /// "Other projects": a selection the app made (on connect).
    pub fn show_worktree(&mut self, host_id: &str, worktree: &str, cx: &mut Context<Self>) {
        self.select_worktree_as(host_id, worktree, false, cx);
    }

    fn select_worktree_as(
        &mut self,
        host_id: &str,
        worktree: &str,
        user: bool,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        self.reveal_worktree(host_id, worktree, user, cx);
        self.unread.remove(&key);
        let now = now_ms();
        if let Some(prev) = self.active_key()
            && prev != key
        {
            self.seen.insert(prev, now);
        }
        self.seen.insert(key.clone(), now);
        self.mru.retain(|k| k != &key);
        self.mru.insert(0, key.clone());
        self.mru.truncate(MRU_MAX);
        self.active = Some(WorktreeRef {
            host_id: host_id.to_owned(),
            worktree: worktree.to_owned(),
        });
        self.layout.update(cx, |l, cx| {
            l.set_switcher_open(false, cx);
            l.set_stats_open(false, cx);
        });
        cx.notify();

        // Browser tabs restored at launch, and the live thread's servers,
        // don't count: the panes still
        // need their tabs.
        if self.workspaces.get(&key).is_none_or(|w| {
            w.tabs
                .iter()
                .all(|t| matches!(t, Tab::Browser(_) | Tab::Server(_)))
        }) {
            let panes: Vec<PaneId> = self
                .panes_of_worktree(host_id, worktree)
                .iter()
                .map(|p| p.id)
                .collect();
            for p in panes {
                self.open_pane_in_tab(host_id, worktree, p, false, cx);
            }
            // Restored browser tabs go after the pane tabs.
            if let Some(w) = self.workspaces.get_mut(&key) {
                w.tabs
                    .sort_by_key(|t| matches!(t, Tab::Browser(_) | Tab::Server(_)));
            }
            let first = self.workspaces.get(&key).and_then(|w| {
                w.tabs
                    .iter()
                    .find(|t| t.as_panes().is_some())
                    .or(w.tabs.first())
                    .map(Tab::id)
            });
            if let Some(first) = first {
                self.update_workspace(&key, |w| w.active_tab = Some(first), cx);
            }
        }
    }

    /// Expands the sidebar host and project holding a worktree, and the
    /// host's "Other projects" group when the project is in it (`other`).
    fn reveal_worktree(
        &mut self,
        host_id: &str,
        worktree: &str,
        other: bool,
        cx: &mut Context<Self>,
    ) {
        let repo = self
            .worktree_info(host_id, worktree)
            .filter(|(r, _)| !is_workspace_repo(Some(r)))
            .map(|(r, _)| r.repo.id.0.clone());
        let repo_key = repo.as_ref().map(|r| wt_key(host_id, r));
        let p = self.prefs.read(cx).get();
        let host_collapsed = p.collapsed_hosts.get(host_id).copied().unwrap_or(false);
        let section = repo
            .as_ref()
            .map(|r| self.project_section(host_id, r, p, now_ms()));
        let repo_collapsed = repo
            .as_ref()
            .zip(section)
            .is_some_and(|(r, s)| self.repo_collapsed_in(host_id, r, s, p));
        let in_closed_other = other
            && !p.open_other_projects.contains_key(host_id)
            && section == Some(Section::Other);
        if host_collapsed || repo_collapsed || in_closed_other {
            let host_id = host_id.to_owned();
            self.prefs.update(cx, |p, cx| {
                p.update(cx, |v| {
                    v.collapsed_hosts.remove(&host_id);
                    if let Some(k) = repo_key.as_ref().filter(|_| repo_collapsed) {
                        // Open by hand only where the default is collapsed.
                        if section == Some(Section::Other) {
                            super::working_set::set_collapsed(v, k, false);
                        } else {
                            v.collapsed_repos.remove(k);
                        }
                    }
                    if in_closed_other {
                        v.open_other_projects.insert(host_id.clone(), true);
                    }
                })
            });
        }
    }

    /// `findTabOfPane`: (wsKey, tab) of the tab holding a pane.
    pub fn find_tab_of_pane(&self, host_id: &str, pane: PaneId) -> Option<(String, &PaneTab)> {
        self.workspaces
            .iter()
            .filter(|(k, _)| on_host(k, host_id))
            .find_map(|(k, ws)| {
                ws.tabs
                    .iter()
                    .filter_map(Tab::as_panes)
                    .find(|t| t.root.contains(pane))
                    .map(|t| (k.clone(), t))
            })
    }

    /// `openPaneInTab`: activates the pane's tab (`activate`), else opens
    /// a tab for it (active unless `activate` is false and one is).
    pub fn open_pane_in_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        pane: PaneId,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        if activate {
            self.leave_new_thread(&ws_key(host_id, worktree), cx);
        }
        if let Some((key, tab)) = self.find_tab_of_pane(host_id, pane) {
            if activate {
                let id = tab.id;
                self.update_workspace(&key, |w| w.active_tab = Some(id), cx);
            }
            return;
        }
        let id = self.next_tab_id();
        self.update_workspace(
            &ws_key(host_id, worktree),
            |w| {
                w.tabs.push(Tab::Panes(PaneTab {
                    id,
                    root: leaf(pane),
                    focused: pane,
                }));
                if activate || w.active_tab.is_none() {
                    w.active_tab = Some(id);
                }
            },
            cx,
        );
    }

    /// `openViewTab`: a tab already showing it is activated (and pinned
    /// unless `preview`); else a preview replaces the worktree's preview
    /// tab, anything else is inserted right after the active tab.
    fn open_view_tab(
        &mut self,
        key: &str,
        matches: impl Fn(&FileTab) -> bool,
        path: String,
        diff: Option<DiffTarget>,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        self.leave_new_thread(key, cx);
        let id = self.next_tab_id();
        self.update_workspace(
            key,
            |w| {
                if let Some(existing) = w
                    .tabs
                    .iter_mut()
                    .filter_map(|t| match t {
                        Tab::File(f) if matches(f) => Some(f),
                        _ => None,
                    })
                    .next()
                {
                    if !preview {
                        existing.preview = false;
                    }
                    w.active_tab = Some(existing.id);
                    return;
                }
                let opened = Tab::File(FileTab {
                    id,
                    path,
                    diff,
                    preview,
                });
                let old = preview
                    .then(|| {
                        w.tabs
                            .iter()
                            .position(|t| t.as_file().is_some_and(|f| f.preview))
                    })
                    .flatten();
                match old {
                    Some(i) => w.tabs[i] = opened,
                    None => {
                        let at = w
                            .tabs
                            .iter()
                            .position(|t| Some(t.id()) == w.active_tab)
                            .map_or(w.tabs.len(), |i| i + 1);
                        w.tabs.insert(at, opened);
                    }
                }
                w.active_tab = Some(id);
            },
            cx,
        );
    }

    /// `openFileTab`.
    pub fn open_file_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        path: &str,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        let p = path.to_owned();
        self.open_view_tab(
            &ws_key(host_id, worktree),
            move |t| t.path == p && t.diff.is_none(),
            path.to_owned(),
            None,
            preview,
            cx,
        );
    }

    /// `openDiffTab`: one per file and side.
    pub fn open_diff_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        path: &str,
        diff: DiffTarget,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        let (p, side) = (path.to_owned(), diff.side);
        self.open_view_tab(
            &ws_key(host_id, worktree),
            move |t| t.path == p && t.diff.as_ref().is_some_and(|d| d.side == side),
            path.to_owned(),
            Some(diff),
            preview,
            cx,
        );
    }

    /// A browser tab showing `url`, right after the active tab, activated.
    /// A worktree being removed gets none.
    pub fn open_browser_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        if self.is_removing(host_id, worktree) {
            return None;
        }
        let id = self.next_tab_id();
        let tab = Tab::Browser(BrowserTab::new(id, url));
        self.update_workspace(
            &ws_key(host_id, worktree),
            |w| {
                let at = w
                    .tabs
                    .iter()
                    .position(|t| Some(t.id()) == w.active_tab)
                    .map_or(w.tabs.len(), |i| i + 1);
                w.tabs.insert(at, tab);
                w.active_tab = Some(id);
            },
            cx,
        );
        Some(id)
    }

    /// A page reports where it is and its title (its view's navigation
    /// events); the tab strip follows. Unknown tabs are ignored.
    pub fn set_browser_page(
        &mut self,
        tab: TabId,
        page_url: Option<String>,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_of_browser_tab(tab) else {
            return;
        };
        let unchanged = self.workspaces[&key]
            .tab(tab)
            .and_then(Tab::as_browser)
            .is_some_and(|b| b.page_url == page_url && b.title == title);
        if unchanged {
            return;
        }
        self.update_workspace(
            &key,
            |w| {
                if let Some(Tab::Browser(b)) = w.tabs.iter_mut().find(|t| t.id() == tab) {
                    b.page_url = page_url;
                    b.title = title;
                }
            },
            cx,
        );
    }

    /// Sends a browser tab to `url` (its view loads it) and activates it.
    pub fn navigate_browser_tab(&mut self, tab: TabId, url: &str, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_of_browser_tab(tab) else {
            return;
        };
        self.update_workspace(
            &key,
            |w| {
                if let Some(Tab::Browser(b)) = w.tabs.iter_mut().find(|t| t.id() == tab) {
                    b.url = url.to_owned();
                    b.load_seq += 1;
                    // The caller made `url` reachable.
                    b.needs_forward = false;
                }
                w.active_tab = Some(tab);
            },
            cx,
        );
        self.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
    }

    /// Opens `url` in the worktree's browser tab already on its origin
    /// (activated, and sent to `url` unless it shows it already), else in a
    /// new browser tab. The tab, or None for a worktree being removed.
    pub fn open_or_reuse_browser_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let key = ws_key(host_id, worktree);
        let existing = self.workspaces.get(&key).and_then(|w| {
            let tabs: Vec<(TabId, &str)> = w
                .tabs
                .iter()
                .filter_map(Tab::as_browser)
                .map(|b| (b.id, b.current_url()))
                .collect();
            crate::logic::browser::tab_on_same_origin(&tabs, url)
                .map(|id| (id, w.tab(id).and_then(Tab::as_browser).cloned()))
        });
        match existing {
            Some((id, Some(b))) => {
                if crate::logic::browser::same_page(b.current_url(), url) {
                    // `url` is reachable now (`Ports::open_in_civet`).
                    self.browser_tab_forwarded(id, cx);
                    self.activate_tab(&key, id, cx);
                } else {
                    self.navigate_browser_tab(id, url, cx);
                }
                Some(id)
            }
            _ => self.open_browser_tab(host_id, worktree, url, cx),
        }
    }

    /// A new browser tab on `url` in the worktree of browser tab `tab`
    /// (its page opened a window), right after the active tab.
    pub fn open_browser_tab_beside(
        &mut self,
        tab: TabId,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let key = self.workspace_of_browser_tab(tab)?;
        let (host, worktree) = super::split_key(&key);
        let (host, worktree) = (host.to_owned(), worktree.to_owned());
        self.open_browser_tab(&host, &worktree, url, cx)
    }

    /// The tab of the live thread's Backend or UI, showing `pane` of
    /// `pane_host`: the one it has (a restarted server's new pane), else a
    /// new one at the end.
    pub fn show_server_tab(
        &mut self,
        key: &str,
        kind: ServerKind,
        pane_host: &str,
        pane: PaneId,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        self.closed_servers
            .retain(|(h, p)| !(h == pane_host && *p == pane));
        let new = self.next_tab_id();
        self.update_workspace(
            key,
            |w| {
                let have = w.tabs.iter_mut().find_map(|t| match t {
                    Tab::Server(s) if s.kind == kind => Some(s),
                    _ => None,
                });
                let id = match have {
                    Some(s) => {
                        s.host_id = pane_host.to_owned();
                        s.pane = pane;
                        s.id
                    }
                    None => {
                        w.tabs.push(Tab::Server(ServerTab {
                            id: new,
                            kind,
                            host_id: pane_host.to_owned(),
                            pane,
                        }));
                        new
                    }
                };
                if activate {
                    w.active_tab = Some(id);
                }
            },
            cx,
        );
        if activate {
            self.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
        }
    }

    /// Closes the server tabs `gone` picks, in every worktree.
    pub fn drop_server_tabs(&mut self, gone: impl Fn(&ServerTab) -> bool, cx: &mut Context<Self>) {
        let keys: Vec<String> = self
            .workspaces
            .iter()
            .filter(|(_, w)| w.tabs.iter().filter_map(Tab::as_server).any(&gone))
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.update_workspace(
                &key,
                |w| {
                    let before = std::mem::take(&mut w.tabs);
                    w.tabs = before
                        .iter()
                        .filter(|t| !t.as_server().is_some_and(&gone))
                        .cloned()
                        .collect();
                    w.active_tab = surviving_active(&before, &w.tabs, w.active_tab);
                },
                cx,
            );
        }
    }

    /// The wsKey of the workspace holding browser tab `tab`.
    pub(crate) fn workspace_of_browser_tab(&self, tab: TabId) -> Option<String> {
        self.workspaces
            .iter()
            .find(|(_, w)| w.tab(tab).is_some_and(|t| t.as_browser().is_some()))
            .map(|(k, _)| k.clone())
    }

    /// `pinTab`: the next single-click open no longer replaces it.
    pub fn pin_tab(&mut self, key: &str, tab: TabId, cx: &mut Context<Self>) {
        self.update_workspace(
            key,
            |w| {
                for t in &mut w.tabs {
                    if let Tab::File(f) = t
                        && f.id == tab
                    {
                        f.preview = false;
                    }
                }
            },
            cx,
        );
    }

    /// `retargetFileTabs`: file tabs (not diffs) of `from` and anything
    /// under it now show the file at `to` (a rename / move).
    pub fn retarget_file_tabs(
        &mut self,
        host_id: &str,
        worktree: &str,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        if !self.workspaces.contains_key(&key) {
            return;
        }
        self.update_workspace(
            &key,
            |w| {
                for t in &mut w.tabs {
                    if let Tab::File(f) = t
                        && f.diff.is_none()
                        && is_under(&f.path, from)
                    {
                        f.path = format!("{to}{}", &f.path[from.len()..]);
                    }
                }
            },
            cx,
        );
    }

    /// `closeFileTabs`: the file tabs (not diffs) of `paths` and anything
    /// under them (deleted in the Files tab).
    pub fn close_file_tabs(
        &mut self,
        host_id: &str,
        worktree: &str,
        paths: &[String],
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        let Some(ws) = self.workspaces.get(&key) else {
            return;
        };
        let tabs: Vec<Tab> = ws
            .tabs
            .iter()
            .filter(|t| {
                !t.as_file()
                    .is_some_and(|f| f.diff.is_none() && paths.iter().any(|p| is_under(&f.path, p)))
            })
            .cloned()
            .collect();
        if tabs.len() == ws.tabs.len() {
            return;
        }
        let active = surviving_active(&ws.tabs, &tabs, ws.active_tab);
        self.update_workspace(
            &key,
            |w| {
                *w = Workspace {
                    tabs,
                    active_tab: active,
                }
            },
            cx,
        );
    }

    /// `revealPane`: jump to a pane from a toast / notification.
    pub fn reveal_pane(
        &mut self,
        host_id: &str,
        worktree: Option<&str>,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) {
        let Some(worktree) = worktree else { return };
        self.select_worktree(host_id, worktree, cx);
        self.open_pane_in_tab(host_id, worktree, pane, true, cx);
        self.focus_pane(host_id, pane, cx);
    }

    /// `activateTab` (closes the stats view).
    pub fn activate_tab(&mut self, key: &str, tab: TabId, cx: &mut Context<Self>) {
        self.leave_new_thread(key, cx);
        self.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
        self.update_workspace(key, |w| w.active_tab = Some(tab), cx);
    }

    /// `moveTab`: reorders a tab (tab-strip drag); `to` is clamped.
    pub fn move_tab(&mut self, key: &str, tab: TabId, to: usize, cx: &mut Context<Self>) {
        self.update_workspace(
            key,
            |w| {
                let Some(from) = w.tabs.iter().position(|t| t.id() == tab) else {
                    return;
                };
                let to = to.min(w.tabs.len().saturating_sub(1));
                if from != to {
                    let t = w.tabs.remove(from);
                    w.tabs.insert(to, t);
                }
            },
            cx,
        );
    }

    /// `focusPane`: the focused leaf of the pane's tab.
    pub fn focus_pane(&mut self, host_id: &str, pane: PaneId, cx: &mut Context<Self>) {
        let Some((key, tab)) = self.find_tab_of_pane(host_id, pane) else {
            return;
        };
        if tab.focused == pane {
            return;
        }
        let id = tab.id;
        self.update_workspace(
            &key,
            |w| {
                for t in &mut w.tabs {
                    if let Tab::Panes(pt) = t
                        && pt.id == id
                    {
                        pt.focused = pane;
                    }
                }
            },
            cx,
        );
    }

    /// `activateTabIndex` (⌥1…⌥9): the n-th tab of the active worktree.
    pub fn activate_tab_index(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(key) = self.active_key() else { return };
        let tab = self
            .workspaces
            .get(&key)
            .and_then(|w| w.tabs.get(i))
            .map(Tab::id);
        if let Some(tab) = tab {
            self.activate_tab(&key, tab, cx);
        }
    }

    /// `spawnShell`: a shell in the worktree (in `cwd`, else its root).
    fn spawn_shell(
        &mut self,
        host_id: &str,
        worktree: &str,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<PaneInfo, CmdError>> {
        let cwd = cwd.or_else(|| self.worktree(host_id, worktree).map(|w| w.path.clone()));
        let req = SpawnPaneRequest {
            worktree: Some(WorktreeId::from(worktree)),
            cwd,
            command: None,
            env: Vec::new(),
            size: DEFAULT_SPAWN_SIZE,
            title: None,
            agent: None,
        };
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.spawn_pane(&h, req).await });
        let host_id = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let pane = call.await?;
            this.update(cx, |s, cx| s.add_pane_snapshot(&host_id, pane.clone(), cx))
                .map_err(gone)?;
            Ok(pane)
        })
    }

    /// `newTerminalTab` (⌘T / ⌥T): a shell tab in the worktree.
    pub fn new_terminal_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.is_removing(host_id, worktree) {
            return Task::ready(());
        }
        let spawn = self.spawn_shell(host_id, worktree, cwd, cx);
        let (host_id, worktree) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let result = spawn.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(pane) => s.open_pane_in_tab(&host_id, &worktree, pane.id, true, cx),
                Err(err) => s.toaster.error(cx, "Could not open a terminal", &err),
            });
        })
    }

    /// `splitFocused` (⌘D / ⇧⌘D): a shell next to the focused pane; on a
    /// file tab, a terminal tab.
    pub fn split_focused(&mut self, dir: SplitDirection, cx: &mut Context<Self>) -> Task<()> {
        let Some(active) = self.active.clone() else {
            return Task::ready(());
        };
        if self.is_removing(&active.host_id, &active.worktree) {
            return Task::ready(());
        }
        let key = ws_key(&active.host_id, &active.worktree);
        let tab = self
            .workspaces
            .get(&key)
            .and_then(Workspace::active)
            .and_then(Tab::as_panes)
            .map(|t| t.id);
        let Some(tab) = tab else {
            return self.new_terminal_tab(&active.host_id, &active.worktree, None, cx);
        };
        let spawn = self.spawn_shell(&active.host_id, &active.worktree, None, cx);
        cx.spawn(async move |this, cx| {
            let result = spawn.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(pane) => s.update_workspace(
                    &key,
                    |w| {
                        for t in &mut w.tabs {
                            if let Tab::Panes(pt) = t
                                && pt.id == tab
                            {
                                pt.root = split_leaf(&pt.root, pt.focused, pane.id, dir);
                                pt.focused = pane.id;
                            }
                        }
                    },
                    cx,
                ),
                Err(err) => s.toaster.error(cx, "Could not split the pane", &err),
            });
        })
    }

    /// `closePanes`: kills panes (hangup), asking first when one is an
    /// agent still working (unless the prefs say not to).
    pub fn close_panes(&mut self, host_id: &str, panes: Vec<PaneId>, cx: &mut Context<Self>) {
        let busy: Vec<PaneId> = panes
            .iter()
            .copied()
            .filter(|p| is_busy_agent(self.pane(host_id, *p)))
            .collect();
        if busy.is_empty() || !self.prefs.read(cx).get().confirm_close_running {
            self.kill_panes(host_id, &panes, cx);
            return;
        }
        let titles: Vec<String> = busy
            .iter()
            .map(|p| {
                self.pane(host_id, *p)
                    .map(|i| i.title.clone())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| format!("pane {}", p.0))
            })
            .collect();
        let host = host_id.to_owned();
        let req = ConfirmRequest {
            title: "Stop running agent?".into(),
            body: format!("{} is still working. Closing ends it.", titles.join(", ")),
            confirm_label: "Close anyway".into(),
            on_confirm: Rc::new(move |_, cx| {
                if let Some(store) = crate::app_state::AppState::try_store(cx) {
                    store.update(cx, |s, cx| s.kill_panes(&host, &panes, cx));
                }
            }),
            focus_cancel: false,
            safe: false,
        };
        self.layout.update(cx, |l, cx| l.set_confirm(Some(req), cx));
    }

    /// Kills panes and drops them (a pane already gone on the daemon is
    /// dropped too).
    pub fn kill_panes(&mut self, host_id: &str, panes: &[PaneId], cx: &mut Context<Self>) {
        for &pane in panes {
            let h = host_id.to_owned();
            let call = self.client.call(move |m| async move {
                m.kill_pane(&h, pane, Some(KillSignal::Hangup)).await
            });
            let host_id = host_id.to_owned();
            cx.spawn(async move |this, cx| {
                let result = call.await;
                let _ = this.update(cx, |s, cx| match result {
                    Ok(()) => s.remove_pane_everywhere(&host_id, pane, cx),
                    Err(e) if e.code == "notFound" => s.remove_pane_everywhere(&host_id, pane, cx),
                    Err(e) => s.toaster.error(cx, "Could not close the pane", &e),
                });
            })
            .detach();
        }
    }

    /// `closeTab`: a pane tab closes its panes; a file tab just closes,
    /// unless it has unsaved edits: then it asks first.
    pub fn close_tab(&mut self, key: &str, tab: TabId, cx: &mut Context<Self>) {
        let host_id = super::split_key(key).0.to_owned();
        let Some(t) = self.workspaces.get(key).and_then(|w| w.tab(tab)) else {
            return;
        };
        match t {
            Tab::Panes(pt) => {
                let leaves = pt.root.leaves();
                self.close_panes(&host_id, leaves, cx);
            }
            Tab::File(f) if f.diff.is_none() && self.is_file_dirty(key, &f.path) => {
                let name = crate::models::files::base_name(&f.path).to_owned();
                let k = key.to_owned();
                let req = ConfirmRequest {
                    title: format!("Discard changes to {name}?"),
                    body: "Your changes to this file are not saved. Closing the tab discards them."
                        .into(),
                    confirm_label: "Discard".into(),
                    on_confirm: Rc::new(move |_, cx| {
                        if let Some(store) = crate::app_state::AppState::try_store(cx) {
                            store.update(cx, |s, cx| s.close_tab_now(&k, tab, cx));
                        }
                    }),
                    focus_cancel: true,
                    safe: false,
                };
                self.layout.update(cx, |l, cx| l.set_confirm(Some(req), cx));
            }
            Tab::File(_) | Tab::Browser(_) | Tab::Server(_) => self.close_tab_now(key, tab, cx),
        }
    }

    /// Whether `path` of worktree `worktree` is open in a file tab (not a
    /// diff).
    pub fn is_file_open(&self, host_id: &str, worktree: &str, path: &str) -> bool {
        self.workspaces
            .get(&ws_key(host_id, worktree))
            .is_some_and(|w| {
                w.tabs
                    .iter()
                    .any(|t| matches!(t, Tab::File(f) if f.diff.is_none() && f.path == path))
            })
    }

    /// Whether the file `path` of worktree `key` (a wsKey) has unsaved
    /// edits.
    pub fn is_file_dirty(&self, key: &str, path: &str) -> bool {
        self.dirty_files.contains(&format!("{key}\0{path}"))
    }

    /// How many files at or under `paths` of a worktree have unsaved
    /// edits.
    pub fn dirty_under(&self, host_id: &str, worktree: &str, paths: &[String]) -> usize {
        let prefix = format!("{}\0", ws_key(host_id, worktree));
        self.dirty_files
            .iter()
            .filter_map(|k| k.strip_prefix(&prefix))
            .filter(|p| paths.iter().any(|root| is_under(p, root)))
            .count()
    }

    /// Marks a file (by `fileKey`) as having unsaved edits or not.
    pub fn set_file_dirty(&mut self, file_key: &str, dirty: bool, cx: &mut Context<Self>) {
        let changed = if dirty {
            self.dirty_files.insert(file_key.to_owned())
        } else {
            self.dirty_files.remove(file_key)
        };
        if changed {
            cx.notify();
        }
    }

    /// Pins the file tab (not a diff) of `path`: an edited file must not be
    /// replaced by the next preview.
    pub fn pin_file_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        let preview = self.workspaces.get(&key).is_some_and(|w| {
            w.tabs.iter().any(|t| {
                t.as_file()
                    .is_some_and(|f| f.preview && f.diff.is_none() && f.path == path)
            })
        });
        if !preview {
            return;
        }
        self.update_workspace(
            &key,
            |w| {
                for t in &mut w.tabs {
                    if let Tab::File(f) = t
                        && f.diff.is_none()
                        && f.path == path
                    {
                        f.preview = false;
                    }
                }
            },
            cx,
        );
    }

    /// Closes a tab without asking (a pane tab's panes stay).
    fn close_tab_now(&mut self, key: &str, tab: TabId, cx: &mut Context<Self>) {
        let server = self
            .workspaces
            .get(key)
            .and_then(|w| w.tab(tab))
            .and_then(Tab::as_server)
            .map(|s| (s.host_id.clone(), s.pane));
        self.closed_servers.extend(server);
        self.update_workspace(
            key,
            |w| {
                let before = std::mem::take(&mut w.tabs);
                let after: Vec<Tab> = before.iter().filter(|t| t.id() != tab).cloned().collect();
                w.active_tab = surviving_active(&before, &after, w.active_tab);
                w.tabs = after;
            },
            cx,
        );
    }

    /// ⌘W: the focused pane of the active tab, or the file / browser tab.
    pub fn close_focused(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.active.clone() else { return };
        let key = ws_key(&a.host_id, &a.worktree);
        let Some(tab) = self.workspaces.get(&key).and_then(Workspace::active) else {
            return;
        };
        match tab {
            Tab::Panes(pt) => {
                let p = pt.focused;
                self.close_panes(&a.host_id, vec![p], cx);
            }
            Tab::File(_) | Tab::Browser(_) | Tab::Server(_) => {
                let id = tab.id();
                self.close_tab(&key, id, cx);
            }
        }
    }

    /// Removes a pane locally (tests and the pane view's exit handling).
    pub fn forget_pane(&mut self, host_id: &str, pane: PaneId, cx: &mut Context<Self>) {
        self.remove_pane_everywhere(host_id, pane, cx);
    }
}
