//! The views: the main window's shell (root, title bar, workspace, status
//! bar, toasts, dialogs), the About window, and the content views (code,
//! Markdown, diffs: HighlightedText.tsx, MarkdownView.tsx, DiffView.tsx).
//! The git views (Phase 5b): the Changes and Branch tabs of the right
//! panel (`changes_tab::GitPanels`), diff tabs (`diff_tab`), Update from
//! main and the Clean up dialog.
//! Phase 3/5/6 views (sidebar, switcher, right panel, settings, …) sit in
//! `placeholders` until ported.

pub mod about;
pub mod axis_lock;
pub mod branch_tab;
pub mod browser;
pub mod changes_tab;
pub mod chat;
pub mod chrome;
pub mod cleanup_worktrees_dialog;
pub mod confirm;
pub mod connect_screen;
pub mod connection_banner;
pub mod dialogs;
pub mod diff_tab;
pub mod diff_view;
pub mod file_view;
pub mod files_tab;
pub mod folder_path_input;
pub mod highlighted_text;
pub mod markdown_view;
pub mod new_thread;
pub mod new_worktree_dialog;
pub mod pane_view;
pub mod pasted_images;
pub mod pictures;
pub mod ports_tab;
pub mod remove_worktree_dialog;
pub mod resume_chat_dialog;
pub mod right_panel;
pub mod root;
pub mod servers;
pub mod servers_editor;
pub mod sidebar;
pub mod split_layout;
pub mod status_bar;
pub mod title_bar;
pub mod toasts;
pub mod update_from_main;
pub mod workspace;
pub mod workspace_dialog;
pub mod worktree_switcher;

// Phase 6.
pub mod agent_usage;
pub mod prompt_dialog;
pub mod settings;
pub mod stats;
pub mod worktree_template_editor;

pub use root::RootView;

#[cfg(test)]
mod browser_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod phase6_tests;
#[cfg(test)]
mod servers_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod dialog_tests;
#[cfg(test)]
mod new_thread_tests;
