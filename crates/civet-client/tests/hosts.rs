//! Drives the command layer (`HostManager`, behind every UI command)
//! against a real in-process `civetd` daemon (QUIC and the unix-socket stream
//! link), with recording UI and channel sinks.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use civet_client::batch::RecordSink;
use civet_client::connect::{dial, session_config};
use civet_client::error::CmdError;
use civet_client::events::{
    AgentAttentionEvent, BootstrapProgressEvent, ClipboardWrite, DaemonEventPayload, HostState,
    HostStateEvent, HostTarget, TransportChoice, UiEvents,
};
use civet_client::hosts::{Connector, Established, HostManager, ManagerConfig, Progress};
use civet_client::records::{RecordHeader, RecordKind, decode_all, flags};
use civet_proto::{
    AgentStatus, BootstrapInfo, ClientId, CommandSpec, KillSignal, PaneId, ScrollbackQuery,
    SpawnPaneRequest, TermSize,
};
use civet_term::{PaneTerminal, TermConfig};
use civet_transport::{StreamDialer, TransportKind};
use civetd::bootstrap::exit_code;
use civetd::daemon::{Daemon, DaemonOptions, ExitError};
use futures::future::BoxFuture;
use tokio::sync::mpsc;

const T: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingUi {
    states: Mutex<Vec<HostStateEvent>>,
    progress: Mutex<Vec<BootstrapProgressEvent>>,
    events: Mutex<Vec<DaemonEventPayload>>,
    attention: Mutex<Vec<AgentAttentionEvent>>,
    notes: Mutex<Vec<(String, String)>>,
    clipboard: Mutex<Vec<ClipboardWrite>>,
    focused: Mutex<bool>,
}

impl RecordingUi {
    fn states(&self) -> Vec<HostState> {
        self.states
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.state)
            .collect()
    }
}

impl UiEvents for RecordingUi {
    fn host_state(&self, e: HostStateEvent) {
        self.states.lock().unwrap().push(e);
    }
    fn bootstrap_progress(&self, e: BootstrapProgressEvent) {
        self.progress.lock().unwrap().push(e);
    }
    fn daemon_event(&self, e: DaemonEventPayload) {
        self.events.lock().unwrap().push(e);
    }
    fn agent_attention(&self, e: AgentAttentionEvent) {
        self.attention.lock().unwrap().push(e);
    }
    fn window_focused(&self) -> bool {
        *self.focused.lock().unwrap()
    }
    fn clipboard(&self, write: ClipboardWrite) {
        self.clipboard.lock().unwrap().push(write);
    }
    fn notify(&self, title: &str, body: &str) {
        self.notes
            .lock()
            .unwrap()
            .push((title.to_string(), body.to_string()));
    }
}

/// "Bootstraps" by reading `daemon.json` from a state dir (waiting for one
/// with a session key not used before, so a restarted daemon is picked up),
/// then dials with the app's own `dial` (QUIC, or the unix socket as the
/// stream link for `TransportChoice::Ssh`).
struct DirConnector {
    state_dir: PathBuf,
    client_id: ClientId,
    used_keys: Mutex<Vec<String>>,
}

impl DirConnector {
    async fn wait_info(&self) -> Result<BootstrapInfo, CmdError> {
        let file = self.state_dir.join("daemon.json");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(s) = std::fs::read_to_string(&file)
                && let Ok(info) = BootstrapInfo::from_json_line(&s)
            {
                let key = info.session_key.to_hex();
                let mut used = self.used_keys.lock().unwrap();
                if !used.contains(&key) {
                    used.push(key);
                    return Ok(info);
                }
            }
            if tokio::time::Instant::now() > deadline {
                return Err(CmdError::bootstrap("no daemon"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Connector for DirConnector {
    fn connect<'a>(
        &'a self,
        _target: &'a HostTarget,
        choice: TransportChoice,
        _replace: bool,
        progress: Progress,
    ) -> BoxFuture<'a, Result<Established, CmdError>> {
        Box::pin(async move {
            progress(civet_client::events::ProgressStep::Start, None);
            let info = self.wait_info().await?;
            let mut cfg = session_config(info.session_key.clone(), self.client_id);
            cfg.heartbeat = Duration::from_millis(200);
            cfg.stall_after = Duration::from_millis(300);
            cfg.race_after = Duration::from_millis(600);
            let sock = self.state_dir.join("civetd.sock");
            let tunnel = Arc::new(StreamDialer {
                factory: move || tokio::net::UnixStream::connect(sock.clone()),
            });
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], info.udp_port));
            dial(
                cfg,
                choice,
                Some((addr, info.cert_fingerprint)),
                tunnel,
                info.daemon_version.clone(),
                None,
                &progress,
            )
            .await
        })
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    state_dir: PathBuf,
    daemon: Option<Daemon>,
    ui: Arc<RecordingUi>,
    mgr: HostManager,
}

fn daemon_opts(dir: &Path) -> DaemonOptions {
    let mut o = DaemonOptions::new(dir);
    o.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    o.port_range = 0..=0;
    o.shell = Some("/bin/sh".into());
    o
}

impl Rig {
    async fn new(cfg: ManagerConfig) -> Rig {
        let dir = tempfile::Builder::new()
            .prefix("cvt")
            .tempdir_in("/tmp")
            .unwrap();
        let state_dir = dir.path().to_path_buf();
        let daemon = Daemon::start(daemon_opts(&state_dir)).await.unwrap();
        let ui = Arc::new(RecordingUi::default());
        let connector = Arc::new(DirConnector {
            state_dir: state_dir.clone(),
            client_id: ClientId::generate().unwrap(),
            used_keys: Mutex::new(Vec::new()),
        });
        let mgr = HostManager::new(
            cfg,
            ui.clone(),
            connector,
            tokio::runtime::Handle::current(),
        );
        Rig {
            _dir: dir,
            state_dir,
            daemon: Some(daemon),
            ui,
            mgr,
        }
    }

    async fn restart_daemon(&mut self, pause: Duration) {
        if let Some(d) = self.daemon.take() {
            d.shutdown("test restart").await;
        }
        tokio::time::sleep(pause).await;
        // A child being spawned concurrently in this process can hold a copy
        // of the lock's descriptor until its exec closes it (O_CLOEXEC), so
        // the old daemon's lock may look held for a moment after shutdown.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let daemon = loop {
            match Daemon::start(daemon_opts(&self.state_dir)).await {
                Ok(d) => break d,
                Err(e)
                    if e.downcast_ref::<ExitError>()
                        .is_some_and(|x| x.code == exit_code::ALREADY_RUNNING)
                        && std::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("restarting civetd: {e:?}"),
            }
        };
        self.daemon = Some(daemon);
    }
}

fn fast() -> ManagerConfig {
    ManagerConfig {
        detach_linger: Duration::from_millis(300),
        ..ManagerConfig::default()
    }
}

/// A channel sink plus a terminal that plays every record like xterm.js.
struct Screen {
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    term: PaneTerminal,
    records: Vec<(RecordHeader, Vec<u8>)>,
}

impl Screen {
    fn new() -> (Arc<dyn RecordSink>, Screen) {
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        (
            Arc::new(tx),
            Screen {
                rx,
                term: PaneTerminal::new(TermConfig {
                    size: TermSize::new(80, 24),
                    scrollback_limit: 2000,
                }),
                records: Vec::new(),
            },
        )
    }

    fn apply(&mut self, msg: &[u8]) {
        for (h, p) in decode_all(msg).unwrap() {
            if matches!(h.kind, RecordKind::Screen | RecordKind::Predict)
                && h.cols > 0
                && (h.cols, h.rows) != (self.term.size().cols, self.term.size().rows)
            {
                self.term.resize(TermSize::new(h.cols, h.rows)).unwrap();
            }
            self.term.feed(p);
            self.records.push((h, p.to_vec()));
        }
    }

    /// Apply records until `pred` holds.
    async fn until(&mut self, what: &str, mut pred: impl FnMut(&Screen) -> bool) {
        let fut = async {
            while !pred(self) {
                let msg = self.rx.recv().await.expect("channel closed");
                self.apply(&msg);
            }
        };
        if tokio::time::timeout(T, fut).await.is_err() {
            panic!(
                "timed out waiting for {what}; screen: {:?}; kinds: {:?}",
                self.term.screen_text(),
                self.records.iter().map(|r| r.0.kind).collect::<Vec<_>>()
            );
        }
    }

    fn text(&self) -> String {
        self.term.screen_text().join("\n")
    }
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + T;
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn shell_pane(script: &str) -> SpawnPaneRequest {
    SpawnPaneRequest {
        worktree: None,
        cwd: Some("/tmp".into()),
        command: Some(CommandSpec::new("/bin/sh", ["-c", script])),
        env: Vec::new(),
        size: TermSize::new(80, 24),
        title: Some("test pane".into()),
        agent: None,
    }
}

fn agent_pane(script: &str) -> SpawnPaneRequest {
    SpawnPaneRequest {
        agent: Some("test-agent".into()),
        ..shell_pane(script)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_over_quic_against_real_daemon() {
    let rig = Rig::new(fast()).await;
    let m = &rig.mgr;
    let h = "local";

    let summary = m
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    assert_eq!(summary.state, HostState::Connected);
    assert_eq!(summary.transport, Some(TransportKind::Quic));
    assert!(summary.instance_id.is_some());
    assert_eq!(m.list_hosts().len(), 1);
    // Idempotent while connected.
    assert_eq!(
        m.connect_host(HostTarget::Local, TransportChoice::Auto)
            .await
            .unwrap()
            .instance_id,
        summary.instance_id
    );
    assert!(rig.ui.states().contains(&HostState::Connected));
    assert!(m.ping(h).await.unwrap().rtt_ms < 1000);
    assert_eq!(m.daemon_info(h).await.unwrap().proto_version, 1);
    assert!(m.list_repos(h).await.unwrap().is_empty());
    assert_eq!(m.list_repos("nope").await.unwrap_err().code, "noSuchHost");

    // Spawn + attach: the first record is a Full; output and echo arrive.
    let pane = m
        .spawn_pane(h, shell_pane("printf 'hello from civet\\n'; exec cat"))
        .await
        .unwrap();
    let (sink, mut screen) = Screen::new();
    let info = m.attach_pane(h, pane.id, sink).await.unwrap();
    assert_eq!(info.pane, pane.id);
    screen
        .until("first record", |s| !s.records.is_empty())
        .await;
    assert_eq!(screen.records[0].0.kind, RecordKind::Screen);
    assert_ne!(
        screen.records[0].0.flags & flags::FULL,
        0,
        "first record is a Full"
    );
    screen
        .until("hello", |s| s.text().contains("hello from civet"))
        .await;

    let seq1 = m.write_input(h, pane.id, b"typed text\r".to_vec()).unwrap();
    let seq2 = m.write_input(h, pane.id, b"more\r".to_vec()).unwrap();
    assert_eq!((seq1, seq2), (1, 2));
    screen
        .until("echo", |s| s.text().matches("more").count() >= 2)
        .await;
    screen
        .until("input ack", |s| {
            s.records.iter().any(|(h, _)| h.acked_input_seq >= 2)
        })
        .await;

    // Resize: a record with the new size; resizing to the same size again
    // still yields a record carrying it.
    m.resize_pane(h, pane.id, TermSize::new(100, 30))
        .await
        .unwrap();
    screen
        .until("resize", |s| {
            s.records.iter().any(|(h, _)| (h.cols, h.rows) == (100, 30))
        })
        .await;
    let n = screen.records.len();
    m.resize_pane(h, pane.id, TermSize::new(100, 30))
        .await
        .unwrap();
    screen
        .until("same-size resize record", |s| s.records.len() > n)
        .await;
    assert_eq!(
        (screen.records[n].0.cols, screen.records[n].0.rows),
        (100, 30)
    );

    // Scrollback.
    let page = m
        .fetch_scrollback(
            h,
            pane.id,
            ScrollbackQuery::Before {
                end: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.lines.len(), page.wrapped.len());

    // Detach + re-attach (UI reload): instant Full from the client cache.
    m.detach_pane(h, pane.id).unwrap();
    let (sink2, mut screen2) = Screen::new();
    let t0 = std::time::Instant::now();
    let info2 = m.attach_pane(h, pane.id, sink2).await.unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "cached attach is instant"
    );
    assert_eq!(info2.size, TermSize::new(100, 30));
    screen2
        .until("cached full", |s| !s.records.is_empty())
        .await;
    assert_ne!(screen2.records[0].0.flags & flags::FULL, 0);
    assert_eq!(screen2.term.screen_text(), screen.term.screen_text());
    m.write_input(h, pane.id, b"after reattach\r".to_vec())
        .unwrap();
    screen2
        .until("live after reattach", |s| {
            s.text().contains("after reattach")
        })
        .await;

    // A plain shell pane never asks for attention (typing `exit` in a
    // shell must not notify).
    m.set_agent_status(h, pane.id, AgentStatus::Done)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.ui.attention.lock().unwrap().is_empty(), "shell pane");
    assert!(rig.ui.notes.lock().unwrap().is_empty(), "shell pane");
    m.kill_pane(h, pane.id, Some(KillSignal::Kill))
        .await
        .unwrap();

    // An agent pane: attention event + native notification (unfocused),
    // rate-limited per (pane, status).
    let pane = m.spawn_pane(h, agent_pane("exec cat")).await.unwrap();
    let (sink2, mut screen2) = Screen::new();
    m.attach_pane(h, pane.id, sink2).await.unwrap();
    screen2.until("agent full", |s| !s.records.is_empty()).await;
    m.set_agent_status(h, pane.id, AgentStatus::Running)
        .await
        .unwrap();
    m.set_agent_status(h, pane.id, AgentStatus::Done)
        .await
        .unwrap();
    eventually("attention", || !rig.ui.attention.lock().unwrap().is_empty()).await;
    {
        let a = rig.ui.attention.lock().unwrap()[0].clone();
        assert_eq!(a.status, AgentStatus::Done);
        assert_eq!(a.title, "test pane");
    }
    eventually("notification", || !rig.ui.notes.lock().unwrap().is_empty()).await;
    assert_eq!(rig.ui.notes.lock().unwrap()[0].1, "Agent finished");
    m.set_agent_status(h, pane.id, AgentStatus::NeedsInput)
        .await
        .unwrap();
    eventually("second attention", || {
        rig.ui.attention.lock().unwrap().len() == 2
    })
    .await;
    // A different status of the same pane is news: not throttled.
    eventually("needs-input notification", || {
        rig.ui.notes.lock().unwrap().len() == 2
    })
    .await;
    assert_eq!(rig.ui.notes.lock().unwrap()[1].1, "Agent needs input");
    // Done again within the interval: the event, but no second notification.
    m.set_agent_status(h, pane.id, AgentStatus::Done)
        .await
        .unwrap();
    eventually("third attention", || {
        rig.ui.attention.lock().unwrap().len() == 3
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.ui.notes.lock().unwrap().len(), 2, "rate limited");

    // Daemon events are forwarded.
    assert!(
        rig.ui
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, civet_proto::Event::PaneCreated(_)))
    );

    // Network change hint: rebind + ping; the pane stays live.
    m.notify_network_change();
    m.write_input(h, pane.id, b"after rebind\r".to_vec())
        .unwrap();
    screen2
        .until("live after rebind", |s| s.text().contains("after rebind"))
        .await;

    // Kill: kind 3 on the channel; a second kill is notFound.
    m.kill_pane(h, pane.id, Some(KillSignal::Kill))
        .await
        .unwrap();
    screen2
        .until("pane closed", |s| {
            s.records
                .iter()
                .any(|(h, _)| h.kind == RecordKind::PaneClosed)
        })
        .await;
    let err = m.kill_pane(h, pane.id, None).await.unwrap_err();
    assert_eq!(err.code, "notFound");
    let err = m
        .attach_pane(h, PaneId(9999), Screen::new().0)
        .await
        .unwrap_err();
    assert_eq!(err.code, "notFound");

    m.disconnect_host(h).await.unwrap();
    assert!(m.list_hosts().is_empty());
    assert_eq!(*rig.ui.states().last().unwrap(), HostState::Disconnected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_link_repos_worktrees_and_agents() {
    let rig = Rig::new(fast()).await;
    let m = &rig.mgr;
    let h = "local";
    let s = m
        .connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    assert_eq!(s.transport, Some(TransportKind::Stream));

    // A git repo with one commit.
    let repo_dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(repo_dir.path())
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(st.status.success(), "git {args:?}: {st:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);

    let repo = m
        .add_repo(h, repo_dir.path().display().to_string())
        .await
        .unwrap();
    assert_eq!(repo.kind, civet_client::events::RepoKind::Git);
    let repo = repo.repo;
    assert_eq!(m.list_repos(h).await.unwrap().len(), 1);
    // Folder completion: subdirectories, nested repositories flagged.
    std::fs::create_dir(repo_dir.path().join("vendor")).unwrap();
    git(&["init", "-q", "vendor"]);
    let dirs = m
        .list_dirs(h, repo_dir.path().display().to_string())
        .await
        .unwrap();
    let got: Vec<_> = dirs
        .dirs
        .iter()
        .map(|d| (d.name.as_str(), d.git_repo))
        .collect();
    // `.git` itself looks like a bare repository (HEAD, objects/, refs/).
    assert_eq!(got, [(".git", true), ("vendor", true)]);
    let err = m
        .add_repo(h, repo_dir.path().display().to_string())
        .await
        .unwrap_err();
    assert_eq!(err.code, "alreadyExists");
    let wt = m
        .create_worktree(h, repo.id.clone(), "feature-x".into(), None, None)
        .await
        .unwrap();
    assert_eq!(wt.branch.as_deref(), Some("feature-x"));
    assert_eq!(m.list_worktrees(h, repo.id.clone()).await.unwrap().len(), 2);

    let launched = m
        .launch_agent(
            h,
            civet_proto::LaunchAgentRequest {
                repo: repo.id.clone(),
                branch: "agent-1".into(),
                base: None,
                worktree_path: None,
                command: CommandSpec::new("/bin/sh", ["-c", "echo agent running; sleep 30"]),
                env: Vec::new(),
                size: TermSize::new(80, 24),
                title: None,
                agent: Some("test-agent".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(launched.worktree.branch.as_deref(), Some("agent-1"));
    let (sink, mut screen) = Screen::new();
    m.attach_pane(h, launched.pane.id, sink).await.unwrap();
    screen
        .until("agent output", |s| s.text().contains("agent running"))
        .await;
    assert!(
        m.list_panes(h)
            .await
            .unwrap()
            .iter()
            .any(|p| p.id == launched.pane.id)
    );

    // Linger: after detach the view stays cached, then is dropped.
    m.detach_pane(h, launched.pane.id).unwrap();
    assert!(m.with_view(h, launched.pane.id, |_| ()).is_some());
    eventually("linger expiry", || {
        m.with_view(h, launched.pane.id, |_| ()).is_none()
    })
    .await;

    m.kill_pane(h, launched.pane.id, None).await.unwrap();
    m.remove_worktree(h, wt.id.clone(), true).await.unwrap();
    m.remove_repo(h, repo.id).await.unwrap();
    assert!(m.list_repos(h).await.unwrap().is_empty());
    m.disconnect_host(h).await.unwrap();
}

/// A plain folder becomes a folder project (`kind: "folder"` for the UI)
/// with one worktree whose files can be listed; sessions there are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn folder_projects_through_the_commands() {
    let rig = Rig::new(fast()).await;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.md"), "# hi\n").unwrap();
    let folder = m
        .add_repo(h, dir.path().display().to_string())
        .await
        .unwrap();
    assert_eq!(folder.kind, civet_client::events::RepoKind::Folder);
    let json = serde_json::to_value(&folder).unwrap();
    assert_eq!(json["kind"], "folder");
    assert_eq!(json["defaultBranch"], serde_json::Value::Null);
    assert_eq!(json["id"], folder.repo.id.0.as_str());
    assert_eq!(m.list_repos(h).await.unwrap(), vec![folder.clone()]);
    let wts = m.list_worktrees(h, folder.repo.id.clone()).await.unwrap();
    assert_eq!(wts.len(), 1);
    let files = m.list_all_files(h, wts[0].id.clone()).await.unwrap();
    assert_eq!(files.paths, ["notes.md"]);
    let mut req = shell_pane("true");
    req.worktree = Some(wts[0].id.clone());
    let pane = m.spawn_pane(h, req).await.unwrap();
    assert_eq!(pane.worktree, Some(wts[0].id.clone()));
    m.remove_repo(h, folder.repo.id).await.unwrap();
    assert!(m.list_repos(h).await.unwrap().is_empty());
    m.disconnect_host(h).await.unwrap();
}

/// A floating workspace through the commands: listed after the projects
/// as `kind: "workspace"` with its roots, browsed through its links, its
/// roots replaced, and removed like a project.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspaces_through_the_commands() {
    let rig = Rig::new(fast()).await;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("notes")).unwrap();
    std::fs::write(root.join("notes/a.md"), "# hi\n").unwrap();
    std::fs::write(root.join("todo.md"), "- x\n").unwrap();
    let path = |p: &str| root.join(p).display().to_string();
    let folder = m.add_repo(h, path("notes")).await.unwrap();
    let ws = m
        .create_workspace(h, "adhoc".into(), vec![path("notes")])
        .await
        .unwrap();
    assert_eq!(ws.kind, civet_client::events::RepoKind::Workspace);
    let json = serde_json::to_value(&ws).unwrap();
    assert_eq!(json["kind"], "workspace");
    assert_eq!(json["name"], "adhoc");
    assert_eq!(json["roots"][0]["name"], "notes");
    assert_eq!(json["roots"][0]["isDir"], true);
    assert!(
        serde_json::to_value(&folder)
            .unwrap()
            .get("roots")
            .is_none()
    );
    assert_eq!(
        m.list_repos(h).await.unwrap(),
        vec![folder.clone(), ws.clone()]
    );
    let ws = m
        .set_workspace_roots(h, ws.repo.id.clone(), vec![path("notes"), path("todo.md")])
        .await
        .unwrap();
    assert_eq!(ws.roots.as_ref().unwrap().len(), 2);
    let wts = m.list_worktrees(h, ws.repo.id.clone()).await.unwrap();
    assert_eq!(wts.len(), 1);
    assert_eq!(wts[0].path, ws.repo.path);
    let files = m.list_all_files(h, wts[0].id.clone()).await.unwrap();
    assert_eq!(files.paths, ["notes/a.md", "todo.md"]);
    let mut req = shell_pane("true");
    req.worktree = Some(wts[0].id.clone());
    let pane = m.spawn_pane(h, req).await.unwrap();
    assert_eq!(pane.worktree, Some(wts[0].id.clone()));
    let err = m
        .create_workspace(h, "adhoc".into(), vec![])
        .await
        .unwrap_err();
    assert_eq!(err.code, "alreadyExists");
    m.remove_repo(h, ws.repo.id).await.unwrap();
    assert_eq!(m.list_repos(h).await.unwrap(), vec![folder]);
    m.disconnect_host(h).await.unwrap();
}

/// File management through the commands: `file_op`, uploads of dropped
/// files and folders into a worktree, and chunked downloads to this Mac.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_ops_uploads_and_downloads() {
    use civet_proto::FileOp;
    let rig = Rig::new(fast()).await;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(repo_dir.path()).unwrap();
    let st = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(st.status.success());
    let repo = m
        .add_repo(h, root.display().to_string())
        .await
        .unwrap()
        .repo;
    let wt = m.list_worktrees(h, repo.id.clone()).await.unwrap()[0]
        .id
        .clone();

    // Contents only go through upload_to_worktree.
    let err = m
        .file_op(
            h,
            wt.clone(),
            FileOp::Write {
                path: "x".into(),
                data: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalidArgument");

    // A dropped folder (its .git left out), a file, an existing name and an
    // oversized file.
    let local = tempfile::tempdir().unwrap();
    let drop_dir = local.path().join("assets");
    std::fs::create_dir_all(drop_dir.join("img/.git")).unwrap();
    std::fs::write(drop_dir.join("img/a.png"), b"png").unwrap();
    std::fs::write(drop_dir.join("img/.git/HEAD"), b"x").unwrap();
    std::fs::write(drop_dir.join("notes.md"), b"# n").unwrap();
    std::fs::write(local.path().join("one.txt"), b"1").unwrap();
    let big = local.path().join("big.bin");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(civet_proto::MAX_UPLOAD_BYTES as u64 + 1)
        .unwrap();
    m.file_op(h, wt.clone(), FileOp::CreateDir { path: "in".into() })
        .await
        .unwrap();
    let paths = [drop_dir.clone(), local.path().join("one.txt"), big]
        .map(|p| p.display().to_string())
        .to_vec();
    let up = m
        .upload_to_worktree(h, wt.clone(), "in".into(), paths.clone())
        .await
        .unwrap();
    let got: Vec<_> = up.iter().map(|u| u.path.as_deref()).collect();
    assert_eq!(got, [Some("in/assets"), Some("in/one.txt"), None]);
    assert!(up[2].error.as_deref().unwrap().contains("MiB"));
    assert_eq!(
        std::fs::read(root.join("in/assets/img/a.png")).unwrap(),
        b"png"
    );
    assert_eq!(
        std::fs::read(root.join("in/assets/notes.md")).unwrap(),
        b"# n"
    );
    assert!(!root.join("in/assets/img/.git").exists());
    let again = m
        .upload_to_worktree(h, wt.clone(), "in".into(), paths[1..2].to_vec())
        .await
        .unwrap();
    assert!(
        again[0]
            .error
            .as_deref()
            .unwrap()
            .contains("already exists")
    );

    // Download a file bigger than one chunk.
    let data: Vec<u8> = (0..civet_proto::MAX_FILE_CHUNK_BYTES as usize + 12_345)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(root.join("big.bin"), &data).unwrap();
    let dest = local.path().join("down.bin");
    let n = m
        .download_file(h, wt.clone(), "big.bin".into(), dest.display().to_string())
        .await
        .unwrap();
    assert_eq!(n, data.len() as u64);
    assert!(std::fs::read(&dest).unwrap() == data);
    // A failed download leaves nothing behind, and a file it was to
    // replace as it was.
    let missing = local.path().join("missing.bin");
    assert!(
        m.download_file(h, wt.clone(), "nope".into(), missing.display().to_string())
            .await
            .is_err()
    );
    assert!(!missing.exists());
    assert!(
        m.download_file(h, wt.clone(), "nope".into(), dest.display().to_string())
            .await
            .is_err()
    );
    assert!(std::fs::read(&dest).unwrap() == data);
    let names: Vec<_> = std::fs::read_dir(local.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        !names.iter().any(|n| n.ends_with(".civet-part")),
        "{names:?}"
    );

    // A file anywhere on the host, named as a pane would: found relative
    // to a directory, and copied into a folder without replacing anything.
    let cwd = Some(root.display().to_string());
    let file = m
        .stat_host_file(h, "./big.bin".into(), cwd.clone())
        .await
        .unwrap();
    assert_eq!(
        (file.path.as_str(), file.size),
        (root.join("big.bin").to_str().unwrap(), data.len() as u64)
    );
    let err = m
        .stat_host_file(h, "nope.bin".into(), cwd.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, "notFound");
    assert!(m.is_local(h).unwrap());
    let downloads = local.path().join("downloads");
    for name in ["big.bin", "big (2).bin"] {
        let got = m
            .download_host_file(h, "big.bin".into(), cwd.clone(), &downloads)
            .await
            .unwrap();
        assert_eq!(got, downloads.join(name));
        assert!(std::fs::read(&got).unwrap() == data);
    }
    assert!(
        m.download_host_file(h, "nope.bin".into(), cwd.clone(), &downloads)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_dir(&downloads).unwrap().count(), 2);

    // Trash and restore.
    let t = m
        .file_op(h, wt.clone(), FileOp::Trash { path: "in".into() })
        .await
        .unwrap();
    assert!(!root.join("in").exists());
    m.file_op(
        h,
        wt.clone(),
        FileOp::Restore {
            trash_id: t.trash_id.unwrap(),
        },
    )
    .await
    .unwrap();
    assert!(root.join("in/assets/img/a.png").is_file());

    // The file editor's save: from what was read, then a conflict once the
    // file changed underneath (nothing written), then an overwrite.
    use civet_proto::{FileSaveResult, content_hash};
    let p = m
        .read_file(h, wt.clone(), "in/one.txt".into(), 1 << 20)
        .await
        .unwrap();
    let r = m
        .save_file(
            h,
            wt.clone(),
            "in/one.txt".into(),
            b"2".to_vec(),
            Some(content_hash(p.text.as_bytes())),
        )
        .await
        .unwrap();
    assert!(matches!(r, FileSaveResult::Saved { size: 1, .. }), "{r:?}");
    std::fs::write(root.join("in/one.txt"), "3").unwrap();
    let r = m
        .save_file(
            h,
            wt.clone(),
            "in/one.txt".into(),
            b"4".to_vec(),
            Some(content_hash(b"2")),
        )
        .await
        .unwrap();
    assert_eq!(
        r,
        FileSaveResult::Changed {
            hash: Some(content_hash(b"3"))
        }
    );
    assert_eq!(
        std::fs::read_to_string(root.join("in/one.txt")).unwrap(),
        "3"
    );
    m.save_file(h, wt.clone(), "in/one.txt".into(), b"4".to_vec(), None)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("in/one.txt")).unwrap(),
        "4"
    );
    m.disconnect_host(h).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_restart_rebootstraps_with_reconnecting_only_after_1s() {
    let mut rig = Rig::new(fast()).await;
    let h = "local";
    rig.mgr
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let pane = rig.mgr.spawn_pane(h, shell_pane("exec cat")).await.unwrap();
    let (sink, mut screen) = Screen::new();
    rig.mgr.attach_pane(h, pane.id, sink).await.unwrap();
    screen.until("full", |s| !s.records.is_empty()).await;
    let first_instance = rig.mgr.list_hosts()[0].instance_id.clone();

    // Quick restart (well under 1 s): re-bootstrap, never "reconnecting".
    let before = rig.ui.states().len();
    rig.restart_daemon(Duration::ZERO).await;
    eventually("new instance", || {
        rig.mgr.list_hosts()[0].instance_id != first_instance
            && rig.mgr.list_hosts()[0].state == HostState::Connected
    })
    .await;
    let quick: Vec<HostState> = rig.ui.states()[before..].to_vec();
    assert!(
        !quick.contains(&HostState::Reconnecting),
        "sub-second recovery must be invisible: {quick:?}"
    );
    // The UI never saw the host leave "connected": the new instance id in
    // host-state is how it learns the old panes are gone.
    let new_instance = rig.mgr.list_hosts()[0].instance_id.clone();
    assert!(new_instance.is_some());
    eventually("new instance in host-state", || {
        rig.ui.states.lock().unwrap()[before..]
            .iter()
            .any(|e| e.state == HostState::Connected && e.instance_id == new_instance)
    })
    .await;
    // The old daemon's panes are gone: the view got a pane-closed record.
    screen
        .until("pane closed", |s| {
            s.records
                .iter()
                .any(|(h, _)| h.kind == RecordKind::PaneClosed)
        })
        .await;

    // The new session's RTT is published again (prediction needs it).
    eventually("rtt after re-bootstrap", || {
        let st = rig.ui.states.lock().unwrap();
        st[before..]
            .iter()
            .rev()
            .find(|e| e.state == HostState::Connected)
            .is_some_and(|e| e.rtt_ms.is_some())
            && st.last().is_some_and(|e| e.rtt_ms.is_some())
    })
    .await;

    // Slow restart (1.5 s): connected → reconnecting (after 1 s) → connected.
    let before = rig.ui.states().len();
    rig.restart_daemon(Duration::from_millis(1500)).await;
    eventually("connected again", || {
        let s = rig.ui.states();
        s.len() > before
            && s[before..].contains(&HostState::Reconnecting)
            && *s.last().unwrap() == HostState::Connected
    })
    .await;
    let slow: Vec<HostState> = rig.ui.states()[before..].to_vec();
    let r = slow
        .iter()
        .position(|s| *s == HostState::Reconnecting)
        .unwrap();
    assert!(slow[r..].contains(&HostState::Connected), "{slow:?}");

    // Still fully usable.
    let pane = rig.mgr.spawn_pane(h, shell_pane("exec cat")).await.unwrap();
    let (sink, mut screen) = Screen::new();
    rig.mgr.attach_pane(h, pane.id, sink).await.unwrap();
    rig.mgr
        .write_input(h, pane.id, b"still alive\r".to_vec())
        .unwrap();
    screen
        .until("echo", |s| s.text().contains("still alive"))
        .await;
    rig.mgr.shutdown().await;
    if let Some(d) = rig.daemon.take() {
        d.shutdown("test done").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connect_failure_is_reported_as_failed() {
    let mut rig = Rig::new(fast()).await;
    if let Some(d) = rig.daemon.take() {
        d.shutdown("no daemon").await;
    }
    // The first key is consumed by nobody: the connector waits for a fresh
    // daemon.json and gives up.
    let err = rig
        .mgr
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap_err();
    assert_eq!(err.code, "bootstrap");
    assert_eq!(rig.mgr.list_hosts()[0].state, HostState::Failed);
    assert_eq!(*rig.ui.states().last().unwrap(), HostState::Failed);
    let ssh_target = HostTarget::Ssh {
        destination: "   ".into(),
        port: None,
        extra_args: vec![],
    };
    assert_eq!(
        rig.mgr
            .connect_host(ssh_target, TransportChoice::Auto)
            .await
            .unwrap_err()
            .code,
        "invalidArgument"
    );
}

/// OSC 52 from a remote program reaches the UI sink as a clipboard write
/// (not as a daemon event), once, and not again after a re-attach.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn osc52_clipboard_write_reaches_the_ui() {
    let rig = Rig::new(fast()).await;
    *rig.ui.focused.lock().unwrap() = true;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let pane = m
        .spawn_pane(
            h,
            shell_pane(
                "read x; printf '\\033]52;c;?\\007\\033]52;c;Y2xpcCDinJM=\\007ready\\n'; exec cat",
            ),
        )
        .await
        .unwrap();
    let (sink, mut screen) = Screen::new();
    m.attach_pane(h, pane.id, sink).await.unwrap();
    screen
        .until("first record", |s| !s.records.is_empty())
        .await;
    m.write_input(h, pane.id, b"go\r".to_vec()).unwrap();
    screen.until("ready", |s| s.text().contains("ready")).await;
    eventually("clipboard write", || {
        !rig.ui.clipboard.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        *rig.ui.clipboard.lock().unwrap(),
        vec![ClipboardWrite {
            host_id: h.into(),
            pane: pane.id,
            text: "clip ✓".into(),
        }]
    );
    assert!(
        !rig.ui
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, civet_proto::Event::Clipboard { .. })),
        "clipboard text is not broadcast as a daemon event"
    );
    // Re-attach (full repaint): no second write.
    m.detach_pane(h, pane.id).unwrap();
    let (sink2, mut screen2) = Screen::new();
    m.attach_pane(h, pane.id, sink2).await.unwrap();
    screen2
        .until("repaint", |s| s.text().contains("ready"))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.ui.clipboard.lock().unwrap().len(), 1);
    m.shutdown().await;
}

/// OSC 52 policy: applied only while the window is focused and the pane is
/// attached in the UI, at most once per second per pane; everything else is
/// dropped silently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn osc52_needs_focus_visibility_and_is_rate_limited() {
    let rig = Rig::new(ManagerConfig {
        detach_linger: Duration::from_secs(10),
        ..ManagerConfig::default()
    })
    .await;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    // Each line read prints one OSC 52 write of the line, then "ok <line>".
    let script = "while read x; do printf '\\033]52;c;%s\\007ok %s\\n' \"$(printf %s \"$x\" | base64)\" \"$x\"; done";
    let pane = m.spawn_pane(h, shell_pane(script)).await.unwrap();
    let (sink, mut screen) = Screen::new();
    m.attach_pane(h, pane.id, sink).await.unwrap();
    screen
        .until("first record", |s| !s.records.is_empty())
        .await;
    let writes = || {
        rig.ui
            .clipboard
            .lock()
            .unwrap()
            .iter()
            .map(|w| w.text.clone())
            .collect::<Vec<_>>()
    };

    // Window not focused: dropped.
    m.write_input(h, pane.id, b"one\r".to_vec()).unwrap();
    screen
        .until("ok one", |s| s.text().contains("ok one"))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(writes().is_empty(), "unfocused window");

    // Focused and attached: applied once; a second write within 1 s is
    // rate limited.
    *rig.ui.focused.lock().unwrap() = true;
    m.write_input(h, pane.id, b"two\r".to_vec()).unwrap();
    screen
        .until("ok two", |s| s.text().contains("ok two"))
        .await;
    m.write_input(h, pane.id, b"three\r".to_vec()).unwrap();
    screen
        .until("ok three", |s| s.text().contains("ok three"))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(writes(), vec!["two".to_string()], "rate limited");

    // After the interval it works again.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    m.write_input(h, pane.id, b"four\r".to_vec()).unwrap();
    eventually("four", || writes().len() == 2).await;
    assert_eq!(writes()[1], "four");

    // Detached (not visible in the UI) but still mirrored during the
    // linger: dropped.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    m.detach_pane(h, pane.id).unwrap();
    m.write_input(h, pane.id, b"five\r".to_vec()).unwrap();
    eventually("five mirrored", || {
        m.with_view(h, pane.id, |v| {
            v.predictor()
                .mirror()
                .screen_text()
                .join("\n")
                .contains("ok five")
        })
        .unwrap_or(false)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(writes().len(), 2, "detached pane");
    m.shutdown().await;
}

/// Detach, then re-attach right around the moment the detach linger expires:
/// the linger's unsubscribe must never cancel the new attach's subscription.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reattach_racing_the_linger_expiry_keeps_streaming() {
    let linger = Duration::from_millis(150);
    let rig = Rig::new(ManagerConfig {
        detach_linger: linger,
        ..ManagerConfig::default()
    })
    .await;
    let m = &rig.mgr;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let pane = m.spawn_pane(h, shell_pane("exec cat")).await.unwrap();
    let (sink, mut screen) = Screen::new();
    m.attach_pane(h, pane.id, sink).await.unwrap();
    screen
        .until("first record", |s| !s.records.is_empty())
        .await;
    for (i, offset_ms) in [-6i64, -3, -1, 0, 1, 2, 3, 5, 8, 12]
        .into_iter()
        .enumerate()
    {
        m.detach_pane(h, pane.id).unwrap();
        let wait = linger.as_millis() as i64 + offset_ms;
        tokio::time::sleep(Duration::from_millis(wait.max(0) as u64)).await;
        let (sink, mut screen) = Screen::new();
        m.attach_pane(h, pane.id, sink).await.unwrap();
        let marker = format!("race-{i}");
        m.write_input(h, pane.id, format!("{marker}\r").into_bytes())
            .unwrap();
        screen
            .until(&marker, |s| s.text().matches(&marker).count() >= 2)
            .await;
        // Still subscribed a while later (a late unsubscribe would stop it).
        tokio::time::sleep(linger).await;
        let later = format!("later-{i}");
        m.write_input(h, pane.id, format!("{later}\r").into_bytes())
            .unwrap();
        screen
            .until(&later, |s| s.text().matches(&later).count() >= 2)
            .await;
    }
    m.shutdown().await;
}

/// Records `civet://ports` and `civet://forwards` on top of [`RecordingUi`].
#[derive(Default)]
struct PortsUi {
    base: RecordingUi,
    ports: Mutex<Vec<civet_client::events::PortsEvent>>,
    forwards: Mutex<Vec<civet_client::events::ForwardsEvent>>,
}

impl UiEvents for PortsUi {
    fn host_state(&self, e: HostStateEvent) {
        self.base.host_state(e);
    }
    fn bootstrap_progress(&self, e: BootstrapProgressEvent) {
        self.base.bootstrap_progress(e);
    }
    fn daemon_event(&self, e: DaemonEventPayload) {
        self.base.daemon_event(e);
    }
    fn agent_attention(&self, e: AgentAttentionEvent) {
        self.base.agent_attention(e);
    }
    fn window_focused(&self) -> bool {
        false
    }
    fn notify(&self, _title: &str, _body: &str) {}
    fn ports(&self, e: civet_client::events::PortsEvent) {
        self.ports.lock().unwrap().push(e);
    }
    fn forwards(&self, e: civet_client::events::ForwardsEvent) {
        self.forwards.lock().unwrap().push(e);
    }
}

async fn ports_rig() -> (tempfile::TempDir, Daemon, Arc<PortsUi>, HostManager) {
    let dir = tempfile::Builder::new()
        .prefix("cvt")
        .tempdir_in("/tmp")
        .unwrap();
    let daemon = Daemon::start(daemon_opts(dir.path())).await.unwrap();
    let ui = Arc::new(PortsUi::default());
    let connector = Arc::new(DirConnector {
        state_dir: dir.path().to_path_buf(),
        client_id: ClientId::generate().unwrap(),
        used_keys: Mutex::new(Vec::new()),
    });
    let mgr = HostManager::new(
        fast(),
        ui.clone(),
        connector,
        tokio::runtime::Handle::current(),
    );
    (dir, daemon, ui, mgr)
}

/// Echo server in this process; returns its port.
async fn echo_server() -> u16 {
    use tokio::io::AsyncWriteExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = w.shutdown().await;
            });
        }
    });
    port
}

async fn echo_through(local: u16, data: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", local))
        .await
        .unwrap();
    s.write_all(data).await.unwrap();
    s.shutdown().await.unwrap();
    let mut back = Vec::new();
    tokio::time::timeout(T, s.read_to_end(&mut back))
        .await
        .unwrap()
        .unwrap();
    back
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ports_are_watched_and_forwards_survive_a_daemon_restart() {
    use civet_client::events::PortsStatus;
    let (dir, daemon, ui, m) = ports_rig().await;
    let h = "local";
    m.connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let port = echo_server().await;

    // The listener shows up in the ports report.
    eventually("port reported", || {
        let p = m.list_ports(h).unwrap();
        p.status == PortsStatus::Watching && p.ports.iter().any(|x| x.port == port)
    })
    .await;
    assert!(
        ui.ports
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.ports.iter().any(|x| x.port == port)),
        "civet://ports carried the port"
    );

    // This Mac: never the same port number (the daemon would dial the
    // forward's own listener).
    let fwd = m.forward_port(h, port, None).await.unwrap();
    assert_eq!(fwd.remote_port, port);
    assert_ne!(fwd.local_port, port);
    // Forwarding again returns the same forward; asking for another local
    // port for it is refused.
    assert_eq!(m.forward_port(h, port, None).await.unwrap(), fwd);
    assert_eq!(
        m.forward_port(h, port, Some(1)).await.unwrap_err().code,
        "alreadyExists"
    );
    assert_eq!(
        m.forward_port(h, port + 1, Some(port + 1))
            .await
            .unwrap_err()
            .code,
        "invalidArgument"
    );
    let data: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
    assert_eq!(echo_through(fwd.local_port, &data).await, data);
    assert_eq!(
        m.list_forwards(h).unwrap(),
        vec![fwd.clone()]
            .into_iter()
            .map(|mut f| {
                f.connections = 0;
                f
            })
            .collect::<Vec<_>>()
    );
    assert!(!ui.forwards.lock().unwrap().is_empty());

    // A daemon restart re-bootstraps the host; the forward keeps its local
    // port and works over the new session.
    let first = m.list_hosts()[0].instance_id.clone();
    daemon.shutdown("test restart").await;
    let daemon = Daemon::start(daemon_opts(dir.path())).await.unwrap();
    eventually("re-bootstrapped", || {
        let s = &m.list_hosts()[0];
        s.instance_id != first && s.state == HostState::Connected
    })
    .await;
    assert_eq!(
        echo_through(fwd.local_port, b"after restart").await,
        b"after restart"
    );

    // Nothing listens on the far side: the local connection is closed and
    // the forward reports why.
    let dead = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let f2 = m.forward_port(h, dead, None).await.unwrap();
    {
        use tokio::io::AsyncReadExt;
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", f2.local_port))
            .await
            .unwrap();
        let mut buf = [0u8; 16];
        match tokio::time::timeout(T, s.read(&mut buf)).await.unwrap() {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected the connection to close, got {other:?}"),
        }
    }
    eventually("error reported", || {
        m.list_forwards(h)
            .unwrap()
            .iter()
            .any(|f| f.remote_port == dead && f.last_error.is_some())
    })
    .await;

    // Stopping closes the local listener. It aborts the accept task, which
    // drops the listener when a worker next polls it, so under load the port
    // can still accept for a moment after stop_forward returns: wait for it.
    m.stop_forward(h, port).unwrap();
    assert_eq!(m.stop_forward(h, port).unwrap_err().code, "notFound");
    eventually("listener closed", || {
        std::net::TcpStream::connect(("127.0.0.1", fwd.local_port)).is_err()
    })
    .await;
    m.disconnect_host(h).await.unwrap();
    daemon.shutdown("test done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ports_are_unsupported_on_the_stream_link() {
    use civet_client::events::PortsStatus;
    let (_dir, daemon, _ui, m) = ports_rig().await;
    m.connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    eventually("unsupported", || {
        m.list_ports("local").unwrap().status == PortsStatus::Unsupported
    })
    .await;
    m.disconnect_host("local").await.unwrap();
    daemon.shutdown("test done").await;
}
