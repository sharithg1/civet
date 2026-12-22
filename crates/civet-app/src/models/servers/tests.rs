use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};

use civet_client::events::RepoKind;
use civet_proto::{PaneId, WorktreeId};
use gpui::TestAppContext;

use super::*;
use crate::app_state::AppState;
use crate::logic::worktree_view::tests::pane;
use crate::models::store::Tab;
use crate::models::store::tests::{app, host_event, repo, wt};

/// Machines that do as they are told, and what they were told.
#[derive(Default)]
pub(crate) struct FakeOps {
    /// The only ports a started server opens (empty: any).
    pub opens: RefCell<Vec<u16>>,
    /// Ports the user already forwards.
    pub forwarded: RefCell<Vec<u16>>,
    /// Ports ssh holds on This Mac.
    pub tunnels: RefCell<Vec<u16>>,
    /// Ports the ssh host `h` forwards.
    forwards: RefCell<Vec<u16>>,
    pub log: RefCell<Vec<String>>,
    pub open: RefCell<BTreeSet<u16>>,
    pub edits: RefCell<Vec<UnsyncedFile>>,
    pub status: RefCell<Option<SyncStatus>>,
    /// Calls (their first word) that fail.
    pub broken: RefCell<HashSet<&'static str>>,
    next: RefCell<u64>,
    /// A server was started on This Mac.
    started: RefCell<bool>,
}

impl FakeOps {
    fn call<T: 'static>(&self, what: &'static str, args: String, value: T) -> SourceFuture<T> {
        self.log.borrow_mut().push(format!("{what} {args}"));
        let r = if self.broken.borrow().contains(what) {
            Err(CmdError::new("io", format!("{what} broke")))
        } else {
            Ok(value)
        };
        Box::pin(async move { r })
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
}

impl ServerOps for FakeOps {
    fn spawn(&self, host: &str, req: SpawnPaneRequest) -> SourceFuture<PaneInfo> {
        assert!(req.worktree.is_none());
        *self.next.borrow_mut() += 1;
        *self.started.borrow_mut() |= host == "local";
        let mut info = pane(100 + *self.next.borrow()).info;
        info.worktree = None;
        info.agent = None;
        info.title = req.title.clone().unwrap();
        let command = req.command.unwrap().args.pop().unwrap();
        let cwd = req.cwd.unwrap();
        self.call("spawn", format!("{host} {cwd} {command}"), info)
    }

    fn kill(&self, host: &str, pane: PaneId) -> SourceFuture<()> {
        if host == "local" {
            *self.started.borrow_mut() = false;
        }
        self.call("kill", format!("{host} {}", pane.0), ())
    }

    fn forward(&self, host: &str, port: u16) -> SourceFuture<bool> {
        let created = !self.forwarded.borrow().contains(&port);
        self.call("forward", format!("{host} {port}"), created)
    }

    fn stop_forward(&self, host: &str, port: u16) {
        self.log
            .borrow_mut()
            .push(format!("unforward {host} {port}"));
    }

    fn port_open(&self, port: u16) -> SourceFuture<bool> {
        // Free until something was started, then taken.
        let opens = self.opens.borrow();
        let started = *self.started.borrow() && (opens.is_empty() || opens.contains(&port));
        let open =
            started || self.open.borrow().contains(&port) || self.tunnels.borrow().contains(&port);
        Box::pin(async move { Ok(open) })
    }

    fn listeners(&self, _: &str) -> SourceFuture<Listeners> {
        let tunnels = self.tunnels.borrow().clone();
        let here = if *self.started.borrow() {
            self.opens.borrow().clone()
        } else {
            Vec::new()
        };
        Box::pin(async move { Ok(Listeners { here, tunnels }) })
    }

    fn sync_forwards(&self, source: SyncSource) -> SourceFuture<Vec<u16>> {
        let on_h = matches!(&source, SyncSource::Ssh { destination, .. } if destination == "h");
        let ports = if on_h {
            self.forwards.borrow().clone()
        } else {
            Vec::new()
        };
        Box::pin(async move { Ok(ports) })
    }

    fn sync_start(&self, req: SyncRequest) -> SourceFuture<()> {
        *self.status.borrow_mut() = Some(SyncStatus::UpToDate);
        self.call("sync", format!("{} {}", req.source.url(), req.checkout), ())
    }

    fn sync_stop(&self, checkout: &str) -> SourceFuture<()> {
        self.call("unsync", checkout.into(), ())
    }

    fn sync_status(&self, _: &str) -> SourceFuture<SyncStatus> {
        let s = self.status.borrow().clone().unwrap_or(SyncStatus::Missing);
        Box::pin(async move { Ok(s) })
    }

    fn snapshot(&self, checkout: &str, _: PathBuf) -> SourceFuture<String> {
        self.call("snapshot", checkout.into(), "tree".into())
    }

    fn unsynced(
        &self,
        checkout: &str,
        base: Option<String>,
        _: PathBuf,
        _: Vec<String>,
    ) -> SourceFuture<Vec<UnsyncedFile>> {
        let files = self.edits.borrow().clone();
        self.call("check", format!("{checkout} {base:?}"), files)
    }

    fn stash(&self, checkout: &str, files: Vec<String>, message: String) -> SourceFuture<()> {
        self.edits.borrow_mut().clear();
        self.call("stash", format!("{checkout} {files:?} {message}"), ())
    }

    fn open_url(&self, url: String) -> SourceFuture<()> {
        self.call("open", url, ())
    }
}

pub(crate) fn config() -> ServerConfig {
    let mut c = ServerConfig::default();
    c.backend.command = "npm run api".into();
    c.ui.command = "npm run dev".into();
    c
}

pub(crate) fn on(worktree: &str) -> WorktreeRef {
    WorktreeRef {
        host_id: "h".into(),
        worktree: worktree.into(),
    }
}

fn host(state: &AppState, id: &str, s: HostState, cx: &mut TestAppContext) {
    state.store.update(cx, |st, cx| {
        let mut e = host_event(s);
        e.host_id = id.into();
        st.on_host_state(e, cx);
    });
    cx.run_until_parked();
}

/// Project `r` on `h` (worktrees main, a, b; a thread in a and in b) with
/// servers, its original checkout on This Mac at /mac, `a` on screen.
pub(crate) fn seeded(cx: &mut TestAppContext) -> (AppState, Rc<FakeOps>) {
    let state = app(cx);
    let ops = Rc::new(FakeOps::default());
    state.servers.update(cx, |s, _| s.set_ops(ops.clone()));
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.threads_sidebar = true;
            v.servers.insert(wt_key("h", "r"), config());
        })
    });
    host(&state, "h", HostState::Connected, cx);
    host(&state, "local", HostState::Connected, cx);
    state.store.update(cx, |s, cx| {
        s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
        s.worktrees.insert(
            wt_key("h", "r"),
            vec![
                wt("main", "r", true),
                wt("a", "r", false),
                wt("b", "r", false),
            ],
        );
        let mut twin = repo("m", RepoKind::Git);
        twin.repo.name = "r".into();
        s.repos.insert("local".into(), vec![twin]);
        s.worktrees
            .insert(wt_key("local", "m"), vec![wt("mac", "m", true)]);
        let panes = s.panes.entry("h".into()).or_default();
        for (id, w) in [(1, "a"), (2, "b")] {
            let mut p = pane(id);
            p.info.worktree = Some(WorktreeId(w.into()));
            p.info.agent = Some("claude".into());
            p.info.title = format!("Task {w}");
            panes.insert(PaneId(id), p);
        }
        s.panes.entry("local".into()).or_default();
        s.select_worktree("h", "a", cx);
    });
    cx.run_until_parked();
    (state, ops)
}

pub(crate) fn run(state: &AppState, target: &str, mode: RunMode, cx: &mut TestAppContext) {
    state
        .servers
        .update(cx, |s, cx| s.run(on(target), mode, cx));
    settle(cx);
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..5 {
        cx.run_until_parked();
        cx.executor().advance_clock(POLL);
    }
    cx.run_until_parked();
}

fn view(state: &AppState, target: &str, cx: &mut TestAppContext) -> ServersView {
    cx.read(|cx| {
        state
            .servers
            .read(cx)
            .view(&on(target), cx)
            .expect("a view")
    })
}

fn states(v: &ServersView) -> Vec<&'static str> {
    v.rows.iter().map(|r| r.state.label()).collect()
}

fn server_tabs(state: &AppState, worktree: &str, cx: &mut TestAppContext) -> Vec<ServerKind> {
    cx.read(|cx| {
        let s = state.store.read(cx);
        s.workspaces
            .get(&ws_key("h", worktree))
            .into_iter()
            .flat_map(|w| w.tabs.iter().filter_map(Tab::as_server).map(|t| t.kind))
            .collect()
    })
}

fn live(state: &AppState, cx: &mut TestAppContext) -> Option<LiveServers> {
    cx.read(|cx| state.servers.read(cx).live(cx).cloned())
}

#[gpui::test]
fn a_run_starts_the_backend_the_sync_and_the_ui(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    let v = view(&state, "a", cx);
    assert_eq!(v.phase, Phase::Idle);
    assert_eq!(states(&v), ["Off", "Off", "Off"]);
    assert_eq!(v.rows[0].detail, "h · a");
    assert_eq!(v.rows[2].detail, "This Mac · original checkout");

    run(&state, "a", RunMode::Start, cx);
    assert_eq!(
        ops.take(),
        [
            "check /mac None",
            "spawn h /a npm run api",
            "forward h 8000",
            "sync h:/a /mac",
            "spawn local /mac npm run dev",
        ]
    );
    let v = view(&state, "a", cx);
    assert_eq!(v.phase, Phase::Here);
    assert_eq!(states(&v), ["Ready", "Up to date", "Ready"]);
    assert_eq!(v.port, Some(5173));
    assert_eq!(
        server_tabs(&state, "a", cx),
        [ServerKind::Backend, ServerKind::Ui]
    );
    // The other thread's view, and its own checkout warning.
    let v = view(&state, "b", cx);
    assert_eq!(
        v.phase,
        Phase::Away {
            title: "Task a".into()
        }
    );
    assert_eq!(states(&v), ["Off", "Another thread", "Ready"]);
    cx.read(|cx| {
        let s = state.servers.read(cx);
        assert_eq!(
            s.syncing_into("local", "mac", cx).as_deref(),
            Some("Task a")
        );
        assert_eq!(s.syncing_into("h", "main", cx), None);
    });
}

#[gpui::test]
fn switching_keeps_the_ui_and_moves_the_rest(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    state.servers.update(cx, |s, cx| {
        s.run(on("b"), RunMode::Start, cx);
        let Phase::Switching { steps, tab } = s.view(&on("b"), cx).unwrap().phase else {
            panic!("not switching");
        };
        let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Stop the backend on a",
                "Start the backend on b",
                "Sync its files to This Mac",
                "UI reloads with the new code"
            ]
        );
        assert_eq!(tab, Some(5173));
    });
    settle(cx);
    // Its own running sync already undid edits: nothing to check.
    assert_eq!(
        ops.take(),
        [
            "unforward h 8000",
            "kill h 101",
            "spawn h /b npm run api",
            "forward h 8000",
            "sync h:/b /mac",
        ]
    );
    assert!(server_tabs(&state, "a", cx).is_empty());
    assert_eq!(view(&state, "b", cx).phase, Phase::Here);
    state
        .store
        .update(cx, |s, cx| s.select_worktree("h", "b", cx));
    settle(cx);
    assert_eq!(
        server_tabs(&state, "b", cx),
        [ServerKind::Backend, ServerKind::Ui]
    );
    // A closed tab stays closed; the panel brings it back.
    // Lost some other way it comes back; closed, it doesn't.
    state
        .store
        .update(cx, |s, cx| s.drop_server_tabs(|_| true, cx));
    settle(cx);
    assert_eq!(server_tabs(&state, "b", cx).len(), 2);
    state.store.update(cx, |s, cx| {
        let key = ws_key("h", "b");
        let tab = s.workspaces[&key]
            .tabs
            .iter()
            .filter_map(Tab::as_server)
            .find(|t| t.kind == ServerKind::Backend)
            .unwrap()
            .id;
        s.close_tab(&key, tab, cx);
    });
    settle(cx);
    assert_eq!(server_tabs(&state, "b", cx), [ServerKind::Ui]);
    state
        .servers
        .update(cx, |s, cx| s.show_log(ServerKind::Backend, cx));
    assert_eq!(server_tabs(&state, "b", cx).len(), 2);
}

#[gpui::test]
fn unsynced_edits_stop_a_run_before_anything_changes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    let edit = UnsyncedFile {
        path: "src/a.ts".into(),
        change: "modified",
    };
    *ops.edits.borrow_mut() = vec![edit.clone()];
    run(&state, "a", RunMode::Start, cx);
    assert_eq!(ops.take(), ["check /mac None"]);
    let v = view(&state, "a", cx);
    assert_eq!(v.phase, Phase::Dirty { files: vec![edit] });
    assert_eq!(live(&state, cx), None);

    run(&state, "a", RunMode::Stash, cx);
    let log = ops.take();
    assert_eq!(log[1], "stash /mac [\"src/a.ts\"] Civet: before running a");
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);
}

#[gpui::test]
fn an_ssh_host_that_forwards_a_servers_port_needs_another_entry(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    *ops.forwards.borrow_mut() = vec![8080, 5173];
    run(&state, "a", RunMode::Start, cx);
    assert!(ops.take().is_empty(), "nothing was touched");
    assert_eq!(live(&state, cx), None);
    let Phase::Failed { error, .. } = view(&state, "a", cx).phase else {
        panic!("the run went on");
    };
    assert!(
        error.contains("port 5173") && error.contains("for h."),
        "{error}"
    );

    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            let c = v.servers.get_mut(&wt_key("h", "r")).unwrap();
            c.sync_host = " h-sync ".into();
        })
    });
    run(&state, "a", RunMode::Start, cx);
    assert!(ops.take().iter().any(|c| c.contains("h-sync:")));
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);
}

#[gpui::test]
fn a_server_on_another_port_is_named_and_adopted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    *ops.opens.borrow_mut() = vec![3000];
    run(&state, "a", RunMode::Start, cx);
    settle(cx);
    let v = view(&state, "a", cx);
    assert!(matches!(v.phase, Phase::Switching { .. }));
    assert_eq!(v.other_ports, Some((ServerKind::Ui, vec![3000])));
    // ssh answering on the port in the settings is not the UI.
    *ops.tunnels.borrow_mut() = vec![5173];
    settle(cx);
    assert!(matches!(
        view(&state, "a", cx).phase,
        Phase::Switching { .. }
    ));
    ops.take();

    state.servers.update(cx, |s, cx| {
        s.use_port(&on("a"), ServerKind::Ui, 3000, cx);
    });
    settle(cx);
    let v = view(&state, "a", cx);
    assert_eq!(
        (v.phase, v.port, v.other_ports),
        (Phase::Here, Some(3000), None)
    );
    let log = ops.take();
    assert!(
        !log.iter()
            .any(|c| c.starts_with("spawn") || c.starts_with("kill")),
        "the servers were kept: {log:?}"
    );
}

#[gpui::test]
fn a_port_an_ssh_connection_holds_is_explained(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    *ops.tunnels.borrow_mut() = vec![5173];
    state
        .servers
        .update(cx, |s, cx| s.run(on("a"), RunMode::Start, cx));
    for _ in 0..12 {
        settle(cx);
    }
    let Phase::Failed { error, .. } = view(&state, "a", cx).phase else {
        panic!("not failed");
    };
    assert!(
        error.contains("ssh connection") && error.contains("5173"),
        "{error}"
    );
}

#[gpui::test]
fn a_run_can_be_stopped_on_its_way(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    *ops.opens.borrow_mut() = vec![3000];
    run(&state, "a", RunMode::Start, cx);
    assert!(matches!(
        view(&state, "a", cx).phase,
        Phase::Switching { .. }
    ));
    ops.take();
    state.servers.update(cx, |s, cx| s.stop(cx));
    assert_eq!(view(&state, "a", cx).phase, Phase::Stopping);
    settle(cx);
    assert_eq!(view(&state, "a", cx).phase, Phase::Idle);
    assert_eq!(live(&state, cx), None);
    let log = ops.take();
    assert_eq!(log.iter().filter(|c| c.starts_with("kill")).count(), 2);
    assert!(log.contains(&"unsync /mac".to_owned()));
}

#[gpui::test]
fn stopping_a_switch_before_it_began_leaves_the_live_thread(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    state.servers.update(cx, |s, cx| {
        s.run(on("b"), RunMode::Start, cx);
        s.stop(cx);
    });
    settle(cx);
    assert!(live(&state, cx).is_some_and(|l| l.worktree == "a" && l.complete));
    assert!(!ops.take().iter().any(|c| c.starts_with("kill")));
}

#[gpui::test]
fn a_taken_port_fails_the_run_and_says_so(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    ops.open.borrow_mut().insert(5173);
    state
        .servers
        .update(cx, |s, cx| s.run(on("a"), RunMode::Start, cx));
    for _ in 0..40 {
        settle(cx);
    }
    let Phase::Failed { steps, error } = view(&state, "a", cx).phase else {
        panic!("not failed");
    };
    assert!(error.contains("Port 5173 is already in use on This Mac"));
    assert_eq!(steps.last().unwrap().state, StepState::Failed);
    // Forgotten, the live thread still says its run didn't finish.
    state.servers.update(cx, |s, cx| s.dismiss(cx));
    assert!(matches!(
        view(&state, "a", cx).phase,
        Phase::Failed { ref steps, .. } if steps.is_empty()
    ));
}

#[gpui::test]
fn stop_ends_everything_and_remembers_what_synced(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    assert_eq!(
        ops.take(),
        [
            "kill local 102",
            "unforward h 8000",
            "kill h 101",
            "unsync /mac",
            "snapshot /mac",
        ]
    );
    assert_eq!(live(&state, cx), None);
    assert!(server_tabs(&state, "a", cx).is_empty());
    assert_eq!(view(&state, "a", cx).phase, Phase::Idle);
    // The next run compares with that, not with the commit.
    run(&state, "a", RunMode::Start, cx);
    assert_eq!(ops.take()[0], "check /mac Some(\"tree\")");
}

#[gpui::test]
fn a_sync_that_wont_stop_stays_in_sight(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.broken.borrow_mut().insert("unsync");
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    let l = live(&state, cx).expect("still live");
    assert_eq!((l.checkout.as_deref(), l.backend), (Some("/mac"), None));
    ops.broken.borrow_mut().clear();
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    assert_eq!(live(&state, cx), None);
}

#[gpui::test]
fn a_lost_machine_leaves_the_ui_up_with_old_code(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    host(&state, "h", HostState::Reconnecting, cx);
    let v = view(&state, "a", cx);
    let Phase::Down { message } = &v.phase else {
        panic!("{:?}", v.phase);
    };
    assert_eq!(
        message,
        "h disconnected just now. The UI is still up, but it's showing the last code that synced."
    );
    assert_eq!(states(&v), ["Unreachable", "Stopped", "Ready, old code"]);
    assert_eq!(v.phase.pill(v.port).label, "Sync stopped");
    // Recorded before the user edits there.
    assert_eq!(ops.take(), ["snapshot /mac"]);

    // Back: its port is forwarded again.
    host(&state, "h", HostState::Connected, cx);
    assert_eq!(ops.take(), ["forward h 8000"]);
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);

    // Stopped while away: the backend is killed when it is back.
    host(&state, "h", HostState::Reconnecting, cx);
    ops.take();
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    assert!(!ops.take().iter().any(|l| l.starts_with("kill h")));
    host(&state, "h", HostState::Connected, cx);
    settle(cx);
    assert_eq!(ops.take(), ["kill h 101"]);
}

#[gpui::test]
fn reconnecting_a_stopped_sync_looks_for_edits_first(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    *ops.status.borrow_mut() = Some(SyncStatus::Stopped("Paused".into()));
    for _ in 0..5 {
        settle(cx);
    }
    assert!(matches!(view(&state, "a", cx).phase, Phase::Down { .. }));
    let recorded = |log: Vec<String>| log.iter().filter(|c| *c == "snapshot /mac").count();
    assert_eq!(recorded(ops.take()), 1);

    // Edited since; a machine that drops now doesn't make that "synced".
    let edit = UnsyncedFile {
        path: "src/a.ts".into(),
        change: "modified",
    };
    *ops.edits.borrow_mut() = vec![edit.clone()];
    host(&state, "h", HostState::Reconnecting, cx);
    host(&state, "h", HostState::Connected, cx);
    settle(cx);
    assert_eq!(recorded(ops.take()), 0);

    state.servers.update(cx, |s, cx| s.reconnect(cx));
    settle(cx);
    assert_eq!(
        view(&state, "a", cx).phase,
        Phase::Dirty { files: vec![edit] }
    );
    assert!(!ops.take().iter().any(|c| c.starts_with("sync ")));
    run(&state, "a", RunMode::Stash, cx);
    assert!(ops.take().iter().any(|c| c.starts_with("sync ")));
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);
}

#[gpui::test]
fn the_users_own_forward_stays(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    *ops.forwarded.borrow_mut() = vec![8000];
    run(&state, "a", RunMode::Start, cx);
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    assert!(!ops.take().iter().any(|c| c.starts_with("unforward")));
}

#[gpui::test]
fn a_leftover_that_could_not_be_stopped_is_tried_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    host(&state, "h", HostState::Reconnecting, cx);
    state.servers.update(cx, |s, cx| s.stop(cx));
    settle(cx);
    ops.broken.borrow_mut().insert("kill");
    host(&state, "h", HostState::Connected, cx);
    settle(cx);
    assert!(ops.take().contains(&"kill h 101".to_owned()));
    ops.broken.borrow_mut().clear();
    host(&state, "h", HostState::Reconnecting, cx);
    host(&state, "h", HostState::Connected, cx);
    settle(cx);
    assert!(ops.take().contains(&"kill h 101".to_owned()));
    cx.read(|cx| assert!(state.prefs.read(cx).get().server_leftovers.is_empty()));
}

#[gpui::test]
fn an_exited_backend_says_so(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, _ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    state.store.update(cx, |s, cx| {
        let p = s.panes.get_mut("h").unwrap();
        p.get_mut(&PaneId(101)).unwrap().info.exited = true;
        cx.notify();
    });
    settle(cx);
    let v = view(&state, "a", cx);
    assert_eq!(
        v.phase,
        Phase::Exited {
            kind: ServerKind::Backend
        }
    );
    assert_eq!(states(&v)[0], "Exited");
}

#[gpui::test]
fn removing_the_worktree_or_the_threads_view_stops_them(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    run(&state, "a", RunMode::Start, cx);
    state.store.update(cx, |s, cx| {
        s.worktrees
            .get_mut(&wt_key("h", "r"))
            .unwrap()
            .retain(|w| w.id.0 != "a");
        cx.notify();
    });
    settle(cx);
    assert_eq!(live(&state, cx), None);
    assert!(ops.take().contains(&"unsync /mac".to_owned()));

    run(&state, "b", RunMode::Start, cx);
    assert!(live(&state, cx).is_some());
    // Even while it is still starting.
    state
        .servers
        .update(cx, |s, cx| s.run(on("b"), RunMode::Restart, cx));
    state
        .prefs
        .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = false));
    settle(cx);
    settle(cx);
    assert_eq!(live(&state, cx), None);
    cx.read(|cx| assert!(state.servers.read(cx).view(&on("b"), cx).is_none()));
}

#[gpui::test]
fn what_cannot_be_placed_is_explained(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, ops) = seeded(cx);
    let failed = |state: &AppState, cx: &mut TestAppContext| {
        run(state, "a", RunMode::Start, cx);
        match view(state, "a", cx).phase {
            Phase::Failed { error, .. } => error,
            p => panic!("{p:?}"),
        }
    };
    let set = |c: ServerConfig, state: &AppState, cx: &mut TestAppContext| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.servers.insert(wt_key("h", "r"), c);
            })
        })
    };
    let mut c = config();
    c.ui.runs_in = RunsIn::Worktree;
    set(c, &state, cx);
    assert!(failed(&state, cx).contains("the worktree is on h"));

    set(config(), &state, cx);
    state.store.update(cx, |s, _| {
        s.repos.remove("local");
    });
    assert!(failed(&state, cx).contains("original checkout on This Mac"));
    assert!(ops.take().is_empty());

    // Its path, typed.
    let mut c = config();
    c.checkout = "/typed/".into();
    set(c, &state, cx);
    run(&state, "a", RunMode::Start, cx);
    assert!(ops.take().contains(&"sync h:/a /typed".to_owned()));
}

#[gpui::test]
fn the_shortcut_asks_before_it_switches(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, _ops) = seeded(cx);
    let press = |cx: &mut TestAppContext| {
        let hit = state.servers.update(cx, |s, cx| s.shortcut(cx));
        settle(cx);
        hit
    };
    assert!(press(cx));
    assert_eq!(view(&state, "a", cx).phase, Phase::Here);
    state
        .servers
        .update(cx, |s, cx| s.set_panel_open(false, cx));
    state
        .store
        .update(cx, |s, cx| s.select_worktree("h", "b", cx));
    // First the panel, which names the live thread; again: the switch.
    press(cx);
    assert!(matches!(view(&state, "b", cx).phase, Phase::Away { .. }));
    press(cx);
    assert_eq!(view(&state, "b", cx).phase, Phase::Here);
    // Live here: it only shows and hides the panel.
    press(cx);
    cx.read(|cx| assert!(!state.servers.read(cx).panel_open));
}
