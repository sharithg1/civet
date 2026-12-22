//! Running servers in the window: the title bar's pill and panel, ⌥R, the
//! live thread in the sidebar, the settings, the composer's option and its
//! warning, and none of it with the threads view off.

use std::rc::Rc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use super::RootView;
use super::new_thread::Destination;
use super::servers_editor::Field;
use crate::app_state::AppState;
use crate::logic::servers::{LiveServers, Machine, RunsIn, ServerConfig, ServerKind};
use crate::models::layout::NewWorktreeRequest;
use crate::models::servers::RunMode;
use crate::models::servers::tests::{FakeOps, on, run, seeded};
use crate::models::store::{Tab, wt_key};

fn sel(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

fn open(cx: &mut TestAppContext) -> (Entity<RootView>, &mut VisualTestContext) {
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.simulate_resize(size(px(1400.), px(900.)));
    draw(vcx);
    (root, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

fn drawn(vcx: &mut VisualTestContext, s: &str) -> bool {
    vcx.debug_bounds(sel(s)).is_some()
}

fn click(vcx: &mut VisualTestContext, s: &str) {
    let b = vcx
        .debug_bounds(sel(s))
        .unwrap_or_else(|| panic!("{s} is not drawn"));
    vcx.simulate_click(b.center(), Modifiers::none());
    wait(vcx);
}

fn wait(vcx: &mut VisualTestContext) {
    for _ in 0..4 {
        draw(vcx);
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(400));
    }
    draw(vcx);
}

fn start(cx: &mut TestAppContext) -> (AppState, Rc<FakeOps>) {
    crate::tests::init(cx);
    cx.executor().allow_parking();
    seeded(cx)
}

fn live(state: &AppState, vcx: &mut VisualTestContext) -> Option<LiveServers> {
    vcx.update(|_, cx| state.servers.read(cx).live(cx).cloned())
}

#[gpui::test]
fn the_pill_opens_a_panel_that_runs_and_stops(cx: &mut TestAppContext) {
    let (state, ops) = start(cx);
    let (_, vcx) = open(cx);
    assert!(drawn(vcx, "servers-pill:Run"));
    assert!(!drawn(vcx, "sidebar-live") && !drawn(vcx, "live-mark"));
    click(vcx, "servers-pill");
    assert!(drawn(vcx, "servers-row:Backend:Off"));
    click(vcx, "servers-run");
    assert!(drawn(vcx, "servers-pill:Live"));
    assert!(drawn(vcx, "sidebar-live") && drawn(vcx, "live-mark"));
    assert!(drawn(vcx, "servers-row:Sync:Up to date"));
    ops.take();
    click(vcx, "servers-open");
    assert_eq!(ops.take(), ["open http://localhost:5173"]);

    // A server's row: its log, the panel out of the way.
    click(vcx, "servers-row:Backend:Ready");
    assert!(!drawn(vcx, "servers-panel"));
    assert!(drawn(vcx, "server-log:Backend"));
    // ⌘W closes the tab, not the server.
    vcx.simulate_keystrokes("cmd-w");
    wait(vcx);
    assert!(!drawn(vcx, "server-log:Backend"));
    assert!(ops.take().is_empty());

    click(vcx, "servers-pill");
    click(vcx, "servers-stop");
    assert!(drawn(vcx, "servers-pill:Run"));
    assert_eq!(live(&state, vcx), None);
}

#[gpui::test]
fn alt_r_runs_and_escape_closes_the_panel(cx: &mut TestAppContext) {
    let (state, _ops) = start(cx);
    let (_, vcx) = open(cx);
    vcx.simulate_keystrokes("alt-r");
    wait(vcx);
    assert!(drawn(vcx, "servers-panel") && drawn(vcx, "servers-pill:Live"));
    vcx.simulate_keystrokes("escape");
    wait(vcx);
    assert!(!drawn(vcx, "servers-panel"));

    // The other thread: where the UI is, and the way back from the sidebar.
    state
        .store
        .clone()
        .update(vcx, |s, cx| s.select_worktree("h", "b", cx));
    wait(vcx);
    assert!(drawn(vcx, "servers-pill:Run here"));
    click(vcx, "sidebar-live");
    vcx.update(|_, cx| {
        let active = state.store.read(cx).active.clone();
        assert_eq!(active, Some(on("a")));
    });
}

#[gpui::test]
fn with_the_threads_view_off_nothing_shows(cx: &mut TestAppContext) {
    let (state, ops) = start(cx);
    state
        .prefs
        .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = false));
    let (_, vcx) = open(cx);
    assert!(!drawn(vcx, "servers-pill"));
    vcx.simulate_keystrokes("alt-r");
    wait(vcx);
    assert!(ops.take().is_empty());
    assert_eq!(live(&state, vcx), None);
}

#[gpui::test]
fn a_project_without_servers_leads_to_its_settings(cx: &mut TestAppContext) {
    let (state, _ops) = start(cx);
    state
        .prefs
        .update(cx, |p, cx| p.update(cx, |v| v.servers.clear()));
    let (root, vcx) = open(cx);
    click(vcx, "servers-pill");
    assert!(!drawn(vcx, "servers-row:Backend:Off"));
    click(vcx, "servers-setup");
    assert!(drawn(vcx, "servers-editor"));
    let editor = vcx.update(|_, cx| {
        let s = root.read(cx).settings().read(cx);
        s.servers_editor().cloned().expect("the editor")
    });
    vcx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            for (f, v) in [
                (Field::Command(ServerKind::Backend), "make api"),
                (Field::Port(ServerKind::Backend), "9000"),
                (Field::Port(ServerKind::Ui), "none"),
            ] {
                e.input(f)
                    .clone()
                    .update(cx, |i, cx| i.set_value(v, window, cx));
                e.set_field(f, v, cx);
            }
            e.set_machine(ServerKind::Backend, Machine::ThisMac, cx);
        })
    });
    click(vcx, "servers-sync");
    vcx.update(|_, cx| {
        let c = state.servers.read(cx).config("h", "r", cx);
        assert_eq!(c.backend.command, "make api");
        assert_eq!((c.backend.port, c.ui.port), (Some(9000), None));
        // The thread's worktree isn't on This Mac.
        assert_eq!(c.backend.runs_in, RunsIn::Original);
        assert!(!c.sync);
    });
}

#[gpui::test]
fn the_composer_offers_to_run_and_warns_of_a_synced_checkout(cx: &mut TestAppContext) {
    let (state, ops) = start(cx);
    run(&state, "a", RunMode::Start, cx);
    ops.take();
    // The same servers for the project on This Mac.
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            let c = ServerConfig {
                run_when_ready: true,
                ..v.servers[&wt_key("h", "r")].clone()
            };
            v.servers.insert(wt_key("local", "m"), c);
        })
    });
    let (root, vcx) = open(cx);
    state.layout.clone().update(vcx, |l, cx| {
        l.set_new_thread(
            Some(NewWorktreeRequest {
                host_id: "local".into(),
                repo: Some("m".into()),
            }),
            cx,
        )
    });
    wait(vcx);
    let c = vcx.update(|_, cx| root.read(cx).composer().cloned().expect("the composer"));
    vcx.update(|_, cx| c.update(cx, |c, cx| c.toggle_options(cx)));
    draw(vcx);
    assert!(drawn(vcx, "nt-servers"));
    assert!(!drawn(vcx, "nt-synced"));

    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_destination(Destination::Main, cx)));
    draw(vcx);
    assert!(drawn(vcx, "nt-synced") && !drawn(vcx, "nt-shared"));
    vcx.update(|_, cx| {
        let c = c.read(cx);
        assert_eq!(c.synced_checkout(cx).as_deref(), Some("Task a"));
        assert!(c.blocker(cx).is_some());
    });
    click(vcx, "nt-start"); // "New worktree instead"
    vcx.update(|_, cx| assert_eq!(c.read(cx).destination(), Destination::NewWorktree));
    assert!(drawn(vcx, "nt-start"));
}

#[gpui::test]
fn server_tabs_are_not_the_worktrees_panes(cx: &mut TestAppContext) {
    let (state, _ops) = start(cx);
    run(&state, "a", RunMode::Start, cx);
    cx.read(|cx| {
        let s = state.store.read(cx);
        let ws = s.active_workspace().expect("a workspace");
        assert_eq!(ws.tabs.len(), 3);
        assert!(ws.tabs[1..].iter().all(|t| t.panes().is_empty()));
        assert!(matches!(ws.active(), Some(Tab::Panes(_))));
    });
}

#[gpui::test]
fn a_server_on_another_port_offers_to_use_it(cx: &mut TestAppContext) {
    let (state, ops) = start(cx);
    *ops.opens.borrow_mut() = vec![3000];
    let (_, vcx) = open(cx);
    click(vcx, "servers-pill:Run");
    click(vcx, "servers-run");
    wait(vcx);
    wait(vcx);
    assert!(drawn(vcx, "servers-stop"));
    click(vcx, "servers-use-port:3000");
    wait(vcx);
    assert!(!drawn(vcx, "servers-use-port:3000"));
    assert!(live(&state, vcx).is_some_and(|l| l.complete && l.open_port == Some(3000)));
}
