//! The Phase 3 dialogs: the ⌘K switcher, New worktree, Add project (with
//! folder completion), the workspace dialog and Remove worktree, over the
//! models (a client that never connects); and one live run against the
//! in-process daemon: add a project and create a worktree from the dialogs,
//! then see it in the sidebar.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use civet_client::events::{HostState, HostTarget, RepoKind, TransportChoice};
use civet_client::hosts::ManagerConfig;
use civet_proto::{AgentStatus, ClientId, HostDir, PaneId, WorktreeId};
use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use super::RootView;
use super::new_worktree_dialog::{
    agent_step_kind, branch_for, default_steps, step_error, switched_cmd,
};
use super::remove_worktree_dialog::remove_plan;
use super::sidebar::menus;
use super::sidebar::stubs::TemplateDefaults;
use super::workspace_dialog::add_root;
use crate::app_state::AppState;
use crate::client::Client;
use crate::logic::worktree_view::tests::pane;
use crate::models::layout::{AddProjectRequest, NewWorktreeRequest, WorktreeRef};
use crate::models::prefs::{CreateStep, PrefValues, Prefs, StepKind};
use crate::models::saved_hosts::SavedHosts;
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::{ws_key, wt_key};
use crate::tests::DirConnector;

fn sel(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

/// Host `h` (connected, a daemon with `list_dirs`) with projects `r`
/// (main, a, b; an agent working in a) and `s` (main).
fn seeded(cx: &mut TestAppContext) -> AppState {
    crate::tests::init(cx);
    let state = app(cx);
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.hosts.get_mut("h").unwrap().daemon_version = Some("9.9.9".into());
        s.repos.insert(
            "h".into(),
            vec![repo("r", RepoKind::Git), repo("s", RepoKind::Git)],
        );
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
        p.info.status = AgentStatus::Running;
        s.panes.entry("h".into()).or_default().insert(PaneId(1), p);
        cx.notify();
    });
    state
}

fn open_root(cx: &mut TestAppContext) -> (Entity<RootView>, &mut VisualTestContext) {
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.simulate_resize(size(px(1280.), px(860.)));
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

fn click(vcx: &mut VisualTestContext, s: &str) {
    let b = vcx
        .debug_bounds(sel(s))
        .unwrap_or_else(|| panic!("{s} is not drawn"));
    vcx.simulate_click(b.center(), Modifiers::none());
    draw(vcx);
}

// ── The switcher ────────────────────────────────────────────────────────

#[gpui::test]
fn the_switcher_filters_moves_opens_and_closes(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-k");
    draw(vcx);
    let switcher = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .switcher()
            .cloned()
            .unwrap()
    });
    // Empty query: every worktree, in sidebar order (a few: one flat list).
    vcx.update(|_, cx| {
        let keys = switcher.read(cx).flat_keys(cx);
        assert_eq!(keys.len(), 4);
        assert_eq!(keys[0], ws_key("h", "main"));
    });
    // A query ranks the matches.
    vcx.simulate_input("sideb");
    draw(vcx);
    vcx.update(|_, cx| {
        let s = switcher.read(cx);
        assert_eq!(s.query(cx), "sideb");
        assert_eq!(s.flat_keys(cx), [ws_key("h", "b")]);
    });
    // ↓ wraps on one row; clearing the query shows them all again.
    vcx.simulate_keystrokes("cmd-a backspace");
    draw(vcx);
    vcx.simulate_keystrokes("down down");
    draw(vcx);
    let picked = vcx.update(|_, cx| switcher.read(cx).selected_key(cx).unwrap());
    assert_eq!(picked, ws_key("h", "b"));
    vcx.simulate_keystrokes("up tab");
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(switcher.read(cx).selected_key(cx).unwrap(), picked));
    // ⏎ opens it and closes the switcher.
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        assert_eq!(s.active.as_ref().unwrap().worktree, "b");
        assert!(!state.layout.read(cx).switcher_open);
        assert!(root.read(cx).dialogs().read(cx).switcher().is_none());
    });
    // Escape closes it without opening anything.
    vcx.simulate_keystrokes("cmd-k");
    draw(vcx);
    vcx.simulate_keystrokes("down escape");
    draw(vcx);
    vcx.update(|_, cx| {
        assert!(!state.layout.read(cx).switcher_open);
        assert_eq!(state.store.read(cx).active.as_ref().unwrap().worktree, "b");
    });
}

#[gpui::test]
fn the_switcher_opens_a_clicked_row(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (_root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-k");
    draw(vcx);
    assert!(vcx.debug_bounds("switcher").is_some());
    click(vcx, "sw:1");
    vcx.update(|_, cx| assert_eq!(state.store.read(cx).active.as_ref().unwrap().worktree, "a"));
}

// ── New worktree ────────────────────────────────────────────────────────

#[test]
fn step_helpers_follow_the_ts() {
    let prefs = PrefValues::default();
    let step = |kind, cmd: &str| CreateStep {
        kind,
        cmd: cmd.into(),
    };
    // An agent's default command follows the kind; a typed one stays.
    assert_eq!(
        switched_cmd(&step(StepKind::Agent, "claude"), StepKind::Codex, &prefs),
        prefs.codex_command
    );
    assert_eq!(
        switched_cmd(&step(StepKind::Agent, "claude"), StepKind::Terminal, &prefs),
        ""
    );
    assert_eq!(
        switched_cmd(&step(StepKind::Terminal, ""), StepKind::Agent, &prefs),
        "claude"
    );
    assert_eq!(
        switched_cmd(
            &step(StepKind::Agent, "claude --x"),
            StepKind::Codex,
            &prefs
        ),
        "claude --x"
    );
    assert_eq!(
        agent_step_kind("/usr/bin/codex --full-auto"),
        StepKind::Codex
    );
    assert_eq!(agent_step_kind("claude"), StepKind::Agent);
    // Saved steps win; else the template's agent; else Settings'.
    let mut p = PrefValues::default();
    assert_eq!(
        default_steps(&p, "h", "r", None),
        [step(StepKind::Agent, "claude")]
    );
    let t = TemplateDefaults {
        agent: Some("codex".into()),
        ..Default::default()
    };
    assert_eq!(
        default_steps(&p, "h", "r", Some(&t)),
        [step(StepKind::Codex, "codex")]
    );
    p.create_steps
        .insert(wt_key("h", "r"), vec![step(StepKind::Terminal, "make")]);
    assert_eq!(
        default_steps(&p, "h", "r", Some(&t)),
        [step(StepKind::Terminal, "make")]
    );
    assert!(
        step_error(&[
            step(StepKind::Terminal, "make"),
            step(StepKind::Agent, "claude 'x")
        ])
        .unwrap()
        .starts_with("Step 2: ")
    );
    assert!(
        step_error(&[step(StepKind::Agent, "claude 'x")])
            .unwrap()
            .starts_with("Step 1: ")
    );
    assert_eq!(step_error(&[step(StepKind::Agent, "claude --x")]), None);
}

#[test]
fn a_task_gets_a_generated_branch_past_taken_names() {
    let taken = ["calm-fox".to_owned()].into_iter().collect();
    let branch = |prompt, template, edit| branch_for(prompt, template, edit, "calm-fox", &taken);
    assert_eq!(branch("Fix it", "", None), ("calm-fox-2".into(), true));
    assert_eq!(branch(" ", "", None), (String::new(), false));
    assert_eq!(branch("Fix it", "", Some("mine")), ("mine".into(), true));
    // A template's prefilled prompt is not a task yet.
    let t = "Review the PR:";
    assert_eq!(branch(t, t, None), (String::new(), false));
    assert_eq!(branch("Review the PR: 日本語", t, None).0, "calm-fox-2");
}

fn open_new_worktree<'a>(
    cx: &'a mut TestAppContext,
    repo: Option<&str>,
) -> (
    AppState,
    Entity<RootView>,
    Entity<super::new_worktree_dialog::NewWorktreeDialog>,
    &'a mut VisualTestContext,
) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_new_worktree(
                Some(NewWorktreeRequest {
                    host_id: "h".into(),
                    repo: repo.map(Into::into),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    let d = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .new_worktree()
            .cloned()
            .unwrap()
    });
    (state, root, d, vcx)
}

#[gpui::test]
fn new_worktree_generates_the_branch_once_there_is_a_task(cx: &mut TestAppContext) {
    let (_state, _root, d, vcx) = open_new_worktree(cx, Some("r"));
    assert!(vcx.debug_bounds("new-worktree-dialog").is_some());
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.repo(), "r");
        // No task, no branch: it runs in the main checkout.
        assert_eq!(d.branch(cx).0, "");
        assert_eq!(d.steps().len(), 1);
    });
    // The task field has focus: with a task, a new worktree.
    let auto = vcx.update(|_, cx| d.read(cx).auto_name().to_owned());
    vcx.simulate_input("Fix the flaky test");
    draw(vcx);
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.branch(cx).0, auto);
        assert_eq!(d.branch_input().read(cx).value(), auto.as_str());
        assert!(d.can_submit(cx));
    });
    // Another task keeps the name.
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("feat/sidebar");
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(d.read(cx).branch(cx).0, auto));
    // Picking another project resets it.
    click(vcx, "nw-chip:s");
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.repo(), "s");
        assert_eq!(d.branch(cx).0, "");
    });
}

#[gpui::test]
fn new_worktree_validates_the_typed_branch(cx: &mut TestAppContext) {
    let (_state, _root, d, vcx) = open_new_worktree(cx, Some("r"));
    vcx.simulate_input("Some task");
    draw(vcx);
    vcx.update(|window, cx| {
        let b = d.read(cx).branch_input().clone();
        b.update(cx, |b, cx| b.focus(window, cx));
    });
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("a b");
    draw(vcx);
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.branch(cx).0, "a b");
        assert!(!d.can_submit(cx), "a branch with a space can't be created");
    });
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("ok/name");
    draw(vcx);
    vcx.update(|_, cx| assert!(d.read(cx).can_submit(cx)));
    // ↺ goes back to the generated name.
    click(vcx, "nw-branch-reset");
    vcx.update(|_, cx| assert_eq!(d.read(cx).branch(cx).0, d.read(cx).auto_name()));
}

#[gpui::test]
fn new_worktree_edits_its_steps(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, _root, d, vcx) = open_new_worktree(cx, Some("r"));
    let kinds = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            d.read(cx)
                .steps()
                .into_iter()
                .map(|s| (s.kind, s.cmd))
                .collect::<Vec<_>>()
        })
    };
    let placeholder = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            d.read(cx)
                .prompt_input()
                .read(cx)
                .presentation()
                .placeholder()
                .to_string()
        })
    };
    assert_eq!(kinds(vcx), [(StepKind::Agent, "claude".into())]);
    assert_eq!(placeholder(vcx), "What should Claude do?");
    click(vcx, "nw-step-kind:0:Codex");
    assert_eq!(kinds(vcx), [(StepKind::Codex, "codex".into())]);
    // The task field names the first agent.
    assert_eq!(placeholder(vcx), "What should Codex do?");
    click(vcx, "nw-add-step");
    assert_eq!(
        kinds(vcx),
        [
            (StepKind::Codex, "codex".into()),
            (StepKind::Terminal, String::new())
        ]
    );
    click(vcx, "nw-step-remove:0");
    assert_eq!(kinds(vcx), [(StepKind::Terminal, String::new())]);
    assert_eq!(placeholder(vcx), "What is it for?");
    // "Save as default" saves the steps on create.
    click(vcx, "nw-save");
    vcx.simulate_input("x");
    vcx.update(|window, cx| d.update(cx, |d, cx| d.submit(window, cx)));
    draw(vcx);
    vcx.update(|_, cx| {
        let saved = state.prefs.read(cx).get().create_steps[&wt_key("h", "r")].clone();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].kind, StepKind::Terminal);
    });
}

#[gpui::test]
fn create_calls_the_store_and_shows_its_error(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (state, _root, d, vcx) = open_new_worktree(cx, Some("r"));
    vcx.simulate_input("Do a thing");
    // Enter in the task field creates.
    vcx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(10);
    while vcx.update(|_, cx| d.read(cx).is_busy()) {
        assert!(Instant::now() < deadline, "the create call never returned");
        std::thread::sleep(Duration::from_millis(10));
        draw(vcx);
    }
    vcx.update(|_, cx| {
        // The client never connects: the daemon call fails, the dialog
        // stays open with the error.
        assert!(d.read(cx).error().is_some());
        assert!(state.layout.read(cx).new_worktree.is_some());
    });
    // Escape closes it.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| assert!(state.layout.read(cx).new_worktree.is_none()));
}

// ── Add project ─────────────────────────────────────────────────────────

fn dir(name: &str, git: bool) -> HostDir {
    HostDir {
        name: name.into(),
        git_repo: git,
    }
}

#[gpui::test]
fn add_project_completes_folders(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.simulate_keystrokes("cmd-o");
    draw(vcx);
    let d = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .add_project()
            .cloned()
            .unwrap()
    });
    let input = vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.host_id(), "h", "the default location: the first host");
        d.path_input().clone()
    });
    vcx.update(|_, cx| {
        input.update(cx, |i, _| {
            i.set_listing(
                "~/src/",
                vec![
                    dir("civet", true),
                    dir("cli", false),
                    dir(".hidden", false),
                    dir("docs", false),
                ],
            )
        })
    });
    vcx.simulate_input("~/src/c");
    draw(vcx);
    vcx.update(|_, cx| {
        let i = input.read(cx);
        let names: Vec<_> = i.matches(cx).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["civet", "cli"]);
        assert!(i.is_open(cx));
    });
    assert!(vcx.debug_bounds("folder-list").is_some());
    // ↓↓ then Enter picks `cli`; the path ends in `/`.
    vcx.simulate_keystrokes("down down");
    vcx.update(|_, cx| assert_eq!(input.read(cx).active(), Some(1)));
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    vcx.update(|_, cx| {
        assert_eq!(input.read(cx).value(cx), "~/src/cli/");
        // Picking is not submitting.
        assert!(state.layout.read(cx).add_project.is_some());
    });
    // Tab picks the first; Escape closes the list, not the dialog.
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("~/src/");
    draw(vcx);
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| {
        assert!(!input.read(cx).is_open(cx));
        assert!(state.layout.read(cx).add_project.is_some());
    });
    vcx.simulate_keystrokes("down");
    vcx.update(|_, cx| assert!(input.read(cx).is_open(cx), "↓ brings it back"));
    vcx.simulate_keystrokes("tab");
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(input.read(cx).value(cx), "~/src/civet/"));
    // A click on an option picks it.
    vcx.update(|_, cx| {
        input.update(cx, |i, _| {
            i.set_listing("~/src/civet/", vec![dir("crates", false)])
        })
    });
    vcx.simulate_input("c");
    draw(vcx);
    click(vcx, "folder-option:crates");
    vcx.update(|_, cx| assert_eq!(input.read(cx).value(cx), "~/src/civet/crates/"));
    // Escape twice: the list, then the dialog.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| assert!(state.layout.read(cx).add_project.is_none()));
}

#[gpui::test]
fn add_project_preselects_the_host_and_offers_a_new_one(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_add_project(
                Some(AddProjectRequest {
                    host_id: Some("local".into()),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    let d = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .add_project()
            .cloned()
            .unwrap()
    });
    vcx.update(|_, cx| assert_eq!(d.read(cx).host_id(), "local"));
    // Another location clears the path.
    vcx.simulate_input("~/x");
    vcx.update(|window, cx| d.update(cx, |d, cx| d.pick_location(Some("h".into()), window, cx)));
    draw(vcx);
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.host_id(), "h");
        assert_eq!(d.path_input().read(cx).value(cx), "");
    });
    // "New SSH host…": the connect dialog, then Add project again.
    vcx.update(|window, cx| d.update(cx, |d, cx| d.pick_location(None, window, cx)));
    draw(vcx);
    vcx.update(|_, cx| {
        let l = state.layout.read(cx);
        assert!(l.add_project.is_none() && l.add_project_after_connect && l.show_connect);
    });
}

#[gpui::test]
fn add_project_fields_and_buttons_have_the_ts_heights(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_root, vcx) = open_root(cx);
    // The app's rem (gpui-component's `Root` sets it to kit's 13 px body
    // size); the test window has GPUI's 16 px default.
    vcx.update(|window, cx| {
        window.set_rem_size(kit::theme::text::SM);
        state.layout.update(cx, |l, cx| {
            l.set_add_project(Some(AddProjectRequest { host_id: None }), cx)
        })
    });
    draw(vcx);
    // The folder field is `h-8`; a single-line `Input` ignores `Input::h`
    // and would be gpui-component's 26 px.
    let field = vcx.debug_bounds("folder-path-input").expect("folder field");
    assert_eq!(field.size.height, px(32.));
    // Dialog buttons are Button.tsx's `md` (30 px), not gpui-component's
    // rem-sized 26 px.
    let submit = vcx.debug_bounds("add-project-submit").expect("submit");
    assert_eq!(submit.size.height, px(30.));
}

// ── Remove worktree ─────────────────────────────────────────────────────

#[gpui::test]
fn remove_plans_say_what_is_lost(cx: &mut TestAppContext) {
    let state = seeded(cx);
    cx.update(|cx| {
        let s = state.store.read(cx);
        // An agent at work in `a`.
        let p = remove_plan(s, "h", "a").unwrap();
        assert_eq!(p.title, "Remove a?");
        assert_eq!(
            p.notes[0].text,
            "Deletes the folder /a; the branch a is kept."
        );
        assert!(p.notes[1].bad);
        assert_eq!(
            p.notes[1].text,
            "1 agent session is still working and will be stopped."
        );
        assert_eq!(
            p.notes[2].text,
            "Git refuses if there are uncommitted changes."
        );
        assert!(p.anyway && !p.force);
        // `b`: nothing open; its branch's last segment names it.
        let p = remove_plan(s, "h", "b").unwrap();
        assert_eq!(p.title, "Remove sidebar?");
        assert_eq!(p.notes.len(), 2);
        assert!(!p.anyway && !p.force);
        assert!(remove_plan(s, "h", "nope").is_none());
    });
    state.store.update(cx, |s, _| {
        s.remove_refused
            .insert(ws_key("h", "b"), "contains modified files".into());
        let wts = s.worktrees.get_mut(&wt_key("h", "r")).unwrap();
        wts[0].locked = true;
    });
    cx.update(|cx| {
        let s = state.store.read(cx);
        let p = remove_plan(s, "h", "b").unwrap();
        assert_eq!(p.notes[1].text, "Git refused: contains modified files");
        assert!(p.anyway && p.force);
        let p = remove_plan(s, "h", "main").unwrap();
        assert_eq!(
            p.notes.last().unwrap().text,
            "Locked with git worktree lock."
        );
        assert!(p.force);
    });
}

#[gpui::test]
fn remove_confirm_closes_and_removes_in_the_background(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    let target = WorktreeRef {
        host_id: "h".into(),
        worktree: "b".into(),
    };
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_remove_worktree(Some(target.clone()), cx))
    });
    draw(vcx);
    assert!(vcx.debug_bounds("remove-worktree-dialog").is_some());
    vcx.update(|_, cx| {
        let d = root
            .read(cx)
            .dialogs()
            .read(cx)
            .remove_worktree()
            .cloned()
            .unwrap();
        assert_eq!(d.read(cx).plan(cx).unwrap().title, "Remove sidebar?");
    });
    // Escape cancels.
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| assert!(state.layout.read(cx).remove_worktree.is_none()));
    // Confirm: the dialog closes at once and the row is "Removing…".
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_remove_worktree(Some(target.clone()), cx))
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let d = root
            .read(cx)
            .dialogs()
            .read(cx)
            .remove_worktree()
            .cloned()
            .unwrap();
        d.update(cx, |d, cx| d.run(cx));
    });
    vcx.update(|_, cx| {
        assert!(state.layout.read(cx).remove_worktree.is_none());
        assert!(state.store.read(cx).is_removing("h", "b"));
    });
}

// ── Workspaces ──────────────────────────────────────────────────────────

#[test]
fn a_suggested_root_fills_the_first_empty_row() {
    let rows = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        add_root(&rows(&["", "/b"]), "/a"),
        (rows(&["/a", "/b"]), Some(0))
    );
    assert_eq!(add_root(&rows(&["/a"]), "/b"), (rows(&["/a", "/b"]), None));
    assert_eq!(
        add_root(&rows(&["/a", ""]), ""),
        (rows(&["/a", "", ""]), None)
    );
}

#[gpui::test]
fn the_workspace_dialog_adds_roots_and_needs_a_name(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state
            .floating
            .update(cx, |f, cx| f.open(Some("h".into()), None, cx))
    });
    draw(vcx);
    let d = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .workspace()
            .cloned()
            .unwrap()
    });
    assert!(vcx.debug_bounds("workspace-dialog").is_some());
    vcx.update(|window, cx| {
        d.update(cx, |d, cx| {
            d.add_root("/r", window, cx);
            d.add_root("", window, cx);
            d.add_root("/s", window, cx);
        })
    });
    vcx.update(|_, cx| {
        let d = d.read(cx);
        assert_eq!(d.editing(), None);
        assert_eq!(d.roots(cx), ["/r", "/s"]);
    });
    // No name: Create does nothing.
    vcx.update(|window, cx| d.update(cx, |d, cx| d.submit(window, cx)));
    vcx.update(|_, cx| assert!(state.floating.read(cx).request.is_some()));
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| assert!(state.floating.read(cx).request.is_none()));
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
        // Debounce timers run on the test clock.
        cx.executor().advance_clock(Duration::from_millis(20));
        draw(cx);
    }
}

#[gpui::test]
fn live_add_a_project_and_create_a_worktree_from_the_dialogs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    crate::tests::init(cx);
    let tmp = tempfile::Builder::new()
        .prefix("cvsb")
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
    let mut opts = civetd::daemon::DaemonOptions::new(&state_dir);
    opts.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    opts.port_range = 0..=0;
    opts.shell = Some("/bin/sh".into());
    let _daemon = rt.block_on(civetd::daemon::Daemon::start(opts)).unwrap();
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

    // Connect This Mac.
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

    // Add project (⌘O): the folder field lists the temp dir's folders.
    vcx.simulate_keystrokes("cmd-o");
    draw(vcx);
    let add = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .add_project()
            .cloned()
            .unwrap()
    });
    let input = vcx.update(|_, cx| {
        assert_eq!(add.read(cx).host_id(), "local");
        add.read(cx).path_input().clone()
    });
    let parent = format!("{}/", tmp.path().display());
    vcx.simulate_input(&format!("{parent}de"));
    wait_for(vcx, "the folder listing", |cx| {
        cx.update(|_, cx| !input.read(cx).matches(cx).is_empty())
    });
    vcx.update(|_, cx| {
        let m = input.read(cx).matches(cx);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].name, "demo");
        assert!(m[0].git_repo, "a git repository is marked");
    });
    vcx.simulate_keystrokes("tab");
    draw(vcx);
    vcx.update(|_, cx| assert_eq!(input.read(cx).value(cx), format!("{parent}demo/")));
    // Enter with nothing picked submits.
    vcx.simulate_keystrokes("enter");
    wait_for(vcx, "the project", |cx| {
        cx.update(|_, cx| state.layout.read(cx).add_project.is_none())
    });
    let (repo_id, main) = vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let r = s.repos["local"][0].repo.id.0.clone();
        let main = s.worktrees[&wt_key("local", &r)][0].id.0.clone();
        (r, main)
    });
    // The sidebar shows it, its main worktree selected.
    assert!(
        vcx.debug_bounds(sel(format!("project-head:{repo_id}")))
            .is_some()
    );
    assert!(vcx.debug_bounds(sel(format!("wt:{main}"))).is_some());

    // New worktree (the project's +): that project; no steps; a task.
    click(vcx, &format!("project-new:{repo_id}"));
    let nw = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .new_worktree()
            .cloned()
            .unwrap()
    });
    vcx.update(|_, cx| assert_eq!(nw.read(cx).repo(), repo_id));
    click(vcx, "nw-step-remove:0");
    vcx.update(|window, cx| {
        let p = nw.read(cx).prompt_input().clone();
        p.update(cx, |p, cx| p.focus(window, cx));
    });
    vcx.simulate_input("Add the widget");
    draw(vcx);
    let auto = vcx.update(|_, cx| nw.read(cx).branch(cx).0);
    vcx.simulate_keystrokes("enter");
    wait_for(vcx, "the new worktree", |cx| {
        cx.update(|_, cx| {
            state.layout.read(cx).new_worktree.is_none()
                && state
                    .store
                    .read(cx)
                    .worktrees_of("local")
                    .iter()
                    .any(|w| w.branch.as_deref() == Some(auto.as_str()))
        })
    });
    let new_id = vcx.update(|_, cx| {
        let s = state.store.read(cx);
        let w = s
            .worktrees_of("local")
            .into_iter()
            .find(|w| w.branch.as_deref() == Some(auto.as_str()))
            .unwrap()
            .id
            .0
            .clone();
        assert_eq!(s.active.as_ref().unwrap().worktree, w, "it is selected");
        w
    });
    // Its row is in the sidebar, under the project.
    draw(vcx);
    let row = vcx
        .debug_bounds(sel(format!("wt:{new_id}")))
        .expect("the new row");
    let head = vcx
        .debug_bounds(sel(format!("project-head:{repo_id}")))
        .unwrap();
    assert!(row.top() > head.top());
    drop(rt);
}

#[gpui::test]
fn add_project_and_workspace_close_with_their_x(cx: &mut TestAppContext) {
    let state = seeded(cx);
    let (_root, vcx) = open_root(cx);
    click(vcx, "host-add:h");
    vcx.update(|_, cx| assert!(state.layout.read(cx).add_project.is_some()));
    click(vcx, "add-project-close");
    vcx.update(|_, cx| assert!(state.layout.read(cx).add_project.is_none()));
    vcx.update(|_, cx| {
        menus::run(&menus::MenuAction::NewWorkspace("h".into()), cx);
    });
    draw(vcx);
    vcx.update(|_, cx| assert!(state.floating.read(cx).request.is_some()));
    click(vcx, "workspace-close");
    vcx.update(|_, cx| assert!(state.floating.read(cx).request.is_none()));
}

#[gpui::test]
fn past_conversations_are_filtered_and_resumed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    state.store.update(cx, |s, cx| {
        let mut p = pane(7);
        p.info.worktree = Some(WorktreeId("a".into()));
        (p.info.size.cols, p.info.size.rows) = (0, 0);
        s.panes.entry("h".into()).or_default().insert(PaneId(7), p);
        cx.notify();
    });
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_resume_chat(
                Some(WorktreeRef {
                    host_id: "h".into(),
                    worktree: "a".into(),
                }),
                cx,
            )
        })
    });
    draw(vcx);
    let dialog = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .resume_chat()
            .cloned()
            .unwrap()
    });
    let session = |id: &str, title: &str, pane| civet_proto::ChatSession {
        id: id.into(),
        title: title.into(),
        updated_ms: 1,
        pane,
    };
    dialog.update(vcx, |d, cx| {
        d.loaded(
            Ok(vec![
                session("s1", "Fix the login", None),
                session("s2", "Write the docs", Some(PaneId(7))),
            ]),
            cx,
        )
    });
    draw(vcx);
    assert!(vcx.debug_bounds(sel("resume-1")).is_some());
    vcx.simulate_input("docs");
    draw(vcx);
    assert_eq!(dialog.read_with(vcx, |d, cx| d.shown(cx).len()), 1);
    // A thread has it already: that one shows, and the dialog closes.
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    vcx.update(|_, cx| {
        assert!(state.layout.read(cx).resume_chat.is_none());
        assert_eq!(
            state.store.read(cx).focused_pane(),
            Some(("h".to_owned(), PaneId(7)))
        );
    });
}

#[gpui::test]
fn a_chat_mounts_in_its_tab_and_keeps_its_draft(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = seeded(cx);
    let chat = |id, wt: &str| {
        let mut p = pane(id);
        p.info.worktree = Some(WorktreeId(wt.into()));
        p.info.agent = Some("claude".into());
        (p.info.size.cols, p.info.size.rows) = (0, 0);
        p
    };
    state.store.update(cx, |s, cx| {
        let m = s.panes.get_mut("h").unwrap();
        m.insert(PaneId(7), chat(7, "main"));
        for id in 20..30 {
            let wt = format!("w{id}");
            s.worktrees
                .get_mut(&wt_key("h", "r"))
                .unwrap()
                .push(crate::models::store::tests::wt(&wt, "r", false));
            let m = s.panes.get_mut("h").unwrap();
            m.insert(PaneId(id), chat(id, &wt));
        }
        cx.notify();
    });
    let (root, vcx) = open_root(cx);
    let select = |wt: &str, vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state
                .store
                .update(cx, |s, cx| s.select_worktree("h", wt, cx))
        });
        draw(vcx);
    };
    let ws = vcx.update(|_, cx| root.read(cx).workspace().clone());
    select("main", vcx);
    let view = ws
        .read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).cloned())
        .expect("mounted");
    assert_eq!(ws.read_with(vcx, |w, _| w.pane_views().count()), 0);
    // It has the keys.
    vcx.simulate_input("half a thought");
    let draft = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let v = state.prefs.read(cx).get();
            v.chat_drafts.values().next().cloned()
        })
    };
    assert_eq!(draft(vcx).as_deref(), Some("half a thought"));
    // Another tab and back: the same view.
    select("w20", vcx);
    select("main", vcx);
    let same = ws.read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).cloned());
    assert_eq!(same.as_ref(), Some(&view));
    // Many others later it was dropped; the draft comes back with it.
    for id in 20..30 {
        select(&format!("w{id}"), vcx);
    }
    assert!(ws.read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).is_none()));
    select("main", vcx);
    ws.read_with(vcx, |w, cx| {
        let v = w.chat_view("h", PaneId(7)).unwrap();
        assert_eq!(v.read(cx).draft(cx), "half a thought");
    });
    // With a file it stays: only the text is saved.
    let view = ws
        .read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).cloned())
        .unwrap();
    view.update(vcx, |v, cx| v.attach_files(&["/a/b.txt".into()], cx));
    for id in 20..30 {
        select(&format!("w{id}"), vcx);
    }
    let kept = ws.read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).cloned());
    assert_eq!(kept.as_ref(), Some(&view));
    // Its pane closed: gone, with its draft.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.forget_pane("h", PaneId(7), cx))
    });
    draw(vcx);
    assert!(ws.read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).is_none()));
    assert_eq!(draft(vcx), None);
}

#[gpui::test]
fn a_changed_file_of_a_chat_opens_its_diff_or_itself(cx: &mut TestAppContext) {
    use crate::models::changes::install_git_models;
    use crate::models::changes::tests::{FakeGit, modified, ok, status};
    use crate::models::layout::Layout;
    use crate::models::prefs::RightTab;
    use crate::models::store::Tab;
    use crate::views::chat::ChatEvent;

    cx.executor().allow_parking();
    let state = seeded(cx);
    let git = Rc::new(FakeGit::default());
    git.on_status(|| {
        ok(civet_proto::GitStatusInfo {
            staged: vec![modified("both.rs")],
            unstaged: vec![modified("both.rs")],
            ..status()
        })
    });
    cx.update(|cx| install_git_models(git.clone(), cx));
    state.store.update(cx, |s, cx| {
        let mut p = pane(7);
        p.info.worktree = Some(WorktreeId("main".into()));
        p.info.agent = Some("claude".into());
        (p.info.size.cols, p.info.size.rows) = (0, 0);
        s.panes.get_mut("h").unwrap().insert(PaneId(7), p);
        cx.notify();
    });
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "main", cx))
    });
    draw(vcx);
    let ws = vcx.update(|_, cx| root.read(cx).workspace().clone());
    let view = ws
        .read_with(vcx, |w, _| w.chat_view("h", PaneId(7)).cloned())
        .expect("mounted");
    let open = |path: &str, vcx: &mut VisualTestContext| {
        view.update(vcx, |_, cx| cx.emit(ChatEvent::OpenDiff(path.into())));
        draw(vcx);
        state.store.read_with(vcx, |s, _| {
            let Some(Tab::File(t)) = s.workspaces[&ws_key("h", "main")].active() else {
                panic!("no file tab")
            };
            (t.path.clone(), t.diff.as_ref().map(|d| d.side))
        })
    };
    // What isn't staged yet is the latest.
    let (path, side) = open("both.rs", vcx);
    assert_eq!(path, "both.rs");
    assert_eq!(side, Some(crate::models::store::DiffSide::Unstaged));
    // Committed since: the file.
    assert_eq!(open("gone.rs", vcx), ("gone.rs".into(), None));

    view.update(vcx, |_, cx| cx.emit(ChatEvent::ReviewChanges));
    draw(vcx);
    let tab = state.layout.read_with(vcx, |l: &Layout, _| l.right_tab);
    assert_eq!(tab, RightTab::Changes);
}
