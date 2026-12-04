//! state/floating.ts: floating workspaces (civetd >= 0.6.3), places for
//! ad-hoc tasks that belong to a host, not to one repository. The daemon
//! gives each a folder holding a link to every root; to the rest of the UI
//! a workspace is a project of kind `workspace` with one worktree (see
//! [`super::store::is_folder_repo`]). Named "floating" because the store's
//! `workspaces` are each worktree's tabs.
//!
//! [`Floating`] holds the dialog request; the actions are `Store` methods
//! ([`Store::create_floating_workspace`],
//! [`Store::set_floating_workspace_roots`]).

use civet_client::error::CmdError;
use civet_client::events::{HostState, HostTarget, TransportChoice};
use civet_proto::RepoId;
use gpui::{Context, Task};

use super::store::{HostView, Store, gone, wt_key};
use crate::app_state::AppState;

/// Oldest civetd with floating workspaces.
pub const WORKSPACES_MIN_DAEMON_VERSION: &str = civet_proto::WORKSPACES_MIN_DAEMON_VERSION;

/// `versionAtLeast` (fileops.ts): dotted / dashed numeric compare.
pub fn version_at_least(version: &str, min: &str) -> bool {
    let parts = |v: &str| -> Vec<i64> {
        v.split(['.', '-'])
            .map(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    };
    let (a, b) = (parts(version), parts(min));
    for i in 0..a.len().max(b.len()) {
        let d = a.get(i).copied().unwrap_or(0) - b.get(i).copied().unwrap_or(0);
        if d != 0 {
            return d > 0;
        }
    }
    true
}

/// The host is connected and its daemon has floating workspaces.
pub fn has_floating_workspaces(h: Option<&HostView>) -> bool {
    h.is_some_and(|h| {
        h.state == HostState::Connected
            && h.daemon_version
                .as_deref()
                .is_none_or(|v| version_at_least(v, WORKSPACES_MIN_DAEMON_VERSION))
    })
}

/// The roots a form holds: trimmed, blanks and repeats dropped.
pub fn clean_roots(roots: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in roots.iter().map(|r| r.trim()).filter(|r| !r.is_empty()) {
        if !out.iter().any(|o| o == r) {
            out.push(r.to_owned());
        }
    }
    out
}

/// The workspace dialog: a new one (location preselected, None: default)
/// or the roots of `repo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDialogRequest {
    pub host_id: Option<String>,
    pub repo: Option<String>,
}

/// The workspace dialog's request (`useWorkspaceDialog`).
#[derive(Debug, Default)]
pub struct Floating {
    pub request: Option<WorkspaceDialogRequest>,
}

impl Floating {
    pub fn open(&mut self, host_id: Option<String>, repo: Option<String>, cx: &mut Context<Self>) {
        self.request = Some(WorkspaceDialogRequest { host_id, repo });
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.request = None;
        cx.notify();
    }
}

impl Store {
    /// `createFloatingWorkspace`: on a host (starting This Mac's daemon
    /// first when needed), then opens it.
    pub fn create_floating_workspace(
        &mut self,
        host_id: &str,
        name: &str,
        roots: &[String],
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let connect = (host_id == "local" && !self.is_connected("local"))
            .then(|| self.connect_host(HostTarget::Local, TransportChoice::Auto, cx));
        let (host_id, name, roots) = (
            host_id.to_owned(),
            name.trim().to_owned(),
            clean_roots(roots),
        );
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            if let Some(c) = connect {
                c.await?;
            }
            let h = host_id.clone();
            let ws = client
                .call(move |m| async move { m.create_workspace(&h, name, roots).await })
                .await?;
            let refresh = this
                .update(cx, |s, cx| s.refresh_repos(host_id.clone(), cx))
                .map_err(gone)?;
            refresh.await;
            this.update(cx, |s, cx| {
                let root = s
                    .worktrees
                    .get(&wt_key(&host_id, &ws.repo.id.0))
                    .and_then(|l| l.first())
                    .map(|w| w.id.0.clone());
                if let Some(root) = root {
                    s.select_worktree(&host_id, &root, cx);
                }
            })
            .map_err(gone)
        })
    }

    /// `setFloatingWorkspaceRoots`: replaces a workspace's roots and
    /// reloads its files (the links changed).
    pub fn set_floating_workspace_roots(
        &mut self,
        host_id: &str,
        repo: &str,
        roots: &[String],
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let (h, r, roots) = (host_id.to_owned(), repo.to_owned(), clean_roots(roots));
        let call = self
            .client
            .call(move |m| async move { m.set_workspace_roots(&h, RepoId(r), roots).await });
        let (host_id, repo) = (host_id.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| {
            call.await?;
            let refresh = this
                .update(cx, |s, cx| s.refresh_repos(host_id.clone(), cx))
                .map_err(gone)?;
            refresh.await;
            this.update(cx, |s, cx| {
                let root = s
                    .worktrees
                    .get(&wt_key(&host_id, &repo))
                    .and_then(|l| l.first())
                    .map(|w| w.id.0.clone());
                if let (Some(root), Some(state)) = (root, AppState::try_global(cx).cloned()) {
                    state
                        .files
                        .update(cx, |f, cx| f.refresh_files(&host_id, &root, cx))
                        .detach();
                }
            })
            .map_err(gone)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(version: &str, state: HostState) -> HostView {
        HostView {
            host_id: "h".into(),
            label: "h".into(),
            state,
            transport: None,
            daemon_version: Some(version.into()),
            instance_id: None,
            upgrade: None,
            rtt_ms: None,
            message: None,
            bootstrap: None,
            error_code: None,
        }
    }

    #[test]
    fn needs_a_connected_host_with_civetd_0_6_3() {
        assert!(!has_floating_workspaces(None));
        assert!(!has_floating_workspaces(Some(&host(
            "0.6.2",
            HostState::Connected
        ))));
        assert!(has_floating_workspaces(Some(&host(
            "0.6.3",
            HostState::Connected
        ))));
        assert!(has_floating_workspaces(Some(&host(
            "0.7.0",
            HostState::Connected
        ))));
        assert!(!has_floating_workspaces(Some(&host(
            "0.7.0",
            HostState::Reconnecting
        ))));
    }

    #[test]
    fn cleans_the_roots_a_form_holds() {
        let roots: Vec<String> = [" ~/a ", "", "~/b", "~/a", "   "]
            .map(String::from)
            .to_vec();
        assert_eq!(clean_roots(&roots), ["~/a", "~/b"]);
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(version_at_least("0.10.0", "0.6.3"));
        assert!(!version_at_least("0.6.2-dev", "0.6.3"));
        assert!(version_at_least("1.0", "1.0.0"));
    }
}
