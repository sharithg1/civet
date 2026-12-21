//! The attach-only `SshConnector` (a dev build sharing the installed app's
//! daemons, `CIVET_DEV_SHARED_DAEMONS`) against a real in-process daemon in a
//! temp state dir, standing in for the installed app's `~/.civet` daemon:
//! it attaches next to the "installed app" and never starts, restarts or
//! resizes what is not its own.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use civet_client::connect::SshConnector;
use civet_client::events::{
    AgentAttentionEvent, BootstrapProgressEvent, DaemonEventPayload, HostStateEvent, HostTarget,
    ProgressStep, TransportChoice, UiEvents,
};
use civet_client::hosts::{HostManager, ManagerConfig};
use civet_proto::{ClientId, CommandSpec, PaneId, SpawnPaneRequest, TermSize};
use civet_transport::TransportKind;
use civetd::daemon::{Daemon, DaemonOptions};

#[derive(Default)]
struct StepsUi {
    steps: Mutex<Vec<ProgressStep>>,
}

impl UiEvents for StepsUi {
    fn host_state(&self, _: HostStateEvent) {}
    fn bootstrap_progress(&self, e: BootstrapProgressEvent) {
        self.steps.lock().unwrap().push(e.step);
    }
    fn daemon_event(&self, _: DaemonEventPayload) {}
    fn agent_attention(&self, _: AgentAttentionEvent) {}
    fn window_focused(&self) -> bool {
        true
    }
    fn notify(&self, _: &str, _: &str) {}
}

fn daemon_opts(dir: &Path) -> DaemonOptions {
    let mut o = DaemonOptions::new(dir);
    o.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    o.port_range = 0..=0;
    o.shell = Some("/bin/sh".into());
    o
}

fn attach_connector(state_dir: &Path) -> SshConnector {
    let mut c = SshConnector::new(ClientId::generate().unwrap(), None);
    c.local_state_dir = Some(state_dir.to_path_buf());
    c.attach_only = true;
    c
}

fn manager(state_dir: &Path, cfg: ManagerConfig, ui: Arc<StepsUi>) -> HostManager {
    manager_over(attach_connector(state_dir), cfg, ui)
}

fn manager_over(c: SshConnector, cfg: ManagerConfig, ui: Arc<StepsUi>) -> HostManager {
    HostManager::new(cfg, ui, Arc::new(c), tokio::runtime::Handle::current())
}

/// Starts a daemon in `dir` again after a shutdown (its lock can look held
/// for a moment, as in `tests/hosts.rs`).
async fn start_again(dir: &Path) -> Daemon {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match Daemon::start(daemon_opts(dir)).await {
            Ok(d) => return d,
            Err(e) if std::time::Instant::now() < deadline => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(e) => panic!("restarting civetd: {e:?}"),
        }
    }
}

async fn eventually<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn dev_config() -> ManagerConfig {
    ManagerConfig {
        resize_shared_panes: false,
        ..ManagerConfig::default()
    }
}

fn cat_pane() -> SpawnPaneRequest {
    SpawnPaneRequest {
        worktree: None,
        cwd: Some("/tmp".into()),
        command: Some(CommandSpec::new("/bin/cat", Vec::<String>::new())),
        env: Vec::new(),
        size: TermSize::new(80, 24),
        title: None,
        agent: None,
    }
}

async fn size_of(mgr: &HostManager, pane: PaneId) -> TermSize {
    let panes = mgr.list_panes("local").await.unwrap();
    panes.into_iter().find(|p| p.id == pane).expect("pane").size
}

async fn eventually_size(mgr: &HostManager, pane: PaneId, want: TermSize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let got = size_of(mgr, pane).await;
        if got == want {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{pane:?}: {got:?}, want {want:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attaches_beside_the_installed_app_and_leaves_its_daemon_alone() {
    let dir = tempfile::Builder::new()
        .prefix("cva")
        .tempdir_in("/tmp")
        .unwrap();
    let state = dir.path().to_path_buf();
    let daemon = Daemon::start(daemon_opts(&state)).await.unwrap();

    // The "installed app": a client of its own that resizes as usual.
    let installed = manager(&state, ManagerConfig::default(), Arc::default());
    let s0 = installed
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let theirs = installed.spawn_pane("local", cat_pane()).await.unwrap();

    // The dev build attaches to the same daemon.
    let ui = Arc::new(StepsUi::default());
    let dev = manager(&state, dev_config(), ui.clone());
    let files_before = entries(&state);
    let s = dev
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    assert_eq!(s.transport, Some(TransportKind::Quic));
    assert_eq!(s.instance_id, s0.instance_id, "the same daemon instance");
    assert_eq!(s.daemon_version.as_deref(), Some(civetd::VERSION));
    assert_eq!(s.upgrade, None, "never an upgrade offer");
    {
        let steps = ui.steps.lock().unwrap();
        assert!(
            !steps
                .iter()
                .any(|s| matches!(s, ProgressStep::Upload | ProgressStep::Start)),
            "attach only: {steps:?}"
        );
    }
    assert_eq!(
        entries(&state),
        files_before,
        "nothing written to its state dir"
    );

    // It sees the installed app's panes.
    let listed = dev.list_panes("local").await.unwrap();
    assert!(listed.iter().any(|p| p.id == theirs.id), "{listed:?}");

    // Showing their pane at another size does not resize it.
    dev.resize_pane("local", theirs.id, TermSize::new(120, 40))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(size_of(&dev, theirs.id).await, TermSize::new(80, 24));

    // Its own panes follow its window.
    let mine = dev.spawn_pane("local", cat_pane()).await.unwrap();
    dev.resize_pane("local", mine.id, TermSize::new(100, 30))
        .await
        .unwrap();
    eventually_size(&dev, mine.id, TermSize::new(100, 30)).await;

    // The installed app was not displaced by the second client (its own
    // client id) and still resizes its pane.
    installed
        .resize_pane("local", theirs.id, TermSize::new(90, 25))
        .await
        .unwrap();
    eventually_size(&installed, theirs.id, TermSize::new(90, 25)).await;

    // "Restart daemon" is refused before anything is torn down: the dev
    // build stays connected, the daemon and every pane live on.
    let err = dev.restart_daemon("local").await.unwrap_err();
    assert!(err.message.contains("never restarts"), "{err:?}");
    let after = dev.list_panes("local").await.unwrap();
    assert!(after.iter().any(|p| p.id == theirs.id) && after.iter().any(|p| p.id == mine.id));
    assert_eq!(installed.list_panes("local").await.unwrap().len(), 2);

    // The stream link is the daemon's unix socket (no civetd binary runs).
    dev.disconnect_host("local").await.unwrap();
    let s2 = dev
        .connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap();
    assert_eq!(s2.transport, Some(TransportKind::Stream));
    assert_eq!(s2.instance_id, s0.instance_id, "reattached, not restarted");
    assert_eq!(installed.list_panes("local").await.unwrap().len(), 2);

    dev.shutdown().await;
    installed.shutdown().await;
    daemon.shutdown("test done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_running_daemon_it_fails_and_starts_none() {
    let dir = tempfile::Builder::new()
        .prefix("cvn")
        .tempdir_in("/tmp")
        .unwrap();

    // No state dir at all: an error once the wait is over, and nothing is
    // created.
    let missing = dir.path().join("state");
    let mut c = attach_connector(&missing);
    c.attach_wait = Duration::from_millis(300);
    let dev = manager_over(c, dev_config(), Arc::default());
    let started = std::time::Instant::now();
    let err = dev
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap_err();
    assert!(err.message.contains("no running civetd"), "{err:?}");
    assert!(started.elapsed() >= Duration::from_millis(300), "it waited");
    assert!(!missing.exists(), "no state dir was created");

    // A daemon.json left by a daemon that is gone: the attach fails, and
    // no daemon is started in its place.
    let stale = dir.path().join("stale");
    let daemon = Daemon::start(daemon_opts(&stale)).await.unwrap();
    let line = std::fs::read_to_string(stale.join("daemon.json")).unwrap();
    daemon.shutdown("test").await;
    std::fs::write(stale.join("daemon.json"), &line).unwrap();
    let before = entries(&stale);
    let mut c = attach_connector(&stale);
    c.attach_wait = Duration::from_millis(300);
    let dev = manager_over(c, dev_config(), Arc::default());
    let err = dev
        .connect_host(HostTarget::Local, TransportChoice::Ssh)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("attaching to the running civetd"),
        "{err:?}"
    );
    assert_eq!(entries(&stale), before, "nothing started or rewritten");
    assert_eq!(
        std::fs::read_to_string(stale.join("daemon.json")).unwrap(),
        line
    );
}

/// The installed app restarts its daemon: the dev build waits for the new
/// one and re-attaches (a failed re-bootstrap would be final), and what it
/// spawned on the old daemon is no longer its own: pane ids restart with
/// each daemon, so the installed app's new pane with a reused id is never
/// resized by the dev build.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_daemon_is_reattached_and_old_pane_ownership_dropped() {
    let dir = tempfile::Builder::new()
        .prefix("cvr")
        .tempdir_in("/tmp")
        .unwrap();
    let state = dir.path().to_path_buf();
    let daemon = Daemon::start(daemon_opts(&state)).await.unwrap();
    let dev = manager(&state, dev_config(), Arc::default());
    let s0 = dev
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let mine = dev.spawn_pane("local", cat_pane()).await.unwrap();

    // The installed app restarts its daemon (stop, then start).
    daemon.shutdown("restart").await;
    let daemon = start_again(&state).await;
    let s1 = eventually("the dev build re-attaches", async || {
        dev.list_hosts().into_iter().find(|h| {
            h.host_id == "local"
                && h.state == civet_client::events::HostState::Connected
                && h.instance_id.is_some()
                && h.instance_id != s0.instance_id
        })
    })
    .await;
    assert_ne!(s1.instance_id, s0.instance_id);

    // The installed app's first pane on the new daemon reuses the id.
    let installed = manager(&state, ManagerConfig::default(), Arc::default());
    installed
        .connect_host(HostTarget::Local, TransportChoice::Auto)
        .await
        .unwrap();
    let theirs = installed.spawn_pane("local", cat_pane()).await.unwrap();
    assert_eq!(theirs.id, mine.id, "the id this test is about");

    let resized = eventually("the dev build lists the new pane", async || {
        let ok = dev
            .resize_pane("local", theirs.id, TermSize::new(120, 40))
            .await
            .is_ok();
        ok.then_some(())
    })
    .await;
    let () = resized;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(size_of(&installed, theirs.id).await, TermSize::new(80, 24));

    dev.shutdown().await;
    installed.shutdown().await;
    daemon.shutdown("test done").await;
}
