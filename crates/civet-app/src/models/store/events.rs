//! Start-up (`initApp`) and the handlers of the client's events
//! (`onHostState`, `onBootstrapProgress`, `onDaemonEvent`,
//! `onAgentAttention`, `onClipboard`, ports and forwards).

use std::sync::atomic::Ordering;
use std::time::Duration;

use civet_client::events::{
    AgentAttentionEvent, BootstrapProgressEvent, ClipboardWrite, DaemonEventPayload, ForwardsEvent,
    HostState, HostStateEvent, HostSummary, PortsEvent,
};
use civet_proto::{AgentStatus, AgentStatusSource, Event};
use gpui::{ClipboardItem, Context, Task};

use super::{Bootstrap, Store, StoreEvent, ws_key};
use crate::logic::worktree_view::{now_ms, prompt_label};
use crate::models::prefs::{Prediction, PrefsChanged};
use crate::models::toasts::{NewToast, ToastExtra, ToastTarget};

impl Store {
    /// `initApp`: lists the hosts the client already has (none at launch)
    /// and loads the connected ones, else reconnects the saved hosts; shows
    /// the connect screen when there are none. Starts the PR timer and keeps
    /// the local echo prediction in sync with the prefs.
    pub fn init_app(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.push_prediction(cx);
        cx.subscribe(&self.prefs.clone(), |this, _, e: &PrefsChanged, cx| {
            if e.prev.prediction != this.prefs.read(cx).get().prediction {
                this.push_prediction(cx);
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(super::PR_REFRESH).await;
                if this.update(cx, |s, cx| s.resync_pull_requests(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();

        let hosts: Vec<HostSummary> = self.client.hosts.list_hosts();
        for h in &hosts {
            self.upsert_host(h, |_| {}, cx);
        }
        let connected: Vec<String> = hosts
            .iter()
            .filter(|h| h.state == HostState::Connected)
            .map(|h| h.host_id.clone())
            .collect();
        let saved = if hosts.is_empty() {
            self.saved_hosts.read(cx).list().to_vec()
        } else {
            Vec::new()
        };
        let show_connect = hosts.is_empty() && saved.is_empty();
        self.layout
            .update(cx, |l, cx| l.set_show_connect(show_connect, cx));
        for h in saved {
            let id = h.host_id.clone();
            let task = self.connect_host(h.target, h.transport, cx);
            cx.spawn(async move |this, cx| {
                if let Err(err) = task.await {
                    let _ = this.update(cx, |s, cx| {
                        s.toaster
                            .error(cx, format!("Could not reconnect to {id}"), &err);
                    });
                }
            })
            .detach();
        }
        let tasks: Vec<_> = connected
            .into_iter()
            .map(|h| self.refresh_host(h, cx))
            .collect();
        cx.spawn(async move |_, _| {
            futures::future::join_all(tasks).await;
        })
    }

    /// Local echo prediction (Settings → General); Rust defaults to on.
    fn push_prediction(&mut self, cx: &mut Context<Self>) {
        let on = self.prefs.read(cx).get().prediction != Prediction::Off;
        self.client.hosts.set_prediction(on);
    }

    /// The window came back (`visibilitychange` / `online`): nudge the
    /// links and re-list every worktree.
    pub fn on_window_activated(&mut self, cx: &mut Context<Self>) {
        let _rt = self.client.rt.enter();
        self.client.hosts.notify_network_change();
        drop(_rt);
        self.resync_worktrees(cx);
    }

    // ── Event handlers ────────────────────────────────────────────────────

    /// `onHostState`.
    pub fn on_host_state(&mut self, e: HostStateEvent, cx: &mut Context<Self>) {
        let prev = self.hosts.get(&e.host_id).cloned();
        let prev_state = prev.as_ref().map(|p| p.state);
        let upgrade = e.upgrade.clone();
        let summary = HostSummary {
            host_id: e.host_id.clone(),
            label: prev
                .as_ref()
                .map_or_else(|| e.host_id.clone(), |p| p.label.clone()),
            state: e.state,
            transport: e.transport,
            daemon_version: upgrade
                .as_ref()
                .map(|u| u.running_version.clone())
                .or_else(|| prev.as_ref().and_then(|p| p.daemon_version.clone())),
            instance_id: e
                .instance_id
                .clone()
                .or_else(|| prev.as_ref().and_then(|p| p.instance_id.clone())),
            upgrade: upgrade.clone(),
        };
        let connected = e.state == HostState::Connected;
        self.upsert_host(
            &summary,
            |h| {
                h.rtt_ms = e.rtt_ms;
                h.message = e.message.clone();
                if connected {
                    h.bootstrap = None;
                    h.error_code = None;
                }
            },
            cx,
        );
        if upgrade.is_some() {
            self.announce_upgrade(&e.host_id, cx);
        }
        // Why the instance id: a daemon that restarts and is re-bootstrapped
        // within a second never shows a non-connected state, yet all its
        // panes are gone.
        let restarted = matches!(
            (&e.instance_id, prev.as_ref().and_then(|p| p.instance_id.as_ref())),
            (Some(new), Some(old)) if new != old
        );
        if restarted {
            self.drop_host_panes(&e.host_id, cx);
        }
        // After a re-bootstrap the daemon may be a new instance with
        // different panes: re-sync whenever we come back to connected.
        let back = prev_state.is_some_and(|p| p != HostState::Connected);
        if connected && (back || restarted) {
            self.refresh_host(e.host_id.clone(), cx).detach();
            if prev_state == Some(HostState::Reconnecting) && !restarted {
                let label = prev.map_or_else(|| e.host_id.clone(), |p| p.label);
                self.toaster.info(
                    cx,
                    format!("Reconnected to {label} · sessions resumed"),
                    Duration::from_millis(3200),
                );
            }
        }
    }

    /// `onBootstrapProgress`.
    pub fn on_bootstrap_progress(&mut self, e: BootstrapProgressEvent, cx: &mut Context<Self>) {
        self.patch_host(
            &e.host_id,
            |h| {
                h.bootstrap = Some(Bootstrap {
                    step: e.step,
                    message: e.message,
                })
            },
            cx,
        );
    }

    /// `onDaemonEvent`, then [`StoreEvent::Daemon`] for the other models.
    pub fn on_daemon_event(&mut self, payload: DaemonEventPayload, cx: &mut Context<Self>) {
        let host_id = payload.host_id.clone();
        match &payload.event {
            Event::ReposChanged => {
                self.refresh_repos(host_id, cx).detach();
            }
            Event::PaneCreated(p) => {
                self.panes
                    .entry(host_id)
                    .or_default()
                    .insert(p.id, super::Pane::new(p.clone()));
                cx.notify();
            }
            Event::PaneExited { pane, exit_code } => {
                let exit_code = *exit_code;
                self.status_at
                    .insert(ws_key(&host_id, &pane.0.to_string()), now_ms());
                self.patch_pane(
                    &host_id,
                    *pane,
                    |p| {
                        p.info.exited = true;
                        p.info.exit_code = exit_code;
                    },
                    cx,
                );
                if let Some(setup) = self
                    .sync
                    .setup_panes
                    .remove(&ws_key(&host_id, &pane.0.to_string()))
                {
                    self.setup_exited(&host_id, *pane, exit_code, setup, cx);
                }
            }
            Event::PaneClosed { pane } => self.remove_pane_everywhere(&host_id, *pane, cx),
            Event::PaneTitle { pane, title } => {
                let title = title.clone();
                self.patch_pane(&host_id, *pane, |p| p.info.title = title, cx);
            }
            Event::PaneResized { pane, size } => {
                let size = *size;
                self.patch_pane(&host_id, *pane, |p| p.info.size = size, cx);
            }
            Event::AgentStatus(e) => {
                let has_prompt = self
                    .pane(&host_id, e.pane)
                    .is_some_and(|p| p.prompt.is_some());
                // A hook `running` with a message is a prompt submit
                // (civetd's Claude UserPromptSubmit hook): the first one
                // labels the session.
                let prompt = (e.source == AgentStatusSource::Hook
                    && e.status == AgentStatus::Running
                    && !has_prompt)
                    .then(|| prompt_label(e.message.as_deref()))
                    .flatten();
                let status = e.status;
                // A session's activity keeps its project in Recent (a
                // change only: a resync repeats what the snapshot said).
                let changed = self
                    .pane(&host_id, e.pane)
                    .is_some_and(|p| p.status != status);
                if changed && status != AgentStatus::Unknown {
                    self.note_pane_interaction(&host_id, e.pane, cx);
                }
                // A prompt submitted (the hook's running with its text):
                // the user's, so the thread moves up. Every one, not only
                // the first that labels it: a status change, or a newer
                // hook while it already runs (a resync repeats the last
                // one, with its time).
                if e.source == AgentStatusSource::Hook
                    && e.status == AgentStatus::Running
                    && e.message.as_deref().is_some_and(|m| !m.trim().is_empty())
                {
                    let key = ws_key(&host_id, &e.pane.0.to_string());
                    let newer = self.prompt_at.get(&key).is_some_and(|&t| e.at_ms > t);
                    self.prompt_at.insert(key, e.at_ms);
                    if changed || newer {
                        self.note_thread_interaction(&host_id, e.pane, cx);
                    }
                }
                if changed {
                    self.status_at
                        .insert(ws_key(&host_id, &e.pane.0.to_string()), now_ms());
                }
                self.patch_pane(
                    &host_id,
                    e.pane,
                    |p| {
                        p.info.status = status;
                        if prompt.is_some() {
                            p.prompt = prompt;
                        }
                    },
                    cx,
                );
            }
            Event::WorktreesChanged { repo } => {
                self.refresh_worktrees(host_id, repo.0.clone(), cx).detach();
            }
            _ => {}
        }
        cx.emit(StoreEvent::Daemon(payload));
    }

    /// `onAgentAttention`: the unread badge (unless it is the active
    /// worktree of a focused window) and the attention toast. The native
    /// notification is civet-client's (`UiEvent::Notify`).
    pub fn on_agent_attention(&mut self, e: AgentAttentionEvent, cx: &mut Context<Self>) {
        let is_active = self.active.as_ref().is_some_and(|a| {
            a.host_id == e.host_id && e.worktree.as_deref() == Some(a.worktree.as_str())
        });
        let focused = self.client.focused.load(Ordering::Relaxed);
        if let Some(wt) = &e.worktree
            && !(is_active && focused)
        {
            self.unread.insert(ws_key(&e.host_id, wt), e.status);
            cx.notify();
        }
        let title = if e.title.is_empty() {
            format!("Pane {}", e.pane.0)
        } else {
            e.title.clone()
        };
        let body = e.message.clone().unwrap_or_else(|| {
            match e.status {
                AgentStatus::Done => "Agent finished",
                AgentStatus::Failed => "Agent failed",
                _ => "Agent needs input",
            }
            .into()
        });
        self.toaster.push_with(
            cx,
            NewToast::info(title).body(body),
            Some(crate::models::toasts::DEFAULT_TTL),
            ToastExtra {
                attention: Some(e.status),
                target: Some(ToastTarget {
                    host_id: e.host_id,
                    worktree: e.worktree,
                    pane: e.pane,
                }),
            },
        );
    }

    /// A pane's program copied text (OSC 52). In the Tauri app the Rust
    /// side wrote the clipboard and the UI toasted a failure; here the app
    /// writes it (GPUI's clipboard write can't fail visibly).
    pub fn on_clipboard(&mut self, e: ClipboardWrite, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(e.text));
    }

    /// `civet://ports`: kept per host for the ports panel (Phase 5).
    pub fn on_ports(&mut self, e: PortsEvent, cx: &mut Context<Self>) {
        self.ports.insert(e.host_id.clone(), e.clone());
        cx.emit(StoreEvent::Ports(e));
        cx.notify();
    }

    /// `civet://forwards`.
    pub fn on_forwards(&mut self, e: ForwardsEvent, cx: &mut Context<Self>) {
        self.forwards.insert(e.host_id.clone(), e.forwards.clone());
        cx.emit(StoreEvent::Forwards(e));
        cx.notify();
    }
}
