//! terminal-options.ts and the xterm.js defaults Civet runs with
//! (`buildDefaultTerminalOptions`), plus the colours xterm derives from its
//! theme that `crate::theme` has no token for yet (kept here; see the
//! Phase 4 report).
//!
//! Options that are xterm defaults and no-ops with Civet's settings:
//! `drawBoldTextInBrightColors: false` (bold keeps its colour),
//! `minimumContrastRatio: 1` (no contrast correction), `customGlyphs: true`
//! (see `glyphs`), `altClickMovesCursor: true` and
//! `macOptionClickForcesSelection: true` (see `view`).

use std::time::Duration;

use gpui::{Hsla, Pixels, px};
use kit::theme::{hex, hexa};

/// `fontSize`.
pub const FONT_SIZE: Pixels = px(13.);
/// `scrollback`: lines of local scrollback. A Full replays the newest
/// 1000; older lines are paged from the daemon.
pub const SCROLLBACK_ROWS: usize = 10_000;
/// `scrollSensitivity`: rows per wheel line.
pub const SCROLL_SENSITIVITY: f32 = 1.15;
/// `fastScrollSensitivity`: with ⌥ held.
pub const FAST_SCROLL_SENSITIVITY: f32 = 5.;
/// `scrollbar.width`: the overlay scrollbar's gutter, kept out of the grid.
pub const SCROLLBAR_WIDTH: Pixels = px(7.);
/// xterm's slider corner radius (main.css `.xterm-slider`).
pub const SLIDER_RADIUS: Pixels = px(4.);
/// `cursorBlink: true`: xterm's blink interval.
pub const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(600);
/// xterm stops blinking after this long without input (and shows the
/// cursor).
pub const CURSOR_BLINK_IDLE: Duration = Duration::from_secs(5 * 60);
/// pane-controller.ts `RESIZE_DEBOUNCE_MS`.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(100);
/// pane-controller.ts `FIND_HIGHLIGHT_LIMIT`: matches highlighted; past this
/// the counter shows "1000+".
pub const FIND_HIGHLIGHT_LIMIT: usize = 1000;
/// The search addon re-highlights this long after output arrives.
pub const FIND_REFRESH_DELAY: Duration = Duration::from_millis(200);
/// xterm's `ALT_CLICK_MOVE_CURSOR_TIME`: an ⌥-click shorter than this moves
/// the cursor.
pub const ALT_CLICK_MOVE_CURSOR_TIME: Duration = Duration::from_millis(500);
/// main.css `.pane-unfocused > .terminal-host { opacity: 0.82 }`.
pub const UNFOCUSED_PANE_OPACITY: f32 = 0.82;

/// Colours xterm derives from `TERMINAL_THEME_DARK` and
/// `FIND_DECORATIONS` that have no theme token (yet).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExtraColors {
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

impl ExtraColors {
    pub fn dark() -> Self {
        Self {
            slider: hexa(0xe0e0_e033),
            slider_hover: hexa(0xe0e0_e066),
            slider_active: hexa(0xe0e0_e080),
            match_ruler: hex(0xa68b4a),
            active_match_ruler: hex(0xf0c674),
        }
    }
}
