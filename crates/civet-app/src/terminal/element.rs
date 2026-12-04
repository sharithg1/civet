//! The terminal's GPUI element: paints a [`Screen`]'s viewport as a cell
//! grid (xterm.js's renderer, with terminal-options.ts's look: Geist Mono
//! 13 px, the Ghostty palette, block cursor, outline when unfocused).
//!
//! Per row: one background rect per run of equal colours, then the text in
//! runs of equal style shaped with a forced advance of one cell, so every
//! glyph (fallback fonts included) lands on its column. A wide character,
//! or one with combining marks, is shaped on its own at its column. The
//! cell size comes from the font: the advance of `m`, and ascent + descent
//! rounded up (xterm's `lineHeight: 1`).

use std::cell::Cell as StdCell;
use std::rc::Rc;

use civet_term::{Cell, CellFlags, Color, CursorShape};
use gpui::{
    App, Bounds, ElementId, ElementInputHandler, Entity, FocusHandle, Font, FontStyle, FontWeight,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, Pixels, Point,
    ShapedLine, SharedString, Size, StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle,
    Window, fill, outline, point, px, relative, size,
};

use super::screen::{Point as CellPoint, Screen};
use super::view::TerminalView;
use crate::theme::{ActivePalette as _, MONO_FONT, TerminalColors};

/// terminal-options.ts `fontSize`.
pub const FONT_SIZE: Pixels = px(13.);
/// xterm's `fontWeight: 350` / `fontWeightBold: '500'`, as the nearest
/// bundled Geist Mono faces (Regular / Medium; kit ships static TTFs).
pub const WEIGHT: FontWeight = FontWeight::NORMAL;
pub const WEIGHT_BOLD: FontWeight = FontWeight::MEDIUM;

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
    /// A pane alone in its tab: `10px 0 8px 14px`.
    pub const SINGLE: Padding = Padding {
        top: px(10.),
        right: px(0.),
        bottom: px(8.),
        left: px(14.),
    };
    /// One of several panes (`.pane-multi`): `6px 0 4px 6px`.
    pub const MULTI: Padding = Padding {
        top: px(6.),
        right: px(0.),
        bottom: px(4.),
        left: px(6.),
    };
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
}

/// Shared handle the view reads its geometry through.
pub type GeometryCell = Rc<StdCell<Geometry>>;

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

/// What prepaint computed for paint.
#[derive(Debug)]
pub struct Prepainted {
    hitbox: Hitbox,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    texts: Vec<TextPaint>,
    cursor: Option<(Bounds<Pixels>, Hsla, bool)>,
    line_height: Pixels,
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

fn style_of(cell: &Cell, selected: bool, colors: &TerminalColors) -> CellStyle {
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
    if selected {
        bg = Some(colors.selection_background);
        fg = colors.selection_foreground;
    }
    CellStyle {
        fg,
        bg,
        bold: f.contains(CellFlags::BOLD),
        italic: f.contains(CellFlags::ITALIC),
        underline: f.intersects(CellFlags::ALL_UNDERLINES),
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

/// Builds one row's backgrounds and text runs.
#[allow(clippy::too_many_arguments)]
fn layout_row(
    screen: &Screen,
    line: u64,
    y: Pixels,
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    selection: Option<(CellPoint, CellPoint)>,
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
            && !text.trim_end().is_empty()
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

    let mut col = 0u16;
    while col < cols {
        let c = cells.get(usize::from(col)).unwrap_or(&Cell::BLANK);
        let selected = selection.is_some_and(|span| {
            let p = CellPoint { line, col };
            p >= span.0 && p <= span.1
        });
        let style = style_of(c, selected, colors);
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
                    origin: point(origin.x + cell.width * f32::from(col), y),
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
        let inner_w = bounds.size.width - pad.left - pad.right - super::view::SCROLLBAR_WIDTH;
        let inner_h = bounds.size.height - pad.top - pad.bottom;
        let fit_cols = ((inner_w / cell.width).floor() as i32).clamp(2, 1000) as u16;
        let fit_rows = ((inner_h / cell.height).floor() as i32).clamp(1, 1000) as u16;
        self.geometry.set(Geometry {
            origin,
            cell,
            fit_cols,
            fit_rows,
        });
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut out = Prepainted {
            hitbox,
            backgrounds: Vec::new(),
            texts: Vec::new(),
            cursor: None,
            line_height: cell.height,
        };

        let colors = cx.palette().term.clone();
        let focused = self.focus.is_focused(window);
        let view = self.view.read(cx);
        let screen = &view.screen;
        let rows = screen.size().rows;
        let top = screen.viewport_top();
        let selection = screen.selection_span();
        for r in 0..rows {
            let y = origin.y + cell.height * f32::from(r);
            layout_row(
                screen,
                top + u64::from(r),
                y,
                origin,
                cell,
                selection,
                &colors,
                window,
                &mut out,
            );
        }

        // The cursor, if its row is in view and the program shows it.
        let cursor = screen.cursor();
        let cursor_line = screen.screen_top() + u64::from(cursor.row);
        if cursor.visible
            && !screen.closed
            && let Some(vr) = screen.viewport_row(cursor_line)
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
            let at = point(
                origin.x + cell.width * f32::from(cursor.col),
                origin.y + cell.height * f32::from(vr),
            );
            let full = Bounds::new(at, size(cell.width * width, cell.height));
            let shape = cursor.shape;
            let (bounds, filled) = if !focused {
                (full, false)
            } else {
                match shape {
                    CursorShape::Bar | CursorShape::BlinkingBar => {
                        (Bounds::new(at, size(px(1.), cell.height)), true)
                    }
                    CursorShape::Underline | CursorShape::BlinkingUnderline => (
                        Bounds::new(
                            point(at.x, at.y + cell.height - px(1.)),
                            size(cell.width * width, px(1.)),
                        ),
                        true,
                    ),
                    CursorShape::Block | CursorShape::BlinkingBlock => (full, true),
                }
            };
            out.cursor = Some((bounds, colors.cursor, filled));
            // A filled block repaints its character in the accent colour.
            if filled && matches!(shape, CursorShape::Block | CursorShape::BlinkingBlock) {
                let mut text = String::from(c.ch);
                if let Some(z) = &c.zerowidth {
                    text.push_str(z);
                }
                if c.ch != ' ' && !c.flags.contains(CellFlags::WIDE_SPACER) {
                    let mut style = style_of(c, false, &colors);
                    style.fg = colors.cursor_accent;
                    let runs = [text_run(text.len(), &style)];
                    let line = window.text_system().shape_line(
                        text.into(),
                        FONT_SIZE,
                        &runs,
                        Some(cell.width),
                    );
                    out.texts.push(TextPaint { origin: at, line });
                    // Painted after the cursor: move it to the end below.
                }
            }
        }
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
        // The block cursor's own glyph (if any) is the last text run: paint
        // the others, the cursor, then it.
        let cursor_glyph = match prepaint.cursor {
            Some((_, _, true)) if !prepaint.texts.is_empty() => {
                let last = prepaint.texts.last().map(|t| t.origin);
                last.filter(|o| Some(*o) == prepaint.cursor.map(|c| c.0.origin))
                    .map(|_| prepaint.texts.len() - 1)
            }
            _ => None,
        };
        for (i, t) in prepaint.texts.iter().enumerate() {
            if Some(i) == cursor_glyph {
                continue;
            }
            let _ = t.line.paint(
                t.origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if let Some((b, color, filled)) = prepaint.cursor {
            if filled {
                window.paint_quad(fill(b, color));
            } else {
                window.paint_quad(outline(b, color, gpui::BorderStyle::Solid));
            }
        }
        if let Some(i) = cursor_glyph {
            let t = &prepaint.texts[i];
            let _ = t.line.paint(
                t.origin,
                prepaint.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        window.set_cursor_style(gpui::CursorStyle::IBeam, &prepaint.hitbox);
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
    }
}
