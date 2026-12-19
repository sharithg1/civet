//! A diff tab's contents (DiffView.tsx): one file's unified (or combined,
//! for a merge) diff with old/new line numbers, hunk headers and syntax
//! highlighting, under a header row with the path, the change kind and the
//! line counts. The data comes from [`crate::logic::diff`]; fetching it
//! (and polling the worktree's status) is the caller's: hand the view a
//! [`DiffContent`] with [`DiffView::set_content`].
//!
//! Rows are virtualised (a GPUI `list`), so unlike the TS there is no
//! "Show more" paging: a long diff renders only what is on screen.

use std::rc::Rc;
use std::sync::Arc;

use civet_proto::{GitChangeKind, GitDiffInfo};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, list, px, svg,
};
use gpui_component::scroll::Scrollbar;

use crate::logic::diff::{
    DiffLineKind, ParsedDiff, Side, diff_sides, meta_lines, parse_unified_diff,
};
use crate::logic::highlight::{HighlightLine, highlight, language_for_path};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};
use crate::views::axis_lock::AxisLock;
use crate::views::highlighted_text::{mono_advance, styled_line};
use kit::theme::Syntax;

/// A change kind's letter, label and colour (DiffView.tsx `CHANGE_KIND`).
pub fn change_kind(kind: GitChangeKind) -> (&'static str, &'static str, fn(&Palette) -> Hsla) {
    match kind {
        GitChangeKind::Modified => ("M", "Modified", |p| p.status_wait),
        GitChangeKind::Added => ("A", "Added", |p| p.status_ok),
        GitChangeKind::Deleted => ("D", "Deleted", |p| p.destructive),
        GitChangeKind::Renamed => ("R", "Renamed", |p| p.status_run),
        GitChangeKind::Copied => ("C", "Copied", |p| p.status_run),
        GitChangeKind::TypeChanged => ("T", "Type changed", |p| p.status_wait),
        GitChangeKind::Untracked => ("U", "Untracked", |p| p.status_ok),
        GitChangeKind::Conflicted => ("!", "Conflict", |p| p.destructive),
    }
}

/// `+12 −3` in the status colours, or a dim `bin` without counts
/// (DiffView.tsx `Counts`).
pub fn counts(additions: Option<u64>, deletions: Option<u64>, cx: &App) -> impl IntoElement {
    let p = cx.palette();
    let base = div()
        .flex()
        .flex_none()
        .gap(px(4.))
        .font_family(MONO_FONT)
        .text_size(text::XXS)
        .line_height(text::XXS_LINE);
    match (additions, deletions) {
        (Some(a), Some(d)) => base
            .when(a > 0, |s| {
                s.child(div().text_color(p.status_ok).child(format!("+{a}")))
            })
            .when(d > 0, |s| {
                s.child(
                    div()
                        .text_color(p.destructive)
                        .child(format!("\u{2212}{d}")),
                )
            }),
        _ => base.text_color(p.dim).child("bin"),
    }
}

/// What the view shows below its header.
#[derive(Debug, Clone, PartialEq)]
pub enum DiffContent {
    /// Fetching (the first time).
    Loading,
    /// The host isn't connected.
    NotConnected,
    /// The fetch failed.
    Error(SharedString),
    /// The daemon's answer.
    Diff(GitDiffInfo),
}

/// The header row: the path (`old → new` for a rename) and the change's
/// label ("Modified", "Staged", "No longer changed"…).
#[derive(Debug, Clone, PartialEq)]
pub struct DiffHeader {
    pub path: String,
    pub old_path: Option<String>,
    pub label: SharedString,
}

impl DiffHeader {
    pub fn new(path: impl Into<String>, label: impl Into<SharedString>) -> Self {
        Self {
            path: path.into(),
            old_path: None,
            label: label.into(),
        }
    }
}

/// A body row: a hunk's header, or one of its lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Hunk(usize),
    Line(usize, usize),
}

/// Tokens per hunk line, `[hunk][line]` (None for notes).
type DiffTokens = Vec<Vec<Option<HighlightLine>>>;

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// A diff tab's contents.
pub struct DiffView {
    header: DiffHeader,
    content: DiffContent,
    parsed: Option<Arc<ParsedDiff>>,
    rows: Rc<Vec<Row>>,
    /// The longest line in characters (the scroll width).
    widest: usize,
    tokens: Option<Arc<DiffTokens>>,
    list: ListState,
    can_reload: bool,
    on_reload: Option<Handler>,
    on_copy_path: Option<Handler>,
    /// Keeps each trackpad swipe on one axis (the rows scroll vertically
    /// in a horizontal scroller: two elements, one gesture).
    axis_lock: AxisLock,
    _highlight: Option<Task<()>>,
    /// Re-highlights when the theme changes.
    _theme: Subscription,
}

impl DiffView {
    pub fn new(header: DiffHeader, content: DiffContent, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            header,
            content: DiffContent::Loading,
            parsed: None,
            rows: Rc::default(),
            widest: 0,
            tokens: None,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            can_reload: true,
            on_reload: None,
            on_copy_path: None,
            axis_lock: AxisLock::default(),
            _highlight: None,
            _theme: cx.observe_global::<Palette>(|this, cx| this.start_highlight(cx)),
        };
        this.set_content(content, cx);
        this
    }

    /// A view of `diff` (`git diff` output) for `path`, as if just fetched.
    pub fn from_text(path: impl Into<String>, diff: &str, cx: &mut Context<Self>) -> Self {
        let (mut additions, mut deletions) = (0, 0);
        for line in parse_unified_diff(diff).hunks.iter().flat_map(|h| &h.lines) {
            match line.kind {
                DiffLineKind::Add => additions += 1,
                DiffLineKind::Del => deletions += 1,
                _ => {}
            }
        }
        let path = path.into();
        let info = GitDiffInfo {
            path: path.clone(),
            binary: false,
            too_large: false,
            additions: Some(additions),
            deletions: Some(deletions),
            diff: diff.to_string(),
        };
        Self::new(
            DiffHeader::new(path, change_kind(GitChangeKind::Modified).1),
            DiffContent::Diff(info),
            cx,
        )
    }

    /// Called by the Reload button (disabled without one, or while
    /// [`Self::set_can_reload`] is false).
    pub fn on_reload(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_reload = Some(Rc::new(f));
        self
    }

    /// Called by the Copy path button (hidden without one).
    pub fn on_copy_path(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_copy_path = Some(Rc::new(f));
        self
    }

    /// Whether Reload is enabled (the TS disables it while disconnected).
    pub fn set_can_reload(&mut self, on: bool, cx: &mut Context<Self>) {
        self.can_reload = on;
        cx.notify();
    }

    pub fn set_header(&mut self, header: DiffHeader, cx: &mut Context<Self>) {
        self.header = header;
        cx.notify();
    }

    /// Shows new content. The scroll position stays when the same file's
    /// diff comes again.
    pub fn set_content(&mut self, content: DiffContent, cx: &mut Context<Self>) {
        if content == self.content {
            return;
        }
        let parsed = match &content {
            DiffContent::Diff(info) if !info.binary && !info.too_large && !info.diff.is_empty() => {
                Some(Arc::new(parse_unified_diff(&info.diff)))
            }
            _ => None,
        };
        let rows: Vec<Row> = parsed.as_ref().map_or_else(Vec::new, |p| {
            p.hunks
                .iter()
                .enumerate()
                .flat_map(|(h, hunk)| {
                    std::iter::once(Row::Hunk(h))
                        .chain((0..hunk.lines.len()).map(move |l| Row::Line(h, l)))
                })
                .collect()
        });
        self.widest = parsed.as_ref().map_or(0, |p| {
            p.hunks
                .iter()
                .flat_map(|h| &h.lines)
                .map(|l| l.text.chars().count())
                .max()
                .unwrap_or(0)
        });
        let same_file = matches!(
            (&self.content, &content),
            (DiffContent::Diff(a), DiffContent::Diff(b)) if a.path == b.path
        );
        if same_file {
            let top = self.list.logical_scroll_top();
            self.list.reset(rows.len());
            self.list.scroll_to(top);
        } else {
            self.list.reset(rows.len());
        }
        self.rows = Rc::new(rows);
        self.tokens = None;
        self.content = content;
        self.parsed = parsed;
        self.start_highlight(cx);
        cx.notify();
    }

    /// Tokenizes the diff in the background in the theme's colours (the
    /// old tokens stay until the new ones land).
    fn start_highlight(&mut self, cx: &mut Context<Self>) {
        self._highlight = None;
        let syntax = crate::theme::current_syntax(cx);
        if let Some(parsed) = self.parsed.clone()
            && let Some(lang) = language_for_path(&self.header.path)
        {
            self._highlight = Some(cx.spawn(async move |this, cx| {
                let tokens = cx
                    .background_spawn(async move { diff_tokens(&parsed, lang, &syntax) })
                    .await;
                let Some(tokens) = tokens else { return };
                this.update(cx, |this, cx| {
                    this.tokens = Some(Arc::new(tokens));
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    pub fn content(&self) -> &DiffContent {
        &self.content
    }

    /// The parsed diff, when there is one to show.
    pub fn parsed(&self) -> Option<&ParsedDiff> {
        self.parsed.as_deref()
    }

    /// Whether the tokens have landed.
    pub fn is_highlighted(&self) -> bool {
        self.tokens.is_some()
    }

    /// The rows' list (hunk headers and lines, in order): scroll it, or ask
    /// which rows are laid out.
    pub fn list_state(&self) -> &ListState {
        &self.list
    }

    /// The number of body rows (hunk headers plus lines).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The message shown instead of a diff, if any.
    pub fn message(&self) -> Option<(SharedString, bool)> {
        Some(match &self.content {
            DiffContent::Loading => ("Loading…".into(), false),
            DiffContent::NotConnected => ("Not connected.".into(), false),
            DiffContent::Error(e) => (e.clone(), true),
            DiffContent::Diff(info) if info.binary => {
                ("Binary file; there is no text diff to show.".into(), false)
            }
            DiffContent::Diff(info) if info.too_large => {
                let counts = match (info.additions, info.deletions) {
                    (Some(a), Some(d)) => format!(" (+{a} \u{2212}{d} lines)"),
                    _ => String::new(),
                };
                (
                    format!("This diff is too large to show{counts}.").into(),
                    false,
                )
            }
            DiffContent::Diff(_) => match &self.parsed {
                Some(p) if !p.hunks.is_empty() => return None,
                p => {
                    let meta = p.as_ref().map_or_else(Vec::new, |p| meta_lines(&p.headers));
                    if meta.is_empty() {
                        ("No changes.".into(), false)
                    } else {
                        (meta.join(" \u{b7} ").into(), false)
                    }
                }
            },
        })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        let h = &self.header;
        let path = match &h.old_path {
            Some(old) => format!("{old} \u{2192} {}", h.path),
            None => h.path.clone(),
        };
        let counts = match &self.content {
            DiffContent::Diff(info) => Some(counts(info.additions, info.deletions, cx)),
            _ => None,
        };
        let reload = self.on_reload.clone().filter(|_| self.can_reload);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .pl(px(12.))
            .pr(px(6.))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.soft)
                    .child(path),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.quiet)
                    .child(h.label.clone()),
            )
            .child(div().flex_1())
            .children(counts)
            .child(icon_button(
                "diff-reload",
                "icons/rotate-cw.svg",
                reload,
                cx,
            ))
            .when_some(self.on_copy_path.clone(), |s, f| {
                s.child(icon_button("diff-copy-path", "icons/copy.svg", Some(f), cx))
            })
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        if let Some((message, error)) = self.message() {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(24.))
                .text_size(text::SM)
                .line_height(text::SM_LINE)
                .text_color(if error { p.destructive } else { p.quiet })
                .child(div().max_w(px(420.)).text_center().child(message))
                .into_any_element();
        }
        let Some(parsed) = self.parsed.clone() else {
            return div().into_any_element();
        };
        let combined = parsed.combined;
        let gutters = if combined { px(52.) } else { px(104.) };
        let width =
            gutters + px(20.) + mono_advance(text::SM, window) * self.widest as f32 + px(16.);
        let rows = self.rows.clone();
        let tokens = self.tokens.clone();
        let body = list(self.list.clone(), move |ix, _, _| {
            render_row(rows[ix], &parsed, tokens.as_deref(), &p)
        })
        .size_full()
        .pb(px(12.));
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                self.axis_lock.wrap(
                    div()
                        .id("diff-scroll-x")
                        .size_full()
                        .overflow_x_scroll()
                        // Not a vertical swipe turned sideways: that's the list's.
                        .restrict_scroll_to_axis()
                        .child(
                            div()
                                .h_full()
                                .min_w_full()
                                .w(width)
                                .font_family(MONO_FONT)
                                .text_size(text::SM)
                                .line_height(text::SM_LINE)
                                .child(body),
                        ),
                ),
            )
            .child(Scrollbar::vertical(&self.list))
            .into_any_element()
    }
}

/// The tokens for each hunk line: both sides tokenized as whole texts
/// (so a line is highlighted in context), then mapped back to the rows.
fn diff_tokens(parsed: &ParsedDiff, lang: &str, syntax: &Syntax) -> Option<DiffTokens> {
    let sides = diff_sides(parsed);
    let old = highlight(&sides.old, lang, syntax)?;
    let new = highlight(&sides.new, lang, syntax)?;
    Some(
        sides
            .rows
            .iter()
            .map(|hunk| {
                hunk.iter()
                    .map(|at| {
                        at.and_then(|at| match at.side {
                            Side::Old => old.get(at.row).cloned(),
                            Side::New => new.get(at.row).cloned(),
                        })
                    })
                    .collect()
            })
            .collect(),
    )
}

fn render_row(
    row: Row,
    parsed: &ParsedDiff,
    tokens: Option<&DiffTokens>,
    p: &Palette,
) -> AnyElement {
    match row {
        Row::Hunk(h) => div()
            .w_full()
            .h(px(28.))
            .px(px(12.))
            .bg(p.muted.opacity(0.6))
            .text_size(text::XS)
            .line_height(px(28.))
            .text_color(p.faint)
            .whitespace_nowrap()
            .child(parsed.hunks[h].header.clone())
            .into_any_element(),
        Row::Line(h, l) => {
            let line = &parsed.hunks[h].lines[l];
            let combined = parsed.combined;
            if line.kind == DiffLineKind::Note {
                return div()
                    .w_full()
                    .pl(if combined { px(72.) } else { px(124.) })
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.faint)
                    .italic()
                    .whitespace_nowrap()
                    .child(line.text.clone())
                    .into_any_element();
            }
            let (bg, sign, sign_color) = match line.kind {
                DiffLineKind::Add => (Some(p.status_ok.opacity(0.12)), "+", p.status_ok),
                DiffLineKind::Del => (Some(p.destructive.opacity(0.12)), "-", p.destructive),
                _ => (None, " ", p.dim),
            };
            let runs = tokens.and_then(|t| t.get(h)?.get(l)?.as_ref());
            div()
                .flex()
                .w_full()
                .h(text::SM_LINE)
                .when_some(bg, |s, bg| s.bg(bg))
                .when(!combined, |s| s.child(gutter(line.old_no, p)))
                .child(gutter(line.new_no, p))
                .child(
                    div()
                        .flex_none()
                        .w(px(20.))
                        .text_center()
                        .text_color(sign_color)
                        .child(sign),
                )
                .child(
                    div()
                        .flex_none()
                        .pr(px(16.))
                        .whitespace_nowrap()
                        .text_color(p.soft)
                        .child(styled_line(line.text.clone().into(), runs)),
                )
                .into_any_element()
        }
    }
}

fn gutter(n: Option<u32>, p: &Palette) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(52.))
        .pr(px(8.))
        .text_right()
        .whitespace_nowrap()
        .text_color(p.dim)
        .children(n.map(|n| n.to_string()))
}

/// A 24 px ghost icon button (IconButton.tsx, `size="icon-xs"`); disabled
/// without a handler.
fn icon_button(
    id: &'static str,
    icon: &'static str,
    on_click: Option<Handler>,
    cx: &App,
) -> impl IntoElement {
    let p = cx.palette();
    let enabled = on_click.is_some();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(radius::SM)
        .text_color(p.quiet)
        .when(!enabled, |s| s.opacity(0.5))
        .when_some(on_click, |s, f| {
            let (hover, body) = (p.hover_strong, p.body);
            s.cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(body))
                .on_click(move |_, window, cx| f(window, cx))
        })
        .child(svg().path(icon).size(px(14.)).text_color(p.quiet))
}

impl std::fmt::Debug for DiffView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffView")
            .field("header", &self.header)
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.palette().background)
            .child(self.render_header(cx))
            .child(self.render_body(window, cx))
    }
}
