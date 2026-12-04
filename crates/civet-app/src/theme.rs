//! Civet's theme: kit's shared dark theme ([`kit::theme`], main.css's `.dark`
//! block, its type scale and fonts) plus Civet's own tokens: agent / PR /
//! prompt colours from main.css and the terminal's palette
//! (`ui/src/terminal/terminal-options.ts`).
//!
//! [`Palette`] derefs to kit's palette, so `cx.palette().body` and
//! `cx.palette().term.background` both work; read it with `cx.palette()`
//! ([`ActivePalette`]). The type scale, radii and fonts are kit's, re-exported
//! here (the rem is 13 px: write Tailwind sizes in px).

use std::ops::Deref;

use gpui::{App, Global, Hsla, Rgba};
pub use kit::theme::{GEIST, MONO_FONT, UI_FONT, radius, text};
use kit::theme::{hex, hexa};

/// The terminal's colours (terminal-options.ts `TERMINAL_THEME_DARK`:
/// Ghostty's default palette with softer text) and the find highlights
/// (`FIND_DECORATIONS`). The terminal stays dark in every app theme.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalColors {
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub cursor_accent: Hsla,
    pub selection_background: Hsla,
    pub selection_foreground: Hsla,
    /// ANSI 0–15: black, red, green, yellow, blue, magenta, cyan, white,
    /// then the bright ones.
    pub ansi: [Rgba; 16],
    /// Every find match.
    pub find_match: Hsla,
    /// The selected find match and its outline.
    pub find_active: Hsla,
    pub find_active_border: Hsla,
}

impl TerminalColors {
    pub fn dark() -> Self {
        let ansi = [
            0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6,
            0x666666, 0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
        ]
        .map(gpui::rgb);
        Self {
            background: hex(0x282c34),
            foreground: hex(0xe0e0e0),
            cursor: hex(0xffffff),
            cursor_accent: hex(0x282c34),
            selection_background: hex(0xffffff),
            selection_foreground: hex(0x282c34),
            ansi,
            find_match: hex(0x5a4d2a),
            find_active: hex(0x9c7a2e),
            find_active_border: hex(0xf0c674),
        }
    }

    /// xterm's 256-colour palette: the 16 above, the 6×6×6 cube, the grey
    /// ramp.
    pub fn indexed(&self, i: u8) -> Rgba {
        match i {
            0..16 => self.ansi[usize::from(i)],
            16..232 => {
                let i = u32::from(i - 16);
                let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
                gpui::rgb((level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6))
            }
            232..=255 => {
                let v = 8 + u32::from(i - 232) * 10;
                gpui::rgb((v << 16) | (v << 8) | v)
            }
        }
    }
}

/// kit's palette plus Civet's tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    base: kit::theme::Palette,
    /// `--agent-question` #f1b567: an agent waiting for an answer.
    pub agent_question: Hsla,
    /// `--pr-merged` #a78bfa.
    pub pr_merged: Hsla,
    /// `--prompt-user` #b5bd68.
    pub prompt_user: Hsla,
    /// `--prompt-path` #7bafe9.
    pub prompt_path: Hsla,
    /// `--tab-group-split-divider` #3a3b3b.
    pub split_divider: Hsla,
    /// `--tab-group-split-divider-strong` #599de7.
    pub split_divider_strong: Hsla,
    /// `--scrim-palette` rgb(0 0 0 / 0.45).
    pub scrim_palette: Hsla,
    /// The terminal.
    pub term: TerminalColors,
}

impl Deref for Palette {
    type Target = kit::theme::Palette;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl Global for Palette {}

impl Palette {
    /// main.css `.dark` (Civet's only theme).
    pub fn dark() -> Self {
        Self {
            agent_question: hex(0xf1b567),
            pr_merged: hex(0xa78bfa),
            prompt_user: hex(0xb5bd68),
            prompt_path: hex(0x7bafe9),
            split_divider: hex(0x3a3b3b),
            split_divider_strong: hex(0x599de7),
            scrim_palette: hexa(0x00000073),
            term: TerminalColors::dark(),
            base: kit::theme::Palette::dark(),
        }
    }
}

/// Civet's palette from any context that derefs to [`App`].
pub trait ActivePalette {
    fn palette(&self) -> &Palette;
}

impl ActivePalette for App {
    fn palette(&self) -> &Palette {
        self.global::<Palette>()
    }
}

/// Installs kit's theme ([`kit::theme::init`]), then Civet's palette. Call
/// after `gpui_component::init`.
pub fn init(cx: &mut App) {
    kit::theme::init(cx);
    cx.set_global(Palette::dark());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_main_css_and_terminal_options() {
        let p = Palette::dark();
        // Derefs to kit's palette (the same .dark values as Civet's main.css).
        assert_eq!(p.background, hex(0x151616));
        assert_eq!(p.chrome, hex(0x181819));
        assert_eq!(p.status_run, hex(0x599de7));
        assert_eq!(p.pr_merged, hex(0xa78bfa));
        assert_eq!(p.term.background, hex(0x282c34));
        assert_eq!(p.term.indexed(1), gpui::rgb(0xcc6666));
        // The cube and the grey ramp, as xterm computes them.
        assert_eq!(p.term.indexed(16), gpui::rgb(0x000000));
        assert_eq!(p.term.indexed(196), gpui::rgb(0xff0000));
        assert_eq!(p.term.indexed(231), gpui::rgb(0xffffff));
        assert_eq!(p.term.indexed(232), gpui::rgb(0x080808));
        assert_eq!(p.term.indexed(255), gpui::rgb(0xeeeeee));
    }
}
