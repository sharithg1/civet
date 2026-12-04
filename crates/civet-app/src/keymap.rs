//! Every key binding, by key context.
//!
//! - global: ⌘Q.
//! - `Terminal` (a focused pane): ⌘C copy the selection, ⌘V paste, ⌘A select
//!   all, ⌘K clear (clipboard-keys.ts; everything else goes to the program,
//!   see `terminal::keys`).

use gpui::{App, KeyBinding};

use crate::actions::Quit;
use crate::terminal::view::{ClearScrollback, Copy, Paste, SelectAll};

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-c", Copy, Some("Terminal")),
        KeyBinding::new("cmd-v", Paste, Some("Terminal")),
        KeyBinding::new("cmd-a", SelectAll, Some("Terminal")),
        KeyBinding::new("cmd-k", ClearScrollback, Some("Terminal")),
    ]);
}
