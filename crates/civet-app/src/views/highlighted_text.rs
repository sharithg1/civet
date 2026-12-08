//! Code with syntax highlighting (HighlightedText.tsx, and FileView.tsx's
//! source body): [`HighlightedText`] shows a text's lines, virtualised, with
//! optional line numbers; the tokens come from [`crate::logic::highlight`]
//! on a background thread, and until they land (or for a language without
//! a grammar) the text shows plain, so nothing flashes or moves.
//!
//! [`styled_line`] and [`mono_advance`] are the pieces the diff view shares.
//!
//! [`HighlightedText::with_wrap`] soft-wraps long lines instead (FileView.tsx's
//! Markdown source: `whitespace-pre-wrap`, no line numbers), and
//! [`HighlightedText::reveal_line`] scrolls to a line and marks it.

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    ListAlignment, ListHorizontalSizingBehavior, ListState, ParentElement as _, Pixels, Render,
    ScrollStrategy, SharedString, Styled as _, StyledText, Subscription, Task,
    UniformListScrollHandle, Window, div, font, list, px, uniform_list,
};
use gpui_component::scroll::Scrollbar;

use crate::logic::highlight::{HighlightLine, HighlightLines, highlight};
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// The width of one character of the mono font at `size` (code is laid out
/// in columns of it).
pub fn mono_advance(size: Pixels, window: &Window) -> Pixels {
    let ts = window.text_system();
    let id = ts.resolve_font(&font(MONO_FONT));
    ts.advance(id, size, 'm')
        .map(|s| s.width)
        .unwrap_or(size * 0.6)
}

/// One line of code as text with its highlight runs (byte ranges into
/// `line`); without runs it takes the surrounding text colour.
pub fn styled_line(line: SharedString, runs: Option<&HighlightLine>) -> StyledText {
    // An empty line still takes a line's height.
    let line = if line.is_empty() { " ".into() } else { line };
    match runs {
        Some(runs) if !runs.is_empty() => {
            let len = line.len();
            let runs: Vec<(Range<usize>, HighlightStyle)> =
                runs.iter().filter(|(r, _)| r.end <= len).cloned().collect();
            StyledText::new(line).with_highlights(runs)
        }
        _ => StyledText::new(line),
    }
}

/// A text's lines (byte ranges, `\n` excluded); a final newline doesn't
/// start another line, as in FileView.tsx.
pub fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut out = Vec::new();
    let mut start = 0;
    for line in body.split('\n') {
        out.push(start..start + line.len());
        start += line.len() + 1;
    }
    out
}

/// The index of the line with the most characters (to size the scroll
/// width from).
fn widest(text: &str, lines: &[Range<usize>]) -> usize {
    lines
        .iter()
        .enumerate()
        .max_by_key(|(_, r)| text[r.start..r.end].chars().count())
        .map_or(0, |(i, _)| i)
}

/// Code text shown line by line in the mono font (`text-sm`, 20 px lines),
/// highlighted for a Shiki language (see
/// [`crate::logic::highlight::language_for_path`]).
pub struct HighlightedText {
    text: SharedString,
    lang: Option<&'static str>,
    lines: Arc<Vec<Range<usize>>>,
    widest: usize,
    tokens: Option<Arc<HighlightLines>>,
    line_numbers: bool,
    scroll: UniformListScrollHandle,
    /// Soft-wrapped lines (variable heights): a `list` instead.
    wrap: Option<ListState>,
    /// The line [`Self::reveal_line`] marked (0-based).
    marked: Option<usize>,
    _highlight: Option<Task<()>>,
    /// Re-highlights when the theme changes.
    _theme: Subscription,
}

impl HighlightedText {
    /// `text` as Shiki language `lang` (None: plain).
    pub fn new(
        text: impl Into<SharedString>,
        lang: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            text: SharedString::default(),
            lang,
            lines: Arc::default(),
            widest: 0,
            tokens: None,
            line_numbers: false,
            scroll: UniformListScrollHandle::new(),
            wrap: None,
            marked: None,
            _highlight: None,
            _theme: cx.observe_global::<crate::theme::Palette>(|this, cx| this.start_highlight(cx)),
        };
        this.set_text(text, lang, cx);
        this
    }

    /// Shows line numbers in a gutter (the file view's source mode).
    pub fn with_line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    /// Soft-wraps long lines (Markdown prose); line numbers would misalign,
    /// so it has none.
    pub fn with_wrap(mut self, on: bool) -> Self {
        self.wrap = on.then(|| ListState::new(self.lines.len(), ListAlignment::Top, px(400.)));
        if on {
            self.line_numbers = false;
        }
        self
    }

    /// Whether lines soft-wrap.
    pub fn wraps(&self) -> bool {
        self.wrap.is_some()
    }

    /// Scrolls `line` (0-based, clamped) into view and marks it.
    pub fn reveal_line(&mut self, line: usize, cx: &mut Context<Self>) {
        let line = line.min(self.lines.len().saturating_sub(1));
        self.marked = Some(line);
        match &self.wrap {
            Some(state) => state.scroll_to_reveal_item(line),
            None => self.scroll.scroll_to_item(line, ScrollStrategy::Center),
        }
        cx.notify();
    }

    /// The marked line, if any.
    pub fn marked_line(&self) -> Option<usize> {
        self.marked
    }

    /// Replaces the text (and language); highlighting starts again.
    pub fn set_text(
        &mut self,
        text: impl Into<SharedString>,
        lang: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.lines = Arc::new(line_ranges(&text));
        self.widest = widest(&text, &self.lines);
        if let Some(state) = &self.wrap {
            let top = state.logical_scroll_top();
            state.reset(self.lines.len());
            state.scroll_to(top);
        }
        if self.marked.is_some_and(|m| m >= self.lines.len()) {
            self.marked = None;
        }
        self.text = text;
        self.lang = lang;
        self.tokens = None;
        self.start_highlight(cx);
        cx.notify();
    }

    /// Tokenizes the text in the background in the theme's colours (the
    /// old tokens stay until the new ones land).
    fn start_highlight(&mut self, cx: &mut Context<Self>) {
        let text = self.text.clone();
        let syntax = crate::theme::current_syntax(cx);
        self._highlight = self.lang.map(|lang| {
            cx.spawn(async move |this, cx| {
                let tokens = cx
                    .background_spawn(async move { highlight(&text, lang, &syntax) })
                    .await;
                let Some(tokens) = tokens else { return };
                this.update(cx, |this, cx| {
                    this.tokens = Some(Arc::new(tokens));
                    cx.notify();
                })
                .ok();
            })
        });
        cx.notify();
    }

    /// The text shown.
    pub fn text(&self) -> &SharedString {
        &self.text
    }

    /// The Shiki language it's highlighted as.
    pub fn lang(&self) -> Option<&'static str> {
        self.lang
    }

    /// The number of lines.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Whether the tokens have landed.
    pub fn is_highlighted(&self) -> bool {
        self.tokens.is_some()
    }

    /// The list's scroll handle (scroll to a line with
    /// `scroll_to_item`).
    pub fn scroll_handle(&self) -> &UniformListScrollHandle {
        &self.scroll
    }
}

impl std::fmt::Debug for HighlightedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HighlightedText")
            .field("lang", &self.lang)
            .field("lines", &self.lines.len())
            .finish_non_exhaustive()
    }
}

impl Render for HighlightedText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        let (soft, dim, background, mark) = (p.soft, p.dim, p.background, p.selection);
        let text = self.text.clone();
        let lines = self.lines.clone();
        let tokens = self.tokens.clone();
        let marked = self.marked;
        let frame = div()
            .id("highlighted-text-frame")
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(MONO_FONT)
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .font_weight(FontWeight::NORMAL)
            .text_color(soft);
        if let Some(state) = &self.wrap {
            // FileView.tsx's wrapped `<pre>`: px-3 py-2, break-words.
            let count = lines.len();
            let body = list(state.clone(), move |i, _, _| {
                let r = lines[i].clone();
                let line: SharedString = text[r].to_string().into();
                let runs = tokens.as_ref().and_then(|t| t.get(i));
                div()
                    .px(px(12.))
                    .when(i == 0, |d| d.pt(px(8.)))
                    .when(i + 1 == count, |d| d.pb(px(8.)))
                    .child(
                        div()
                            .min_h(text::SM_LINE)
                            .when(marked == Some(i), |d| d.bg(mark))
                            .child(styled_line(line, runs)),
                    )
                    .into_any_element()
            })
            .size_full();
            return frame
                .child(body)
                .child(Scrollbar::vertical(state))
                .into_any_element();
        }
        let gutter = self.line_numbers.then(|| {
            let digits = lines.len().max(1).to_string().len() as f32;
            // pl-3 + the widest number + pr-4.
            px(12.) + mono_advance(text::SM, window) * digits + px(17.)
        });
        let list = uniform_list("highlighted-text", lines.len(), move |range, _, _| {
            range
                .map(|i| {
                    let r = lines[i].clone();
                    let line: SharedString = text[r].to_string().into();
                    let runs = tokens.as_ref().and_then(|t| t.get(i));
                    div()
                        .flex()
                        .flex_none()
                        .h(text::SM_LINE)
                        .when(marked == Some(i), |row| row.bg(mark))
                        .when_some(gutter, |row, w| {
                            row.child(
                                div()
                                    .flex_none()
                                    .w(w)
                                    .pl(px(12.))
                                    .pr(px(16.))
                                    .text_right()
                                    .whitespace_nowrap()
                                    .text_color(dim)
                                    .when(marked != Some(i), |d| d.bg(background))
                                    .child((i + 1).to_string()),
                            )
                        })
                        .when(gutter.is_none(), |row| row.pl(px(12.)))
                        .child(
                            div()
                                .flex_none()
                                .pr(px(16.))
                                .whitespace_nowrap()
                                .child(styled_line(line, runs)),
                        )
                })
                .collect()
        })
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(self.widest))
        .track_scroll(&self.scroll)
        .size_full()
        .py(px(8.));
        frame
            .child(list)
            .child(Scrollbar::new(&self.scroll))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_lines_without_a_trailing_empty_one() {
        assert_eq!(line_ranges("a\nbc\n"), vec![0..1, 2..4]);
        assert_eq!(line_ranges("a\n\nb"), vec![0..1, 2..2, 3..4]);
        assert_eq!(line_ranges(""), vec![0..0]);
        assert_eq!(widest("a\nbcd\nef", &line_ranges("a\nbcd\nef")), 1);
    }
}
