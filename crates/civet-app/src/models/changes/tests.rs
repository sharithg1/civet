//! changes.test.ts and git-actions.test.ts ports, over a fake [`GitApi`]
//! (the fake is shared with the lifecycle and view tests).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::HostState;
use civet_proto::{
    GitAction, GitBlobRef, GitBranchInfo, GitChangeKind, GitDiffInfo, GitDiscardEntry,
    GitDiscardSnapshot, GitFileChange, GitStatusInfo, RepoLifecycle, UpdateStrategy,
    WorktreeUpdate,
};
use futures::channel::oneshot;
use gpui::{Task, TestAppContext};

use super::*;
use crate::app_state::AppState;
use crate::models::git_actions::{
    Labels, change_paths, discard_all_paths, discard_changes, git_error_message, run_git_action,
    stage_changes,
};
use crate::models::store::tests::{app, host_event};

/// Futures the test resolves by hand, in call order.
pub(crate) struct Gates<T>(RefCell<VecDeque<oneshot::Sender<Result<T, CmdError>>>>);

impl<T: 'static> Default for Gates<T> {
    fn default() -> Self {
        Self(RefCell::new(VecDeque::new()))
    }
}

impl<T: 'static> Gates<T> {
    pub(crate) fn next(&self) -> GitFuture<T> {
        let (tx, rx) = oneshot::channel();
        self.0.borrow_mut().push_back(tx);
        Box::pin(async move {
            rx.await
                .unwrap_or_else(|_| Err(CmdError::new("internal", "dropped")))
        })
    }

    /// Resolves the oldest pending call.
    pub(crate) fn resolve(&self, r: Result<T, CmdError>) {
        let tx = self.0.borrow_mut().pop_front().expect("a pending call");
        let _ = tx.send(r);
    }
}

type Handler<A, T> = RefCell<Option<Box<dyn Fn(A) -> GitFuture<T>>>>;

/// A fake daemon: each call goes to its handler (default: `unsupported`)
/// and is logged.
#[derive(Default)]
pub(crate) struct FakeGit {
    pub status: Handler<(), GitStatusInfo>,
    pub branch: Handler<(), GitBranchInfo>,
    pub diff: Handler<(String, bool), GitDiffInfo>,
    pub action: Handler<GitAction, Option<GitDiscardSnapshot>>,
    pub lifecycle: Handler<(bool, bool), RepoLifecycle>,
    pub update: Handler<UpdateStrategy, WorktreeUpdate>,
    pub calls: RefCell<Vec<String>>,
    pub actions: RefCell<Vec<GitAction>>,
}

pub(crate) fn ok<T: 'static>(v: T) -> GitFuture<T> {
    Box::pin(async move { Ok(v) })
}

pub(crate) fn fail<T: 'static>(code: &str, msg: &str) -> GitFuture<T> {
    let e = CmdError::new(code, msg);
    Box::pin(async move { Err(e) })
}

fn call<A, T: 'static>(h: &Handler<A, T>, a: A) -> GitFuture<T> {
    match &*h.borrow() {
        Some(f) => f(a),
        None => fail("unsupported", "too old"),
    }
}

impl FakeGit {
    pub(crate) fn on_status(&self, f: impl Fn() -> GitFuture<GitStatusInfo> + 'static) {
        *self.status.borrow_mut() = Some(Box::new(move |()| f()));
    }
    pub(crate) fn on_branch(&self, f: impl Fn() -> GitFuture<GitBranchInfo> + 'static) {
        *self.branch.borrow_mut() = Some(Box::new(move |()| f()));
    }
    pub(crate) fn on_action(
        &self,
        f: impl Fn(GitAction) -> GitFuture<Option<GitDiscardSnapshot>> + 'static,
    ) {
        *self.action.borrow_mut() = Some(Box::new(f));
    }
    pub(crate) fn on_diff(&self, f: impl Fn(String, bool) -> GitFuture<GitDiffInfo> + 'static) {
        *self.diff.borrow_mut() = Some(Box::new(move |(p, s)| f(p, s)));
    }
    pub(crate) fn on_lifecycle(
        &self,
        f: impl Fn(bool, bool) -> GitFuture<RepoLifecycle> + 'static,
    ) {
        *self.lifecycle.borrow_mut() = Some(Box::new(move |(a, b)| f(a, b)));
    }
    pub(crate) fn on_update(
        &self,
        f: impl Fn(UpdateStrategy) -> GitFuture<WorktreeUpdate> + 'static,
    ) {
        *self.update.borrow_mut() = Some(Box::new(f));
    }
    pub(crate) fn count(&self, prefix: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }
}

impl GitApi for FakeGit {
    fn status(&self, host: &str, worktree: &str) -> GitFuture<GitStatusInfo> {
        self.calls
            .borrow_mut()
            .push(format!("status {host} {worktree}"));
        call(&self.status, ())
    }
    fn branch(&self, host: &str, worktree: &str) -> GitFuture<GitBranchInfo> {
        self.calls
            .borrow_mut()
            .push(format!("branch {host} {worktree}"));
        call(&self.branch, ())
    }
    fn diff(
        &self,
        host: &str,
        worktree: &str,
        path: &str,
        _old_path: Option<&str>,
        staged: bool,
    ) -> GitFuture<GitDiffInfo> {
        self.calls
            .borrow_mut()
            .push(format!("diff {host} {worktree} {path} {staged}"));
        call(&self.diff, (path.to_owned(), staged))
    }
    fn action(
        &self,
        host: &str,
        worktree: &str,
        action: GitAction,
    ) -> GitFuture<Option<GitDiscardSnapshot>> {
        self.calls
            .borrow_mut()
            .push(format!("action {host} {worktree}"));
        self.actions.borrow_mut().push(action.clone());
        call(&self.action, action)
    }
    fn lifecycle(
        &self,
        host: &str,
        repo: &str,
        fetch: bool,
        review: bool,
    ) -> GitFuture<RepoLifecycle> {
        self.calls
            .borrow_mut()
            .push(format!("lifecycle {host} {repo} {fetch} {review}"));
        call(&self.lifecycle, (fetch, review))
    }
    fn update(
        &self,
        host: &str,
        worktree: &str,
        strategy: UpdateStrategy,
    ) -> GitFuture<WorktreeUpdate> {
        self.calls
            .borrow_mut()
            .push(format!("update {host} {worktree} {strategy:?}"));
        call(&self.update, strategy)
    }
}

pub(crate) fn change(path: &str, kind: GitChangeKind) -> GitFileChange {
    GitFileChange {
        path: path.into(),
        old_path: None,
        kind,
        additions: Some(1),
        deletions: Some(0),
    }
}

pub(crate) fn modified(path: &str) -> GitFileChange {
    change(path, GitChangeKind::Modified)
}

pub(crate) fn renamed(path: &str, from: &str) -> GitFileChange {
    GitFileChange {
        old_path: Some(from.into()),
        ..change(path, GitChangeKind::Renamed)
    }
}

pub(crate) fn status() -> GitStatusInfo {
    GitStatusInfo {
        staged: Vec::new(),
        unstaged: Vec::new(),
        untracked: Vec::new(),
        conflicted: Vec::new(),
        truncated: false,
    }
}

pub(crate) fn branch_info() -> GitBranchInfo {
    GitBranchInfo {
        branch: Some("feat".into()),
        head: Some("abc".into()),
        upstream: Some("origin/feat".into()),
        ahead: 1,
        behind: 0,
        can_undo_commit: true,
        stashes: 0,
        has_remote: true,
    }
}

/// The app over in-memory prefs, a connected host `h` and the fake git.
pub(crate) fn setup(cx: &mut TestAppContext) -> (AppState, GitModels, Rc<FakeGit>) {
    crate::tests::init(cx);
    let state = app(cx);
    let fake = Rc::new(FakeGit::default());
    let api: Rc<dyn GitApi> = fake.clone();
    let models = cx.update(|cx| install_git_models(api, cx));
    cx.update(|cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx)
        })
    });
    (state, models, fake)
}

/// Sets host `h`'s link state directly (the store's own handling of a
/// reconnect re-syncs through the real client, off the test's thread).
pub(crate) fn set_link(state: &AppState, cx: &mut TestAppContext, link: HostState) {
    cx.update(|cx| {
        state.store.update(cx, |s, cx| {
            if let Some(h) = s.hosts.get_mut("h") {
                h.state = link;
            }
            cx.notify();
        })
    });
}

/// Runs `task` to completion (with the app's executor).
pub(crate) fn resolve<T: 'static>(cx: &mut TestAppContext, task: Task<T>) -> T {
    let out = Rc::new(RefCell::new(None));
    let o = out.clone();
    cx.update(|cx| {
        cx.spawn(async move |_| *o.borrow_mut() = Some(task.await))
            .detach()
    });
    cx.run_until_parked();
    out.borrow_mut().take().expect("the task finished")
}

pub(crate) fn toast_titles(state: &AppState, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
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

fn refresh(
    m: &GitModels,
    cx: &mut TestAppContext,
    wt: &str,
    min_age: Duration,
    force: bool,
) -> Task<()> {
    cx.update(|cx| {
        m.changes
            .update(cx, |c, cx| c.refresh("h", wt, min_age, force, cx))
    })
}

fn entry(m: &GitModels, cx: &mut TestAppContext, wt: &str) -> ChangesEntry {
    cx.update(|cx| m.changes.read(cx).entry("h", wt).cloned().unwrap())
}

#[gpui::test]
fn counts_each_changed_path_once(_cx: &mut TestAppContext) {
    assert_eq!(changed_file_count(None), 0);
    let s = GitStatusInfo {
        staged: vec![modified("a")],
        unstaged: vec![modified("a"), modified("b")],
        untracked: vec![change("c", GitChangeKind::Untracked)],
        ..status()
    };
    assert_eq!(changed_file_count(Some(&s)), 3);
    assert_eq!(
        find_change(Some(&s), ChangeSide::Unstaged, "b").map(|c| c.path.as_str()),
        Some("b")
    );
    assert!(find_change(Some(&s), ChangeSide::Staged, "b").is_none());
}

#[gpui::test]
fn stores_a_status_and_coalesces_concurrent_fetches(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    let gates = Rc::new(Gates::<GitStatusInfo>::default());
    let g = gates.clone();
    fake.on_status(move || g.next());
    let first = refresh(&m, cx, "/w", Duration::ZERO, false);
    let _second = refresh(&m, cx, "/w", Duration::ZERO, false);
    assert_eq!(fake.count("status"), 1);
    gates.resolve(Ok(GitStatusInfo {
        unstaged: vec![modified("a")],
        ..status()
    }));
    resolve(cx, first);
    let e = entry(&m, cx, "/w");
    assert_eq!(changed_file_count(e.status.as_ref()), 1);
    // The same answer again changes nothing (no notify).
    let notified = Rc::new(RefCell::new(0));
    let n = notified.clone();
    let _sub = cx.update(|cx| cx.observe(&m.changes, move |_, _| *n.borrow_mut() += 1));
    let again = refresh(&m, cx, "/w", Duration::ZERO, false);
    gates.resolve(Ok(GitStatusInfo {
        unstaged: vec![modified("a")],
        ..status()
    }));
    resolve(cx, again);
    assert_eq!(entry(&m, cx, "/w"), e);
    assert_eq!(*notified.borrow(), 0);
}

#[gpui::test]
fn skips_a_poll_when_another_poller_fetched_moments_ago(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    let t = refresh(&m, cx, "/other", Duration::from_secs(1), false);
    resolve(cx, t);
    let t = refresh(&m, cx, "/other", Duration::from_secs(1), false);
    resolve(cx, t);
    assert_eq!(fake.count("status"), 1);
    let t = refresh(&m, cx, "/other", Duration::ZERO, false);
    resolve(cx, t);
    assert_eq!(fake.count("status"), 2);
}

#[gpui::test]
fn keeps_the_last_status_when_a_fetch_fails(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    fake.on_status(|| {
        ok(GitStatusInfo {
            unstaged: vec![modified("a")],
            ..status()
        })
    });
    let t = refresh(&m, cx, "/w", Duration::ZERO, false);
    resolve(cx, t);
    fake.on_status(|| fail("unsupported", "too old"));
    let t = refresh(&m, cx, "/w", Duration::ZERO, false);
    resolve(cx, t);
    let e = entry(&m, cx, "/w");
    assert!(e.unsupported());
    assert_eq!(changed_file_count(e.status.as_ref()), 1);
}

#[gpui::test]
fn fetches_the_branch_and_remembers_a_daemon_without_git_actions(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    fake.on_branch(|| ok(branch_info()));
    let t = refresh(&m, cx, "/w", Duration::ZERO, false);
    resolve(cx, t);
    let e = entry(&m, cx, "/w");
    assert_eq!(e.branch, Some(branch_info()));
    assert_eq!(e.actions, GitActionSupport::Supported);

    fake.on_branch(|| fail("unsupported", "too old"));
    for _ in 0..2 {
        let t = refresh(&m, cx, "/w", Duration::ZERO, false);
        resolve(cx, t);
    }
    let e = entry(&m, cx, "/w");
    assert_eq!(e.actions, GitActionSupport::Unsupported);
    assert!(e.status.is_some());
    // Asked once, then not again until the host reconnects.
    assert_eq!(fake.count("branch"), 2);
}

#[gpui::test]
fn a_forced_refresh_during_a_fetch_fetches_again_afterwards(cx: &mut TestAppContext) {
    let (_state, m, fake) = setup(cx);
    let gates = Rc::new(Gates::<GitStatusInfo>::default());
    let g = gates.clone();
    fake.on_status(move || g.next());
    let first = refresh(&m, cx, "/w", Duration::ZERO, false);
    let forced = refresh(&m, cx, "/w", Duration::ZERO, true);
    resolve(cx, forced);
    assert_eq!(fake.count("status"), 1);
    gates.resolve(Ok(status()));
    resolve(cx, first);
    assert_eq!(fake.count("status"), 2);
    gates.resolve(Ok(GitStatusInfo {
        staged: vec![modified("a")],
        ..status()
    }));
    cx.run_until_parked();
    assert_eq!(entry(&m, cx, "/w").status.unwrap().staged.len(), 1);
}

#[gpui::test]
fn a_poller_polls_while_connected_and_retries_an_old_verdict_on_reconnect(cx: &mut TestAppContext) {
    let (state, m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    let poller = cx.update(|cx| ChangesPoller::new("h", "/w", CHANGES_POLL, cx));
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 1);
    cx.executor().advance_clock(CHANGES_POLL);
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 2);
    assert_eq!(entry(&m, cx, "/w").actions, GitActionSupport::Unsupported);
    // Disconnected: no polls.
    set_link(&state, cx, HostState::Disconnected);
    cx.executor().advance_clock(CHANGES_POLL * 2);
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 2);
    // Back: the "unsupported" verdict is cleared and asked again now.
    fake.on_branch(|| ok(branch_info()));
    set_link(&state, cx, HostState::Connected);
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 3);
    assert_eq!(entry(&m, cx, "/w").actions, GitActionSupport::Supported);
    drop(poller);
    cx.executor().advance_clock(CHANGES_POLL * 2);
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 3);
}

#[gpui::test]
fn a_poller_skips_ticks_while_the_window_is_hidden_and_ticks_when_shown(cx: &mut TestAppContext) {
    let (_state, _m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    let _poller = cx.update(|cx| ChangesPoller::new("h", "/w", CHANGES_POLL, cx));
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 1);
    // `document.visibilityState === 'hidden'`: no polls.
    cx.update(|cx| cx.set_global(WindowShown(false)));
    cx.executor().advance_clock(CHANGES_POLL * 3);
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 1);
    // `visibilitychange`: asks right away.
    cx.update(|cx| cx.set_global(WindowShown(true)));
    cx.run_until_parked();
    assert_eq!(fake.count("status"), 2);
}

// ── git-actions.test.ts ───────────────────────────────────────────────

#[gpui::test]
fn condenses_git_errors_to_the_lines_that_matter(_cx: &mut TestAppContext) {
    assert_eq!(
        git_error_message(
            "git: To github.com:x/y.git\n ! [rejected]        feat -> feat (fetch first)\nerror: failed to push some refs to 'github.com:x/y.git'\nhint: Updates were rejected because the remote contains work that you do\nhint: not have locally."
        ),
        "! [rejected]        feat -> feat (fetch first)\nfailed to push some refs to 'github.com:x/y.git'"
    );
    assert_eq!(
        git_error_message("git: nothing to commit, working tree clean"),
        "nothing to commit, working tree clean"
    );
    assert_eq!(
        git_error_message(
            "git: Auto-merging a.txt\nCONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed; fix conflicts and then commit the result."
        ),
        "CONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed; fix conflicts and then commit the result."
    );
}

#[gpui::test]
fn names_both_sides_of_a_staged_rename_and_every_non_conflict_for_discard_all(
    _cx: &mut TestAppContext,
) {
    let r = renamed("new.rs", "old.rs");
    assert_eq!(
        change_paths(ChangeSide::Staged, std::slice::from_ref(&r)),
        ["new.rs", "old.rs"]
    );
    assert_eq!(change_paths(ChangeSide::Unstaged, &[modified("a")]), ["a"]);
    let s = GitStatusInfo {
        staged: vec![r, modified("a")],
        unstaged: vec![modified("a"), modified("b")],
        untracked: vec![change("u", GitChangeKind::Untracked)],
        ..status()
    };
    assert_eq!(discard_all_paths(&s), ["new.rs", "old.rs", "a", "b", "u"]);
}

#[gpui::test]
fn marks_the_worktree_busy_then_refreshes_and_bumps_the_diff_epoch(cx: &mut TestAppContext) {
    let (state, m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    let gates = Rc::new(Gates::<Option<GitDiscardSnapshot>>::default());
    let g = gates.clone();
    fake.on_action(move |_| g.next());
    let p = cx.update(|cx| stage_changes("h", "/w", ChangeSide::Unstaged, &[modified("a")], cx));
    let busy = |cx: &mut TestAppContext| {
        cx.update(|cx| m.changes.read(cx).busy("h", "/w").map(str::to_owned))
    };
    assert_eq!(busy(cx).as_deref(), Some("Staging…"));
    assert_eq!(
        fake.actions.borrow()[0],
        GitAction::Stage {
            paths: vec!["a".into()]
        }
    );
    // A second action while one runs is refused, and the first stays busy.
    let second = cx.update(|cx| {
        run_git_action(
            "h",
            "/w",
            GitAction::Push,
            Labels::new("Pushing…", "Push"),
            cx,
        )
    });
    assert_eq!(resolve(cx, second), None);
    assert_eq!(fake.actions.borrow().len(), 1);
    assert_eq!(busy(cx).as_deref(), Some("Staging…"));
    assert_eq!(
        toast_titles(&state, cx).last().unwrap(),
        "Push: wait for \"Staging…\" to finish"
    );
    gates.resolve(Ok(None));
    resolve(cx, p);
    assert_eq!(busy(cx), None);
    assert_eq!(cx.update(|cx| m.changes.read(cx).epoch("h", "/w")), 1);
    assert!(fake.count("status") >= 1);
    // Unstaging a staged entry is the other request.
    let unstage =
        cx.update(|cx| stage_changes("h", "/w", ChangeSide::Staged, &[renamed("b", "c")], cx));
    gates.resolve(Ok(None));
    resolve(cx, unstage);
    assert_eq!(
        fake.actions.borrow().last().unwrap(),
        &GitAction::Unstage {
            paths: vec!["b".into(), "c".into()]
        }
    );
}

#[gpui::test]
fn reports_a_failure_as_an_error_toast_with_gits_message(cx: &mut TestAppContext) {
    let (state, m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    fake.on_action(|_| fail("git", "git: hint: x\nfatal: no remote"));
    let t = cx.update(|cx| {
        run_git_action(
            "h",
            "/w",
            GitAction::Push,
            Labels::new("Pushing…", "Push failed"),
            cx,
        )
    });
    assert_eq!(resolve(cx, t), None);
    cx.update(|cx| {
        let toasts = state.toaster.toasts.read(cx).toasts().to_vec();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].kind, kit::toasts::ToastKind::Error);
        assert_eq!(toasts[0].title.as_ref(), "Push failed");
        assert_eq!(toasts[0].body.as_deref(), Some("no remote"));
        assert_eq!(m.changes.read(cx).busy("h", "/w"), None);
    });
}

#[gpui::test]
fn offers_undo_after_a_discard_which_sends_the_snapshot_back(cx: &mut TestAppContext) {
    let (state, _m, fake) = setup(cx);
    fake.on_status(|| ok(status()));
    let snapshot = GitDiscardSnapshot {
        entries: vec![
            GitDiscardEntry {
                path: "dir/a.txt".into(),
                file: None,
                restore_index: false,
                index: None,
                untracked: false,
            },
            GitDiscardEntry {
                path: "n.txt".into(),
                file: Some(GitBlobRef {
                    oid: "abc1".into(),
                    mode: 0o100644,
                }),
                restore_index: false,
                index: None,
                untracked: true,
            },
        ],
    };
    let snap = snapshot.clone();
    fake.on_action(move |a| match a {
        GitAction::Discard { .. } => ok(Some(snap.clone())),
        _ => ok(None),
    });
    let t = cx.update(|cx| {
        discard_changes(
            "h",
            "/w",
            vec!["dir/a.txt".into(), "n.txt".into()],
            false,
            cx,
        )
    });
    resolve(cx, t);
    assert_eq!(
        fake.actions.borrow().as_slice(),
        [GitAction::Discard {
            paths: vec!["dir/a.txt".into(), "n.txt".into()],
            staged: false
        }]
    );
    let toast = cx.update(|cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .last()
            .cloned()
            .unwrap()
    });
    assert_eq!(toast.title.as_ref(), "Discarded changes to 2 files");
    let action = toast.action.unwrap();
    assert_eq!(action.label.as_ref(), "Undo");
    let (_v, vcx) = cx.add_window_view(|_, _| gpui::Empty);
    vcx.update(|window, cx| (action.run)(window, cx));
    vcx.run_until_parked();
    assert_eq!(fake.actions.borrow().len(), 2);
    assert_eq!(
        fake.actions.borrow()[1],
        GitAction::RestoreDiscarded(snapshot)
    );
    let last = vcx.update(|_, cx| {
        let t = state.toaster.toasts.read(cx).toasts().to_vec();
        t.last().unwrap().title.to_string()
    });
    assert_eq!(last, "Restored 2 files");
}
