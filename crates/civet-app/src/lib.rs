//! Civet's GPUI desktop app: the port of `civet-desktop` (Tauri + React) to
//! GPUI on kit, the GPUI kit shared with Boa. See docs/GPUI-PORT.md for the
//! plan and its phases.
//!
//! - [`app`]: app setup, the main window, background mode, dev hooks.
//! - [`client`]: the civet-client core (`HostManager`) on its tokio runtime,
//!   its events on the GPUI thread, pane I/O.
//! - [`terminal`]: the terminal (records → civet-term mirror → GPUI element).
//! - [`actions`] / [`keymap`]: every action and key binding.
//! - [`theme`] / [`assets`]: colours, type scale, fonts, icons.
//! - [`logic`]: pure functions ported from the TS (`ui/src/lib`).
//! - [`models`]: the app's state entities (`ui/src/state`).
//! - [`views`]: the main window (root, title bar, workspace, …), About, and
//!   the content views (code, Markdown, diffs).
//! - [`updater`] / [`models::updates`]: in-app updates on `kit::updater`;
//!   [`notifications`]: native notifications; [`bundle`]: the `.app`
//!   bundle's identity and Resources (the bundled daemons); [`awake`]: Keep
//!   Mac Awake (no idle sleep while on, like `caffeinate`).

pub mod actions;
pub mod app;
pub mod app_state;
pub mod assets;
pub mod awake;
#[cfg(feature = "screenshot")]
pub mod bench;
pub mod bundle;
pub mod client;
pub mod keymap;
pub mod logic;
pub mod models;
pub mod notifications;
pub mod terminal;
pub mod theme;
pub mod updater;
pub mod views;

#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod tests;
