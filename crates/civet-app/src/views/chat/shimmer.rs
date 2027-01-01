//! Words with a soft light passing over them, for as long as something runs.
//!
//! The words are drawn in the bright colour, and a veil of the background's
//! over them brings them down to the quiet one, but for a gap that moves.
//! The veil is a timed SVG: the window moves it in the scene it already has,
//! so the conversation around it isn't drawn again for it (an animated
//! element, or a view of its own, would draw every view above it).

use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Div, Hsla, Rgba, SharedString, TimedTransformation, Transformation, div, point, px, svg,
};

/// From one light to the next, which is how far the veil moves in [`PERIOD`].
const SPACING: f32 = 160.;
const PERIOD: Duration = Duration::from_secs(2);
const MAX_FPS: f32 = 30.;
/// Longer words are cut off: the veil has to cover them all along.
const MAX_WIDTH: f32 = 320.;
const HEIGHT: f32 = 24.;

/// `MAX_WIDTH + SPACING` wide, with a gap at the end of each `SPACING`.
const VEIL: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="24" viewBox="0 0 480 24"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="160" y2="0" spreadMethod="repeat"><stop offset="0" stop-color="#000"/><stop offset=".65" stop-color="#000"/><stop offset=".7375" stop-color="#000" stop-opacity=".5"/><stop offset=".825" stop-color="#000" stop-opacity="0"/><stop offset=".9125" stop-color="#000" stop-opacity=".5"/><stop offset="1" stop-color="#000"/></linearGradient></defs><rect width="480" height="24" fill="url(#g)"/></svg>"##;

/// How much of `background` over `bright` makes `quiet`.
fn veil_alpha(bright: Hsla, quiet: Hsla, background: Hsla) -> f32 {
    let sum = |c: Hsla| {
        let c = Rgba::from(c);
        c.r + c.g + c.b
    };
    let (bright, quiet, background) = (sum(bright), sum(quiet), sum(background));
    let range = bright - background;
    if range.abs() < 0.01 {
        return 0.;
    }
    ((bright - quiet) / range).clamp(0., 1.)
}

/// `words` on one line of `background`, in `quiet` with a light of `bright`.
/// They stay `quiet` when motion is to be reduced.
pub(super) fn shimmer(
    words: impl Into<SharedString>,
    bright: Hsla,
    quiet: Hsla,
    background: Hsla,
) -> Div {
    let moves = TimedTransformation::new(PERIOD)
        .to(Transformation::translate(point(px(SPACING), px(0.))))
        .with_max_fps(MAX_FPS);
    div()
        .relative()
        .h(px(HEIGHT))
        .flex()
        .items_center()
        .min_w_0()
        .max_w(px(MAX_WIDTH))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(bright)
        .child(words.into())
        .child(
            svg()
                .data(VEIL)
                .absolute()
                .top_0()
                .left(px(-SPACING))
                .w(px(MAX_WIDTH + SPACING))
                .h(px(HEIGHT))
                .text_color(background.opacity(veil_alpha(bright, quiet, background)))
                .with_timed_transformation(moves),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_veil_makes_the_quiet_colour() {
        let grey = |l| gpui::hsla(0., 0., l, 1.);
        let near = |a: f32, b: f32| assert!((a - b).abs() < 0.01, "{a} {b}");
        near(veil_alpha(grey(0.9), grey(0.5), grey(0.1)), 0.5);
        near(veil_alpha(grey(0.1), grey(0.3), grey(0.9)), 0.25);
        near(veil_alpha(grey(0.5), grey(0.5), grey(0.5)), 0.);
    }
}
