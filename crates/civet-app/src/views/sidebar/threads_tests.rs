//! The experimental threads view: the pref swaps it in and out live, the
//! cards' groups and order, Settled, the project filter, and a click
//! focusing the thread's pane.

use civet_client::events::{HostState, RepoKind};
use civet_proto::{AgentStatus, PaneId, WorktreeId};
use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size};

use super::threads::NewThread;
use super::*;
use crate::app_state::AppState;
use crate::logic::project_picker::ChoiceKind;
use crate::logic::worktree_view::{now_ms, tests::pane};
use crate::models::layout::NewWorktreeRequest;
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::{ws_key, wt_key};

const HOUR: u64 = 60 * 60 * 1000;

fn sel(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

/// An agent pane `id` in worktree `wt`, started `ago` ms ago.
fn agent(id: u64, wt: &str, status: AgentStatus, ago: u64) -> crate::logic::worktree_view::Pane {
    let mut p = pane(id);
    p.info.worktree = Some(WorktreeId(wt.into()));
    p.info.agent = Some("claude".into());
    p.info.title = format!("Task {id}");
    p.info.status = status;
    p.info.created_at_ms = now_ms() - ago;
    p
}

/// Host `h` with projects `r` (main, a, b) and `s` (smain). Threads:
/// 1 working in a, 2 waiting in b, 3 idle an hour ago in smain, 4 idle
/// three days ago in main (settled); 5 is a plain shell in a (no thread).
fn seeded(cx: &mut TestAppContext, threads_on: bool) -> AppState {
    crate::tests::init(cx);
    let state = app(cx);
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.repos.insert(
            "h".into(),
            vec![repo("r", RepoKind::Git), repo("s", RepoKind::Git)],
        );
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
        let panes = s.panes.entry("h".into()).or_default();
        for p in [
            agent(1, "a", AgentStatus::Running, 5 * HOUR),
            agent(2, "b", AgentStatus::NeedsInput, 9 * HOUR),
            agent(3, "smain", AgentStatus::Idle, HOUR),
            agent(4, "main", AgentStatus::Idle, 72 * HOUR),
        ] {
            panes.insert(p.id, p);
        }
        let mut shell = pane(5);
        shell.info.worktree = Some(WorktreeId("a".into()));
        panes.insert(PaneId(5), shell);
        cx.notify();
    });
    state
        .prefs
        .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = threads_on));
    state
}

fn open(cx: &mut TestAppContext) -> (Entity<Sidebar>, &mut VisualTestContext) {
    let (view, vcx) = cx.add_window_view(|_, cx| Sidebar::new(cx));
    vcx.simulate_resize(size(px(280.), px(900.)));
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

fn drawn(vcx: &mut VisualTestContext, s: &str) -> bool {
    vcx.debug_bounds(sel(s)).is_some()
}

fn top(vcx: &mut VisualTestContext, s: &str) -> gpui::Pixels {
    vcx.debug_bounds(sel(s))
        .unwrap_or_else(|| panic!("{s} is not drawn"))
        .top()
}

fn click(vcx: &mut VisualTestContext, s: &str) {
    let b = vcx
        .debug_bounds(sel(s))
        .unwrap_or_else(|| panic!("{s} is not drawn"));
    vcx.simulate_click(b.center(), Modifiers::none());
    draw(vcx);
}

#[gpui::test]
fn the_pref_swaps_the_tree_for_the_threads_live(cx: &mut TestAppContext) {
    let state = seeded(cx, false);
    let (_view, vcx) = open(cx);
    // Off (the default): the hosts' tree, as before.
    assert!(drawn(vcx, "host-head:h"));
    assert!(drawn(vcx, "wt:a"));
    assert!(!drawn(vcx, "threads-filter-row"));
    assert!(!drawn(vcx, "thread:h:1"));
    // On: the threads view, without a restart.
    vcx.update(|_, cx| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = true))
    });
    draw(vcx);
    assert!(drawn(vcx, "threads-filter-row"));
    assert!(drawn(vcx, "threads-new"));
    assert!(drawn(vcx, "nav-search"));
    assert!(drawn(vcx, "thread:h:1"));
    assert!(!drawn(vcx, "host-head:h"));
    assert!(!drawn(vcx, "wt:a"));
    // Off again: the tree is back.
    vcx.update(|_, cx| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = false))
    });
    draw(vcx);
    assert!(drawn(vcx, "host-head:h"));
    assert!(drawn(vcx, "wt:a"));
    assert!(!drawn(vcx, "thread:h:1"));
}

#[gpui::test]
fn threads_sort_by_attention_with_quiet_ones_settled(cx: &mut TestAppContext) {
    let _state = seeded(cx, true);
    let (view, vcx) = open(cx);
    // Waiting, then working, then the recent idle one; the shell is no
    // thread and the old idle one is settled (collapsed).
    let order = ["thread:h:2", "thread:h:1", "thread:h:3", "threads-settled"];
    for w in order.windows(2) {
        assert!(top(vcx, w[0]) < top(vcx, w[1]), "{} above {}", w[0], w[1]);
    }
    assert!(!drawn(vcx, "thread:h:5"), "a plain shell is no thread");
    assert!(!drawn(vcx, "thread:h:4"), "Settled starts collapsed");
    assert!(drawn(vcx, "thread:h:2:status:NeedsInput"));
    assert!(drawn(vcx, "thread:h:1:status:Working"));
    assert!(drawn(vcx, "thread:h:3:status:Idle"));
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        assert_eq!(g.settled.len(), 1);
        assert_eq!(g.settled[0].title, "Task 4");
        assert_eq!(g.active[0].project, "r");
        assert_eq!(g.active[0].branch, "b");
        assert!(g.active[0].linked);
        assert!(!g.settled[0].linked, "the main checkout");
    });
    // Settled opens below the active threads.
    click(vcx, "threads-settled");
    assert!(vcx.update(|_, cx| view.read(cx).settled_open()));
    assert!(top(vcx, "threads-settled") < top(vcx, "thread:h:4"));
    click(vcx, "threads-settled");
    assert!(!drawn(vcx, "thread:h:4"));
}

#[gpui::test]
fn pinned_projects_lead_above_a_rule(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    vcx_pin(&state, cx, "s");
    let (_view, vcx) = open(cx);
    assert!(top(vcx, "thread:h:3") < top(vcx, "threads-pinned-rule"));
    assert!(top(vcx, "threads-pinned-rule") < top(vcx, "thread:h:2"));
}

fn vcx_pin(state: &AppState, cx: &mut TestAppContext, repo: &str) {
    state
        .store
        .update(cx, |s, cx| s.set_repo_pinned("h", repo, true, cx));
}

#[gpui::test]
fn the_project_filter_narrows_the_list(cx: &mut TestAppContext) {
    let _state = seeded(cx, true);
    let (view, vcx) = open(cx);
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_thread_filter(Some(("h".into(), "s".into())), cx)
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "thread:h:3"));
    assert!(!drawn(vcx, "thread:h:1"));
    assert!(!drawn(vcx, "thread:h:2"));
    assert!(!drawn(vcx, "threads-settled"), "nothing settled in s");
    vcx.update(|_, cx| view.update(cx, |v, cx| v.set_thread_filter(None, cx)));
    draw(vcx);
    assert!(drawn(vcx, "thread:h:1"));
}

#[gpui::test]
fn clicking_a_thread_focuses_its_pane(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    click(vcx, "thread:h:2");
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let a = s.active.as_ref().expect("a worktree is selected");
        assert_eq!((a.host_id.as_str(), a.worktree.as_str()), ("h", "b"));
        assert_eq!(s.focused_pane(), Some(("h".to_owned(), PaneId(2))));
        // The card is the selected one now.
        let g = view.read(cx).thread_groups(cx);
        let card = g.active.iter().find(|c| c.pane == PaneId(2)).unwrap();
        assert!(card.facts.selected);
    });
    // Another thread in another project.
    click(vcx, "thread:h:3");
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.focused_pane(), Some(("h".to_owned(), PaneId(3))));
        assert!(!s.unread.contains_key(&ws_key("h", "smain")));
    });
}

#[gpui::test]
fn a_disconnected_host_shows_its_threads_offline(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    assert!(drawn(vcx, "thread:h:1:status:Working"));
    // The host drops: the panes are kept, their statuses are stale.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Reconnecting), cx)
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "thread:h:1:status:Offline"));
    assert!(drawn(vcx, "thread:h:2:status:Offline"));
    assert!(!drawn(vcx, "thread:h:1:status:Working"));
}

#[gpui::test]
fn a_hooked_agent_without_a_prompt_is_listed(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    // Started in a shell (no agent hint), its prompt seen before this app
    // session: only its hook status says it is an agent.
    state.store.update(cx, |s, cx| {
        let mut p = pane(6);
        p.info.worktree = Some(WorktreeId("a".into()));
        p.info.status = AgentStatus::NeedsInput;
        p.info.created_at_ms = now_ms();
        s.panes.entry("h".into()).or_default().insert(PaneId(6), p);
        cx.notify();
    });
    let (_view, vcx) = open(cx);
    assert!(drawn(vcx, "thread:h:6:status:NeedsInput"));
    assert!(!drawn(vcx, "thread:h:5"), "the plain shell still isn't");
}

#[gpui::test]
fn new_thread_is_a_labelled_row_above_search(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    state.store.update(cx, |s, cx| {
        s.active = Some(crate::models::layout::WorktreeRef {
            host_id: "h".into(),
            worktree: "a".into(),
        });
        cx.notify();
    });
    let (_view, vcx) = open(cx);
    assert!(top(vcx, "threads-new") < top(vcx, "nav-search"));
    assert!(top(vcx, "nav-search") < top(vcx, "threads-filter-row"));
    click(vcx, "threads-new");
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).new_thread,
            Some(NewWorktreeRequest {
                host_id: "h".into(),
                repo: Some("r".into()),
            })
        );
    });
}

/// Opens the project picker from the selector.
fn open_picker(vcx: &mut VisualTestContext) {
    click(vcx, "threads-filter-row");
    assert!(drawn(vcx, "project-picker"), "the picker opens");
}

#[gpui::test]
fn the_project_picker_replaces_a_standing_project_list(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    // A project without a single thread, and a floating workspace.
    state.store.update(cx, |s, cx| {
        let repos = s.repos.get_mut("h").unwrap();
        repos.push(repo("e", RepoKind::Git));
        repos.push(repo("w", RepoKind::Workspace));
        s.worktrees.insert(
            wt_key("h", "e"),
            vec![wt("ebranch", "e", false), wt("emain", "e", true)],
        );
        s.worktrees
            .insert(wt_key("h", "w"), vec![wt("wroot", "w", true)]);
        cx.notify();
    });
    let (view, vcx) = open(cx);
    // No list of projects under the threads.
    assert!(!drawn(vcx, "threads-projects"));
    assert!(!drawn(vcx, "project-row:h:r"));
    // The picker lists every project, threads or not.
    open_picker(vcx);
    assert!(drawn(vcx, "picker-all"));
    assert!(drawn(vcx, "picker-add"));
    for r in ["r", "s", "e", "w"] {
        assert!(drawn(vcx, &format!("picker-row:h:{r}")), "{r} is listed");
    }
    vcx.update(|_, cx| {
        let kinds: Vec<_> = view
            .read(cx)
            .project_choices(cx)
            .into_iter()
            .map(|c| (c.repo, c.kind))
            .collect();
        assert!(kinds.contains(&("w".into(), ChoiceKind::Workspace)));
        assert!(kinds.contains(&("e".into(), ChoiceKind::Git)));
    });
    // A pick filters the threads, closes the picker and is saved.
    click(vcx, "picker-row:h:s");
    assert!(!drawn(vcx, "project-picker"));
    assert!(drawn(vcx, "thread:h:3"));
    assert!(!drawn(vcx, "thread:h:1"), "r's threads are filtered out");
    vcx.update(|_, cx| {
        let saved = state.prefs.read(cx).get().thread_filter.clone().unwrap();
        assert_eq!((saved.host_id.as_str(), saved.repo.as_str()), ("h", "s"));
    });
    // A project without threads says so and links its main checkout.
    open_picker(vcx);
    click(vcx, "picker-row:h:e");
    assert!(!drawn(vcx, "thread:h:3"));
    assert!(drawn(vcx, "threads-empty"));
    click(vcx, "threads-empty-open");
    vcx.update(|_, cx| {
        let a = state
            .store
            .read(cx)
            .active
            .clone()
            .expect("a worktree is selected");
        assert_eq!((a.host_id.as_str(), a.worktree.as_str()), ("h", "emain"));
    });
    // All projects clears it.
    open_picker(vcx);
    click(vcx, "picker-all");
    assert!(drawn(vcx, "thread:h:1"));
    assert!(drawn(vcx, "thread:h:3"));
    vcx.update(|_, cx| assert_eq!(state.prefs.read(cx).get().thread_filter, None));
}

#[gpui::test]
fn the_project_picker_searches_and_takes_the_keyboard(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    open_picker(vcx);
    // Typing narrows the list (All projects goes; Add project stays).
    vcx.simulate_input("s");
    draw(vcx);
    assert!(drawn(vcx, "picker-row:h:s"));
    assert!(!drawn(vcx, "picker-row:h:r"));
    assert!(!drawn(vcx, "picker-all"));
    assert!(drawn(vcx, "picker-add"));
    // ⏎ picks the first match.
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    assert!(!drawn(vcx, "project-picker"));
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).thread_filter(cx),
            Some(("h".into(), "s".into()))
        )
    });
    // Reopened: the search is empty again; Esc closes without a change.
    open_picker(vcx);
    assert!(drawn(vcx, "picker-row:h:r"));
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!drawn(vcx, "project-picker"));
    vcx.update(|_, cx| assert!(view.read(cx).thread_filter(cx).is_some()));
    // Add project… asks for one on the filtered project's host.
    open_picker(vcx);
    click(vcx, "picker-add");
    assert!(!drawn(vcx, "project-picker"));
    vcx.update(|_, cx| {
        let req = state
            .layout
            .read(cx)
            .add_project
            .clone()
            .expect("add project opens");
        assert_eq!(req.host_id.as_deref(), Some("h"));
    });
}

#[gpui::test]
fn a_saved_filter_waits_for_its_project(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.thread_filter = Some(crate::models::prefs::ThreadProject {
                host_id: "h".into(),
                repo: "later".into(),
            })
        })
    });
    let (view, vcx) = open(cx);
    // Not listed (yet): all projects, without dropping the saved one.
    assert!(drawn(vcx, "thread:h:1"));
    vcx.update(|_, cx| {
        assert_eq!(view.read(cx).thread_filter(cx), None);
        assert!(state.prefs.read(cx).get().thread_filter.is_some());
    });
    // Its host lists it: the filter applies.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.repos
                .get_mut("h")
                .unwrap()
                .push(repo("later", RepoKind::Git));
            cx.notify();
        })
    });
    draw(vcx);
    assert!(!drawn(vcx, "thread:h:1"));
    assert!(drawn(vcx, "threads-empty"));
}

fn right_click(vcx: &mut VisualTestContext, s: &str) {
    let b = vcx
        .debug_bounds(sel(s))
        .unwrap_or_else(|| panic!("{s} is not drawn"));
    vcx.simulate_mouse_down(b.center(), MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(b.center(), MouseButton::Right, Modifiers::none());
    draw(vcx);
}

/// The snooze key of thread `pane` (its id and start time).
fn key(state: &AppState, cx: &mut VisualTestContext, pane: u64) -> String {
    cx.update(|_, cx| {
        let started = state
            .store
            .read(cx)
            .pane("h", PaneId(pane))
            .map(|p| p.created_at_ms)
            .expect("the pane");
        crate::logic::threads::thread_key("h", PaneId(pane), started)
    })
}

fn snoozed(state: &AppState, cx: &mut VisualTestContext, pane: u64) -> bool {
    let k = key(state, cx, pane);
    cx.update(|_, cx| state.prefs.read(cx).get().snoozed_threads.contains_key(&k))
}

#[gpui::test]
fn a_thread_snoozes_from_its_menu_and_comes_back(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    right_click(vcx, "thread:h:1");
    for item in [
        "Snooze for 1 hour",
        "Snooze for 3 hours",
        "Snooze until tomorrow",
        "Snooze until next week",
        "Copy branch name",
        "Delete thread",
        "Remove worktree…",
    ] {
        assert!(drawn(vcx, &format!("menu:{item}")), "{item} in the menu");
    }
    click(vcx, "menu:Snooze for 1 hour");
    assert!(snoozed(&state, vcx, 1));
    assert!(!drawn(vcx, "thread:h:1"), "out of Active");
    assert!(
        drawn(vcx, "threads-snoozed"),
        "into a collapsed Snoozed group"
    );
    click(vcx, "threads-snoozed");
    assert!(drawn(vcx, "thread:h:1"));
    assert!(top(vcx, "threads-snoozed") < top(vcx, "thread:h:1"));
    // Its menu wakes it.
    right_click(vcx, "thread:h:1");
    assert!(!drawn(vcx, "menu:Snooze for 1 hour"));
    click(vcx, "menu:Unsnooze");
    assert!(!snoozed(&state, vcx, 1));
    assert!(!drawn(vcx, "threads-snoozed"));
    assert!(drawn(vcx, "thread:h:1"));
}

#[gpui::test]
fn a_snoozed_thread_wakes_on_time(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    let key = key(&state, vcx, 2);
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.snoozed_threads.insert(key, now_ms() + 50);
            })
        })
    });
    draw(vcx);
    assert!(!drawn(vcx, "thread:h:2"));
    assert!(drawn(vcx, "threads-snoozed"));
    std::thread::sleep(std::time::Duration::from_millis(80));
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    draw(vcx);
    assert!(drawn(vcx, "thread:h:2"), "back without any other redraw");
    assert!(!drawn(vcx, "threads-snoozed"));
}

#[test]
fn the_thread_menu_fits_the_thread() {
    use crate::views::sidebar::menus::{ThreadMenuCtx, labels, thread_menu};
    let main = ThreadMenuCtx {
        host_id: "h".into(),
        worktree: "main".into(),
        pane: PaneId(4),
        snooze_key: "h\u{0}4\u{0}1".into(),
        snoozed: true,
        pr: None,
        branch: None,
    };
    // The main checkout: no branch to copy, no worktree to remove.
    assert_eq!(
        labels(&thread_menu(&main)),
        ["Unsnooze", "---", "Delete thread"]
    );
}

#[gpui::test]
fn new_thread_targets_the_filtered_project_and_never_swaps_a_folder(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    state.store.update(cx, |s, cx| {
        s.repos
            .get_mut("h")
            .unwrap()
            .push(repo("f", RepoKind::Folder));
        s.worktrees
            .insert(wt_key("h", "f"), vec![wt("froot", "f", true)]);
        s.active = Some(crate::models::layout::WorktreeRef {
            host_id: "h".into(),
            worktree: "a".into(),
        });
        cx.notify();
    });
    let (view, vcx) = open(cx);
    let target =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| view.read(cx).new_thread_target(cx));
    // No filter: the selected worktree's project.
    assert_eq!(
        target(vcx),
        Some(NewThread::Worktree(NewWorktreeRequest {
            host_id: "h".into(),
            repo: Some("r".into()),
        }))
    );
    // The filtered project, not the selection's.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_thread_filter(Some(("h".into(), "s".into())), cx)
        })
    });
    assert_eq!(
        target(vcx),
        Some(NewThread::Worktree(NewWorktreeRequest {
            host_id: "h".into(),
            repo: Some("s".into()),
        }))
    );
    // A folder project has no worktrees to add: an agent tab in its root.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_thread_filter(Some(("h".into(), "f".into())), cx)
        })
    });
    assert_eq!(
        target(vcx),
        Some(NewThread::AgentTab {
            host_id: "h".into(),
            worktree: "froot".into(),
        })
    );
    // Offline: nothing to start.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Disconnected), cx)
        })
    });
    assert_eq!(target(vcx), None);
}
