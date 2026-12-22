//! [`Servers`]: runs the live thread's servers (`logic::servers`): its
//! backend, the one-way sync of its files to the original checkout on This
//! Mac, and the UI there.
//!
//! One thread is live at a time (prefs `live_servers`: the panes and the sync
//! outlive the app). [`Servers::run`] makes another one live: it checks the
//! checkout for edits a sync would overwrite, stops what can't be shared,
//! starts the backend, syncs, and keeps the UI when it runs in the same
//! place (its dev server reloads). The panes belong to no worktree (they
//! are listed in no sidebar); the thread shows them in its Backend and UI
//! tabs. A server's port on another machine is forwarded to the same port
//! here.
//!
//! The machine calls go through [`ServerOps`].

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use civet_client::checkout_sync::{
    self, Listeners, Mutagen, SyncRequest, SyncSource, SyncStatus, UnsyncedFile,
};
use civet_client::error::CmdError;
use civet_client::events::{HostState, HostTarget, PortsStatus};
use civet_proto::{CommandSpec, KillSignal, PaneId, PaneInfo, SpawnPaneRequest};
use gpui::{App, AsyncApp, Context, Entity, Subscription, Task, WeakEntity};

use super::fileops::is_local_host;
use super::files::SourceFuture;
use super::layout::WorktreeRef;
use super::ports::local_url;
use super::prefs::{PrefValues, Prefs};
use super::saved_hosts::SavedHosts;
use super::store::{DEFAULT_SPAWN_SIZE, Store, StoreEvent, Tab, is_folder_repo, ws_key, wt_key};
use super::toasts::Toaster;
use crate::client::Client;
use crate::logic::servers::{
    LiveServers, Machine, Part, Phase, Placement, Row, RowState, RunningServer, RunsIn,
    ServerConfig, ServerKind, ServerPane, Step, StepKey, StepState, begin_step, other_ports_text,
    since,
};
use crate::logic::threads;
use crate::logic::worktree_view::{agent_name, agent_title, now_ms, worktree_branch};

/// The local host's id.
const THIS_MAC: &str = "local";
/// How long a server may take to listen on its port.
const START_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a stopped server's port may stay taken.
const FREE_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(400);
/// Polls between looks at which other ports a starting server opened.
const PORTS_EVERY: u32 = 5;
/// How often the sync's state is read.
const SYNC_POLL: Duration = Duration::from_secs(4);

/// What the model asks of the machines.
pub trait ServerOps {
    fn spawn(&self, host: &str, req: SpawnPaneRequest) -> SourceFuture<PaneInfo>;
    fn kill(&self, host: &str, pane: PaneId) -> SourceFuture<()>;
    /// Forwards `port` of the host to the same one here.
    fn forward(&self, host: &str, port: u16) -> SourceFuture<()>;
    fn stop_forward(&self, host: &str, port: u16);
    /// Something listens on `port` here.
    fn port_open(&self, port: u16) -> SourceFuture<bool>;
    /// The ports here that connecting to `source` takes.
    fn sync_forwards(&self, source: SyncSource) -> SourceFuture<Vec<u16>>;
    /// The ports programs in `dir` on This Mac listen on, and ssh's.
    fn listeners(&self, dir: &str) -> SourceFuture<Listeners>;
    fn sync_start(&self, req: SyncRequest) -> SourceFuture<()>;
    fn sync_stop(&self, checkout: &str) -> SourceFuture<()>;
    fn sync_resume(&self, checkout: &str) -> SourceFuture<()>;
    fn sync_status(&self, checkout: &str) -> SourceFuture<SyncStatus>;
    /// `trees`: where Civet keeps the trees.
    fn snapshot(&self, checkout: &str, trees: PathBuf) -> SourceFuture<String>;
    /// Fails when the user's own sync uses the checkout.
    fn unsynced(
        &self,
        checkout: &str,
        base: Option<String>,
        trees: PathBuf,
        skip: Vec<String>,
    ) -> SourceFuture<Vec<UnsyncedFile>>;
    fn stash(&self, checkout: &str, files: Vec<String>, message: String) -> SourceFuture<()>;
    fn open_url(&self, url: String) -> SourceFuture<()>;
}

impl ServerOps for Client {
    fn spawn(&self, host: &str, req: SpawnPaneRequest) -> SourceFuture<PaneInfo> {
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.spawn_pane(&h, req).await }))
    }

    fn kill(&self, host: &str, pane: PaneId) -> SourceFuture<()> {
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move {
            match m.kill_pane(&h, pane, Some(KillSignal::Hangup)).await {
                Err(e) if e.code != "notFound" => Err(e),
                _ => Ok(()),
            }
        }))
    }

    fn forward(&self, host: &str, port: u16) -> SourceFuture<()> {
        let h = host.to_owned();
        Box::pin(
            self.call(
                move |m| async move { m.forward_port(&h, port, Some(port)).await.map(|_| ()) },
            ),
        )
    }

    fn stop_forward(&self, host: &str, port: u16) {
        if let Err(e) = self.hosts.stop_forward(host, port) {
            tracing::debug!(host, port, error = %e, "servers: stopping a forward");
        }
    }

    fn port_open(&self, port: u16) -> SourceFuture<bool> {
        Box::pin(self.call(move |_| async move { Ok(checkout_sync::port_open(port).await) }))
    }

    fn listeners(&self, dir: &str) -> SourceFuture<Listeners> {
        let d = dir.to_owned();
        Box::pin(self.call(move |_| async move { Ok(checkout_sync::listeners(&d).await) }))
    }

    fn sync_forwards(&self, source: SyncSource) -> SourceFuture<Vec<u16>> {
        Box::pin(
            self.call(move |_| async move { Ok(checkout_sync::forwarded_ports(&source).await) }),
        )
    }

    fn sync_start(&self, req: SyncRequest) -> SourceFuture<()> {
        Box::pin(self.call(move |_| async move { Mutagen::find()?.start(&req).await }))
    }

    fn sync_stop(&self, checkout: &str) -> SourceFuture<()> {
        let c = checkout.to_owned();
        Box::pin(self.call(move |_| async move { Mutagen::find()?.stop(&c).await }))
    }

    fn sync_resume(&self, checkout: &str) -> SourceFuture<()> {
        let c = checkout.to_owned();
        Box::pin(self.call(move |_| async move { Mutagen::find()?.resume(&c).await }))
    }

    fn sync_status(&self, checkout: &str) -> SourceFuture<SyncStatus> {
        let c = checkout.to_owned();
        Box::pin(self.call(move |_| async move { Mutagen::find()?.status(&c).await }))
    }

    fn snapshot(&self, checkout: &str, trees: PathBuf) -> SourceFuture<String> {
        let c = checkout.to_owned();
        Box::pin(self.call(move |_| async move { checkout_sync::snapshot(&c, &trees).await }))
    }

    fn unsynced(
        &self,
        checkout: &str,
        base: Option<String>,
        trees: PathBuf,
        skip: Vec<String>,
    ) -> SourceFuture<Vec<UnsyncedFile>> {
        let c = checkout.to_owned();
        Box::pin(self.call(move |_| async move {
            // First: nothing to stash for a sync that can't start.
            Mutagen::find()?.check_free(&c).await?;
            checkout_sync::unsynced(&c, base.as_deref(), &trees, &skip).await
        }))
    }

    fn stash(&self, checkout: &str, files: Vec<String>, message: String) -> SourceFuture<()> {
        let c = checkout.to_owned();
        Box::pin(
            self.call(move |_| async move { checkout_sync::stash(&c, &files, &message).await }),
        )
    }

    fn open_url(&self, url: String) -> SourceFuture<()> {
        Box::pin(self.call(move |_| async move { civet_client::open::open_local_url(&url).await }))
    }
}

/// How a run treats what is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Keeps servers that already run in the right place.
    Start,
    /// Starts every server again.
    Restart,
    /// As Start, the edits on This Mac stashed first.
    Stash,
}

/// Everything a run needs, resolved.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    target: WorktreeRef,
    repo: String,
    title: String,
    branch: String,
    config: ServerConfig,
    backend: Option<Placement>,
    ui: Option<Placement>,
    sync: Option<(SyncSource, String)>,
}

impl Plan {
    fn placement(&self, kind: ServerKind) -> Option<&Placement> {
        match kind {
            ServerKind::Backend => self.backend.as_ref(),
            ServerKind::Ui => self.ui.as_ref(),
        }
    }

    fn checkout(&self) -> Option<&str> {
        self.sync.as_ref().map(|(_, c)| c.as_str())
    }
}

/// Why a run ended early.
enum Halt {
    Dirty(Vec<UnsyncedFile>),
    Failed(String),
    /// The user asked for something else (the job's `next`).
    Interrupted,
}

impl From<CmdError> for Halt {
    fn from(e: CmdError) -> Self {
        Self::Failed(e.message)
    }
}

/// A run in progress, or how the last one ended early.
#[derive(Debug)]
struct Job {
    target: WorktreeRef,
    steps: Vec<Step>,
    end: Option<Phase>,
    /// While it runs.
    task: Option<Task<()>>,
    /// What to do instead, at its next step.
    next: Option<Next>,
    /// The ports a server opened while its own stays closed.
    other_ports: Option<(ServerKind, Vec<u16>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Stop,
    Rerun,
}

/// What the panel and the pill show for a thread.
#[derive(Debug, Clone, PartialEq)]
pub struct ServersView {
    pub target: WorktreeRef,
    pub repo: String,
    pub project: String,
    pub phase: Phase,
    pub rows: Vec<Row>,
    /// The port "Open localhost:…" opens.
    pub port: Option<u16>,
    /// The ports a server opened instead of the one in its settings.
    pub other_ports: Option<(ServerKind, Vec<u16>)>,
}

pub struct Servers {
    ops: Rc<dyn ServerOps>,
    store: Entity<Store>,
    prefs: Entity<Prefs>,
    saved_hosts: Entity<SavedHosts>,
    toaster: Toaster,
    /// Where the sync configurations go.
    dir: PathBuf,
    /// The title bar's panel is open.
    pub panel_open: bool,
    /// The project whose servers Settings should open.
    pub to_edit: Option<(String, String)>,
    job: Option<Job>,
    stopping: bool,
    /// The live checkout's sync, as last read (None: not yet).
    sync: Option<SyncStatus>,
    down_since: Option<u64>,
    watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for Servers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Servers")
            .field("job", &self.job)
            .field("sync", &self.sync)
            .finish_non_exhaustive()
    }
}

/// The title of the thread in a worktree (its agent's), else its branch.
pub fn thread_label(store: &Store, prefs: &PrefValues, host_id: &str, worktree: &str) -> String {
    let mut panes = store.panes_of_worktree(host_id, worktree);
    panes.sort_by_key(|p| p.id);
    panes
        .into_iter()
        .find(|p| threads::is_thread(p.agent.as_deref(), p.prompt.as_deref(), p.status, p.exited))
        .map(|p| {
            let key = threads::thread_key(host_id, p.id, p.created_at_ms);
            prefs.thread_titles.get(&key).cloned().unwrap_or_else(|| {
                threads::thread_title(agent_title(p), p.prompt.clone(), &agent_name(p))
            })
        })
        .or_else(|| store.worktree(host_id, worktree).map(worktree_branch))
        .unwrap_or_default()
}

/// The machine's name in the panel.
pub fn machine_label(store: &Store, host_id: &str) -> String {
    if is_local_host(host_id) {
        "This Mac".into()
    } else {
        store.host_label(host_id)
    }
}

/// The project's main checkout on `on`: its own there, the configured one on
/// This Mac, else the main checkout of the git project of the same name.
pub fn original_checkout(
    store: &Store,
    config: &ServerConfig,
    host_id: &str,
    repo: &str,
    on: &str,
) -> Option<String> {
    let main = |repo: &str| {
        store
            .worktrees
            .get(&wt_key(on, repo))?
            .iter()
            .find(|w| w.is_main)
            .map(|w| w.path.trim_end_matches('/').to_owned())
    };
    if on == host_id {
        return main(repo);
    }
    let typed = config.checkout.trim().trim_end_matches('/');
    if is_local_host(on) && !typed.is_empty() {
        return Some(match typed.strip_prefix("~/") {
            Some(rest) => {
                let home = std::env::var("HOME").unwrap_or_default();
                format!("{home}/{rest}")
            }
            None => typed.to_owned(),
        });
    }
    let name = &store.repo(host_id, repo)?.repo.name;
    let twin = store
        .repos
        .get(on)?
        .iter()
        .find(|r| r.repo.name == *name && !is_folder_repo(Some(r)))?;
    main(&twin.repo.id.0)
}

impl Servers {
    pub fn new(
        ops: Rc<dyn ServerOps>,
        store: Entity<Store>,
        prefs: Entity<Prefs>,
        saved_hosts: Entity<SavedHosts>,
        toaster: Toaster,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.subscribe(&store, |this, _, e: &StoreEvent, cx| {
                if let StoreEvent::HostState {
                    host_id,
                    prev,
                    state,
                } = e
                {
                    this.on_host_state(&host_id.clone(), *prev, *state, cx);
                }
            }),
            cx.observe(&store, |this, _, cx| this.follow_store(cx)),
            cx.observe(&prefs, |this, _, cx| {
                // The threads view was turned off: nothing would show that
                // files still sync, nor stop it.
                if !this.prefs.read(cx).get().threads_sidebar {
                    this.stop(cx);
                }
            }),
        ];
        let mut this = Self {
            ops,
            store,
            prefs,
            saved_hosts,
            toaster,
            dir,
            panel_open: false,
            to_edit: None,
            job: None,
            stopping: false,
            sync: None,
            down_since: None,
            watch: None,
            _subs: subs,
        };
        this.watch_sync(cx);
        this
    }

    /// Other machine calls (tests).
    #[cfg(test)]
    pub(crate) fn set_ops(&mut self, ops: Rc<dyn ServerOps>) {
        self.ops = ops;
    }

    // ── Reading ─────────────────────────────────────────────────────────

    pub fn live<'a>(&self, cx: &'a App) -> Option<&'a LiveServers> {
        self.prefs.read(cx).get().live_servers.as_ref()
    }

    pub fn config(&self, host_id: &str, repo: &str, cx: &App) -> ServerConfig {
        let prefs = self.prefs.read(cx).get();
        prefs
            .servers
            .get(&wt_key(host_id, repo))
            .cloned()
            .unwrap_or_default()
    }

    /// The live thread's title now.
    pub fn live_title(&self, cx: &App) -> Option<String> {
        let l = self.live(cx)?;
        let store = self.store.read(cx);
        let now = thread_label(store, self.prefs.read(cx).get(), &l.host_id, &l.worktree);
        Some(if now.is_empty() { l.title.clone() } else { now })
    }

    fn running(&self) -> bool {
        self.stopping || self.job.as_ref().is_some_and(|j| j.task.is_some())
    }

    /// Whether a started server's pane still runs (None: its host's panes
    /// aren't known).
    fn alive(&self, s: &RunningServer, cx: &App) -> Option<bool> {
        let store = self.store.read(cx);
        if !store.is_connected(&s.pane.host_id) {
            return None;
        }
        let panes = store.panes.get(&s.pane.host_id)?;
        Some(
            panes
                .get(&s.pane.pane)
                .is_some_and(|p| p.created_at_ms == s.pane.started_ms && !p.exited),
        )
    }

    /// The first machine of the live thread that isn't connected.
    fn lost_host(&self, l: &LiveServers, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        [Some(&l.host_id)]
            .into_iter()
            .chain(
                [ServerKind::Backend, ServerKind::Ui].map(|k| l.server(k).map(|s| &s.pane.host_id)),
            )
            .flatten()
            .find(|h| !store.is_connected(h))
            .cloned()
    }

    fn sync_ok(&self) -> bool {
        !matches!(
            self.sync,
            Some(SyncStatus::Stopped(_) | SyncStatus::Missing)
        )
    }

    /// Whether the live thread's machine and sync are there and its servers
    /// run.
    pub fn healthy(&self, cx: &App) -> bool {
        self.live(cx)
            .is_some_and(|l| self.live_phase(l, cx) == Phase::Here)
    }

    fn live_phase(&self, l: &LiveServers, cx: &App) -> Phase {
        let store = self.store.read(cx);
        if let Some(h) = self.lost_host(l, cx) {
            let host = machine_label(store, &h);
            let when = match self.down_since {
                Some(t) => format!("{host} disconnected {}.", since(t, now_ms())),
                None => format!("{host} isn't connected."),
            };
            let ui =
                l.ui.as_ref()
                    .is_some_and(|u| self.alive(u, cx) == Some(true));
            return Phase::Down {
                message: if ui && l.checkout.is_some() {
                    format!(
                        "{when} The UI is still up, but it's showing the last code that synced."
                    )
                } else {
                    when
                },
            };
        }
        for kind in [ServerKind::Backend, ServerKind::Ui] {
            if l.server(kind)
                .is_some_and(|s| self.alive(s, cx) == Some(false))
            {
                return Phase::Exited { kind };
            }
        }
        if !l.complete {
            return Phase::Failed {
                steps: Vec::new(),
                error: "The last run didn't finish.".into(),
            };
        }
        match &self.sync {
            Some(SyncStatus::Stopped(why)) if l.checkout.is_some() => Phase::Down {
                message: format!("{why}. The UI is showing the last code that synced."),
            },
            Some(SyncStatus::Missing) if l.checkout.is_some() => Phase::Down {
                message: "The sync session is gone. The UI is showing the last code that synced."
                    .into(),
            },
            _ => Phase::Here,
        }
    }

    /// What the panel shows for a thread: None where servers don't apply (a
    /// folder without git, the threads view off).
    pub fn view(&self, target: &WorktreeRef, cx: &App) -> Option<ServersView> {
        let prefs = self.prefs.read(cx).get();
        if !prefs.threads_sidebar {
            return None;
        }
        let store = self.store.read(cx);
        let (repo, wt) = store.worktree_info(&target.host_id, &target.worktree)?;
        if is_folder_repo(Some(repo)) {
            return None;
        }
        let config = self.config(&target.host_id, &repo.repo.id.0, cx);
        let live = self.live(cx);
        let here = live.filter(|l| l.is(&target.host_id, &target.worktree));
        let job = self.job.as_ref().filter(|j| j.target == *target);
        let port = here
            .and_then(|l| l.open_port)
            .or_else(|| config.open_port());
        let interrupted = job.is_some_and(|j| j.next == Some(Next::Stop));
        let phase = if interrupted || self.stopping && (here.is_some() || live.is_none()) {
            Phase::Stopping
        } else if let Some(j) = job {
            j.end.clone().unwrap_or_else(|| Phase::Switching {
                steps: j.steps.clone(),
                tab: port,
            })
        } else if let Some(l) = here {
            self.live_phase(l, cx)
        } else if !config.is_set() {
            Phase::NoConfig
        } else if live.is_some() {
            Phase::Away {
                title: self.live_title(cx).unwrap_or_default(),
            }
        } else {
            Phase::Idle
        };
        let branch = worktree_branch(wt);
        let rows = self.rows(target, &branch, &config, here, cx);
        Some(ServersView {
            target: target.clone(),
            repo: repo.repo.id.0.clone(),
            project: repo.repo.name.clone(),
            phase,
            rows,
            port,
            other_ports: job.and_then(|j| j.other_ports.clone()),
        })
    }

    fn rows(
        &self,
        target: &WorktreeRef,
        branch: &str,
        config: &ServerConfig,
        here: Option<&LiveServers>,
        cx: &App,
    ) -> Vec<Row> {
        let store = self.store.read(cx);
        let away = self.live(cx).filter(|_| here.is_none());
        let lost = here.is_some_and(|l| self.lost_host(l, cx).is_some());
        let row = |kind: ServerKind| {
            let spec = config.spec(kind);
            let running = here.and_then(|l| l.server(kind));
            if !spec.is_set() && running.is_none() {
                return None;
            }
            let host = match &spec.machine {
                Machine::Thread => target.host_id.clone(),
                Machine::ThisMac => THIS_MAC.to_owned(),
                Machine::Host(h) => h.clone(),
            };
            let place = match spec.runs_in {
                RunsIn::Worktree => branch.to_owned(),
                RunsIn::Original => "original checkout".to_owned(),
            };
            let state = match running {
                Some(s) => match self.alive(s, cx) {
                    None => RowState::Unreachable,
                    Some(false) => RowState::Exited,
                    Some(true)
                        if kind == ServerKind::Ui
                            && here.is_some_and(|l| l.checkout.is_some())
                            && (lost || !self.sync_ok()) =>
                    {
                        RowState::OldCode
                    }
                    Some(true) => RowState::Ready,
                },
                // A UI both threads share stays up.
                None => match away.and_then(|l| l.server(kind)) {
                    Some(s)
                        if kind == ServerKind::Ui
                            && spec.runs_in == RunsIn::Original
                            && self.alive(s, cx) == Some(true) =>
                    {
                        RowState::Ready
                    }
                    _ => RowState::Off,
                },
            };
            Some(Row {
                part: Part::Server(kind),
                detail: format!("{} · {place}", machine_label(store, &host)),
                state,
            })
        };
        let sync = || {
            let on = match here {
                Some(l) => l.checkout.is_some(),
                None => config.sync,
            };
            on.then(|| Row {
                part: Part::Sync,
                detail: format!(
                    "{} to This Mac, one way",
                    machine_label(store, &target.host_id)
                ),
                state: match (here, away) {
                    (Some(l), _) if lost || !l.complete => RowState::Stopped,
                    (Some(_), _) => match &self.sync {
                        Some(SyncStatus::UpToDate) => RowState::UpToDate,
                        Some(SyncStatus::Stopped(_) | SyncStatus::Missing) => RowState::Stopped,
                        _ => RowState::Syncing,
                    },
                    (None, Some(l)) if l.checkout.is_some() => RowState::AnotherThread,
                    _ => RowState::Off,
                },
            })
        };
        [row(ServerKind::Backend), sync(), row(ServerKind::Ui)]
            .into_iter()
            .flatten()
            .collect()
    }

    /// The live thread syncing into this checkout, by title: its files would
    /// overwrite work done there.
    pub fn syncing_into(&self, host_id: &str, worktree: &str, cx: &App) -> Option<String> {
        let checkout = self.live(cx)?.checkout.as_deref()?;
        let path = &self.store.read(cx).worktree(host_id, worktree)?.path;
        (is_local_host(host_id) && path.trim_end_matches('/') == checkout)
            .then(|| self.live_title(cx))
            .flatten()
    }

    // ── The panel ───────────────────────────────────────────────────────

    pub fn set_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.panel_open != open {
            self.panel_open = open;
            // What was asked or failed is read; the next look starts fresh.
            if !open && self.job.as_ref().is_some_and(|j| j.task.is_none()) {
                self.job = None;
            }
            cx.notify();
        }
    }

    /// ⌥R: runs or switches where that is what's next, else shows or hides
    /// the panel. "Ask before switching": the panel, which says what is
    /// live, asks. False where servers don't apply.
    pub fn shortcut(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.store.read(cx).active.clone() else {
            return false;
        };
        let Some(v) = self.view(&target, cx) else {
            return false;
        };
        let ask = self.config(&target.host_id, &v.repo, cx).ask_before_switch;
        let go = match v.phase {
            Phase::Idle => true,
            Phase::Away { .. } => !ask || self.panel_open,
            _ => false,
        };
        if go {
            self.set_panel_open(true, cx);
            self.run(target, RunMode::Start, cx);
        } else {
            self.set_panel_open(!self.panel_open, cx);
        }
        true
    }

    /// Forgets a run that ended early (Cancel).
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.job.as_ref().is_some_and(|j| j.task.is_none()) {
            self.job = None;
            cx.notify();
        }
    }

    pub fn open_in_browser(&mut self, port: u16, cx: &mut Context<Self>) {
        let url = local_url(port);
        let open = self.ops.open_url(url.clone());
        cx.spawn(async move |this, cx| {
            if let Err(e) = open.await {
                let _ = this.update(cx, |s, cx| {
                    s.toaster
                        .error(cx, format!("Could not open {url}"), &e.message)
                });
            }
        })
        .detach();
    }

    /// Shows a server's tab (its log) in the live thread.
    pub fn show_log(&mut self, kind: ServerKind, cx: &mut Context<Self>) {
        let Some(l) = self.live(cx).cloned() else {
            return;
        };
        let Some(s) = l.server(kind) else { return };
        if self
            .store
            .read(cx)
            .pane(&s.pane.host_id, s.pane.pane)
            .is_none()
        {
            return;
        }
        self.store.update(cx, |st, cx| {
            let key = ws_key(&l.host_id, &l.worktree);
            st.show_server_tab(&key, kind, &s.pane.host_id, s.pane.pane, true, cx)
        });
        self.set_panel_open(false, cx);
    }

    // ── Changing ────────────────────────────────────────────────────────

    fn set_live(&mut self, live: Option<LiveServers>, cx: &mut Context<Self>) {
        self.prefs
            .update(cx, |p, cx| p.update(cx, |v| v.live_servers = live));
        cx.notify();
    }

    fn edit_live(&mut self, f: impl FnOnce(&mut LiveServers), cx: &mut Context<Self>) {
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if let Some(l) = &mut v.live_servers {
                    f(l);
                }
            })
        });
        cx.notify();
    }

    fn plan(&self, target: &WorktreeRef, cx: &App) -> Result<Plan, String> {
        let store = self.store.read(cx);
        let (repo, wt) = store
            .worktree_info(&target.host_id, &target.worktree)
            .ok_or("This thread's worktree is gone.")?;
        let repo_id = repo.repo.id.0.clone();
        let name = &repo.repo.name;
        let config = self.config(&target.host_id, &repo_id, cx);
        if !config.is_set() {
            return Err("No servers set up for this project yet.".into());
        }
        if !store.is_connected(&target.host_id) {
            return Err(format!(
                "{} isn't connected.",
                machine_label(store, &target.host_id)
            ));
        }
        let original = |on: &str| {
            original_checkout(store, &config, &target.host_id, &repo_id, on).ok_or_else(|| {
                let on = machine_label(store, on);
                format!(
                    "Civet can't find {name}'s original checkout on {on}. Add the project there, or set its path in Server settings."
                )
            })
        };
        let place = |kind: ServerKind| -> Result<Option<Placement>, String> {
            let spec = config.spec(kind);
            if !spec.is_set() {
                return Ok(None);
            }
            let host_id = match &spec.machine {
                Machine::Thread => target.host_id.clone(),
                Machine::ThisMac => THIS_MAC.to_owned(),
                Machine::Host(h) => h.clone(),
            };
            if !store.is_connected(&host_id) {
                return Err(format!(
                    "The {} runs on {}, which isn't connected.",
                    kind.label(),
                    machine_label(store, &host_id)
                ));
            }
            let cwd = match spec.runs_in {
                RunsIn::Original => original(&host_id)?,
                RunsIn::Worktree if host_id == target.host_id => {
                    wt.path.trim_end_matches('/').to_owned()
                }
                RunsIn::Worktree => {
                    return Err(format!(
                        "The {} can't run in the thread's worktree on {}: the worktree is on {}. Change one of them in Server settings.",
                        kind.label(),
                        machine_label(store, &host_id),
                        machine_label(store, &target.host_id)
                    ));
                }
            };
            Ok(Some(Placement {
                host_id,
                cwd,
                command: spec.command.trim().to_owned(),
                port: spec.port,
            }))
        };
        let sync = if config.sync {
            let checkout = original(THIS_MAC)?;
            let path = wt.path.trim_end_matches('/').to_owned();
            let source = if is_local_host(&target.host_id) {
                SyncSource::Local(path.clone())
            } else if !config.sync_host.trim().is_empty() {
                SyncSource::Ssh {
                    destination: config.sync_host.trim().to_owned(),
                    port: None,
                    path: path.clone(),
                }
            } else {
                match self
                    .saved_hosts
                    .read(cx)
                    .get(&target.host_id)
                    .map(|h| h.target.clone())
                {
                    Some(HostTarget::Ssh {
                        destination, port, ..
                    }) => SyncSource::Ssh {
                        destination,
                        port,
                        path: path.clone(),
                    },
                    _ => SyncSource::Ssh {
                        destination: target.host_id.clone(),
                        port: None,
                        path: path.clone(),
                    },
                }
            };
            // A thread in the original checkout itself: nothing to copy.
            (source != SyncSource::Local(checkout.clone())).then_some((source, checkout))
        } else {
            None
        };
        Ok(Plan {
            target: target.clone(),
            repo: repo_id.clone(),
            title: thread_label(
                store,
                self.prefs.read(cx).get(),
                &target.host_id,
                &target.worktree,
            ),
            branch: worktree_branch(wt),
            backend: place(ServerKind::Backend)?,
            ui: place(ServerKind::Ui)?,
            sync,
            config,
        })
    }

    /// The running server `plan` can go on using.
    fn reusable(&self, plan: &Plan, kind: ServerKind, mode: RunMode, cx: &App) -> bool {
        mode != RunMode::Restart
            && self.live(cx).and_then(|l| l.server(kind)).is_some_and(|s| {
                Some(&s.at) == plan.placement(kind) && self.alive(s, cx) == Some(true)
            })
    }

    fn steps(&self, plan: &Plan, mode: RunMode, cx: &App) -> Vec<Step> {
        let live = self.live(cx);
        let step = |key, label: String| Step {
            key,
            label,
            state: StepState::Todo,
        };
        let mut out = Vec::new();
        let kinds = [ServerKind::Backend, ServerKind::Ui];
        let kept = kinds.map(|k| self.reusable(plan, k, mode, cx));
        if let Some(l) = live {
            let stops = kinds
                .iter()
                .zip(kept)
                .any(|(k, kept)| l.server(*k).is_some() && !kept);
            if stops {
                let what = if mode == RunMode::Restart {
                    "Stop the servers".into()
                } else if l.backend.is_some() && !kept[0] {
                    format!("Stop the backend on {}", l.branch)
                } else {
                    format!("Stop the UI of {}", l.branch)
                };
                out.push(step(StepKey::StopOld, what));
            }
        }
        let backend = plan.backend.as_ref().map(|b| {
            let place = match plan.config.backend.runs_in {
                RunsIn::Worktree => plan.branch.clone(),
                RunsIn::Original => {
                    format!(
                        "{}'s checkout",
                        machine_label(self.store.read(cx), &b.host_id)
                    )
                }
            };
            step(
                StepKey::Start(ServerKind::Backend),
                format!("Start the backend on {place}"),
            )
        });
        let sync = plan
            .sync
            .as_ref()
            .map(|_| step(StepKey::Sync, "Sync its files to This Mac".into()));
        // A backend that runs from the synced files waits for them.
        let from_sync = plan
            .backend
            .as_ref()
            .is_some_and(|b| is_local_host(&b.host_id) && plan.checkout() == Some(&b.cwd));
        if from_sync {
            out.extend(sync);
            out.extend(backend);
        } else {
            out.extend(backend);
            out.extend(sync);
        }
        if let Some(ui) = &plan.ui {
            let label = if kept[1] && plan.sync.is_some() {
                "UI reloads with the new code".into()
            } else {
                format!(
                    "Start the UI on {}",
                    machine_label(self.store.read(cx), &ui.host_id)
                )
            };
            out.push(step(StepKey::Start(ServerKind::Ui), label));
        }
        out
    }

    /// Makes a thread live (or repairs, restarts it).
    pub fn run(&mut self, target: WorktreeRef, mode: RunMode, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let plan = match self.plan(&target, cx) {
            Ok(p) => p,
            Err(error) => {
                self.job = Some(Job {
                    target,
                    steps: Vec::new(),
                    end: Some(Phase::Failed {
                        steps: Vec::new(),
                        error,
                    }),
                    task: None,
                    next: None,
                    other_ports: None,
                });
                cx.notify();
                return;
            }
        };
        let steps = self.steps(&plan, mode, cx);
        let task = cx.spawn(async move |this, cx| {
            let end = drive(&this, &plan, mode, cx).await;
            let _ = this.update(cx, |s, cx| s.run_ended(end, cx));
        });
        self.job = Some(Job {
            target,
            steps,
            end: None,
            task: Some(task),
            next: None,
            other_ports: None,
        });
        cx.notify();
    }

    fn run_ended(&mut self, end: Result<(), Halt>, cx: &mut Context<Self>) {
        let Some(job) = &mut self.job else { return };
        job.task = None;
        if let Some(next) = job.next {
            let target = job.target.clone();
            self.job = None;
            match next {
                Next::Rerun => self.run(target, RunMode::Start, cx),
                // Not another thread's, when nothing of it was touched yet.
                Next::Stop
                    if self
                        .live(cx)
                        .is_some_and(|l| l.is(&target.host_id, &target.worktree)) =>
                {
                    self.stop(cx);
                }
                Next::Stop => self.follow_store(cx),
            }
            cx.notify();
            return;
        }
        let error = match end {
            Ok(()) => {
                self.job = None;
                self.edit_live(|l| l.complete = true, cx);
                self.follow_store(cx);
                cx.notify();
                return;
            }
            Err(Halt::Dirty(files)) => {
                job.end = Some(Phase::Dirty { files });
                // Also when a new thread's run asks: the panel is how.
                let on_screen = self.store.read(cx).active.as_ref() == Some(&job.target);
                if on_screen {
                    self.panel_open = true;
                } else {
                    self.toaster.error(
                        cx,
                        "The servers were not switched",
                        &"Files on This Mac have unsynced edits: open the thread and choose Run",
                    );
                }
                cx.notify();
                return;
            }
            Err(Halt::Failed(e)) => e,
            Err(Halt::Interrupted) => {
                self.job = None;
                cx.notify();
                return;
            }
        };
        for s in &mut job.steps {
            if s.state == StepState::Running {
                s.state = StepState::Failed;
            }
        }
        job.end = Some(Phase::Failed {
            steps: job.steps.clone(),
            error: error.clone(),
        });
        if !self.panel_open {
            self.toaster.error(cx, "Could not run the servers", &error);
        }
        self.follow_store(cx);
        cx.notify();
    }

    /// "Run when a new thread is ready".
    pub fn run_new_thread(&mut self, target: WorktreeRef, cx: &mut Context<Self>) {
        if self.running() {
            self.toaster.error(
                cx,
                "The new thread's servers were not started",
                &"Another thread's are being started",
            );
            return;
        }
        self.run(target, RunMode::Start, cx);
    }

    /// Reconnect: the machine that is gone, else the sync.
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        let Some(l) = self.live(cx).cloned() else {
            return;
        };
        if let Some(h) = self.lost_host(&l, cx) {
            self.store
                .update(cx, |s, cx| s.reconnect_host(&h, cx))
                .detach();
            return;
        }
        // Gone, not only stopped: the whole run again, which first looks
        // for edits made since.
        if self.sync == Some(SyncStatus::Missing) {
            let target = WorktreeRef {
                host_id: l.host_id,
                worktree: l.worktree,
            };
            return self.run(target, RunMode::Start, cx);
        }
        if let Some(c) = l.checkout {
            let resume = self.ops.sync_resume(&c);
            self.sync = Some(SyncStatus::Syncing);
            cx.spawn(async move |this, cx| {
                let r = resume.await;
                let _ = this.update(cx, |s, cx| {
                    if let Err(e) = r {
                        s.toaster
                            .error(cx, "Could not reconnect the sync", &e.message);
                    }
                    s.watch_sync(cx);
                });
            })
            .detach();
            cx.notify();
        }
    }

    /// Ends a run on its way (false: none is). Not by dropping its task: a
    /// server or a sync being started would then run on, unknown.
    fn interrupt(&mut self, next: Next, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.job.as_mut().filter(|j| j.task.is_some()) else {
            return false;
        };
        if job.next != Some(next) && job.next != Some(Next::Stop) {
            job.next = Some(next);
            cx.notify();
        }
        true
    }

    /// The server opens this port, not the one in its settings: changes them
    /// and goes on with the server as it runs.
    pub fn use_port(
        &mut self,
        target: &WorktreeRef,
        kind: ServerKind,
        port: u16,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self
            .store
            .read(cx)
            .worktree_info(&target.host_id, &target.worktree)
            .map(|(r, _)| r.repo.id.0.clone())
        else {
            return;
        };
        let mut config = self.config(&target.host_id, &repo, cx);
        config.spec_mut(kind).port = Some(port);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.servers.insert(wt_key(&target.host_id, &repo), config);
                if let Some(s) = v
                    .live_servers
                    .as_mut()
                    .filter(|l| l.is(&target.host_id, &target.worktree))
                    .and_then(|l| l.server_mut(kind).as_mut())
                {
                    s.at.port = Some(port);
                }
            })
        });
        if !self.interrupt(Next::Rerun, cx) {
            self.run(target.clone(), RunMode::Start, cx);
        }
    }

    /// Stops the live thread's servers and sync. The original checkout keeps
    /// the files that synced.
    /// A run on its way ends at its next step first.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.interrupt(Next::Stop, cx) || self.running() {
            return;
        }
        let Some(live) = self.live(cx).cloned() else {
            return;
        };
        self.job = None;
        self.stopping = true;
        self.watch = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut errors = Vec::new();
            let mut syncing = false;
            for kind in [ServerKind::Ui, ServerKind::Backend] {
                if let Err(e) = stop_server(&this, live.server(kind), cx).await {
                    errors.push(e.message);
                    let left = live.server(kind).map(|s| s.pane.clone());
                    let _ = this.update(cx, |s, cx| {
                        s.prefs.update(cx, |p, cx| {
                            p.update(cx, |v| v.server_leftovers.extend(left))
                        })
                    });
                }
            }
            if let Some(c) = &live.checkout
                && let Err(e) = release(&this, c, cx).await
            {
                errors.push(e.message);
                syncing = true;
            }
            let _ = this.update(cx, |s, cx| {
                s.stopping = false;
                s.sync = None;
                s.down_since = None;
                // A sync that may still run stays in sight, to stop again.
                s.set_live(
                    syncing.then_some(LiveServers {
                        backend: None,
                        ui: None,
                        complete: false,
                        ..live
                    }),
                    cx,
                );
                s.store.update(cx, |s, cx| s.drop_server_tabs(|_| true, cx));
                if !errors.is_empty() {
                    s.toaster
                        .error(cx, "Not everything stopped", &errors.join("\n"));
                }
            });
        })
        .detach();
    }

    // ── Following ───────────────────────────────────────────────────────

    fn on_host_state(
        &mut self,
        host_id: &str,
        prev: Option<HostState>,
        state: HostState,
        cx: &mut Context<Self>,
    ) {
        let Some(l) = self.live(cx).cloned() else {
            return;
        };
        let servers = [ServerKind::Backend, ServerKind::Ui].map(|k| l.server(k).cloned());
        let part =
            l.host_id == host_id || servers.iter().flatten().any(|s| s.pane.host_id == host_id);
        if !part {
            return;
        }
        if state == HostState::Connected {
            self.down_since = None;
            // Forwards end with the connection (and with the app).
            for s in servers.into_iter().flatten() {
                if s.forwarded
                    && s.pane.host_id == host_id
                    && let Some(port) = s.at.port
                {
                    let f = self.ops.forward(host_id, port);
                    cx.spawn(async move |_, _| {
                        if let Err(e) = f.await
                            && e.code != "alreadyExists"
                        {
                            tracing::warn!(port, error = %e, "servers: forwarding again");
                        }
                    })
                    .detach();
                }
            }
            self.watch_sync(cx);
        } else if prev == Some(HostState::Connected) {
            self.down_since = Some(now_ms());
            self.remember_files(&l, cx);
        }
        cx.notify();
    }

    /// The sync stopped by itself: what it left is what the checkout holds
    /// now, before the user edits it.
    fn remember_files(&mut self, l: &LiveServers, cx: &mut Context<Self>) {
        let Some(c) = l.checkout.clone().filter(|_| !self.running()) else {
            return;
        };
        let snap = self.ops.snapshot(&c, self.trees());
        cx.spawn(async move |this, cx| {
            if let Ok(tree) = snap.await {
                let _ = this.update(cx, |s, cx| s.set_synced_tree(&c, Some(tree), cx));
            }
        })
        .detach();
    }

    fn trees(&self) -> PathBuf {
        self.dir.join("trees")
    }

    fn set_synced_tree(&mut self, checkout: &str, tree: Option<String>, cx: &mut Context<Self>) {
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| match tree {
                Some(t) => {
                    v.synced_trees.insert(checkout.to_owned(), t);
                }
                None => {
                    v.synced_trees.remove(checkout);
                }
            })
        });
    }

    /// Reads the sync's state now and every few seconds while a thread is
    /// live.
    fn watch_sync(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.live(cx).and_then(|l| l.checkout.clone()) else {
            self.watch = None;
            return;
        };
        self.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(read) = this.update(cx, |s, _| s.ops.sync_status(&c)) else {
                    return;
                };
                let status = match read.await {
                    Ok(s) => s,
                    Err(e) => SyncStatus::Stopped(e.message),
                };
                let gone = this.update(cx, |s, cx| s.set_sync(status, cx)).is_err();
                if gone {
                    return;
                }
                cx.background_executor().timer(SYNC_POLL).await;
            }
        }));
    }

    fn set_sync(&mut self, status: SyncStatus, cx: &mut Context<Self>) {
        if self.sync.as_ref() == Some(&status) {
            return;
        }
        let was_ok = self.sync.is_some() && self.sync_ok();
        self.sync = Some(status);
        if was_ok
            && !self.sync_ok()
            && let Some(l) = self.live(cx).cloned()
        {
            self.remember_files(&l, cx);
        }
        cx.notify();
    }

    /// The store changed: the live thread's tabs open once it is on screen,
    /// its servers stop with its worktree, and servers left on a host that
    /// was away are killed now it is back.
    fn follow_store(&mut self, cx: &mut Context<Self>) {
        self.kill_leftovers(cx);
        let Some(l) = self.live(cx).cloned() else {
            return;
        };
        cx.notify();
        if self.running() {
            return;
        }
        // Turned off while a run was on its way.
        if !self.prefs.read(cx).get().threads_sidebar {
            return self.stop(cx);
        }
        let store = self.store.read(cx);
        let gone = store.is_connected(&l.host_id)
            && store
                .worktrees
                .get(&wt_key(&l.host_id, &l.repo))
                .is_some_and(|w| !w.is_empty() && w.iter().all(|w| w.id.0 != l.worktree));
        if gone {
            self.toaster.info(
                cx,
                format!("Stopped the servers of {}: its worktree is gone", l.branch),
                Duration::from_millis(5000),
            );
            return self.stop(cx);
        }
        let on_screen = store
            .active
            .as_ref()
            .is_some_and(|a| l.is(&a.host_id, &a.worktree));
        if !on_screen {
            return;
        }
        for kind in [ServerKind::Backend, ServerKind::Ui] {
            let Some(s) = l.server(kind) else { continue };
            let known = self
                .store
                .read(cx)
                .pane(&s.pane.host_id, s.pane.pane)
                .is_some_and(|p| p.created_at_ms == s.pane.started_ms);
            let key = ws_key(&l.host_id, &l.worktree);
            let store = self.store.read(cx);
            let shown = store.workspaces.get(&key).is_some_and(|w| {
                w.tabs
                    .iter()
                    .filter_map(Tab::as_server)
                    .any(|t| t.host_id == s.pane.host_id && t.pane == s.pane.pane)
            });
            // A tab the user closed stays so.
            let closed = store
                .closed_servers
                .iter()
                .any(|(h, p)| *h == s.pane.host_id && *p == s.pane.pane);
            if !known || shown || closed {
                continue;
            }
            self.store.update(cx, |st, cx| {
                st.show_server_tab(&key, kind, &s.pane.host_id, s.pane.pane, false, cx)
            });
        }
    }

    fn kill_leftovers(&mut self, cx: &mut Context<Self>) {
        let left = &self.prefs.read(cx).get().server_leftovers;
        if left.is_empty() {
            return;
        }
        let store = self.store.read(cx);
        let (now, later): (Vec<ServerPane>, Vec<ServerPane>) = left
            .iter()
            .cloned()
            .partition(|p| store.is_connected(&p.host_id) && store.panes.contains_key(&p.host_id));
        if now.is_empty() {
            return;
        }
        let kill: Vec<ServerPane> = now
            .into_iter()
            .filter(|p| {
                store
                    .pane(&p.host_id, p.pane)
                    .is_some_and(|i| i.created_at_ms == p.started_ms)
            })
            .collect();
        self.prefs
            .update(cx, |p, cx| p.update(cx, |v| v.server_leftovers = later));
        for p in kill {
            let call = self.ops.kill(&p.host_id, p.pane);
            cx.spawn(async move |_, _| {
                if let Err(e) = call.await {
                    tracing::warn!(host = p.host_id, error = %e, "servers: stopping a leftover");
                }
            })
            .detach();
        }
    }
}

// ── A run ───────────────────────────────────────────────────────────────────

type This = WeakEntity<Servers>;

fn gone(_: anyhow::Error) -> CmdError {
    CmdError::new("internal", "the window is closing")
}

/// Ends a server: its pane (later, when its host is away) and its forward.
async fn stop_server(
    this: &This,
    server: Option<&RunningServer>,
    cx: &mut AsyncApp,
) -> Result<(), CmdError> {
    let Some(s) = server else { return Ok(()) };
    let kill = this
        .update(cx, |m, cx| {
            if s.forwarded
                && let Some(port) = s.at.port
            {
                m.ops.stop_forward(&s.pane.host_id, port);
            }
            match m.alive(s, cx) {
                None => {
                    let left = s.pane.clone();
                    m.prefs
                        .update(cx, |p, cx| p.update(cx, |v| v.server_leftovers.push(left)));
                    None
                }
                // An exited one's pane (its log) goes too.
                Some(_) => m
                    .store
                    .read(cx)
                    .pane(&s.pane.host_id, s.pane.pane)
                    .is_some_and(|p| p.created_at_ms == s.pane.started_ms)
                    .then(|| m.ops.kill(&s.pane.host_id, s.pane.pane)),
            }
        })
        .map_err(gone)?;
    if let Some(kill) = kill {
        kill.await?;
        this.update(cx, |m, cx| {
            m.store.update(cx, |st, cx| {
                st.forget_pane(&s.pane.host_id, s.pane.pane, cx)
            })
        })
        .map_err(gone)?;
    }
    Ok(())
}

/// Ends a checkout's sync and remembers the files it left.
async fn release(this: &This, checkout: &str, cx: &mut AsyncApp) -> Result<(), CmdError> {
    let was_ok = this.update(cx, |m, _| m.sync_ok()).map_err(gone)?;
    let stop = this
        .update(cx, |m, _| m.ops.sync_stop(checkout))
        .map_err(gone)?;
    stop.await?;
    // One that had stopped by itself was recorded then: the files may have
    // the user's edits since.
    let down = this
        .update(cx, |m, _| !was_ok || m.down_since.is_some())
        .map_err(gone)?;
    if !down {
        let snap = this
            .update(cx, |m, _| m.ops.snapshot(checkout, m.trees()))
            .map_err(gone)?;
        let tree = snap.await?;
        this.update(cx, |m, cx| m.set_synced_tree(checkout, Some(tree), cx))
            .map_err(gone)?;
    }
    Ok(())
}

async fn drive(this: &This, plan: &Plan, mode: RunMode, cx: &mut AsyncApp) -> Result<(), Halt> {
    // First, before anything stops: would the sync's own connection take a
    // server's port here?
    if let Some((source, _)) = &plan.sync {
        let forwards = this
            .update(cx, |m, _| m.ops.sync_forwards(source.clone()))
            .map_err(gone)?
            .await?;
        // One on another machine is forwarded to the same port here.
        let taken = [&plan.ui, &plan.backend]
            .into_iter()
            .flatten()
            .filter_map(|at| at.port)
            .find(|p| forwards.contains(p));
        if let (Some(port), SyncSource::Ssh { destination, .. }) = (taken, source) {
            return Err(Halt::Failed(format!(
                "The sync's connection would take port {port}: your ssh config forwards it for {destination}. In Server settings, set the sync's SSH host to an entry for the same machine with “ClearAllForwardings yes”."
            )));
        }
    }

    // And is it safe to write the checkout?
    if let Some(checkout) = plan.checkout() {
        let check = this
            .update(cx, |m, cx| {
                // Its own sync, running, already undid any edit there.
                let synced = m.live(cx).is_some_and(|l| {
                    l.checkout.as_deref() == Some(checkout)
                        && m.lost_host(l, cx).is_none()
                        && matches!(m.sync, Some(SyncStatus::UpToDate | SyncStatus::Syncing))
                });
                if synced {
                    return None;
                }
                let base = m.prefs.read(cx).get().synced_trees.get(checkout).cloned();
                Some(
                    m.ops
                        .unsynced(checkout, base, m.trees(), plan.config.skips()),
                )
            })
            .map_err(gone)?;
        if let Some(check) = check {
            let files = check.await?;
            if !files.is_empty() {
                if mode != RunMode::Stash {
                    return Err(Halt::Dirty(files));
                }
                go_on(this, cx)?;
                let paths = files.into_iter().map(|f| f.path).collect();
                let stash = this
                    .update(cx, |m, _| {
                        let why = format!("Civet: before running {}", plan.branch);
                        m.ops.stash(checkout, paths, why)
                    })
                    .map_err(gone)?;
                stash.await?;
            }
        }
    }

    // What the last live thread has that this one can't use.
    let (old, keep) = this
        .update(cx, |m, cx| {
            let keep = [ServerKind::Backend, ServerKind::Ui].map(|k| m.reusable(plan, k, mode, cx));
            (m.live(cx).cloned(), keep)
        })
        .map_err(gone)?;
    begin(this, StepKey::StopOld, cx)?;
    let mut live = LiveServers {
        host_id: plan.target.host_id.clone(),
        repo: plan.repo.clone(),
        worktree: plan.target.worktree.clone(),
        branch: plan.branch.clone(),
        title: plan.title.clone(),
        open_port: plan.config.open_port(),
        backend: None,
        ui: None,
        checkout: None,
        complete: false,
    };
    if let Some(old) = &old {
        for (kind, keep) in [(ServerKind::Backend, keep[0]), (ServerKind::Ui, keep[1])] {
            if keep {
                *live.server_mut(kind) = old.server(kind).cloned();
            } else {
                stop_server(this, old.server(kind), cx).await?;
            }
        }
        // The same checkout's is replaced below, in one go.
        if let Some(c) = &old.checkout
            && plan.checkout() != Some(c)
        {
            release(this, c, cx).await?;
        }
        if old.checkout.as_deref() == plan.checkout() {
            live.checkout.clone_from(&old.checkout);
        }
    }
    this.update(cx, |m, cx| {
        m.watch = None;
        m.down_since = None;
        let key = ws_key(&live.host_id, &live.worktree);
        let keep_tabs = old
            .as_ref()
            .is_some_and(|o| ws_key(&o.host_id, &o.worktree) == key);
        if !keep_tabs {
            m.store.update(cx, |s, cx| s.drop_server_tabs(|_| true, cx));
        }
        m.set_live(Some(live), cx);
    })
    .map_err(gone)?;

    let order: Vec<StepKey> = this
        .update(cx, |m, _| {
            m.job
                .iter()
                .flat_map(|j| j.steps.iter().map(|s| s.key))
                .collect()
        })
        .map_err(gone)?;
    for key in order {
        begin(this, key, cx)?;
        match key {
            StepKey::StopOld => {}
            StepKey::Sync => {
                if let Some((source, checkout)) = &plan.sync {
                    let start = this
                        .update(cx, |m, cx| {
                            m.edit_live(|l| l.checkout = Some(checkout.clone()), cx);
                            m.sync = Some(SyncStatus::Syncing);
                            m.ops.sync_start(SyncRequest {
                                source: source.clone(),
                                checkout: checkout.clone(),
                                skip: plan.config.skips(),
                                own_config: plan.config.own_mutagen,
                                config_dir: m.dir.clone(),
                            })
                        })
                        .map_err(gone)?;
                    let started = start.await;
                    this.update(cx, |m, cx| {
                        // From here the files there are the thread's.
                        if started.is_ok() {
                            m.set_synced_tree(checkout, None, cx);
                        }
                        m.watch_sync(cx);
                    })
                    .map_err(gone)?;
                    started?;
                }
            }
            StepKey::Start(kind) => {
                if let Some(at) = plan.placement(kind) {
                    start_server(this, plan, kind, at, cx).await?;
                }
            }
        }
    }
    Ok(())
}

/// Whether the run may go on: the user hasn't asked for something else.
fn go_on(this: &This, cx: &mut AsyncApp) -> Result<(), Halt> {
    let next = this
        .update(cx, |m, _| m.job.as_ref().and_then(|j| j.next))
        .map_err(gone)?;
    match next {
        Some(_) => Err(Halt::Interrupted),
        None => Ok(()),
    }
}

/// Who listens on This Mac's ports, for a server there.
async fn listeners(this: &This, at: &Placement, cx: &mut AsyncApp) -> Result<Listeners, Halt> {
    if !is_local_host(&at.host_id) {
        return Ok(Listeners::default());
    }
    let ask = this
        .update(cx, |m, _| m.ops.listeners(&at.cwd))
        .map_err(gone)?;
    Ok(ask.await?)
}

/// The ports the server opened that are not `known`.
async fn opened(
    this: &This,
    kind: ServerKind,
    at: &Placement,
    known: &[u16],
    cx: &mut AsyncApp,
) -> Result<Vec<u16>, Halt> {
    let mut ports = if is_local_host(&at.host_id) {
        listeners(this, at, cx).await?.here
    } else {
        this.update(cx, |m, cx| {
            let pane = m.live(cx).and_then(|l| l.server(kind)).map(|s| s.pane.pane);
            let ports = m.store.read(cx).ports.get(&at.host_id);
            ports
                .into_iter()
                .flat_map(|p| &p.ports)
                .filter(|p| pane.is_some() && p.pane == pane)
                .map(|p| p.port)
                .collect()
        })
        .map_err(gone)?
    };
    ports.retain(|p| !known.contains(p));
    Ok(ports)
}

fn begin(this: &This, key: StepKey, cx: &mut AsyncApp) -> Result<(), Halt> {
    go_on(this, cx)?;
    this.update(cx, |m, cx| {
        if let Some(j) = &mut m.job {
            begin_step(&mut j.steps, key);
        }
        cx.notify();
    })
    .map_err(gone)?;
    Ok(())
}

/// Starts a server (unless the one there was kept) and waits until its port
/// answers.
async fn start_server(
    this: &This,
    plan: &Plan,
    kind: ServerKind,
    at: &Placement,
    cx: &mut AsyncApp,
) -> Result<(), Halt> {
    let kept = this
        .update(cx, |m, cx| {
            m.live(cx).is_some_and(|l| l.server(kind).is_some())
        })
        .map_err(gone)?;
    // Those of its directory's other programs, and the project's own.
    let mut known: Vec<u16> = [&plan.backend, &plan.ui]
        .into_iter()
        .flatten()
        .filter_map(|p| p.port)
        .collect();
    if !kept {
        if is_local_host(&at.host_id) {
            known.extend(opened(this, kind, at, &[], cx).await?);
        }
        // Its port must be free: a server that finds it taken often picks
        // another one, and the browser would show the wrong program.
        if let Some(port) = at.port {
            let waited = wait(cx, FREE_TIMEOUT, async |cx| {
                go_on(this, cx)?;
                Ok(!listening(this, &at.host_id, port, cx)
                    .await?
                    .unwrap_or(false))
            })
            .await?;
            if !waited {
                let on = this
                    .update(cx, |m, cx| machine_label(m.store.read(cx), &at.host_id))
                    .map_err(gone)?;
                let name = kind.label();
                let tunnel = listeners(this, at, cx).await?.tunnels.contains(&port);
                return Err(Halt::Failed(if tunnel {
                    format!(
                        "An ssh connection (maybe Civet's own) forwards port {port} from another machine, as your ssh config says, so the {name} can't use it. If the {name} uses another port, set that in Server settings."
                    )
                } else {
                    format!(
                        "Port {port} is already in use on {on}, so the {name} can't start there."
                    )
                }));
            }
        }
        go_on(this, cx)?;
        let spawn = this
            .update(cx, |m, _| {
                m.ops.spawn(
                    &at.host_id,
                    SpawnPaneRequest {
                        worktree: None,
                        cwd: Some(at.cwd.clone()),
                        command: Some(shell_command(&at.command)),
                        env: at
                            .port
                            .map(|p| ("PORT".to_owned(), p.to_string()))
                            .into_iter()
                            .collect(),
                        size: DEFAULT_SPAWN_SIZE,
                        title: Some(kind.label().to_owned()),
                        agent: None,
                    },
                )
            })
            .map_err(gone)?;
        let pane = spawn.await?;
        this.update(cx, |m, cx| {
            let server = RunningServer {
                at: at.clone(),
                pane: ServerPane {
                    host_id: at.host_id.clone(),
                    pane: pane.id,
                    started_ms: pane.created_at_ms,
                },
                forwarded: false,
            };
            m.edit_live(|l| *l.server_mut(kind) = Some(server.clone()), cx);
            let key = ws_key(&plan.target.host_id, &plan.target.worktree);
            m.store.update(cx, |s, cx| {
                s.add_pane_snapshot(&at.host_id, pane, cx);
                s.show_server_tab(&key, kind, &at.host_id, server.pane.pane, false, cx);
            });
        })
        .map_err(gone)?;
    }

    // One that was kept may have lost its tab.
    this.update(cx, |m, cx| {
        let Some(s) = m.live(cx).and_then(|l| l.server(kind)).cloned() else {
            return;
        };
        let key = ws_key(&plan.target.host_id, &plan.target.worktree);
        m.store.update(cx, |st, cx| {
            st.show_server_tab(&key, kind, &s.pane.host_id, s.pane.pane, false, cx);
        });
    })
    .map_err(gone)?;

    let name = kind.label();
    let mut polls = 0;
    let mut others = Vec::new();
    let ready = wait(cx, START_TIMEOUT, async |cx| {
        go_on(this, cx)?;
        let alive = this
            .update(cx, |m, cx| {
                m.live(cx)
                    .and_then(|l| l.server(kind))
                    .and_then(|s| m.alive(s, cx))
            })
            .map_err(gone)?;
        match alive {
            Some(true) => {}
            Some(false) => {
                return Err(Halt::Failed(format!(
                    "The {name} exited. Its log is in the {name} tab."
                )));
            }
            None => {
                return Err(Halt::Failed(format!(
                    "The machine the {name} runs on disconnected."
                )));
            }
        }
        match at.port {
            Some(port) => {
                let open = listening(this, &at.host_id, port, cx)
                    .await?
                    .unwrap_or(true);
                // Another program may answer there: ssh, forwarding it.
                if open {
                    let l = listeners(this, at, cx).await?;
                    let other = l.here.iter().any(|p| !known.contains(p));
                    if l.here.contains(&port) || !(other || l.tunnels.contains(&port)) {
                        return Ok(true);
                    }
                }
                // Many take the port from their own configuration.
                polls += 1;
                if polls % PORTS_EVERY == 0 {
                    others = opened(this, kind, at, &known, cx).await?;
                    this.update(cx, |m, cx| {
                        if let Some(j) = &mut m.job {
                            j.other_ports = (!others.is_empty()).then(|| (kind, others.clone()));
                            cx.notify();
                        }
                    })
                    .map_err(gone)?;
                }
                Ok(false)
            }
            None => Ok(true),
        }
    })
    .await?;
    if ready {
        this.update(cx, |m, _| {
            if let Some(j) = &mut m.job {
                j.other_ports = None;
            }
        })
        .map_err(gone)?;
    }
    if !ready && !others.is_empty() {
        return Err(Halt::Failed(other_ports_text(
            kind,
            &others,
            at.port.unwrap_or_default(),
        )));
    }
    if !ready {
        return Err(Halt::Failed(format!(
            "The {name} runs, but nothing listens on port {} yet. Its log is in the {name} tab.",
            at.port.unwrap_or_default()
        )));
    }

    if let Some(port) = at.port.filter(|_| !is_local_host(&at.host_id)) {
        forward(this, kind, &at.host_id, port, cx).await?;
    }
    Ok(())
}

/// The host's port on the same port here, unless it is already.
async fn forward(
    this: &This,
    kind: ServerKind,
    host_id: &str,
    port: u16,
    cx: &mut AsyncApp,
) -> Result<(), Halt> {
    let call = this
        .update(cx, |m, _| m.ops.forward(host_id, port))
        .map_err(gone)?;
    if let Err(e) = call.await {
        // The user's own forward of it, to the same port, does.
        let there = this
            .update(cx, |m, cx| {
                m.store.read(cx).forwards.get(host_id).is_some_and(|f| {
                    f.iter()
                        .any(|f| f.remote_port == port && f.local_port == port)
                })
            })
            .map_err(gone)?;
        if there {
            return Ok(());
        }
        return Err(Halt::Failed(format!(
            "Could not forward the {}'s port {port} to This Mac: {}",
            kind.label(),
            e.message
        )));
    }
    this.update(cx, |m, cx| {
        m.edit_live(
            |l| {
                if let Some(s) = l.server_mut(kind) {
                    s.forwarded = true;
                }
            },
            cx,
        )
    })
    .map_err(gone)?;
    Ok(())
}

/// Whether something listens on a host's port (None: that host can't say).
async fn listening(
    this: &This,
    host_id: &str,
    port: u16,
    cx: &mut AsyncApp,
) -> Result<Option<bool>, Halt> {
    if is_local_host(host_id) {
        let probe = this
            .update(cx, |m, _| m.ops.port_open(port))
            .map_err(gone)?;
        return Ok(Some(probe.await?));
    }
    Ok(this
        .update(cx, |m, cx| {
            let ports = m.store.read(cx).ports.get(host_id)?;
            (ports.status == PortsStatus::Watching)
                .then(|| ports.ports.iter().any(|p| p.port == port))
        })
        .map_err(gone)?)
}

/// Polls `done` until it says so or `timeout` passes (false).
async fn wait(
    cx: &mut AsyncApp,
    timeout: Duration,
    mut done: impl AsyncFnMut(&mut AsyncApp) -> Result<bool, Halt>,
) -> Result<bool, Halt> {
    let mut left = timeout;
    loop {
        if done(cx).await? {
            return Ok(true);
        }
        if left.is_zero() {
            return Ok(false);
        }
        cx.background_executor().timer(POLL).await;
        left = left.saturating_sub(POLL);
    }
}

/// The command line in the user's interactive login shell: Homebrew and
/// version managers put node and friends on the PATH in its startup files.
fn shell_command(line: &str) -> CommandSpec {
    CommandSpec {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            r#"exec "${SHELL:-/bin/sh}" -lic "$1""#.into(),
            "civet".into(),
            line.to_owned(),
        ],
    }
}

#[cfg(test)]
#[path = "servers/tests.rs"]
pub(crate) mod tests;
