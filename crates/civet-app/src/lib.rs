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
//! - [`logic`] / [`views`]: the ported `lib/*.ts` logic and content views.
//! - [`spike`]: the Phase 0 window (one live pane), replaced in Phase 1.

pub mod actions;
pub mod app;
pub mod assets;
#[cfg(feature = "screenshot")]
pub mod bench;
pub mod client;
pub mod keymap;
pub mod logic;
pub mod spike;
pub mod terminal;
pub mod theme;
pub mod views;

#[cfg(test)]
mod tests;
