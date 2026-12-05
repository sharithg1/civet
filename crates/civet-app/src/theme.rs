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

/// Installs kit's theme ([`kit::theme::init`]), Civet's overrides of it
/// ([`apply_overrides`]), then Civet's palette. Call after
/// `gpui_component::init`.
pub fn init(cx: &mut App) {
    kit::theme::init(cx);
    gpui_component::Theme::update(cx, apply_overrides);
    cx.set_global(Palette::dark());
}

/// Where gpui-component's defaults differ from the TS's shadcn components:
///
/// - `variant="destructive"` buttons (button.tsx) are solid
///   `bg-destructive` with white text, `bg-destructive/90` on hover.
///   gpui-component's `danger()` falls back to a 20 % tint with red text.
/// - Focused inputs and textareas show a 1 px `border-ring` (#599de7).
///   gpui-component adds a second, translucent ring outside the border;
///   with `focus_ring` off it keeps only the ring-coloured border.
/// - The file editor (`EditorState`) sits on the work area's background,
///   gutter included, like the read-only source view; gpui-component's
///   dark editor is a near-black #0a0a0a.
pub fn apply_overrides(theme: &mut gpui_component::Theme) {
    let background = kit::theme::Palette::dark().background;
    let editor = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
    editor.editor_background = Some(background);
    editor.editor_gutter_background = Some(background);
    let destructive = kit::theme::Palette::dark().destructive;
    let c = &mut theme.colors;
    c.button_danger = destructive;
    c.button_danger_foreground = gpui::white();
    c.button_danger_hover = destructive.opacity(0.9);
    c.button_danger_active = destructive.opacity(0.9);
    theme.focus_ring = false;
}

/// button.tsx's `disabled:opacity-50`: a disabled button keeps its own
/// colours and fades to half. gpui-component draws every disabled
/// primary / danger button as a 15 % tint with muted text instead, and
/// its theme has no colour for that, so the button carries its own:
/// `.primary_disabled(off, cx)` in place of `.primary().disabled(off)`.
pub trait ButtonDisabledExt: Sized {
    fn primary_disabled(self, disabled: bool, cx: &App) -> Self;
    fn danger_disabled(self, disabled: bool, cx: &App) -> Self;
}

impl ButtonDisabledExt for gpui_component::button::Button {
    fn primary_disabled(self, disabled: bool, cx: &App) -> Self {
        use gpui_component::{Disableable as _, button::ButtonVariants as _};
        let t = gpui_component::ActiveTheme::theme(cx);
        // Dark text: half of it over the dark page is about itself.
        let (bg, fg) = (t.tokens.button_primary.color, t.button_primary_foreground);
        faded(self.primary().disabled(disabled), disabled, bg, fg)
    }

    fn danger_disabled(self, disabled: bool, cx: &App) -> Self {
        use gpui_component::{Disableable as _, button::ButtonVariants as _};
        let t = gpui_component::ActiveTheme::theme(cx);
        // White text: half of it over the dark page is a mid grey.
        let (bg, fg) = (t.tokens.button_danger.color, t.button_danger_foreground);
        faded(
            self.danger().disabled(disabled),
            disabled,
            bg,
            fg.opacity(0.5),
        )
    }
}

/// gpui-component replays the caller's own style over its disabled state,
/// so these win over the tint. CSS `opacity` fades the button as one layer;
/// GPUI's fades each primitive, so the text would show the half-faded fill
/// through it. Fade the fill and pass the text's colour as the layer would
/// show it instead.
fn faded(
    b: gpui_component::button::Button,
    disabled: bool,
    bg: Hsla,
    fg: Hsla,
) -> gpui_component::button::Button {
    use gpui::{Styled as _, prelude::FluentBuilder as _};
    b.when(disabled, |b| {
        b.bg(bg.opacity(0.5))
            .border_color(bg.opacity(0.5))
            .text_color(fg)
    })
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

    #[gpui::test]
    fn danger_buttons_are_solid_and_focus_shows_only_the_border(cx: &mut gpui::TestAppContext) {
        use gpui_component::ActiveTheme as _;
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx);
            let t = cx.theme();
            // button.tsx `destructive`: bg-destructive, text-white.
            assert_eq!(t.button_danger, hex(0xf07178));
            assert_eq!(t.tokens.button_danger.color, hex(0xf07178));
            assert_eq!(t.button_danger_foreground, gpui::white());
            assert!((t.tokens.button_danger_hover.color.a - 0.9).abs() < 0.001);
            // input.tsx: focus-visible:border-ring, no outer ring.
            assert!(!t.focus_ring);
            assert_eq!(t.ring, hex(0x599de7));
        });
    }

    #[gpui::test]
    fn disabled_buttons_keep_their_colours_at_half_opacity(cx: &mut gpui::TestAppContext) {
        use gpui::Styled as _;
        use gpui_component::ActiveTheme as _;
        use gpui_component::button::Button;
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx);
            let t = cx.theme().clone();
            // button.tsx: `bg-primary text-primary-foreground` and
            // `disabled:opacity-50`.
            let mut b = Button::new("p").primary_disabled(true, cx);
            let s = b.style();
            let primary = t.tokens.button_primary.color;
            assert_eq!(s.background, Some(primary.opacity(0.5).into()));
            // White on the dark theme, so a disabled one is white at 50 %.
            assert!(primary.l > 0.9);
            assert_eq!(s.text.color, Some(t.button_primary_foreground));
            let mut b = Button::new("d").danger_disabled(true, cx);
            let danger = t.tokens.button_danger.color;
            assert_eq!(b.style().background, Some(danger.opacity(0.5).into()));
            assert_eq!(b.style().text.color, Some(gpui::white().opacity(0.5)));
            // Enabled ones are left to the variant.
            let mut b = Button::new("e").primary_disabled(false, cx);
            assert_eq!(b.style().opacity, None);
            assert_eq!(b.style().background, None);
        });
    }
}
