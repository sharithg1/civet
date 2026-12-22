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
use crate::logic::threads::{ASK_SETTLE_MS, Group, ThreadKind, thread_key};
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
fn threads_sort_by_interaction_with_quiet_ones_settled(cx: &mut TestAppContext) {
    let _state = seeded(cx, true);
    let (view, vcx) = open(cx);
    // Newest first (started 1 h, 5 h, 9 h ago), whatever each is doing;
    // the shell is no thread and the old idle one is settled (collapsed).
    let order = [
        "threads-section:active",
        "thread:h:3",
        "thread:h:1",
        "thread:h:2",
        "threads-section:settled",
    ];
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
        assert_eq!(g.threads[2].project, "r");
        assert_eq!(g.threads[2].branch, "b");
        assert!(g.threads[2].linked);
        assert!(!g.settled[0].linked, "the main checkout");
    });
    // Settled opens below the active threads.
    click(vcx, "threads-section:settled");
    assert!(vcx.update(|_, cx| view.read(cx).section_open(Group::Settled)));
    assert!(top(vcx, "threads-section:settled") < top(vcx, "thread:h:4"));
    click(vcx, "threads-section:settled");
    assert!(!drawn(vcx, "thread:h:4"));
    // Active collapses the same way.
    click(vcx, "threads-section:active");
    assert!(!drawn(vcx, "thread:h:3"));
    assert!(drawn(vcx, "threads-section:active"));
    click(vcx, "threads-section:active");
    assert!(drawn(vcx, "thread:h:3"));
}

#[gpui::test]
fn pinned_threads_lead_under_their_heading_and_a_pinned_project_doesnt(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    // A pinned project (the classic sidebar's) pins none of its threads.
    state
        .store
        .update(cx, |s, cx| s.set_repo_pinned("h", "s", true, cx));
    let (_view, vcx) = open(cx);
    assert!(!drawn(vcx, "threads-section:pinned"));
    assert!(!drawn(vcx, "thread:h:3:pin"));
    let k = key(&state, vcx, 2);
    vcx.update(|_, cx| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.pin_thread(&k, true)))
    });
    draw(vcx);
    assert!(drawn(vcx, "thread:h:2:pin"));
    let order = [
        "threads-section:pinned",
        "thread:h:2",
        "threads-section:active",
        "thread:h:3",
    ];
    for w in order.windows(2) {
        assert!(top(vcx, w[0]) < top(vcx, w[1]), "{} above {}", w[0], w[1]);
    }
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
    assert!(
        !drawn(vcx, "threads-section:settled"),
        "nothing settled in s"
    );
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
        let card = g.threads.iter().find(|c| c.pane == PaneId(2)).unwrap();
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
    assert!(
        !drawn(vcx, "threads-section:snoozed"),
        "nothing snoozed yet"
    );
    click(vcx, "menu:Snooze for 1 hour");
    assert!(snoozed(&state, vcx, 1));
    assert!(!drawn(vcx, "thread:h:1"), "out of Active");
    // Its own section, collapsed like Settled, below the rest.
    assert!(top(vcx, "threads-section:settled") < top(vcx, "threads-section:snoozed"));
    click(vcx, "threads-section:snoozed");
    assert!(drawn(vcx, "thread:h:1"));
    assert!(drawn(vcx, "thread:h:2"), "the list stays");
    assert!(top(vcx, "threads-section:snoozed") < top(vcx, "thread:h:1"));
    // Its menu wakes it.
    right_click(vcx, "thread:h:1");
    assert!(!drawn(vcx, "menu:Snooze for 1 hour"));
    click(vcx, "menu:Unsnooze");
    assert!(!snoozed(&state, vcx, 1));
    assert!(!drawn(vcx, "threads-section:snoozed"));
    assert!(top(vcx, "threads-section:active") < top(vcx, "thread:h:1"));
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
    assert!(drawn(vcx, "threads-section:snoozed"));
    std::thread::sleep(std::time::Duration::from_millis(80));
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    draw(vcx);
    assert!(drawn(vcx, "thread:h:2"), "back without any other redraw");
    assert!(!drawn(vcx, "threads-section:snoozed"));
}

#[test]
fn the_thread_menu_fits_the_thread() {
    use crate::views::sidebar::menus::{PinMoves, ThreadMenuCtx, labels, thread_menu};
    let main = ThreadMenuCtx {
        host_id: "h".into(),
        worktree: "main".into(),
        pane: PaneId(4),
        snooze_key: "h\u{0}4\u{0}1".into(),
        snoozed: true,
        archived: false,
        pin: None,
        kind: ThreadKind::Task,
        pr: None,
        branch: None,
    };
    // The main checkout: no branch to copy, no worktree to remove.
    assert_eq!(
        labels(&thread_menu(&main)),
        [
            "Rename…",
            "Pin thread",
            "---",
            "Unsnooze",
            "---",
            "Mark as Ask",
            "Archive thread",
            "---",
            "Delete thread"
        ]
    );
    let ask = ThreadMenuCtx {
        kind: ThreadKind::Ask,
        ..main.clone()
    };
    assert_eq!(
        labels(&thread_menu(&ask)),
        [
            "Rename…",
            "Pin thread",
            "---",
            "Unsnooze",
            "---",
            "Mark as Task",
            "Archive thread",
            "---",
            "Delete thread"
        ]
    );
    // Pinned: unpin, and move among the pins where it can.
    let pinned = ThreadMenuCtx {
        snoozed: false,
        pin: Some(PinMoves {
            up: None,
            down: Some(None),
        }),
        ..main.clone()
    };
    // The first pin can't go up: disabled.
    assert_eq!(
        labels(&thread_menu(&pinned))[..4],
        ["Rename…", "Unpin thread", "(Move up)", "Move down"]
    );
    // Archived: restore it; nothing to pin, snooze or archive.
    let archived = ThreadMenuCtx {
        archived: true,
        snoozed: false,
        ..main
    };
    assert_eq!(
        labels(&thread_menu(&archived)),
        [
            "Rename…",
            "Restore thread",
            "---",
            "Mark as Ask",
            "---",
            "Delete thread"
        ]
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

#[gpui::test]
fn new_thread_under_all_projects_skips_a_selected_folder(cx: &mut TestAppContext) {
    for kind in [RepoKind::Folder, RepoKind::Workspace] {
        let state = seeded(cx, true);
        state.store.update(cx, |s, cx| {
            s.repos.get_mut("h").unwrap().insert(0, repo("f", kind));
            s.worktrees
                .insert(wt_key("h", "f"), vec![wt("froot", "f", true)]);
            s.active = Some(crate::models::layout::WorktreeRef {
                host_id: "h".into(),
                worktree: "froot".into(),
            });
            cx.notify();
        });
        let (view, vcx) = open(cx);
        let target =
            |vcx: &mut VisualTestContext| vcx.update(|_, cx| view.read(cx).new_thread_target(cx));
        let composer = |r: &str| {
            Some(NewThread::Worktree(NewWorktreeRequest {
                host_id: "h".into(),
                repo: Some(r.into()),
            }))
        };
        // No thread started yet: the host's first git project.
        assert_eq!(target(vcx), composer("r"));
        // The last thread's project.
        vcx.update(|_, cx| {
            state.prefs.update(cx, |p, cx| {
                p.update(cx, |v| {
                    v.last_thread_project = Some(crate::models::prefs::ThreadProject {
                        host_id: "h".into(),
                        repo: "s".into(),
                    })
                })
            })
        });
        assert_eq!(target(vcx), composer("s"));
        // No git project at all: an agent tab in the folder.
        vcx.update(|_, cx| {
            state.store.update(cx, |s, cx| {
                s.repos.get_mut("h").unwrap().retain(|r| r.repo.id.0 == "f");
                cx.notify();
            })
        });
        assert_eq!(
            target(vcx),
            Some(NewThread::AgentTab {
                host_id: "h".into(),
                worktree: "froot".into(),
            })
        );
    }
}

// ── Asks ────────────────────────────────────────────────────────────────

/// Makes thread `pane` an Ask, as the Quick Ask or its menu would.
fn mark_ask(state: &AppState, cx: &mut VisualTestContext, pane: u64) {
    let k = key(state, cx, pane);
    cx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.thread_kinds.insert(k, ThreadKind::Ask);
            })
        })
    });
    draw(cx);
}

fn kind(state: &AppState, cx: &mut VisualTestContext, pane: u64) -> ThreadKind {
    let k = key(state, cx, pane);
    cx.update(|_, cx| state.prefs.read(cx).get().thread_kind(&k))
}

/// Ask 6 in r's main checkout, finished `ago` ms ago and unread.
fn seed_done_ask(state: &AppState, cx: &mut TestAppContext, ago: u64) {
    state.store.update(cx, |s, cx| {
        let p = agent(6, "main", AgentStatus::Done, ago);
        let k = thread_key("h", PaneId(6), p.created_at_ms);
        s.panes.entry("h".into()).or_default().insert(PaneId(6), p);
        s.unread.insert(ws_key("h", "main"), AgentStatus::Done);
        s.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.thread_kinds.insert(k, ThreadKind::Ask);
            })
        });
        cx.notify();
    });
}

#[gpui::test]
fn an_ask_card_shows_a_marker_not_a_branch_and_is_never_finished(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    seed_done_ask(&state, cx, 60 * 1000);
    let (view, vcx) = open(cx);
    // Done and its checkout unread: a Task would be Finished.
    assert!(drawn(vcx, "thread:h:6:ask"));
    assert!(drawn(vcx, "thread:h:6:status:Idle"));
    assert!(!drawn(vcx, "thread:h:6:status:Finished"));
    assert!(
        !drawn(vcx, "thread:h:6:main-checkout"),
        "an Ask shows no branch"
    );
    assert!(!drawn(vcx, "thread:h:1:ask"), "a Task has no marker");
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        let c = g.threads.iter().find(|c| c.pane == PaneId(6)).unwrap();
        assert_eq!(c.kind, ThreadKind::Ask);
        assert!(c.facts.ask);
    });
}

#[gpui::test]
fn a_quiet_ask_settles_after_a_few_minutes(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    seed_done_ask(&state, cx, ASK_SETTLE_MS + 60 * 1000);
    let (view, vcx) = open(cx);
    assert!(!drawn(vcx, "thread:h:6"), "settled (collapsed)");
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        assert!(g.settled.iter().any(|c| c.pane == PaneId(6)));
        assert!(
            g.threads.iter().any(|c| c.pane == PaneId(1)),
            "a Task stays"
        );
    });
    // Waiting on the user again: back in front.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.panes
                .get_mut("h")
                .unwrap()
                .get_mut(&PaneId(6))
                .unwrap()
                .info
                .status = AgentStatus::NeedsInput;
            cx.notify();
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "thread:h:6:status:NeedsInput"));
    // Its quiet time is when its status last changed, not its start.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            let p = s.panes.get_mut("h").unwrap().get_mut(&PaneId(6)).unwrap();
            p.info.status = AgentStatus::Done;
            s.status_at.insert(ws_key("h", "6"), now_ms());
            cx.notify();
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "thread:h:6:status:Idle"), "answered just now");
}

#[gpui::test]
fn a_task_in_the_main_checkout_says_so(cx: &mut TestAppContext) {
    let _state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    click(vcx, "threads-section:settled");
    assert!(drawn(vcx, "thread:h:4:main-checkout"));
    assert!(drawn(vcx, "thread:h:3:main-checkout"));
    assert!(
        !drawn(vcx, "thread:h:1:main-checkout"),
        "a worktree of its own"
    );
}

#[gpui::test]
fn mark_as_ask_and_back_from_the_card_menu(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    // A thread started anywhere (here a worktree) is a Task until marked.
    assert_eq!(kind(&state, vcx, 1), ThreadKind::Task);
    right_click(vcx, "thread:h:1");
    assert!(!drawn(vcx, "menu:Mark as Task"));
    click(vcx, "menu:Mark as Ask");
    assert_eq!(kind(&state, vcx, 1), ThreadKind::Ask);
    assert!(drawn(vcx, "thread:h:1:ask"));
    right_click(vcx, "thread:h:1");
    assert!(!drawn(vcx, "menu:Mark as Ask"));
    click(vcx, "menu:Mark as Task");
    assert_eq!(kind(&state, vcx, 1), ThreadKind::Task);
    assert!(!drawn(vcx, "thread:h:1:ask"));
    // A Task isn't stored: the map holds Asks only.
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().thread_kinds.is_empty()));
}

#[gpui::test]
fn thread_kinds_persist_and_go_with_their_panes(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    mark_ask(&state, vcx, 1);
    mark_ask(&state, vcx, 2);
    let (k1, k2) = (key(&state, vcx, 1), key(&state, vcx, 2));
    // Saved in prefs.json, kept by a prefs reset.
    vcx.update(|_, cx| {
        let v = state.prefs.read(cx).get().clone();
        let back = crate::models::prefs::PrefValues::from_json(&v.to_json());
        assert_eq!(back.thread_kind(&k1), ThreadKind::Ask);
        assert_eq!(v.reset().thread_kind(&k2), ThreadKind::Ask);
        // Another host's entry, whose panes this one doesn't know.
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.thread_kinds
                    .insert(thread_key("other", PaneId(1), 5), ThreadKind::Ask);
            })
        });
    });
    // Pane 1 closes: its kind goes, 2's stays.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_daemon_event(
                civet_client::events::DaemonEventPayload {
                    host_id: "h".into(),
                    event: civet_proto::Event::PaneClosed { pane: PaneId(1) },
                },
                cx,
            )
        })
    });
    let kinds = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| state.prefs.read(cx).get().thread_kinds.clone())
    };
    let k = kinds(vcx);
    assert!(!k.contains_key(&k1));
    assert!(k.contains_key(&k2));
    // A fresh pane list without 2 (a daemon restart numbers from 1 again).
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.apply_pane_list("h", Vec::new(), cx))
    });
    let k = kinds(vcx);
    assert!(!k.contains_key(&k2));
    assert_eq!(k.len(), 1, "another host's kinds are its own");
}

#[gpui::test]
fn quick_ask_opens_on_the_current_project_and_esc_closes_it(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    state.store.update(cx, |s, cx| {
        s.active = Some(crate::models::layout::WorktreeRef {
            host_id: "h".into(),
            worktree: "smain".into(),
        });
        cx.notify();
    });
    let (view, vcx) = open(cx);
    assert!(!drawn(vcx, "quick-ask"));
    let opened = vcx.update(|window, cx| view.update(cx, |v, cx| v.open_quick_ask(window, cx)));
    assert!(opened);
    draw(vcx);
    assert!(drawn(vcx, "quick-ask-input"));
    // On top of the list.
    assert!(top(vcx, "quick-ask") < top(vcx, "thread:h:2"));
    vcx.update(|_, cx| {
        let q = view.read(cx).quick_ask().expect("open");
        assert_eq!((q.host_id.as_str(), q.repo.as_str()), ("h", "s"));
    });
    // The project filter wins over the current pane.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_thread_filter(Some(("h".into(), "r".into())), cx);
            v.open_quick_ask(window, cx);
        })
    });
    vcx.update(|_, cx| assert_eq!(view.read(cx).quick_ask().unwrap().repo, "r"));
    draw(vcx);
    assert!(drawn(vcx, "quick-ask-input"));
    // ↩ on an empty question does nothing; Esc closes.
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    assert!(drawn(vcx, "quick-ask"));
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!drawn(vcx, "quick-ask"));
    let _ = state;
}

#[gpui::test]
fn a_failed_quick_ask_keeps_its_question(cx: &mut TestAppContext) {
    // The client never connects: the spawn fails.
    cx.executor().allow_parking();
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    vcx.update(|window, cx| view.update(cx, |v, cx| v.open_quick_ask(window, cx)));
    draw(vcx);
    vcx.simulate_input("Where is the reconnect logic?");
    vcx.simulate_keystrokes("enter");
    for _ in 0..50 {
        draw(vcx);
        if drawn(vcx, "quick-ask-error") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(drawn(vcx, "quick-ask-error"));
    vcx.update(|_, cx| {
        let q = view.read(cx).quick_ask().expect("still open");
        assert!(!q.starting);
        assert_eq!(q.input.read(cx).value(), "Where is the reconnect logic?");
        assert!(state.prefs.read(cx).get().thread_kinds.is_empty());
    });
}

#[gpui::test]
fn a_started_ask_is_listed_as_an_ask_and_shown(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    // What `start_ask` does with the daemon's reply.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            let mut p = agent(7, "smain", AgentStatus::Running, 0).info;
            p.title = "How does sync work?".into();
            s.adopt_ask("h", "smain", p, cx)
        })
    });
    draw(vcx);
    assert_eq!(kind(&state, vcx, 7), ThreadKind::Ask);
    assert!(drawn(vcx, "thread:h:7:ask"));
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.focused_pane(), Some(("h".to_owned(), PaneId(7))));
    });
}

/// Whether thread `pane`'s card is the selected one.
fn selected(view: &Entity<Sidebar>, vcx: &mut VisualTestContext, pane: u64) -> bool {
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        [&g.pinned, &g.threads, &g.snoozed, &g.settled, &g.archived]
            .into_iter()
            .flatten()
            .find(|c| c.pane == PaneId(pane))
            .is_some_and(|c| c.facts.selected)
    })
}

#[gpui::test]
fn a_thread_stays_selected_while_another_tab_of_its_worktree_has_focus(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    // A second thread in a, older than 1; shell 5 is in a too.
    state.store.update(cx, |s, cx| {
        let p = agent(6, "a", AgentStatus::Idle, 7 * HOUR);
        s.panes.entry("h".into()).or_default().insert(PaneId(6), p);
        cx.notify();
    });
    let (view, vcx) = open(cx);
    let focus_shell = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state.store.update(cx, |s, cx| {
                s.open_pane_in_tab("h", "a", PaneId(5), true, cx)
            })
        });
        draw(vcx);
    };
    // Nothing focused yet in a: its terminal alone selects its newest
    // thread.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "a", cx))
    });
    focus_shell(vcx);
    assert_eq!(
        vcx.update(|_, cx| state.store.read(cx).focused_pane()),
        Some(("h".to_owned(), PaneId(5)))
    );
    assert!(selected(&view, vcx, 1));
    assert!(!selected(&view, vcx, 6));
    // The older thread, then the terminal: the card stays on it.
    click(vcx, "thread:h:6");
    assert!(selected(&view, vcx, 6));
    focus_shell(vcx);
    assert!(selected(&view, vcx, 6), "still the thread the user is in");
    assert!(!selected(&view, vcx, 1));
    // Another worktree: none of a's.
    click(vcx, "thread:h:3");
    assert!(selected(&view, vcx, 3));
    assert!(!selected(&view, vcx, 6));
}

// ── Priority: what moves a thread, and what doesn't ─────────────────────

/// The listed cards' panes, top to bottom (pinned, then threads).
fn order(view: &Entity<Sidebar>, vcx: &mut VisualTestContext) -> Vec<u64> {
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        g.pinned
            .iter()
            .chain(&g.threads)
            .map(|c| c.pane.0)
            .collect()
    })
}

fn set_status(state: &AppState, vcx: &mut VisualTestContext, pane: u64, status: AgentStatus) {
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            let p = s
                .panes
                .get_mut("h")
                .unwrap()
                .get_mut(&PaneId(pane))
                .unwrap();
            p.info.status = status;
            s.status_at.insert(ws_key("h", &pane.to_string()), now_ms());
            cx.notify();
        })
    });
    draw(vcx);
}

#[gpui::test]
fn selecting_a_thread_never_moves_or_stamps_it(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    assert_eq!(order(&view, vcx), [3, 1, 2]);
    // The oldest one, then another: clicks are views, not work.
    click(vcx, "thread:h:2");
    click(vcx, "thread:h:1");
    assert_eq!(order(&view, vcx), [3, 1, 2]);
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().thread_activity.is_empty()));
}

#[gpui::test]
fn clicking_the_thread_in_focus_does_nothing(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    click(vcx, "thread:h:2");
    // News arrives for its worktree while the user is in it; a click on
    // the same card doesn't reselect (which would clear it).
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.unread.insert(ws_key("h", "b"), AgentStatus::Done);
            cx.notify();
        })
    });
    click(vcx, "thread:h:2");
    vcx.update(|_, cx| {
        assert!(state.store.read(cx).unread.contains_key(&ws_key("h", "b")));
    });
    // Another tab of its worktree focused: the click goes back to it.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            let shell = {
                let mut p = pane(7);
                p.info.worktree = Some(WorktreeId("b".into()));
                p
            };
            s.panes.get_mut("h").unwrap().insert(PaneId(7), shell);
            s.open_pane_in_tab("h", "b", PaneId(7), true, cx);
        })
    });
    draw(vcx);
    click(vcx, "thread:h:2");
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).focused_pane(),
            Some(("h".to_owned(), PaneId(2)))
        );
    });
    // The host stats over it: the click shows the thread again.
    vcx.update(|_, cx| state.layout.update(cx, |l, cx| l.set_stats_open(true, cx)));
    draw(vcx);
    click(vcx, "thread:h:2");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).stats_open));
}

#[gpui::test]
fn agent_activity_changes_the_glyph_never_the_place(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    for (pane, status) in [
        (2, AgentStatus::Running),
        (3, AgentStatus::NeedsInput),
        (1, AgentStatus::Done),
        (2, AgentStatus::Idle),
    ] {
        set_status(&state, vcx, pane, status);
        assert_eq!(order(&view, vcx), [3, 1, 2], "{pane} {status:?}");
    }
    assert!(drawn(vcx, "thread:h:3:status:NeedsInput"));
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().thread_activity.is_empty()));
}

#[gpui::test]
fn a_submitted_prompt_or_an_answer_moves_a_thread_up(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    let keys = |vcx: &mut VisualTestContext, pane: u64, submit: bool| {
        vcx.update(|_, cx| {
            state
                .store
                .update(cx, |s, cx| s.note_pane_keys("h", PaneId(pane), submit, cx))
        });
        draw(vcx);
    };
    // Typing into an idle agent isn't an interaction yet; ↩ is.
    keys(vcx, 1, false);
    assert_eq!(order(&view, vcx), [3, 1, 2]);
    keys(vcx, 1, true);
    assert_eq!(order(&view, vcx), [1, 3, 2]);
    // Any key while its agent waits answers it (a permission prompt).
    std::thread::sleep(std::time::Duration::from_millis(2));
    keys(vcx, 2, false);
    assert_eq!(order(&view, vcx), [2, 1, 3]);
    // A prompt the agent's hook reports (sent from anywhere) too.
    std::thread::sleep(std::time::Duration::from_millis(2));
    set_status(&state, vcx, 3, AgentStatus::Idle);
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_daemon_event(
                civet_client::events::DaemonEventPayload {
                    host_id: "h".into(),
                    event: civet_proto::Event::AgentStatus(civet_proto::AgentStatusEvent {
                        pane: PaneId(3),
                        status: AgentStatus::Running,
                        previous: AgentStatus::Idle,
                        source: civet_proto::AgentStatusSource::Hook,
                        message: Some("and the docs".into()),
                        at_ms: 0,
                    }),
                },
                cx,
            )
        })
    });
    draw(vcx);
    assert_eq!(order(&view, vcx), [3, 2, 1]);
    // Another prompt while it already runs moves it again; a replay of the
    // same hook (a resync) doesn't.
    let hook = |vcx: &mut VisualTestContext, at_ms: u64| {
        vcx.update(|_, cx| {
            state.store.update(cx, |s, cx| {
                s.on_daemon_event(
                    civet_client::events::DaemonEventPayload {
                        host_id: "h".into(),
                        event: civet_proto::Event::AgentStatus(civet_proto::AgentStatusEvent {
                            pane: PaneId(3),
                            status: AgentStatus::Running,
                            previous: AgentStatus::Running,
                            source: civet_proto::AgentStatusSource::Hook,
                            message: Some("one more thing".into()),
                            at_ms,
                        }),
                    },
                    cx,
                )
            })
        });
        draw(vcx);
    };
    std::thread::sleep(std::time::Duration::from_millis(2));
    keys(vcx, 1, true);
    assert_eq!(order(&view, vcx), [1, 3, 2]);
    std::thread::sleep(std::time::Duration::from_millis(2));
    hook(vcx, 5);
    assert_eq!(order(&view, vcx), [3, 1, 2]);
    std::thread::sleep(std::time::Duration::from_millis(2));
    keys(vcx, 1, true);
    hook(vcx, 5);
    assert_eq!(order(&view, vcx), [1, 3, 2], "a replay");
}

#[gpui::test]
fn a_merged_pr_settles_its_thread(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    let store = state.store.clone();
    let merge = |vcx: &mut VisualTestContext, pr: civet_proto::PullRequestState| {
        vcx.update(|_, cx| {
            store.update(cx, |s, cx| {
                s.pull_requests.entry(wt_key("h", "r")).or_default().insert(
                    "a".into(),
                    civet_proto::PullRequestInfo {
                        number: 7,
                        branch: "a".into(),
                        title: "Task 1".into(),
                        url: "https://example.com/7".into(),
                        state: pr,
                    },
                );
                cx.notify();
            })
        });
        draw(vcx);
    };
    let settled = |view: &Entity<Sidebar>, vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            view.read(cx)
                .thread_groups(cx)
                .settled
                .iter()
                .any(|c| c.pane == PaneId(1))
        })
    };
    // Open: listed. Merged while its agent still works: listed until it
    // stops; then settled.
    merge(vcx, civet_proto::PullRequestState::Open);
    assert!(!settled(&view, vcx));
    merge(vcx, civet_proto::PullRequestState::Merged);
    assert!(!settled(&view, vcx), "still working");
    set_status(&state, vcx, 1, AgentStatus::Done);
    assert!(settled(&view, vcx));
    assert!(!drawn(vcx, "thread:h:1"), "Settled is collapsed");
    // A pin keeps it out.
    let k = key(&state, vcx, 1);
    vcx.update(|_, cx| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.pin_thread(&k, true)))
    });
    draw(vcx);
    assert!(!settled(&view, vcx));
    assert!(drawn(vcx, "thread:h:1"));
}

#[gpui::test]
fn pins_come_from_the_menu_and_move_up_down_or_by_drag(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    // Pin 2, then 3: in that order, above the rest.
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Pin thread");
    right_click(vcx, "thread:h:3");
    click(vcx, "menu:Pin thread");
    assert_eq!(order(&view, vcx), [2, 3, 1]);
    // Move 3 up.
    right_click(vcx, "thread:h:3");
    click(vcx, "menu:Move up");
    assert_eq!(order(&view, vcx), [3, 2, 1]);
    // Drag 3 below 2.
    let from = vcx.debug_bounds(sel("thread:h:3")).unwrap();
    let to = vcx.debug_bounds(sel("thread:h:2")).unwrap();
    drag(
        vcx,
        from.center(),
        gpui::point(to.center().x, to.bottom() - px(3.)),
    );
    assert_eq!(order(&view, vcx), [2, 3, 1]);
    let (k2, k3) = (key(&state, vcx, 2), key(&state, vcx, 3));
    vcx.update(|_, cx| assert_eq!(state.prefs.read(cx).get().pinned_threads, [k2, k3]));
    // A pin doesn't drag into the threads.
    assert!(top(vcx, "threads-section:active") < top(vcx, "thread:h:1"));
    // Unpinned: back by its interactions.
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Unpin thread");
    assert_eq!(order(&view, vcx), [3, 1, 2]);
}

/// Drags from `from` to `to` and drops there.
fn drag(
    vcx: &mut VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    let steps = 6;
    for i in 1..=steps {
        let f = i as f32 / steps as f32;
        let p = gpui::point(from.x + (to.x - from.x) * f, from.y + (to.y - from.y) * f);
        vcx.simulate_mouse_move(p, MouseButton::Left, Modifiers::none());
        draw(vcx);
    }
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    draw(vcx);
}

#[gpui::test]
fn archived_threads_leave_the_list_and_come_back_on_top(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    // Pinned, then archived: out of the list, unpinned, still running.
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Pin thread");
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Archive thread");
    assert!(!drawn(vcx, "thread:h:2"));
    assert_eq!(order(&view, vcx), [3, 1]);
    vcx.update(|_, cx| {
        let p = state.prefs.read(cx).get();
        assert!(p.pinned_threads.is_empty());
        assert_eq!(p.archived_threads.len(), 1);
        assert!(
            state.store.read(cx).pane("h", PaneId(2)).is_some(),
            "not closed"
        );
    });
    // Its own section, collapsed, last; opened like Settled.
    assert!(top(vcx, "threads-section:settled") < top(vcx, "threads-section:archived"));
    click(vcx, "threads-section:archived");
    assert!(drawn(vcx, "thread:h:2"));
    assert!(top(vcx, "threads-section:archived") < top(vcx, "thread:h:2"));
    right_click(vcx, "thread:h:2");
    assert!(!drawn(vcx, "menu:Archive thread"));
    assert!(!drawn(vcx, "menu:Snooze for 1 hour"));
    click(vcx, "menu:Restore thread");
    // Restored: on top of the threads (a restore is an interaction).
    assert_eq!(order(&view, vcx), [2, 3, 1]);
    assert!(!drawn(vcx, "threads-section:archived"));
}

#[gpui::test]
fn archiving_the_thread_in_focus_keeps_its_card_under_archived(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    let k1 = key(&state, vcx, 1);
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.archive_thread(&k1, true, now_ms()))
        })
    });
    // The pane in front is 2: archived, its pane stays open (the session
    // runs on), and so does its card, alone under the collapsed heading.
    click(vcx, "thread:h:2");
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Archive thread");
    vcx.update(|_, cx| {
        assert_eq!(
            state.store.read(cx).focused_pane(),
            Some(("h".to_owned(), PaneId(2)))
        );
        assert!(!view.read(cx).section_open(Group::Archived));
    });
    assert!(drawn(vcx, "threads-section:archived"));
    assert!(drawn(vcx, "thread:h:2"));
    assert!(!drawn(vcx, "thread:h:1"), "the rest stay collapsed");
    assert!(top(vcx, "threads-section:archived") < top(vcx, "thread:h:2"));
    // Another thread in front: it folds away with the rest.
    click(vcx, "thread:h:3");
    assert!(!drawn(vcx, "thread:h:2"));
}

#[gpui::test]
fn collapsing_a_section_folds_away_the_thread_in_focus_too(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    click(vcx, "thread:h:2");
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Archive thread");
    assert!(drawn(vcx, "thread:h:2"), "just archived: still shown");
    // Opened, then collapsed by the user: the card in focus goes too.
    click(vcx, "threads-section:archived");
    click(vcx, "threads-section:archived");
    vcx.update(|_, cx| assert!(!view.read(cx).section_open(Group::Archived)));
    assert!(drawn(vcx, "threads-section:archived"));
    assert!(!drawn(vcx, "thread:h:2"));
    // Another thread archived while in focus is shown again.
    click(vcx, "thread:h:3");
    right_click(vcx, "thread:h:3");
    click(vcx, "menu:Archive thread");
    assert!(drawn(vcx, "thread:h:3"));
    assert!(!drawn(vcx, "thread:h:2"));
    let _ = state;
}

#[gpui::test]
fn a_pin_shown_under_its_collapsed_heading_keeps_its_pin_menu(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    right_click(vcx, "thread:h:2");
    click(vcx, "menu:Pin thread");
    click(vcx, "thread:h:3");
    click(vcx, "threads-section:pinned");
    // Pinned while its section is collapsed: the thread in focus stays.
    right_click(vcx, "thread:h:3");
    click(vcx, "menu:Pin thread");
    assert!(drawn(vcx, "thread:h:3"), "the thread in focus stays");
    assert!(!drawn(vcx, "thread:h:2"));
    right_click(vcx, "thread:h:3");
    assert!(drawn(vcx, "menu:Unpin thread"));
    assert!(!drawn(vcx, "menu:Pin thread"));
    click(vcx, "menu:Move up");
    let (k2, k3) = (key(&state, vcx, 2), key(&state, vcx, 3));
    vcx.update(|_, cx| assert_eq!(state.prefs.read(cx).get().pinned_threads, [k3, k2]));
}

#[gpui::test]
fn the_current_thread_is_never_guessed_from_the_archived_ones(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    // Worktree a is selected with no thread in focus; its newest thread
    // (6) is archived: the card in focus is 1, and Archived stays shut.
    state.store.update(cx, |s, cx| {
        let p = agent(6, "a", AgentStatus::Idle, 0);
        s.panes.get_mut("h").unwrap().insert(p.id, p);
        s.active = Some(crate::models::layout::WorktreeRef {
            host_id: "h".into(),
            worktree: "a".into(),
        });
        cx.notify();
    });
    let (view, vcx) = open(cx);
    let k6 = key(&state, vcx, 6);
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.archive_thread(&k6, true, now_ms()))
        })
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let g = view.read(cx).thread_groups(cx);
        assert!(!g.archived[0].facts.selected);
        let one = g.threads.iter().find(|c| c.pane == PaneId(1)).unwrap();
        assert!(one.facts.selected);
    });
    assert!(drawn(vcx, "threads-section:archived"));
    assert!(!drawn(vcx, "thread:h:6"));
}

#[gpui::test]
fn a_settled_card_says_why_unless_it_is_just_old(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    // 3 (an hour old) settles with its archived worktree.
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.archived_worktrees.insert(ws_key("h", "smain"), true);
            })
        })
    });
    draw(vcx);
    click(vcx, "threads-section:settled");
    assert!(drawn(vcx, "thread:h:3:settled:WorktreeArchived"));
    // 4 is three days old: its age says it all.
    assert!(drawn(vcx, "thread:h:4"));
    assert!(!drawn(vcx, "thread:h:4:settled:Quiet"));
}

#[gpui::test]
fn the_sections_count_the_filtered_project(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    let (k1, k3) = (key(&state, vcx, 1), key(&state, vcx, 3));
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.archive_thread(&k1, true, now_ms());
                v.snoozed_threads.insert(k3, now_ms() + HOUR);
            })
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "threads-section:archived"));
    assert!(drawn(vcx, "threads-section:snoozed"));
    // Project s has the snoozed one only.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_thread_filter(Some(("h".into(), "s".into())), cx)
        })
    });
    draw(vcx);
    assert!(!drawn(vcx, "threads-section:archived"));
    assert!(drawn(vcx, "threads-section:snoozed"));
    assert!(drawn(vcx, "threads-all-away"));
    assert!(top(vcx, "threads-all-away") < top(vcx, "threads-section:snoozed"));
}

#[gpui::test]
fn rename_edits_the_title_in_place(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (view, vcx) = open(cx);
    right_click(vcx, "thread:h:1");
    click(vcx, "menu:Rename…");
    assert!(drawn(vcx, "thread:h:1:rename"));
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let input = v.renaming().unwrap().input.clone();
            input.update(cx, |i, cx| i.set_value("Fix the login flow", window, cx));
            v.commit_rename(cx);
        })
    });
    draw(vcx);
    assert!(!drawn(vcx, "thread:h:1:rename"));
    let title = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            view.read(cx)
                .thread_groups(cx)
                .threads
                .iter()
                .find(|c| c.pane == PaneId(1))
                .unwrap()
                .title
                .clone()
        })
    };
    assert_eq!(title(vcx), "Fix the login flow");
    // A rename isn't work: the order holds.
    assert_eq!(order(&view, vcx), [3, 1, 2]);
    // Esc keeps the name; an empty one gives back the agent's.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.start_rename(key_of(&state, cx, 1), window, cx);
            let input = v.renaming().unwrap().input.clone();
            input.update(cx, |i, cx| i.set_value("nope", window, cx));
            v.cancel_rename(cx);
        })
    });
    draw(vcx);
    assert_eq!(title(vcx), "Fix the login flow");
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.start_rename(key_of(&state, cx, 1), window, cx);
            let input = v.renaming().unwrap().input.clone();
            input.update(cx, |i, cx| i.set_value("  ", window, cx));
            v.commit_rename(cx);
        })
    });
    draw(vcx);
    assert_eq!(title(vcx), "Task 1");
}

fn key_of(state: &AppState, cx: &App, pane: u64) -> String {
    let started = state
        .store
        .read(cx)
        .pane("h", PaneId(pane))
        .map(|p| p.created_at_ms)
        .expect("the pane");
    thread_key("h", PaneId(pane), started)
}

#[gpui::test]
fn what_is_kept_per_thread_goes_with_its_pane(cx: &mut TestAppContext) {
    let state = seeded(cx, true);
    let (_view, vcx) = open(cx);
    let (k1, k2) = (key(&state, vcx, 1), key(&state, vcx, 2));
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.pin_thread(&k1, true);
                v.rename_thread(&k1, "one");
                v.stamp_thread(&k1, now_ms());
                v.archive_thread(&k2, true, now_ms());
            })
        })
    });
    // Pane 1 goes; 2 stays.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_daemon_event(
                civet_client::events::DaemonEventPayload {
                    host_id: "h".into(),
                    event: civet_proto::Event::PaneClosed { pane: PaneId(1) },
                },
                cx,
            )
        })
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let p = state.prefs.read(cx).get();
        assert!(p.pinned_threads.is_empty());
        assert!(p.thread_titles.is_empty());
        assert!(p.thread_activity.is_empty());
        assert!(p.archived_threads.contains_key(&k2));
    });
}
