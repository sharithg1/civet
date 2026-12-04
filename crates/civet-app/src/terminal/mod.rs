//! The terminal: what xterm.js does in the Tauri app, in Rust.
//!
//! - [`screen`]: channel records → a client-side civet-term mirror, local
//!   scrollback, viewport, selection (pure; pane-stream.ts).
//! - [`keys`]: keystrokes → bytes (xterm's encoding + Civet's key handlers).
//! - [`element`]: the GPUI element that paints the cell grid.
//! - [`glyphs`]: box drawing, blocks and Powerline drawn on the grid.
//! - [`io`]: a pane's I/O (`PaneIo`), real and recording.
//! - [`links`]: OSC 8, URL and file links (pane-controller.ts, file-links.ts).
//! - [`search`]: find in screen + local scrollback (the search addon).
//! - [`scrollback`]: paging older history from the daemon.
//! - [`view`]: `TerminalView`, one attached pane (pane-controller.ts).
//! - [`pane`]: `TerminalPane`, the view the workspace places (TerminalPane.tsx).

pub mod element;
pub mod glyphs;
pub mod io;
pub mod keys;
pub mod links;
pub mod options;
pub mod pane;
pub mod screen;
pub mod scrollback;
pub mod search;
pub mod view;

pub use pane::TerminalPane;
pub use view::TerminalView;
