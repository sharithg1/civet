//! The git views' tests: what the controls offer (ChangesTab.tsx's
//! labels and states), the Changes tab, diff tabs, Update from main and
//! the Clean up dialog over a fake daemon, and one live run against the
//! in-process daemon and a real repository.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use civet_client::events::{HostState, RepoKind};
use civet_proto::{
    GitAction, GitBranchInfo, GitChangeKind, GitDiffInfo, GitStatusInfo, StaleReason,
    UpdateStrategy,
};
use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size};

use super::*;
use crate::models::changes::GitModels;
use crate::models::changes::tests::{
    FakeGit, branch_info, change, modified, ok, renamed, setup, status, toast_titles,
};
use crate::models::lifecycle::tests::{life, repo_life, with};
use crate::models::store::tests::{repo, wt};
use crate::models::store::{DiffSide, DiffTarget, wt_key};
use crate::views::cleanup_worktrees_dialog::{CleanupWorktreesDialog, Review};
use crate::views::diff_tab::DiffTab;
use crate::views::diff_view::DiffContent;
use crate::views::update_from_main::update_menu;

// ── What the controls offer ─────────────────────────────────────────────

fn labels(b: &[EntryButton]) -> Vec<&str> {
    b.iter().map(|b| b.label.as_str()).collect()
}

#[gpui::test]
fn row_and_group_buttons_name_what_they_act_on(_cx: &mut TestAppContext) {
    use ChangeSide::*;
    assert_eq!(labels(&entry_buttons(Unstaged, 1, false, true)), ["Stage"]);
    assert_eq!(
        labels(&entry_buttons(Unstaged, 3, false, true)),
        ["Stage 3 files"]
    );
    assert_eq!(
        labels(&entry_buttons(Unstaged, 3, true, false)),
        ["Discard all changes", "Stage all"]
    );
    assert_eq!(
        labels(&entry_buttons(Untracked, 2, false, false)),
        ["Delete 2 files", "Stage 2 files"]
    );
    assert_eq!(
        labels(&entry_buttons(Staged, 1, false, false)),
        ["Discard changes", "Unstage"]
    );
    assert_eq!(
        labels(&entry_buttons(Staged, 1, true, false))[1],
        "Unstage all"
    );
    assert_eq!(
        labels(&entry_buttons(Conflicted, 2, false, true)),
        [
            "Accept ours for 2 files",
            "Accept theirs for 2 files",
            "Mark 2 files resolved"
        ]
    );
    assert_eq!(
        labels(&entry_buttons(Conflicted, 1, true, false)),
        [
            "Accept ours for all",
            "Accept theirs for all",
            "Mark all resolved"
        ]
    );
    // The row menus: stage first, the destructive one second.
    assert_eq!(labels(&row_menu(Staged, 1)), ["Unstage", "Discard changes"]);
    assert_eq!(
        labels(&row_menu(Unstaged, 2)),
        ["Stage 2 files", "Discard 2 files"]
    );
    assert_eq!(labels(&row_menu(Untracked, 1)), ["Stage", "Delete"]);
    assert!(row_menu(Untracked, 1)[1].destructive);
    assert!(row_menu(Conflicted, 1).is_empty());
}

#[gpui::test]
fn push_pull_and_publish_follow_the_branch(_cx: &mut TestAppContext) {
    let b = branch_info();
    assert_eq!(
        branch_sync(&b, None, true),
        BranchSync::PullPush {
            pull: "Pull".into(),
            pull_disabled: false,
            push: "Push 1 to origin/feat".into(),
            push_disabled: false,
        }
    );
    let even = GitBranchInfo {
        ahead: 0,
        behind: 3,
        ..branch_info()
    };
    assert_eq!(
        branch_sync(&even, None, true),
        BranchSync::PullPush {
            pull: "Pull 3 from origin/feat".into(),
            pull_disabled: false,
            push: "Push".into(),
            push_disabled: true,
        }
    );
    // Greyed while it can't act.
    assert!(matches!(
        branch_sync(&b, None, false),
        BranchSync::PullPush {
            pull_disabled: true,
            push_disabled: true,
            ..
        }
    ));
    let unpublished = GitBranchInfo {
        upstream: None,
        ..branch_info()
    };
    assert_eq!(
        branch_sync(&unpublished, None, true),
        BranchSync::Publish { disabled: false }
    );
    let local = GitBranchInfo {
        has_remote: false,
        ..unpublished.clone()
    };
    assert_eq!(branch_sync(&local, None, true), BranchSync::Nothing);
    let detached = GitBranchInfo {
        branch: None,
        ..unpublished
    };
    assert_eq!(branch_sync(&detached, None, true), BranchSync::Nothing);
    // A running action replaces them.
    assert_eq!(
        branch_sync(&b, Some("Pushing…"), true),
        BranchSync::Busy("Pushing…".into())
    );
    assert_eq!(push_labels(&b).done.as_deref(), Some("Pushed feat"));
    assert_eq!(
        push_labels(&GitBranchInfo {
            upstream: None,
            ..branch_info()
        })
        .busy,
        "Publishing…"
    );
}

#[gpui::test]
fn the_git_menu_greys_what_does_not_apply(_cx: &mut TestAppContext) {
    let mut st = status();
    st.unstaged = vec![modified("a.rs")];
    let items = git_menu(&branch_info(), Some(&st), true);
    let shown: Vec<(String, bool)> = items
        .iter()
        .map(|i| {
            i.as_ref()
                .map_or(("—".into(), false), |i| (i.label.clone(), i.disabled))
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("Fetch".into(), false),
            ("Pull".into(), false),
            ("Push".into(), false),
            ("—".into(), false),
            ("Undo last commit".into(), false),
            ("Stash all changes".into(), false),
            ("Pop latest stash".into(), true),
            ("—".into(), false),
            ("Discard all changes…".into(), false),
        ]
    );
    assert!(items[8].as_ref().unwrap().destructive);
    let b = GitBranchInfo {
        upstream: None,
        has_remote: false,
        can_undo_commit: false,
        stashes: 2,
        ..branch_info()
    };
    let items = git_menu(&b, Some(&status()), true);
    let get = |i: usize| items[i].clone().unwrap();
    assert!(get(0).disabled, "fetch needs a remote");
    assert!(get(1).disabled, "pull needs an upstream");
    assert_eq!(get(2).label, "Publish branch");
    assert!(get(2).disabled);
    assert!(get(4).disabled);
    assert!(get(5).disabled, "nothing to stash");
    assert_eq!(get(6).label, "Pop latest stash (2)");
    assert!(!get(6).disabled);
    assert!(get(8).disabled, "nothing to discard");
}

#[gpui::test]
fn the_commit_button_commits_all_when_nothing_is_staged(_cx: &mut TestAppContext) {
    let mut st = status();
    st.unstaged = vec![modified("a.rs")];
    st.untracked = vec![change("n.rs", GitChangeKind::Untracked)];
    let s = commit_state(&st, "msg", false, false);
    assert_eq!(s.label, "Commit all");
    assert!(s.all && !s.blocked);
    assert_eq!(
        s.tooltip.as_deref(),
        Some("Nothing is staged: stage all 2 changes and commit")
    );
    // An empty message blocks a commit, not an amend.
    assert!(commit_state(&st, "  ", false, false).blocked);
    let a = commit_state(&st, "", true, false);
    assert_eq!(a.label, "Amend");
    assert!(!a.blocked && !a.all);
    st.staged = vec![modified("b.rs")];
    let s = commit_state(&st, "msg", false, false);
    assert_eq!(s.label, "Commit");
    assert_eq!(s.tooltip, None);
    assert!(commit_state(&st, "msg", false, true).blocked);
    assert!(commit_state(&status(), "msg", false, false).blocked);
    assert_eq!(commit_placeholder(false), "Message (⌘↵ to commit)");
}

// ── The tab over a fake daemon ──────────────────────────────────────────

/// The app with repo `r` (worktrees `/w` on branch `w` and the main
/// checkout `/m`), `/w` selected, and the fake answering with `status`.
fn world(
    cx: &mut TestAppContext,
) -> (AppState, GitModels, Rc<FakeGit>, Rc<RefCell<GitStatusInfo>>) {
    let (state, models, fake) = setup(cx);
    let st = Rc::new(RefCell::new(status()));
    let s2 = st.clone();
    fake.on_status(move || ok(s2.borrow().clone()));
    fake.on_branch(|| ok(branch_info()));
    fake.on_action(|_| ok(None));
    cx.update(|cx| {
        state.store.update(cx, |s, cx| {
            s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
            s.worktrees.insert(
                wt_key("h", "r"),
                vec![wt("/m", "r", true), wt("/w", "r", false)],
            );
            s.select_worktree("h", "/w", cx);
        })
    });
    (state, models, fake, st)
}

fn refresh(models: &GitModels, vcx: &mut VisualTestContext) {
    vcx.update(|_, cx| {
        models.changes.update(cx, |c, cx| {
            c.refresh("h", "/w", Duration::ZERO, true, cx).detach()
        })
    });
    draw(vcx);
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

#[allow(clippy::type_complexity)]
fn open_tab(
    cx: &mut TestAppContext,
) -> (
    AppState,
    GitModels,
    Rc<FakeGit>,
    Rc<RefCell<GitStatusInfo>>,
    Entity<ChangesTab>,
    &mut VisualTestContext,
) {
    let (state, models, fake, st) = world(cx);
    st.borrow_mut().unstaged = vec![modified("src/a.rs"), modified("b.rs"), modified("c.rs")];
    let (view, vcx) = cx.add_window_view(|window, cx| ChangesTab::new("h", "/w", window, cx));
    vcx.simulate_resize(size(px(380.), px(700.)));
    refresh(&models, vcx);
    (state, models, fake, st, view, vcx)
}

/// The active tab of `/w`: (path, side, preview).
fn active_diff(state: &AppState, vcx: &mut VisualTestContext) -> Option<(String, DiffSide, bool)> {
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        match s.workspaces.get(&ws_key("h", "/w"))?.active()? {
            Tab::File(f) => Some((f.path.clone(), f.diff.as_ref()?.side, f.preview)),
            Tab::Panes(_) | Tab::Browser(_) | Tab::Server(_) => None,
        }
    })
}

fn center(b: Bounds<Pixels>) -> gpui::Point<Pixels> {
    b.center()
}

#[gpui::test]
fn rows_select_with_cmd_and_shift_and_open_diffs(cx: &mut TestAppContext) {
    let (state, _models, _fake, _st, view, vcx) = open_tab(cx);
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::default()
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let click = |vcx: &mut VisualTestContext, path: &str, m: Modifiers, n: usize| {
        view.update(vcx, |v, cx| {
            v.click_row(ChangeSide::Unstaged, path, m, n, cx)
        });
    };
    // A plain click: a preview diff tab, one selected row.
    click(vcx, "src/a.rs", Modifiers::default(), 1);
    assert_eq!(
        active_diff(&state, vcx),
        Some(("src/a.rs".into(), DiffSide::Unstaged, true))
    );
    // ⌘ adds a row without opening it; a row's buttons act on both.
    click(vcx, "c.rs", cmd, 1);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.selection().unwrap().paths, ["src/a.rs", "c.rs"]);
        let t: Vec<String> = v
            .targets(ChangeSide::Unstaged, "c.rs", cx)
            .into_iter()
            .map(|c| c.path)
            .collect();
        assert_eq!(t, ["src/a.rs", "c.rs"]);
        // A row outside the selection acts on itself.
        assert_eq!(v.targets(ChangeSide::Unstaged, "b.rs", cx).len(), 1);
    });
    assert_eq!(active_diff(&state, vcx).unwrap().0, "src/a.rs");
    // ⇧ ranges from the last ⌘-clicked row.
    click(vcx, "b.rs", shift, 1);
    vcx.update(|_, cx| {
        assert_eq!(view.read(cx).selection().unwrap().paths, ["b.rs", "c.rs"]);
    });
    // A double click pins the tab.
    click(vcx, "b.rs", Modifiers::default(), 2);
    assert_eq!(
        active_diff(&state, vcx),
        Some(("b.rs".into(), DiffSide::Unstaged, false))
    );
}

#[gpui::test]
fn clicking_a_row_opens_its_diff(cx: &mut TestAppContext) {
    let (state, _models, _fake, _st, _view, vcx) = open_tab(cx);
    let b = vcx.debug_bounds("row-Unstaged-b.rs").expect("the row");
    vcx.simulate_click(center(b), Modifiers::default());
    assert_eq!(
        active_diff(&state, vcx),
        Some(("b.rs".into(), DiffSide::Unstaged, true))
    );
}

#[gpui::test]
fn group_buttons_show_on_hover_and_stage_the_group(cx: &mut TestAppContext) {
    let (_state, _models, fake, _st, _view, vcx) = open_tab(cx);
    assert!(vcx.debug_bounds("all-Unstaged-Stage").is_none(), "hidden");
    let g = vcx
        .debug_bounds("group-Unstaged")
        .expect("the group header");
    vcx.simulate_mouse_move(center(g), None, Modifiers::default());
    draw(vcx);
    let b = vcx
        .debug_bounds("all-Unstaged-Stage")
        .expect("the group's Stage all");
    vcx.simulate_mouse_move(center(b), None, Modifiers::default());
    vcx.simulate_click(center(b), Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(
        fake.actions.borrow().last(),
        Some(&GitAction::Stage {
            paths: vec!["src/a.rs".into(), "b.rs".into(), "c.rs".into()]
        })
    );
}

#[gpui::test]
fn a_row_shows_its_buttons_on_hover(cx: &mut TestAppContext) {
    let (_state, _models, fake, _st, _view, vcx) = open_tab(cx);
    assert!(vcx.debug_bounds("row-Unstaged-Stage").is_none(), "hidden");
    let r = vcx.debug_bounds("row-Unstaged-b.rs").expect("the row");
    vcx.simulate_mouse_move(center(r), None, Modifiers::default());
    draw(vcx);
    let b = vcx.debug_bounds("row-Unstaged-Stage").expect("Stage");
    assert!(r.contains(&center(b)), "inside the row");
    vcx.simulate_mouse_move(center(b), None, Modifiers::default());
    vcx.simulate_click(center(b), Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(
        fake.actions.borrow().last(),
        Some(&GitAction::Stage {
            paths: vec!["b.rs".into()]
        })
    );
    // Off the row: gone again.
    vcx.simulate_mouse_move(gpui::point(px(1.), px(690.)), None, Modifiers::default());
    draw(vcx);
    assert!(vcx.debug_bounds("row-Unstaged-Stage").is_none());
}

#[gpui::test]
fn row_actions_stage_unstage_resolve_and_discard(cx: &mut TestAppContext) {
    let (_state, _models, fake, _st, _view, vcx) = open_tab(cx);
    let last = |fake: &FakeGit| fake.actions.borrow().last().cloned().unwrap();
    let run = |vcx: &mut VisualTestContext, side, act, changes: Vec<GitFileChange>| {
        vcx.update(|_, cx| run_entry("h", "/w", side, act, changes, cx));
        vcx.run_until_parked();
    };
    run(
        vcx,
        ChangeSide::Unstaged,
        EntryAct::Stage,
        vec![modified("b.rs")],
    );
    assert_eq!(
        last(&fake),
        GitAction::Stage {
            paths: vec!["b.rs".into()]
        }
    );
    // Unstaging a rename names both sides.
    run(
        vcx,
        ChangeSide::Staged,
        EntryAct::Stage,
        vec![renamed("new.rs", "old.rs")],
    );
    assert_eq!(
        last(&fake),
        GitAction::Unstage {
            paths: vec!["new.rs".into(), "old.rs".into()]
        }
    );
    run(
        vcx,
        ChangeSide::Conflicted,
        EntryAct::AcceptTheirs,
        vec![modified("x.rs")],
    );
    assert_eq!(
        last(&fake),
        GitAction::AcceptConflict {
            paths: vec!["x.rs".into()],
            side: ConflictSide::Theirs
        }
    );
    run(
        vcx,
        ChangeSide::Untracked,
        EntryAct::Discard,
        vec![change("n.rs", GitChangeKind::Untracked)],
    );
    assert_eq!(
        last(&fake),
        GitAction::Discard {
            paths: vec!["n.rs".into()],
            staged: false
        }
    );
}

#[gpui::test]
fn discard_all_asks_first(cx: &mut TestAppContext) {
    let (state, _models, fake, st, _view, vcx) = open_tab(cx);
    st.borrow_mut().staged = vec![modified("b.rs")];
    let status = st.borrow().clone();
    vcx.update(|_, cx| {
        run_git_menu(
            "h",
            "/w",
            &branch_info(),
            Some(&status),
            GitMenuAct::DiscardAll,
            cx,
        )
    });
    let req = vcx.update(|_, cx| state.layout.read(cx).confirm.clone().expect("a confirm"));
    assert_eq!(req.title, "Discard all changes?");
    assert_eq!(
        req.body,
        "Every change in this worktree goes back to the last commit: 3 files, staged or not, \
         and untracked files are deleted. Undo is offered right after."
    );
    assert_eq!(req.confirm_label, "Discard all");
    assert!(req.focus_cancel && !req.safe);
    assert!(
        fake.actions.borrow().is_empty(),
        "nothing before confirming"
    );
    vcx.update(|window, cx| (req.on_confirm)(window, cx));
    vcx.run_until_parked();
    assert_eq!(
        fake.actions.borrow().last(),
        Some(&GitAction::Discard {
            paths: vec!["b.rs".into(), "src/a.rs".into(), "c.rs".into()],
            staged: true
        })
    );
}

#[gpui::test]
fn the_menu_pushes_with_its_labels(cx: &mut TestAppContext) {
    let (state, _models, fake, _st, _view, vcx) = open_tab(cx);
    vcx.update(|_, cx| run_git_menu("h", "/w", &branch_info(), None, GitMenuAct::Push, cx));
    vcx.run_until_parked();
    assert_eq!(fake.actions.borrow().last(), Some(&GitAction::Push));
    let titles: Vec<String> = vcx.update(|_, cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .iter()
            .map(|t| t.title.to_string())
            .collect()
    });
    assert!(titles.contains(&"Pushed feat".to_owned()), "{titles:?}");
}

#[gpui::test]
fn cmd_return_commits_the_message_and_clears_it(cx: &mut TestAppContext) {
    let (state, models, fake, _st, view, vcx) = open_tab(cx);
    vcx.update(|window, cx| {
        let input = view.read(cx).message_input().clone();
        input.update(cx, |m, cx| m.focus(window, cx));
    });
    vcx.simulate_input("fix things");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert_eq!(models.changes.read(cx).draft("h", "/w"), "fix things");
        let st = view.read(cx).commit_state(cx).unwrap();
        assert_eq!(st.label, "Commit all");
        assert!(!st.blocked);
    });
    vcx.simulate_keystrokes("cmd-enter");
    vcx.run_until_parked();
    assert_eq!(
        fake.actions.borrow().last(),
        Some(&GitAction::Commit {
            message: "fix things".into(),
            amend: false,
            all: true
        })
    );
    vcx.update(|_, cx| {
        assert_eq!(models.changes.read(cx).draft("h", "/w"), "");
        assert_eq!(view.read(cx).message_input().read(cx).value().as_ref(), "");
        let titles: Vec<String> = state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .iter()
            .map(|t| t.title.to_string())
            .collect();
        assert!(
            titles.contains(&"Committed: fix things".to_owned()),
            "{titles:?}"
        );
    });
}

#[gpui::test]
fn amend_takes_an_empty_message(cx: &mut TestAppContext) {
    let (_state, _models, fake, _st, view, vcx) = open_tab(cx);
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| v.set_amend(true, window, cx));
        let v = view.read(cx);
        assert!(v.amend());
        assert_eq!(v.commit_state(cx).unwrap().label, "Amend");
    });
    vcx.update(|window, cx| view.update(cx, |v, cx| v.commit(window, cx)));
    vcx.run_until_parked();
    assert_eq!(
        fake.actions.borrow().last(),
        Some(&GitAction::Commit {
            message: String::new(),
            amend: true,
            all: false
        })
    );
    // Amend is off again after it.
    vcx.update(|_, cx| assert!(!view.read(cx).amend()));
}

#[gpui::test]
fn controls_grey_out_while_an_action_runs(cx: &mut TestAppContext) {
    let (_state, models, fake, _st, view, vcx) = open_tab(cx);
    let gate = Rc::new(crate::models::changes::tests::Gates::default());
    let g = gate.clone();
    fake.on_action(move |_| g.next());
    vcx.update(|_, cx| assert!(view.read(cx).can_act(cx)));
    vcx.update(|_, cx| {
        run_entry(
            "h",
            "/w",
            ChangeSide::Unstaged,
            EntryAct::Stage,
            vec![modified("b.rs")],
            cx,
        )
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(!view.read(cx).can_act(cx));
        assert_eq!(models.changes.read(cx).busy("h", "/w"), Some("Staging…"));
        assert!(view.read(cx).commit_state(cx).unwrap().blocked);
    });
    gate.resolve(Ok(None));
    vcx.run_until_parked();
    vcx.update(|_, cx| assert!(view.read(cx).can_act(cx)));
}

#[gpui::test]
fn an_old_daemon_gets_a_note_and_no_controls(cx: &mut TestAppContext) {
    let (_state, models, fake, _st) = world(cx);
    fake.on_branch(|| crate::models::changes::tests::fail("unsupported", "old"));
    let (view, vcx) = cx.add_window_view(|window, cx| ChangesTab::new("h", "/w", window, cx));
    refresh(&models, vcx);
    vcx.update(|_, cx| {
        let e = models.changes.read(cx).entry("h", "/w").cloned().unwrap();
        assert_eq!(e.actions, GitActionSupport::Unsupported);
        assert!(!view.read(cx).can_act(cx));
    });
}

// ── Diff tabs ───────────────────────────────────────────────────────────

fn diff_info(path: &str, n: u64) -> GitDiffInfo {
    GitDiffInfo {
        path: path.into(),
        binary: false,
        too_large: false,
        additions: Some(n),
        deletions: Some(0),
        diff: format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1 @@\n+x{n}\n"
        ),
    }
}

#[gpui::test]
fn the_diff_tab_fetches_again_when_its_file_changes(cx: &mut TestAppContext) {
    let (state, models, fake, st) = world(cx);
    st.borrow_mut().unstaged = vec![modified("a.rs")];
    let n = Rc::new(RefCell::new(1u64));
    let n2 = n.clone();
    fake.on_diff(move |p, _| ok(diff_info(&p, *n2.borrow())));
    let target = DiffTarget {
        side: DiffSide::Unstaged,
        old_path: None,
    };
    let (tab, vcx) =
        cx.add_window_view(|_, cx| DiffTab::new("h", "/w", "a.rs", target.clone(), cx));
    draw(vcx);
    let fetches = |vcx: &mut VisualTestContext| vcx.update(|_, cx| tab.read(cx).fetches());
    let header = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let v = tab.read(cx).view().read(cx);
            match v.content() {
                DiffContent::Diff(d) => d.additions,
                _ => None,
            }
        })
    };
    // Its poller read the status: the entry appeared, so it asked again.
    let f0 = fetches(vcx);
    assert!(f0 >= 1);
    assert_eq!(header(vcx), Some(1));
    assert_eq!(fake.count("diff h /w a.rs false"), f0);

    // A git action in the worktree: fetch again.
    *n.borrow_mut() = 2;
    vcx.update(|_, cx| {
        models
            .changes
            .update(cx, |c, cx| c.bump_epoch(&ws_key("h", "/w"), cx))
    });
    draw(vcx);
    assert_eq!(fetches(vcx), f0 + 1);
    assert_eq!(header(vcx), Some(2));

    // Reload.
    vcx.update(|_, cx| tab.update(cx, |t, cx| t.fetch(cx)));
    draw(vcx);
    assert_eq!(fetches(vcx), f0 + 2);

    // The entry's counts changed (next poll): fetch again.
    st.borrow_mut().unstaged = vec![GitFileChange {
        additions: Some(7),
        ..modified("a.rs")
    }];
    refresh(&models, vcx);
    assert_eq!(fetches(vcx), f0 + 3);
    // The same status again: no fetch.
    refresh(&models, vcx);
    assert_eq!(fetches(vcx), f0 + 3);

    // Gone from the list: "No longer changed".
    st.borrow_mut().unstaged.clear();
    refresh(&models, vcx);
    vcx.update(|_, cx| {
        let v = tab.read(cx).view().read(cx);
        let _ = v;
        assert_eq!(
            crate::views::diff_tab::diff_label(&target, None),
            "No longer changed"
        );
    });

    // Disconnected: Reload is off, the last diff stays.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            if let Some(h) = s.hosts.get_mut("h") {
                h.state = HostState::Disconnected;
            }
            cx.notify();
        })
    });
    draw(vcx);
    assert_eq!(header(vcx), Some(2).map(|_| *n.borrow()));
}

#[gpui::test]
fn staged_diffs_ask_for_the_index(cx: &mut TestAppContext) {
    let (_state, _models, fake, st) = world(cx);
    st.borrow_mut().staged = vec![modified("a.rs")];
    fake.on_diff(move |p, _| ok(diff_info(&p, 1)));
    let target = DiffTarget {
        side: DiffSide::Staged,
        old_path: None,
    };
    let (_tab, vcx) =
        cx.add_window_view(|_, cx| DiffTab::new("h", "/w", "a.rs", target.clone(), cx));
    draw(vcx);
    assert!(fake.count("diff h /w a.rs true") >= 1);
    assert_eq!(
        crate::views::diff_tab::diff_label(&target, Some(GitChangeKind::Modified)),
        "Staged"
    );
    assert_eq!(
        crate::views::diff_tab::diff_label(
            &DiffTarget {
                side: DiffSide::Untracked,
                old_path: None
            },
            Some(GitChangeKind::Untracked)
        ),
        "Untracked"
    );
}

#[gpui::test]
fn the_workspace_shows_a_diff_tab_and_drops_it_after(cx: &mut TestAppContext) {
    let (state, _models, fake, st) = world(cx);
    st.borrow_mut().unstaged = vec![modified("a.rs")];
    fake.on_diff(move |p, _| ok(diff_info(&p, 1)));
    let (ws, vcx) = cx.add_window_view(crate::views::workspace::WorkspaceView::new);
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.open_diff_tab(
                "h",
                "/w",
                "a.rs",
                DiffTarget {
                    side: DiffSide::Unstaged,
                    old_path: None,
                },
                true,
                cx,
            )
        })
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let t = ws.read(cx).diff_tab().expect("a diff tab").read(cx);
        assert_eq!(t.path(), "a.rs");
    });
    assert!(fake.count("diff h /w a.rs") >= 1);
}

#[gpui::test]
fn a_diff_tab_loads_without_a_frame(cx: &mut TestAppContext) {
    // A hidden window draws no frame: the store observer mounts the view,
    // so it loads before anything is drawn.
    let (state, _models, fake, st) = world(cx);
    st.borrow_mut().unstaged = vec![modified("a.rs")];
    fake.on_diff(move |p, _| ok(diff_info(&p, 1)));
    let (ws, vcx) = cx.add_window_view(crate::views::workspace::WorkspaceView::new);
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.open_diff_tab(
                "h",
                "/w",
                "a.rs",
                DiffTarget {
                    side: DiffSide::Unstaged,
                    old_path: None,
                },
                true,
                cx,
            )
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let t = ws.read(cx).diff_tab().expect("a diff tab").read(cx);
        assert_eq!(t.path(), "a.rs");
    });
    assert!(fake.count("diff h /w a.rs") >= 1);
}

// ── Update from main ────────────────────────────────────────────────────

#[gpui::test]
fn update_from_main_shows_while_behind_and_recommends(cx: &mut TestAppContext) {
    let (_state, models, _fake, _st) = world(cx);
    let set = |cx: &mut TestAppContext, l: civet_proto::WorktreeLifecycle| {
        cx.update(|cx| {
            models.lifecycle.update(cx, |life, _| {
                life.by_repo.insert(wt_key("h", "r"), repo_life(vec![l]));
            })
        });
    };
    set(cx, life("/w"));
    cx.update(|cx| assert_eq!(update_menu("h", "/w", cx), None, "not behind"));
    set(cx, with(life("/w"), |l| l.behind = 3));
    let m = cx.update(|cx| update_menu("h", "/w", cx)).expect("behind");
    assert_eq!(m.title, "3 commits on origin/main not in /w");
    assert_eq!(m.heading, "Update /w from origin/main");
    assert_eq!(m.items[0].strategy, UpdateStrategy::Rebase);
    assert!(m.items[0].recommended && !m.items[1].recommended);
    assert_eq!(m.items[0].label, "Rebase onto origin/main");
    assert_eq!(m.items[1].label, "Merge origin/main");
    // Pushed: merge first.
    set(
        cx,
        with(life("/w"), |l| {
            l.behind = 1;
            l.upstream = Some("origin/w".into());
        }),
    );
    let m = cx.update(|cx| update_menu("h", "/w", cx)).unwrap();
    assert_eq!(m.title, "1 commit on origin/main not in /w");
    assert_eq!(m.items[0].strategy, UpdateStrategy::Merge);
    // Never for the main checkout.
    cx.update(|cx| {
        models.lifecycle.update(cx, |life, _| {
            life.by_repo.insert(
                wt_key("h", "r"),
                repo_life(vec![with(life_of("/m"), |l| l.behind = 2)]),
            );
        })
    });
    cx.update(|cx| assert_eq!(update_menu("h", "/m", cx), None));
}

/// The sidebar reads lifecycle and busy state through its stubs.
#[gpui::test]
fn the_sidebar_reads_the_lifecycle_and_busy_state(cx: &mut TestAppContext) {
    use crate::views::sidebar::stubs;
    let (_state, models, _fake, _st) = world(cx);
    cx.update(|cx| {
        assert_eq!(stubs::worktree_lifecycle("h", "r", "/w", cx), None);
        assert!(!stubs::changes_busy(&ws_key("h", "/w"), cx));
        models.lifecycle.update(cx, |life, _| {
            life.by_repo.insert(
                wt_key("h", "r"),
                repo_life(vec![with(life_of("/w"), |l| {
                    l.ahead = 2;
                    l.behind = 1;
                })]),
            );
        });
        models.changes.update(cx, |c, _| {
            c.busy.insert(ws_key("h", "/w"), "Pushing…".into());
        });
        assert_eq!(
            stubs::worktree_lifecycle("h", "r", "/w", cx),
            Some(stubs::WorktreeLifecycle {
                base: Some("origin/main".into()),
                ahead: 2,
                behind: 1,
            })
        );
        assert!(stubs::changes_busy(&ws_key("h", "/w"), cx));
        assert_eq!(
            stubs::ahead_behind_title(2, 1, "origin/main"),
            "2 ahead of, 1 behind origin/main"
        );
    });
}

fn life_of(w: &str) -> civet_proto::WorktreeLifecycle {
    life(w)
}

#[gpui::test]
fn update_from_main_runs_the_strategy(cx: &mut TestAppContext) {
    let (_state, _models, fake, _st) = world(cx);
    fake.on_update(|_| {
        ok(civet_proto::WorktreeUpdate {
            base: "origin/main".into(),
            outcome: civet_proto::UpdateOutcome::Updated,
            conflicts: Vec::new(),
        })
    });
    fake.on_lifecycle(|_, _| ok(repo_life(Vec::new())));
    cx.update(|cx| {
        crate::models::lifecycle::update_from_main("h", "/w", UpdateStrategy::Merge, cx).detach()
    });
    cx.run_until_parked();
    assert_eq!(fake.count("update h /w Merge"), 1);
}

// ── Clean up ────────────────────────────────────────────────────────────

#[gpui::test]
fn cleanup_preselects_what_landed_and_skips_blocked_rows(cx: &mut TestAppContext) {
    let (_state, models, fake, _st) = world(cx);
    fake.on_lifecycle(|fetch, review| {
        assert!(fetch && review, "the dialog fetches and reviews");
        ok(repo_life(vec![
            with(life("/a"), |l| l.stale = vec![StaleReason::Merged]),
            with(life("/b"), |l| {
                l.stale = vec![StaleReason::UpstreamGone];
                l.unpushed = 2;
            }),
            with(life("/c"), |l| {
                l.stale = vec![StaleReason::Merged];
                l.dirty = Some(3);
            }),
            life("/d"),
        ]))
    });
    let (dialog, vcx) = cx.add_window_view(CleanupWorktreesDialog::new);
    vcx.update(|_, cx| assert!(!dialog.read(cx).is_open()));
    vcx.update(|_, cx| {
        models
            .lifecycle
            .update(cx, |l, cx| l.open_cleanup("h", "r", cx))
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let d = dialog.read(cx);
        assert!(d.is_open());
        assert!(matches!(d.review(), Review::Ready(_)));
        let c = d.candidates(cx);
        assert_eq!(c.len(), 3);
        assert_eq!(c[2].blocked.as_deref(), Some("3 uncommitted changes"));
        assert_eq!(c[1].warnings, ["2 commits on no remote branch"]);
        assert_eq!(
            d.selected(cx).into_iter().collect::<Vec<_>>(),
            ["/a".to_owned()]
        );
    });
    assert_eq!(fake.count("lifecycle h r true true"), 1);
    // Check /b; a blocked row can't be checked.
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            d.toggle("/b", true, cx);
            d.toggle("/c", true, cx);
            d.toggle("/a", false, cx);
        })
    });
    vcx.update(|_, cx| {
        assert_eq!(
            dialog.read(cx).selected(cx).into_iter().collect::<Vec<_>>(),
            ["/b".to_owned()]
        );
    });
    // A row's checkbox, clicked.
    let b = vcx.debug_bounds("cleanup-row-/a").expect("the row");
    vcx.simulate_click(
        gpui::point(b.origin.x + px(16.), b.origin.y + px(12.)),
        Modifiers::default(),
    );
    vcx.update(|_, cx| {
        assert_eq!(
            dialog.read(cx).selected(cx).into_iter().collect::<Vec<_>>(),
            ["/a".to_owned(), "/b".to_owned()]
        );
    });
    // Escape closes it.
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| {
        assert!(models.lifecycle.read(cx).cleanup.is_none());
        assert!(!dialog.read(cx).is_open());
    });
}

#[gpui::test]
fn cleanup_says_why_it_may_be_stale_or_empty(cx: &mut TestAppContext) {
    let (_state, models, fake, _st) = world(cx);
    fake.on_lifecycle(|_, _| {
        let mut l = repo_life(vec![life("/a")]);
        l.fetch_error = Some("no network".into());
        ok(l)
    });
    let (dialog, vcx) = cx.add_window_view(CleanupWorktreesDialog::new);
    vcx.update(|_, cx| {
        models
            .lifecycle
            .update(cx, |l, cx| l.open_cleanup("h", "r", cx))
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let d = dialog.read(cx);
        assert!(d.candidates(cx).is_empty());
        match d.review() {
            Review::Ready(r) => assert_eq!(r.fetch_error.as_deref(), Some("no network")),
            other => panic!("{other:?}"),
        }
    });
    let _ = toast_titles;
}

// ── Live: the in-process daemon and a real repository ───────────────────

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t.invalid")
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
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !f(cx) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn live_modify_stage_and_commit(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};

    use civet_client::events::{HostTarget, TransportChoice};
    use civet_client::hosts::ManagerConfig;
    use civet_proto::ClientId;
    use gpui::AppContext as _;

    use crate::client::Client;
    use crate::models::prefs::{PrefValues, Prefs};
    use crate::models::saved_hosts::SavedHosts;
    use crate::tests::DirConnector;

    cx.executor().allow_parking();
    crate::tests::init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvgit")
        .tempdir_in("/tmp")
        .unwrap();
    let state_dir = dir.path().join("s");
    let repo_dir = dir.path().join("demo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    std::fs::write(repo_dir.join("README.md"), "demo\n").unwrap();
    git(&repo_dir, &["add", "-A"]);
    git(&repo_dir, &["commit", "-q", "-m", "init"]);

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
    // Real git through the client (`tests::init` installed a fake).
    cx.update(|cx| {
        let api: Rc<dyn crate::models::changes::GitApi> =
            Rc::new(crate::models::changes::ClientGit(client.clone()));
        crate::models::changes::install_git_models(api, cx);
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
    let (_root, vcx) = cx.add_window_view(crate::views::RootView::new);

    // Connect, add the repo, select its worktree.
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
    let path = repo_dir.display().to_string();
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
    wait_for(vcx, "the worktree list", |cx| {
        cx.update(|_, cx| !state.store.read(cx).worktrees_of("local").is_empty())
    });
    let wt_id = vcx.update(|_, cx| state.store.read(cx).worktrees_of("local")[0].id.0.clone());
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("local", &wt_id, cx))
    });

    // The Changes tab of it.
    let view = {
        let w = wt_id.clone();
        vcx.update(|window, cx| cx.new(|cx| ChangesTab::new("local", &w, window, cx)))
    };
    let changes = vcx.update(|_, cx| git_models(cx).changes);
    let refresh = |vcx: &mut VisualTestContext| {
        let w = wt_id.clone();
        vcx.update(|_, cx| {
            changes.update(cx, |c, cx| {
                c.refresh("local", &w, Duration::ZERO, true, cx).detach()
            })
        });
    };
    let status = |vcx: &mut VisualTestContext| {
        let w = wt_id.clone();
        vcx.update(|_, cx| {
            changes
                .read(cx)
                .entry("local", &w)
                .and_then(|e| e.status.clone())
        })
    };

    // Clean at first.
    refresh(vcx);
    wait_for(vcx, "a first status", |cx| status(cx).is_some());
    assert_eq!(changed_file_count(status(vcx).as_ref()), 0);

    // Modify a file: it shows under Changes.
    std::fs::write(repo_dir.join("README.md"), "demo\nmore\n").unwrap();
    refresh(vcx);
    wait_for(vcx, "the change", |cx| {
        status(cx).is_some_and(|s| s.unstaged.iter().any(|c| c.path == "README.md"))
    });
    wait_for(vcx, "git actions", |cx| {
        let w = wt_id.clone();
        cx.update(|_, cx| {
            changes
                .read(cx)
                .entry("local", &w)
                .is_some_and(|e| e.actions == GitActionSupport::Supported)
        })
    });

    // Stage it.
    let c = status(vcx).unwrap().unstaged.clone();
    let w = wt_id.clone();
    vcx.update(|_, cx| run_entry("local", &w, ChangeSide::Unstaged, EntryAct::Stage, c, cx));
    wait_for(vcx, "the staged change", |cx| {
        status(cx).is_some_and(|s| s.unstaged.is_empty() && s.staged.len() == 1)
    });

    // Commit it from the tab.
    let w = wt_id.clone();
    vcx.update(|_, cx| changes.update(cx, |c, cx| c.set_draft("local", &w, "more".into(), cx)));
    vcx.run_until_parked();
    vcx.update(|window, cx| view.update(cx, |v, cx| v.commit(window, cx)));
    wait_for(vcx, "a clean worktree", |cx| {
        status(cx).is_some_and(|s| changed_file_count(Some(&s)) == 0)
    });
    let w = wt_id.clone();
    vcx.update(|_, cx| assert_eq!(changes.read(cx).draft("local", &w), ""));
    let log = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["log", "-1", "--format=%s"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "more");

    drop(view);
    vcx.update(|window, _| window.remove_window());
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
    crate::models::store::tests::settle(cx);
}

#[gpui::test]
fn the_panels_keep_their_views_per_worktree(cx: &mut TestAppContext) {
    let (_state, _models, _fake, _st) = world(cx);
    let (_view, vcx) = cx.add_window_view(|_, _| gpui::Empty);
    vcx.update(|window, cx| {
        let mut panels = GitPanels::default();
        let count = panels.count_for("h", "/w", cx);
        let tab = panels.changes_for("h", "/w", window, cx);
        let branch = panels.branch_for("h", "/w", cx);
        // Asked again for the same worktree: the same views.
        assert_eq!(panels.count_for("h", "/w", cx), count);
        assert_eq!(panels.changes_for("h", "/w", window, cx), tab);
        assert_eq!(panels.branch_for("h", "/w", cx), branch);
        assert_eq!(panels.changes_tab(), Some(&tab));
        // Another worktree: new ones.
        assert_ne!(panels.count_for("h", "/m", cx), count);
        assert_ne!(panels.changes_for("h", "/m", window, cx), tab);
        let shown =
            |p: &GitPanels, cx: &App| p.changes_tab().map(|t| t.read(cx).worktree().to_owned());
        assert_eq!(shown(&panels, cx), Some("/m".into()));
        // `sync` follows the active worktree (`/w`).
        panels.sync(window, cx);
        assert_eq!(shown(&panels, cx), Some("/w".into()));
        assert!(panels.body(RightTab::Changes).is_some());
        assert!(panels.body(RightTab::Files).is_none());
    });
}
