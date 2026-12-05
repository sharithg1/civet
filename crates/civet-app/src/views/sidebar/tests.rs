//! Sidebar.tsx's behaviour: rows, collapse, selection, keyboard
//! navigation, context menus and drag-to-reorder (saved in the prefs).

use civet_client::events::{DaemonUpgrade, HostState, HostStateEvent, RepoKind};
use civet_proto::{PaneId, PullRequestInfo, PullRequestState, WorkspaceRoot};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px,
    size,
};

use super::menus::{self, MenuAction, WorktreeMenuCtx, labels};
use super::stubs::WorktreeLifecycle;
use super::*;
use crate::app_state::AppState;
use crate::logic::worktree_view::{ClearedLabel, tests::pane};
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::{ws_key, wt_key};

fn sel(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

fn host_view(id: &str, state: HostState) -> HostView {
    HostView {
        host_id: id.into(),
        label: id.into(),
        state,
        transport: None,
        daemon_version: Some("9.9.9".into()),
        instance_id: None,
        upgrade: None,
        rtt_ms: None,
        message: None,
        bootstrap: None,
        error_code: None,
    }
}

fn host_event_for(id: &str, state: HostState) -> HostStateEvent {
    HostStateEvent {
        host_id: id.into(),
        ..host_event(state)
    }
}

/// Host `h` (connected) with projects `r` (worktrees main, a, b; panes in
/// a) and `s` (main), and host `g` (offline, no projects).
fn seeded(cx: &mut TestAppContext) -> AppState {
    crate::tests::init(cx);
    let state = app(cx);
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.on_host_state(host_event_for("g", HostState::Disconnected), cx);
        s.repos.insert(
            "h".into(),
            vec![repo("r", RepoKind::Git), repo("s", RepoKind::Git)],
        );
        s.repos.insert("g".into(), Vec::new());
        s.worktrees.insert(
            wt_key("h", "r"),
            vec![
                wt("main", "r", true),
                wt("a", "r", false),
                wt("b", "r", false),
            ],
        );
        s.worktrees
            .insert(wt_key("h", "s"), vec![wt("smain", "s", true)]);
        let mut p = pane(1);
        p.info.worktree = Some(civet_proto::WorktreeId("a".into()));
        p.info.agent = Some("claude".into());
        p.info.created_at_ms = 1;
        s.panes.entry("h".into()).or_default().insert(PaneId(1), p);
        cx.notify();
    });
    state
}

fn open(cx: &mut TestAppContext) -> (Entity<Sidebar>, &mut VisualTestContext) {
    let (view, vcx) = cx.add_window_view(|_, cx| Sidebar::new(cx));
    vcx.simulate_resize(size(px(260.), px(900.)));
    draw(vcx);
    (view, vcx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

fn bounds(vcx: &mut VisualTestContext, s: &str) -> Option<Bounds<Pixels>> {
    vcx.debug_bounds(sel(s))
}

fn click(vcx: &mut VisualTestContext, s: &str, mods: Modifiers) {
    let b = bounds(vcx, s).unwrap_or_else(|| panic!("{s} is not drawn"));
    vcx.simulate_click(b.center(), mods);
    draw(vcx);
}

#[gpui::test]
fn lists_hosts_projects_and_worktrees(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (view, vcx) = open(cx);
    for s in [
        "host-head:h",
        "host-head:g",
        "project-head:r",
        "project-head:s",
        "wt:main",
        "wt:a",
        "wt:b",
        "wt:smain",
        "nav-new-worktree",
        "nav-search",
        "nav-add-project",
        "nav-new-workspace",
        "nav-send-prompt",
    ] {
        assert!(bounds(vcx, s).is_some(), "{s} drawn");
    }
    // Rows go down in sidebar order.
    let y = |vcx: &mut VisualTestContext, s: &str| bounds(vcx, s).unwrap().top();
    assert!(y(vcx, "wt:main") < y(vcx, "wt:a"));
    assert!(y(vcx, "wt:b") < y(vcx, "project-head:s"));
    assert!(y(vcx, "project-head:s") < y(vcx, "host-head:g"));
    // Row height and section sizes as Sidebar.tsx.
    assert_eq!(bounds(vcx, "wt:a").unwrap().size.height, px(30.));
    assert_eq!(bounds(vcx, "project-head:r").unwrap().size.height, px(30.));
    assert_eq!(bounds(vcx, "host-head:h").unwrap().size.height, px(28.));
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.host_ids(cx), ["h", "g"]);
        assert_eq!(v.repo_ids("h", cx), ["r", "s"]);
        assert!(state.store.read(cx).active.is_none());
    });
}

#[gpui::test]
fn a_click_selects_a_worktree_and_its_tabs_show(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    let before = bounds(vcx, "wt:a").unwrap().size.height;
    click(vcx, "wt:a", Modifiers::none());
    vcx.update(|_, cx| {
        let a = state.store.read(cx).active.clone().unwrap();
        assert_eq!((a.host_id.as_str(), a.worktree.as_str()), ("h", "a"));
    });
    // Selected: its session lists under it (one 24 px tab row).
    let after = bounds(vcx, "wt:a").unwrap().size.height;
    assert!(after > before, "{after:?} > {before:?}");
    // The folder / workspace rows select their root too.
    click(vcx, "wt:b", Modifiers::none());
    vcx.update(|_, cx| assert_eq!(state.store.read(cx).active.as_ref().unwrap().worktree, "b"));
}

#[gpui::test]
fn cmd_click_picks_worktrees_for_send_prompt(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    let picked = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| state.prompts.read(cx).selected().to_vec())
    };
    click(vcx, "wt:a", Modifiers::command());
    click(vcx, "wt:b", Modifiers::command());
    assert_eq!(picked(vcx), [ws_key("h", "a"), ws_key("h", "b")]);
    // ⌘-click again unpicks; picking does not select.
    click(vcx, "wt:a", Modifiers::command());
    assert_eq!(picked(vcx), [ws_key("h", "b")]);
    vcx.update(|_, cx| assert!(state.store.read(cx).active.is_none()));
    // A plain click drops the picks and selects.
    click(vcx, "wt:a", Modifiers::none());
    assert!(picked(vcx).is_empty());
    vcx.update(|_, cx| assert_eq!(state.store.read(cx).active.as_ref().unwrap().worktree, "a"));
}

#[gpui::test]
fn headers_collapse_and_expand(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    click(vcx, "project-head:r", Modifiers::none());
    vcx.update(|_, cx| {
        let prefs = state.prefs.read(cx).get();
        assert!(prefs.collapsed_repos.contains_key(&wt_key("h", "r")));
    });
    assert!(
        bounds(vcx, "wt:a").is_none(),
        "collapsed project hides its rows"
    );
    click(vcx, "project-head:r", Modifiers::none());
    assert!(bounds(vcx, "wt:a").is_some());

    click(vcx, "host-head:h", Modifiers::none());
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().collapsed_hosts.contains_key("h")));
    assert!(bounds(vcx, "project-head:r").is_none());
    click(vcx, "host-head:h", Modifiers::none());
    assert!(bounds(vcx, "project-head:r").is_some());
}

#[gpui::test]
fn nav_items_open_their_dialogs(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    click(vcx, "nav-search", Modifiers::none());
    vcx.update(|_, cx| assert!(state.layout.read(cx).switcher_open));
    click(vcx, "nav-add-project", Modifiers::none());
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).add_project,
            Some(AddProjectRequest { host_id: None })
        )
    });
    click(vcx, "nav-new-workspace", Modifiers::none());
    vcx.update(|_, cx| assert!(state.floating.read(cx).request.is_some()));
    // New worktree: the selected worktree's project, else the first
    // connected host.
    click(vcx, "nav-new-worktree", Modifiers::none());
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).new_worktree,
            Some(NewWorktreeRequest {
                host_id: "h".into(),
                repo: None
            })
        )
    });
    click(vcx, "wt:a", Modifiers::none());
    click(vcx, "nav-new-worktree", Modifiers::none());
    vcx.update(|_, cx| {
        assert_eq!(
            state
                .layout
                .read(cx)
                .new_worktree
                .as_ref()
                .unwrap()
                .repo
                .as_deref(),
            Some("r")
        )
    });
}

#[gpui::test]
fn the_project_plus_opens_new_worktree_for_it(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    // Hover the header so the + shows, then click it.
    let head = bounds(vcx, "project-head:s").unwrap();
    vcx.simulate_mouse_move(head.center(), None, Modifiers::none());
    draw(vcx);
    click(vcx, "project-new:s", Modifiers::none());
    vcx.update(|_, cx| {
        let l = state.layout.read(cx);
        assert_eq!(
            l.new_worktree,
            Some(NewWorktreeRequest {
                host_id: "h".into(),
                repo: Some("s".into())
            })
        );
        // Not a collapse of the header behind it.
        assert!(
            !state
                .prefs
                .read(cx)
                .get()
                .collapsed_repos
                .contains_key(&wt_key("h", "s"))
        );
    });
}

#[gpui::test]
fn option_arrows_walk_the_sidebar_rows(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (_root, vcx) = cx.add_window_view(crate::views::RootView::new);
    vcx.simulate_resize(size(px(1200.), px(800.)));
    draw(vcx);
    vcx.simulate_keystrokes("alt-down");
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).active.as_ref().unwrap().worktree,
            "main"
        )
    });
    vcx.simulate_keystrokes("alt-down alt-down alt-down");
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).active.as_ref().unwrap().worktree,
            "smain"
        )
    });
    vcx.simulate_keystrokes("alt-up");
    vcx.update(|_, cx| assert_eq!(state.store.read(cx).active.as_ref().unwrap().worktree, "b"));
    // A collapsed project is skipped.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.toggle_repo_collapsed("h", "r", cx))
    });
    vcx.simulate_keystrokes("alt-down");
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).active.as_ref().unwrap().worktree,
            "smain"
        )
    });
}

#[gpui::test]
fn right_click_opens_the_worktree_menu(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    let b = bounds(vcx, "wt:a").unwrap();
    vcx.simulate_mouse_down(b.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(b.center(), MouseButton::Right, Modifiers::none());
    draw(vcx);
    for item in ["Send prompt…", "Clear label", "Archive", "Remove worktree…"] {
        assert!(
            bounds(vcx, &format!("menu:{item}")).is_some(),
            "{item} in the menu"
        );
    }
    // Archive: the row moves into the project's Archived group.
    click(vcx, "menu:Archive", Modifiers::none());
    vcx.update(|_, cx| {
        assert!(
            state
                .prefs
                .read(cx)
                .get()
                .archived_worktrees
                .contains_key(&ws_key("h", "a"))
        );
    });
    assert!(bounds(vcx, "wt:a").is_none());
    assert!(bounds(vcx, "archived:r").is_some());
    click(vcx, "archived:r", Modifiers::none());
    assert!(bounds(vcx, "wt:a").is_some(), "the Archived group opens");
}

#[gpui::test]
fn rows_keep_the_ts_insets_at_the_apps_rem(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (_view, vcx) = open(cx);
    // The app's rem is kit's 13 px (gpui-component's `Root`), not 16: a
    // rem-based `mx_2()` would be 6.5 px.
    vcx.update(|window, _| window.set_rem_size(kit::theme::text::SM));
    draw(vcx);
    let row = bounds(vcx, "wt:a").unwrap();
    assert_eq!(row.left(), px(8.), "mx-2");
    assert_eq!(row.size.width, px(260. - 16.));
    // pt-3 above the first host section.
    let nav = bounds(vcx, "nav-send-prompt").unwrap();
    let host = bounds(vcx, "host-head:h").unwrap();
    assert_eq!(host.top() - nav.bottom(), px(12.));
    // Menu rows 26 px apart, as the shadcn items.
    let b = bounds(vcx, "wt:a").unwrap();
    vcx.simulate_mouse_down(b.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(b.center(), MouseButton::Right, Modifiers::none());
    draw(vcx);
    let clear = bounds(vcx, "menu:Clear label").unwrap();
    let archive = bounds(vcx, "menu:Archive").unwrap();
    assert_eq!(archive.top() - clear.top(), px(26.));
}

#[gpui::test]
fn an_open_row_menu_turns_the_rows_tooltip_off(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (view, vcx) = open(cx);
    let key = format!("wt:{}", ws_key("h", "a"));
    let b = bounds(vcx, "wt:a").unwrap();
    vcx.simulate_mouse_down(b.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(b.center(), MouseButton::Right, Modifiers::none());
    draw(vcx);
    vcx.update(|_, cx| assert!(view.read(cx).row_menu_is_open(&key)));
    // Dismissed: the tooltip is back.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(bounds(vcx, "menu:Archive").is_none(), "the menu closed");
    vcx.update(|_, cx| assert!(!view.read(cx).row_menu_is_open(&key)));
}

#[gpui::test]
fn right_click_on_a_project_offers_stop_tracking(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (_view, vcx) = open(cx);
    let b = bounds(vcx, "project-head:r").unwrap();
    vcx.simulate_mouse_down(b.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(b.center(), MouseButton::Right, Modifiers::none());
    draw(vcx);
    assert!(bounds(vcx, "menu:Stop tracking project…").is_some());
}

/// Drags `from`'s center to `to` and drops it there.
fn drag(vcx: &mut VisualTestContext, from: gpui::Point<Pixels>, to: gpui::Point<Pixels>) {
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    let steps = 6;
    for i in 1..=steps {
        let f = i as f32 / steps as f32;
        let p = point(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        vcx.simulate_mouse_move(p, MouseButton::Left, Modifiers::none());
        draw(vcx);
    }
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    draw(vcx);
}

#[gpui::test]
fn dragging_a_project_reorders_and_saves_it(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (view, vcx) = open(cx);
    let s = bounds(vcx, "project-head:s").unwrap();
    let r = bounds(vcx, "project-head:r").unwrap();
    // Drop `s` on the top half of `r`'s group: before it.
    drag(vcx, s.center(), point(r.center().x, r.top() + px(4.)));
    vcx.update(|_, cx| {
        let prefs = state.prefs.read(cx).get();
        assert_eq!(prefs.repo_order.get("h").unwrap(), &["s", "r"]);
        assert_eq!(view.read(cx).repo_ids("h", cx), ["s", "r"]);
        // A drag is not a click: nothing collapsed.
        assert!(prefs.collapsed_repos.is_empty());
    });
    let y = |vcx: &mut VisualTestContext, s: &str| bounds(vcx, s).unwrap().top();
    assert!(y(vcx, "project-head:s") < y(vcx, "project-head:r"));
}

#[gpui::test]
fn dragging_a_host_reorders_and_saves_it(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (view, vcx) = open(cx);
    let g = bounds(vcx, "host-head:g").unwrap();
    let h = bounds(vcx, "host-head:h").unwrap();
    drag(vcx, g.center(), point(h.center().x, h.top() + px(2.)));
    vcx.update(|_, cx| {
        assert_eq!(state.prefs.read(cx).get().host_order, ["g", "h"]);
        assert_eq!(view.read(cx).host_ids(cx), ["g", "h"]);
    });
}

#[gpui::test]
fn a_drop_without_a_target_index_changes_nothing(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (view, vcx) = open(cx);
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_drag_for_test(None, None);
            v.drop_repo(
                &RepoDrag {
                    host_id: "h".into(),
                    repo: "s".into(),
                },
                cx,
            );
        })
    });
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().repo_order.is_empty()));
    // With a held index it moves.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_drag_for_test(
                None,
                Some((
                    "h".into(),
                    DragAt {
                        id: "s".into(),
                        to: 0,
                    },
                )),
            );
            v.drop_repo(
                &RepoDrag {
                    host_id: "h".into(),
                    repo: "s".into(),
                },
                cx,
            );
        })
    });
    vcx.update(|_, cx| assert_eq!(state.prefs.read(cx).get().repo_order["h"], ["s", "r"]));
}

#[gpui::test]
fn removing_rows_and_folder_and_workspace_rows(cx: &mut TestAppContext) {
    let state = seeded(cx);
    state.store.update(cx, |s, cx| {
        s.removing.insert(ws_key("h", "b"));
        let mut f = repo("notes", RepoKind::Folder);
        f.repo.name = "notes".into();
        let mut w = repo("wsp", RepoKind::Workspace);
        w.roots = Some(vec![
            WorkspaceRoot {
                path: "/x".into(),
                name: "x".into(),
                is_dir: true,
                missing: false,
            },
            WorkspaceRoot {
                path: "/y".into(),
                name: "y".into(),
                is_dir: true,
                missing: true,
            },
        ]);
        s.repos.get_mut("h").unwrap().extend([f, w]);
        s.worktrees
            .insert(wt_key("h", "notes"), vec![wt("notes-root", "notes", true)]);
        s.worktrees
            .insert(wt_key("h", "wsp"), vec![wt("wsp-root", "wsp", true)]);
        cx.notify();
    });
    let (_view, vcx) = open(cx);
    // A removing row ignores clicks.
    click(vcx, "wt:b", Modifiers::none());
    vcx.update(|_, cx| assert!(state.store.read(cx).active.is_none()));
    // Workspaces come first in their host's section.
    let ws = bounds(vcx, "ws:h:wsp").unwrap();
    assert!(ws.top() < bounds(vcx, "project-head:r").unwrap().top());
    click(vcx, "ws:h:wsp", Modifiers::none());
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).active.as_ref().unwrap().worktree,
            "wsp-root"
        )
    });
    click(vcx, "folder:h:notes", Modifiers::none());
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).active.as_ref().unwrap().worktree,
            "notes-root"
        )
    });
}

#[gpui::test]
fn an_empty_host_offers_add_a_project(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_view, vcx) = open(cx);
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event_for("g", HostState::Connected), cx)
        })
    });
    draw(vcx);
    // `g` has no projects: one "Add a project…" row.
    let row = bounds(vcx, "host-add-row:g").expect("an Add a project row");
    vcx.simulate_click(row.center(), Modifiers::none());
    draw(vcx);
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).add_project,
            Some(AddProjectRequest {
                host_id: Some("g".into())
            })
        )
    });
}

// ── Menus as data ───────────────────────────────────────────────────────

#[test]
fn host_menu_items_follow_its_state() {
    let h = host_view("h", HostState::Connected);
    assert_eq!(
        labels(&menus::host_menu(&h)),
        [
            "Add project…",
            "New workspace…",
            "Connect another host…",
            "Restart daemon…",
            "Disconnect"
        ]
    );
    let mut off = host_view("h", HostState::Failed);
    assert_eq!(
        labels(&menus::host_menu(&off)),
        [
            "Add project…",
            "Connect another host…",
            "Reconnect",
            "Disconnect"
        ]
    );
    off.upgrade = Some(DaemonUpgrade {
        running_version: "0.5.0".into(),
        available_version: "0.6.0".into(),
        live_panes: 0,
    });
    assert!(labels(&menus::host_menu(&off)).contains(&"Restart daemon (v0.6.0)…".to_owned()));
    // An old daemon has no workspaces.
    let mut old = host_view("h", HostState::Connected);
    old.daemon_version = Some("0.1.0".into());
    assert!(!labels(&menus::host_menu(&old)).contains(&"New workspace…".to_owned()));
}

#[test]
fn project_and_workspace_menus() {
    assert_eq!(
        labels(&menus::project_menu("h", "r", true)),
        ["Stop tracking project…"]
    );
    assert_eq!(
        labels(&menus::project_menu("h", "r", false)),
        ["(Stop tracking project…)"]
    );
    assert_eq!(
        labels(&menus::workspace_menu("h", "w", true)),
        ["Edit roots…", "---", "Remove workspace…"]
    );
}

#[test]
fn worktree_menu_items() {
    let a = wt("a", "r", false);
    let base = WorktreeMenuCtx {
        default_branch: Some("main".into()),
        ..Default::default()
    };
    assert_eq!(
        labels(&menus::worktree_menu("h", &a, &base)),
        [
            "Send prompt…",
            "---",
            "(Clear label)",
            "Archive",
            "---",
            "Remove worktree…"
        ]
    );
    // The main worktree can't be archived or removed.
    let main = wt("main", "r", true);
    let l = labels(&menus::worktree_menu("h", &main, &base));
    assert!(l.contains(&"(Archive)".to_owned()) && l.contains(&"(Remove worktree…)".to_owned()));
    // A PR, a label to clear, archived, lifecycle with commits behind.
    let pr = PullRequestInfo {
        number: 7,
        title: "t".into(),
        url: "https://x/7".into(),
        state: PullRequestState::Open,
        branch: "a".into(),
    };
    let full = WorktreeMenuCtx {
        pr: Some(pr),
        archived: true,
        label: Some(ClearedLabel {
            branch: Some("a".into()),
            task: None,
        }),
        life: Some(WorktreeLifecycle {
            base: Some("main".into()),
            ahead: 1,
            behind: 2,
        }),
        lifecycle_supported: true,
        busy: false,
        default_branch: Some("main".into()),
    };
    assert_eq!(
        labels(&menus::worktree_menu("h", &a, &full)),
        [
            "Send prompt…",
            "Open PR #7 on GitHub",
            "---",
            "Clear label",
            "Unarchive",
            "---",
            "Rebase onto main",
            "Merge main",
            "Clean up worktrees…",
            "---",
            "Remove worktree…"
        ]
    );
    // Even with main: one disabled line.
    let even = WorktreeMenuCtx {
        life: Some(WorktreeLifecycle {
            base: Some("main".into()),
            ahead: 1,
            behind: 0,
        }),
        ..full.clone()
    };
    assert!(
        labels(&menus::worktree_menu("h", &a, &even))
            .contains(&"(Up to date with main)".to_owned())
    );
    // A git action running there: no updates.
    let busy = WorktreeMenuCtx { busy: true, ..full };
    let l = labels(&menus::worktree_menu("h", &a, &busy));
    assert!(l.contains(&"(Rebase onto main)".to_owned()));
}

#[gpui::test]
fn menu_actions_change_the_models(cx: &mut TestAppContext) {
    let state = seeded(cx);
    cx.update(|cx| {
        menus::run(
            &MenuAction::SetArchived {
                host_id: "h".into(),
                worktree: "a".into(),
                archived: true,
            },
            cx,
        );
        menus::run(
            &MenuAction::ClearLabel {
                host_id: "h".into(),
                worktree: "b".into(),
                label: ClearedLabel {
                    branch: Some("b".into()),
                    task: None,
                },
            },
            cx,
        );
        menus::run(
            &MenuAction::RemoveWorktree {
                host_id: "h".into(),
                worktree: "b".into(),
            },
            cx,
        );
        menus::run(&MenuAction::AddProject("h".into()), cx);
        menus::run(
            &MenuAction::EditRoots {
                host_id: "h".into(),
                repo: "w".into(),
            },
            cx,
        );
        menus::run(&MenuAction::ConnectHost, cx);
    });
    cx.update(|cx| {
        let prefs = state.prefs.read(cx).get();
        assert!(prefs.archived_worktrees.contains_key(&ws_key("h", "a")));
        assert_eq!(
            prefs.cleared_labels[&ws_key("h", "b")].branch.as_deref(),
            Some("b")
        );
        let l = state.layout.read(cx);
        assert_eq!(l.remove_worktree.as_ref().unwrap().worktree, "b");
        assert_eq!(
            l.add_project.as_ref().unwrap().host_id.as_deref(),
            Some("h")
        );
        assert!(l.show_connect);
        let f = state.floating.read(cx).request.clone().unwrap();
        assert_eq!(f.repo.as_deref(), Some("w"));
    });
}

#[test]
fn insertion_index_takes_halves_and_the_ends() {
    let b = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(40.)));
    assert_eq!(insertion_index(px(105.), b, 1, 3), Some(1));
    assert_eq!(insertion_index(px(135.), b, 1, 3), Some(2));
    assert_eq!(insertion_index(px(50.), b, 1, 3), None);
    assert_eq!(insertion_index(px(50.), b, 0, 3), Some(0));
    assert_eq!(insertion_index(px(500.), b, 2, 3), Some(3));
    assert_eq!(insertion_index(px(500.), b, 1, 3), None);
}

#[gpui::test]
fn new_worktree_targets_the_selection_else_a_connected_host(cx: &mut TestAppContext) {
    let state = seeded(cx);
    cx.update(|cx| {
        let s = state.store.read(cx);
        assert_eq!(
            new_worktree_target(s),
            Some(NewWorktreeRequest {
                host_id: "h".into(),
                repo: None
            })
        );
    });
    state
        .store
        .update(cx, |s, cx| s.select_worktree("h", "a", cx));
    cx.update(|cx| {
        assert_eq!(
            new_worktree_target(state.store.read(cx))
                .unwrap()
                .repo
                .as_deref(),
            Some("r")
        );
    });
    // Nothing connected: nowhere.
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Disconnected), cx)
    });
    cx.update(|cx| assert_eq!(new_worktree_target(state.store.read(cx)), None));
}

#[test]
fn disabled_menu_rows_are_drawn_at_half_opacity() {
    let a = wt("a", "r", false);
    let m = menus::worktree_menu("h", &a, &WorktreeMenuCtx::default());
    let item = |label: &str| {
        m.iter()
            .find_map(|e| match e {
                menus::MenuEntry::Item(i) if i.label == label => Some(i.clone()),
                _ => None,
            })
            .unwrap()
    };
    // Nothing to clear: shadcn's `data-[disabled]:opacity-50`.
    assert_eq!(menus::disabled_opacity(item("Clear label").disabled), 0.5);
    assert_eq!(menus::disabled_opacity(item("Archive").disabled), 1.);
}

#[gpui::test]
fn a_rows_tooltip_waits_for_the_pointer_to_rest(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (_view, vcx) = open(cx);
    let wait = |vcx: &mut VisualTestContext, ms: u64| {
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        draw(vcx);
    };
    let row = bounds(vcx, "wt:main").unwrap();
    // Moving down the row: past GPUI's 500 ms, still no bubble.
    for i in 0..10 {
        let at = point(row.left() + px(20. + i as f32 * 8.), row.center().y);
        vcx.simulate_mouse_move(at, None, Modifiers::none());
        wait(vcx, 200);
        assert!(bounds(vcx, "tooltip").is_none(), "no tooltip while moving");
    }
    // Resting: it shows.
    wait(vcx, 800);
    assert!(bounds(vcx, "tooltip").is_some(), "the tooltip once at rest");
    // Off the row: gone, and the next row's waits again.
    let other = bounds(vcx, "wt:smain").unwrap();
    vcx.simulate_mouse_move(other.center(), None, Modifiers::none());
    wait(vcx, 600);
    assert!(bounds(vcx, "tooltip").is_none());
    wait(vcx, 800);
    assert!(bounds(vcx, "tooltip").is_some());
}
