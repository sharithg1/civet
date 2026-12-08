//! The terminal's GPUI element: paints a [`Screen`]'s viewport as a cell
//! grid (xterm.js's renderer, with terminal-options.ts's look: Geist Mono
//! 13 px, the Ghostty palette, a blinking block cursor, an outline when
//! unfocused), with what xterm draws over it: find highlights, the hovered
//! link's underline, the IME composition at the cursor, and the 7 px
//! scrollbar with its overview ruler.
//!
//! Per row: one background rect per run of equal colours, then the text in
//! runs of equal style shaped with a forced advance of one cell, so every
//! glyph (fallback fonts included) lands on its column. A wide character,
//! or one with combining marks, is shaped on its own at its column. Box
//! drawing, blocks and Powerline separators are drawn as shapes (`glyphs`).
//! The cell size comes from the font: the advance of `m`, and ascent +
//! descent rounded up (xterm's `lineHeight: 1`).

use std::cell::Cell as StdCell;
use std::rc::Rc;

use civet_term::{Cell, CellFlags, Color, CursorShape};
use gpui::{
    App, Bounds, ElementId, ElementInputHandler, Entity, FocusHandle, Font, FontStyle, FontWeight,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, PathBuilder,
    Pixels, Point, ShapedLine, SharedString, Size, StrikethroughStyle, Style, TextAlign, TextRun,
    UnderlineStyle, Window, fill, outline, point, px, relative, size,
};

use super::glyphs::{self, Prim};
use super::options::{SCROLLBAR_WIDTH, SLIDER_RADIUS};
use super::screen::{Point as CellPoint, Screen};
use super::search::Match;
use super::view::TerminalView;
use crate::theme::{ActivePalette as _, MONO_FONT, TerminalColors};

pub use super::options::FONT_SIZE;
/// xterm's `fontWeight: 350` / `fontWeightBold: '500'`, as the nearest
/// bundled Geist Mono faces (Regular / Medium; kit ships static TTFs).
pub const WEIGHT: FontWeight = FontWeight::NORMAL;
pub const WEIGHT_BOLD: FontWeight = FontWeight::MEDIUM;
/// VS Code's scrollable element: the slider is never shorter than this.
const MIN_SLIDER: Pixels = px(20.);

/// Inset of the grid in the pane (main.css `--term-pad`: top right bottom
/// left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Padding {
    pub top: Pixels,
    pub right: Pixels,
    pub bottom: Pixels,
    pub left: Pixels,
}

impl Padding {
    const fn new(top: f32, bottom: f32, left: f32) -> Self {
        Padding {
            top: px(top),
            right: px(0.),
            bottom: px(bottom),
            left: px(left),
        }
    }
    /// A pane alone in its tab: `10px 0 8px 14px`.
    pub const SINGLE: Padding = Padding::new(10., 8., 14.);
    /// One of several panes (`.pane-multi`): `6px 0 4px 6px`.
    pub const MULTI: Padding = Padding::new(6., 4., 6.);
    /// The history view of a lone pane (`.history-host`): `6px 0 4px 6px`.
    pub const HISTORY: Padding = Padding::new(6., 4., 6.);
    /// The history view in a split (`.pane-multi .history-host`).
    pub const MULTI_HISTORY: Padding = Padding::new(4., 4., 6.);
}

/// Where the grid was last painted, for mouse hit testing (shared with the
/// view without an entity update).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Geometry {
    /// Top-left of cell (0, 0) of the viewport, in window coordinates.
    pub origin: Point<Pixels>,
    pub cell: Size<Pixels>,
    /// Columns × rows that fit (what the pane asks the daemon for).
    pub fit_cols: u16,
    pub fit_rows: u16,
    /// The scrollbar's gutter (right edge, the grid's height).
    pub track: Bounds<Pixels>,
    /// The slider in it, when there is anything to scroll.
    pub slider: Option<Bounds<Pixels>>,
}

impl Geometry {
    /// The viewport cell under `pos` (clamped to the grid), as row, col.
    pub fn cell_at(&self, pos: Point<Pixels>, cols: u16, rows: u16) -> (u16, u16) {
        if self.cell.width <= px(0.) || self.cell.height <= px(0.) {
            return (0, 0);
        }
        let x = ((pos.x - self.origin.x) / self.cell.width).floor();
        let y = ((pos.y - self.origin.y) / self.cell.height).floor();
        let clamp = |v: f32, n: u16| v.max(0.).min(f32::from(n.saturating_sub(1))) as u16;
        (clamp(y, rows), clamp(x, cols))
    }

    /// Whether `pos` is over the scrollbar's gutter.
    pub fn in_scrollbar(&self, pos: Point<Pixels>) -> bool {
        self.slider.is_some() && self.track.contains(&pos)
    }
}

/// Shared handle the view reads its geometry through.
pub type GeometryCell = Rc<StdCell<Geometry>>;

/// The slider's state (xterm's `.xterm-slider` hover / active colours).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SliderLook {
    /// Faded out: the pointer is elsewhere and nothing scrolled lately.
    #[default]
    Hidden,
    Visible,
    Hover,
    Dragging,
}

/// Slider position and size in a track of `track_h` for a viewport of
/// `rows` rows over `total` lines, scrolled `from_top` rows below the
/// oldest line: (top offset, height). None when nothing scrolls.
pub fn slider_metrics(
    track_h: Pixels,
    rows: usize,
    total: usize,
    from_top: usize,
) -> Option<(Pixels, Pixels)> {
    if total <= rows || rows == 0 || track_h <= px(0.) {
        return None;
    }
    let h = (track_h * (rows as f32 / total as f32)).max(MIN_SLIDER.min(track_h));
    let max_from_top = (total - rows) as f32;
    let top = (track_h - h) * (from_top as f32 / max_from_top).clamp(0., 1.);
    Some((top, h))
}

/// The cell metrics of the terminal font.
pub fn cell_size(window: &Window) -> (Size<Pixels>, Pixels) {
    let ts = window.text_system();
    let font_id = ts.resolve_font(&font(false, false));
    let width = ts
        .advance(font_id, FONT_SIZE, 'm')
        .map(|s| s.width)
        .unwrap_or(px(7.8));
    let ascent = ts.ascent(font_id, FONT_SIZE);
    let descent = ts.descent(font_id, FONT_SIZE).abs();
    let height = (ascent + descent).ceil();
    (size(width, height), ascent)
}

fn font(bold: bool, italic: bool) -> Font {
    Font {
        family: SharedString::new_static(MONO_FONT),
        features: Default::default(),
        fallbacks: None,
        weight: if bold { WEIGHT_BOLD } else { WEIGHT },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// The element (built by [`TerminalView::render`]).
pub struct TerminalElement {
    view: Entity<TerminalView>,
    focus: FocusHandle,
    geometry: GeometryCell,
    padding: Padding,
}

impl TerminalElement {
    pub fn new(
        view: Entity<TerminalView>,
        focus: FocusHandle,
        geometry: GeometryCell,
        padding: Padding,
    ) -> Self {
        Self {
            view,
            focus,
            geometry,
            padding,
        }
    }
}

impl std::fmt::Debug for TerminalElement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalElement").finish_non_exhaustive()
    }
}

/// One shaped text run, painted at `origin`.
#[derive(Debug)]
pub struct TextPaint {
    origin: Point<Pixels>,
    line: ShapedLine,
}

/// A procedural glyph: its shapes, at a cell's top-left, in a colour.
#[derive(Debug)]
struct GlyphPaint {
    origin: Point<Pixels>,
    prims: Vec<Prim>,
    color: Hsla,
}

/// How the cursor is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CursorPaint {
    Fill(Bounds<Pixels>),
    Outline(Bounds<Pixels>),
}

/// What prepaint computed for paint.
#[derive(Debug)]
pub struct Prepainted {
    hitbox: Hitbox,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    /// The active find match's border, per row it spans.
    outlines: Vec<(Bounds<Pixels>, Hsla)>,
    texts: Vec<TextPaint>,
    glyphs: Vec<GlyphPaint>,
    cursor: Option<(CursorPaint, Hsla)>,
    /// The block cursor's own character, repainted over it.
    cursor_text: Option<TextPaint>,
    cursor_glyph: Option<GlyphPaint>,
    /// IME composition: background, text.
    preedit: Option<(Bounds<Pixels>, TextPaint)>,
    /// Scrollbar: slider and its colour, ruler marks, the ruler's border.
    slider: Option<(Bounds<Pixels>, Hsla)>,
    ruler: Vec<(Bounds<Pixels>, Hsla)>,
    ruler_border: Option<(Bounds<Pixels>, Hsla)>,
    /// The scrollbar's gutter while it has a slider (an arrow cursor).
    track: Option<Hitbox>,
    line_height: Pixels,
    /// Pointer over a link.
    pointer: bool,
}

/// Resolved colours of one cell.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CellStyle {
    fg: Hsla,
    bg: Option<Hsla>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

fn color(c: Color, colors: &TerminalColors, default: Hsla) -> Hsla {
    match c {
        Color::Default => default,
        Color::Indexed(i) => colors.indexed(i).into(),
        Color::Rgb(r, g, b) => {
            gpui::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).into()
        }
    }
}

/// Highlight of one cell, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    None,
    Selected,
    Match,
    ActiveMatch,
}

fn style_of(cell: &Cell, mark: Mark, link: bool, colors: &TerminalColors) -> CellStyle {
    let f = cell.flags;
    let mut fg = color(cell.fg, colors, colors.foreground);
    let mut bg = match cell.bg {
        Color::Default => None,
        c => Some(color(c, colors, colors.background)),
    };
    if f.contains(CellFlags::INVERSE) {
        let back = bg.unwrap_or(colors.background);
        bg = Some(fg);
        fg = back;
    }
    if f.contains(CellFlags::DIM) {
        fg = fg.opacity(0.5);
    }
    if f.contains(CellFlags::HIDDEN) {
        fg = Hsla::transparent_black();
    }
    match mark {
        Mark::None => {}
        Mark::Selected => {
            bg = Some(colors.selection_background);
            if let Some(selected) = colors.selection_foreground {
                fg = selected;
            }
        }
        // Find decorations paint their background over the cell's (the
        // text keeps its colour).
        Mark::Match => bg = Some(colors.find_match),
        Mark::ActiveMatch => bg = Some(colors.find_active),
    }
    CellStyle {
        fg,
        bg,
        bold: f.contains(CellFlags::BOLD),
        italic: f.contains(CellFlags::ITALIC),
        underline: link || f.intersects(CellFlags::ALL_UNDERLINES),
        strike: f.contains(CellFlags::STRIKETHROUGH),
    }
}

fn text_run(len: usize, s: &CellStyle) -> TextRun {
    TextRun {
        len,
        font: font(s.bold, s.italic),
        color: s.fg,
        background_color: None,
        underline: s.underline.then_some(UnderlineStyle {
            thickness: px(1.),
            color: Some(s.fg),
            wavy: false,
        }),
        strikethrough: s.strike.then_some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(s.fg),
        }),
    }
}

/// What a frame highlights.
struct Marks<'a> {
    selection: Option<(CellPoint, CellPoint)>,
    /// Matches on visible lines.
    matches: &'a [Match],
    active: Option<Match>,
    /// Hovered link: line, first and last column.
    link: Option<(u64, u16, u16)>,
}

impl Marks<'_> {
    /// Whether anything on `line` is highlighted (most rows: nothing).
    fn touches(&self, line: u64) -> bool {
        self.link.is_some_and(|(l, _, _)| l == line)
            || self
                .active
                .is_some_and(|m| m.start.line <= line && m.end.line >= line)
            || self
                .selection
                .is_some_and(|s| s.0.line <= line && s.1.line >= line)
            || self
                .matches
                .iter()
                .any(|m| m.start.line <= line && m.end.line >= line)
    }

    fn at(&self, p: CellPoint) -> (Mark, bool) {
        let link = self
            .link
            .is_some_and(|(l, a, b)| l == p.line && p.col >= a && p.col <= b);
        if self.active.is_some_and(|m| m.contains(p)) {
            return (Mark::ActiveMatch, link);
        }
        if self.matches.iter().any(|m| m.contains(p)) {
            return (Mark::Match, link);
        }
        if self.selection.is_some_and(|s| p >= s.0 && p <= s.1) {
            return (Mark::Selected, link);
        }
        (Mark::None, link)
    }
}

/// Builds one row's backgrounds, text runs and glyphs.
#[allow(clippy::too_many_arguments)]
fn layout_row(
    screen: &Screen,
    line: u64,
    y: Pixels,
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    marks: &Marks<'_>,
    colors: &TerminalColors,
    window: &Window,
    out: &mut Prepainted,
) {
    let cols = screen.size().cols;
    let row = screen.row(line);
    let cells = row.map(|r| r.cells()).unwrap_or(&[]);
    let ts = window.text_system();

    // Pending text run: start column, text, style.
    let mut run: Option<(u16, String, CellStyle)> = None;
    let flush = |run: &mut Option<(u16, String, CellStyle)>, out: &mut Prepainted| {
        if let Some((col, text, style)) = run.take()
            && (!text.trim_end().is_empty() || style.underline || style.strike)
        {
            let runs = [text_run(text.len(), &style)];
            let line = ts.shape_line(text.into(), FONT_SIZE, &runs, Some(cell.width));
            out.texts.push(TextPaint {
                origin: point(origin.x + cell.width * f32::from(col), y),
                line,
            });
        }
    };
    // Pending background: start column, end column (exclusive), colour.
    let mut bg_run: Option<(u16, u16, Hsla)> = None;
    let flush_bg = |bg: &mut Option<(u16, u16, Hsla)>, out: &mut Prepainted| {
        if let Some((from, to, color)) = bg.take() {
            let bounds = Bounds::new(
                point(origin.x + cell.width * f32::from(from), y),
                size(cell.width * f32::from(to - from), cell.height),
            );
            out.backgrounds.push((bounds, color));
        }
    };

    let marked = marks.touches(line);
    let mut col = 0u16;
    while col < cols {
        let c = cells.get(usize::from(col)).unwrap_or(&Cell::BLANK);
        let (mark, link) = if marked {
            marks.at(CellPoint { line, col })
        } else {
            (Mark::None, false)
        };
        let style = style_of(c, mark, link, colors);
        let wide = c.flags.contains(CellFlags::WIDE);
        let width = if wide { 2 } else { 1 };

        match (&mut bg_run, style.bg) {
            (Some((_, to, color)), Some(bg)) if *color == bg && *to == col => *to = col + width,
            (_, Some(bg)) => {
                flush_bg(&mut bg_run, out);
                bg_run = Some((col, col + width, bg));
            }
            (_, None) => flush_bg(&mut bg_run, out),
        }

        if c.flags.contains(CellFlags::WIDE_SPACER) {
            col += 1;
            continue;
        }
        let x = origin.x + cell.width * f32::from(col);
        if glyphs::is_custom(c.ch)
            && c.zerowidth.is_none()
            && let Some(prims) = glyphs::glyph(
                c.ch,
                f32::from(cell.width) * width as f32,
                f32::from(cell.height),
            )
        {
            flush(&mut run, out);
            out.glyphs.push(GlyphPaint {
                origin: point(x, y),
                prims,
                color: style.fg,
            });
            if style.underline || style.strike {
                // Keep the decoration: a blank run carrying it.
                let runs = [text_run(1, &style)];
                let line = ts.shape_line(" ".into(), FONT_SIZE, &runs, Some(cell.width));
                out.texts.push(TextPaint {
                    origin: point(x, y),
                    line,
                });
            }
            col += width;
            continue;
        }
        if wide || c.zerowidth.is_some() {
            // On its own, at its column: its advance may not be one cell.
            flush(&mut run, out);
            let mut text = String::from(c.ch);
            if let Some(z) = &c.zerowidth {
                text.push_str(z);
            }
            if c.ch != ' ' {
                let runs = [text_run(text.len(), &style)];
                let line = ts.shape_line(text.into(), FONT_SIZE, &runs, None);
                out.texts.push(TextPaint {
                    origin: point(x, y),
                    line,
                });
            }
            col += width;
            continue;
        }
        let same = run.as_ref().is_some_and(|(_, _, s)| {
            s.fg == style.fg
                && s.bold == style.bold
                && s.italic == style.italic
                && s.underline == style.underline
                && s.strike == style.strike
        });
        if !same {
            flush(&mut run, out);
            run = Some((col, String::new(), style));
        }
        if let Some((_, text, _)) = &mut run {
            text.push(c.ch);
        }
        col += 1;
    }
    flush(&mut run, out);
    flush_bg(&mut bg_run, out);
}

/// The active match's border on the visible rows it spans.
fn active_outline(
    m: Match,
    screen: &Screen,
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    color: Hsla,
    out: &mut Prepainted,
) {
    let cols = screen.size().cols;
    for line in m.start.line..=m.end.line {
        let Some(vr) = screen.viewport_row(line) else {
            continue;
        };
        let from = if line == m.start.line { m.start.col } else { 0 };
        let to = if line == m.end.line {
            m.end.col
        } else {
            cols.saturating_sub(1)
        };
        let wide_end = screen
            .cell(CellPoint { line, col: to })
            .flags
            .contains(CellFlags::WIDE);
        let to = to + u16::from(wide_end);
        let b = Bounds::new(
            point(
                origin.x + cell.width * f32::from(from),
                origin.y + cell.height * f32::from(vr),
            ),
            size(cell.width * f32::from(to + 1 - from), cell.height),
        );
        out.outlines.push((b, color));
    }
}

fn paint_glyph(g: &GlyphPaint, window: &mut Window) {
    for p in &g.prims {
        let at = |(x, y): (f32, f32)| point(g.origin.x + px(x), g.origin.y + px(y));
        match p {
            Prim::Rect { x, y, w, h, alpha } => {
                let b = Bounds::new(at((*x, *y)), size(px(*w), px(*h)));
                window.paint_quad(fill(b, g.color.opacity(*alpha)));
            }
            Prim::Fill(points) => {
                let pts: Vec<_> = points.iter().map(|p| at(*p)).collect();
                let mut b = PathBuilder::fill();
                b.add_polygon(&pts, true);
                if let Ok(path) = b.build() {
                    window.paint_path(path, g.color);
                }
            }
            Prim::Stroke { points, width } => {
                let mut b = PathBuilder::stroke(px(*width));
                let mut it = points.iter();
                if let Some(first) = it.next() {
                    b.move_to(at(*first));
                    for p in it {
                        b.line_to(at(*p));
                    }
                }
                if let Ok(path) = b.build() {
                    window.paint_path(path, g.color);
                }
            }
        }
    }
}

impl gpui::Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let started = std::time::Instant::now();
        let (cell, _ascent) = cell_size(window);
        let pad = self.padding;
        let origin = point(bounds.origin.x + pad.left, bounds.origin.y + pad.top);
        let inner_w = bounds.size.width - pad.left - pad.right - SCROLLBAR_WIDTH;
        let inner_h = bounds.size.height - pad.top - pad.bottom;
        let fit_cols = ((inner_w / cell.width).floor() as i32).clamp(2, 1000) as u16;
        let fit_rows = ((inner_h / cell.height).floor() as i32).clamp(1, 1000) as u16;
        let track = Bounds::new(
            point(
                bounds.origin.x + bounds.size.width - pad.right - SCROLLBAR_WIDTH,
                bounds.origin.y + pad.top,
            ),
            size(SCROLLBAR_WIDTH, inner_h.max(px(0.))),
        );
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut out = Prepainted {
            hitbox,
            backgrounds: Vec::new(),
            outlines: Vec::new(),
            texts: Vec::new(),
            glyphs: Vec::new(),
            cursor: None,
            cursor_text: None,
            cursor_glyph: None,
            preedit: None,
            slider: None,
            ruler: Vec::new(),
            ruler_border: None,
            track: None,
            line_height: cell.height,
            pointer: false,
        };

        let colors = cx.palette().term.clone();
        let focused = self.focus.is_focused(window);
        let view = self.view.read(cx);
        let screen = &view.screen;
        let rows = screen.size().rows;
        let top = screen.viewport_top();
        let bottom = top + u64::from(rows);
        let visible: Vec<Match> = view
            .find
            .matches
            .iter()
            .filter(|m| m.end.line >= top && m.start.line < bottom)
            .copied()
            .collect();
        let link = view.hover_link.as_ref().map(|l| (l.line, l.start, l.end));
        out.pointer = link.is_some();
        let marks = Marks {
            selection: screen.selection_span(),
            matches: &visible,
            active: view.find.active,
            link,
        };
        for r in 0..rows {
            let y = origin.y + cell.height * f32::from(r);
            layout_row(
                screen,
                top + u64::from(r),
                y,
                origin,
                cell,
                &marks,
                &colors,
                window,
                &mut out,
            );
        }
        if let Some(a) = view.find.active {
            active_outline(a, screen, origin, cell, colors.find_active_border, &mut out);
        }

        // The cursor, if its row is in view and the program shows it.
        let cursor = screen.cursor();
        let cursor_line = screen.screen_top() + u64::from(cursor.row);
        let cursor_at = screen.viewport_row(cursor_line).map(|vr| {
            point(
                origin.x + cell.width * f32::from(cursor.col),
                origin.y + cell.height * f32::from(vr),
            )
        });
        if cursor.visible
            && !screen.closed
            && let Some(at) = cursor_at
        {
            let c = screen.cell(CellPoint {
                line: cursor_line,
                col: cursor.col,
            });
            let width = if c.flags.contains(CellFlags::WIDE) {
                2.
            } else {
                1.
            };
            let full = Bounds::new(at, size(cell.width * width, cell.height));
            // The history view: a bar, and none while unfocused
            // (`cursorStyle: 'bar'`, `cursorInactiveStyle: 'none'`).
            let shape = if view.read_only {
                CursorShape::Bar
            } else {
                cursor.shape
            };
            let paint = if !focused {
                (!view.read_only).then_some(CursorPaint::Outline(full))
            } else if !view.cursor_on {
                None
            } else {
                Some(match shape {
                    CursorShape::Bar | CursorShape::BlinkingBar => {
                        CursorPaint::Fill(Bounds::new(at, size(px(1.), cell.height)))
                    }
                    CursorShape::Underline | CursorShape::BlinkingUnderline => {
                        CursorPaint::Fill(Bounds::new(
                            point(at.x, at.y + cell.height - px(1.)),
                            size(cell.width * width, px(1.)),
                        ))
                    }
                    CursorShape::Block | CursorShape::BlinkingBlock => CursorPaint::Fill(full),
                })
            };
            out.cursor = paint.map(|p| (p, colors.cursor));
            // A filled block repaints its character in the accent colour.
            let block = matches!(shape, CursorShape::Block | CursorShape::BlinkingBlock);
            if block
                && matches!(paint, Some(CursorPaint::Fill(_)))
                && c.ch != ' '
                && !c.flags.contains(CellFlags::WIDE_SPACER)
            {
                let mut style = style_of(c, Mark::None, false, &colors);
                style.fg = colors.cursor_accent;
                if glyphs::is_custom(c.ch)
                    && let Some(prims) =
                        glyphs::glyph(c.ch, f32::from(cell.width) * width, f32::from(cell.height))
                {
                    out.cursor_glyph = Some(GlyphPaint {
                        origin: at,
                        prims,
                        color: style.fg,
                    });
                } else {
                    let mut text = String::from(c.ch);
                    if let Some(z) = &c.zerowidth {
                        text.push_str(z);
                    }
                    let runs = [text_run(text.len(), &style)];
                    let line = window.text_system().shape_line(
                        text.into(),
                        FONT_SIZE,
                        &runs,
                        (!c.flags.contains(CellFlags::WIDE)).then_some(cell.width),
                    );
                    out.cursor_text = Some(TextPaint { origin: at, line });
                }
            }
        }

        // The IME composition, at the cursor (xterm's `.composition-view`:
        // white on black, the terminal font).
        if let (Some(marked), Some(at)) = (view.marked.as_deref(), cursor_at) {
            let white = gpui::white();
            let style = CellStyle {
                fg: white,
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                strike: false,
            };
            let runs = [text_run(marked.len(), &style)];
            let line =
                window
                    .text_system()
                    .shape_line(marked.to_owned().into(), FONT_SIZE, &runs, None);
            let bg = Bounds::new(at, size(line.width.max(cell.width), cell.height));
            out.preedit = Some((bg, TextPaint { origin: at, line }));
        }

        // The scrollbar: a slider over the lines kept locally, and the
        // overview ruler's border and find marks over it.
        let total = screen.history_len() + usize::from(rows);
        let from_top = screen.max_scroll().saturating_sub(screen.scroll());
        let slider =
            slider_metrics(track.size.height, usize::from(rows), total, from_top).map(|(t, h)| {
                Bounds::new(
                    point(track.origin.x, track.origin.y + t),
                    size(track.size.width, h),
                )
            });
        let slider_color = match view.slider_look {
            SliderLook::Hidden => None,
            SliderLook::Visible => Some(colors.slider),
            SliderLook::Hover => Some(colors.slider_hover),
            SliderLook::Dragging => Some(colors.slider_active),
        };
        if let (Some(b), Some(c)) = (slider, slider_color) {
            out.slider = Some((b, c));
        }
        if slider.is_some() {
            out.track = Some(window.insert_hitbox(track, HitboxBehavior::Normal));
        }
        let device = px(1. / window.scale_factor());
        out.ruler_border = Some((
            Bounds::new(track.origin, size(device, track.size.height)),
            colors.foreground,
        ));
        if !view.find.matches.is_empty() && total > 0 {
            let first = screen.first_line();
            let th = track.size.height;
            let mark_h = (th / total as f32).clamp(px(3.), px(6.));
            let w = (SCROLLBAR_WIDTH - device) / 3.;
            let x = track.origin.x + device + w;
            let mut last_line = None;
            let mut marks = Vec::new();
            for m in &view.find.matches {
                if last_line == Some(m.start.line) {
                    continue;
                }
                last_line = Some(m.start.line);
                let i = m.start.line.saturating_sub(first) as f32;
                let y = track.origin.y + th * (i / total as f32) - mark_h / 2.;
                marks.push((
                    Bounds::new(point(x, y), size(w, mark_h)),
                    colors.match_ruler,
                ));
            }
            if let Some(a) = view.find.active {
                let i = a.start.line.saturating_sub(first) as f32;
                let y = track.origin.y + th * (i / total as f32) - mark_h / 2.;
                marks.push((
                    Bounds::new(point(x, y), size(w, mark_h)),
                    colors.active_match_ruler,
                ));
            }
            out.ruler = marks;
        }

        self.geometry.set(Geometry {
            origin,
            cell,
            fit_cols,
            fit_rows,
            track,
            slider,
        });
        let elapsed = started.elapsed();
        view.stats.record_prepaint(elapsed);
        out
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let colors = &cx.palette().term;
        window.paint_quad(fill(bounds, colors.background));
        for (b, color) in &prepaint.backgrounds {
            window.paint_quad(fill(*b, *color));
        }
        for (b, color) in &prepaint.outlines {
            window.paint_quad(outline(*b, *color, gpui::BorderStyle::Solid));
        }
        for t in &prepaint.texts {
            let _ = t.line.paint(
                t.origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        for g in &prepaint.glyphs {
            paint_glyph(g, window);
        }
        if let Some((c, color)) = prepaint.cursor {
            match c {
                CursorPaint::Fill(b) => window.paint_quad(fill(b, color)),
                CursorPaint::Outline(b) => {
                    window.paint_quad(outline(b, color, gpui::BorderStyle::Solid))
                }
            }
        }
        if let Some(t) = &prepaint.cursor_text {
            let _ = t.line.paint(
                t.origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if let Some(g) = &prepaint.cursor_glyph {
            paint_glyph(g, window);
        }
        if let Some((b, t)) = &prepaint.preedit {
            window.paint_quad(fill(*b, gpui::black()));
            let _ = t.line.paint(
                t.origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if let Some((b, color)) = prepaint.slider {
            window.paint_quad(fill(b, color).corner_radii(SLIDER_RADIUS));
        }
        if let Some((b, color)) = prepaint.ruler_border {
            window.paint_quad(fill(b, color));
        }
        for (b, color) in &prepaint.ruler {
            window.paint_quad(fill(*b, *color));
        }
        let style = if prepaint.pointer {
            gpui::CursorStyle::PointingHand
        } else {
            gpui::CursorStyle::IBeam
        };
        window.set_cursor_style(style, &prepaint.hitbox);
        if let Some(track) = &prepaint.track {
            window.set_cursor_style(gpui::CursorStyle::Arrow, track);
        }
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_tracks_the_viewport() {
        // Nothing to scroll: no slider.
        assert_eq!(slider_metrics(px(100.), 10, 10, 0), None);
        // A tenth of the lines in view, at the bottom.
        let (top, h) = slider_metrics(px(500.), 10, 100, 90).unwrap();
        assert_eq!(h, px(50.));
        assert_eq!(top, px(450.));
        // At the top.
        assert_eq!(slider_metrics(px(500.), 10, 100, 0).unwrap().0, px(0.));
        // Never shorter than 20 px.
        let (top, h) = slider_metrics(px(500.), 10, 10_010, 5000).unwrap();
        assert_eq!(h, px(20.));
        assert!(top > px(200.) && top < px(280.));
    }

    #[test]
    fn find_and_selection_marks_rank() {
        let p = |line, col| CellPoint { line, col };
        let m = Match {
            start: p(5, 2),
            end: p(5, 4),
        };
        let other = Match {
            start: p(6, 0),
            end: p(6, 1),
        };
        let matches = [m, other];
        let marks = Marks {
            selection: Some((p(5, 0), p(6, 9))),
            matches: &matches,
            active: Some(m),
            link: Some((6, 5, 8)),
        };
        assert_eq!(marks.at(p(5, 3)), (Mark::ActiveMatch, false));
        assert_eq!(marks.at(p(6, 1)), (Mark::Match, false));
        assert_eq!(marks.at(p(5, 0)), (Mark::Selected, false));
        assert_eq!(marks.at(p(6, 6)), (Mark::Selected, true));
        assert_eq!(marks.at(p(7, 0)), (Mark::None, false));
    }
}
