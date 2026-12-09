//! The sidebar's working set (`logic::working_set`) over the store: each
//! project's activity and section, the interaction stamps, and the project
//! menu's pin / hide / expand-all actions.

use civet_proto::{AgentStatus, PaneId};
use gpui::{App, Context};

use super::{Store, is_workspace_repo, ws_key, wt_key};
use crate::logic::working_set::{self, Activity, Section, Sections};
use crate::logic::worktree_view::now_ms;
use crate::models::prefs::{PrefValues, SidebarTabs};

impl Store {
    /// A project's activity: the newest stamp or session start over its
    /// worktrees, and the agents working there now.
    pub fn project_activity(&self, host_id: &str, repo: &str, prefs: &PrefValues) -> Activity {
        let mut a = Activity::default();
        for wt in self
            .worktrees
            .get(&wt_key(host_id, repo))
            .into_iter()
            .flatten()
        {
            a.touch(
                prefs
                    .worktree_activity
                    .get(&ws_key(host_id, &wt.id.0))
                    .copied(),
            );
            for p in self.panes_of_worktree(host_id, &wt.id.0) {
                a.touch(Some(p.created_at_ms).filter(|t| *t > 0));
                if p.agent.is_some() && !p.exited && p.status == AgentStatus::Running {
                    a.working += 1;
                }
            }
        }
        a
    }

    /// A project's section at `now`.
    pub fn project_section(
        &self,
        host_id: &str,
        repo: &str,
        prefs: &PrefValues,
        now: u64,
    ) -> Section {
        let k = wt_key(host_id, repo);
        working_set::section_of(
            prefs.pinned_repos.contains_key(&k),
            prefs.hidden_repos.contains_key(&k),
            &self.project_activity(host_id, repo, prefs),
            now,
        )
    }

    /// A host's projects (not floating workspaces), in sidebar order, split
    /// into sections.
    pub fn project_sections(&self, host_id: &str, cx: &App) -> Sections {
        let ids: Vec<String> = self
            .sorted_repos(host_id, cx)
            .into_iter()
            .filter(|r| !is_workspace_repo(Some(r)))
            .map(|r| r.repo.id.0.clone())
            .collect();
        let prefs = self.prefs.read(cx).get();
        let now = now_ms();
        Sections::split(&ids, |id| self.project_section(host_id, id, prefs, now))
    }

    /// Whether a host's "Other projects" group is open.
    pub fn other_projects_open(&self, host_id: &str, cx: &App) -> bool {
        self.prefs
            .read(cx)
            .get()
            .open_other_projects
            .contains_key(host_id)
    }

    /// Stamps the user's interaction with a worktree (a selection, a pane
    /// focus, typing); at most once a minute per worktree.
    pub fn note_worktree_interaction(
        &mut self,
        host_id: &str,
        worktree: &str,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        let now = now_ms();
        let due = self
            .prefs
            .read(cx)
            .get()
            .worktree_activity
            .get(&key)
            .is_none_or(|t| now.saturating_sub(*t) >= working_set::STAMP_EVERY_MS);
        if due {
            self.prefs.update(cx, |p, cx| {
                p.update(cx, |v| {
                    working_set::stamp(&mut v.worktree_activity, &key, now);
                })
            });
        }
    }

    /// [`Self::note_worktree_interaction`] for the worktree of a pane.
    pub fn note_pane_interaction(&mut self, host_id: &str, pane: PaneId, cx: &mut Context<Self>) {
        let wt = self
            .pane(host_id, pane)
            .and_then(|p| p.worktree.as_ref())
            .map(|w| w.0.clone());
        if let Some(wt) = wt {
            self.note_worktree_interaction(host_id, &wt, cx);
        }
    }

    /// Pins (or unpins) a project to the top of its host. Pinning shows a
    /// hidden project again.
    pub fn set_repo_pinned(
        &mut self,
        host_id: &str,
        repo: &str,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        let k = wt_key(host_id, repo);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if pinned {
                    v.pinned_repos.insert(k.clone(), true);
                    v.hidden_repos.remove(&k);
                } else {
                    v.pinned_repos.remove(&k);
                }
            })
        });
        cx.notify();
    }

    /// Hides a project from Pinned / Recent (it stays under "Other
    /// projects"; hiding unpins it), or shows it again.
    pub fn set_repo_hidden(
        &mut self,
        host_id: &str,
        repo: &str,
        hidden: bool,
        cx: &mut Context<Self>,
    ) {
        let k = wt_key(host_id, repo);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if hidden {
                    v.hidden_repos.insert(k.clone(), true);
                    v.pinned_repos.remove(&k);
                } else {
                    v.hidden_repos.remove(&k);
                }
            })
        });
        cx.notify();
    }

    /// Opens or closes a host's "Other projects" group.
    pub fn toggle_other_projects(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let k = host_id.to_owned();
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if v.open_other_projects.remove(&k).is_none() {
                    v.open_other_projects.insert(k, true);
                }
            })
        });
        cx.notify();
    }

    /// "Expand all worktrees" (`expand`: every worktree of the project
    /// lists its tabs; the project opens) / "Collapse all worktrees" (none
    /// do). An override equal to the global setting is dropped.
    pub fn set_repo_worktrees_expanded(
        &mut self,
        host_id: &str,
        repo: &str,
        expand: bool,
        cx: &mut Context<Self>,
    ) {
        let k = wt_key(host_id, repo);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                let global = match v.sidebar_tabs {
                    SidebarTabs::All => Some(true),
                    SidebarTabs::None => Some(false),
                    SidebarTabs::Selected => None,
                };
                if global == Some(expand) {
                    v.repo_worktree_tabs.remove(&k);
                } else {
                    v.repo_worktree_tabs.insert(k.clone(), expand);
                }
                if expand {
                    v.collapsed_repos.remove(&k);
                }
            })
        });
        cx.notify();
    }
}

/// Whether a worktree row lists its tabs: the project's override, else the
/// `sidebarTabs` setting.
pub fn shows_worktree_tabs(prefs: &PrefValues, host_id: &str, repo: &str, selected: bool) -> bool {
    match prefs.repo_worktree_tabs.get(&wt_key(host_id, repo)) {
        Some(all) => *all,
        None => {
            prefs.sidebar_tabs == SidebarTabs::All
                || (prefs.sidebar_tabs == SidebarTabs::Selected && selected)
        }
    }
}
