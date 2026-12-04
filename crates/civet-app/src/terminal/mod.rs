//! The terminal: what xterm.js does in the Tauri app, in Rust.
//!
//! - [`screen`]: channel records → a client-side civet-term mirror, local
//!   scrollback, viewport, selection (pure; pane-stream.ts).
//! - [`keys`]: keystrokes → bytes (xterm's encoding + Civet's key handlers).
//! - [`element`]: the GPUI element that paints the cell grid.
//! - [`view`]: `TerminalView`, one attached pane (pane-controller.ts).
//! - [`pane`]: `TerminalPane`, the view the workspace places (TerminalPane.tsx).

pub mod element;
pub mod keys;
pub mod pane;
pub mod screen;
pub mod view;

pub use pane::TerminalPane;
pub use view::TerminalView;
