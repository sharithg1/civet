//! The views: the main window's shell (root, title bar, workspace, status
//! bar, toasts, dialogs), the About window, and the content views (code,
//! Markdown, diffs: HighlightedText.tsx, MarkdownView.tsx, DiffView.tsx).
//! The git views (Phase 5b): the Changes and Branch tabs of the right
//! panel (`changes_tab::GitPanels`), diff tabs (`diff_tab`), Update from
//! main and the Clean up dialog.
//! Phase 3/5/6 views (sidebar, switcher, right panel, settings, …) sit in
//! `placeholders` until ported.

pub mod about;
pub mod branch_tab;
pub mod changes_tab;
pub mod chrome;
pub mod cleanup_worktrees_dialog;
pub mod confirm;
pub mod connect_screen;
pub mod connection_banner;
pub mod diff_tab;
pub mod diff_view;
pub mod highlighted_text;
pub mod markdown_view;
pub mod placeholders;
pub mod root;
pub mod split_layout;
pub mod status_bar;
pub mod title_bar;
pub mod toasts;
pub mod update_from_main;
pub mod workspace;

pub use root::RootView;

#[cfg(test)]
mod tests;
