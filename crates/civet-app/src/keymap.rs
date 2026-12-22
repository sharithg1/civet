//! Every key binding, and the ⌥ rule.
//!
//! Global shortcuts (App.tsx `useShortcuts`) are bound in the `Workspace`
//! context, the root view's. GPUI tries bindings before the focused view's
//! key-down handler, so they beat the terminal like the TS's capture-phase
//! listener beat xterm. ⌘K is the switcher everywhere (the TS has no ⌘K
//! "clear scrollback"), so the terminal binds no `cmd-k`.
//!
//! # The ⌥ rule (App.tsx `isOptionShortcut`)
//!
//! ⌥-shortcuts must not eat characters a keyboard layout composes with
//! Option (German ⌥5 = "[", ⌥L = "@"…), which terminals need. On US-style
//! layouts ⌥ produces non-ASCII symbols or dead keys, so only those are
//! taken. GPUI matches bindings on the key (`alt-5`) and gives the composed
//! character in `Keystroke::key_char`, so (as Boa does):
//!
//! 1. [`init`] installs a keystroke interceptor that remembers the keystroke
//!    being dispatched, and an observer that forgets it afterwards.
//! 2. Every ⌥ action handler first calls [`option_shortcut_applies`]; when
//!    the keystroke composed a printable ASCII character it returns false and
//!    the handler calls `cx.propagate()`: the key then reaches the focused
//!    terminal as if no binding existed.
//!
//! Arrows never compose text, so ⌥↑ / ⌥↓ are always shortcuts.

use gpui::{App, Global, KeyBinding, Keystroke, NoAction};

use crate::actions::*;
use crate::terminal::view::{Copy, FindClose, FindNext, FindOpen, FindPrevious, Paste, SelectAll};

/// The root view's key context.
pub const WORKSPACE: &str = "Workspace";

/// The keystroke being dispatched (set by the interceptor, cleared after).
#[derive(Debug, Default)]
struct CurrentKeystroke(Option<Keystroke>);

impl Global for CurrentKeystroke {}

#[derive(Debug)]
struct KeysBound;

impl Global for KeysBound {}

/// Binds every key (once per app) and installs the ⌥-rule hooks. Call
/// after `gpui_component::init` so ours are bound later.
pub fn init(cx: &mut App) {
    if cx.has_global::<KeysBound>() {
        return;
    }
    cx.set_global(KeysBound);
    cx.bind_keys(bindings());
    kit::theme::picker::bind_keys(cx);
    cx.set_global(CurrentKeystroke::default());
    cx.intercept_keystrokes(|event, _, cx| {
        cx.set_global(CurrentKeystroke(Some(event.keystroke.clone())));
    })
    .detach();
    cx.observe_keystrokes(|_, _, cx| {
        cx.set_global(CurrentKeystroke(None));
    })
    .detach();
}

/// All of Civet's key bindings.
pub fn bindings() -> Vec<KeyBinding> {
    let ws = Some(WORKSPACE);
    let mut b = vec![
        KeyBinding::new("cmd-q", Quit, None),
        // No focused pane: the root's "works in a terminal pane" toast.
        KeyBinding::new("cmd-shift-v", PasteAsFile, None),
        KeyBinding::new("cmd-,", OpenSettings, ws),
        KeyBinding::new("cmd-shift-t", OpenColorTheme, ws),
        KeyBinding::new("cmd-k", ToggleSwitcher, ws),
        KeyBinding::new("cmd-p", ToggleSwitcher, ws),
        KeyBinding::new("cmd-shift-b", SendPrompt, ws),
        KeyBinding::new("cmd-o", AddProject, ws),
        KeyBinding::new("cmd-t", NewTerminal, ws),
        KeyBinding::new("cmd-shift-o", NewBrowserTab, ws),
        KeyBinding::new("cmd-d", SplitRight, ws),
        KeyBinding::new("cmd-shift-d", SplitDown, ws),
        KeyBinding::new("cmd-w", CloseFocused, ws),
        KeyBinding::new("alt-`", PreviousWorktree, ws),
        KeyBinding::new("alt-down", NextWorktreeInList, ws),
        KeyBinding::new("alt-up", PrevWorktreeInList, ws),
        KeyBinding::new("alt-b", ToggleSidebar, ws),
        KeyBinding::new("alt-e", ToggleRightPanel, ws),
        KeyBinding::new("alt-n", NewWorktree, ws),
        KeyBinding::new("cmd-shift-n", QuickAsk, ws),
        KeyBinding::new("alt-r", RunServers, ws),
        KeyBinding::new("alt-t", OptionTerminal, ws),
        KeyBinding::new("alt-c", NewClaudeTab, ws),
        KeyBinding::new("alt-x", NewCodexTab, ws),
        KeyBinding::new("escape", Dismiss, ws),
    ];
    const DIGITS: [&str; 9] = [
        "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7", "alt-8", "alt-9",
    ];
    for (i, key) in DIGITS.into_iter().enumerate() {
        b.push(KeyBinding::new(key, ActivateTab(i), ws));
    }
    b.extend(terminal());
    // An editable file tab: ⌘S saves (the editor's own keys come from
    // gpui-component's `Input` context).
    b.push(KeyBinding::new(
        "cmd-s",
        SaveFile,
        Some(crate::views::file_view::FILE_VIEW),
    ));
    // A browser tab (page or URL bar focused): the reserved navigation keys.
    let browser = Some(crate::views::browser::BROWSER);
    b.extend([
        KeyBinding::new("cmd-l", BrowserFocusUrl, browser),
        KeyBinding::new("cmd-r", BrowserReload, browser),
        KeyBinding::new("cmd-[", BrowserBack, browser),
        KeyBinding::new("cmd-]", BrowserForward, browser),
    ]);
    // Settings (Phase 6): ⌘F focuses its search.
    b.push(KeyBinding::new(
        "cmd-f",
        FocusSettingsSearch,
        Some(crate::views::settings::SETTINGS),
    ));
    b
}

/// The terminal's bindings: `Terminal` (a focused pane) ⌘C copy the
/// selection, ⌘V paste, ⌘A select all, ⇧⌘V Paste as File
/// (clipboard-keys.ts, paste-as-file.ts; everything else goes to the
/// program, see `terminal::keys`), Tab / ⇧Tab unbound (gpui-component's
/// `Root` binds them to focus next / previous, and bindings beat the
/// terminal's key handler; the shell wants them for completion), and the
/// find shortcuts ⌘F / ⌘G / ⇧⌘G
/// (Ctrl+Shift+F elsewhere; find-keys.ts). `TerminalFind` (the find bar):
/// Esc closes, ⌘G / ⇧⌘G / ⌘F as in the terminal (↩ / ⇧↩ come from the
/// input's `PressEnter`).
fn terminal() -> Vec<KeyBinding> {
    let t = Some("Terminal");
    let f = Some("TerminalFind");
    let mut b = vec![
        KeyBinding::new("cmd-c", Copy, t),
        KeyBinding::new("cmd-v", Paste, t),
        KeyBinding::new("cmd-a", SelectAll, t),
        KeyBinding::new("cmd-shift-v", PasteAsFile, t),
        KeyBinding::new("tab", NoAction, t),
        KeyBinding::new("shift-tab", NoAction, t),
        KeyBinding::new("escape", FindClose, f),
    ];
    if cfg!(target_os = "macos") {
        b.extend([
            KeyBinding::new("cmd-f", FindOpen, t),
            KeyBinding::new("cmd-g", FindNext, t),
            KeyBinding::new("cmd-shift-g", FindPrevious, t),
            KeyBinding::new("cmd-f", FindOpen, f),
            KeyBinding::new("cmd-g", FindNext, f),
            KeyBinding::new("cmd-shift-g", FindPrevious, f),
        ]);
    } else {
        b.extend([
            KeyBinding::new("ctrl-shift-f", FindOpen, t),
            KeyBinding::new("ctrl-shift-f", FindOpen, f),
        ]);
    }
    b
}

/// Whether a keystroke with ⌥ (and neither ⌘ nor ⌃) composes a printable
/// ASCII character on the current layout (German ⌥L = "@"): then it is
/// text, not a shortcut. The inverse of App.tsx `isOptionShortcut` for keys
/// with ⌥.
pub fn option_composes_text(keystroke: &Keystroke) -> bool {
    let m = &keystroke.modifiers;
    if !m.alt || m.platform || m.control {
        return false;
    }
    let Some(text) = keystroke.key_char.as_deref() else {
        return false;
    };
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if (' '..='~').contains(&c))
}

/// For ⌥ action handlers: false when the keystroke that triggered the
/// action composed a character; the handler should then `cx.propagate()`.
/// True for actions not triggered by a key.
pub fn option_shortcut_applies(cx: &App) -> bool {
    !cx.try_global::<CurrentKeystroke>()
        .and_then(|k| k.0.as_ref())
        .is_some_and(option_composes_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(source: &'static str, key_char: Option<&str>) -> Keystroke {
        let mut k = Keystroke::parse(source).unwrap();
        k.key_char = key_char.map(str::to_owned);
        k
    }

    #[test]
    fn option_symbols_and_dead_keys_are_shortcuts() {
        assert!(!option_composes_text(&key("alt-b", Some("∫"))));
        assert!(!option_composes_text(&key("alt-e", Some("´"))));
        assert!(!option_composes_text(&key("alt-1", Some("¡"))));
        assert!(!option_composes_text(&key("alt-n", None)));
        assert!(!option_composes_text(&key("alt-up", None)));
    }

    #[test]
    fn option_composed_ascii_is_text() {
        assert!(option_composes_text(&key("alt-5", Some("["))));
        assert!(option_composes_text(&key("alt-l", Some("@"))));
        assert!(option_composes_text(&key("alt-n", Some("~"))));
        assert!(!option_composes_text(&key("cmd-alt-e", Some("e"))));
        assert!(!option_composes_text(&key("b", Some("b"))));
    }

    #[test]
    fn quick_ask_has_cmd_shift_n_to_itself() {
        let ks =
            gpui::KeybindingKeystroke::from_keystroke(Keystroke::parse("cmd-shift-n").unwrap());
        let bound: Vec<_> = bindings()
            .into_iter()
            .filter(|b| b.keystrokes() == [ks.clone()])
            .collect();
        assert_eq!(bound.len(), 1, "⇧⌘N is bound once");
        assert!(bound[0].action().partial_eq(&QuickAsk));
    }
}
