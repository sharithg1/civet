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
pub mod diff_view;
pub mod highlighted_text;
pub mod markdown_view;
pub mod placeholders;
pub mod root;
pub mod split_layout;
pub mod status_bar;
pub mod title_bar;
pub mod toasts;
pub mod workspace;

// Phase 6.
pub mod agent_usage;
pub mod prompt_dialog;
pub mod settings;
pub mod stats;
pub mod worktree_template_editor;

pub use root::RootView;

#[cfg(test)]
mod phase6_tests;
#[cfg(test)]
mod tests;
