//! Civet's desktop client core, used by the desktop app (`civet-app`); no UI
//! toolkit (docs/INTERFACES.md §6).
//!
//! * [`hosts`]: `HostManager`, one `ClientSession` per host, the per-host
//!   event task, and the logic behind every UI command.
//! * [`events`]: the payloads the core reports to the UI ([`events::UiEvents`]).
//! * [`pane`] / [`batch`] / [`records`]: per-pane mirror, channel records
//!   and 4 ms / 256 KiB batching.
//! * [`predict`]: local-echo prediction.
//! * [`linkstate`]: `LinkState` → host state ("reconnecting" after 1 s).
//! * [`logfile`]: the app's size-capped log file under the state dir.
//! * [`wake`]: sleep/wake and network-change detection (polling).
//! * [`connect`]: ssh bootstrap, QUIC with stdio-tunnel fallback, local mode.
//! * [`checkout_sync`]: one-way sync of a worktree into a checkout on this
//!   Mac (Mutagen), and the user's unsynced edits there.
//! * [`forwards`]: listening-port watch and TCP port forwarding per host.
//! * [`open`]: opening host files, local URLs, PRs and web links on this
//!   Mac, with the URL checks.

pub mod batch;
pub mod checkout_sync;
pub mod connect;
pub mod error;
pub mod events;
pub mod forwards;
pub mod hosts;
pub mod linkstate;
pub mod logfile;
pub mod open;
pub mod pane;
pub mod predict;
pub mod records;
pub mod wake;
