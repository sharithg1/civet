//! What the sidebar, the switcher and the dialogs need from the other
//! phases' models (prompts, usage, lifecycle, changes, templates, files),
//! in one place: the views call these and nothing else.

use civet_proto::{PaneId, PromptTrigger, UpdateStrategy};
use gpui::App;

use crate::models::changes::try_git_models;
use crate::models::{lifecycle, prompts, templates, usage};

// ── Prompts (Phase 6: state/prompts.ts → models::prompts) ──────────────────

/// `openSendPrompt(keys)`: the Send prompt dialog, preselecting the
/// ⌘-click selection if there is one, else the worktrees `keys` (wsKeys),
/// else the active worktree.
pub fn open_send_prompt(keys: Vec<String>, cx: &mut App) {
    prompts::open_send_prompt(keys, cx);
}

/// Whether a worktree is ⌘-click picked for "Send prompt" (`selected`).
pub fn prompt_picked(key: &str, cx: &App) -> bool {
    crate::app_state::AppState::try_global(cx).is_some_and(|s| s.prompts.read(cx).is_selected(key))
}

/// ⌘-click on a worktree row (`toggleSelected`).
pub fn toggle_prompt_picked(key: &str, cx: &mut App) {
    if let Some(s) = crate::app_state::AppState::try_global(cx).cloned() {
        s.prompts.update(cx, |p, cx| p.toggle_selected(key, cx));
    }
}

/// A plain click drops the picks (`clearSelected`).
pub fn clear_prompt_picks(cx: &mut App) {
    if let Some(s) = crate::app_state::AppState::try_global(cx).cloned() {
        s.prompts.update(cx, |p, cx| p.clear_selected(cx));
    }
}

/// How many worktrees are picked (the selection bar shows when > 0).
pub fn prompt_pick_count(cx: &App) -> usize {
    crate::app_state::AppState::try_global(cx).map_or(0, |s| s.prompts.read(cx).selected().len())
}

/// A prompt queued on one of a worktree's agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPromptRow {
    pub id: u64,
    pub pane: PaneId,
    pub text: String,
    pub trigger: PromptTrigger,
}

/// Prompts queued on `panes` of a host, next first per pane (`queues`).
pub fn queued_prompts(host_id: &str, panes: &[PaneId], cx: &App) -> Vec<QueuedPromptRow> {
    let Some(s) = crate::app_state::AppState::try_global(cx) else {
        return Vec::new();
    };
    s.prompts
        .read(cx)
        .queued_on(host_id, panes)
        .into_iter()
        .map(|q| QueuedPromptRow {
            id: q.id,
            pane: q.pane,
            text: q.text,
            trigger: q.trigger,
        })
        .collect()
}

/// Click on a queued prompt: edit it (`openPromptDialog({kind: 'edit'})`).
pub fn edit_queued_prompt(host_id: &str, id: u64, cx: &mut App) {
    prompts::open_edit(host_id, id, cx);
}

/// × on a queued prompt (`cancelQueuedPrompt`).
pub fn cancel_queued_prompt(host_id: &str, id: u64, cx: &mut App) {
    if let Some(s) = crate::app_state::AppState::try_global(cx).cloned() {
        s.prompts
            .update(cx, |p, cx| p.cancel(host_id, id, cx))
            .detach();
    }
}

// ── Agent spend (Phase 6: AgentUsage.tsx `useWorktreeSpend`) ───────────────

/// The row tooltip's spend line ("Agent spend, last 30 days: $1.20
/// (estimate) · 3.4M tokens"), None below a cent or with `sidebarSpend` off.
pub fn worktree_spend(host_id: &str, worktree: &str, cx: &App) -> Option<String> {
    usage::worktree_spend(host_id, worktree, cx)
}

// ── Lifecycle (Phase 5/6: state/lifecycle.ts → models::lifecycle) ──────────

/// A worktree's position against its project's default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLifecycle {
    /// The branch it is compared with (`life.base`).
    pub base: Option<String>,
    pub ahead: u64,
    pub behind: u64,
}

/// `useLifecycleSupported`: the daemon reports worktree lifecycles.
pub fn lifecycle_supported(host_id: &str, cx: &App) -> bool {
    lifecycle::supported(host_id, cx)
}

/// `useWorktreeLifecycle`.
// Polling starts with `useRepoLifecycle` (see `watch_repo_lifecycle`).
pub fn worktree_lifecycle(
    host_id: &str,
    repo: &str,
    worktree: &str,
    cx: &App,
) -> Option<WorktreeLifecycle> {
    lifecycle::position(host_id, repo, worktree, cx).map(|p| WorktreeLifecycle {
        base: p.base,
        ahead: p.ahead,
        behind: p.behind,
    })
}

/// `useRepoLifecycle(host, repo, connected)`: poll ahead / behind while the
/// project shows.
// Why `connected` is unused: the shared watch polls only while connected.
pub fn watch_repo_lifecycle(host_id: &str, repo: &str, connected: bool, cx: &mut App) {
    let _ = connected;
    lifecycle::watch_repo(host_id, repo, cx);
}

/// `useStaleCount`: worktrees of a project that look stale (merged, remote
/// branch gone, PR merged / closed); the project's Clean up button.
pub fn stale_count(host_id: &str, repo: &str, cx: &App) -> usize {
    lifecycle::stale_count(host_id, repo, cx)
}

/// `aheadBehindTitle`: "3 ahead of, 1 behind main".
pub fn ahead_behind_title(ahead: u64, behind: u64, base: &str) -> String {
    lifecycle::ahead_behind_title(ahead, behind, base)
}

/// "Clean up worktrees…" (`useLifecycle.setState({ cleanup })`).
pub fn open_cleanup(host_id: &str, repo: &str, cx: &mut App) {
    lifecycle::open_cleanup(host_id, repo, cx);
}

/// How "Update from main" updates (`updateFromMain`'s mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMode {
    Rebase,
    Merge,
}

/// "Rebase onto main" / "Merge main".
pub fn update_from_main(host_id: &str, worktree: &str, mode: UpdateMode, cx: &mut App) {
    let strategy = match mode {
        UpdateMode::Rebase => UpdateStrategy::Rebase,
        UpdateMode::Merge => UpdateStrategy::Merge,
    };
    lifecycle::update_from_main(host_id, worktree, strategy, cx).detach();
}

// ── Changes (Phase 5: state/changes.ts → models::changes) ──────────────────

/// A git action is running in the worktree (`useChanges(c => c.busy[key])`).
pub fn changes_busy(key: &str, cx: &App) -> bool {
    try_git_models(cx).is_some_and(|m| m.changes.read(cx).busy.contains_key(key))
}

// ── Templates (Phase 6: state/templates.ts → models::templates) ────────────

/// The project's effective worktree template, as the New worktree dialog
/// uses it.
pub use crate::models::templates::TemplateDefaults;

/// `hasWorktreeTemplates(host)` + `loadTemplate` + `useTemplates(...).info.effective`:
/// None until loaded or without templates.
pub fn worktree_template(host_id: &str, repo: &str, cx: &mut App) -> Option<TemplateDefaults> {
    templates::effective(host_id, repo, cx)
}

// ── Files (Phase 5: state/fileops.ts) ──────────────────────────────────────

/// After a workspace's roots change: reload the root's files
/// (`refreshFiles`).
pub fn refresh_files(host_id: &str, worktree: &str, cx: &mut App) {
    if let Some(state) = crate::app_state::AppState::try_global(cx).cloned() {
        state
            .files
            .update(cx, |f, cx| f.refresh_files(host_id, worktree, cx))
            .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ahead_behind_reads_like_lifecycle_ts() {
        assert_eq!(ahead_behind_title(3, 0, "main"), "3 ahead of main");
        assert_eq!(
            ahead_behind_title(3, 1, "main"),
            "3 ahead of, 1 behind main"
        );
        assert_eq!(ahead_behind_title(0, 0, "main"), "Even with main");
    }
}
