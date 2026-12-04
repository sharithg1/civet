//! The views: the main window's shell (root, title bar, workspace, status
//! bar, toasts, dialogs), the About window, and the content views (code,
//! Markdown, diffs: HighlightedText.tsx, MarkdownView.tsx, DiffView.tsx).
//! Phase 3/5/6 views (sidebar, switcher, right panel, settings, …) sit in
//! `placeholders` until ported.

pub mod about;
pub mod chrome;
pub mod confirm;
pub mod connect_screen;
pub mod connection_banner;
pub mod dialogs;
pub mod diff_view;
pub mod file_view;
pub mod files_tab;
pub mod folder_path_input;
pub mod highlighted_text;
pub mod markdown_view;
pub mod new_worktree_dialog;
pub mod placeholders;
pub mod ports_tab;
pub mod remove_worktree_dialog;
pub mod right_panel;
pub mod root;
pub mod sidebar;
pub mod split_layout;
pub mod status_bar;
pub mod title_bar;
pub mod toasts;
pub mod workspace;
pub mod workspace_dialog;
pub mod worktree_switcher;

pub use root::RootView;

#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod dialog_tests;
