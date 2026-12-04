//! [`Prompts`]: state/prompts.ts, broadcast and queued prompts (civetd >=
//! 0.4.4).
//!
//! Broadcast: the prompt dialog sends one text to several agent panes, now
//! (`send_prompt` per pane) or queued on each. Targets come from the
//! dialog's checkboxes, preselected from the sidebar (⌘-click rows to
//! select several worktrees: [`Prompts::toggle_selected`]) or a row's
//! context menu ([`Prompts::open_send_prompt`] with its keys).
//!
//! Queued prompts live on the daemon, which sends each one when its pane's
//! agent is next done, so they fire while this app is closed. Here is a
//! mirror for the sidebar ([`Prompts::queue`]): listed when a host
//! connects, then kept current by `promptQueue` daemon events (a pane's
//! whole queue each time). A prompt the daemon just sent gets a toast.
//!
//! The dialog ([`crate::views::prompt_dialog`]) shows while
//! [`Prompts::dialog`] is set.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::DaemonEventPayload;
use civet_proto::{Event, PaneId, PromptTrigger, QueuedPrompt};
use futures::future::LocalBoxFuture;
use gpui::{App, Context, Entity, Task};
use kit::toasts::NewToast;

use super::floating::version_at_least;
use super::store::{HostView, Pane, Store, StoreEvent, split_key};
use super::toasts::{ToastExtra, ToastTarget, Toaster};
use crate::client::Client;
use crate::logic::prompts::{
    BroadcastOutcome, PREVIEW_MAX, PaneRef, PromptWhen, broadcast_summary, is_prompt_target,
    prompt_preview,
};

/// Oldest civetd that takes prompts.
pub const PROMPTS_MIN_DAEMON_VERSION: &str = civet_proto::PROMPTS_MIN_DAEMON_VERSION;

/// Lists retried when a queue change lands while one is in flight.
const LOAD_ATTEMPTS: usize = 3;

/// What the prompt dialog is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDialogRequest {
    /// Send (or queue) a new prompt; `targets` start checked.
    Send {
        targets: Vec<PaneRef>,
        when: Option<PromptWhen>,
    },
    /// Edit (or cancel) a queued prompt.
    Edit {
        host_id: String,
        prompt: QueuedPrompt,
    },
}

/// `openSendPrompt(keys)` on the app's model: the Send prompt dialog,
/// preselecting the worktrees `keys` (empty: the ⌘-click selection or the
/// active worktree).
pub fn open_send_prompt(keys: Vec<String>, cx: &mut App) {
    let Some(prompts) = crate::app_state::AppState::try_global(cx).map(|s| s.prompts.clone())
    else {
        return;
    };
    prompts.update(cx, |p, cx| {
        p.open_send_prompt((!keys.is_empty()).then_some(keys.as_slice()), cx)
    });
}

/// `openPromptDialog({kind: 'edit'})` for a queued prompt by id; nothing if
/// it is no longer queued.
pub fn open_edit(host_id: &str, id: u64, cx: &mut App) {
    let Some(prompts) = crate::app_state::AppState::try_global(cx).map(|s| s.prompts.clone())
    else {
        return;
    };
    prompts.update(cx, |p, cx| {
        if let Some(prompt) = p.find(host_id, id).cloned() {
            p.open_dialog(
                PromptDialogRequest::Edit {
                    host_id: host_id.to_owned(),
                    prompt,
                },
                cx,
            );
        }
    });
}

/// `hasPrompts`: connected, and the daemon is new enough (or hasn't said).
pub fn has_prompts(h: Option<&HostView>) -> bool {
    h.is_some_and(|h| {
        h.connected()
            && h.daemon_version
                .as_deref()
                .is_none_or(|v| version_at_least(v, PROMPTS_MIN_DAEMON_VERSION))
    })
}

type ApiResult<T> = LocalBoxFuture<'static, Result<T, CmdError>>;

/// A ready `notConnected` error when the client core doesn't know `host`
/// (no trip to the runtime for a call that can only fail; keeps the view
/// tests, whose hosts exist only in the store, off the tokio threads).
pub(crate) fn unknown_host<T: 'static>(client: &Client, host: &str) -> Option<ApiResult<T>> {
    if client.hosts.list_hosts().iter().any(|h| h.host_id == host) {
        return None;
    }
    let err = CmdError::new("notConnected", format!("{host} is not connected"));
    Some(Box::pin(async move { Err(err) }))
}

/// The daemon calls (a fake in tests).
pub trait PromptsApi {
    fn send(&self, host: &str, pane: PaneId, text: String) -> ApiResult<()>;
    fn queue(
        &self,
        host: &str,
        pane: PaneId,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt>;
    fn edit(
        &self,
        host: &str,
        id: u64,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt>;
    fn cancel(&self, host: &str, id: u64) -> ApiResult<()>;
    fn list(&self, host: &str) -> ApiResult<Vec<QueuedPrompt>>;
}

impl PromptsApi for Client {
    fn send(&self, host: &str, pane: PaneId, text: String) -> ApiResult<()> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.send_prompt(&h, pane, text).await }))
    }

    fn queue(
        &self,
        host: &str,
        pane: PaneId,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.queue_prompt(&h, pane, text, trigger).await }))
    }

    fn edit(
        &self,
        host: &str,
        id: u64,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(
            self.call(move |m| async move { m.edit_queued_prompt(&h, id, text, trigger).await }),
        )
    }

    fn cancel(&self, host: &str, id: u64) -> ApiResult<()> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.cancel_queued_prompt(&h, id).await }))
    }

    fn list(&self, host: &str) -> ApiResult<Vec<QueuedPrompt>> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.list_queued_prompts(&h).await }))
    }
}

/// A worktree's live agent panes, oldest first (`agentPanesOf` over the
/// store's panes).
pub fn agent_panes_of<'a>(
    panes: Option<&'a BTreeMap<PaneId, Pane>>,
    worktree: &str,
) -> Vec<&'a Pane> {
    panes
        .into_iter()
        .flat_map(BTreeMap::values)
        .filter(|p| {
            p.worktree.as_ref().is_some_and(|w| w.0 == worktree) && is_prompt_target(Some(&p.info))
        })
        .collect()
}

/// Broadcast and queued prompts.
pub struct Prompts {
    store: Entity<Store>,
    toaster: Toaster,
    api: Rc<dyn PromptsApi>,
    /// host → pane → its queued prompts, oldest (next) first.
    queues: HashMap<String, BTreeMap<PaneId, Vec<QueuedPrompt>>>,
    /// wsKeys of the worktrees ⌘-clicked in the sidebar.
    selected: Vec<String>,
    dialog: Option<PromptDialogRequest>,
    /// Bumped on every `open_dialog`, so the dialog starts a fresh form.
    dialog_seq: u64,
    /// host → count of single-pane queue changes; a host list that resolves
    /// after one of them is older than it and is fetched again.
    revisions: HashMap<String, u64>,
    /// Hosts whose queues were listed since they connected.
    loaded: HashSet<String>,
    _subs: Vec<gpui::Subscription>,
}

impl std::fmt::Debug for Prompts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prompts")
            .field("queues", &self.queues)
            .field("selected", &self.selected)
            .field("dialog", &self.dialog)
            .finish_non_exhaustive()
    }
}

impl Prompts {
    /// Follows the store: daemon events, and hosts connecting (`initPrompts`).
    pub fn new(
        store: Entity<Store>,
        client: Client,
        toaster: Toaster,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.subscribe(&store, |this, _, e: &StoreEvent, cx| {
                if let StoreEvent::Daemon(DaemonEventPayload { host_id, event }) = e {
                    this.on_event(host_id, event, cx);
                }
            }),
            cx.observe(&store, |this, _, cx| this.sync_hosts(cx)),
        ];
        let mut this = Self {
            store,
            toaster,
            api: Rc::new(client),
            queues: HashMap::new(),
            selected: Vec::new(),
            dialog: None,
            dialog_seq: 0,
            revisions: HashMap::new(),
            loaded: HashSet::new(),
            _subs: subs,
        };
        this.sync_hosts(cx);
        this
    }

    /// Replaces the daemon calls (tests).
    pub fn set_api(&mut self, api: Rc<dyn PromptsApi>) {
        self.api = api;
    }

    // ── Reads ───────────────────────────────────────────────────────────

    /// A pane's queued prompts, next first.
    pub fn queue(&self, host_id: &str, pane: PaneId) -> &[QueuedPrompt] {
        self.queues
            .get(host_id)
            .and_then(|h| h.get(&pane))
            .map_or(&[], Vec::as_slice)
    }

    /// Every queue of a host, by pane.
    pub fn host_queues(&self, host_id: &str) -> Option<&BTreeMap<PaneId, Vec<QueuedPrompt>>> {
        self.queues.get(host_id)
    }

    pub fn selected(&self) -> &[String] {
        &self.selected
    }

    /// The worktree `key` is ⌘-click picked for "Send prompt".
    pub fn is_selected(&self, key: &str) -> bool {
        self.selected.iter().any(|k| k == key)
    }

    /// The prompts queued on `panes` of a host, next first per pane (a
    /// worktree row's queue in the sidebar).
    pub fn queued_on(&self, host_id: &str, panes: &[PaneId]) -> Vec<QueuedPrompt> {
        panes
            .iter()
            .flat_map(|p| self.queue(host_id, *p).iter().cloned())
            .collect()
    }

    /// A queued prompt by its id.
    pub fn find(&self, host_id: &str, id: u64) -> Option<&QueuedPrompt> {
        self.queues
            .get(host_id)?
            .values()
            .flatten()
            .find(|q| q.id == id)
    }

    pub fn dialog(&self) -> Option<&PromptDialogRequest> {
        self.dialog.as_ref()
    }

    /// Changes whenever a dialog is opened.
    pub fn dialog_seq(&self) -> u64 {
        self.dialog_seq
    }

    // ── Queue mirror ────────────────────────────────────────────────────

    fn set_queue(
        &mut self,
        host_id: &str,
        pane: PaneId,
        prompts: Vec<QueuedPrompt>,
        cx: &mut Context<Self>,
    ) {
        *self.revisions.entry(host_id.to_owned()).or_default() += 1;
        let host = self.queues.entry(host_id.to_owned()).or_default();
        if prompts.is_empty() {
            host.remove(&pane);
        } else {
            host.insert(pane, prompts);
        }
        cx.notify();
    }

    fn group_by_pane(prompts: Vec<QueuedPrompt>) -> BTreeMap<PaneId, Vec<QueuedPrompt>> {
        let mut host: BTreeMap<PaneId, Vec<QueuedPrompt>> = BTreeMap::new();
        for p in prompts {
            host.entry(p.pane).or_default().push(p);
        }
        host
    }

    /// `onPromptEvent`: a daemon event.
    pub fn on_event(&mut self, host_id: &str, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::PromptQueue {
                pane,
                prompts,
                sent,
            } => {
                let fired = sent.and_then(|id| {
                    self.queue(host_id, *pane)
                        .iter()
                        .find(|p| p.id == id)
                        .cloned()
                });
                self.set_queue(host_id, *pane, prompts.clone(), cx);
                if sent.is_some() {
                    self.toast_sent(host_id, *pane, fired.as_ref(), cx);
                }
            }
            Event::PaneClosed { pane } => self.set_queue(host_id, *pane, Vec::new(), cx),
            _ => {}
        }
    }

    fn toast_sent(&self, host_id: &str, pane: PaneId, fired: Option<&QueuedPrompt>, cx: &mut App) {
        let info = self
            .store
            .read(cx)
            .pane(host_id, pane)
            .map(|p| p.info.clone());
        let title = match &info {
            Some(i) if !i.title.is_empty() => format!("Queued prompt sent to {}", i.title),
            Some(_) => format!("Queued prompt sent to pane {}", pane.0),
            None => "Queued prompt sent".to_owned(),
        };
        let mut toast = NewToast::info(title);
        if let Some(p) = fired {
            toast = toast.body(prompt_preview(&p.text, PREVIEW_MAX));
        }
        let extra = ToastExtra {
            attention: None,
            target: Some(ToastTarget {
                host_id: host_id.to_owned(),
                worktree: info.and_then(|i| i.worktree.map(|w| w.0)),
                pane,
            }),
        };
        self.toaster
            .push_with(cx, toast, Some(Duration::from_millis(5000)), extra);
    }

    /// Lists the queues of hosts that just connected; forgets hosts gone.
    fn sync_hosts(&mut self, cx: &mut Context<Self>) {
        let (want, gone): (Vec<String>, Vec<String>) = {
            let store = self.store.read(cx);
            let mut want = Vec::new();
            for (id, h) in &store.hosts {
                if has_prompts(Some(h)) {
                    if !self.loaded.contains(id) {
                        want.push(id.clone());
                    }
                } else if !h.connected() {
                    // Reload on the way back (the daemon may have sent some
                    // meanwhile, or be a new instance with no queues).
                    self.loaded.remove(id);
                }
            }
            let gone = self
                .loaded
                .iter()
                .filter(|id| !store.hosts.contains_key(*id))
                .cloned()
                .collect();
            (want, gone)
        };
        for id in gone {
            self.loaded.remove(&id);
            if self.queues.remove(&id).is_some() {
                cx.notify();
            }
        }
        for id in want {
            self.loaded.insert(id.clone());
            self.load_host(id, cx).detach();
        }
    }

    /// Lists a host's queues; a list overtaken by a queue change is taken
    /// again (at most [`LOAD_ATTEMPTS`] times, then merged under what the
    /// events said).
    pub fn load_host(&mut self, host_id: String, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            for attempt in 1..=LOAD_ATTEMPTS {
                let Ok((rev, fut)) = this.update(cx, |this, _| {
                    (
                        this.revisions.get(&host_id).copied().unwrap_or(0),
                        this.api.list(&host_id),
                    )
                }) else {
                    return;
                };
                let list = match fut.await {
                    Ok(l) => l,
                    Err(err) => {
                        tracing::warn!(host = %host_id, error = %err, "[civet] queued prompts");
                        return;
                    }
                };
                let done = this
                    .update(cx, |this, cx| {
                        let now = this.revisions.get(&host_id).copied().unwrap_or(0);
                        if now == rev {
                            this.queues
                                .insert(host_id.clone(), Self::group_by_pane(list));
                            cx.notify();
                            return true;
                        }
                        if attempt == LOAD_ATTEMPTS {
                            // Still changing: the panes it changed are newer
                            // here; take the rest.
                            let mut merged = Self::group_by_pane(list);
                            if let Some(known) = this.queues.get(&host_id) {
                                merged.extend(known.iter().map(|(k, v)| (*k, v.clone())));
                            }
                            this.queues.insert(host_id.clone(), merged);
                            cx.notify();
                            return true;
                        }
                        false
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }
            }
        })
    }

    // ── Sidebar selection ───────────────────────────────────────────────

    /// ⌘-click on a sidebar worktree row (wsKey).
    pub fn toggle_selected(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.selected.iter().position(|k| k == key) {
            self.selected.remove(i);
        } else {
            self.selected.push(key.to_owned());
        }
        cx.notify();
    }

    pub fn clear_selected(&mut self, cx: &mut Context<Self>) {
        if !self.selected.is_empty() {
            self.selected.clear();
            cx.notify();
        }
    }

    // ── Dialog ──────────────────────────────────────────────────────────

    pub fn open_dialog(&mut self, dialog: PromptDialogRequest, cx: &mut Context<Self>) {
        self.dialog = Some(dialog);
        self.dialog_seq += 1;
        cx.notify();
    }

    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialog.take().is_some() {
            cx.notify();
        }
    }

    /// The live agent panes of worktrees (wsKeys), as dialog targets.
    pub fn agent_targets(&self, keys: &[String], cx: &App) -> Vec<PaneRef> {
        let store = self.store.read(cx);
        keys.iter()
            .flat_map(|key| {
                let (host_id, worktree) = split_key(key);
                agent_panes_of(store.panes.get(host_id), worktree)
                    .into_iter()
                    .map(|p| PaneRef {
                        host_id: host_id.to_owned(),
                        pane: p.id,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// `openSendPrompt`: "Send prompt" with the sidebar selection checked,
    /// else `keys` (a row's context menu), else the active worktree's
    /// agents. This is ⇧⌘B.
    pub fn open_send_prompt(&mut self, keys: Option<&[String]>, cx: &mut Context<Self>) {
        let from: Vec<String> = if !self.selected.is_empty() {
            self.selected.clone()
        } else if let Some(k) = keys {
            k.to_vec()
        } else {
            self.store.read(cx).active_key().into_iter().collect()
        };
        let targets = self.agent_targets(&from, cx);
        self.open_dialog(
            PromptDialogRequest::Send {
                targets,
                when: None,
            },
            cx,
        );
    }

    // ── Actions ─────────────────────────────────────────────────────────

    fn upsert_queued(&mut self, host_id: &str, p: QueuedPrompt, cx: &mut Context<Self>) {
        let mut cur = self.queue(host_id, p.pane).to_vec();
        match cur.iter_mut().find(|q| q.id == p.id) {
            Some(q) => *q = p.clone(),
            None => cur.push(p.clone()),
        }
        self.set_queue(host_id, p.pane, cur, cx);
    }

    /// `broadcastPrompt`: sends `text` to every target now, or queues it on
    /// each with `when`'s trigger. Per-pane failures don't stop the others;
    /// one toast sums it up.
    pub fn broadcast(
        &mut self,
        targets: &[PaneRef],
        text: String,
        when: PromptWhen,
        cx: &mut Context<Self>,
    ) -> Task<BroadcastOutcome> {
        let mut seen = HashSet::new();
        let unique: Vec<PaneRef> = targets
            .iter()
            .filter(|t| seen.insert(t.key()))
            .cloned()
            .collect();
        enum Sent {
            Now,
            Queued(QueuedPrompt),
        }
        let futs: Vec<LocalBoxFuture<'static, Result<Sent, CmdError>>> = unique
            .iter()
            .map(|t| -> LocalBoxFuture<'static, Result<Sent, CmdError>> {
                match when {
                    PromptWhen::Now => {
                        let f = self.api.send(&t.host_id, t.pane, text.clone());
                        Box::pin(async move { f.await.map(|()| Sent::Now) })
                    }
                    PromptWhen::Queued(trigger) => {
                        let f = self.api.queue(&t.host_id, t.pane, text.clone(), trigger);
                        Box::pin(async move { f.await.map(Sent::Queued) })
                    }
                }
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let results = futures::future::join_all(futs).await;
            let mut outcome = BroadcastOutcome::default();
            let _ = this.update(cx, |this, cx| {
                for (t, r) in unique.into_iter().zip(results) {
                    match r {
                        Ok(sent) => {
                            outcome.ok += 1;
                            if let Sent::Queued(p) = sent {
                                // The promptQueue event follows; show it now.
                                this.upsert_queued(&t.host_id, p, cx);
                            }
                        }
                        Err(err) => outcome.failed.push((t, err.message)),
                    }
                }
                let s = broadcast_summary(when, &outcome);
                let mut toast = if s.error {
                    NewToast::error(s.title)
                } else {
                    NewToast::info(s.title)
                };
                if let Some(body) = s.body {
                    toast = toast.body(body);
                }
                let ttl = if outcome.failed.is_empty() {
                    3000
                } else {
                    9000
                };
                this.toaster
                    .push(cx, toast, Some(Duration::from_millis(ttl)));
            });
            outcome
        })
    }

    /// `requeuePrompt`: queue `text` again on its pane (a "Send now" that
    /// took it off the queue and then failed). None (after an error toast)
    /// if that fails too.
    pub fn requeue(
        &mut self,
        host_id: &str,
        pane: PaneId,
        text: String,
        trigger: PromptTrigger,
        cx: &mut Context<Self>,
    ) -> Task<Option<QueuedPrompt>> {
        let fut = self.api.queue(host_id, pane, text, trigger);
        let h = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            this.update(cx, |this, cx| match res {
                Ok(p) => {
                    this.upsert_queued(&h, p.clone(), cx);
                    Some(p)
                }
                Err(err) => {
                    this.toaster
                        .error(cx, "Could not put the prompt back in the queue", &err);
                    None
                }
            })
            .ok()
            .flatten()
        })
    }

    /// `editQueuedPrompt`: the error is toasted and returned.
    pub fn edit_queued(
        &mut self,
        host_id: &str,
        id: u64,
        text: String,
        trigger: PromptTrigger,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let fut = self.api.edit(host_id, id, text, trigger);
        let h = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            this.update(cx, |this, cx| match res {
                Ok(p) => {
                    this.upsert_queued(&h, p, cx);
                    Ok(())
                }
                Err(err) => {
                    this.toaster
                        .error(cx, "Could not change the queued prompt", &err);
                    Err(err)
                }
            })
            .map_err(super::store::gone)?
        })
    }

    /// [`Self::cancel_queued`] by id (the sidebar's ×); false if it is no
    /// longer queued.
    pub fn cancel(&mut self, host_id: &str, id: u64, cx: &mut Context<Self>) -> Task<bool> {
        match self.find(host_id, id).cloned() {
            Some(p) => self.cancel_queued(host_id, &p, cx),
            None => Task::ready(false),
        }
    }

    /// `cancelQueuedPrompt`: false (after an error toast) if it could not be
    /// cancelled, e.g. it was just sent.
    pub fn cancel_queued(
        &mut self,
        host_id: &str,
        prompt: &QueuedPrompt,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let fut = self.api.cancel(host_id, prompt.id);
        let (h, id, pane) = (host_id.to_owned(), prompt.id, prompt.pane);
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            this.update(cx, |this, cx| match res {
                Ok(()) => {
                    let cur: Vec<QueuedPrompt> = this
                        .queue(&h, pane)
                        .iter()
                        .filter(|q| q.id != id)
                        .cloned()
                        .collect();
                    this.set_queue(&h, pane, cur, cx);
                    true
                }
                Err(err) => {
                    this.toaster
                        .error(cx, "Could not cancel the queued prompt", &err);
                    false
                }
            })
            .unwrap_or(false)
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
