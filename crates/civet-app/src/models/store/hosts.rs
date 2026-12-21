//! Connecting hosts: connect, reconnect, restart the daemon, disconnect.

use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::{HostState, HostSummary, HostTarget, TransportChoice};
use gpui::{Context, Task};

use super::{Store, gone};
use crate::models::layout::{AddProjectRequest, ConfirmRequest};
use crate::models::saved_hosts::SavedHost;

/// The host id of a target: `local`, else the trimmed destination.
pub fn target_host_id(target: &HostTarget) -> String {
    match target {
        HostTarget::Local => "local".into(),
        HostTarget::Ssh { destination, .. } => destination.trim().to_owned(),
    }
}

impl Store {
    /// `runConnect`: the shared tail of connect / reconnect / restart:
    /// tracks the state, adopts the summary, loads the host.
    fn run_connect<Fut>(
        &mut self,
        host_id: String,
        label: String,
        connect: Fut,
        cx: &mut Context<Self>,
    ) -> Task<Result<HostSummary, CmdError>>
    where
        Fut: Future<Output = Result<HostSummary, CmdError>> + 'static,
    {
        let prev = self.hosts.get(&host_id).cloned();
        let base = HostSummary {
            host_id: host_id.clone(),
            label: label.clone(),
            state: HostState::Connecting,
            transport: None,
            daemon_version: None,
            instance_id: None,
            upgrade: None,
        };
        let base = match &prev {
            Some(p) => HostSummary {
                label: p.label.clone(),
                transport: p.transport,
                daemon_version: p.daemon_version.clone(),
                instance_id: p.instance_id.clone(),
                upgrade: p.upgrade.clone(),
                ..base
            },
            None => base,
        };
        self.upsert_host(
            &base,
            |h| {
                h.state = HostState::Connecting;
                h.message = None;
                h.error_code = None;
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let summary = match connect.await {
                Ok(s) => s,
                Err(err) => {
                    let _ = this.update(cx, |s, cx| {
                        let connecting = s
                            .hosts
                            .get(&host_id)
                            .map(|h| h.state == HostState::Connecting);
                        match connecting {
                            Some(true) => s.patch_host(
                                &host_id,
                                |h| {
                                    h.state = HostState::Failed;
                                    h.message = Some(err.message.clone());
                                    h.bootstrap = None;
                                    h.error_code = Some(err.code.clone());
                                },
                                cx,
                            ),
                            Some(false) => s.patch_host(
                                &host_id,
                                |h| h.error_code = Some(err.code.clone()),
                                cx,
                            ),
                            None => {}
                        }
                    });
                    return Err(err);
                }
            };
            let refresh = this
                .update(cx, |s, cx| {
                    s.upsert_host(
                        &summary,
                        |h| {
                            h.bootstrap = None;
                            h.error_code = None;
                        },
                        cx,
                    );
                    if summary.upgrade.is_some() {
                        s.announce_upgrade(&summary.host_id, cx);
                    }
                    s.refresh_host(summary.host_id.clone(), cx)
                })
                .map_err(gone)?;
            refresh.await;
            Ok(summary)
        })
    }

    /// `connectHost`: connects, saves the host, closes the connect screen,
    /// opens a pending "Add project" there and selects its first worktree
    /// when nothing is selected.
    pub fn connect_host(
        &mut self,
        target: HostTarget,
        transport: TransportChoice,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let host_id = target_host_id(&target);
        let label = match target {
            HostTarget::Local => "This Mac".to_owned(),
            HostTarget::Ssh { .. } => host_id.clone(),
        };
        let t = target.clone();
        let connect = self
            .client
            .call(move |m| async move { m.connect_host(t, transport).await });
        let run = self.run_connect(host_id, label, connect, cx);
        cx.spawn(async move |this, cx| {
            let summary = run.await?;
            this.update(cx, |s, cx| {
                let host_id = summary.host_id.clone();
                s.saved_hosts.update(cx, |h, _| {
                    h.save(SavedHost {
                        host_id: host_id.clone(),
                        target,
                        transport,
                    })
                });
                s.layout.update(cx, |l, cx| {
                    l.set_show_connect(false, cx);
                    if l.add_project_after_connect {
                        l.add_project_after_connect = false;
                        l.set_add_project(
                            Some(AddProjectRequest {
                                host_id: Some(host_id.clone()),
                            }),
                            cx,
                        );
                    }
                });
                // The first worktree the sidebar shows (not an interaction:
                // the project doesn't become recent for it).
                if s.active.is_none() {
                    let first = s
                        .all_worktrees(true, cx)
                        .into_iter()
                        .find(|(h, _)| *h == host_id)
                        .map(|(_, w)| w.id.0)
                        .or_else(|| s.worktrees_of(&host_id).first().map(|w| w.id.0.clone()));
                    if let Some(first) = first {
                        s.show_worktree(&host_id, &first, cx);
                    }
                }
            })
            .map_err(gone)
        })
    }

    /// `reconnectHost`: with the saved target and transport (a saved host
    /// whose launch-time reconnect failed may be unknown to the client),
    /// else civet-client's `reconnect_host`. Errors are toasted.
    pub fn reconnect_host(&mut self, host_id: &str, cx: &mut Context<Self>) -> Task<()> {
        let label = self.host_label(host_id);
        let saved = self.saved_hosts.read(cx).get(host_id).cloned();
        let h = host_id.to_owned();
        let connect = self.client.call(move |m| async move {
            match saved {
                Some(s) => m.connect_host(s.target, s.transport).await,
                None => m.reconnect_host(&h).await,
            }
        });
        let run = self.run_connect(host_id.to_owned(), label.clone(), connect, cx);
        cx.spawn(async move |this, cx| {
            if let Err(err) = run.await {
                let _ = this.update(cx, |s, cx| {
                    s.toaster
                        .error(cx, format!("Could not reconnect to {label}"), &err)
                });
            }
        })
    }

    /// `requestRestartDaemon`: asks, then restarts the host's daemon on
    /// this app's version (its panes close).
    pub fn request_restart_daemon(&mut self, host_id: &str, cx: &mut Context<Self>) {
        if !self.hosts.contains_key(host_id) {
            return;
        }
        if self.refuse_restart(&self.host_label(host_id), cx) {
            return;
        }
        let Some(h) = self.hosts.get(host_id) else {
            return;
        };
        let n = self.live_pane_count(host_id);
        let what = match &h.upgrade {
            Some(u) => format!(
                "civetd v{} on {} with v{}",
                u.running_version, h.label, u.available_version
            ),
            None => format!("civetd on {}", h.label),
        };
        let s = if n == 1 { "" } else { "s" };
        let req = ConfirmRequest {
            title: format!("Restart daemon on {}?", h.label),
            body: format!(
                "This replaces {what}. {n} live pane{s} (agents and shells) will be closed and their processes stop. Worktrees and files are not touched."
            ),
            confirm_label: format!("Restart daemon (closes {n} pane{s})"),
            on_confirm: Rc::new({
                let host_id = host_id.to_owned();
                move |_, cx| {
                    let host_id = host_id.clone();
                    if let Some(store) = crate::app_state::AppState::try_store(cx) {
                        store.update(cx, |s, cx| s.restart_daemon(&host_id, cx).detach());
                    }
                }
            }),
            focus_cancel: true,
            safe: false,
        };
        self.layout.update(cx, |l, cx| l.set_confirm(Some(req), cx));
    }

    /// A dev build sharing the installed app's daemons never restarts them:
    /// says so (no confirm, and the host's state is left as it is, since its
    /// session is untouched). Returns whether it refused.
    fn refuse_restart(&mut self, label: &str, cx: &mut Context<Self>) -> bool {
        let Some(why) = self.client.hosts.refuses_replace() else {
            return false;
        };
        self.toaster
            .error(cx, format!("Not restarting the daemon on {label}"), &why);
        true
    }

    /// `restartDaemon`.
    pub fn restart_daemon(&mut self, host_id: &str, cx: &mut Context<Self>) -> Task<()> {
        let label = self.host_label(host_id);
        if self.refuse_restart(&label, cx) {
            return Task::ready(());
        }
        let h = host_id.to_owned();
        let connect = self
            .client
            .call(move |m| async move { m.restart_daemon(&h).await });
        let run = self.run_connect(host_id.to_owned(), label.clone(), connect, cx);
        cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(summary) => {
                    let version = summary
                        .daemon_version
                        .map(|v| format!(" · v{v}"))
                        .unwrap_or_default();
                    s.toaster.info(
                        cx,
                        format!("Restarted civetd on {label}{version}"),
                        Duration::from_millis(4000),
                    );
                }
                Err(err) => {
                    s.toaster
                        .error(cx, format!("Could not restart the daemon on {label}"), &err)
                }
            });
        })
    }

    /// `disconnectHost`: forgets the saved host, disconnects, drops it (the
    /// connect screen shows when it was the last).
    pub fn disconnect_host(&mut self, host_id: &str, cx: &mut Context<Self>) -> Task<()> {
        self.saved_hosts.update(cx, |h, _| h.forget(host_id));
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.disconnect_host(&h).await });
        let host_id = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |s, cx| {
                if let Err(err) = result {
                    s.toaster.error(cx, format!("Disconnect {host_id}"), &err);
                }
                s.hosts.remove(&host_id);
                s.host_order.retain(|h| h != &host_id);
                if s.active.as_ref().is_some_and(|a| a.host_id == host_id) {
                    s.active = None;
                }
                let none = s.host_order.is_empty();
                s.layout.update(cx, |l, cx| l.set_show_connect(none, cx));
                cx.notify();
            });
        })
    }
}
