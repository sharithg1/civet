//! lifecycle.test.ts ports.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use civet_client::events::RepoKind;
use civet_proto::{
    AgentStatus, PaneId, PullRequestInfo, PullRequestState, RepoLifecycle, StaleReason,
    UpdateOutcome, UpdateStrategy, WorktreeId, WorktreeLifecycle, WorktreeUpdate,
};
use gpui::{Task, TestAppContext};
use kit::toasts::ToastKind;

use super::*;
use crate::logic::worktree_view::tests::pane;
use crate::models::changes::tests::{Gates, fail, ok, resolve, setup, status, toast_titles};
use crate::models::store::tests::{repo, wt};

pub(crate) fn life(worktree: &str) -> WorktreeLifecycle {
    WorktreeLifecycle {
        worktree: WorktreeId(worktree.into()),
        branch: Some(worktree.trim_start_matches('/').into()),
        ahead: 0,
        behind: 0,
        upstream: None,
        upstream_ahead: 0,
        upstream_behind: 0,
        upstream_gone: false,
        unpushed: 0,
        dirty: Some(0),
        pull_request: None,
        stale: Vec::new(),
    }
}

pub(crate) fn with(
    mut l: WorktreeLifecycle,
    f: impl FnOnce(&mut WorktreeLifecycle),
) -> WorktreeLifecycle {
    f(&mut l);
    l
}

pub(crate) fn repo_life(worktrees: Vec<WorktreeLifecycle>) -> RepoLifecycle {
    RepoLifecycle {
        base: Some("origin/main".into()),
        worktrees,
        fetch_error: None,
        pull_requests_error: None,
    }
}

#[gpui::test]
fn labels_ahead_and_behind(_cx: &mut TestAppContext) {
    assert_eq!(
        ahead_behind_title(2, 5, "origin/main"),
        "2 ahead of, 5 behind origin/main"
    );
    assert_eq!(ahead_behind_title(0, 1, "main"), "1 behind main");
    assert_eq!(ahead_behind_title(0, 0, "main"), "Even with main");
}

#[gpui::test]
fn rebases_an_unpushed_branch_and_merges_into_a_pushed_one(_cx: &mut TestAppContext) {
    assert_eq!(
        default_update_strategy(Some(&life("/a"))),
        UpdateStrategy::Rebase
    );
    let pushed = with(life("/a"), |l| l.upstream = Some("origin/a".into()));
    assert_eq!(
        default_update_strategy(Some(&pushed)),
        UpdateStrategy::Merge
    );
    let gone = with(pushed, |l| l.upstream_gone = true);
    assert_eq!(default_update_strategy(Some(&gone)), UpdateStrategy::Rebase);
}

#[gpui::test]
fn describes_each_update_outcome(_cx: &mut TestAppContext) {
    let u = |outcome, conflicts: &[&str]| WorktreeUpdate {
        base: "origin/main".into(),
        outcome,
        conflicts: conflicts.iter().map(|s| (*s).to_owned()).collect(),
    };
    assert_eq!(
        update_toast(
            &u(UpdateOutcome::UpToDate, &[]),
            UpdateStrategy::Rebase,
            "feat"
        ),
        ToastText {
            kind: ToastKind::Info,
            title: "feat is up to date with origin/main".into(),
            body: None
        }
    );
    assert_eq!(
        update_toast(
            &u(UpdateOutcome::Updated, &[]),
            UpdateStrategy::Rebase,
            "feat"
        )
        .title,
        "Rebased feat onto origin/main"
    );
    assert_eq!(
        update_toast(
            &u(UpdateOutcome::Updated, &[]),
            UpdateStrategy::Merge,
            "feat"
        )
        .title,
        "Merged origin/main into feat"
    );
    let r = update_toast(
        &u(UpdateOutcome::RebaseConflicts, &["a.rs", "b.rs"]),
        UpdateStrategy::Rebase,
        "feat",
    );
    assert_eq!(r.kind, ToastKind::Error);
    assert_eq!(r.title, "Rebase onto origin/main would conflict in 2 files");
    assert!(
        r.body
            .unwrap()
            .contains("Nothing was changed. Conflicts: a.rs, b.rs.")
    );
    let m = update_toast(
        &u(UpdateOutcome::MergeConflicts, &["a.rs"]),
        UpdateStrategy::Merge,
        "feat",
    );
    assert_eq!(
        m.title,
        "Merging origin/main stopped with conflicts in 1 file"
    );
    assert!(m.body.unwrap().contains("Resolve them in Changes"));
}

#[gpui::test]
fn lists_stale_worktrees_with_what_blocks_or_warns_about_each(_cx: &mut TestAppContext) {
    let l = repo_life(vec![
        life("/main"),
        with(life("/merged"), |l| l.stale = vec![StaleReason::Merged]),
        with(life("/squashed"), |l| {
            l.stale = vec![StaleReason::UpstreamGone, StaleReason::PullRequestMerged];
            l.unpushed = 3;
        }),
        with(life("/gone"), |l| {
            l.stale = vec![StaleReason::UpstreamGone];
            l.unpushed = 2;
        }),
        with(life("/dirty"), |l| {
            l.stale = vec![StaleReason::PullRequestClosed];
            l.dirty = Some(4);
        }),
        with(life("/agent"), |l| l.stale = vec![StaleReason::Merged]),
        with(life("/locked"), |l| l.stale = vec![StaleReason::Merged]),
    ]);
    let in_wt = |id: u64, w: &str, f: &dyn Fn(&mut Pane)| {
        let mut p = pane(id);
        p.info.worktree = Some(WorktreeId(w.into()));
        f(&mut p);
        (PaneId(id), p)
    };
    let panes: BTreeMap<PaneId, Pane> = [
        in_wt(1, "/agent", &|p| {
            p.info.agent = Some("claude".into());
            p.info.status = AgentStatus::Running;
        }),
        in_wt(2, "/merged", &|_| {}),
        in_wt(3, "/merged", &|p| p.info.exited = true),
    ]
    .into_iter()
    .collect();
    let c = cleanup_candidates(&l, Some(&panes), |w| w == "/locked");
    let ids: Vec<&str> = c.iter().map(|x| x.info.worktree.0.as_str()).collect();
    assert_eq!(
        ids,
        [
            "/merged",
            "/squashed",
            "/gone",
            "/dirty",
            "/agent",
            "/locked"
        ]
    );
    let by = |w: &str| c.iter().find(|x| x.info.worktree.0 == w).unwrap();
    assert_eq!(by("/merged").blocked, None);
    assert!(by("/merged").preselect);
    assert_eq!(by("/merged").warnings, ["1 session will be closed"]);
    // Squash-merged: its commits are on no remote, but the PR landed them.
    assert_eq!(by("/squashed").blocked, None);
    assert!(by("/squashed").preselect);
    assert!(by("/squashed").warnings.is_empty());
    assert_eq!(by("/gone").blocked, None);
    assert!(!by("/gone").preselect);
    assert_eq!(by("/gone").warnings, ["2 commits on no remote branch"]);
    assert_eq!(
        by("/dirty").blocked.as_deref(),
        Some("4 uncommitted changes")
    );
    assert!(!by("/dirty").preselect);
    assert_eq!(
        by("/agent").blocked.as_deref(),
        Some("1 agent still working")
    );
    assert!(!by("/agent").preselect);
    assert_eq!(
        by("/locked").blocked.as_deref(),
        Some("Locked with git worktree lock")
    );
}

#[gpui::test]
fn names_stale_reasons_with_the_pr(_cx: &mut TestAppContext) {
    let w = with(life("/a"), |l| {
        l.pull_request = Some(PullRequestInfo {
            number: 44,
            title: "t".into(),
            branch: "a".into(),
            url: "https://example.invalid/44".into(),
            state: PullRequestState::Merged,
        })
    });
    assert_eq!(
        reason_text(StaleReason::Merged, &w, Some("origin/main")),
        "Merged into origin/main"
    );
    assert_eq!(
        reason_text(StaleReason::Merged, &w, None),
        "Merged into the default branch"
    );
    assert_eq!(
        reason_text(StaleReason::PullRequestMerged, &w, None),
        "PR #44 merged"
    );
    assert_eq!(
        reason_text(StaleReason::UpstreamGone, &w, None),
        "Remote branch deleted"
    );
    assert_eq!(
        reason_text(StaleReason::PullRequestClosed, &life("/b"), None),
        "PR closed"
    );
}

fn refresh(cx: &mut TestAppContext, l: &Entity<Lifecycle>) -> Task<()> {
    cx.update(|cx| l.update(cx, |l, cx| l.refresh("h", "r", cx)))
}

fn set_version(state: &AppState, cx: &mut TestAppContext, v: Option<&str>) {
    cx.update(|cx| {
        state.store.update(cx, |s, _| {
            s.hosts.get_mut("h").unwrap().daemon_version = v.map(str::to_owned)
        })
    });
}

#[gpui::test]
fn stops_asking_a_daemon_too_old_for_lifecycle_until_its_version_changes(cx: &mut TestAppContext) {
    let (state, m, fake) = setup(cx);
    fake.on_lifecycle(|_, _| fail("unsupported", "civetd 0.3.0"));
    set_version(&state, cx, Some("0.3.0"));
    let t = refresh(cx, &m.lifecycle);
    resolve(cx, t);
    cx.update(|cx| {
        assert_eq!(
            m.lifecycle.read(cx).unsupported.get("h"),
            Some(&Some("0.3.0".to_owned()))
        )
    });
    let t = refresh(cx, &m.lifecycle);
    resolve(cx, t);
    assert_eq!(fake.count("lifecycle"), 1);
    // Restarted on a newer civetd: asked again.
    set_version(&state, cx, Some("0.4.1"));
    let t = refresh(cx, &m.lifecycle);
    resolve(cx, t);
    assert_eq!(fake.count("lifecycle"), 2);
    // Refused before the version was known: not remembered as unsupported.
    set_version(&state, cx, None);
    for _ in 0..2 {
        let t = refresh(cx, &m.lifecycle);
        resolve(cx, t);
    }
    cx.update(|cx| assert_eq!(m.lifecycle.read(cx).unsupported.get("h"), Some(&None)));
    assert_eq!(fake.count("lifecycle"), 4);
}

#[gpui::test]
fn stores_the_cheap_lifecycle_coalescing_overlapping_refreshes(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    let answer = RepoLifecycle {
        base: Some("main".into()),
        worktrees: vec![with(life("/a"), |l| l.ahead = 1)],
        fetch_error: None,
        pull_requests_error: None,
    };
    let a = answer.clone();
    fake.on_lifecycle(move |_, _| ok(a.clone()));
    let one = refresh(cx, &m.lifecycle);
    let two = refresh(cx, &m.lifecycle);
    resolve(cx, one);
    resolve(cx, two);
    assert_eq!(fake.count("lifecycle"), 2);
    assert_eq!(
        fake.calls.borrow()[0],
        "lifecycle h r false false",
        "no fetch, no review"
    );
    cx.update(|cx| {
        let l = m.lifecycle.read(cx);
        assert_eq!(l.by_repo.get(&wt_key("h", "r")), Some(&answer));
        let (base, info) = l.worktree("h", "r", "/a").unwrap();
        assert_eq!((base, info.ahead), (Some("main"), 1));
    });
}

fn seed_worktree(state: &AppState, cx: &mut TestAppContext) {
    cx.update(|cx| {
        state.store.update(cx, |s, _| {
            s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
            let mut w = wt("/w", "r", false);
            w.branch = Some("feat".into());
            s.worktrees.insert(wt_key("h", "r"), vec![w]);
        })
    });
}

#[gpui::test]
fn updates_from_main_busy_labelled_offering_a_merge_after_a_refused_rebase(
    cx: &mut TestAppContext,
) {
    let (state, m, fake) = setup(cx);
    seed_worktree(&state, cx);
    fake.on_status(|| ok(status()));
    fake.on_lifecycle(|_, _| ok(repo_life(Vec::new())));
    let gates = Rc::new(Gates::<WorktreeUpdate>::default());
    let g = gates.clone();
    fake.on_update(move |_| g.next());
    let key = ws_key("h", "/w");
    let p = cx.update(|cx| update_from_main("h", "/w", UpdateStrategy::Rebase, cx));
    cx.update(|cx| {
        assert_eq!(
            m.changes.read(cx).busy.get(&key).map(String::as_str),
            Some("Rebasing onto main…")
        )
    });
    // One git action at a time.
    let second = cx.update(|cx| update_from_main("h", "/w", UpdateStrategy::Merge, cx));
    assert_eq!(resolve(cx, second), None);
    assert_eq!(fake.count("update"), 1);
    gates.resolve(Ok(WorktreeUpdate {
        base: "origin/main".into(),
        outcome: UpdateOutcome::RebaseConflicts,
        conflicts: vec!["a.rs".into()],
    }));
    resolve(cx, p);
    cx.update(|cx| {
        let c = m.changes.read(cx);
        assert_eq!(c.busy.get(&key), None);
        assert_eq!(c.epoch("h", "/w"), 1);
    });
    assert!(fake.count("lifecycle") >= 1);
    let t = cx.update(|cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .last()
            .cloned()
            .unwrap()
    });
    assert_eq!(t.kind, ToastKind::Error);
    let action = t.action.unwrap();
    assert_eq!(action.label.as_ref(), "Merge instead");
    let (_v, vcx) = cx.add_window_view(|_, _| gpui::Empty);
    vcx.update(|window, cx| (action.run)(window, cx));
    assert_eq!(
        fake.calls
            .borrow()
            .iter()
            .rfind(|c| c.starts_with("update"))
            .cloned(),
        Some("update h /w Merge".into())
    );
    gates.resolve(Ok(WorktreeUpdate {
        base: "origin/main".into(),
        outcome: UpdateOutcome::Updated,
        conflicts: Vec::new(),
    }));
    vcx.run_until_parked();
    let last = vcx.update(|_, cx| {
        let t = state.toaster.toasts.read(cx).toasts().to_vec();
        t.last().unwrap().title.to_string()
    });
    assert_eq!(last, "Merged origin/main into feat");
}

#[gpui::test]
fn reports_a_refused_update_with_the_daemons_reason(cx: &mut TestAppContext) {
    let (state, _m, fake) = setup(cx);
    fake.on_update(|_| {
        fail(
            "invalidArgument",
            "invalid argument: there are uncommitted changes; commit or stash them first",
        )
    });
    let t = cx.update(|cx| update_from_main("h", "/w", UpdateStrategy::Merge, cx));
    assert_eq!(resolve(cx, t), None);
    cx.update(|cx| {
        let toasts = state.toaster.toasts.read(cx).toasts().to_vec();
        let t = toasts.last().unwrap();
        assert_eq!(t.kind, ToastKind::Error);
        assert_eq!(t.title.as_ref(), "Could not update this worktree");
        assert_eq!(
            t.body.as_deref(),
            Some("there are uncommitted changes; commit or stash them first")
        );
    });
}

#[gpui::test]
fn cleans_up_one_worktree_at_a_time_and_sums_up_what_went(cx: &mut TestAppContext) {
    let (state, _m, _fake) = setup(cx);
    cx.update(|cx| {
        state.store.update(cx, |s, _| {
            s.hosts.get_mut("h").unwrap().label = "devbox".into()
        })
    });
    let order = Rc::new(RefCell::new(Vec::new()));
    let o = order.clone();
    let remove: RemoveFn = Rc::new(move |w, _| {
        o.borrow_mut().push(w.to_owned());
        Task::ready(w != "/dirty")
    });
    let t = cx.update(|cx| {
        clean_up_with(
            "h",
            vec!["/a".into(), "/dirty".into(), "/b".into()],
            remove,
            cx,
        )
    });
    assert_eq!(resolve(cx, t), 2);
    assert_eq!(*order.borrow(), ["/a", "/dirty", "/b"]);
    let titles = toast_titles(&state, cx);
    assert_eq!(titles.last().unwrap(), "Removed 2 worktrees on devbox");
    assert_eq!(
        titles.iter().filter(|t| t.starts_with("Removed ")).count(),
        1
    );
}

#[gpui::test]
fn counts_stale_worktrees_by_lifecycle_or_pr_state(cx: &mut TestAppContext) {
    let (state, m, _fake) = setup(cx);
    cx.update(|cx| {
        state.store.update(cx, |s, _| {
            s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
            s.worktrees.insert(
                wt_key("h", "r"),
                vec![wt("main", "r", true), wt("pr", "r", false)],
            );
            let pr = PullRequestInfo {
                number: 1,
                title: "t".into(),
                branch: "pr".into(),
                url: "u".into(),
                state: PullRequestState::Closed,
            };
            s.pull_requests
                .entry(wt_key("h", "r"))
                .or_default()
                .insert("pr".into(), pr);
        });
        m.lifecycle.update(cx, |l, _| {
            l.by_repo.insert(
                wt_key("h", "r"),
                repo_life(vec![
                    with(life("main"), |l| l.branch = Some("main".into())),
                    with(life("pr"), |l| l.branch = Some("pr".into())),
                    with(life("x"), |l| l.stale = vec![StaleReason::Merged]),
                ]),
            );
        });
        let n = m
            .lifecycle
            .read(cx)
            .stale_count("h", "r", state.store.read(cx));
        assert_eq!(n, 2);
    });
}

#[gpui::test]
fn the_sidebar_entry_points_watch_once_and_read_positions(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    let answer = RepoLifecycle {
        base: Some("origin/main".into()),
        worktrees: vec![with(life("/a"), |l| {
            l.ahead = 2;
            l.behind = 5;
        })],
        fetch_error: None,
        pull_requests_error: None,
    };
    let a = answer.clone();
    fake.on_lifecycle(move |_, _| ok(a.clone()));
    cx.update(|cx| assert!(supported("h", cx)));
    cx.update(|cx| assert_eq!(position("h", "r", "/a", cx), None));
    // Watching twice keeps one watch: one refresh.
    cx.update(|cx| {
        watch_repo("h", "r", cx);
        watch_repo("h", "r", cx);
    });
    cx.run_until_parked();
    assert_eq!(fake.count("lifecycle"), 1);
    cx.update(|cx| {
        assert_eq!(
            position("h", "r", "/a", cx),
            Some(Position {
                base: Some("origin/main".into()),
                ahead: 2,
                behind: 5,
            })
        );
        assert_eq!(stale_count("h", "r", cx), 0);
        open_cleanup("h", "r", cx);
        assert_eq!(
            m.lifecycle.read(cx).cleanup,
            Some(CleanupRequest {
                host_id: "h".into(),
                repo: "r".into(),
            })
        );
        unwatch_repo("h", "r", cx);
        assert!(m.lifecycle.read(cx).watches.is_empty());
    });
}
