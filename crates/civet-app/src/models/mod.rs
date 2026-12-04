//! The app's state as GPUI entities, ported from `ui/src/state`.
//!
//! - [`prefs`]: preferences (`prefs.ts`), saved to `<state>/desktop/prefs.json`.
//! - [`saved_hosts`]: hosts reconnected at launch (`saved-hosts.ts`).
//! - [`local_storage`]: the one-time import of the Tauri app's WebKit
//!   localStorage into those two files.
//! - [`toasts`]: toasts over `kit::toasts` plus Civet's extras.
//! - [`layout`]: panels, overlays and dialog requests (UI-only store state).
//!
//! `AppState` (crate::app_state) holds one of each.

pub mod layout;
pub mod local_storage;
pub mod prefs;
pub mod saved_hosts;
pub mod toasts;
