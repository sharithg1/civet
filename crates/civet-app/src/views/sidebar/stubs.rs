//! What the sidebar, the switcher and the dialogs need from models other
//! phases port. Each is a clearly named stand-in that does nothing (or
//! reports "nothing to show") until its owner's model is merged; the views
//! call these and nothing else, so wiring one up is a change here only.

use civet_proto::{PaneId, PromptTrigger};
use gpui::App;

// ── Prompts (Phase 6: state/prompts.ts → models::prompts) ──────────────────

/// `openSendPrompt(keys)`: the Send prompt dialog, preselecting the
/// worktrees `keys` (wsKeys; empty: the ⌘-click selection or the active
/// worktree).
// TODO(merge): Phase 6 — `models::prompts::open_send_prompt(keys, cx)`.
pub fn open_send_prompt(keys: Vec<String>, cx: &mut App) {
    let _ = (keys, cx);
}

/// Whether a worktree is ⌘-click picked for "Send prompt" (`selected`).
// TODO(merge): Phase 6 — `prompts.read(cx).selected.contains(key)`.
pub fn prompt_picked(key: &str, cx: &App) -> bool {
    let _ = (key, cx);
    false
}

/// ⌘-click on a worktree row (`toggleSelected`).
// TODO(merge): Phase 6 — `prompts.update(cx, |p, cx| p.toggle_selected(key, cx))`.
pub fn toggle_prompt_picked(key: &str, cx: &mut App) {
    let _ = (key, cx);
}

/// A plain click drops the picks (`clearSelected`).
// TODO(merge): Phase 6 — `prompts.update(cx, |p, cx| p.clear_selected(cx))`.
pub fn clear_prompt_picks(cx: &mut App) {
    let _ = cx;
}

/// How many worktrees are picked (the selection bar shows when > 0).
// TODO(merge): Phase 6 — `prompts.read(cx).selected.len()`.
pub fn prompt_pick_count(cx: &App) -> usize {
    let _ = cx;
    0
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
// TODO(merge): Phase 6 — `prompts.read(cx).queues[host][pane]`.
pub fn queued_prompts(host_id: &str, panes: &[PaneId], cx: &App) -> Vec<QueuedPromptRow> {
    let _ = (host_id, panes, cx);
    Vec::new()
}

/// Click on a queued prompt: edit it (`openPromptDialog({kind: 'edit'})`).
// TODO(merge): Phase 6 — `models::prompts::open_edit(host, id, cx)`.
pub fn edit_queued_prompt(host_id: &str, id: u64, cx: &mut App) {
    let _ = (host_id, id, cx);
}

/// × on a queued prompt (`cancelQueuedPrompt`).
// TODO(merge): Phase 6 — `prompts.update(cx, |p, cx| p.cancel(host, id, cx))`.
pub fn cancel_queued_prompt(host_id: &str, id: u64, cx: &mut App) {
    let _ = (host_id, id, cx);
}

// ── Agent spend (Phase 6: AgentUsage.tsx `useWorktreeSpend`) ───────────────

/// The row tooltip's spend line ("Agent spend, last 30 days: $1.20
/// (estimate) · 3.4M tokens"), None below a cent or with `sidebarSpend` off.
// TODO(merge): Phase 6 — `models::usage::worktree_spend(host, worktree, cx)`
// (it also starts polling `agent_usage` while the sidebar shows it).
pub fn worktree_spend(host_id: &str, worktree: &str, cx: &App) -> Option<String> {
    let _ = (host_id, worktree, cx);
    None
}

// ── Lifecycle (Phase 5/6: state/lifecycle.ts → models::lifecycle) ──────────

/// A worktree's position against its project's default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLifecycle {
    /// The branch it is compared with (`life.base`).
    pub base: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// `useLifecycleSupported`: the daemon reports worktree lifecycles.
// TODO(merge): Phase 5/6 — `models::lifecycle::supported(host, cx)`.
pub fn lifecycle_supported(host_id: &str, cx: &App) -> bool {
    let _ = (host_id, cx);
    false
}

/// `useWorktreeLifecycle`.
// TODO(merge): Phase 5/6 — `lifecycle.read(cx).worktree(host, repo, wt)`;
// polling starts with `useRepoLifecycle` (see `watch_repo_lifecycle`).
pub fn worktree_lifecycle(
    host_id: &str,
    repo: &str,
    worktree: &str,
    cx: &App,
) -> Option<WorktreeLifecycle> {
    let _ = (host_id, repo, worktree, cx);
    None
}

/// `useRepoLifecycle(host, repo, connected)`: poll ahead / behind while the
/// project shows.
// TODO(merge): Phase 5/6 — `models::lifecycle::watch_repo(host, repo, cx)`.
pub fn watch_repo_lifecycle(host_id: &str, repo: &str, connected: bool, cx: &mut App) {
    let _ = (host_id, repo, connected, cx);
}

/// `useStaleCount`: worktrees of a project that look stale (merged, remote
/// branch gone, PR merged / closed); the project's Clean up button.
// TODO(merge): Phase 5/6 — `models::lifecycle::stale_count(host, repo, cx)`.
pub fn stale_count(host_id: &str, repo: &str, cx: &App) -> usize {
    let _ = (host_id, repo, cx);
    0
}

/// `aheadBehindTitle`: "3 ahead of, 1 behind main".
// TODO(merge): Phase 5/6 — `models::lifecycle::ahead_behind_title` (same text).
pub fn ahead_behind_title(ahead: u32, behind: u32, base: &str) -> String {
    if ahead == 0 && behind == 0 {
        return format!("Even with {base}");
    }
    let mut parts = Vec::new();
    if ahead > 0 {
        parts.push(format!("{ahead} ahead of"));
    }
    if behind > 0 {
        parts.push(format!("{behind} behind"));
    }
    format!("{} {base}", parts.join(", "))
}

/// "Clean up worktrees…" (`useLifecycle.setState({ cleanup })`).
// TODO(merge): Phase 6 — `views::cleanup_worktrees_dialog` /
// `lifecycle.update(cx, |l, cx| l.open_cleanup(host, repo, cx))`.
pub fn open_cleanup(host_id: &str, repo: &str, cx: &mut App) {
    let _ = (host_id, repo, cx);
}

/// How "Update from main" updates (`updateFromMain`'s mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMode {
    Rebase,
    Merge,
}

/// "Rebase onto main" / "Merge main".
// TODO(merge): Phase 6 — `models::lifecycle::update_from_main(host, wt, mode, cx)`.
pub fn update_from_main(host_id: &str, worktree: &str, mode: UpdateMode, cx: &mut App) {
    let _ = (host_id, worktree, mode, cx);
}

// ── Changes (Phase 5: state/changes.ts → models::changes) ──────────────────

/// A git action is running in the worktree (`useChanges(c => c.busy[key])`).
// TODO(merge): Phase 5 — `changes.read(cx).busy.contains_key(key)`.
pub fn changes_busy(key: &str, cx: &App) -> bool {
    let _ = (key, cx);
    false
}

// ── Templates (Phase 6: state/templates.ts → models::templates) ────────────

/// The project's effective worktree template, as the New worktree dialog
/// uses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateDefaults {
    /// The agent command (`template.agent`).
    pub agent: Option<String>,
    /// The first task (`template.prompt`).
    pub prompt: Option<String>,
    /// `describeTemplate`: "pnpm install (+1) · copies .env"; empty: no setup.
    pub summary: String,
}

/// `hasWorktreeTemplates(host)` + `loadTemplate` + `useTemplates(...).info.effective`:
/// None until loaded or without templates.
// TODO(merge): Phase 6 — `models::templates::effective(host, repo, cx)`
// (loading it on first ask, notifying the store's observers when it lands).
pub fn worktree_template(host_id: &str, repo: &str, cx: &mut App) -> Option<TemplateDefaults> {
    let _ = (host_id, repo, cx);
    None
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
