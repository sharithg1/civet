//! store.test.ts ports: the state transitions, without a daemon (the
//! client's connector always fails; the live flow is in `crate::shell_tests`).

use std::sync::{Arc, OnceLock};

use civet_client::error::CmdError;
use civet_client::events::{
    AgentAttentionEvent, DaemonEventPayload, DaemonUpgrade, HostState, HostStateEvent, HostTarget,
    RepoKind, RepoView, TransportChoice,
};
use civet_client::hosts::{Connector, Established, ManagerConfig, Progress};
use civet_proto::{
    AgentStatus, AgentStatusEvent, AgentStatusSource, Event, PaneId, RepoId, RepoInfo, WorktreeId,
    WorktreeInfo,
};
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};

use super::*;
use crate::app_state::AppState;
use crate::logic::worktree_view::tests::pane;
use crate::models::prefs::{AgentKind, PrefValues, Prefs};
use crate::models::saved_hosts::SavedHosts;

/// A connector that never connects.
pub(crate) struct NoConnector;

impl Connector for NoConnector {
    fn connect<'a>(
        &'a self,
        _target: &'a HostTarget,
        _choice: TransportChoice,
        _replace: bool,
        _progress: Progress,
    ) -> BoxFuture<'a, Result<Established, CmdError>> {
        Box::pin(async { Err(CmdError::new("daemonBusy", "busy")) })
    }
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    })
}

/// The app state over in-memory prefs and a client that never connects.
pub(crate) fn app(cx: &mut TestAppContext) -> AppState {
    app_with(Arc::new(NoConnector), cx)
}

/// [`app`] over `connector`.
fn app_with(connector: Arc<dyn Connector>, cx: &mut TestAppContext) -> AppState {
    cx.update(|cx| {
        let (client, _events) = Client::new(
            runtime().handle().clone(),
            connector,
            ManagerConfig::default(),
        );
        let prefs = cx.new(|_| Prefs::in_memory(PrefValues::default()));
        let saved = cx.new(|_| SavedHosts::in_memory(Vec::new()));
        AppState::with_models(
            client,
            std::path::Path::new("/nonexistent"),
            prefs,
            saved,
            1280.,
            cx,
        )
    })
}

pub(crate) fn host_event(state: HostState) -> HostStateEvent {
    HostStateEvent {
        host_id: "h".into(),
        state,
        transport: None,
        rtt_ms: None,
        message: None,
        upgrade: None,
        instance_id: None,
    }
}

pub(crate) fn wt(id: &str, repo: &str, main: bool) -> WorktreeInfo {
    WorktreeInfo {
        id: WorktreeId(id.into()),
        repo: RepoId(repo.into()),
        path: format!("/{id}"),
        branch: Some(id.into()),
        head: None,
        is_main: main,
        locked: false,
    }
}

pub(crate) fn repo(id: &str, kind: RepoKind) -> RepoView {
    RepoView {
        repo: RepoInfo {
            id: RepoId(id.into()),
            name: id.into(),
            path: format!("/{id}"),
            default_branch: Some("main".into()),
        },
        kind,
        roots: None,
    }
}

fn pane_in(id: u64, worktree: &str) -> Pane {
    let mut p = pane(id);
    p.info.worktree = Some(WorktreeId(worktree.into()));
    p
}

/// A connected host `h` with repo `r` (worktrees `main`, `a`, `b`) and
/// panes 1, 2 in `a`.
fn seeded(cx: &mut TestAppContext) -> (AppState, Entity<Store>) {
    let state = app(cx);
    let store = state.store.clone();
    store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
        s.worktrees.insert(
            wt_key("h", "r"),
            vec![
                wt("main", "r", true),
                wt("a", "r", false),
                wt("b", "r", false),
            ],
        );
        let panes = s.panes.entry("h".into()).or_default();
        panes.insert(PaneId(2), pane_in(2, "a"));
        panes.insert(PaneId(1), pane_in(1, "a"));
    });
    (state, store)
}

/// Lets the client's (failing) calls finish on the tokio runtime and their
/// replies land. Tests that reach the client call `allow_parking` first.
pub(crate) fn settle(cx: &mut TestAppContext) {
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.run_until_parked();
    }
}

fn tab_panes(s: &Store, worktree: &str) -> Vec<Vec<PaneId>> {
    s.workspaces
        .get(&ws_key("h", worktree))
        .map(|w| w.tabs.iter().map(Tab::panes).collect())
        .unwrap_or_default()
}

fn toast_titles(state: &AppState, cx: &mut TestAppContext) -> Vec<String> {
    cx.read(|cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .iter()
            .map(|t| t.title.to_string())
            .collect()
    })
}

#[gpui::test]
fn a_reply_snapshot_never_overwrites_a_newer_status_from_events(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        let mut created = pane_in(5, "a").info;
        created.status = AgentStatus::Unknown;
        s.on_daemon_event(
            DaemonEventPayload {
                host_id: "h".into(),
                event: Event::PaneCreated(created.clone()),
            },
            cx,
        );
        s.on_daemon_event(
            DaemonEventPayload {
                host_id: "h".into(),
                event: Event::AgentStatus(AgentStatusEvent {
                    pane: PaneId(5),
                    status: AgentStatus::Running,
                    previous: AgentStatus::Unknown,
                    source: AgentStatusSource::Hook,
                    message: Some("fix the flaky test".into()),
                    at_ms: 0,
                }),
            },
            cx,
        );
        s.add_pane_snapshot("h", created, cx);
        let p = s.pane("h", PaneId(5)).unwrap();
        assert_eq!(p.status, AgentStatus::Running);
        // The first prompt labels the session.
        assert_eq!(p.prompt.as_deref(), Some("fix the flaky test"));
    });
}

/// An attach-only connector (a dev build sharing the installed app's
/// daemons): it refuses `replace`.
struct AttachOnlyConnector;

impl Connector for AttachOnlyConnector {
    fn connect<'a>(
        &'a self,
        _target: &'a HostTarget,
        _choice: TransportChoice,
        _replace: bool,
        _progress: Progress,
    ) -> BoxFuture<'a, Result<Established, CmdError>> {
        Box::pin(async { Err(CmdError::bootstrap("not in this test")) })
    }

    fn refuses_replace(&self) -> Option<&'static str> {
        Some("never restarts shared daemons")
    }
}

/// A dev build sharing the installed app's daemons says it won't restart
/// one, with no confirm, and the host stays connected (its session is
/// untouched, so nothing may mark it connecting or failed).
#[gpui::test]
fn an_attach_only_client_refuses_a_restart_and_stays_connected(cx: &mut TestAppContext) {
    let state = app_with(Arc::new(AttachOnlyConnector), cx);
    let store = state.store.clone();
    store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.request_restart_daemon("h", cx);
        s.restart_daemon("h", cx).detach();
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| state.layout.read(cx).confirm.is_none()));
    assert_eq!(
        store.read_with(cx, |s, _| s.hosts.get("h").map(|h| h.state)),
        Some(HostState::Connected)
    );
    assert_eq!(
        toast_titles(&state, cx),
        [
            "Not restarting the daemon on h",
            "Not restarting the daemon on h"
        ]
    );
}

#[gpui::test]
fn shows_the_daemon_upgrade_once_and_offers_a_confirmed_restart(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let upgrade = DaemonUpgrade {
        running_version: "0.1.1".into(),
        available_version: "0.1.2".into(),
        live_panes: 3,
    };
    store.update(cx, |s, cx| {
        for _ in 0..2 {
            let mut e = host_event(HostState::Connected);
            e.upgrade = Some(upgrade.clone());
            s.on_host_state(e, cx);
        }
        assert_eq!(
            s.upgrade_summary("h").as_deref(),
            Some("civetd v0.1.1 running · v0.1.2 available · 2 live panes")
        );
        s.request_restart_daemon("h", cx);
    });
    assert_eq!(
        toast_titles(&state, cx),
        ["civetd v0.1.2 is available on h"]
    );
    let confirm = cx.read(|cx| state.layout.read(cx).confirm.clone()).unwrap();
    assert_eq!(confirm.title, "Restart daemon on h?");
    assert_eq!(
        confirm.body,
        "This replaces civetd v0.1.1 on h with v0.1.2. 2 live panes (agents and shells) will be closed and their processes stop. Worktrees and files are not touched."
    );
    assert_eq!(confirm.confirm_label, "Restart daemon (closes 2 panes)");
    assert!(confirm.focus_cancel);
}

#[gpui::test]
fn a_daemon_that_restarted_unseen_drops_its_panes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        let mut e = host_event(HostState::Connected);
        e.instance_id = Some("one".into());
        s.on_host_state(e, cx);
        s.select_worktree("h", "a", cx);
        assert_eq!(tab_panes(s, "a"), [[PaneId(1)], [PaneId(2)]]);
        let mut e = host_event(HostState::Connected);
        e.instance_id = Some("two".into());
        s.on_host_state(e, cx);
        assert!(s.panes["h"].is_empty());
        assert!(tab_panes(s, "a").is_empty());
        // A new pane 1 of the new daemon gets a tab.
        s.add_pane_snapshot("h", pane_in(1, "a").info, cx);
        s.open_pane_in_tab("h", "a", PaneId(1), true, cx);
        assert_eq!(tab_panes(s, "a"), [[PaneId(1)]]);
    });
    settle(cx);
}

#[gpui::test]
fn reconnected_toasts_once_back_from_reconnecting(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Reconnecting), cx);
        s.on_host_state(host_event(HostState::Connected), cx);
    });
    settle(cx);
    assert_eq!(
        toast_titles(&state, cx)[0],
        "Reconnected to h · sessions resumed"
    );
}

#[gpui::test]
fn a_busy_incompatible_daemon_is_remembered(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_, store) = seeded(cx);
    let task = store.update(cx, |s, cx| {
        s.connect_host(
            HostTarget::Ssh {
                destination: " devbox ".into(),
                port: None,
                extra_args: vec![],
            },
            TransportChoice::Auto,
            cx,
        )
    });
    settle(cx);
    let err = cx.foreground_executor().block_test(task).unwrap_err();
    assert_eq!(err.code, "daemonBusy");
    store.read_with(cx, |s, _| {
        let h = s.host("devbox").unwrap();
        assert_eq!(h.state, HostState::Failed);
        assert_eq!(h.error_code.as_deref(), Some("daemonBusy"));
    });
}

#[gpui::test]
fn selecting_a_worktree_opens_its_panes_and_tracks_mru(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    cx.update(|cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.collapsed_hosts.insert("h".into(), true);
                v.collapsed_repos.insert(wt_key("h", "r"), true);
            })
        })
    });
    store.update(cx, |s, cx| {
        s.unread.insert(ws_key("h", "a"), AgentStatus::Done);
        s.select_worktree("h", "a", cx);
        // First visit: a tab per running pane, by id; the first is active.
        assert_eq!(tab_panes(s, "a"), [[PaneId(1)], [PaneId(2)]]);
        let ws = &s.workspaces[&ws_key("h", "a")];
        assert_eq!(ws.active_tab, Some(ws.tabs[0].id()));
        assert!(s.unread.is_empty());
        s.select_worktree("h", "b", cx);
        s.select_worktree("h", "main", cx);
        assert_eq!(
            s.mru,
            [ws_key("h", "main"), ws_key("h", "b"), ws_key("h", "a")]
        );
        s.select_previous_worktree(cx);
        assert_eq!(s.active_key(), Some(ws_key("h", "b")));
        s.cycle_worktree(1, cx);
        assert_eq!(s.active_key(), Some(ws_key("h", "main")));
        s.cycle_worktree(-1, cx);
        assert_eq!(s.active_key(), Some(ws_key("h", "b")));
    });
    cx.read(|cx| {
        let p = state.prefs.read(cx).get();
        assert!(p.collapsed_hosts.is_empty());
        assert!(p.collapsed_repos.is_empty());
    });
}

#[gpui::test]
fn move_tab_reorders_and_clamps(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        s.open_file_tab("h", "a", "README.md", false, cx);
        let key = ws_key("h", "a");
        let ids: Vec<TabId> = s.workspaces[&key].tabs.iter().map(Tab::id).collect();
        s.move_tab(&key, ids[0], 99, cx);
        let after: Vec<TabId> = s.workspaces[&key].tabs.iter().map(Tab::id).collect();
        assert_eq!(after, [ids[1], ids[2], ids[0]]);
        s.move_tab(&key, ids[0], 0, cx);
        let after: Vec<TabId> = s.workspaces[&key].tabs.iter().map(Tab::id).collect();
        assert_eq!(after, ids);
    });
}

#[gpui::test]
fn files_open_in_tabs_of_their_own_once_each(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        let key = ws_key("h", "a");
        // Inserted after the active tab (the first pane tab).
        s.open_file_tab("h", "a", "src/a.rs", false, cx);
        s.open_file_tab("h", "a", "src/a.rs", false, cx);
        let tabs = &s.workspaces[&key].tabs;
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs[1].as_file().unwrap().path, "src/a.rs");
        // A file and its diff are distinct tabs.
        let diff = DiffTarget {
            side: DiffSide::Unstaged,
            old_path: None,
        };
        s.open_diff_tab("h", "a", "src/a.rs", diff, false, cx);
        assert_eq!(s.workspaces[&key].tabs.len(), 4);
        // Rename and delete follow the Files tab.
        s.retarget_file_tabs("h", "a", "src", "lib", cx);
        assert_eq!(
            s.workspaces[&key].tabs[1].as_file().unwrap().path,
            "lib/a.rs"
        );
        s.close_file_tabs("h", "a", &["lib".into()], cx);
        let tabs = &s.workspaces[&key].tabs;
        assert_eq!(tabs.len(), 3);
        assert!(
            tabs.iter()
                .any(|t| t.as_file().is_some_and(|f| f.diff.is_some()))
        );
    });
}

#[gpui::test]
fn preview_tabs_are_replaced_in_place_until_pinned(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        let key = ws_key("h", "b");
        s.open_file_tab("h", "b", "one", true, cx);
        s.open_file_tab("h", "b", "two", true, cx);
        let paths = |s: &Store| -> Vec<(String, bool)> {
            s.workspaces[&key]
                .tabs
                .iter()
                .filter_map(Tab::as_file)
                .map(|f| (f.path.clone(), f.preview))
                .collect()
        };
        assert_eq!(paths(s), [("two".into(), true)]);
        // A double-click open pins the preview tab.
        s.open_file_tab("h", "b", "two", false, cx);
        assert_eq!(paths(s), [("two".into(), false)]);
        s.open_file_tab("h", "b", "three", true, cx);
        let id = s.workspaces[&key].active_tab.unwrap();
        s.pin_tab(&key, id, cx);
        s.open_file_tab("h", "b", "four", true, cx);
        assert_eq!(
            paths(s),
            [
                ("two".into(), false),
                ("three".into(), false),
                ("four".into(), true)
            ]
        );
        // Closing the active tab activates its left neighbour.
        let four = s.workspaces[&key].active_tab.unwrap();
        s.close_tab(&key, four, cx);
        let ws = &s.workspaces[&key];
        assert_eq!(ws.active().unwrap().as_file().unwrap().path, "three");
    });
}

#[gpui::test]
fn a_worktree_removed_outside_civet_loses_its_tabs_and_the_selection(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        s.unread.insert(ws_key("h", "a"), AgentStatus::Done);
        s.apply_worktree_list(
            "h",
            "r",
            vec![wt("main", "r", true), wt("b", "r", false)],
            cx,
        );
        assert!(!s.workspaces.contains_key(&ws_key("h", "a")));
        assert!(s.unread.is_empty());
        assert!(!s.mru.contains(&ws_key("h", "a")));
        assert_eq!(s.active_key(), Some(ws_key("h", "main")));
        // Its panes keep running on the host.
        assert_eq!(s.panes_of_worktree("h", "a").len(), 2);
    });
}

#[gpui::test]
fn a_closed_pane_leaves_every_tab_and_splits_collapse(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        let key = ws_key("h", "a");
        // Put pane 2 next to pane 1, then close pane 1.
        let first = s.workspaces[&key].tabs[0].id();
        s.update_workspace(
            &key,
            |w| {
                w.tabs.truncate(1);
                if let Tab::Panes(t) = &mut w.tabs[0] {
                    t.root = crate::logic::pane_tree::split_leaf(
                        &t.root,
                        PaneId(1),
                        PaneId(2),
                        crate::logic::pane_tree::SplitDirection::Row,
                    );
                    t.focused = PaneId(1);
                }
            },
            cx,
        );
        s.on_daemon_event(
            DaemonEventPayload {
                host_id: "h".into(),
                event: Event::PaneClosed { pane: PaneId(1) },
            },
            cx,
        );
        let tab = s.workspaces[&key].tabs[0].as_panes().unwrap().clone();
        assert_eq!(tab.id, first);
        assert_eq!(tab.root.leaves(), [PaneId(2)]);
        assert_eq!(tab.focused, PaneId(2));
        assert!(s.pane("h", PaneId(1)).is_none());
        s.forget_pane("h", PaneId(2), cx);
        assert!(s.workspaces[&key].tabs.is_empty());
        assert_eq!(s.workspaces[&key].active_tab, None);
    });
}

#[gpui::test]
fn closing_a_busy_agent_asks_first(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    store.update(cx, |s, cx| {
        let p = s.panes.get_mut("h").unwrap().get_mut(&PaneId(1)).unwrap();
        p.info.status = AgentStatus::Running;
        p.info.title = "claude".into();
        s.close_panes("h", vec![PaneId(1), PaneId(2)], cx);
    });
    let confirm = cx.read(|cx| state.layout.read(cx).confirm.clone()).unwrap();
    assert_eq!(confirm.title, "Stop running agent?");
    assert_eq!(confirm.body, "claude is still working. Closing ends it.");
    assert_eq!(confirm.confirm_label, "Close anyway");
}

#[gpui::test]
fn attention_marks_unread_and_toasts(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "main", cx);
        s.on_agent_attention(
            AgentAttentionEvent {
                host_id: "h".into(),
                pane: PaneId(7),
                status: AgentStatus::Done,
                previous: AgentStatus::Running,
                title: String::new(),
                worktree: Some("a".into()),
                message: None,
            },
            cx,
        );
        assert_eq!(s.unread.get(&ws_key("h", "a")), Some(&AgentStatus::Done));
    });
    assert_eq!(toast_titles(&state, cx), ["Pane 7"]);
    cx.read(|cx| {
        let t = &state.toaster.toasts.read(cx).toasts()[0];
        assert_eq!(t.body.as_deref(), Some("Agent finished"));
        let extra = &state.toaster.extras.read(cx).map[&t.id];
        assert_eq!(extra.attention, Some(AgentStatus::Done));
        assert_eq!(extra.target.as_ref().unwrap().pane, PaneId(7));
    });
}

#[gpui::test]
fn archiving_the_selected_worktree_selects_the_main_one(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.select_worktree("h", "b", cx);
        s.set_worktree_archived("h", "b", true, cx);
        assert_eq!(s.active_key(), Some(ws_key("h", "main")));
        // Archived worktrees are skipped by ⌥↑ / ⌥↓.
        let visible: Vec<String> = s
            .all_worktrees(true, cx)
            .into_iter()
            .map(|(_, w)| w.id.0)
            .collect();
        assert_eq!(visible, ["main", "a"]);
    });
    cx.read(|cx| {
        assert!(
            state
                .prefs
                .read(cx)
                .get()
                .archived_worktrees
                .contains_key(&ws_key("h", "b"))
        );
    });
}

#[gpui::test]
fn a_folder_project_has_no_worktrees(cx: &mut TestAppContext) {
    let (_, store) = seeded(cx);
    let task = store.update(cx, |s, cx| {
        s.repos
            .get_mut("h")
            .unwrap()
            .push(repo("f", RepoKind::Folder));
        s.worktrees
            .insert(wt_key("h", "f"), vec![wt("froot", "f", true)]);
        assert!(s.is_folder_worktree("h", "froot"));
        assert!(!s.is_folder_worktree("h", "a"));
        s.create_worktree_with_steps(
            CreateWorktree {
                host_id: "h".into(),
                repo: "f".into(),
                branch: "x".into(),
                base: None,
                steps: vec![],
                prompt: String::new(),
                files: Vec::new(),
                setup: false,
                auto_branch: false,
                reuse: None,
                progress: None,
                composer: false,
            },
            cx,
        )
    });
    let err = cx.foreground_executor().block_test(task).unwrap_err();
    assert_eq!(err.message, "Folders and workspaces have no worktrees");
}

#[gpui::test]
fn disconnect_forgets_the_host_and_shows_the_connect_screen(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, store) = seeded(cx);
    let task = store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        s.disconnect_host("h", cx)
    });
    settle(cx);
    cx.foreground_executor().block_test(task);
    settle(cx);
    store.read_with(cx, |s, _| {
        assert!(s.hosts.is_empty());
        assert!(s.active.is_none());
    });
    assert!(cx.read(|cx| state.layout.read(cx).show_connect));
}

#[gpui::test]
fn an_agent_status_change_is_session_activity(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let stamped = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            state
                .prefs
                .read(cx)
                .get()
                .worktree_activity
                .get(&ws_key("h", "a"))
                .copied()
        })
    };
    let status = |s: &mut Store, status, cx: &mut gpui::Context<Store>| {
        s.on_daemon_event(
            DaemonEventPayload {
                host_id: "h".into(),
                event: Event::AgentStatus(AgentStatusEvent {
                    pane: PaneId(1),
                    status,
                    previous: AgentStatus::Unknown,
                    source: AgentStatusSource::Hook,
                    message: None,
                    at_ms: 0,
                }),
            },
            cx,
        )
    };
    // The same status again (a resync) is not activity.
    store.update(cx, |s, cx| status(s, AgentStatus::Unknown, cx));
    assert_eq!(stamped(cx), None);
    store.update(cx, |s, cx| status(s, AgentStatus::Running, cx));
    assert!(stamped(cx).is_some());
}

#[gpui::test]
fn browser_tabs_open_after_the_active_tab_and_show_only_while_active(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let key = ws_key("h", "a");
    store.update(cx, |s, cx| {
        s.select_worktree("h", "a", cx);
        // Tabs for panes 1 and 2; the first is active.
        let first = s.workspaces[&key].tabs[0].id();
        let b = s
            .open_browser_tab("h", "a", "http://localhost:5173/app", cx)
            .unwrap();
        let ws = &s.workspaces[&key];
        assert_eq!(ws.tabs.iter().position(|t| t.id() == b), Some(1));
        assert_eq!(ws.active_tab, Some(b));
        assert_eq!(s.shown_browser_tab(false).map(|t| t.id), Some(b));
        // The stats view replaces it.
        assert!(s.shown_browser_tab(true).is_none());
        // Another tab, another worktree: not shown, still there.
        s.activate_tab(&key, first, cx);
        assert!(s.shown_browser_tab(false).is_none());
        s.activate_tab(&key, b, cx);
        s.select_worktree("h", "b", cx);
        assert!(s.shown_browser_tab(false).is_none());
        assert_eq!(s.browser_tabs().map(|t| t.id).collect::<Vec<_>>(), [b]);
        s.select_worktree("h", "a", cx);
        assert_eq!(s.shown_browser_tab(false).map(|t| t.id), Some(b));
        // A pane leaving keeps it.
        s.forget_pane("h", PaneId(1), cx);
        assert!(s.workspaces[&key].tab(b).is_some());
        // ⌘W on it closes it (no confirmation), activating its neighbour.
        s.close_focused(cx);
        assert!(s.workspaces[&key].tab(b).is_none());
        assert_eq!(s.browser_tabs().count(), 0);
        assert!(s.workspaces[&key].active_tab.is_some());
    });
    drop(state);
}

#[gpui::test]
fn no_browser_tab_in_a_worktree_being_removed(cx: &mut TestAppContext) {
    let (_state, store) = seeded(cx);
    store.update(cx, |s, cx| {
        s.removing.insert(ws_key("h", "b"));
        assert!(
            s.open_browser_tab("h", "b", "http://localhost:3000", cx)
                .is_none()
        );
        assert!(
            s.open_browser_tab("h", "a", "http://localhost:3000", cx)
                .is_some()
        );
    });
}

#[gpui::test]
fn browser_tabs_are_kept_for_the_next_launch(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let key = ws_key("h", "a");
    let saved =
        |cx: &mut TestAppContext| cx.read(|cx| state.prefs.read(cx).get().browser_tabs.clone());
    let (b1, b2) = store.update(cx, |s, cx| {
        let b1 = s
            .open_browser_tab("h", "a", "http://localhost:3000", cx)
            .unwrap();
        let b2 = s
            .open_browser_tab("h", "a", "http://localhost:5173", cx)
            .unwrap();
        (b1, b2)
    });
    assert_eq!(
        saved(cx).get(&key).cloned().unwrap_or_default(),
        ["http://localhost:3000", "http://localhost:5173"]
    );
    // Where the page went, not where it started.
    store.update(cx, |s, cx| {
        s.set_browser_page(b1, Some("http://localhost:3000/inbox".into()), None, cx)
    });
    assert_eq!(saved(cx)[&key][0], "http://localhost:3000/inbox");
    // Closed: forgotten.
    store.update(cx, |s, cx| s.close_tab(&key, b2, cx));
    assert_eq!(saved(cx)[&key], ["http://localhost:3000/inbox"]);
    // The next launch: restored at the end of the worktree's tabs, not
    // active.
    store.update(cx, |s, cx| {
        s.workspaces.clear();
        s.restore_browser_tabs(cx);
        let ws = &s.workspaces[&key];
        let urls: Vec<_> = ws
            .tabs
            .iter()
            .filter_map(Tab::as_browser)
            .map(|b| b.url.clone())
            .collect();
        assert_eq!(urls, ["http://localhost:3000/inbox"]);
        assert_eq!(ws.active_tab, None);
        // A remote host's dev server: forwarded again before it loads.
        assert!(
            ws.tabs
                .iter()
                .filter_map(Tab::as_browser)
                .all(|b| b.needs_forward)
        );
    });
    // A worktree that goes away takes its tabs with it.
    store.update(cx, |s, cx| s.apply_worktree_list("h", "r", Vec::new(), cx));
    assert!(saved(cx).is_empty());
}

#[gpui::test]
fn restored_browser_tabs_leave_room_for_the_panes(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.browser_tabs
                .insert(ws_key("h", "a"), vec!["http://localhost:3000/".into()]);
        })
    });
    store.update(cx, |s, cx| {
        s.restore_browser_tabs(cx);
        s.select_worktree("h", "a", cx);
        let ws = s.active_workspace().unwrap();
        let panes = ws.tabs.iter().filter(|t| t.as_panes().is_some()).count();
        assert_eq!(panes, 2, "a tab per running pane");
        let active = ws.tabs.iter().find(|t| Some(t.id()) == ws.active_tab);
        assert!(
            active.and_then(Tab::as_panes).is_some(),
            "a pane tab is active"
        );
        assert_eq!(
            ws.tabs.iter().filter(|t| t.as_browser().is_some()).count(),
            1
        );
        assert!(
            ws.tabs.last().and_then(Tab::as_browser).is_some(),
            "after the pane tabs"
        );
    });
}

#[gpui::test]
fn restored_tabs_on_this_mac_need_no_forward(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let local = ws_key("local", "/w/a");
    let remote = ws_key("h", "a");
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.browser_tabs
                .insert(local.clone(), vec!["http://localhost:3000/".into()]);
            v.browser_tabs
                .insert(remote.clone(), vec!["https://example.com/".into()]);
        })
    });
    store.update(cx, |s, cx| {
        s.restore_browser_tabs(cx);
        for key in [&local, &remote] {
            let b = s.workspaces[key].tabs[0].as_browser().unwrap();
            assert!(!b.needs_forward, "{key:?}");
        }
    });
}

/// [`pane_in`] as a chat.
fn chat_in(id: u64, worktree: &str) -> Pane {
    let mut p = pane_in(id, worktree);
    p.info.agent = Some("claude".into());
    p.info.size.cols = 0;
    p.info.size.rows = 0;
    p
}

#[gpui::test]
fn a_chat_outlives_its_daemon_with_its_tab_and_prefs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, store) = seeded(cx);
    let chat = chat_in(3, "a").info;
    let key = crate::logic::threads::thread_key("h", chat.id, chat.created_at_ms);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.pinned_threads.push(key.clone());
            v.chat_drafts.insert(key.clone(), "half a thought".into());
        })
    });
    let kept = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let v = state.prefs.read(cx).get();
            (v.pinned_threads.len(), v.chat_drafts.len())
        })
    };
    let restart = |s: &mut Store, id: &str, cx: &mut gpui::Context<Store>| {
        let mut e = host_event(HostState::Connected);
        e.instance_id = Some(id.into());
        s.on_host_state(e, cx);
    };
    store.update(cx, |s, cx| {
        restart(s, "one", cx);
        s.add_pane_snapshot("h", chat.clone(), cx);
        s.select_worktree("h", "a", cx);
        assert_eq!(tab_panes(s, "a").len(), 3);
        restart(s, "two", cx);
        // The terminals went; the chat waits for the new list.
        assert_eq!(tab_panes(s, "a"), [[PaneId(3)]]);
        s.apply_pane_list("h", vec![chat.clone()], cx);
        assert_eq!(tab_panes(s, "a"), [[PaneId(3)]]);
        assert!(s.is_chat("h", PaneId(3)));
        // At rest it loses nothing in a restart; working, it does.
        s.panes
            .get_mut("h")
            .unwrap()
            .get_mut(&PaneId(3))
            .unwrap()
            .info
            .status = AgentStatus::Done;
        assert_eq!(s.live_pane_count("h"), 0);
        s.panes
            .get_mut("h")
            .unwrap()
            .get_mut(&PaneId(3))
            .unwrap()
            .info
            .status = AgentStatus::Running;
        assert_eq!(s.live_pane_count("h"), 1);
    });
    assert_eq!(kept(cx), (1, 1));
    // Its id went to another pane: that one gets none of it.
    store.update(cx, |s, cx| {
        let mut other = pane_in(3, "b").info;
        other.created_at_ms = chat.created_at_ms + 5;
        s.apply_pane_list("h", vec![other], cx);
        assert!(tab_panes(s, "a").is_empty());
        assert!(s.pane("h", PaneId(3)).is_some_and(|p| !p.is_chat()));
    });
    assert_eq!(kept(cx), (0, 0));
}

#[gpui::test]
fn claude_is_a_chat_in_the_threads_view_on_daemons_that_have_them(cx: &mut TestAppContext) {
    let (state, store) = seeded(cx);
    let chat = |kind, cx: &mut TestAppContext| {
        store.read_with(cx, |s, cx| s.starts_chat("h", Some(kind), cx))
    };
    let threads = |on, cx: &mut TestAppContext| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = on))
    };
    let version = |v: Option<&str>, cx: &mut TestAppContext| {
        let v = v.map(str::to_owned);
        store.update(cx, |s, _| s.hosts.get_mut("h").unwrap().daemon_version = v)
    };
    threads(true, cx);
    version(None, cx);
    assert!(!chat(AgentKind::Claude, cx), "a daemon that hasn't said");
    version(Some("0.22.0"), cx);
    assert!(!chat(AgentKind::Claude, cx), "an old daemon: the terminal");
    version(Some(civet_proto::CHAT_MIN_DAEMON_VERSION), cx);
    assert!(chat(AgentKind::Claude, cx));
    assert!(!chat(AgentKind::Codex, cx));
    threads(false, cx);
    assert!(!chat(AgentKind::Claude, cx), "the classic sidebar");
}
