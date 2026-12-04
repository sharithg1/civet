//! The views: the main window's shell (root, title bar, workspace, status
//! bar, toasts, dialogs) and the About window. Phase 3/5/6 views (sidebar,
//! switcher, right panel, settings, …) sit in `placeholders` until ported.

pub mod about;
pub mod chrome;
pub mod confirm;
pub mod connect_screen;
pub mod connection_banner;
pub mod placeholders;
pub mod root;
pub mod split_layout;
pub mod status_bar;
pub mod title_bar;
pub mod toasts;
pub mod workspace;

pub use root::RootView;
