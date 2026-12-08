//! Civet's theme: kit's shared themes ([`kit::theme`]: the built-in colour
//! themes, the type scale and the fonts) plus Civet's own tokens: agent / PR
//! / prompt colours and the terminal's palette, derived from whichever kit
//! theme is on. On the default theme they are main.css's and
//! `ui/src/terminal/terminal-options.ts`'s values exactly.
//!
//! [`Palette`] derefs to kit's palette, so `cx.palette().body` and
//! `cx.palette().term.background` both work; read it with `cx.palette()`
//! ([`ActivePalette`]). [`set`] switches themes at runtime (the `theme`
//! pref); views read colours in `render`, and anything that caches colours
//! (highlighted code) observes the [`Palette`] global. The type scale, radii
//! and fonts are kit's, re-exported here (the rem is 13 px: write Tailwind
//! sizes in px).

use std::ops::Deref;

use gpui::{App, Global, Hsla, Rgba};
pub use kit::theme::{DEFAULT_THEME, GEIST, MONO_FONT, THEMES, ThemeInfo, UI_FONT, radius, text};
use kit::theme::{hex, hexa, mix};

/// The terminal's colours (the theme's `terminal.*`; on the default theme
/// terminal-options.ts `TERMINAL_THEME_DARK`: Ghostty's default palette
/// with softer text), the find highlights (`FIND_DECORATIONS`) and the
/// colours xterm derives from them.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalColors {
    pub background: Hsla,
    pub foreground: Hsla,
    pub cursor: Hsla,
    pub cursor_accent: Hsla,
    pub selection_background: Hsla,
    /// The text of selected cells; None keeps each cell's own colour (a
    /// translucent selection).
    pub selection_foreground: Option<Hsla>,
    /// ANSI 0–15: black, red, green, yellow, blue, magenta, cyan, white,
    /// then the bright ones.
    pub ansi: [Rgba; 16],
    /// Every find match.
    pub find_match: Hsla,
    /// The selected find match and its outline.
    pub find_active: Hsla,
    pub find_active_border: Hsla,
    /// `scrollbarSliderBackground`: foreground at 20 %.
    pub slider: Hsla,
    /// `scrollbarSliderHoverBackground`: 40 %.
    pub slider_hover: Hsla,
    /// `scrollbarSliderActiveBackground`: 50 %.
    pub slider_active: Hsla,
    /// `FIND_DECORATIONS.matchOverviewRuler`.
    pub match_ruler: Hsla,
    /// `FIND_DECORATIONS.activeMatchColorOverviewRuler`.
    pub active_match_ruler: Hsla,
}

impl TerminalColors {
    /// The default theme's terminal.
    pub fn dark() -> Self {
        Self::from_base(&kit::theme::Palette::dark())
    }

    /// The terminal of kit theme `p`.
    pub fn from_base(p: &kit::theme::Palette) -> Self {
        let a = &p.ansi;
        let yellow: Hsla = a.colors[3].into();
        let default = p.theme.id == DEFAULT_THEME;
        // An opaque selection (the default theme's white) inverts the cell;
        // a translucent one keeps the text's colours.
        let opaque = a.selection.a >= 0.99;
        let along = |t: f32| mix(a.background, yellow, t);
        Self {
            background: a.background,
            foreground: a.foreground,
            cursor: a.cursor,
            cursor_accent: a.background,
            selection_background: a.selection,
            selection_foreground: opaque.then_some(a.background),
            ansi: a.colors,
            find_match: if default { hex(0x5a4d2a) } else { along(0.3) },
            find_active: if default { hex(0x9c7a2e) } else { along(0.6) },
            find_active_border: yellow,
            slider: a.foreground.opacity(51. / 255.),
            slider_hover: a.foreground.opacity(102. / 255.),
            slider_active: a.foreground.opacity(128. / 255.),
            match_ruler: if default { hex(0xa68b4a) } else { along(0.7) },
            active_match_ruler: yellow,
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
    /// The default theme (main.css `.dark`).
    pub fn dark() -> Self {
        Self::from_base(kit::theme::Palette::dark())
    }

    /// The built-in theme `id` (the default one for an unknown id).
    pub fn named(id: &str) -> Self {
        Self::from_base(kit::theme::Palette::named_or_default(id))
    }

    /// Civet's tokens for kit theme `base`.
    pub fn from_base(base: kit::theme::Palette) -> Self {
        let dark = base.is_dark();
        Self {
            agent_question: base.status_wait,
            pr_merged: base.status_done,
            prompt_user: base.ansi.colors[2].into(),
            prompt_path: base.link,
            split_divider: base.border_strong,
            split_divider_strong: base.ring,
            scrim_palette: hexa(if dark { 0x00000073 } else { 0x00000040 }),
            term: TerminalColors::from_base(&base),
            base,
        }
    }

    /// A translucent wash of `alpha`: white over a dark theme (main.css's
    /// `rgb(255 255 255 / a)` hairlines and fills), black over a light one.
    pub fn veil(&self, alpha: f32) -> Hsla {
        let c = if self.is_dark() {
            gpui::white()
        } else {
            gpui::black()
        };
        c.opacity(alpha)
    }

    /// The kit palette under Civet's tokens.
    pub fn base(&self) -> &kit::theme::Palette {
        &self.base
    }
}

/// The current theme's syntax colours (the default theme's before the
/// theme is installed, as in tests that don't install one).
pub fn current_syntax(cx: &App) -> kit::theme::Syntax {
    cx.try_global::<Palette>()
        .map_or_else(|| kit::theme::Palette::dark().syntax, |p| p.syntax)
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

/// Installs the default theme (see [`set`]). Call after
/// `gpui_component::init`; the saved theme is applied once the prefs load.
pub fn init(cx: &mut App) {
    set(DEFAULT_THEME, cx);
}

/// Switches to the built-in theme `id` (the default one if `id` is
/// unknown): kit's theme ([`kit::theme::set`]), Civet's overrides of it
/// ([`apply_overrides`]), then Civet's palette. Every window is refreshed,
/// and observers of the [`Palette`] global re-derive what they cached.
pub fn set(id: &str, cx: &mut App) {
    let palette = Palette::from_base(kit::theme::set(id, cx));
    let p = palette.clone();
    gpui_component::Theme::update(cx, move |theme| apply_overrides(&p, theme));
    cx.set_global(palette);
}

/// Applies the `theme` pref now and whenever it changes. A theme shown
/// without being saved (the picker's preview) stays until the pref changes
/// or the picker puts the saved one back.
pub fn follow_pref(prefs: &gpui::Entity<crate::models::prefs::Prefs>, cx: &mut App) {
    let saved = prefs.read(cx).get().theme.clone();
    let current = cx.try_global::<Palette>().map(|p| p.theme.id);
    // Tests that never installed a theme keep running without one.
    if (current.is_some() || saved != DEFAULT_THEME) && current != Some(saved.as_str()) {
        set(&saved, cx);
    }
    cx.subscribe(
        prefs,
        |prefs, e: &crate::models::prefs::PrefsChanged, cx| {
            let theme = prefs.read(cx).get().theme.clone();
            if theme != e.prev.theme {
                set(&theme, cx);
            }
        },
    )
    .detach();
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
///   dark editor is a near-black #0a0a0a. On the default theme its caret
///   line and line numbers stay gpui-component's own (kit's default editor
///   surface is Boa's SQL editor's); other themes use the theme's.
pub fn apply_overrides(p: &Palette, theme: &mut gpui_component::Theme) {
    let editor = &mut std::sync::Arc::make_mut(&mut theme.highlight_theme).style;
    editor.editor_background = Some(p.background);
    editor.editor_gutter_background = Some(p.background);
    if p.theme.id == DEFAULT_THEME {
        let stock = gpui_component::highlighter::HighlightTheme::default_dark();
        editor.editor_foreground = stock.style.editor_foreground;
        editor.editor_active_line = stock.style.editor_active_line;
        editor.editor_line_number = stock.style.editor_line_number;
        editor.editor_active_line_number = stock.style.editor_active_line_number;
    }
    let destructive = p.destructive;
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

    #[test]
    fn the_default_theme_keeps_civets_own_values() {
        let p = Palette::dark();
        assert_eq!(p.theme.id, DEFAULT_THEME);
        assert_eq!(p.agent_question, hex(0xf1b567));
        assert_eq!(p.prompt_user, hex(0xb5bd68));
        assert_eq!(p.prompt_path, hex(0x7bafe9));
        assert_eq!(p.split_divider, hex(0x3a3b3b));
        assert_eq!(p.split_divider_strong, hex(0x599de7));
        assert_eq!(p.scrim_palette, hexa(0x00000073));
        let t = &p.term;
        assert_eq!(t.foreground, hex(0xe0e0e0));
        assert_eq!(t.cursor, hex(0xffffff));
        assert_eq!(t.cursor_accent, hex(0x282c34));
        assert_eq!(t.selection_background, hex(0xffffff));
        assert_eq!(t.selection_foreground, Some(hex(0x282c34)));
        assert_eq!(t.find_match, hex(0x5a4d2a));
        assert_eq!(t.find_active, hex(0x9c7a2e));
        assert_eq!(t.find_active_border, hex(0xf0c674));
        assert_eq!(t.slider, hexa(0xe0e0_e033));
        assert_eq!(t.slider_hover, hexa(0xe0e0_e066));
        assert_eq!(t.slider_active, hexa(0xe0e0_e080));
        assert_eq!(t.match_ruler, hex(0xa68b4a));
        assert_eq!(t.active_match_ruler, hex(0xf0c674));
        assert_eq!(t.indexed(15), gpui::rgb(0xeaeaea));
        assert_eq!(p.veil(0.08), gpui::hsla(0., 0., 1., 0.08));
    }

    #[test]
    fn a_light_theme_derives_civets_tokens_from_it() {
        let p = Palette::named("light-modern");
        assert!(!p.is_dark());
        assert_eq!(p.term.background, p.ansi.background);
        assert_eq!(p.term.ansi, p.ansi.colors);
        assert_eq!(p.pr_merged, p.status_done);
        // A translucent selection keeps the text's colours.
        let p = Palette::named("github-light");
        assert_eq!(p.term.selection_foreground, None);
        assert!(p.term.find_match != p.term.background);
        assert_eq!(p.veil(0.08), gpui::black().opacity(0.08));
        // Unknown ids show the default theme.
        assert_eq!(Palette::named("nope"), Palette::dark());
    }

    #[gpui::test]
    fn set_switches_every_layer_and_keeps_the_default_editor(cx: &mut gpui::TestAppContext) {
        use gpui_component::ActiveTheme as _;
        cx.update(|cx| {
            gpui_component::init(cx);
            // What Civet's editor looked like before themes: gpui-component's
            // stock dark editor under the page background.
            gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
            let stock = cx.theme().highlight_theme.style.clone();
            init(cx);
            let style = cx.theme().highlight_theme.style.clone();
            assert_eq!(style.editor_background, Some(hex(0x151616)));
            assert_eq!(style.editor_gutter_background, Some(hex(0x151616)));
            assert_eq!(style.editor_active_line, stock.editor_active_line);
            assert_eq!(style.editor_line_number, stock.editor_line_number);
            assert_eq!(style.editor_foreground, stock.editor_foreground);

            set("solarized-light", cx);
            let p = cx.palette().clone();
            assert_eq!(p.theme.id, "solarized-light");
            assert_eq!(kit::theme::ActivePalette::palette(cx), p.base());
            assert!(!cx.theme().is_dark());
            assert_eq!(cx.theme().background, p.background);
            assert_eq!(cx.theme().button_danger, p.destructive);
            assert!(!cx.theme().focus_ring);
            let style = &cx.theme().highlight_theme.style;
            assert_eq!(style.editor_background, Some(p.background));
            assert_eq!(style.editor_line_number, Some(p.editor.gutter));
            assert_eq!(current_syntax(cx), p.syntax);

            set(DEFAULT_THEME, cx);
            assert_eq!(cx.palette(), &Palette::dark());
            assert!(cx.theme().is_dark());
        });
    }

    #[gpui::test]
    fn follows_the_theme_pref(cx: &mut gpui::TestAppContext) {
        use crate::models::prefs::{PrefValues, Prefs};
        use gpui::AppContext as _;
        let prefs = cx.update(|cx| {
            gpui_component::init(cx);
            init(cx);
            let prefs = cx.new(|_| {
                Prefs::in_memory(PrefValues {
                    theme: "nord".into(),
                    ..PrefValues::default()
                })
            });
            follow_pref(&prefs, cx);
            assert_eq!(cx.palette().theme.id, "nord");
            prefs
        });
        cx.update(|cx| {
            prefs.update(cx, |p, cx| {
                p.update(cx, |v| v.theme = "github-light".into())
            })
        });
        cx.update(|cx| assert_eq!(cx.palette().theme.id, "github-light"));
        // Another pref leaves a previewed theme alone.
        cx.update(|cx| set("dracula", cx));
        cx.update(|cx| prefs.update(cx, |p, cx| p.update(cx, |v| v.recent_count = 8)));
        cx.update(|cx| assert_eq!(cx.palette().theme.id, "dracula"));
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
