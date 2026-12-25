//! The threads view's new-thread composer: docked under the workspace, which
//! stays usable, it keeps its draft while away, says in a sentence what will
//! run where, never lands in the original checkout unless picked, edits the
//! options, saves project defaults, asks questions, and shows a failed start
//! with Retry / Back; one live run creates a worktree through it against the
//! in-process daemon and checks the store's progress stages.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use civet_client::events::{HostState, RepoKind};
use civet_client::hosts::ManagerConfig;
use civet_proto::{AgentStatus, ClientId, PaneId, WorktreeId};
use gpui::{
    AppContext as _, ClipboardItem, Entity, Image, ImageFormat, Modifiers, TestAppContext,
    VisualTestContext, px, size,
};

use super::RootView;
use super::new_thread::{
    Destination, NewThreadView, RowKey, launch_steps, name_list, new_branch, project_options,
    sentence_verb, split_steps, thread_title,
};
use crate::app_state::AppState;
use crate::client::Client;
use crate::logic::attachments::{Attachment, AttachmentSource};
use crate::logic::worktree_view::tests::pane;
use crate::models::layout::NewWorktreeRequest;
use crate::models::prefs::{CreateStep, PrefValues, Prefs, StepKind, ThreadProject};
use crate::models::saved_hosts::SavedHosts;
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::{CreateProgress, CreateStage, CreateWorktree, StageState, wt_key};
use crate::tests::DirConnector;

fn sel(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

fn step(kind: StepKind, cmd: &str) -> CreateStep {
    CreateStep {
        kind,
        cmd: cmd.into(),
    }
}

#[test]
fn helpers_split_and_join_the_steps() {
    // The first agent step is the composer's agent; the rest keep order.
    let (a, cmd, rest) = split_steps(vec![
        step(StepKind::Terminal, "pnpm i"),
        step(StepKind::Codex, "codex"),
        step(StepKind::Agent, "claude"),
    ]);
    assert_eq!((a, cmd.as_str()), (StepKind::Codex, "codex"));
    assert_eq!(
        rest,
        vec![
            step(StepKind::Terminal, "pnpm i"),
            step(StepKind::Agent, "claude")
        ]
    );
    // No agent: a plain terminal.
    let (a, cmd, rest) = split_steps(vec![step(StepKind::Terminal, "make")]);
    assert_eq!((a, cmd.as_str(), rest.len()), (StepKind::Terminal, "", 1));

    // Joined back: the agent first, blank commands dropped.
    let cmds = [
        step(StepKind::Terminal, " "),
        step(StepKind::Terminal, "pnpm dev"),
    ];
    assert_eq!(
        launch_steps(StepKind::Agent, "claude", &cmds),
        vec![
            step(StepKind::Agent, "claude"),
            step(StepKind::Terminal, "pnpm dev")
        ]
    );
    assert_eq!(launch_steps(StepKind::Terminal, "", &cmds).len(), 1);
}

#[test]
fn helpers_say_what_runs_where() {
    assert_eq!(sentence_verb(false, StepKind::Agent, true), "works on");
    assert_eq!(sentence_verb(false, StepKind::Codex, false), "works in");
    assert_eq!(sentence_verb(false, StepKind::Terminal, true), "opens in");
    assert_eq!(sentence_verb(true, StepKind::Agent, true), "reads");
    let v = |n: &[&str]| n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(name_list(&v(&[])), "");
    assert_eq!(name_list(&v(&["a"])), "a");
    assert_eq!(name_list(&v(&["a", "b", "c"])), "a, b and c");
}

#[test]
fn helpers_title_and_branch() {
    assert_eq!(
        thread_title("  Fix the sync\nmore detail", "b"),
        "Fix the sync"
    );
    assert_eq!(thread_title("   ", "fallback"), "fallback");
    assert!(thread_title(&"x".repeat(90), "b").ends_with('…'));

    let taken: HashSet<String> = ["brisk-otter".to_owned()].into();
    // The generated name, past taken ones, also for a blank field: never
    // the main checkout. Typed wins.
    assert_eq!(
        new_branch(None, "calm-fox", &taken),
        ("calm-fox".into(), true)
    );
    assert_eq!(
        new_branch(Some("  "), "brisk-otter", &taken),
        ("brisk-otter-2".into(), true)
    );
    assert_eq!(
        new_branch(Some(" mine "), "calm-fox", &taken),
        ("mine".into(), false)
    );
}

// ── The view ────────────────────────────────────────────────────────────

/// Host `h` (connected; the client never connects, so daemon calls fail)
/// with projects `r` (main, a, b; an agent in a) and `s` (smain); worktree
/// a selected; the threads view on.
fn seeded(cx: &mut TestAppContext) -> AppState {
    crate::tests::init(cx);
    let state = app(cx);
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.hosts.get_mut("h").unwrap().daemon_version = Some("9.9.9".into());
        let mut r = repo("r", RepoKind::Git);
        r.repo.default_branch = Some("develop".into());
        s.repos
            .insert("h".into(), vec![r, repo("s", RepoKind::Git)]);
        let mut b = wt("b", "r", false);
        b.branch = Some("feat/sidebar".into());
        s.worktrees.insert(
            wt_key("h", "r"),
            vec![wt("main", "r", true), wt("a", "r", false), b],
        );
        s.worktrees
            .insert(wt_key("h", "s"), vec![wt("smain", "s", true)]);
        let mut p = pane(1);
        p.info.worktree = Some(WorktreeId("a".into()));
        p.info.agent = Some("claude".into());
        p.info.title = "Task 1".into();
        p.info.status = AgentStatus::Running;
        s.panes.entry("h".into()).or_default().insert(PaneId(1), p);
        s.active = Some(crate::models::layout::WorktreeRef {
            host_id: "h".into(),
            worktree: "a".into(),
        });
        cx.notify();
    });
    state
        .prefs
        .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = true));
    state
}

fn open_root(cx: &mut TestAppContext) -> (Entity<RootView>, &mut VisualTestContext) {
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
    draw(vcx);
}

fn composer(root: &Entity<RootView>, vcx: &mut VisualTestContext) -> Entity<NewThreadView> {
    vcx.update(|_, cx| root.read(cx).composer().cloned().expect("the composer"))
}

fn prompt_text(c: &Entity<NewThreadView>, vcx: &mut VisualTestContext) -> String {
    vcx.update(|_, cx| c.read(cx).prompt_input().read(cx).value().to_string())
}

#[gpui::test]
fn new_thread_is_a_page_in_place_of_the_work_area_and_keeps_its_draft(cx: &mut TestAppContext) {
    // Selecting a worktree asks the (never connected) client for its files.
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    assert!(drawn(vcx, "workspace") && drawn(vcx, "right-panel"));

    click(vcx, "threads-new");
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).new_thread,
            Some(NewWorktreeRequest {
                host_id: "h".into(),
                repo: Some("r".into()),
            })
        );
        assert_eq!(state.layout.read(cx).new_worktree, None, "no dialog");
    });
    assert!(drawn(vcx, "new-thread"));
    assert!(!drawn(vcx, "workspace") && !drawn(vcx, "right-panel"));
    assert!(drawn(vcx, "threads-new"), "the sidebar stays");
    let c = composer(&root, vcx);
    vcx.update(|_, cx| {
        let c = c.read(cx);
        assert_eq!((c.host_id(), c.repo()), ("h", "r"));
        assert_eq!(c.destination(), Destination::NewWorktree);
        assert_eq!(c.agent(), StepKind::Agent);
        assert_eq!(c.base(cx), "develop");
    });
    assert!(!drawn(vcx, "nt-agent"), "one agent has a chat");

    // ↩ starts nothing empty.
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    vcx.update(|_, cx| assert!(!c.read(cx).is_provisioning()));
    assert_eq!(prompt_text(&c, vcx), "");

    // The task field has the focus; the task doesn't name the branch.
    let auto = vcx.update(|_, cx| c.read(cx).auto_name().to_owned());
    vcx.simulate_input("Fix the login bug");
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(c.read(cx).branch(cx), (auto, true)));
    assert!(drawn(vcx, "nt-hint"));

    let on_pane = |vcx: &mut VisualTestContext| {
        assert!(!drawn(vcx, "new-thread"));
        assert!(drawn(vcx, "workspace") && drawn(vcx, "right-panel"));
        vcx.update(|window, cx| {
            assert_eq!(state.layout.read(cx).new_thread, None);
            let h = root.read(cx).workspace().read(cx).focused_pane_handle(cx);
            assert!(h.expect("a pane").is_focused(window));
        })
    };
    let again = |vcx: &mut VisualTestContext| {
        click(vcx, "threads-new");
        assert!(drawn(vcx, "new-thread"));
        assert_eq!(prompt_text(&c, vcx), "Fix the login bug");
        vcx.update(|window, cx| assert!(c.read(cx).has_focus(window, cx)));
    };

    // A thread's card leaves the page, also the one that was in front.
    for _ in 0..2 {
        click(vcx, "thread:h:1");
        on_pane(vcx);
        again(vcx);
    }
    // Esc and ⌘W leave it too, and close no pane.
    let panes = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| state.store.read(cx).panes.get("h").map_or(0, |p| p.len()))
    };
    let before = panes(vcx);
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    on_pane(vcx);
    again(vcx);
    vcx.dispatch_action(crate::actions::CloseFocused);
    draw(vcx);
    on_pane(vcx);
    assert_eq!(panes(vcx), before, "no pane closed");
    again(vcx);

    // As does picking another worktree (⌘K, a notification…).
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "smain", cx))
    });
    draw(vcx);
    assert!(!drawn(vcx, "new-thread"));

    // Something ending behind it doesn't.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "a", cx))
    });
    draw(vcx);
    again(vcx);
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.forget_pane("h", PaneId(1), cx))
    });
    draw(vcx);
    assert!(drawn(vcx, "new-thread"));

    // The pref off: never the composer.
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_new_thread(
                Some(NewWorktreeRequest {
                    host_id: "h".into(),
                    repo: None,
                }),
                cx,
            )
        });
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = false));
    });
    draw(vcx);
    assert!(!drawn(vcx, "new-thread"));
    assert!(drawn(vcx, "workspace"));
}

#[gpui::test]
fn the_destination_is_explicit(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    // Blank task: still a new worktree, on an auto-named branch.
    vcx.update(|_, cx| {
        let c = c.read(cx);
        assert_eq!(c.destination(), Destination::NewWorktree);
        assert_eq!(c.branch(cx), (c.auto_name().to_owned(), true));
        assert_eq!(c.blocker(cx), None);
    });
    let says = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| (c.read(cx).sentence(cx), c.read(cx).place_line(cx)))
    };
    let host = vcx.update(|_, cx| state.store.read(cx).host_label("h"));
    let auto = vcx.update(|_, cx| c.read(cx).auto_name().to_owned());
    assert_eq!(
        says(vcx),
        (
            format!("Claude works on r in a new worktree on {host}."),
            format!("From develop · {auto}")
        )
    );

    // Existing: the project's first worktree but main.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_destination(Destination::Existing, cx)));
    draw(vcx);
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(v.existing(), Some("a"));
        let choices: Vec<String> = v
            .existing_choices(cx)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(choices, ["a", "b"]);
    });
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_existing("b", cx)));
    assert_eq!(
        says(vcx),
        (
            format!("Claude works on r in feat/sidebar on {host}."),
            "Branch feat/sidebar, in a worktree you already have".to_owned()
        )
    );

    // Original checkout: says so; the branch editor is not offered.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_destination(Destination::Main, cx)));
    draw(vcx);
    assert!(!drawn(vcx, "nt-branch-edit"));
    let (sentence, place) = says(vcx);
    assert_eq!(
        sentence,
        format!("Claude works on r in the original checkout on {host}.")
    );
    assert!(place.ends_with("Changes those files directly."), "{place}");

    // Back to a new worktree: Edit shows base and branch; a bad name blocks.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_destination(Destination::NewWorktree, cx)));
    draw(vcx);
    click(vcx, "nt-branch-edit");
    assert!(drawn(vcx, "nt-branch-fields"));
    vcx.update(|window, cx| {
        let b = c.read(cx).branch_input().clone();
        b.update(cx, |b, cx| b.focus(window, cx));
    });
    vcx.simulate_input("bad name");
    draw(vcx);
    vcx.update(|_, cx| assert!(c.read(cx).blocker(cx).is_some()));

    // Another project resets the destination and keeps the task.
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick("h", "s", window, cx)));
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(v.repo(), "s");
        assert_eq!(v.destination(), Destination::NewWorktree);
        assert_eq!(v.blocker(cx), None);
    });
}

#[gpui::test]
fn the_options_edit_the_steps(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    assert!(!drawn(vcx, "nt-options-body"), "collapsed");
    click(vcx, "nt-options");
    assert!(drawn(vcx, "nt-options-body"));

    click(vcx, "nt-add-command");
    vcx.simulate_input("pnpm dev");
    draw(vcx);
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(
            v.steps(),
            vec![
                step(StepKind::Agent, "claude"),
                step(StepKind::Terminal, "pnpm dev")
            ]
        );
    });
    // The agent's command follows it; a terminal has none.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Codex, cx)));
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(c.read(cx).steps()[0], step(StepKind::Codex, "codex")));
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Terminal, cx)));
    draw(vcx);
    vcx.update(|_, cx| {
        assert_eq!(
            c.read(cx).steps(),
            vec![step(StepKind::Terminal, "pnpm dev")]
        )
    });
    click(vcx, "nt-cmd-remove:0");
    vcx.update(|_, cx| assert!(c.read(cx).steps().is_empty()));
}

/// Codex and plain terminals are tabs: a project whose saved steps start
/// one gets Claude here, and keeps its other commands.
#[gpui::test]
fn a_thread_is_always_an_agent_with_a_chat(cx: &mut TestAppContext) {
    let state = seeded(cx);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.create_steps.insert(
                crate::models::store::wt_key("h", "r"),
                vec![
                    step(StepKind::Codex, "codex"),
                    step(StepKind::Terminal, "pnpm dev"),
                ],
            );
        })
    });
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    vcx.update(|_, cx| {
        assert_eq!(
            c.read(cx).steps(),
            vec![
                step(StepKind::Agent, "claude"),
                step(StepKind::Terminal, "pnpm dev")
            ]
        );
    });
}

#[gpui::test]
fn a_failed_start_offers_retry_and_back(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    let auto = vcx.update(|_, cx| c.read(cx).auto_name().to_owned());
    vcx.simulate_input("Do a thing");
    // Save as default, with another base.
    click(vcx, "nt-options");
    click(vcx, "nt-save");
    vcx.update(|window, cx| c.update(cx, |c, cx| c.focus(window, cx)));
    // ⌘↩ in the task field starts it.
    vcx.simulate_keystrokes("cmd-enter");
    draw(vcx);
    assert!(drawn(vcx, "nt-progress"));
    assert!(
        drawn(vcx, "thread-pending"),
        "listed in the sidebar at once"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the create call never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    vcx.update(|_, cx| {
        let v = c.read(cx);
        let p = v.provision().expect("still showing");
        assert!(p.error.is_some());
        assert_eq!(p.title, "Do a thing");
        assert_eq!(p.rows[0].key, RowKey::Connect);
        let ws = p
            .rows
            .iter()
            .find(|r| r.key == RowKey::Stage(CreateStage::Workspace))
            .unwrap();
        assert!(
            matches!(ws.state, Some(StageState::Failed(_))),
            "{:?}",
            ws.state
        );
        let pending = state.layout.read(cx).pending_thread.clone().unwrap();
        assert!(pending.failed);
        assert_eq!(pending.branch, auto);
        // Saved before it started.
        let prefs = state.prefs.read(cx).get();
        assert_eq!(
            prefs.create_steps.get(&wt_key("h", "r")),
            Some(&vec![step(StepKind::Agent, "claude")])
        );
        assert_eq!(
            prefs
                .create_bases
                .get(&wt_key("h", "r"))
                .map(String::as_str),
            Some("develop")
        );
        assert_eq!(
            prefs.last_thread_project,
            Some(ThreadProject {
                host_id: "h".into(),
                repo: "r".into(),
            })
        );
    });
    assert!(drawn(vcx, "nt-error"));
    assert!(drawn(vcx, "nt-retry"));

    // Away and back through the pending card: the error is still shown.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!drawn(vcx, "new-thread"));
    click(vcx, "thread-pending");
    assert!(drawn(vcx, "nt-progress"));

    // Back to composer: the draft, and the sidebar drops the thread.
    click(vcx, "nt-back");
    assert!(drawn(vcx, "nt-composer"));
    assert!(!drawn(vcx, "thread-pending"));
    assert_eq!(prompt_text(&c, vcx), "Do a thing");
    vcx.update(|_, cx| assert!(state.layout.read(cx).pending_thread.is_none()));
}

#[gpui::test]
fn a_launch_step_that_fails_keeps_the_draft_and_retries_only_the_rest(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    vcx.simulate_input("Do a thing");
    click(vcx, "nt-options");
    click(vcx, "nt-add-command");
    vcx.simulate_input("pnpm dev");
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the create call never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    // A run where the worktree ("a") and Claude came up but the command
    // didn't, and the store still returned Ok.
    vcx.update(|window, cx| {
        c.update(cx, |c, cx| {
            c.on_stage(
                CreateStage::Workspace,
                StageState::Done(Some("a".into())),
                cx,
            );
            c.on_stage(CreateStage::Step(0), StageState::Done(None), cx);
            c.on_stage(
                CreateStage::Step(1),
                StageState::Failed("spawn failed".into()),
                cx,
            );
            c.settle(window, cx);
        })
    });
    draw(vcx);
    assert!(drawn(vcx, "nt-error"), "not taken for a success");
    assert!(drawn(vcx, "nt-retry"));
    assert_eq!(prompt_text(&c, vcx), "Do a thing", "the draft stays");
    vcx.update(|_, cx| {
        assert!(
            state
                .layout
                .read(cx)
                .pending_thread
                .as_ref()
                .unwrap()
                .failed
        );
        let v = c.read(cx);
        let p = v.provision().unwrap();
        assert_eq!(p.error.as_deref(), Some("Run pnpm dev: spawn failed"));
        // Retry: only the command, in the worktree that exists, without
        // the task (Claude already has it).
        let r = p.params();
        assert_eq!(r.steps, vec![step(StepKind::Terminal, "pnpm dev")]);
        assert_eq!(r.reuse.as_deref(), Some("a"));
        assert!(r.branch.is_empty() && !r.setup);
        assert_eq!(r.prompt, "");
    });
    // The retry's step 0 is the command's row.
    vcx.update(|_, cx| {
        c.update(cx, |c, cx| {
            c.on_stage(CreateStage::Step(0), StageState::Running, cx)
        })
    });
    vcx.update(|_, cx| {
        let v = c.read(cx);
        let rows = &v.provision().unwrap().rows;
        let state_of = |i| {
            rows.iter()
                .find(|r| r.key == RowKey::Stage(CreateStage::Step(i)))
                .and_then(|r| r.state.clone())
        };
        assert_eq!(
            state_of(0),
            Some(StageState::Done(None)),
            "Claude stays done"
        );
        assert_eq!(state_of(1), Some(StageState::Running));
    });
}

// ── Live ────────────────────────────────────────────────────────────────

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

fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut f: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
        cx.executor().advance_clock(Duration::from_millis(20));
        draw(cx);
    }
}

#[gpui::test]
fn live_a_thread_from_the_composer_and_the_store_stages(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    crate::tests::init(cx);
    let tmp = tempfile::Builder::new()
        .prefix("cvnt")
        .tempdir_in("/tmp")
        .unwrap();
    let state_dir = tmp.path().join("s");
    let repo_dir = tmp.path().join("demo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    std::fs::write(repo_dir.join("README.md"), "demo\n").unwrap();
    git(&repo_dir, &["add", "-A"]);
    git(
        &repo_dir,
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
    let options = || {
        let mut opts = civetd::daemon::DaemonOptions::new(&state_dir);
        opts.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
        opts.port_range = 0..=0;
        opts.shell = Some("/bin/sh".into());
        opts
    };
    let daemon = rt
        .block_on(civetd::daemon::Daemon::start(options()))
        .unwrap();
    let connector = Arc::new(DirConnector {
        state_dir: state_dir.clone(),
        client_id: ClientId::generate().unwrap(),
        used: Mutex::new(Vec::new()),
    });
    let (client, mut events) =
        Client::new(rt.handle().clone(), connector, ManagerConfig::default());
    let state = cx.update(|cx| {
        let prefs = cx.new(|_| {
            Prefs::in_memory(PrefValues {
                threads_sidebar: true,
                ..PrefValues::default()
            })
        });
        let saved = cx.new(|_| SavedHosts::in_memory(Vec::new()));
        AppState::with_models(client.clone(), &state_dir, prefs, saved, 1400., cx)
    });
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

    // This Mac, with the repo as a project.
    let add = vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.add_project("local", repo_dir.display().to_string(), cx)
        })
    });
    let done = Rc::new(Cell::new(None));
    let d = done.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| d.set(Some(add.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the project", |_| done.get().is_some());
    assert_eq!(done.get(), Some(true));
    let repo_id = vcx.update(|_, cx| state.store.read(cx).repos["local"][0].repo.id.0.clone());

    // The composer: a task, a terminal instead of an agent, one command.
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_new_thread(
                Some(NewWorktreeRequest {
                    host_id: "local".into(),
                    repo: Some(repo_id.clone()),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    let c = composer(&root, vcx);
    let auto = vcx.update(|_, cx| c.read(cx).auto_name().to_owned());
    vcx.simulate_input("Add the widget");
    draw(vcx);
    click(vcx, "nt-options");
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Terminal, cx)));
    draw(vcx);
    click(vcx, "nt-add-command");
    vcx.simulate_input("echo ready");
    draw(vcx);
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    wait_for(vcx, "the new thread", |cx| {
        cx.update(|_, cx| {
            let l = state.layout.read(cx);
            l.new_thread.is_none() && l.pending_thread.is_none()
        })
    });
    let new_id = vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let w = s
            .worktrees_of("local")
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(auto.as_str()))
            .expect("the worktree")
            .id
            .0
            .clone();
        assert_eq!(s.active.as_ref().unwrap().worktree, w, "it is selected");
        assert_eq!(
            s.active_workspace().unwrap().tabs.len(),
            1,
            "the command's tab"
        );
        w
    });
    // Its tabs show; the composer has a fresh draft.
    assert!(drawn(vcx, "workspace"));
    assert!(!drawn(vcx, "new-thread"));
    assert_eq!(prompt_text(&c, vcx), "");
    vcx.update(|_, cx| assert_ne!(c.read(cx).branch(cx).0, auto));

    // The store's stages, reusing that worktree with one command.
    let seen: Rc<RefCell<Vec<(CreateStage, StageState)>>> = Rc::default();
    let log = seen.clone();
    let task = vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.create_worktree_with_steps(
                CreateWorktree {
                    host_id: "local".into(),
                    repo: repo_id.clone(),
                    branch: String::new(),
                    base: None,
                    steps: vec![step(StepKind::Terminal, "echo again")],
                    prompt: String::new(),
                    files: Vec::new(),
                    setup: false,
                    auto_branch: false,
                    reuse: Some(new_id.clone()),
                    progress: Some(CreateProgress(Rc::new(move |stage, st, _| {
                        log.borrow_mut().push((stage, st));
                    }))),
                    composer: false,
                },
                cx,
            )
        })
    });
    let ok = Rc::new(Cell::new(None));
    let o = ok.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| o.set(Some(task.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the reuse", |_| ok.get().is_some());
    assert_eq!(ok.get(), Some(true));
    assert_eq!(
        *seen.borrow(),
        vec![
            (CreateStage::Workspace, StageState::Running),
            (CreateStage::Workspace, StageState::Done(Some(auto.clone()))),
            (CreateStage::Step(0), StageState::Running),
            (CreateStage::Step(0), StageState::Done(None)),
        ]
    );
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.worktrees_of("local").len(), 2, "no new worktree");
        assert_eq!(s.active_workspace().unwrap().tabs.len(), 2);
    });

    // Attachments: a file on This Mac stays where it is; a pasted image
    // lands in a temp file on the host.
    let doc = tmp.path().join("spec.md");
    std::fs::write(&doc, "the spec\n").unwrap();
    let files = vec![
        Attachment::local(1, &doc.display().to_string()),
        Attachment::bytes(2, "clipboard-1.png".into(), vec![0x89, b'P', b'N', b'G']),
    ];
    let up = vcx.update(|_, cx| state.store.read(cx).upload_attachments("local", files));
    let paths = Rc::new(RefCell::new(None));
    let pp = paths.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| *pp.borrow_mut() = Some(up.await))
            .detach()
    });
    wait_for(vcx, "the upload", |_| paths.borrow().is_some());
    let paths = paths.borrow_mut().take().unwrap().expect("uploaded");
    assert_eq!(paths[0], doc.display().to_string());
    assert!(paths[1].ends_with("/clipboard-1.png"), "{}", paths[1]);
    assert_eq!(
        std::fs::read(&paths[1]).unwrap(),
        vec![0x89, b'P', b'N', b'G']
    );

    // The whole handoff, composer to agent: a task with an image attached
    // reaches the agent as its last argument, the image's path at its end.
    // The "agent" is a script that writes its arguments (NUL-separated).
    let argv_file = tmp.path().join("argv");
    let script = tmp.path().join("agent.sh");
    std::fs::write(
        &script,
        format!(
            "printf '%s\\0' \"$@\" > '{}'\nexec sleep 5\n",
            argv_file.display()
        ),
    )
    .unwrap();
    let image = tmp.path().join("icon.png");
    std::fs::write(&image, [0x89, b'P', b'N', b'G']).unwrap();
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.codex_command = format!("/bin/sh {}", script.display());
            })
        });
        state.layout.update(cx, |l, cx| {
            l.set_new_thread(
                Some(NewWorktreeRequest {
                    host_id: "local".into(),
                    repo: Some(repo_id.clone()),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    vcx.update(|window, cx| {
        c.update(cx, |c, cx| {
            // An agent in a terminal (the draft before ran a plain one;
            // Claude would be a chat).
            c.pick("local", &repo_id, window, cx);
            c.set_agent(StepKind::Codex, cx);
            c.prompt_input()
                .update(cx, |p, cx| p.set_value("Describe the image", window, cx));
            c.attach_files(vec![image.display().to_string()], cx);
        })
    });
    draw(vcx);
    let auto = vcx.update(|_, cx| c.read(cx).branch(cx).0);
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    wait_for(vcx, "the thread with an image", |cx| {
        cx.update(|_, cx| {
            let l = state.layout.read(cx);
            l.new_thread.is_none() && l.pending_thread.is_none()
        })
    });
    wait_for(vcx, "the agent's arguments", |_| {
        std::fs::read(&argv_file).is_ok_and(|b| !b.is_empty())
    });
    let raw = String::from_utf8(std::fs::read(&argv_file).unwrap()).unwrap();
    let args: Vec<&str> = raw.trim_end_matches('\0').split('\0').collect();
    assert_eq!(
        args[0],
        format!(
            "Describe the image\n\nAttached file (read it):\n- {}",
            image.display()
        ),
        "the task, then the image: {args:?}"
    );
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let w = s
            .worktrees_of("local")
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(auto.as_str()))
            .expect("its worktree")
            .id
            .0
            .clone();
        let panes = s.panes_of_worktree("local", &w);
        assert_eq!(panes.len(), 1, "one agent");
        assert_eq!(panes[0].agent.as_deref(), Some("codex"));
    });

    // Hidden while it is prepared: the thread is made, and the user stays
    // where they were.
    let before = vcx.update(|_, cx| state.store.read(cx).active.clone());
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_new_thread(
                Some(NewWorktreeRequest {
                    host_id: "local".into(),
                    repo: Some(repo_id.clone()),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Codex, cx)));
    draw(vcx);
    vcx.simulate_input("Do it quietly");
    let quiet = vcx.update(|_, cx| c.read(cx).branch(cx).0);
    vcx.update(|window, cx| {
        c.update(cx, |c, cx| {
            c.submit(window, cx);
            c.hide(cx);
        })
    });
    wait_for(vcx, "the hidden thread", |cx| {
        cx.update(|_, cx| state.layout.read(cx).pending_thread.is_none())
    });
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.active, before);
        let w = s
            .worktrees_of("local")
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(quiet.as_str()))
            .expect("its worktree");
        assert_eq!(s.panes_of_worktree("local", &w.id.0).len(), 1);
    });

    // Hidden, in the very worktree the user is in: its tab stays in front.
    let here = before.expect("a worktree is selected").worktree;
    let front = vcx.update(|_, cx| state.store.read(cx).focused_pane());
    assert!(front.is_some());
    click(vcx, "threads-new");
    vcx.simulate_input("Right here");
    vcx.update(|window, cx| {
        c.update(cx, |c, cx| {
            c.set_agent(StepKind::Codex, cx);
            c.set_existing(&here, cx);
            if c.shared_checkout(cx).is_some() {
                c.start_anyway(window, cx);
            } else {
                c.submit(window, cx);
            }
            assert!(c.is_provisioning());
            c.hide(cx);
        })
    });
    wait_for(vcx, "the hidden thread here", |cx| {
        cx.update(|_, cx| state.layout.read(cx).pending_thread.is_none())
    });
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.panes_of_worktree("local", &here).len(), 2);
        assert_eq!(s.focused_pane(), front);
    });

    // Claude gets a chat: the task is its first message, an approval is
    // given in it, and it is there after the daemon restarted.
    let claude = tmp.path().join("claude");
    std::fs::write(
        &claude,
        include_str!("../../../civet-session/tests/fixtures/fake-claude.sh"),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| v.agent_command = claude.display().to_string())
        });
    });
    click(vcx, "threads-new");
    vcx.update(|window, cx| {
        c.update(cx, |c, cx| {
            c.pick("local", &repo_id, window, cx);
            c.set_agent(StepKind::Agent, cx);
            c.prompt_input()
                .update(cx, |p, cx| p.set_value("write it, please", window, cx));
        })
    });
    draw(vcx);
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    wait_for(vcx, "the chat's thread", |cx| {
        cx.update(|_, cx| {
            let l = state.layout.read(cx);
            l.new_thread.is_none() && l.pending_thread.is_none()
        })
    });
    let (_, pane) = vcx
        .update(|_, cx| state.store.read(cx).focused_pane())
        .expect("it is in front");
    let status = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state
                .store
                .read(cx)
                .pane("local", pane)
                .unwrap()
                .info
                .status
        })
    };
    let text = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let w = root.read(cx).workspace().read(cx);
            let v = w.chat_view("local", pane).expect("a chat");
            v.read(cx).conversation_text(cx)
        })
    };
    vcx.update(|_, cx| assert!(state.store.read(cx).is_chat("local", pane)));
    wait_for(vcx, "the approval", |vcx| {
        draw(vcx);
        drawn(vcx, "chat-allow")
    });
    assert_eq!(status(vcx), AgentStatus::NeedsInput);
    // Not in its first moment, so that a key meant for the text can't.
    std::thread::sleep(Duration::from_millis(600));
    click(vcx, "chat-allow");
    wait_for(vcx, "its answer", |vcx| text(vcx).contains("went ahead"));
    wait_for(vcx, "the end", |vcx| {
        draw(vcx);
        status(vcx) != AgentStatus::NeedsInput && !drawn(vcx, "chat-ask")
    });
    assert!(text(vcx).contains("write it, please"));

    // The daemon ends and starts again.
    rt.block_on(daemon.shutdown("test"));
    wait_for(vcx, "the host to be lost", |cx| {
        cx.update(|_, cx| !state.store.read(cx).is_connected("local"))
    });
    let daemon = rt
        .block_on(civetd::daemon::Daemon::start(options()))
        .unwrap();
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.reconnect_host("local", cx))
            .detach()
    });
    wait_for(vcx, "the host again", |cx| {
        cx.update(|_, cx| {
            let s = state.store.read(cx);
            s.is_connected("local") && s.is_chat("local", pane)
        })
    });
    draw(vcx);
    assert!(text(vcx).contains("went ahead"));
    vcx.update(|window, cx| {
        let v = root.read(cx).workspace().read(cx);
        let v = v.chat_view("local", pane).expect("the same chat").clone();
        v.update(cx, |v, cx| v.set_draft("and hi", window, cx));
    });
    draw(vcx);
    click(vcx, "chat-send");
    wait_for(vcx, "it to go on", |vcx| text(vcx).contains("Hello"));
    drop(daemon);
    drop(rt);
}

// ── Sharing a checkout, Ask ───────────────────────────────────────

/// Makes thread `pane` (host h) an Ask.
fn mark_ask(state: &AppState, vcx: &mut VisualTestContext, pane: u64) {
    vcx.update(|_, cx| {
        let started = state
            .store
            .read(cx)
            .pane("h", PaneId(pane))
            .unwrap()
            .created_at_ms;
        let k = crate::logic::threads::thread_key("h", PaneId(pane), started);
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.thread_kinds
                    .insert(k, crate::logic::threads::ThreadKind::Ask);
            })
        });
    });
    draw(vcx);
}

#[gpui::test]
fn a_second_task_in_a_busy_checkout_warns_first(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    // A new worktree shares nothing.
    assert!(!drawn(vcx, "nt-shared"));
    // Worktree a has Task 1 working: warned, and the start waits.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_existing("a", cx)));
    draw(vcx);
    assert!(drawn(vcx, "nt-shared"));
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(v.shared_checkout(cx), Some(("a".into(), "Task 1".into())));
        assert_eq!(
            v.blocker(cx).as_deref(),
            Some("A thread is already working in a")
        );
    });
    // ⌘↩ goes to a new worktree instead, and doesn't start yet.
    vcx.update(|_, cx| assert_eq!(c.read(cx).start_label(cx), "New worktree instead"));
    vcx.simulate_keystrokes("cmd-enter");
    draw(vcx);
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert!(v.provision().is_none());
        assert_eq!(v.destination(), Destination::NewWorktree);
        assert_eq!(v.start_label(cx), "Start empty");
    });
    // b is quiet.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_existing("b", cx)));
    draw(vcx);
    assert!(!drawn(vcx, "nt-shared"));
    // The main checkout with a waiting Task in it.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            let mut p = pane(2);
            p.info.worktree = Some(WorktreeId("main".into()));
            p.info.agent = Some("codex".into());
            p.info.title = "Refactor".into();
            p.info.status = AgentStatus::NeedsInput;
            s.panes.entry("h".into()).or_default().insert(PaneId(2), p);
            cx.notify();
        });
        c.update(cx, |c, cx| c.set_destination(Destination::Main, cx));
    });
    draw(vcx);
    assert!(drawn(vcx, "nt-shared"));
    vcx.update(|_, cx| {
        assert_eq!(
            c.read(cx).blocker(cx).as_deref(),
            Some("A thread is already working in the original checkout")
        );
    });
    // An Ask is read-only: it neither warns nor counts.
    mark_ask(&state, vcx, 2);
    assert!(!drawn(vcx, "nt-shared"));
    vcx.update(|_, cx| assert_eq!(c.read(cx).blocker(cx), None));
    // Back to a: Start anyway goes ahead.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_existing("a", cx)));
    draw(vcx);
    click(vcx, "nt-share-anyway");
    vcx.update(|_, cx| {
        let v = c.read(cx);
        let prov = v.provision().expect("started");
        assert_eq!(prov.params().reuse.as_deref(), Some("a"));
    });
}

#[gpui::test]
fn cmd_shift_n_opens_the_composer_on_ask_in_the_threads_view_only(cx: &mut TestAppContext) {
    // The client never connects: the spawn fails.
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.dispatch_action(crate::actions::QuickAsk);
    draw(vcx);
    let c = composer(&root, vcx);
    let host = vcx.update(|_, cx| state.store.read(cx).host_label("h"));
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert!(v.is_ask());
        // The current pane's project (worktree a is r's).
        assert_eq!((v.host_id(), v.repo()), ("h", "r"));
        assert_eq!(
            v.sentence(cx),
            format!("Claude reads r on {host} and changes nothing.")
        );
        assert!(v.place_line(cx).ends_with("Read-only, no worktree."));
        assert_eq!(v.start_label(cx), "Ask");
        assert_eq!(v.blocker(cx).as_deref(), Some("Type a question"));
    });
    assert!(!drawn(vcx, "nt-dest"), "an Ask makes no worktree");
    assert!(!drawn(vcx, "nt-options"));

    // A question needs an agent: a plain terminal turns into Claude.
    click(vcx, "nt-task");
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Terminal, cx)));
    click(vcx, "nt-ask");
    vcx.update(|_, cx| assert_eq!(c.read(cx).agent(), StepKind::Agent));

    vcx.simulate_input("Where is the reconnect logic?");
    vcx.simulate_keystrokes("cmd-enter");
    draw(vcx);
    assert!(drawn(vcx, "nt-progress"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the spawn never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    // It failed: the question is kept, and it is still an Ask.
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(
            v.provision().unwrap().params().reuse.as_deref(),
            Some("main")
        );
        assert!(state.layout.read(cx).pending_thread.as_ref().unwrap().ask);
        assert!(state.prefs.read(cx).get().thread_kinds.is_empty());
    });
    click(vcx, "nt-back");
    assert_eq!(prompt_text(&c, vcx), "Where is the reconnect logic?");
    vcx.update(|_, cx| assert!(c.read(cx).is_ask()));

    // The classic sidebar: nothing.
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| l.set_new_thread(None, cx));
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = false))
    });
    draw(vcx);
    vcx.dispatch_action(crate::actions::QuickAsk);
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(state.layout.read(cx).new_thread, None));
}

#[gpui::test]
fn a_taken_branch_offers_the_next_name(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    vcx.simulate_input("Do a thing");
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the create call never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    assert!(!drawn(vcx, "nt-rename"), "not for another failure");
    vcx.update(|_, cx| c.update(cx, |c, cx| c.fail_branch_taken(cx)));
    draw(vcx);
    click(vcx, "nt-rename");
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert!(v.provision().unwrap().params().auto_branch);
    });
}

// ── Host and project ────────────────────────────────────────────────────

/// Host h2 with n and s (as on h), and a folder and a workspace on h.
fn more_projects(state: &AppState, cx: &mut TestAppContext) {
    state.store.update(cx, |s, cx| {
        s.on_host_state(
            civet_client::events::HostStateEvent {
                host_id: "h2".into(),
                ..host_event(HostState::Connected)
            },
            cx,
        );
        s.repos.insert(
            "h2".into(),
            vec![repo("n", RepoKind::Git), repo("s", RepoKind::Git)],
        );
        s.worktrees
            .insert(wt_key("h2", "n"), vec![wt("nmain", "n", true)]);
        s.worktrees
            .insert(wt_key("h2", "s"), vec![wt("s2main", "s", true)]);
        let mut w = repo("w", RepoKind::Workspace);
        w.roots = Some(
            ["api", "web"]
                .map(|n| civet_proto::WorkspaceRoot {
                    path: format!("/x/{n}"),
                    name: n.into(),
                    is_dir: true,
                    missing: false,
                })
                .into(),
        );
        s.repos
            .get_mut("h")
            .unwrap()
            .extend([repo("f", RepoKind::Folder), w]);
        s.worktrees
            .insert(wt_key("h", "f"), vec![wt("froot", "f", true)]);
        s.worktrees
            .insert(wt_key("h", "w"), vec![wt("wroot", "w", true)]);
        cx.notify();
    });
}

#[gpui::test]
fn one_project_on_two_machines_is_one_choice(cx: &mut TestAppContext) {
    let state = seeded(cx);
    more_projects(&state, cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    let options = vcx.update(|_, cx| project_options(state.store.read(cx)));
    let of = |n: &str| options.iter().find(|o| o.name == n).unwrap().clone();
    assert_eq!(options.len(), 5);
    assert_eq!((of("s").on("h"), of("s").on("h2")), (Some("s"), Some("s")));

    // n is only on h2: picking it goes there.
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick_project(&of("n"), window, cx)));
    vcx.update(|_, cx| assert_eq!((c.read(cx).host_id(), c.read(cx).repo()), ("h2", "n")));
    // And it can't go to h, which lacks it.
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick_host("h", window, cx)));
    vcx.update(|_, cx| assert_eq!((c.read(cx).host_id(), c.read(cx).repo()), ("h2", "n")));
    // s is on both: picked, it stays on this machine; then it moves.
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick_project(&of("s"), window, cx)));
    vcx.update(|_, cx| assert_eq!(c.read(cx).host_id(), "h2"));
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick_host("h", window, cx)));
    vcx.update(|_, cx| assert_eq!((c.read(cx).host_id(), c.read(cx).repo()), ("h", "s")));
}

#[gpui::test]
fn the_sentence_opens_its_pickers(cx: &mut TestAppContext) {
    let state = seeded(cx);
    more_projects(&state, cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    // Runs in: a new worktree, a, b, the original checkout.
    click(vcx, "nt-dest");
    assert!(drawn(vcx, "nt-dest:3") && !drawn(vcx, "nt-dest:4"));
    let (menu, slot) = (
        vcx.debug_bounds("nt-dest:3").unwrap(),
        vcx.debug_bounds("nt-dest").unwrap(),
    );
    assert!(menu.top() >= slot.bottom(), "the task stays in view");
    // Esc closes the picker, not the composer.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!drawn(vcx, "nt-dest:3"));
    assert!(drawn(vcx, "new-thread"));
    click(vcx, "nt-dest");
    click(vcx, "nt-dest:2");
    vcx.update(|window, cx| {
        assert_eq!(c.read(cx).existing(), Some("b"));
        assert!(c.read(cx).has_focus(window, cx), "back to the task");
    });
    // Esc closes the options before the composer.
    click(vcx, "nt-options");
    assert!(drawn(vcx, "nt-options-body"));
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    assert!(!drawn(vcx, "nt-options-body"));
    assert!(drawn(vcx, "new-thread"));
}

#[gpui::test]
fn folders_and_workspaces_run_in_their_root(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    more_projects(&state, cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    let host = vcx.update(|_, cx| state.store.read(cx).host_label("h"));
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick("h", "w", window, cx)));
    vcx.update(|_, cx| {
        assert_eq!(
            c.read(cx).place_line(cx),
            "Works across api and web, in their own files."
        )
    });
    vcx.update(|window, cx| c.update(cx, |c, cx| c.pick("h", "f", window, cx)));
    draw(vcx);
    assert!(!drawn(vcx, "nt-dest"));
    vcx.update(|_, cx| {
        let v = c.read(cx);
        assert_eq!(v.sentence(cx), format!("Claude works in f on {host}."));
        assert!(v.place_line(cx).ends_with("Folders have no branches."));
    });
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    vcx.update(|_, cx| {
        let p = c.read(cx).provision().expect("started").params().clone();
        assert_eq!(p.reuse.as_deref(), Some("froot"));
        assert!(p.branch.is_empty() && p.base.is_none() && !p.setup);
        let t = state.layout.read(cx).pending_thread.clone().unwrap();
        assert_eq!(
            (t.branch.as_str(), t.title.as_str()),
            ("", "New Claude thread")
        );
    });
}

#[gpui::test]
fn a_disconnected_machine_is_reconnected_first(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Disconnected), cx)
    });
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    assert!(drawn(vcx, "nt-offline"));
    vcx.update(|_, cx| {
        assert_eq!(c.read(cx).start_label(cx), "Connect and start");
        assert_eq!(c.read(cx).blocker(cx), None);
    });
    vcx.simulate_input("Do a thing");
    vcx.simulate_keystrokes("cmd-enter");
    draw(vcx);
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the reconnect never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    // It never came back: said on its row, nothing else ran.
    vcx.update(|_, cx| {
        let p = c.read(cx).provision().expect("still showing");
        assert!(p.rows[0].text().starts_with("Reconnect to"));
        assert!(matches!(p.rows[0].state, Some(StageState::Failed(_))));
        assert!(p.rows[1..].iter().all(|r| r.state.is_none()));
        assert!(
            p.error
                .as_deref()
                .unwrap()
                .starts_with("Could not reconnect")
        );
    });
    assert!(drawn(vcx, "nt-retry"));
}

// ── Attachments ─────────────────────────────────────────────────────────

fn attached(c: &Entity<NewThreadView>, vcx: &mut VisualTestContext) -> Vec<String> {
    vcx.update(|_, cx| {
        c.read(cx)
            .attachments()
            .iter()
            .map(|a| a.name.clone())
            .collect()
    })
}

#[gpui::test]
fn files_and_images_attach_show_as_chips_and_come_off(cx: &mut TestAppContext) {
    let _state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    assert!(drawn(vcx, "nt-attach"), "the paperclip");
    assert!(!drawn(vcx, "nt-attachments"), "no chips yet");

    // Picked or dropped files (the same file once).
    vcx.update(|_, cx| {
        c.update(cx, |c, cx| {
            c.attach_files(vec!["/Users/me/shot.png".into(), "/tmp/spec.md".into()], cx);
            c.attach_files(vec!["/tmp/spec.md".into()], cx);
        })
    });
    draw(vcx);
    assert_eq!(attached(&c, vcx), vec!["shot.png", "spec.md"]);
    assert!(drawn(vcx, "nt-attachment:shot.png"));
    assert!(drawn(vcx, "nt-attachment:spec.md"));

    // ⌘V of a screenshot attaches it; text pastes as text.
    let png = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
    let took =
        vcx.update(|_, cx| c.update(cx, |c, cx| c.paste(&ClipboardItem::new_image(&png), cx)));
    assert!(took);
    let took = vcx.update(|_, cx| {
        c.update(cx, |c, cx| {
            c.paste(&ClipboardItem::new_string("hi".into()), cx)
        })
    });
    assert!(!took, "text goes in the task");
    draw(vcx);
    let names = attached(&c, vcx);
    assert_eq!(names.len(), 3);
    assert!(
        names[2].starts_with("clipboard-") && names[2].ends_with(".png"),
        "{names:?}"
    );
    vcx.update(|_, cx| {
        let a = &c.read(cx).attachments()[2];
        assert!(a.is_image());
        assert_eq!(a.source, AttachmentSource::Bytes(Arc::new(vec![1, 2, 3])));
    });

    // × takes one off.
    click(vcx, "nt-attachment-remove:spec.md");
    assert!(!drawn(vcx, "nt-attachment:spec.md"));
    assert_eq!(attached(&c, vcx).len(), 2);

    // A plain terminal gets no task: no paperclip, no chips, no pastes.
    click(vcx, "nt-options");
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Terminal, cx)));
    draw(vcx);
    assert!(!drawn(vcx, "nt-attach"));
    assert!(!drawn(vcx, "nt-attachments"));
    let took =
        vcx.update(|_, cx| c.update(cx, |c, cx| c.paste(&ClipboardItem::new_image(&png), cx)));
    assert!(!took);
    // Back to an agent: they are still there.
    vcx.update(|_, cx| c.update(cx, |c, cx| c.set_agent(StepKind::Agent, cx)));
    draw(vcx);
    assert!(drawn(vcx, "nt-attachment:shot.png"));
}

#[gpui::test]
fn a_failed_upload_stops_before_the_worktree_and_keeps_the_files(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _state = seeded(cx);
    let (root, vcx) = open_root(cx);
    click(vcx, "threads-new");
    let c = composer(&root, vcx);
    vcx.simulate_input("Fix the layout");
    vcx.update(|_, cx| {
        c.update(cx, |c, cx| {
            c.attach_bytes("clipboard-1.png".into(), vec![1, 2, 3], cx)
        })
    });
    draw(vcx);
    vcx.update(|window, cx| c.update(cx, |c, cx| c.submit(window, cx)));
    draw(vcx);
    assert!(drawn(vcx, "nt-progress"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| c.read(cx).is_provisioning()) {
        assert!(Instant::now() < deadline, "the upload never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    vcx.update(|_, cx| {
        let p = c.read(cx).provision().expect("still showing");
        let keys: Vec<RowKey> = p.rows.iter().map(|r| r.key).collect();
        assert_eq!(
            &keys[..3],
            &[
                RowKey::Connect,
                RowKey::Attachments,
                RowKey::Stage(CreateStage::Workspace)
            ]
        );
        assert_eq!(p.rows[1].text(), "Upload 1 image");
        assert!(
            matches!(p.rows[1].state, Some(StageState::Failed(_))),
            "{:?}",
            p.rows[1].state
        );
        assert!(p.rows[2].state.is_none(), "no worktree was made");
        let err = p.error.clone().unwrap();
        assert!(err.starts_with("Could not upload clipboard-1.png"), "{err}");
    });
    assert!(drawn(vcx, "nt-retry"));

    // Back to the draft: the task and its files.
    click(vcx, "nt-back");
    assert!(drawn(vcx, "nt-composer"));
    assert_eq!(prompt_text(&c, vcx), "Fix the layout");
    assert_eq!(attached(&c, vcx), vec!["clipboard-1.png"]);
    assert!(drawn(vcx, "nt-attachment:clipboard-1.png"));
}
