//! Procedural glyphs, as xterm.js's `customGlyphs` (on by default) draws
//! them: box drawing (U+2500–U+257F), block elements (U+2580–U+259F) and the
//! Powerline separators (U+E0B0–U+E0BF) are drawn on the cell grid instead
//! of taken from a font, so borders join across cells and rows.
//!
//! [`glyph`] returns the shapes of a character for one cell, in pixels
//! relative to the cell's top-left corner; the element paints them in the
//! cell's foreground colour. Lines are 1 px (light) or 3 px (heavy), as
//! xterm's `strokeWidth`; double lines sit 0.15 cell widths either side of
//! the centre.

/// One shape of a glyph (pixels, relative to the cell's top-left).
#[derive(Debug, Clone, PartialEq)]
pub enum Prim {
    /// A filled rectangle; `alpha` scales the colour (shades).
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
    },
    /// A filled polygon.
    Fill(Vec<(f32, f32)>),
    /// A polyline of `width` px.
    Stroke { points: Vec<(f32, f32)>, width: f32 },
}

/// Whether `c` is drawn procedurally (cheap test for the renderer).
pub fn is_custom(c: char) -> bool {
    matches!(c as u32, 0x2500..=0x259F | 0xE0B0..=0xE0BF)
}

const LIGHT: f32 = 1.;
const HEAVY: f32 = 3.;

/// Arm weights: none, light, heavy, double.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum W {
    N,
    L,
    H,
    D,
}

use W::{D, H, L, N};

/// Arms of a box-drawing character: up, right, down, left.
fn arms(c: char) -> Option<[W; 4]> {
    Some(match c {
        '─' => [N, L, N, L],
        '━' => [N, H, N, H],
        '│' => [L, N, L, N],
        '┃' => [H, N, H, N],
        '┌' => [N, L, L, N],
        '┍' => [N, H, L, N],
        '┎' => [N, L, H, N],
        '┏' => [N, H, H, N],
        '┐' => [N, N, L, L],
        '┑' => [N, N, L, H],
        '┒' => [N, N, H, L],
        '┓' => [N, N, H, H],
        '└' => [L, L, N, N],
        '┕' => [L, H, N, N],
        '┖' => [H, L, N, N],
        '┗' => [H, H, N, N],
        '┘' => [L, N, N, L],
        '┙' => [L, N, N, H],
        '┚' => [H, N, N, L],
        '┛' => [H, N, N, H],
        '├' => [L, L, L, N],
        '┝' => [L, H, L, N],
        '┞' => [H, L, L, N],
        '┟' => [L, L, H, N],
        '┠' => [H, L, H, N],
        '┡' => [H, H, L, N],
        '┢' => [L, H, H, N],
        '┣' => [H, H, H, N],
        '┤' => [L, N, L, L],
        '┥' => [L, N, L, H],
        '┦' => [H, N, L, L],
        '┧' => [L, N, H, L],
        '┨' => [H, N, H, L],
        '┩' => [H, N, L, H],
        '┪' => [L, N, H, H],
        '┫' => [H, N, H, H],
        '┬' => [N, L, L, L],
        '┭' => [N, L, L, H],
        '┮' => [N, H, L, L],
        '┯' => [N, H, L, H],
        '┰' => [N, L, H, L],
        '┱' => [N, L, H, H],
        '┲' => [N, H, H, L],
        '┳' => [N, H, H, H],
        '┴' => [L, L, N, L],
        '┵' => [L, L, N, H],
        '┶' => [L, H, N, L],
        '┷' => [L, H, N, H],
        '┸' => [H, L, N, L],
        '┹' => [H, L, N, H],
        '┺' => [H, H, N, L],
        '┻' => [H, H, N, H],
        '┼' => [L, L, L, L],
        '┽' => [L, L, L, H],
        '┾' => [L, H, L, L],
        '┿' => [L, H, L, H],
        '╀' => [H, L, L, L],
        '╁' => [L, L, H, L],
        '╂' => [H, L, H, L],
        '╃' => [H, L, L, H],
        '╄' => [H, H, L, L],
        '╅' => [L, L, H, H],
        '╆' => [L, H, H, L],
        '╇' => [H, H, L, H],
        '╈' => [L, H, H, H],
        '╉' => [H, L, H, H],
        '╊' => [H, H, H, L],
        '╋' => [H, H, H, H],
        '═' => [N, D, N, D],
        '║' => [D, N, D, N],
        '╒' => [N, D, L, N],
        '╓' => [N, L, D, N],
        '╔' => [N, D, D, N],
        '╕' => [N, N, L, D],
        '╖' => [N, N, D, L],
        '╗' => [N, N, D, D],
        '╘' => [L, D, N, N],
        '╙' => [D, L, N, N],
        '╚' => [D, D, N, N],
        '╛' => [L, N, N, D],
        '╜' => [D, N, N, L],
        '╝' => [D, N, N, D],
        '╞' => [L, D, L, N],
        '╟' => [D, L, D, N],
        '╠' => [D, D, D, N],
        '╡' => [L, N, L, D],
        '╢' => [D, N, D, L],
        '╣' => [D, N, D, D],
        '╤' => [N, D, L, D],
        '╥' => [N, L, D, L],
        '╦' => [N, D, D, D],
        '╧' => [L, D, N, D],
        '╨' => [D, L, N, L],
        '╩' => [D, D, N, D],
        '╪' => [L, D, L, D],
        '╫' => [D, L, D, L],
        '╬' => [D, D, D, D],
        '╴' => [N, N, N, L],
        '╵' => [L, N, N, N],
        '╶' => [N, L, N, N],
        '╷' => [N, N, L, N],
        '╸' => [N, N, N, H],
        '╹' => [H, N, N, N],
        '╺' => [N, H, N, N],
        '╻' => [N, N, H, N],
        '╼' => [N, H, N, L],
        '╽' => [L, N, H, N],
        '╾' => [N, L, N, H],
        '╿' => [H, N, L, N],
        _ => return None,
    })
}

fn thickness(w: W) -> f32 {
    match w {
        N => 0.,
        L | D => LIGHT,
        H => HEAVY,
    }
}

/// First pixel of a line of thickness `t` centred on `c`.
fn lo(c: f32, t: f32) -> f32 {
    c - (t / 2.).floor()
}

/// The shapes of `c` in a `w` × `h` cell, or None for a font glyph.
pub fn glyph(c: char, w: f32, h: f32) -> Option<Vec<Prim>> {
    if w <= 0. || h <= 0. {
        return None;
    }
    if let Some(a) = arms(c) {
        return Some(box_lines(a, w, h));
    }
    let code = c as u32;
    match code {
        0x2504..=0x250B | 0x254C..=0x254F => Some(dashes(c, w, h)),
        0x256D..=0x2570 => Some(arc(c, w, h)),
        0x2571..=0x2573 => Some(diagonals(c, w, h)),
        0x2580..=0x259F => Some(block(c, w, h)),
        0xE0B0..=0xE0BF => Some(powerline(c, w, h)),
        _ => None,
    }
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Prim {
    Prim::Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.),
        h: (y1 - y0).max(0.),
        alpha: 1.,
    }
}

/// Lines of a box-drawing character from its arms.
fn box_lines(a: [W; 4], w: f32, h: f32) -> Vec<Prim> {
    let [up, right, down, left] = a;
    let cx = (w / 2.).floor();
    let cy = (h / 2.).floor();
    let g = (0.15 * w).round().max(1.);
    let mut out = Vec::new();
    // Thickest single (non-double) arm across each axis, for joints.
    let vt =
        thickness(if up == D { N } else { up }).max(thickness(if down == D { N } else { down }));
    let ht = thickness(if left == D { N } else { left }).max(thickness(if right == D {
        N
    } else {
        right
    }));
    let v_doubles = usize::from(up == D) + usize::from(down == D);
    let h_doubles = usize::from(left == D) + usize::from(right == D);

    // Vertical arms (up = toward -1, down = toward +1).
    for (arm, toward) in [(up, -1f32), (down, 1f32)] {
        match arm {
            N => {}
            L | H => {
                let t = thickness(arm);
                let x0 = lo(cx, t);
                // Where the arm meets the centre.
                let joint = if h_doubles == 2 {
                    cy + toward * g
                } else if h_doubles == 1 {
                    cy - toward * g
                } else if ht > 0. {
                    if toward < 0. {
                        lo(cy, ht) + ht
                    } else {
                        lo(cy, ht)
                    }
                } else {
                    cy
                };
                if toward < 0. {
                    let end = if h_doubles > 0 { joint + 1. } else { joint };
                    out.push(rect(x0, 0., x0 + t, end));
                } else {
                    out.push(rect(x0, joint, x0 + t, h));
                }
            }
            D => {
                for (side, sx) in [(left, cx - g), (right, cx + g)] {
                    let opposite = if side == left { right } else { left };
                    let joint = if side == D {
                        cy + toward * g
                    } else if side == N && opposite == D {
                        cy - toward * g
                    } else {
                        cy
                    };
                    if toward < 0. {
                        out.push(rect(sx, 0., sx + 1., joint + 1.));
                    } else {
                        out.push(rect(sx, joint, sx + 1., h));
                    }
                }
            }
        }
    }
    // Horizontal arms (left = toward -1, right = toward +1).
    for (arm, toward) in [(left, -1f32), (right, 1f32)] {
        match arm {
            N => {}
            L | H => {
                let t = thickness(arm);
                let y0 = lo(cy, t);
                let joint = if v_doubles == 2 {
                    cx + toward * g
                } else if v_doubles == 1 {
                    cx - toward * g
                } else if vt > 0. {
                    if toward < 0. {
                        lo(cx, vt) + vt
                    } else {
                        lo(cx, vt)
                    }
                } else {
                    cx
                };
                if toward < 0. {
                    let end = if v_doubles > 0 { joint + 1. } else { joint };
                    out.push(rect(0., y0, end, y0 + t));
                } else {
                    out.push(rect(joint, y0, w, y0 + t));
                }
            }
            D => {
                for (side, sy) in [(up, cy - g), (down, cy + g)] {
                    let opposite = if side == up { down } else { up };
                    let joint = if side == D {
                        cx + toward * g
                    } else if side == N && opposite == D {
                        cx - toward * g
                    } else {
                        cx
                    };
                    if toward < 0. {
                        out.push(rect(0., sy, joint + 1., sy + 1.));
                    } else {
                        out.push(rect(joint, sy, w, sy + 1.));
                    }
                }
            }
        }
    }
    out
}

/// Dashed lines: (count, heavy, vertical).
fn dashes(c: char, w: f32, h: f32) -> Vec<Prim> {
    let (n, t, vertical) = match c {
        '┄' => (3, LIGHT, false),
        '┅' => (3, HEAVY, false),
        '┆' => (3, LIGHT, true),
        '┇' => (3, HEAVY, true),
        '┈' => (4, LIGHT, false),
        '┉' => (4, HEAVY, false),
        '┊' => (4, LIGHT, true),
        '┋' => (4, HEAVY, true),
        '╌' => (2, LIGHT, false),
        '╍' => (2, HEAVY, false),
        '╎' => (2, LIGHT, true),
        _ => (2, HEAVY, true),
    };
    // xterm's shapes: n dashes, each `fill` long, `gap` between, centred.
    let (fill, gap) = match n {
        2 => (0.3, 0.2),
        3 => (0.2, 0.1333),
        _ => (0.15, 0.1),
    };
    let len = if vertical { h } else { w };
    let c0 = if vertical {
        lo((w / 2.).floor(), t)
    } else {
        lo((h / 2.).floor(), t)
    };
    (0..n)
        .map(|i| {
            let a = ((gap / 2. + i as f32 * (fill + gap)) * len).round();
            let b = (a + fill * len).round().max(a + 1.);
            if vertical {
                rect(c0, a, c0 + t, b)
            } else {
                rect(a, c0, b, c0 + t)
            }
        })
        .collect()
}

/// Quadratic Bézier from `p0` to `p2` around `p1`, sampled.
fn quad(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), steps: usize, out: &mut Vec<(f32, f32)>) {
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1. - t;
        out.push((
            u * u * p0.0 + 2. * u * t * p1.0 + t * t * p2.0,
            u * u * p0.1 + 2. * u * t * p1.1 + t * t * p2.1,
        ));
    }
}

/// Cubic Bézier from `p0` to `p3`, sampled.
fn cubic(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    steps: usize,
    out: &mut Vec<(f32, f32)>,
) {
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1. - t;
        let (a, b, c, d) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
        out.push((
            a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
            a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
        ));
    }
}

/// ╭ ╮ ╯ ╰: a vertical line into a curve toward the side, radius half the
/// cell width (xterm's path).
fn arc(c: char, w: f32, h: f32) -> Vec<Prim> {
    let x = (w / 2.).floor() + 0.5;
    let y = (h / 2.).floor() + 0.5;
    let r = w / 2.;
    let (vy_edge, bend_y, hx_edge) = match c {
        '╭' => (h, y + r, w),
        '╮' => (h, y + r, 0.),
        '╯' => (0., y - r, 0.),
        _ => (0., y - r, w),
    };
    let mut points = vec![(x, vy_edge), (x, bend_y)];
    quad((x, bend_y), (x, y), (hx_edge, y), 8, &mut points);
    vec![Prim::Stroke {
        points,
        width: LIGHT,
    }]
}

fn diagonals(c: char, w: f32, h: f32) -> Vec<Prim> {
    let fwd = Prim::Stroke {
        points: vec![(w, 0.), (0., h)],
        width: LIGHT,
    };
    let back = Prim::Stroke {
        points: vec![(0., 0.), (w, h)],
        width: LIGHT,
    };
    match c {
        '╱' => vec![fwd],
        '╲' => vec![back],
        _ => vec![fwd, back],
    }
}

/// Block elements: rectangles on an 8 × 8 grid, or a shade.
fn block(c: char, w: f32, h: f32) -> Vec<Prim> {
    let shade = match c {
        '░' => Some(0.25),
        '▒' => Some(0.5),
        '▓' => Some(0.75),
        _ => None,
    };
    if let Some(alpha) = shade {
        return vec![Prim::Rect {
            x: 0.,
            y: 0.,
            w,
            h,
            alpha,
        }];
    }
    // (x, y, w, h) in eighths.
    let parts: &[(u8, u8, u8, u8)] = match c {
        '▀' => &[(0, 0, 8, 4)],
        '▁' => &[(0, 7, 8, 1)],
        '▂' => &[(0, 6, 8, 2)],
        '▃' => &[(0, 5, 8, 3)],
        '▄' => &[(0, 4, 8, 4)],
        '▅' => &[(0, 3, 8, 5)],
        '▆' => &[(0, 2, 8, 6)],
        '▇' => &[(0, 1, 8, 7)],
        '█' => &[(0, 0, 8, 8)],
        '▉' => &[(0, 0, 7, 8)],
        '▊' => &[(0, 0, 6, 8)],
        '▋' => &[(0, 0, 5, 8)],
        '▌' => &[(0, 0, 4, 8)],
        '▍' => &[(0, 0, 3, 8)],
        '▎' => &[(0, 0, 2, 8)],
        '▏' => &[(0, 0, 1, 8)],
        '▐' => &[(4, 0, 4, 8)],
        '▔' => &[(0, 0, 8, 1)],
        '▕' => &[(7, 0, 1, 8)],
        '▖' => &[(0, 4, 4, 4)],
        '▗' => &[(4, 4, 4, 4)],
        '▘' => &[(0, 0, 4, 4)],
        '▙' => &[(0, 0, 4, 8), (0, 4, 8, 4)],
        '▚' => &[(0, 0, 4, 4), (4, 4, 4, 4)],
        '▛' => &[(0, 0, 4, 8), (4, 0, 4, 4)],
        '▜' => &[(0, 0, 8, 4), (4, 0, 4, 8)],
        '▝' => &[(4, 0, 4, 4)],
        '▞' => &[(4, 0, 4, 4), (0, 4, 4, 4)],
        _ => &[(4, 0, 4, 8), (0, 4, 8, 4)], // ▟
    };
    let sx = |v: u8| (w * f32::from(v) / 8.).round();
    let sy = |v: u8| (h * f32::from(v) / 8.).round();
    parts
        .iter()
        .map(|&(x, y, pw, ph)| rect(sx(x), sy(y), sx(x + pw), sy(y + ph)))
        .collect()
}

/// Powerline separators (E0B0–E0BF).
fn powerline(c: char, w: f32, h: f32) -> Vec<Prim> {
    let my = h / 2.;
    let stroke = |points: Vec<(f32, f32)>| {
        vec![Prim::Stroke {
            points,
            width: LIGHT,
        }]
    };
    match c {
        '\u{E0B0}' => vec![Prim::Fill(vec![(0., 0.), (w, my), (0., h)])],
        '\u{E0B1}' => stroke(vec![(0., 0.), (w - 0.5, my), (0., h)]),
        '\u{E0B2}' => vec![Prim::Fill(vec![(w, 0.), (0., my), (w, h)])],
        '\u{E0B3}' => stroke(vec![(w, 0.), (0.5, my), (w, h)]),
        '\u{E0B4}' => {
            let mut p = vec![(0., 0.)];
            cubic(
                (0., 0.),
                (0.552 * w, 0.),
                (w, 0.224 * h),
                (w, my),
                8,
                &mut p,
            );
            cubic((w, my), (w, 0.776 * h), (0.552 * w, h), (0., h), 8, &mut p);
            vec![Prim::Fill(p)]
        }
        '\u{E0B5}' => {
            let mut p = vec![(0.2 * w, 0.)];
            cubic(
                (0.2 * w, 0.),
                (0.422 * w, 0.),
                (0.8 * w, 0.174 * h),
                (0.78 * w, my),
                8,
                &mut p,
            );
            cubic(
                (0.78 * w, my),
                (0.8 * w, 0.826 * h),
                (0.422 * w, h),
                (0.2 * w, h),
                8,
                &mut p,
            );
            stroke(p)
        }
        '\u{E0B6}' => {
            let mut p = vec![(w, 0.)];
            cubic(
                (w, 0.),
                (0.448 * w, 0.),
                (0., 0.224 * h),
                (0., my),
                8,
                &mut p,
            );
            cubic((0., my), (0., 0.776 * h), (0.448 * w, h), (w, h), 8, &mut p);
            vec![Prim::Fill(p)]
        }
        '\u{E0B7}' => {
            let mut p = vec![(0.8 * w, 0.)];
            cubic(
                (0.8 * w, 0.),
                (0.578 * w, 0.),
                (0.2 * w, 0.174 * h),
                (0.22 * w, my),
                8,
                &mut p,
            );
            cubic(
                (0.22 * w, my),
                (0.2 * w, 0.826 * h),
                (0.578 * w, h),
                (0.8 * w, h),
                8,
                &mut p,
            );
            stroke(p)
        }
        '\u{E0B8}' => vec![Prim::Fill(vec![(0., 0.), (w, h), (0., h)])],
        '\u{E0BA}' => vec![Prim::Fill(vec![(w, 0.), (0., h), (w, h)])],
        '\u{E0BC}' => vec![Prim::Fill(vec![(0., 0.), (w, 0.), (0., h)])],
        '\u{E0BE}' => vec![Prim::Fill(vec![(0., 0.), (w, 0.), (w, h)])],
        '\u{E0B9}' | '\u{E0BF}' => stroke(vec![(0., 0.), (w, h)]),
        _ => stroke(vec![(w, 0.), (0., h)]), // E0BB, E0BD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 8.;
    const H: f32 = 17.;

    fn rects(c: char) -> Vec<(f32, f32, f32, f32)> {
        glyph(c, W, H)
            .unwrap()
            .into_iter()
            .filter_map(|p| match p {
                Prim::Rect { x, y, w, h, .. } => Some((x, y, x + w, y + h)),
                _ => None,
            })
            .collect()
    }

    /// Pixels covered by the glyph's rectangles.
    fn covered(c: char) -> std::collections::BTreeSet<(i32, i32)> {
        let mut px = std::collections::BTreeSet::new();
        for (x0, y0, x1, y1) in rects(c) {
            for y in y0 as i32..y1 as i32 {
                for x in x0 as i32..x1 as i32 {
                    px.insert((x, y));
                }
            }
        }
        px
    }

    #[test]
    fn which_characters_are_custom() {
        assert!(is_custom('─') && is_custom('█') && is_custom('\u{E0B0}'));
        assert!(!is_custom('a') && !is_custom('\u{E0A0}'));
        for c in (0x2500..=0x259F).chain(0xE0B0..=0xE0BF) {
            let c = char::from_u32(c).unwrap();
            assert!(glyph(c, W, H).is_some_and(|p| !p.is_empty()), "{c:?}");
        }
        assert!(glyph('a', W, H).is_none());
    }

    #[test]
    fn lines_span_the_cell_so_neighbours_join() {
        // ─ covers every column on the centre row, │ every row on the
        // centre column: cells next to each other join without gaps.
        let h = covered('─');
        assert!((0..8).all(|x| h.contains(&(x, 8))), "{h:?}");
        assert_eq!(h.len(), 8, "1 px light line");
        let v = covered('│');
        assert!((0..17).all(|y| v.contains(&(4, y))));
        assert_eq!(v.len(), 17);
        // Heavy is 3 px.
        assert_eq!(covered('━').len(), 8 * 3);
    }

    #[test]
    fn corners_and_tees_meet_at_the_centre() {
        // ┌: right and down arms only, joined at (4, 8).
        let p = covered('┌');
        assert!(p.contains(&(4, 8)) && p.contains(&(7, 8)) && p.contains(&(4, 16)));
        assert!(!p.contains(&(3, 8)) && !p.contains(&(4, 7)));
        // ┼ is ─ plus │.
        let cross = covered('┼');
        assert!(covered('─').is_subset(&cross) && covered('│').is_subset(&cross));
        // A half line stops at the centre.
        let half = covered('╶');
        assert!(half.contains(&(4, 8)) && !half.contains(&(3, 8)));
    }

    #[test]
    fn double_lines_have_a_gap_and_proper_corners() {
        // ═: two full rows, one pixel apart at least.
        let d = covered('═');
        let rows: std::collections::BTreeSet<i32> = d.iter().map(|p| p.1).collect();
        assert_eq!(rows.len(), 2);
        let (a, b) = (*rows.first().unwrap(), *rows.last().unwrap());
        assert!(b - a >= 2, "{rows:?}");
        assert!((0..8).all(|x| d.contains(&(x, a)) && d.contains(&(x, b))));
        // ╔: the outer lines (top, left) are longer than the inner ones,
        // and nothing reaches the top or left edge.
        let c = covered('╔');
        assert!(c.iter().all(|&(x, y)| x >= 2 && y >= 6), "{c:?}");
        assert!(c.contains(&(7, a)) && c.contains(&(7, b)));
    }

    #[test]
    fn blocks_fill_eighths_and_quadrants() {
        assert_eq!(rects('█'), vec![(0., 0., W, H)]);
        assert_eq!(rects('▀'), vec![(0., 0., W, 9.)]);
        assert_eq!(rects('▄'), vec![(0., 9., W, H)]);
        assert_eq!(rects('▌'), vec![(0., 0., 4., H)]);
        assert_eq!(rects('▗'), vec![(4., 9., W, H)]);
        // Lower blocks end on the bottom edge, so stacked rows meet.
        for c in ['▁', '▂', '▃', '▅', '▆', '▇'] {
            assert_eq!(rects(c)[0].3, H, "{c}");
        }
        match &glyph('▒', W, H).unwrap()[0] {
            Prim::Rect { alpha, w, h, .. } => {
                assert_eq!((*alpha, *w, *h), (0.5, W, H));
            }
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn powerline_separators_fill_the_cell_height() {
        match &glyph('\u{E0B0}', W, H).unwrap()[0] {
            Prim::Fill(p) => assert_eq!(p, &vec![(0., 0.), (W, H / 2.), (0., H)]),
            p => panic!("{p:?}"),
        }
        match &glyph('\u{E0B4}', W, H).unwrap()[0] {
            Prim::Fill(p) => {
                assert_eq!(p.first(), Some(&(0., 0.)));
                let last = p.last().unwrap();
                assert!((last.0).abs() < 1e-3 && (last.1 - H).abs() < 1e-3);
                assert!(p.iter().any(|&(x, _)| (x - W).abs() < 1e-3));
            }
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn rounded_corners_end_on_the_edges() {
        match &glyph('╭', W, H).unwrap()[0] {
            Prim::Stroke { points, .. } => {
                assert_eq!(points[0], (4.5, H));
                let end = points.last().unwrap();
                assert!((end.0 - W).abs() < 1e-3 && (end.1 - 8.5).abs() < 1e-3);
            }
            p => panic!("{p:?}"),
        }
    }
}
