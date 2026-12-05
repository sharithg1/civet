//! The shell's `#[gpui::test]`s: the root view, its shortcuts and
//! overlays over the models (a client that never connects), and one live
//! run against the in-process daemon: connect, list worktrees, open a pane
//! in the workspace.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use civet_client::events::{HostState, HostTarget, TransportChoice};
use civet_client::hosts::ManagerConfig;
use civet_proto::ClientId;
use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};

use crate::app_state::AppState;
use crate::client::Client;
use crate::models::layout::ConfirmRequest;
use crate::models::prefs::{PrefValues, Prefs};
use crate::models::saved_hosts::SavedHosts;
use crate::models::store::Tab;
use crate::models::store::tests::{app, host_event, settle};
use crate::tests::DirConnector;
use crate::views::RootView;
use crate::views::status_bar::StatusBar;

fn init(cx: &mut TestAppContext) {
    crate::tests::init(cx);
}

/// The root view in a window over `state`.
fn open_root(cx: &mut TestAppContext) -> (Entity<RootView>, &mut VisualTestContext) {
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.run_until_parked();
    (root, vcx)
}

/// A host the store knows, connected or not.
fn add_host(state: &AppState, cx: &mut VisualTestContext, connected: bool) {
    let s = if connected {
        HostState::Connected
    } else {
        HostState::Disconnected
    };
    cx.update(|_, cx| {
        state
            .store
            .update(cx, |st, cx| st.on_host_state(host_event(s), cx))
    });
    cx.run_until_parked();
}

#[gpui::test]
fn first_run_shows_the_connect_screen_full_window(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_show_connect(true, cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let screen = root.read(cx).connect_screen().cloned();
        assert!(screen.is_some(), "the connect screen is mounted");
        assert!(!screen.unwrap().read(cx).is_busy());
    });
    // Closing it drops the form (it starts empty next time).
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_show_connect(false, cx))
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| assert!(root.read(cx).connect_screen().is_none()));
}

#[gpui::test]
fn the_switcher_and_send_prompt_need_a_host(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-k");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).switcher_open));
    add_host(&state, vcx, true);
    vcx.simulate_keystrokes("cmd-k");
    vcx.update(|_, cx| assert!(state.layout.read(cx).switcher_open));
    // ⌘P toggles it too; Escape closes it.
    vcx.simulate_keystrokes("cmd-p");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).switcher_open));
    vcx.simulate_keystrokes("cmd-k escape");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).switcher_open));
}

#[gpui::test]
fn shortcuts_work_after_the_focused_popup_goes_away(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    // As the app opens it: inside gpui-component's Root, whose node (not
    // the Workspace one) gets keys when nothing drawn has the focus.
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| RootView::new(window, cx));
        gpui_component::Root::new(view, window, cx)
    });
    let vcx = &mut VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    add_host(&state, vcx, true);
    // A menu takes the focus, then closes: its handle lives on, but nothing
    // drawn has it any more.
    let menu = vcx.update(|window, cx| {
        let h = cx.focus_handle();
        window.focus(&h, cx);
        h
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-o");
    vcx.update(|_, cx| assert!(state.layout.read(cx).add_project.is_some()));
    drop(menu);
}

#[gpui::test]
fn cmd_comma_toggles_settings_and_escape_leaves_them(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-,");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_some()));
    vcx.simulate_keystrokes("cmd-,");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_none()));
    vcx.simulate_keystrokes("cmd-, escape");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_none()));
    // ⌘O (Add project) closes settings.
    vcx.simulate_keystrokes("cmd-, cmd-o");
    vcx.update(|_, cx| {
        let l = state.layout.read(cx);
        assert!(l.settings.is_none() && l.add_project.is_some());
    });
}

#[gpui::test]
fn option_b_and_e_toggle_the_panels(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    let (sidebar, right) = vcx.update(|_, cx| {
        (
            state.layout.read(cx).sidebar_open,
            state.layout.read(cx).right_panel_open,
        )
    });
    vcx.simulate_keystrokes("alt-b");
    vcx.update(|_, cx| assert_eq!(state.layout.read(cx).sidebar_open, !sidebar));
    vcx.simulate_keystrokes("alt-e");
    vcx.update(|_, cx| assert_eq!(state.layout.read(cx).right_panel_open, !right));
    // Not while a dialog is open.
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_add_project(
                Some(crate::models::layout::AddProjectRequest { host_id: None }),
                cx,
            )
        })
    });
    vcx.simulate_keystrokes("alt-b");
    vcx.update(|_, cx| assert_eq!(state.layout.read(cx).sidebar_open, !sidebar));
}

#[gpui::test]
fn the_confirm_dialog_confirms_on_return_and_cancels_on_escape(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    let ran = Rc::new(Cell::new(0));
    let ask = |focus_cancel: bool| {
        let ran = ran.clone();
        ConfirmRequest {
            title: "Close Claude Code?".into(),
            body: "It is still working.".into(),
            confirm_label: "Close".into(),
            on_confirm: Rc::new(move |_, _| ran.set(ran.get() + 1)),
            focus_cancel,
            safe: false,
        }
    };
    let req = ask(false);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_confirm(Some(req), cx))
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));
    assert_eq!(ran.get(), 1);

    let req = ask(false);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_confirm(Some(req), cx))
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));
    assert_eq!(ran.get(), 1);

    // The safer default: Return cancels.
    let req = ask(true);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_confirm(Some(req), cx))
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));
    assert_eq!(ran.get(), 1);
}

#[gpui::test]
fn paste_as_file_without_a_pane_says_where_it_works(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-shift-v");
    vcx.update(|_, cx| {
        let toasts = state.toaster.toasts.read(cx).toasts().to_vec();
        assert_eq!(toasts.len(), 1);
        assert_eq!(
            toasts[0].title.as_ref(),
            "Paste as File works in a terminal pane"
        );
    });
}

#[gpui::test]
fn the_status_bar_names_the_host(cx: &mut TestAppContext) {
    init(cx);
    let state = app(cx);
    let (_root, vcx) = open_root(cx);
    add_host(&state, vcx, true);
    vcx.update(|_, cx| {
        assert_eq!(
            StatusBar::right_text(state.store.read(cx)),
            "1 host connected"
        );
    });
}

#[gpui::test]
fn the_status_bar_cup_toggles_keep_mac_awake(cx: &mut TestAppContext) {
    init(cx);
    let _state = app(cx);
    let (_root, vcx) = open_root(cx);
    assert!(!crate::awake::is_on(), "off at launch");
    let click = |vcx: &mut VisualTestContext| {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        let at = vcx
            .debug_bounds("keep-awake")
            .expect("the cup is drawn")
            .center();
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    click(vcx);
    assert_eq!(crate::awake::is_on(), cfg!(target_os = "macos"));
    click(vcx);
    assert!(!crate::awake::is_on());
}

// ── Against the in-process daemon ─────────────────────────────────────

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// Polls `f` (running the app between tries) until it holds.
fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut f: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn live_connect_list_worktrees_and_open_a_pane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvsh")
        .tempdir_in("/tmp")
        .unwrap();
    let state_dir = dir.path().join("s");
    let repo = dir.path().join("demo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "demo\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut opts = civetd::daemon::DaemonOptions::new(&state_dir);
    opts.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    opts.port_range = 0..=0;
    opts.shell = Some("/bin/sh".into());
    let daemon = rt.block_on(civetd::daemon::Daemon::start(opts)).unwrap();
    let connector = Arc::new(DirConnector {
        state_dir: state_dir.clone(),
        client_id: ClientId::generate().unwrap(),
        used: Mutex::new(Vec::new()),
    });
    let (client, mut events) =
        Client::new(rt.handle().clone(), connector, ManagerConfig::default());
    let state = cx.update(|cx| {
        let prefs = cx.new(|_| Prefs::in_memory(PrefValues::default()));
        let saved = cx.new(|_| SavedHosts::in_memory(Vec::new()));
        AppState::with_models(client.clone(), &state_dir, prefs, saved, 1400., cx)
    });
    // The client's events, as app.rs's loop delivers them.
    let s = state.clone();
    cx.update(|cx| {
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(e) = events.next().await {
                cx.update(|cx| s.on_ui_event(e, cx));
            }
        })
        .detach()
    });
    let (root, vcx) = open_root(cx);

    // Connect.
    let connect = vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.connect_host(HostTarget::Local, TransportChoice::Auto, cx)
        })
    });
    let done = Rc::new(Cell::new(None));
    let d = done.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| d.set(Some(connect.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the connection", |_| done.get().is_some());
    assert_eq!(done.get(), Some(true));
    vcx.update(|_, cx| assert!(state.store.read(cx).is_connected("local")));

    // Add the repo: its worktrees are listed.
    let path = repo.display().to_string();
    let add = vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.add_repo("local", path, cx))
    });
    let added = Rc::new(Cell::new(None));
    let a = added.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| a.set(Some(add.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the repo", |_| added.get().is_some());
    assert_eq!(added.get(), Some(true));
    wait_for(vcx, "the worktree list", |cx| {
        cx.update(|_, cx| !state.store.read(cx).worktrees_of("local").is_empty())
    });
    let wt = vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let w = s.worktrees_of("local");
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].branch.as_deref(), Some("main"));
        w[0].id.0.clone()
    });

    // Select it and open a terminal: the workspace mounts the pane.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("local", &wt, cx));
    });
    vcx.simulate_keystrokes("cmd-t");
    wait_for(vcx, "a terminal tab", |cx| {
        cx.update(|_, cx| {
            let s = state.store.read(cx);
            s.active_workspace()
                .and_then(|w| w.active())
                .is_some_and(|t| matches!(t, Tab::Panes(_)))
        })
    });
    wait_for(vcx, "the mounted pane", |cx| {
        cx.update(|_, cx| root.read(cx).workspace().read(cx).pane_views().count() == 1)
    });
    let pane = vcx.update(|_, cx| {
        let (h, p) = state.store.read(cx).focused_pane().unwrap();
        assert_eq!(h, "local");
        let ws = root.read(cx).workspace().read(cx);
        assert!(ws.pane_view("local", p).is_some());
        p
    });
    // The pane got its PaneInfo from the store.
    wait_for(vcx, "the pane's info", |cx| {
        cx.update(|_, cx| {
            root.read(cx)
                .workspace()
                .read(cx)
                .pane_view("local", pane)
                .is_some_and(|v| v.read(cx).info().is_some())
        })
    });
    // It is focused and live: the shell's prompt shows, typing reaches the
    // shell and its echo the screen.
    let screen = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let ws = root.read(cx).workspace().read(cx);
            let view = ws
                .pane_view("local", pane)
                .unwrap()
                .read(cx)
                .terminal()
                .clone();
            view.read(cx).screen.snapshot().screen_text().join("\n")
        })
    };
    wait_for(vcx, "the prompt", |cx| !screen(cx).trim().is_empty());
    vcx.update(|window, cx| {
        let ws = root.read(cx).workspace().read(cx);
        let v = ws.pane_view("local", pane).unwrap().read(cx);
        assert!(v.focus_handle(cx).contains_focused(window, cx));
    });
    vcx.simulate_input("echo shell-$((40+2))");
    vcx.simulate_keystrokes("enter");
    wait_for(vcx, "the echo", |cx| {
        screen(cx).lines().any(|l| l.trim() == "shell-42")
    });

    vcx.update(|window, _| window.remove_window());
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
    settle(cx);
}
