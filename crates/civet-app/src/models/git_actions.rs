//! state/git-actions.ts: the Changes tab's git write actions (stage,
//! discard, commit, push…).
//!
//! One action at a time per worktree: [`Changes::busy`] labels it and the
//! tab greys its controls meanwhile. Afterwards the worktree's status is
//! fetched again right away and open diff tabs refetch (`diff_epoch`).
//! git's refusals (push rejected, nothing to commit, conflicts) come back
//! as error toasts with the lines of its message that matter. A discard
//! returns a snapshot of what it overwrote; its toast offers Undo, which
//! sends the snapshot back.
//!
//! [`Changes::busy`]: super::changes::Changes::busy

use std::time::Duration;

use civet_proto::{ConflictSide, GitAction, GitDiscardSnapshot, GitFileChange, GitStatusInfo};
use gpui::{App, Task};
use kit::toasts::NewToast;

use super::changes::{ChangeSide, git_models};
use super::store::ws_key;
use crate::app_state::AppState;

/// How long the "Discarded …" toast (and its Undo) stays.
pub const UNDO_TOAST: Duration = Duration::from_millis(12_000);
/// A failed action's toast.
pub const FAILED_TOAST: Duration = Duration::from_millis(9000);
/// A done action's toast.
pub const DONE_TOAST: Duration = Duration::from_millis(3200);
/// "wait for … to finish".
pub const WAIT_TOAST: Duration = Duration::from_millis(4000);

/// An action's labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    /// Shown while it runs ("Pushing…").
    pub busy: String,
    /// The error toast's title.
    pub failed: String,
    /// An info toast on success, if any.
    pub done: Option<String>,
}

impl Labels {
    pub fn new(busy: impl Into<String>, failed: impl Into<String>) -> Self {
        Self {
            busy: busy.into(),
            failed: failed.into(),
            done: None,
        }
    }

    pub fn done(mut self, done: impl Into<String>) -> Self {
        self.done = Some(done.into());
        self
    }
}

/// What [`run_git_action`] resolves to: the action's result (a discard's
/// snapshot, else None), or None if it failed (already toasted).
pub type ActionResult = Option<Option<GitDiscardSnapshot>>;

fn toaster(cx: &App) -> crate::models::toasts::Toaster {
    AppState::global(cx).toaster.clone()
}

/// `runGitAction`: runs one git action in a worktree.
pub fn run_git_action(
    host: &str,
    worktree: &str,
    action: GitAction,
    labels: Labels,
    cx: &mut App,
) -> Task<ActionResult> {
    let changes = git_models(cx).changes;
    let key = ws_key(host, worktree);
    // One at a time: the controls are disabled meanwhile, but ⌘↵ or a
    // toast's Undo can still get here, and an overlapping action would
    // clear `busy` early.
    if let Some(running) = changes.read(cx).busy.get(&key).cloned() {
        toaster(cx).info(
            cx,
            format!("{}: wait for \"{running}\" to finish", labels.failed),
            WAIT_TOAST,
        );
        return Task::ready(None);
    }
    let call = changes.update(cx, |c, cx| {
        c.set_busy(&key, Some(labels.busy.clone()), cx);
        c.api().action(host, worktree, action)
    });
    let (host, worktree) = (host.to_owned(), worktree.to_owned());
    cx.spawn(async move |cx| {
        let result = call.await;
        cx.update(|cx| {
            changes.update(cx, |c, cx| {
                c.set_busy(&key, None, cx);
                c.bump_epoch(&key, cx);
                c.refresh(&host, &worktree, Duration::ZERO, true, cx)
                    .detach();
            });
            match result {
                Ok(r) => {
                    if let Some(done) = &labels.done {
                        toaster(cx).info(cx, done.clone(), DONE_TOAST);
                    }
                    Some(r)
                }
                Err(e) => {
                    tracing::error!("[civet] {}: {e}", labels.failed);
                    toaster(cx).push(
                        cx,
                        NewToast::error(labels.failed.clone()).body(git_error_message(&e.message)),
                        Some(FAILED_TOAST),
                    );
                    None
                }
            }
        })
    })
}

/// `gitErrorMessage`: the part of a git error worth a toast: without the
/// daemon's category prefix and git's `hint:` lines, the `error:` /
/// `fatal:` / `CONFLICT` / rejected lines first.
pub fn git_error_message(message: &str) -> String {
    let message = ["git: ", "invalid argument: ", "i/o: "]
        .iter()
        .find_map(|p| message.strip_prefix(p))
        .unwrap_or(message);
    let lines: Vec<&str> = message
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("hint:"))
        .collect();
    let key: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            [
                "error:",
                "fatal:",
                "CONFLICT",
                "! [",
                "Automatic merge failed",
            ]
            .iter()
            .any(|p| l.starts_with(p))
        })
        .collect();
    let pick = if key.is_empty() { lines } else { key };
    pick.iter()
        .map(|l| {
            l.strip_prefix("error: ")
                .or_else(|| l.strip_prefix("fatal: "))
                .unwrap_or(l)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `changePaths`: the paths an action on these entries names: both sides
/// of a staged rename.
pub fn change_paths(side: ChangeSide, changes: &[GitFileChange]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !out.iter().any(|x| x == p) {
            out.push(p.to_owned());
        }
    };
    for c in changes {
        add(&c.path);
        if side == ChangeSide::Staged
            && let Some(old) = &c.old_path
        {
            add(old);
        }
    }
    out
}

/// "1 file" / "3 files".
pub fn files(n: usize) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// `stageChanges`: stages (also marks conflicts resolved) or, for the
/// Staged group, unstages entries.
pub fn stage_changes(
    host: &str,
    worktree: &str,
    side: ChangeSide,
    changes: &[GitFileChange],
    cx: &mut App,
) -> Task<ActionResult> {
    let paths = change_paths(side, changes);
    let (action, labels) = match side {
        ChangeSide::Staged => (
            GitAction::Unstage { paths },
            Labels::new("Unstaging…", "Could not unstage"),
        ),
        ChangeSide::Conflicted => (
            GitAction::Stage { paths },
            Labels::new("Marking resolved…", "Could not mark resolved"),
        ),
        _ => (
            GitAction::Stage { paths },
            Labels::new("Staging…", "Could not stage"),
        ),
    };
    run_git_action(host, worktree, action, labels, cx)
}

/// Accepts one side of conflicts (the conflict row buttons).
pub fn accept_conflicts(
    host: &str,
    worktree: &str,
    changes: &[GitFileChange],
    side: ConflictSide,
    cx: &mut App,
) -> Task<ActionResult> {
    run_git_action(
        host,
        worktree,
        GitAction::AcceptConflict {
            paths: changes.iter().map(|c| c.path.clone()).collect(),
            side,
        },
        Labels::new("Resolving…", "Could not resolve the conflict"),
        cx,
    )
}

/// `discardChanges`: unstaged / untracked entries go back to the index
/// (untracked files are deleted), staged ones (`staged`, also "Discard
/// all") to HEAD. Offers Undo in a toast.
pub fn discard_changes(
    host: &str,
    worktree: &str,
    paths: Vec<String>,
    staged: bool,
    cx: &mut App,
) -> Task<()> {
    if paths.is_empty() {
        return Task::ready(());
    }
    let run = run_git_action(
        host,
        worktree,
        GitAction::Discard { paths, staged },
        Labels::new("Discarding…", "Could not discard changes"),
        cx,
    );
    let (host, worktree) = (host.to_owned(), worktree.to_owned());
    cx.spawn(async move |cx| {
        let Some(Some(snapshot)) = run.await else {
            return;
        };
        if snapshot.entries.is_empty() {
            return;
        }
        cx.update(|cx| discarded_toast(&host, &worktree, snapshot, cx));
    })
}

/// "Discarded …" with Undo.
fn discarded_toast(host: &str, worktree: &str, snapshot: GitDiscardSnapshot, cx: &mut App) {
    let n = snapshot.entries.len();
    let title = match snapshot.entries.as_slice() {
        [only] => format!(
            "{} {}",
            if only.untracked {
                "Deleted"
            } else {
                "Discarded changes to"
            },
            only.path.rsplit('/').next().unwrap_or(&only.path)
        ),
        _ => format!("Discarded changes to {}", files(n)),
    };
    let (h, w) = (host.to_owned(), worktree.to_owned());
    let toast = NewToast::info(title).action("Undo", move |_, cx| {
        run_git_action(
            &h,
            &w,
            GitAction::RestoreDiscarded(snapshot.clone()),
            Labels::new("Restoring…", "Could not undo the discard")
                .done(format!("Restored {}", files(n))),
            cx,
        )
        .detach();
    });
    toaster(cx).push(cx, toast, Some(UNDO_TOAST));
}

/// `discardAllPaths`: the paths "Discard all" names: every change but
/// conflicts.
pub fn discard_all_paths(status: &GitStatusInfo) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in change_paths(ChangeSide::Staged, &status.staged)
        .into_iter()
        .chain(change_paths(ChangeSide::Unstaged, &status.unstaged))
        .chain(change_paths(ChangeSide::Untracked, &status.untracked))
    {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// A commit's options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOpts {
    pub message: String,
    pub amend: bool,
    /// Stage everything first ("Commit all").
    pub all: bool,
}

/// `commitChanges`: resolves true if it committed.
pub fn commit_changes(host: &str, worktree: &str, opts: CommitOpts, cx: &mut App) -> Task<bool> {
    let subject = opts
        .message
        .trim()
        .split('\n')
        .next()
        .unwrap_or("")
        .to_owned();
    let labels = Labels {
        busy: if opts.amend {
            "Amending…"
        } else {
            "Committing…"
        }
        .into(),
        failed: if opts.amend {
            "Could not amend the commit"
        } else {
            "Could not commit"
        }
        .into(),
        done: Some(if subject.is_empty() {
            "Amended the last commit".into()
        } else {
            format!(
                "{}: {subject}",
                if opts.amend { "Amended" } else { "Committed" }
            )
        }),
    };
    let run = run_git_action(
        host,
        worktree,
        GitAction::Commit {
            message: opts.message,
            amend: opts.amend,
            all: opts.all,
        },
        labels,
        cx,
    );
    cx.spawn(async move |_| run.await.is_some())
}
