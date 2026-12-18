//! The history view (HistoryView.tsx): a read-only terminal above the live
//! one with older scrollback fetched page by page from the daemon, and the
//! lines skipped by coalescing on demand. It shows the live pane's pager
//! (`TerminalView::pager`); scrolling to its top loads the next page.

use std::ops::Range;

use crate::views::chrome::{IconName, TooltipExt as _, icon};
use gpui::prelude::*;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton, SharedString,
    Subscription, Window, div, px,
};

use super::element::Padding;
use super::scrollback::{HistoryLine, ScrollbackPager, history_to_vt, to_lines};
use super::view::{TerminalView, ViewEvent};
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// What the history view tells its pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryEvent {
    /// "Close history".
    Close,
}

/// What the content was last built from (re-render when it changes).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    lines: usize,
    first: Option<u64>,
    cols: u16,
    gap: Option<Range<u64>>,
}

/// The history view of one pane.
pub struct HistoryView {
    live: Entity<TerminalView>,
    term: Entity<TerminalView>,
    /// Showing skipped lines instead of the history.
    gap_view: Option<(Range<u64>, Vec<HistoryLine>)>,
    gap_error: Option<String>,
    rendered: Option<Version>,
    rendered_count: usize,
    _subs: Vec<Subscription>,
}

impl EventEmitter<HistoryEvent> for HistoryView {}

impl std::fmt::Debug for HistoryView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryView").finish_non_exhaustive()
    }
}

impl HistoryView {
    pub fn new(live: Entity<TerminalView>, cx: &mut Context<Self>) -> Self {
        let cols = live.read(cx).screen.size().cols;
        let term = cx.new(|cx| TerminalView::read_only(cols, cx));
        let subs = vec![
            cx.observe(&live, |this, _, cx| this.sync(cx)),
            // Scrolling up at the top of the history loads older lines.
            cx.subscribe(&term, |this, _, ev: &ViewEvent, cx| {
                if *ev == ViewEvent::ScrollTop && this.gap_view.is_none() {
                    this.live.update(cx, |l, cx| l.load_older_history(cx));
                }
            }),
        ];
        let mut view = Self {
            live,
            term,
            gap_view: None,
            gap_error: None,
            rendered: None,
            rendered_count: 0,
            _subs: subs,
        };
        view.sync(cx);
        view
    }

    /// The read-only terminal (tests).
    pub fn terminal(&self) -> &Entity<TerminalView> {
        &self.term
    }

    /// Lay the history out for a split (`.pane-multi .history-host`).
    pub fn set_multi_pane(&mut self, multi: bool, cx: &mut Context<Self>) {
        let pad = if multi {
            Padding::MULTI_HISTORY
        } else {
            Padding::HISTORY
        };
        self.term.update(cx, |t, cx| t.set_padding(pad, cx));
    }

    /// Re-render the content when pages arrive, keeping the previously
    /// visible line in place.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let live = self.live.read(cx);
        let cols = live.screen.size().cols;
        let lines = &live.pager.lines;
        let version = Version {
            lines: lines.len(),
            first: lines.first().map(|l| l.line),
            cols,
            gap: self.gap_view.as_ref().map(|g| g.0.clone()),
        };
        if self.rendered.as_ref() == Some(&version) {
            cx.notify();
            return;
        }
        let (vt, added, gap) = match &self.gap_view {
            Some((_, g)) => (history_to_vt(g), 0, true),
            None => (
                history_to_vt(lines),
                lines.len().saturating_sub(self.rendered_count),
                false,
            ),
        };
        let total = if gap { 0 } else { lines.len() };
        let first_render = self.rendered_count == 0;
        self.rendered_count = total;
        self.rendered = Some(version);
        self.term.update(cx, |t, cx| {
            let prev_top = t.screen.max_scroll().saturating_sub(t.screen.scroll());
            if t.screen.size().cols != cols {
                let rows = t.screen.size().rows;
                t.screen
                    .resize_local(civet_proto::TermSize::new(cols, rows));
            }
            t.set_content(&vt, cx);
            if gap {
                t.screen.scroll_to_row(0);
            } else if first_render || total == added {
                t.screen.scroll_to_bottom();
            } else {
                t.screen.scroll_to_row(prev_top + added);
            }
        });
        cx.notify();
    }

    /// Show lines skipped by coalescing (`showGap`).
    pub fn show_gap(&mut self, gap: Range<u64>, cx: &mut Context<Self>) {
        self.gap_error = None;
        let Some(io) = self.live.read(cx).io() else {
            return;
        };
        let fetch = io.fetch_scrollback(ScrollbackPager::gap_query(&gap));
        cx.spawn(async move |this, cx| {
            let r = fetch.await;
            let _ = this.update(cx, |view, cx| {
                match r {
                    Ok(page) => view.gap_view = Some((gap, to_lines(&page))),
                    Err(e) => view.gap_error = Some(e),
                }
                view.sync(cx);
            });
        })
        .detach();
    }

    fn back_to_history(&mut self, cx: &mut Context<Self>) {
        self.gap_view = None;
        self.rendered_count = 0;
        self.sync(cx);
    }

    fn header_action(id: SharedString, label: SharedString, cx: &App) -> gpui::Stateful<gpui::Div> {
        let p = cx.palette();
        let (hover_bg, hover_fg) = (p.muted, p.body);
        div()
            .id(id)
            .h(px(20.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(p.border)
            .text_size(text::XS)
            .text_color(p.quiet)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .child(label)
    }
}

impl Focusable for HistoryView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.term.read(cx).focus_handle(cx)
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live.read(cx);
        let pager = &live.pager;
        let first = pager.lines.first().map(|l| l.line);
        let last = pager.lines.last().map(|l| l.line);
        let exhausted = live.history_exhausted();
        let loading = pager.loading;
        let error = pager.error.clone();
        let gaps: Vec<Range<u64>> = live.gaps.iter().rev().take(3).rev().cloned().collect();
        let p = cx.palette();

        let title = match &self.gap_view {
            Some((gap, _)) => div()
                .flex()
                .items_center()
                .child(format!(
                    "Skipped lines {}–{}",
                    gap.start,
                    gap.end.saturating_sub(1)
                ))
                .child(
                    div()
                        .id("history-back")
                        .ml(px(8.))
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .underline()
                        .cursor_pointer()
                        .hover(|s| s.text_color(cx.palette().body))
                        .child("back to history")
                        .on_click(cx.listener(|this, _, _, cx| this.back_to_history(cx))),
                ),
            None => {
                let mut s = match (first, last) {
                    (Some(a), Some(b)) => format!("History lines {a}–{b}"),
                    _ => "Scrollback history".to_owned(),
                };
                if exhausted && first.is_some() {
                    s.push_str(" · start of retained history");
                }
                div().child(s)
            }
        };

        let mut actions = div().ml_auto().flex().items_center().gap(px(8.));
        if self.gap_view.is_none() {
            for (i, g) in gaps.into_iter().enumerate() {
                let label: SharedString = format!("{} skipped lines", g.end - g.start).into();
                actions = actions.child(
                    Self::header_action(format!("history-gap-{i}").into(), label, cx)
                        .tip("Output skipped while the view was catching up")
                        .on_click(cx.listener(move |this, _, _, cx| this.show_gap(g.clone(), cx))),
                );
            }
            if !exhausted {
                actions = actions.child(
                    Self::header_action("history-older".into(), "Load older".into(), cx)
                        .when(loading, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.live.update(cx, |l, cx| l.load_older_history(cx));
                        })),
                );
            }
        }
        let (hover_bg, hover_fg) = (p.muted, p.body);
        actions = actions.child(
            div()
                .id("history-close")
                .size(px(20.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(p.quiet)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .tip("Close history")
                .child(icon(IconName::X, 14., p.quiet))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HistoryEvent::Close))),
        );

        let header = div()
            .h(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .font_family(MONO_FONT)
            .text_size(text::XXS)
            .text_color(p.faint)
            .child(icon(IconName::RotateCcwClock, 14., p.faint))
            .child(title)
            .when(loading, |d| {
                d.child(icon(IconName::LoaderCircle, 14., p.faint))
            })
            .when_some(error, |d, e| {
                d.child(div().text_color(p.destructive).child(e))
            })
            .when_some(self.gap_error.clone(), |d, e| {
                d.child(div().text_color(p.destructive).child(e))
            })
            .child(actions);

        let empty = self.gap_view.is_none() && first.is_none() && exhausted && !loading;
        let body = if empty {
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .font_family(MONO_FONT)
                .text_size(text::XS)
                .text_color(p.faint)
                .child("No older history: the terminal below already starts at the beginning")
        } else {
            div().flex_1().min_h(px(0.)).child(self.term.clone())
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(p.border)
            .bg(p.chrome)
            .child(header)
            .child(body)
    }
}
