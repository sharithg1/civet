//! Control RPC (request/response on the control stream) and pushed events.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::agent::{AgentStatus, AgentStatusSource};
use crate::ids::{PaneId, RepoId, RequestId, WorktreeId};
use crate::prompts::{PromptTrigger, QueuedPrompt};
use crate::term::{ScrollbackPage, ScrollbackRequest, TermSize};

/// A repository known to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    /// Opaque id.
    pub id: RepoId,
    /// Display name (directory name by default).
    pub name: String,
    /// Absolute path of the main worktree (or bare repo dir) on the host.
    pub path: String,
    /// Default branch (`main`, `master`...) if it could be determined.
    pub default_branch: Option<String>,
}

/// What a registered project is ([`ProjectInfo`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProjectKind {
    /// A git repository: worktrees, sessions, changes.
    #[default]
    Git,
    /// A plain directory (not in a git repository). It has exactly one
    /// [`WorktreeInfo`], its root (`is_main`, no branch or head), whose
    /// files can be browsed and changed and which panes can run in; git
    /// requests and new worktrees in it are `Unsupported`. Once the
    /// directory holds a `.git` of its own, listing projects re-registers
    /// it as a [`ProjectKind::Git`] (a new RepoId, the same worktree id).
    Folder,
}

/// A registered project: a repository or a plain folder
/// ([`Request::ListProjects`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    /// Id, name and path (`default_branch` is None for a folder).
    pub repo: RepoInfo,
    /// Repository or folder.
    pub kind: ProjectKind,
}

/// One place a workspace points at ([`WorkspaceInfo::roots`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRoot {
    /// Absolute path on the host: a repository, worktree, folder or file.
    pub path: String,
    /// Name of its link in the workspace directory (the path's last
    /// component, numbered if another root has it: `app`, `app-2`).
    pub name: String,
    /// It is a directory (false for a file, and for a path that is gone).
    pub is_dir: bool,
    /// The path no longer exists.
    pub missing: bool,
}

/// A floating workspace: a place for ad-hoc tasks that is no repository or
/// folder of the user's. The daemon owns its directory
/// (`<state>/workspaces/<name>`), which holds a link to each root and
/// whatever the task leaves there.
///
/// To the worktree requests it is a [`ProjectKind::Folder`]:
/// [`Request::ListWorktrees`] with its id answers one [`WorktreeInfo`], the
/// workspace directory, which panes run in and whose files can be browsed
/// (through the links too); git requests are `Unsupported`. Panes in it get
/// [`crate::ENV_WORKSPACE_ROOTS`]. [`Request::ListRepos`] and
/// [`Request::ListProjects`] leave workspaces out, so clients that predate
/// them never see one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    /// Opaque id, in the same space as repository ids
    /// ([`Request::ListWorktrees`], [`Request::RemoveRepo`]).
    pub id: RepoId,
    /// Display name.
    pub name: String,
    /// Absolute path of the workspace directory on the host.
    pub path: String,
    /// What it points at, in the order added.
    pub roots: Vec<WorkspaceRoot>,
}

/// A git worktree of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    /// Opaque id (the canonical path).
    pub id: WorktreeId,
    /// Owning repository.
    pub repo: RepoId,
    /// Absolute path on the host.
    pub path: String,
    /// Checked-out branch short name; None if detached.
    pub branch: Option<String>,
    /// HEAD commit sha (hex), None for an unborn branch.
    pub head: Option<String>,
    /// True for the repository's main worktree.
    pub is_main: bool,
    /// True if the worktree is locked (`git worktree lock`).
    pub locked: bool,
}

/// State of a [`PullRequestInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PullRequestState {
    /// Open and ready for review.
    Open,
    /// Open as a draft.
    Draft,
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
}

/// A GitHub pull request whose head is a branch of the repository itself
/// (not a fork), as `gh pr list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestInfo {
    /// PR number.
    pub number: u64,
    /// Head branch name.
    pub branch: String,
    /// Title.
    pub title: String,
    /// Web URL.
    pub url: String,
    /// State.
    pub state: PullRequestState,
}

/// Why a worktree looks finished with ([`WorktreeLifecycle::stale`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StaleReason {
    /// The branch was merged into the default branch: its tip is in the
    /// default branch's history without being on its first-parent line
    /// (a fresh branch that never left the default branch is not merged).
    Merged,
    /// The branch has commits of its own and an upstream that is configured
    /// but no longer on the remote (deleted after its PR, `fetch --prune`d).
    /// Only once the branch is known to have been pushed (it has a PR, or
    /// this daemon saw the upstream exist): Civet configures the upstream of
    /// a new branch before its first push.
    UpstreamGone,
    /// The branch's newest pull request was merged.
    PullRequestMerged,
    /// The branch's newest pull request was closed without merging.
    PullRequestClosed,
}

/// Where a worktree's branch stands against the default branch and its
/// upstream, and whether it looks stale ([`Request::WorktreeLifecycle`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeLifecycle {
    /// Worktree.
    pub worktree: WorktreeId,
    /// Checked-out branch; None if detached.
    pub branch: Option<String>,
    /// Commits on HEAD that [`RepoLifecycle::base`] lacks (0 without a base).
    pub ahead: u64,
    /// Commits on the base that HEAD lacks.
    pub behind: u64,
    /// Remote-tracking branch of the upstream (`origin/feat`), also when it
    /// is gone.
    pub upstream: Option<String>,
    /// Commits on HEAD the upstream lacks (0 if there is none or it is gone).
    pub upstream_ahead: u64,
    /// Commits on the upstream HEAD lacks.
    pub upstream_behind: u64,
    /// The upstream is configured but its remote-tracking branch is missing.
    pub upstream_gone: bool,
    /// Commits on HEAD that neither the base nor any remote-tracking branch
    /// has (would be lost with the branch).
    pub unpushed: u64,
    /// Paths with uncommitted changes, untracked files included; None unless
    /// `review` was asked.
    pub dirty: Option<u64>,
    /// The branch's newest pull request; None unless `review` was asked and
    /// `gh` answered.
    pub pull_request: Option<PullRequestInfo>,
    /// Why the worktree looks stale; empty if it does not. Always empty for
    /// the main worktree, a detached HEAD and the default branch itself.
    pub stale: Vec<StaleReason>,
}

/// Every worktree of a repository with its [`WorktreeLifecycle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoLifecycle {
    /// What `ahead` / `behind` and `Merged` are measured against: the
    /// default branch's remote-tracking branch (`origin/main`) if it exists,
    /// else the local one (`main`); None if there is no default branch.
    pub base: Option<String>,
    /// One per worktree, in `git worktree list` order.
    pub worktrees: Vec<WorktreeLifecycle>,
    /// `fetch` was asked and failed (offline...): the counts are from the
    /// last fetch.
    pub fetch_error: Option<String>,
    /// `review` was asked but `gh` could not list pull requests (not
    /// installed, not logged in, not a GitHub repository).
    pub pull_requests_error: Option<String>,
}

/// How [`Request::UpdateWorktree`] brings in the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateStrategy {
    /// `git rebase <base>`: linear history, but a pushed branch then needs
    /// a force push.
    Rebase,
    /// `git merge <base>`: a merge commit; safe for a pushed branch.
    Merge,
}

/// What [`Request::UpdateWorktree`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateOutcome {
    /// HEAD already contained the base; nothing changed.
    UpToDate,
    /// Rebased onto / merged the base.
    Updated,
    /// The merge stopped with conflicts, left in the worktree to resolve
    /// (Changes tab) and commit, or `git merge --abort`.
    MergeConflicts,
    /// The rebase hit conflicts and was aborted: nothing changed.
    RebaseConflicts,
}

/// Result of [`Request::UpdateWorktree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeUpdate {
    /// What the worktree was updated from (`origin/main`).
    pub base: String,
    /// What happened.
    pub outcome: UpdateOutcome,
    /// Conflicting paths (for either conflict outcome); empty otherwise.
    pub conflicts: Vec<String>,
}

/// State of one CI check of a pull request, or of all of them
/// ([`PullRequestDetail::checks_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    /// Queued, running or waiting.
    Pending,
    /// Succeeded.
    Passed,
    /// Failed, errored, timed out or needs action.
    Failed,
    /// Skipped or neutral.
    Skipped,
    /// Cancelled (counts as neither passed nor failed).
    Cancelled,
}

/// One CI check (a GitHub check run or commit status) on a pull request's
/// head commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCheck {
    /// Check run name or status context.
    pub name: String,
    /// State.
    pub state: CheckState,
    /// Details page, if any.
    pub url: Option<String>,
}

/// A pull request's overall review state (GitHub's `reviewDecision`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDecision {
    /// Approved by the required reviewers.
    Approved,
    /// A reviewer requested changes.
    ChangesRequested,
    /// Review required before it can merge.
    ReviewRequired,
}

/// An unresolved review thread (comments on a line of the diff).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewThread {
    /// File, relative to the repository root.
    pub path: String,
    /// Line in the file, if the thread is on one (None for an outdated
    /// thread or a file comment).
    pub line: Option<u64>,
    /// The commented code changed since.
    pub outdated: bool,
    /// Author login of the first comment.
    pub author: String,
    /// The first comment as plain text (HTML comments and tags left out),
    /// at most [`crate::MAX_REVIEW_COMMENT_CHARS`] characters.
    pub body: String,
    /// Web URL of the first comment.
    pub url: String,
    /// Comments in the thread.
    pub comments: u64,
}

/// The pull request of a worktree's branch with its CI and review state
/// ([`Request::PullRequestDetail`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestDetail {
    /// Number, branch, title, URL and state.
    pub pr: PullRequestInfo,
    /// Base branch.
    pub base: String,
    /// Summary of `checks`: any failed → Failed, else any pending →
    /// Pending, else Passed; None without checks.
    pub checks_state: Option<CheckState>,
    /// CI checks on the head commit.
    pub checks: Vec<PullRequestCheck>,
    /// Review decision; None if the repository requires no reviews and
    /// nobody reviewed yet.
    pub review_decision: Option<ReviewDecision>,
    /// Reviewers whose latest review approves.
    pub approvals: u64,
    /// Reviewers whose latest review requests changes.
    pub changes_requested: u64,
    /// Conversation comments (not review comments).
    pub comments: u64,
    /// Unresolved review threads.
    pub unresolved_threads: u64,
    /// Those threads, oldest first; empty unless asked for.
    pub threads: Vec<ReviewThread>,
}

/// Open a pull request for a worktree's branch
/// ([`Request::CreatePullRequest`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePullRequest {
    /// Worktree; its branch is the head, and must be pushed.
    pub worktree: WorktreeId,
    /// Title; empty fills title and body from the commits (`--fill`).
    pub title: String,
    /// Body (Markdown).
    pub body: String,
    /// Base branch; None: the repository's default branch.
    pub base: Option<String>,
    /// Open it as a draft.
    pub draft: bool,
}

/// Kind of a [`FileEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    /// Regular file (or anything else that is neither a directory nor a
    /// symlink: fifo, socket...).
    File,
    /// Directory.
    Dir,
    /// Symbolic link (not followed).
    Symlink,
}

/// One entry of a directory listing ([`Request::ListFiles`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    /// File name (no directory part).
    pub name: String,
    /// Kind, from `lstat`.
    pub kind: FileKind,
    /// Size in bytes (`lstat`); 0 for directories.
    pub size: u64,
    /// True if git ignores it (only listed when ignored entries are asked
    /// for).
    pub ignored: bool,
}

/// One directory level of a worktree ([`Response::Files`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirListing {
    /// Directories first, then by name (case-insensitive).
    pub entries: Vec<FileEntry>,
    /// True if the directory had more than [`crate::MAX_DIR_ENTRIES`]
    /// entries and the rest were left out.
    pub truncated: bool,
}

/// Read-only preview of a file ([`Response::FilePreview`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePreview {
    /// Size of the whole file in bytes.
    pub size: u64,
    /// True if the file looks binary (a NUL byte in its first 8 KiB);
    /// `text` is then empty.
    pub binary: bool,
    /// True if only the first `max_bytes` were read.
    pub truncated: bool,
    /// Contents as UTF-8 (invalid sequences replaced).
    pub text: String,
}

/// Every file of a worktree, for quick-open ([`Response::AllFiles`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileList {
    /// Paths relative to the worktree root (`/`-separated), sorted.
    pub paths: Vec<String>,
    /// True if there were more than [`crate::MAX_ALL_FILES`].
    pub truncated: bool,
}

/// One change to a worktree's files ([`Request::FileOp`]). Paths follow the
/// rules of [`Request::ListFiles`], and none may name `.git` or anything
/// inside it. Nothing is overwritten: a target that already exists is
/// `AlreadyExists`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FileOp {
    /// Create an empty file (its directory must exist).
    CreateFile {
        /// New file.
        path: String,
    },
    /// Create a directory (its parent must exist).
    CreateDir {
        /// New directory.
        path: String,
    },
    /// Rename or move a file or directory (a symlink itself, not its
    /// target). A case-only rename of the same file is allowed.
    Move {
        /// Existing entry.
        from: String,
        /// New path.
        to: String,
    },
    /// Copy a file or directory tree (symlinks copied as symlinks, `.git`
    /// entries left out).
    Copy {
        /// Existing entry.
        from: String,
        /// New path.
        to: String,
    },
    /// Move a file or directory to the daemon's trash (under its state
    /// directory, not the worktree); [`FileOpResult::trash_id`] restores it.
    /// Old trash is purged after a while.
    Trash {
        /// Existing entry.
        path: String,
    },
    /// Put a trashed entry back at its old path (which must be free).
    Restore {
        /// From the [`FileOp::Trash`] result.
        trash_id: String,
    },
    /// Create a file with these contents (e.g. dropped from Finder), at
    /// most [`crate::MAX_UPLOAD_BYTES`].
    Write {
        /// New file.
        path: String,
        /// Contents.
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
}

/// Outcome of a [`Request::FileOp`] ([`Response::FileOpDone`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOpResult {
    /// The path the op created or changed, relative to the worktree root
    /// (for [`FileOp::Restore`]: where the entry is back).
    pub path: String,
    /// Set by [`FileOp::Trash`]: pass it to [`FileOp::Restore`].
    pub trash_id: Option<String>,
}

/// Outcome of a [`Request::SaveFile`] ([`Response::FileSaved`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FileSaveResult {
    /// The file now holds the data.
    Saved {
        /// [`crate::content_hash`] of what was written: the `expected` of
        /// the next save.
        hash: String,
        /// Bytes written.
        size: u64,
    },
    /// Nothing was written: the file is no longer what the client last
    /// read (someone else changed or deleted it).
    Changed {
        /// [`crate::content_hash`] of the file as it is now; None if it is
        /// gone.
        hash: Option<String>,
    },
}

/// A slice of a file ([`Response::FileChunk`]), for downloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChunk {
    /// Size of the whole file in bytes.
    pub size: u64,
    /// Bytes from the requested offset; empty at the end of the file.
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

/// A slice of a file anywhere on the host ([`Response::HostFileChunk`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFileChunk {
    /// The file's canonical absolute path (`~`, `cwd` and symlinks
    /// resolved).
    pub path: String,
    /// Size of the whole file in bytes.
    pub size: u64,
    /// Bytes from the requested offset; empty at the end of the file.
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

/// One subdirectory in a [`HostDirListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDir {
    /// Directory name (no parent part).
    pub name: String,
    /// True if it holds a `.git` (a repository or worktree root) or is a
    /// bare repository.
    pub git_repo: bool,
}

/// Subdirectories of a host directory, for path completion
/// ([`Response::Dirs`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDirListing {
    /// The directory listed: absolute, `~` expanded (not canonicalized).
    pub path: String,
    /// Sorted by name (case-insensitive); hidden ones included. Symlinks
    /// to directories count as directories.
    pub dirs: Vec<HostDir>,
    /// True if there were more than [`crate::MAX_DIR_ENTRIES`].
    pub truncated: bool,
}

/// How a file changed, in a [`GitFileChange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitChangeKind {
    /// Content (or mode) changed.
    Modified,
    /// New file (staged, or intent-to-add).
    Added,
    /// Deleted.
    Deleted,
    /// Renamed from `old_path`.
    Renamed,
    /// Copied from `old_path`.
    Copied,
    /// File type changed (regular file, symlink, submodule).
    TypeChanged,
    /// Not tracked by git (and not ignored).
    Untracked,
    /// Unmerged (merge / rebase conflict).
    Conflicted,
}

/// One changed path of a worktree, as [`Request::GitStatus`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileChange {
    /// Path relative to the worktree root (`/`-separated).
    pub path: String,
    /// Source path of a rename or copy.
    pub old_path: Option<String>,
    /// Kind of change.
    pub kind: GitChangeKind,
    /// Added lines; None if binary or not counted.
    pub additions: Option<u64>,
    /// Deleted lines; None if binary or not counted.
    pub deletions: Option<u64>,
}

/// A worktree's `git status`: index vs. HEAD (`staged`), working tree vs.
/// index (`unstaged`), untracked and unmerged files. A path can be both
/// staged and unstaged. Sorted by path within each list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusInfo {
    /// Changes in the index.
    pub staged: Vec<GitFileChange>,
    /// Changes in the working tree not yet staged.
    pub unstaged: Vec<GitFileChange>,
    /// Untracked files (each file, not just directories).
    pub untracked: Vec<GitFileChange>,
    /// Unmerged paths.
    pub conflicted: Vec<GitFileChange>,
    /// True if entries beyond [`crate::MAX_GIT_STATUS_ENTRIES`] were left out.
    pub truncated: bool,
}

/// One file's diff, as [`Request::GitDiff`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitDiffInfo {
    /// Requested path.
    pub path: String,
    /// git considers the file binary (`diff` is empty).
    pub binary: bool,
    /// The patch is over [`crate::MAX_GIT_DIFF_BYTES`] or
    /// [`crate::MAX_GIT_DIFF_LINES`] changed lines (`diff` is empty).
    pub too_large: bool,
    /// Added lines; None if binary.
    pub additions: Option<u64>,
    /// Deleted lines; None if binary.
    pub deletions: Option<u64>,
    /// `git diff` output for the file (headers and hunks); empty if there
    /// is no change, or if `binary` / `too_large`.
    pub diff: String,
}

/// A worktree's branch and how it relates to its upstream, as
/// [`Request::GitBranch`] reports it (the Changes tab header).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBranchInfo {
    /// Checked-out branch; None if HEAD is detached.
    pub branch: Option<String>,
    /// HEAD commit; None on an unborn branch.
    pub head: Option<String>,
    /// Remote-tracking branch of the upstream (`origin/feat`); None without
    /// one, or while it is configured but not pushed yet.
    pub upstream: Option<String>,
    /// Commits on HEAD that the upstream lacks (0 without an upstream).
    pub ahead: u64,
    /// Commits on the upstream that HEAD lacks.
    pub behind: u64,
    /// HEAD has a parent and is not on its upstream, so
    /// [`GitAction::UndoCommit`] may undo it.
    pub can_undo_commit: bool,
    /// Stash entries made on this branch (the only ones
    /// [`GitAction::StashPop`] pops; the stash list is shared by every
    /// worktree of the repository).
    pub stashes: u64,
    /// The repository has a remote to push to.
    pub has_remote: bool,
}

/// A blob in the repository's object database and the mode to restore it
/// with (`0o100644`, `0o100755` or `0o120000` for a symlink).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBlobRef {
    /// Object id (hex).
    pub oid: String,
    /// git file mode.
    pub mode: u32,
}

/// One path's state before a [`GitAction::Discard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitDiscardEntry {
    /// Path relative to the worktree root.
    pub path: String,
    /// Working-tree content; None if the file did not exist.
    pub file: Option<GitBlobRef>,
    /// The discard also reset the index for this path, which held `index`
    /// (None: the path was not in the index).
    pub restore_index: bool,
    /// Index entry before the discard (meaningful if `restore_index`).
    pub index: Option<GitBlobRef>,
    /// The file was untracked (the discard deleted it).
    pub untracked: bool,
}

/// What a [`GitAction::Discard`] overwrote, so [`GitAction::RestoreDiscarded`]
/// can put it back. Contents are written to the object database
/// (`git hash-object -w`) before anything is touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitDiscardSnapshot {
    /// One entry per discarded path.
    pub entries: Vec<GitDiscardEntry>,
}

/// Which side of a merge conflict to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictSide {
    /// The checked-out branch (`git checkout --ours`).
    Ours,
    /// The branch being merged in (`git checkout --theirs`).
    Theirs,
}

/// A git write operation on a worktree ([`Request::GitAction`]). Paths are
/// relative to the worktree root, may not leave it and never name `.git`.
/// Append-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum GitAction {
    /// `git add -A` the paths (also marks conflicts resolved).
    Stage {
        /// Paths.
        paths: Vec<String>,
    },
    /// Reset the paths' index entries to HEAD (`git reset`).
    Unstage {
        /// Paths (both sides of a rename).
        paths: Vec<String>,
    },
    /// Throw away changes: the working tree goes back to the index, or with
    /// `staged` index and working tree back to HEAD; untracked files are
    /// deleted. -> [`Response::GitDiscarded`] with what was overwritten.
    /// Unmerged paths are refused.
    Discard {
        /// Paths (both sides of a staged rename).
        paths: Vec<String>,
        /// Also discard staged changes.
        staged: bool,
    },
    /// Put back what a [`GitAction::Discard`] overwrote.
    RestoreDiscarded(GitDiscardSnapshot),
    /// `git commit`; with `all`, everything (untracked files too) is staged
    /// first. With `amend`, an empty message keeps the last one.
    Commit {
        /// Commit message.
        message: String,
        /// `--amend`.
        amend: bool,
        /// Stage all changes first.
        all: bool,
    },
    /// Resolve conflicts by taking one side's version of each path (or
    /// removing the path if that side deleted it), and stage the result.
    AcceptConflict {
        /// Unmerged paths.
        paths: Vec<String>,
        /// Side to keep.
        side: ConflictSide,
    },
    /// `git push`; a branch without an upstream is pushed to the remote of
    /// the same name and tracks it (`-u`).
    Push,
    /// `git pull` from the upstream (a merge unless `pull.rebase` /
    /// `pull.ff` say otherwise).
    Pull,
    /// `git fetch`.
    Fetch,
    /// `git reset --soft HEAD~1`, only while HEAD is `head` and not on the
    /// upstream (see [`GitBranchInfo::can_undo_commit`]).
    UndoCommit {
        /// The commit the client means to undo.
        head: String,
    },
    /// `git stash push -u` of every change.
    StashAll,
    /// Apply and drop the newest stash entry made on this branch.
    StashPop,
}

/// Per-project settings for new worktrees ([`Request::GetWorktreeTemplate`]).
/// Every field is optional: None = not set here (the next source applies),
/// while an empty value is set and means "nothing". The sources, highest
/// first: the template saved on the host ([`Request::SetWorktreeTemplate`],
/// from the desktop's project settings), then `.civet/worktree.toml` in
/// the repository's main checkout (committed and shared). See
/// `docs/WORKTREE_TEMPLATES.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeTemplate {
    /// Script run in a "Setup" pane in every new worktree ([`Request::SetupWorktree`]):
    /// `sh`, unless it starts with a `#!` line.
    pub setup: Option<String>,
    /// Paths relative to the main checkout copied into a new worktree
    /// (files or directories; `*` and `?` match within one path component).
    /// Files the worktree already has are kept.
    pub copy: Option<Vec<String>>,
    /// Command line of the first agent (e.g. `claude --model opus`).
    pub agent: Option<String>,
    /// Default first prompt of the first agent (prepended to a handoff's brief).
    pub prompt: Option<String>,
}

/// The template of a repository and where its fields come from (reply to
/// [`Request::GetWorktreeTemplate`] and [`Request::SetWorktreeTemplate`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeTemplateInfo {
    /// Repository.
    pub repo: RepoId,
    /// Saved on the host (the desktop's project settings).
    pub host: WorktreeTemplate,
    /// Absolute path of the repository file (`<main>/.civet/worktree.toml`).
    pub file_path: String,
    /// Parsed repository file; None if it does not exist or does not parse.
    pub file: Option<WorktreeTemplate>,
    /// Why the repository file could not be read or parsed.
    pub file_error: Option<String>,
    /// What new worktrees use: `host` fields over `file` fields.
    pub effective: WorktreeTemplate,
}

/// What [`Request::SetupWorktree`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSetup {
    /// The effective template applied (its `agent` and `prompt` are for
    /// the caller, who starts the agent).
    pub template: WorktreeTemplate,
    /// Paths copied from the main checkout (relative).
    pub copied: Vec<String>,
    /// Problems that did not stop the setup (a listed file missing in the
    /// main checkout, a copy that failed, a bad repository file).
    pub warnings: Vec<String>,
    /// `CIVET_PORT` of the worktree (see [`crate::ENV_PORT`]).
    pub port: Option<u16>,
    /// The pane running the setup script, if the template has one.
    pub setup_pane: Option<PaneInfo>,
}

/// Program + argv for a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandSpec {
    /// Executable (looked up in PATH if not absolute).
    pub program: String,
    /// Arguments (not including the program).
    pub args: Vec<String>,
}

impl CommandSpec {
    /// Convenience constructor.
    pub fn new<I, S>(program: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// Adds an agent's first prompt, so that no flag before it takes it as
    /// its value: `claude --rc "Fix it"` names the session "Fix it" and
    /// starts without a prompt (`--add-dir` and Codex's `-i` do the same).
    ///
    /// * `claude`, `codex`: after `--`.
    /// * Claude Code by path: before the flags. The daemon appends its
    ///   `--settings` to that argv, which must not land after a `--`.
    /// * Another program (a wrapper, `npx`): last, as its flags are its own.
    pub fn push_prompt(&mut self, prompt: impl Into<String>) {
        let prompt = prompt.into();
        let base = self.program.rsplit('/').next().unwrap_or_default();
        if self.program == "claude" || base == "codex" {
            if !self.args.iter().any(|a| a == "--") {
                self.args.push("--".to_owned());
            }
            self.args.push(prompt);
        } else if base.eq_ignore_ascii_case("claude") {
            self.args.insert(0, prompt);
        } else {
            self.args.push(prompt);
        }
    }
}

#[cfg(test)]
mod command_tests {
    use super::CommandSpec;

    #[test]
    fn a_prompt_is_never_a_flags_value() {
        let args = |program: &str, args: &[&str]| {
            let mut c = CommandSpec::new(program, args.iter().copied());
            c.push_prompt("- fix it");
            c.args
        };
        assert_eq!(args("claude", &["--rc"]), ["--rc", "--", "- fix it"]);
        assert_eq!(args("claude", &[]), ["--", "- fix it"]);
        assert_eq!(args("claude", &["--rc", "--"]), ["--rc", "--", "- fix it"]);
        assert_eq!(
            args("/x/codex", &["-i", "a"]),
            ["-i", "a", "--", "- fix it"]
        );
        assert_eq!(args("/x/claude", &["--rc"]), ["- fix it", "--rc"]);
        assert_eq!(args("my-agent", &["--flag"]), ["--flag", "- fix it"]);
    }
}

/// Parameters for [`Request::SpawnPane`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnPaneRequest {
    /// Worktree the pane belongs to (used for grouping in the sidebar and as
    /// the default cwd).
    pub worktree: Option<WorktreeId>,
    /// Working directory; defaults to the worktree path, else `$HOME`.
    pub cwd: Option<String>,
    /// Command to run; None = the user's login shell.
    pub command: Option<CommandSpec>,
    /// Extra environment variables (added to the daemon's environment;
    /// `TERM=xterm-256color` and `CIVET_PANE_ID` are always set).
    pub env: Vec<(String, String)>,
    /// Initial terminal size.
    pub size: TermSize,
    /// Optional display title.
    pub title: Option<String>,
    /// Agent kind hint for status detection, e.g. `"claude"`, `"codex"`, or
    /// None for a plain shell / unknown CLI.
    pub agent: Option<String>,
}

/// Parameters for [`Request::LaunchAgent`]: create a new worktree (new
/// branch) and start an agent CLI in it, in one round trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchAgentRequest {
    /// Repository to branch from.
    pub repo: RepoId,
    /// New branch name (also the default worktree directory name, with `/`
    /// replaced by `-`). Must not exist yet, unless it still points at the
    /// base and is not checked out anywhere (then it is reused).
    pub branch: String,
    /// Rev to branch from; None = the repo's default branch (else HEAD).
    pub base: Option<String>,
    /// Worktree directory; None = daemon's default layout (see
    /// [`Request::CreateWorktree`]).
    pub worktree_path: Option<String>,
    /// Agent CLI to run, e.g. `claude` / `codex` with args. Run through the
    /// user's login shell (`$SHELL -lc`) so PATH from shell rc files applies.
    pub command: CommandSpec,
    /// Extra environment variables (see [`SpawnPaneRequest::env`]).
    pub env: Vec<(String, String)>,
    /// Initial terminal size.
    pub size: TermSize,
    /// Display title; None = branch name.
    pub title: Option<String>,
    /// Agent kind hint (`"claude"`, `"codex"`, ...) for status detection.
    pub agent: Option<String>,
}

/// Snapshot of a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneInfo {
    /// Pane id.
    pub id: PaneId,
    /// Owning worktree, if any.
    pub worktree: Option<WorktreeId>,
    /// Working directory at spawn time.
    pub cwd: String,
    /// argv (program first).
    pub command: Vec<String>,
    /// Current title (from OSC 0/2 or the spawn request).
    pub title: String,
    /// Current size.
    pub size: TermSize,
    /// Agent kind hint from the spawn request.
    pub agent: Option<String>,
    /// Current agent status.
    pub status: AgentStatus,
    /// Exit code once the process has exited; None while running (or if
    /// killed by a signal, in which case `exited` is still true).
    pub exit_code: Option<i32>,
    /// True once the process has exited. The pane (and its screen and
    /// scrollback) stays readable until killed.
    pub exited: bool,
    /// Creation time, ms since epoch.
    pub created_at_ms: u64,
    /// Current screen state number.
    pub state: u64,
}

impl PaneInfo {
    /// An agent chat: no terminal, its contents are read with
    /// [`Request::ReadChat`]. A terminal always has a size.
    pub fn is_chat(&self) -> bool {
        self.size.cols == 0 && self.size.rows == 0
    }
}

/// Signal used by [`Request::KillPane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KillSignal {
    /// SIGHUP (default; what closing a terminal sends).
    #[default]
    Hangup,
    /// SIGTERM.
    Terminate,
    /// SIGKILL.
    Kill,
}

/// Result of [`Request::SubscribePane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeInfo {
    /// Pane.
    pub pane: PaneId,
    /// Server's current state number.
    pub state: u64,
    /// Current size.
    pub size: TermSize,
    /// Current `history_lines` (see [`crate::ScreenUpdate`]).
    pub history_lines: u64,
    /// Highest input seq from this client already applied; the client resends
    /// anything after it and continues numbering from `last_input_seq + 1`.
    pub last_input_seq: u64,
}

/// Daemon metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    /// `civetd` version.
    pub daemon_version: String,
    /// Protocol version.
    pub proto_version: u32,
    /// Process id.
    pub pid: u32,
    /// Daemon instance id (see [`crate::ServerHello::instance_id`]).
    pub instance_id: u64,
    /// Start time, ms since epoch.
    pub started_at_ms: u64,
    /// Host name.
    pub hostname: String,
}

/// Control requests, client -> daemon. Append-only (see crate docs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    /// Liveness / RTT probe. -> [`Response::Pong`]
    Ping {
        /// Echoed back.
        nonce: u64,
    },
    /// -> [`Response::DaemonInfo`]
    GetDaemonInfo,
    /// Git repositories only (folder projects are left out, so clients that
    /// predate them never see one). -> [`Response::Repos`]
    ListRepos,
    /// Register a repository by path on the host. -> [`Response::Repo`]
    AddRepo {
        /// Path to any directory inside the repo (or a bare repo).
        path: String,
    },
    /// -> [`Response::Worktrees`]
    ListWorktrees {
        /// Repository.
        repo: RepoId,
    },
    /// `git worktree add`. -> [`Response::Worktree`]
    CreateWorktree {
        /// Repository.
        repo: RepoId,
        /// Branch to check out in the new worktree.
        branch: String,
        /// If set, create `branch` from this rev (branch/sha); if None,
        /// `branch` must already exist (or is created from HEAD if missing).
        base: Option<String>,
        /// Target directory; None = daemon's default layout
        /// (`<state dir>/worktrees/<repo-name>/<branch>`; older daemons:
        /// `<repo-parent>/<repo-name>-worktrees/<branch>`).
        path: Option<String>,
    },
    /// `git worktree remove`. -> [`Response::Ok`]
    RemoveWorktree {
        /// Worktree.
        worktree: WorktreeId,
        /// Remove even if dirty.
        force: bool,
    },
    /// Start a PTY. -> [`Response::PaneSpawned`]
    SpawnPane(SpawnPaneRequest),
    /// -> [`Response::Ok`]
    ResizePane {
        /// Pane.
        pane: PaneId,
        /// New size.
        size: TermSize,
    },
    /// Signal the process and drop the pane. -> [`Response::Ok`]
    KillPane {
        /// Pane.
        pane: PaneId,
        /// Signal.
        signal: KillSignal,
    },
    /// -> [`Response::Panes`]
    ListPanes,
    /// Start receiving [`crate::ScreenUpdate`]s for a pane.
    /// -> [`Response::Subscribed`]; the daemon then sends a first update that
    /// is a `Diff` from `known_state` if it still holds that snapshot for this
    /// client, else `Full`. Sending it again for an already-subscribed pane
    /// resets the baseline the same way (use `known_state: None` to force a
    /// `Full`, e.g. after the client dropped a `Diff` whose `base_state` did
    /// not match). The first update may arrive before the response.
    SubscribePane {
        /// Pane.
        pane: PaneId,
        /// Last state the client rendered (from a previous connection), if any.
        known_state: Option<u64>,
    },
    /// Stop screen updates for a pane. -> [`Response::Ok`]
    UnsubscribePane {
        /// Pane.
        pane: PaneId,
    },
    /// Scrollback over the control stream (alternative to a dedicated
    /// scrollback stream). -> [`Response::Scrollback`]
    FetchScrollback(ScrollbackRequest),
    /// Override a pane's agent status (e.g. user dismissed "done").
    /// -> [`Response::Ok`]
    SetAgentStatus {
        /// Pane.
        pane: PaneId,
        /// New status.
        status: AgentStatus,
    },
    /// Create a worktree on a new branch and spawn an agent in it.
    /// -> [`Response::AgentLaunched`]. If the spawn fails, the worktree is
    /// left in place and the error is returned (code `Spawn`).
    LaunchAgent(LaunchAgentRequest),
    /// Unregister a repository (does not touch files or worktrees).
    /// -> [`Response::Ok`]
    RemoveRepo {
        /// Repository.
        repo: RepoId,
    },
    /// Store a file the user dropped on a pane (e.g. an image for an agent)
    /// in a fresh daemon-side temp directory. -> [`Response::FileUploaded`].
    /// Clients send it only to daemons of at least
    /// [`crate::UPLOAD_FILE_MIN_DAEMON_VERSION`]; at most
    /// [`crate::MAX_UPLOAD_BYTES`] of data.
    UploadFile {
        /// Original file name (basename only; the daemon sanitizes it).
        name: String,
        /// File contents.
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    /// The repository's recent pull requests (`gh pr list` on the host,
    /// newest first; fork PRs left out). -> [`Response::PullRequests`].
    /// Clients send it only to daemons of at least
    /// [`crate::LIST_PULL_REQUESTS_MIN_DAEMON_VERSION`].
    ListPullRequests {
        /// Repository.
        repo: RepoId,
    },
    /// One directory level of a worktree, gitignored entries left out
    /// unless `include_ignored` (`.git` never listed). -> [`Response::Files`].
    /// Paths are relative to the worktree root and may not leave it
    /// (`..`, absolute paths and symlinks out are `InvalidArgument`).
    /// Clients send it only to daemons of at least
    /// [`crate::LIST_FILES_MIN_DAEMON_VERSION`] (also [`Request::ReadFile`],
    /// [`Request::ListAllFiles`]).
    ListFiles {
        /// Worktree.
        worktree: WorktreeId,
        /// Directory relative to the worktree root (`""` = the root).
        dir: String,
        /// Also list (and flag) gitignored entries.
        include_ignored: bool,
    },
    /// The start of a file, for a read-only preview.
    /// -> [`Response::FilePreview`]. Same path rules as
    /// [`Request::ListFiles`].
    ReadFile {
        /// Worktree.
        worktree: WorktreeId,
        /// File relative to the worktree root.
        path: String,
        /// Read at most this much (capped at
        /// [`crate::MAX_FILE_PREVIEW_BYTES`]).
        max_bytes: u64,
    },
    /// Every tracked and untracked, not ignored file of a worktree (`git
    /// ls-files -co --exclude-standard`), for quick-open.
    /// -> [`Response::AllFiles`]
    ListAllFiles {
        /// Worktree.
        worktree: WorktreeId,
    },
    /// The worktree's changes (`git status`, line counts from
    /// `git diff --numstat`). -> [`Response::GitStatus`]. Clients send it
    /// only to daemons of at least [`crate::GIT_STATUS_MIN_DAEMON_VERSION`].
    GitStatus {
        /// Worktree.
        worktree: WorktreeId,
    },
    /// One file's unified diff: index vs. HEAD if `staged`, else working
    /// tree vs. index (an untracked file against nothing). -> [`Response::GitDiff`].
    /// Gated like [`Request::GitStatus`].
    GitDiff {
        /// Worktree.
        worktree: WorktreeId,
        /// Path relative to the worktree root (as in [`GitFileChange`]).
        path: String,
        /// Source path of a rename / copy, to diff the pair.
        old_path: Option<String>,
        /// Index vs. HEAD instead of working tree vs. index.
        staged: bool,
        /// Context lines around each hunk (`-U`).
        context_lines: u32,
    },
    /// The worktree's branch, upstream and ahead / behind counts.
    /// -> [`Response::GitBranch`]. Clients send it only to daemons of at
    /// least [`crate::GIT_ACTIONS_MIN_DAEMON_VERSION`] (also
    /// [`Request::GitAction`]).
    GitBranch {
        /// Worktree.
        worktree: WorktreeId,
    },
    /// Run a git write operation in the worktree. -> [`Response::Ok`], or
    /// [`Response::GitDiscarded`] for [`GitAction::Discard`]. git's own
    /// refusals (nothing to commit, push rejected, conflicts) are `Git`
    /// errors carrying its message.
    GitAction {
        /// Worktree.
        worktree: WorktreeId,
        /// What to do.
        action: GitAction,
    },
    /// Create, rename / move, copy, trash or restore worktree files.
    /// -> [`Response::FileOpDone`]. Clients send it only to daemons of at
    /// least [`crate::FILE_OPS_MIN_DAEMON_VERSION`] (also
    /// [`Request::ReadFileChunk`]).
    FileOp {
        /// Worktree.
        worktree: WorktreeId,
        /// The operation.
        op: FileOp,
    },
    /// Up to `len` bytes of a regular file from `offset` (capped at
    /// [`crate::MAX_FILE_CHUNK_BYTES`]), for downloading it whole.
    /// -> [`Response::FileChunk`]. Same path rules as [`Request::ReadFile`].
    ReadFileChunk {
        /// Worktree.
        worktree: WorktreeId,
        /// File relative to the worktree root.
        path: String,
        /// Start, in bytes.
        offset: u64,
        /// Most bytes wanted.
        len: u64,
    },
    /// Every registered project, repositories and folders.
    /// -> [`Response::Projects`]. Clients send it only to daemons of at
    /// least [`crate::PROJECTS_MIN_DAEMON_VERSION`] (also
    /// [`Request::AddProject`]); older ones only have
    /// [`Request::ListRepos`].
    ListProjects,
    /// Register the git repository containing `path`, like
    /// [`Request::AddRepo`], or, if `path` is in no git repository, the
    /// directory itself as a [`ProjectKind::Folder`].
    /// -> [`Response::Project`]
    AddProject {
        /// Any directory.
        path: String,
    },
    /// The subdirectories of any directory on the host, for completing a
    /// path (the desktop's "Add project" folder field). -> [`Response::Dirs`].
    /// Clients send it only to daemons of at least
    /// [`crate::LIST_DIRS_MIN_DAEMON_VERSION`].
    ListDirs {
        /// Absolute, or `~` / `~/...`; anything else is relative to the
        /// home directory.
        path: String,
    },
    /// CPU, memory, disk, network and GPU use of the host (see
    /// [`crate::stats`]). -> [`Response::HostStats`]. Clients send it only
    /// to daemons of at least [`crate::HOST_STATS_MIN_DAEMON_VERSION`].
    HostStats {
        /// Newest [`crate::StatsSample::seq`] the client has; only newer
        /// samples come back. None: the whole history.
        since: Option<u64>,
        /// Also list processes and the panes they belong to (costlier:
        /// the daemon samples processes only while someone asks for them).
        processes: bool,
    },
    /// Every worktree's ahead / behind against the default branch and its
    /// upstream, and which look stale. -> [`Response::WorktreeLifecycle`].
    /// Clients send it only to daemons of at least
    /// [`crate::WORKTREE_LIFECYCLE_MIN_DAEMON_VERSION`] (also
    /// [`Request::UpdateWorktree`]).
    WorktreeLifecycle {
        /// Repository.
        repo: RepoId,
        /// `git fetch --prune` first, so merged and deleted branches show.
        fetch: bool,
        /// Also count uncommitted changes and ask `gh` for pull requests
        /// (slower: for the clean-up review, not a sidebar refresh).
        review: bool,
    },
    /// Fetch the default branch and rebase the worktree's branch onto it,
    /// or merge it in. Refused (`InvalidArgument`) on a detached HEAD, the
    /// default branch itself, with uncommitted changes to tracked files or
    /// with a merge / rebase already in progress. Conflicts are an outcome,
    /// not an error. -> [`Response::WorktreeUpdated`]
    UpdateWorktree {
        /// Worktree.
        worktree: WorktreeId,
        /// Rebase or merge.
        strategy: UpdateStrategy,
    },
    /// The repository's worktree template and its sources.
    /// -> [`Response::WorktreeTemplate`]. Clients send it (and
    /// [`Request::SetWorktreeTemplate`], [`Request::SetupWorktree`]) only to
    /// daemons of at least [`crate::WORKTREE_TEMPLATE_MIN_DAEMON_VERSION`].
    GetWorktreeTemplate {
        /// Repository.
        repo: RepoId,
    },
    /// Replace the template saved on the host for a repository (an
    /// all-None template deletes it). -> [`Response::WorktreeTemplate`]
    SetWorktreeTemplate {
        /// Repository.
        repo: RepoId,
        /// New host template.
        template: WorktreeTemplate,
    },
    /// Apply the repository's template to a new worktree: copy the listed
    /// files from the main checkout, assign its `CIVET_PORT`, and start the
    /// setup script in a pane. The caller then starts the agent.
    /// -> [`Response::WorktreeSetUp`]
    SetupWorktree {
        /// The new worktree (not the main one).
        worktree: WorktreeId,
        /// Initial size of the setup pane.
        size: TermSize,
    },
    /// The newest pull request whose head is the worktree's branch (not a
    /// fork's), with CI checks and reviews (`gh api graphql` on the host).
    /// -> [`Response::PullRequestDetail`], None if there is none or the
    /// worktree has no branch. Clients send it only to daemons of at least
    /// [`crate::PULL_REQUEST_DETAIL_MIN_DAEMON_VERSION`] (also
    /// [`Request::CreatePullRequest`]).
    PullRequestDetail {
        /// Worktree.
        worktree: WorktreeId,
        /// Also list the unresolved review threads (the count is always
        /// there).
        threads: bool,
    },
    /// Open a pull request (`gh pr create` on the host).
    /// -> [`Response::PullRequestCreated`]. gh's refusals (branch not
    /// pushed, a PR already exists, not logged in) are `Git` errors
    /// carrying its message.
    CreatePullRequest(CreatePullRequest),
    /// Type `text` into a pane and submit it (see [`crate::prompts`]): a
    /// bracketed paste if the program enabled it, Enter a moment later.
    /// Sent to each pane of a broadcast. -> [`Response::Ok`] once the text
    /// is queued for the PTY (the Enter follows). Empty text, text over
    /// [`crate::MAX_PROMPT_BYTES`] or an exited pane are `InvalidArgument`.
    /// Clients send it only to daemons of at least
    /// [`crate::PROMPTS_MIN_DAEMON_VERSION`] (also the queue requests).
    SendPrompt {
        /// Pane.
        pane: PaneId,
        /// Prompt text; trailing newlines are dropped.
        text: String,
    },
    /// Queue a prompt on a pane, sent the next time its agent reaches the
    /// trigger's status. -> [`Response::QueuedPrompt`]; every client gets
    /// [`Event::PromptQueue`]. At most [`crate::MAX_QUEUED_PROMPTS`] per
    /// pane (`InvalidArgument` beyond).
    QueuePrompt {
        /// Pane.
        pane: PaneId,
        /// Prompt text.
        text: String,
        /// When to send it.
        trigger: PromptTrigger,
    },
    /// Change a queued prompt's text and trigger (it keeps its place).
    /// -> [`Response::QueuedPrompt`]; `NotFound` once it was sent or
    /// cancelled.
    EditQueuedPrompt {
        /// [`QueuedPrompt::id`].
        id: u64,
        /// New text.
        text: String,
        /// New trigger.
        trigger: PromptTrigger,
    },
    /// Drop a queued prompt. -> [`Response::Ok`]; `NotFound` once it was
    /// sent or cancelled.
    CancelQueuedPrompt {
        /// [`QueuedPrompt::id`].
        id: u64,
    },
    /// Every queued prompt, by pane, oldest first. -> [`Response::QueuedPrompts`]
    ListQueuedPrompts,
    /// Token use and estimated spend of the agent sessions on the host (see
    /// [`crate::usage`]). -> [`Response::AgentUsage`]. Clients send it only
    /// to daemons of at least [`crate::AGENT_USAGE_MIN_DAEMON_VERSION`].
    AgentUsage {
        /// Only usage at or after this time (ms since epoch) counts.
        since_ms: u64,
    },
    /// The worktree's agent activity timeline (see [`crate::activity`]).
    /// -> [`Response::AgentActivity`] (empty for a worktree no agent worked
    /// in). Clients send it only to daemons of at least
    /// [`crate::AGENT_ACTIVITY_MIN_DAEMON_VERSION`] (also
    /// [`Request::TurnDiff`]).
    AgentActivity {
        /// Worktree.
        worktree: WorktreeId,
    },
    /// One file's unified diff between the two snapshots of a turn
    /// ([`crate::AgentTurn::from_tree`] → [`crate::AgentTurn::to_tree`]).
    /// -> [`Response::GitDiff`], with the limits of [`Request::GitDiff`]. A
    /// `NotFound` error once git pruned a snapshot.
    TurnDiff {
        /// Worktree.
        worktree: WorktreeId,
        /// Tree at the start of the turn.
        from: String,
        /// Tree at the end of the turn.
        to: String,
        /// Path relative to the worktree root.
        path: String,
        /// Source path of a rename / copy, to diff the pair.
        old_path: Option<String>,
        /// Context lines around each hunk (`-U`).
        context_lines: u32,
    },
    /// Up to `len` bytes of a regular file anywhere on the host from
    /// `offset` (capped at [`crate::MAX_FILE_CHUNK_BYTES`]), for opening a
    /// file an agent named in a pane (often outside every worktree: a
    /// screenshot in `/tmp`, a report under `~`). `len` 0 only checks that
    /// the file exists. -> [`Response::HostFileChunk`]. Not limited to
    /// worktrees: a client can already read any file through a pane.
    /// `NotFound` when nothing is there, `InvalidArgument` for a directory
    /// or other non-regular file. Clients send it only to daemons of at
    /// least [`crate::HOST_FILE_MIN_DAEMON_VERSION`].
    ReadHostFile {
        /// Absolute, `~/…`, or relative to `cwd`.
        path: String,
        /// Absolute directory a relative `path` is resolved against (the
        /// pane's working directory); without it a relative path is
        /// `InvalidArgument`.
        cwd: Option<String>,
        /// Start, in bytes.
        offset: u64,
        /// Most bytes wanted.
        len: u64,
    },
    /// Every floating workspace. -> [`Response::Workspaces`]. Clients send
    /// it only to daemons of at least
    /// [`crate::WORKSPACES_MIN_DAEMON_VERSION`] (also
    /// [`Request::CreateWorkspace`], [`Request::SetWorkspaceRoots`]). A
    /// workspace is removed with [`Request::RemoveRepo`]: its links go, and
    /// its directory if nothing else is left in it; the roots are untouched.
    ListWorkspaces,
    /// Create a floating workspace. -> [`Response::Workspace`]; every client
    /// gets [`Event::ReposChanged`]. `InvalidArgument` for an empty name, a
    /// root that does not exist or more than
    /// [`crate::MAX_WORKSPACE_ROOTS`] roots.
    CreateWorkspace {
        /// Display name (also names its directory).
        name: String,
        /// Paths on the host, absolute or `~/...`; a root listed twice
        /// counts once.
        roots: Vec<String>,
    },
    /// Replace a workspace's roots: links of dropped roots are removed, new
    /// ones are linked, kept ones keep their link name.
    /// -> [`Response::Workspace`]. Panes already running keep the roots
    /// they started with.
    SetWorkspaceRoots {
        /// The workspace.
        workspace: RepoId,
        /// The new roots (as in [`Request::CreateWorkspace`]).
        roots: Vec<String>,
    },
    /// Replace the contents of a worktree file (the desktop's file editor).
    /// -> [`Response::FileSaved`]. With `expected` set, the file's current
    /// bytes must hash to it ([`crate::content_hash`]); if they don't, or
    /// the file is gone, nothing is written and the reply is
    /// [`FileSaveResult::Changed`] (a conflict is an answer, not an error).
    /// Without `expected` the data is written regardless, creating the file
    /// if it is missing (its directory must exist). Same path rules as
    /// [`Request::FileOp`] (nothing in `.git`); a symlink is followed to
    /// its file, which must be inside the worktree and a regular file. The
    /// data goes to a temporary file next to the target that then replaces
    /// it (keeping its permission bits), so readers never see half a file.
    /// At most [`crate::MAX_UPLOAD_BYTES`] of data. Clients send it only to
    /// daemons of at least [`crate::SAVE_FILE_MIN_DAEMON_VERSION`].
    SaveFile {
        /// Worktree.
        worktree: WorktreeId,
        /// File relative to the worktree root.
        path: String,
        /// The new contents.
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
        /// [`crate::content_hash`] of the contents the client started from
        /// (None: overwrite whatever is there).
        expected: Option<String>,
    },
    /// Start (or resume) an agent chat → [`Response::PaneSpawned`]
    /// ([`PaneInfo::is_chat`]). This and the requests after it need
    /// [`crate::CHAT_MIN_DAEMON_VERSION`] (docs/CHAT.md).
    StartChat(Box<crate::chat::StartChatRequest>),
    /// What changed in a chat → [`Response::Chat`]. Answers at once when
    /// something did, else at the first change or after `wait_ms`.
    ReadChat {
        /// Chat.
        pane: PaneId,
        /// [`crate::chat::ChatPage::epoch`] of the last answer (0 at first).
        epoch: u64,
        /// [`crate::chat::ChatPage::rev`] of the last answer (0: from the
        /// start: the newest items).
        since: u64,
        /// Longest wait, at most [`crate::chat::MAX_CHAT_WAIT_MS`].
        wait_ms: u32,
    },
    /// Older items of a chat → [`Response::Chat`].
    ReadChatBefore {
        /// Chat.
        pane: PaneId,
        /// Items before this one.
        before: u64,
    },
    /// Send a message → [`Response::Ok`]. While the agent works it takes it
    /// at its next step; without a process, one starts first.
    SendChat {
        /// Chat.
        pane: PaneId,
        /// Message.
        input: crate::chat::ChatInput,
    },
    /// Stop the turn; the chat goes on → [`Response::Ok`].
    InterruptChat {
        /// Chat.
        pane: PaneId,
    },
    /// Answer a [`crate::chat::ChatAsk`] → [`Response::Ok`]; `NotFound`
    /// when it no longer waits (another client answered).
    AnswerChat {
        /// Chat.
        pane: PaneId,
        /// [`crate::chat::ChatAsk::id`].
        ask: String,
        /// Answer.
        answer: crate::chat::ChatAnswer,
    },
    /// Change a setting → [`Response::Ok`].
    SetChatOption {
        /// Chat.
        pane: PaneId,
        /// Setting.
        setting: crate::chat::ChatSetting,
    },
    /// End a chat's process and keep the chat → [`Response::Ok`].
    StopChat {
        /// Chat.
        pane: PaneId,
    },
    /// Past conversations in a worktree, newest first →
    /// [`Response::ChatSessions`].
    ListChatSessions {
        /// Worktree.
        worktree: WorktreeId,
        /// Environment of the agent's command, as
        /// [`crate::chat::StartChatRequest::env`]: it can say where the
        /// agent keeps them.
        env: Vec<(String, String)>,
    },
    /// Hand a chat's session to the agent's own terminal UI →
    /// [`Response::PaneSpawned`], the terminal. The chat waits until that
    /// pane exits ([`crate::chat::ChatState::terminal`]).
    OpenChatInTerminal {
        /// Chat.
        pane: PaneId,
        /// Terminal size.
        size: TermSize,
    },
}

/// Successful responses. Append-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Response {
    /// Generic success with no payload.
    Ok,
    /// Reply to [`Request::Ping`].
    Pong {
        /// Echo of the request nonce.
        nonce: u64,
        /// Daemon wall clock, ms since epoch.
        server_time_ms: u64,
    },
    /// Reply to [`Request::GetDaemonInfo`].
    DaemonInfo(DaemonInfo),
    /// Reply to [`Request::ListRepos`].
    Repos(Vec<RepoInfo>),
    /// Reply to [`Request::AddRepo`].
    Repo(RepoInfo),
    /// Reply to [`Request::ListWorktrees`].
    Worktrees(Vec<WorktreeInfo>),
    /// Reply to [`Request::CreateWorktree`].
    Worktree(WorktreeInfo),
    /// Reply to [`Request::SpawnPane`].
    PaneSpawned(PaneInfo),
    /// Reply to [`Request::ListPanes`].
    Panes(Vec<PaneInfo>),
    /// Reply to [`Request::SubscribePane`].
    Subscribed(SubscribeInfo),
    /// Reply to [`Request::FetchScrollback`].
    Scrollback(ScrollbackPage),
    /// Reply to [`Request::LaunchAgent`].
    AgentLaunched {
        /// The new worktree.
        worktree: WorktreeInfo,
        /// The agent's pane.
        pane: PaneInfo,
    },
    /// Reply to [`Request::UploadFile`].
    FileUploaded {
        /// Absolute path of the stored file on the daemon's host.
        path: String,
    },
    /// Reply to [`Request::ListPullRequests`].
    PullRequests(Vec<PullRequestInfo>),
    /// Reply to [`Request::ListFiles`].
    Files(DirListing),
    /// Reply to [`Request::ReadFile`].
    FilePreview(FilePreview),
    /// Reply to [`Request::ListAllFiles`].
    AllFiles(FileList),
    /// Reply to [`Request::GitStatus`].
    GitStatus(GitStatusInfo),
    /// Reply to [`Request::GitDiff`].
    GitDiff(GitDiffInfo),
    /// Reply to [`Request::GitBranch`].
    GitBranch(GitBranchInfo),
    /// Reply to a [`GitAction::Discard`]: what to send back in
    /// [`GitAction::RestoreDiscarded`] to undo it.
    GitDiscarded(GitDiscardSnapshot),
    /// Reply to [`Request::FileOp`].
    FileOpDone(FileOpResult),
    /// Reply to [`Request::ReadFileChunk`].
    FileChunk(FileChunk),
    /// Reply to [`Request::ListProjects`].
    Projects(Vec<ProjectInfo>),
    /// Reply to [`Request::AddProject`].
    Project(ProjectInfo),
    /// Reply to [`Request::ListDirs`].
    Dirs(HostDirListing),
    /// Reply to [`Request::HostStats`].
    HostStats(crate::stats::HostStats),
    /// Reply to [`Request::WorktreeLifecycle`].
    WorktreeLifecycle(RepoLifecycle),
    /// Reply to [`Request::UpdateWorktree`].
    WorktreeUpdated(WorktreeUpdate),
    /// Reply to [`Request::GetWorktreeTemplate`] and
    /// [`Request::SetWorktreeTemplate`].
    WorktreeTemplate(WorktreeTemplateInfo),
    /// Reply to [`Request::SetupWorktree`].
    WorktreeSetUp(WorktreeSetup),
    /// Reply to [`Request::PullRequestDetail`].
    PullRequestDetail(Option<PullRequestDetail>),
    /// Reply to [`Request::CreatePullRequest`]: the new pull request.
    PullRequestCreated(PullRequestInfo),
    /// Reply to [`Request::QueuePrompt`] and [`Request::EditQueuedPrompt`].
    QueuedPrompt(QueuedPrompt),
    /// Reply to [`Request::ListQueuedPrompts`].
    QueuedPrompts(Vec<QueuedPrompt>),
    /// Reply to [`Request::AgentUsage`].
    AgentUsage(crate::usage::AgentUsage),
    /// Reply to [`Request::AgentActivity`].
    AgentActivity(crate::activity::AgentActivity),
    /// Reply to [`Request::ReadHostFile`].
    HostFileChunk(HostFileChunk),
    /// Reply to [`Request::ListWorkspaces`].
    Workspaces(Vec<WorkspaceInfo>),
    /// Reply to [`Request::CreateWorkspace`] and
    /// [`Request::SetWorkspaceRoots`].
    Workspace(WorkspaceInfo),
    /// Reply to [`Request::SaveFile`].
    FileSaved(FileSaveResult),
    /// Reply to [`Request::ReadChat`] and [`Request::ReadChatBefore`].
    Chat(Box<crate::chat::ChatPage>),
    /// Reply to [`Request::ListChatSessions`].
    ChatSessions(Vec<crate::chat::ChatSession>),
}

/// Error category for a failed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    /// Unknown pane / repo / worktree.
    NotFound,
    /// Malformed or contradictory arguments.
    InvalidArgument,
    /// Already exists (repo registered, branch/worktree exists...).
    AlreadyExists,
    /// git operation failed.
    Git,
    /// Spawning the process / PTY failed.
    Spawn,
    /// Filesystem or other I/O failure.
    Io,
    /// Not supported by this daemon.
    Unsupported,
    /// Anything else.
    Internal,
}

/// Failed request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    /// Category.
    pub code: ErrorCode,
    /// Human-readable message.
    pub message: String,
}

impl RpcError {
    /// Convenience constructor.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// `NotFound` shortcut.
    pub fn not_found(what: impl fmt::Display) -> Self {
        Self::new(ErrorCode::NotFound, format!("{what} not found"))
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// Request envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlRequest {
    /// Client-chosen id, echoed in the response.
    pub id: RequestId,
    /// The request.
    pub request: Request,
}

/// Response envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlResponse {
    /// Id of the request this answers.
    pub id: RequestId,
    /// Outcome.
    pub result: Result<Response, RpcError>,
}

/// Agent status transition for a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatusEvent {
    /// Pane.
    pub pane: PaneId,
    /// New status.
    pub status: AgentStatus,
    /// Previous status.
    pub previous: AgentStatus,
    /// Which detector fired.
    pub source: AgentStatusSource,
    /// Optional detail (notification text from OSC 9/777, hook message...).
    pub message: Option<String>,
    /// When, ms since epoch.
    pub at_ms: u64,
}

/// Events pushed by the daemon to every authenticated client. Append-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
    /// A pane was created (by any client).
    PaneCreated(PaneInfo),
    /// A pane's process exited.
    PaneExited {
        /// Pane.
        pane: PaneId,
        /// Exit code, None if killed by a signal.
        exit_code: Option<i32>,
    },
    /// A pane was removed (killed); its id is now invalid.
    PaneClosed {
        /// Pane.
        pane: PaneId,
    },
    /// Title changed (OSC 0/2).
    PaneTitle {
        /// Pane.
        pane: PaneId,
        /// New title.
        title: String,
    },
    /// Pane was resized (by any client).
    PaneResized {
        /// Pane.
        pane: PaneId,
        /// New size.
        size: TermSize,
    },
    /// Agent status changed.
    AgentStatus(AgentStatusEvent),
    /// BEL received.
    Bell {
        /// Pane.
        pane: PaneId,
    },
    /// The set of repos changed.
    ReposChanged,
    /// The worktrees of a repo changed.
    WorktreesChanged {
        /// Repository.
        repo: RepoId,
    },
    /// The program in a pane set the clipboard with OSC 52 (write only: the
    /// daemon never answers OSC 52 queries). Sent only to clients that are
    /// subscribed to the pane and new enough to decode it (client version at
    /// least [`crate::CLIPBOARD_EVENT_MIN_CLIENT_VERSION`]); never replayed.
    /// `text` is at most [`crate::MAX_CLIPBOARD_BYTES`] bytes.
    Clipboard {
        /// Pane.
        pane: PaneId,
        /// Decoded clipboard text.
        text: String,
    },
    /// A pane's queued prompts changed (queued, edited, cancelled, sent, or
    /// dropped because the pane exited). Sent only to clients new enough to
    /// decode it (client version at least
    /// [`crate::PROMPT_QUEUE_EVENT_MIN_CLIENT_VERSION`]).
    PromptQueue {
        /// Pane.
        pane: PaneId,
        /// Its queue now, oldest (next to send) first.
        prompts: Vec<QueuedPrompt>,
        /// Set when the change is that this prompt was just sent.
        sent: Option<u64>,
    },
}

impl Event {
    /// Pane the event concerns, if any.
    pub fn pane(&self) -> Option<PaneId> {
        match self {
            Event::PaneCreated(info) => Some(info.id),
            Event::PaneExited { pane, .. }
            | Event::PaneClosed { pane }
            | Event::PaneTitle { pane, .. }
            | Event::PaneResized { pane, .. }
            | Event::Bell { pane }
            | Event::Clipboard { pane, .. }
            | Event::PromptQueue { pane, .. } => Some(*pane),
            Event::AgentStatus(e) => Some(e.pane),
            Event::ReposChanged | Event::WorktreesChanged { .. } => None,
        }
    }
}
