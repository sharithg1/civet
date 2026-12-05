//! Keystrokes → the bytes a terminal program expects, as xterm.js sends them
//! with Civet's options (terminal-options.ts: `macOptionIsMeta: false`) and
//! its custom key handlers (newline-keys.ts: ⇧↵ → ESC CR; word-keys.ts:
//! ⌥← / ⌥→ → ESC b / ESC f).
//!
//! [`encode`] only answers for keys that are not plain text: named keys
//! (arrows, Enter, F-keys, …) and Ctrl combinations. Printable characters,
//! with or without ⌥ (which composes characters on macOS: ⌥e e = é, German
//! ⌥L = @), come through the platform's text input instead (IME, dead keys),
//! so they return None here. ⌘ combinations are the app's (copy, paste,
//! menus): None.

use gpui::Keystroke;

/// Terminal modes that change what keys send.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModes {
    /// DECCKM: arrows / Home / End send SS3 instead of CSI.
    pub app_cursor: bool,
}

/// Sent for ⇧↵ (newline-keys.ts `SHIFT_ENTER_SEQUENCE`): Claude Code reads it
/// as "newline", zsh inserts a literal newline.
pub const SHIFT_ENTER: &[u8] = b"\x1b\r";
/// ⌥← (word-keys.ts): backward-word.
pub const WORD_LEFT: &[u8] = b"\x1bb";
/// ⌥→ (word-keys.ts): forward-word.
pub const WORD_RIGHT: &[u8] = b"\x1bf";

/// The bytes for `keystroke`, or None when it is text (or not the
/// terminal's).
pub fn encode(keystroke: &Keystroke, modes: KeyModes) -> Option<Vec<u8>> {
    let m = &keystroke.modifiers;
    if m.platform {
        return None;
    }
    let (shift, alt, ctrl) = (m.shift, m.alt, m.control);
    // xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    let param = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let key = keystroke.key.as_str();

    let csi_letter = |letter: u8| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{}", letter as char).into_bytes()
        } else if modes.app_cursor {
            vec![0x1b, b'O', letter]
        } else {
            vec![0x1b, b'[', letter]
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[{n};{param}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3_fn = |letter: u8| -> Vec<u8> {
        if param > 1 {
            format!("\x1b[1;{param}{}", letter as char).into_bytes()
        } else {
            vec![0x1b, b'O', letter]
        }
    };
    let meta = |bytes: &[u8]| -> Vec<u8> {
        let mut v = Vec::with_capacity(bytes.len() + 1);
        if alt {
            v.push(0x1b);
        }
        v.extend_from_slice(bytes);
        v
    };

    let bytes = match key {
        "enter" => {
            if shift && !alt && !ctrl {
                SHIFT_ENTER.to_vec()
            } else {
                meta(b"\r")
            }
        }
        "tab" => {
            if shift {
                b"\x1b[Z".to_vec()
            } else {
                meta(b"\t")
            }
        }
        "escape" => meta(b"\x1b"),
        "backspace" => {
            if ctrl {
                meta(b"\x08")
            } else {
                meta(b"\x7f")
            }
        }
        "space" => {
            if ctrl {
                meta(b"\0")
            } else {
                // Text (⇧/⌥ space included).
                return None;
            }
        }
        "left" | "right" if alt && !shift && !ctrl => {
            if key == "left" {
                WORD_LEFT.to_vec()
            } else {
                WORD_RIGHT.to_vec()
            }
        }
        "up" => csi_letter(b'A'),
        "down" => csi_letter(b'B'),
        "right" => csi_letter(b'C'),
        "left" => csi_letter(b'D'),
        "home" => csi_letter(b'H'),
        "end" => csi_letter(b'F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => ss3_fn(b'P'),
        "f2" => ss3_fn(b'Q'),
        "f3" => ss3_fn(b'R'),
        "f4" => ss3_fn(b'S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ if ctrl => {
            let c = control_byte(key)?;
            meta(&[c])
        }
        _ => return None,
    };
    Some(bytes)
}

/// Ctrl + `key` as a C0 control byte (xterm's table), or None.
fn control_byte(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' | ' ' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(spec: &'static str) -> Option<Vec<u8>> {
        encode(&Keystroke::parse(spec).unwrap(), KeyModes::default())
    }

    fn app(spec: &'static str) -> Option<Vec<u8>> {
        encode(
            &Keystroke::parse(spec).unwrap(),
            KeyModes { app_cursor: true },
        )
    }

    #[test]
    fn named_keys() {
        assert_eq!(enc("enter").unwrap(), b"\r");
        assert_eq!(enc("backspace").unwrap(), b"\x7f");
        assert_eq!(enc("ctrl-backspace").unwrap(), b"\x08");
        assert_eq!(enc("alt-backspace").unwrap(), b"\x1b\x7f");
        assert_eq!(enc("tab").unwrap(), b"\t");
        assert_eq!(enc("shift-tab").unwrap(), b"\x1b[Z");
        assert_eq!(enc("escape").unwrap(), b"\x1b");
        assert_eq!(enc("up").unwrap(), b"\x1b[A");
        assert_eq!(app("up").unwrap(), b"\x1bOA");
        assert_eq!(enc("shift-up").unwrap(), b"\x1b[1;2A");
        assert_eq!(enc("ctrl-left").unwrap(), b"\x1b[1;5D");
        assert_eq!(enc("home").unwrap(), b"\x1b[H");
        assert_eq!(app("end").unwrap(), b"\x1bOF");
        assert_eq!(enc("delete").unwrap(), b"\x1b[3~");
        assert_eq!(enc("pageup").unwrap(), b"\x1b[5~");
        assert_eq!(enc("f1").unwrap(), b"\x1bOP");
        assert_eq!(enc("shift-f1").unwrap(), b"\x1b[1;2P");
        assert_eq!(enc("f12").unwrap(), b"\x1b[24~");
    }

    #[test]
    fn civet_overrides() {
        // newline-keys.ts and word-keys.ts.
        assert_eq!(enc("shift-enter").unwrap(), SHIFT_ENTER);
        assert_eq!(enc("alt-left").unwrap(), WORD_LEFT);
        assert_eq!(enc("alt-right").unwrap(), WORD_RIGHT);
        // Other modifier mixes keep xterm's encoding.
        assert_eq!(enc("alt-shift-left").unwrap(), b"\x1b[1;4D");
        assert_eq!(enc("alt-up").unwrap(), b"\x1b[1;3A");
    }

    #[test]
    fn control_keys() {
        assert_eq!(enc("ctrl-c").unwrap(), [3]);
        assert_eq!(enc("ctrl-a").unwrap(), [1]);
        assert_eq!(enc("ctrl-[").unwrap(), [0x1b]);
        assert_eq!(enc("ctrl-space").unwrap(), [0]);
        assert_eq!(enc("ctrl-alt-c").unwrap(), [0x1b, 3]);
    }

    #[test]
    fn text_and_app_keys_are_not_encoded() {
        // Text comes through the platform's input (IME, ⌥ compositions).
        assert_eq!(enc("a"), None);
        assert_eq!(enc("shift-a"), None);
        assert_eq!(enc("alt-e"), None);
        assert_eq!(enc("space"), None);
        // ⌘ is the app's.
        assert_eq!(enc("cmd-c"), None);
        assert_eq!(enc("cmd-left"), None);
    }
}
