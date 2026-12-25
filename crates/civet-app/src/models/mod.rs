//! The app's state as GPUI entities, ported from `ui/src/state`.
//!
//! - [`prefs`]: preferences (`prefs.ts`), saved to `<state>/desktop/prefs.json`.
//! - [`saved_hosts`]: hosts reconnected at launch (`saved-hosts.ts`).
//! - [`local_storage`]: the one-time import of the Tauri app's WebKit
//!   localStorage into those two files.
//! - [`toasts`]: toasts over `kit::toasts` plus Civet's extras.
//! - [`layout`]: panels, overlays and dialog requests (UI-only store state).
//! - [`store`]: the daemon mirror and the workspaces (`store.ts`).
//! - [`floating`]: floating workspaces (`floating.ts`).
//! - [`files`] / [`fileops`]: the Files tab's tree, previews and file ops
//!   (`files.ts`, `fileops.ts`).
//! - [`ports`]: listening ports and forwards (`ports.ts`).
//! - [`servers`]: the live thread's backend, sync and UI (threads view).
//! - [`updates`]: in-app updates (`kit::updater`; see `crate::updater`).
//! - [`prompts`], [`usage`], [`stats`], [`templates`]: broadcast / queued
//!   prompts, agent usage, host stats, worktree templates (Phase 6).
//!
//! - [`chat`]: one agent chat's transcript, kept current (docs/CHAT.md).
//! - [`changes`], [`git_actions`], [`lifecycle`]: git status, the git
//!   actions and the worktree lifecycle (`changes.ts`, `git-actions.ts`,
//!   `lifecycle.ts`); a lazily created global, `changes::git_models(cx)`.
//!
//! [`AppState`](crate::app_state::AppState) holds one of each.

pub mod changes;
pub mod chat;
pub mod fileops;
pub mod files;
pub mod floating;
pub mod git_actions;
pub mod layout;
pub mod lifecycle;
pub mod local_storage;
pub mod ports;
pub mod prefs;
pub mod saved_hosts;
pub mod servers;
pub mod shared_prefs;
pub mod store;
pub mod toasts;
pub mod updates;
// Phase 6.
pub mod prompts;
pub mod stats;
pub mod templates;
pub mod usage;
