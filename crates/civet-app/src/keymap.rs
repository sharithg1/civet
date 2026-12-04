//! Every key binding, by key context.
//!
//! - global: ⌘Q.
//! - `Terminal` (a focused pane): ⌘C copy the selection, ⌘V paste, ⌘A select
//!   all, ⇧⌘V Paste as File (clipboard-keys.ts, paste-as-file.ts;
//!   everything else goes to the program, see `terminal::keys`), and the
//!   find shortcuts ⌘F / ⌘G / ⇧⌘G (Ctrl+Shift+F elsewhere; find-keys.ts).
//!   ⌘K is the app's switcher in the Tauri app, not a terminal clear.
//! - `TerminalFind` (the find bar): Esc closes, ⌘G / ⇧⌘G / ⌘F as in the
//!   terminal (↩ / ⇧↩ come from the input's `PressEnter`).

use gpui::{App, KeyBinding};

use crate::actions::{PasteAsFile, Quit};
use crate::terminal::view::{Copy, FindClose, FindNext, FindOpen, FindPrevious, Paste, SelectAll};

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    terminal(cx);
}

/// The terminal's bindings (`Terminal`, `TerminalFind`).
fn terminal(cx: &mut App) {
    let t = Some("Terminal");
    let f = Some("TerminalFind");
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, t),
        KeyBinding::new("cmd-v", Paste, t),
        KeyBinding::new("cmd-a", SelectAll, t),
        KeyBinding::new("cmd-shift-v", PasteAsFile, t),
        KeyBinding::new("escape", FindClose, f),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-f", FindOpen, t),
            KeyBinding::new("cmd-g", FindNext, t),
            KeyBinding::new("cmd-shift-g", FindPrevious, t),
            KeyBinding::new("cmd-f", FindOpen, f),
            KeyBinding::new("cmd-g", FindNext, f),
            KeyBinding::new("cmd-shift-g", FindPrevious, f),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-shift-f", FindOpen, t),
            KeyBinding::new("ctrl-shift-f", FindOpen, f),
        ]);
    }
}
