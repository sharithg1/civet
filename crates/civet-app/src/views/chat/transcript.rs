//! The transcript: a list of small rows ([`crate::logic::chat::rows`]) that
//! follows its end while it shows it, and otherwise keeps what is being
//! read where it is, whatever changes around it.

use std::collections::HashMap;
use std::rc::Rc;

use civet_proto::{
    ChatBody, ChatDelivery, ChatInput, ChatItem, ChatNotice, ChatNoticeKind, ChatOutcome, ChatTool,
    ChatToolDetail, image_marks,
};
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Div, ListOffset, ObjectFit, SharedString, TextStyleRefinement, Window,
    div, img, list, px,
};
use gpui_base::SelectableText;
use gpui_component::Sizable as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::scroll::Scrollbar;
use gpui_component::spinner::Spinner;

use super::images::Shown;
use super::markdown::{BODY, TextKey};
use super::parts::{COLUMN, button, copy_button, small_link};
use super::shimmer::shimmer;
use super::{ChatEvent, ChatView};
use crate::logic::attachments::{Piece, pieces};
use crate::logic::chat::rows::{Fold, group_open, shown, text_chunk, text_cuts};
use crate::logic::chat::words::{conversation, took, turn_text};
use crate::logic::chat::{Applied, Body, Row, RowInput, RowKind, build_rows};
use crate::logic::file_drop::is_image_path;
use crate::logic::worktree_view::now_ms;
use crate::theme::{ActivePalette as _, radius, text};
use crate::views::chrome::{IconName, icon};

/// Lines and characters of a user's message shown until it is opened.
const MESSAGE_LINES: usize = 12;
const MESSAGE_CHARS: usize = 1200;

/// The first and last positions where `old` and `new` differ, as the range
/// of `old` to replace and how many rows replace it.
fn difference(old: &[Row], new: &[Row]) -> Option<(std::ops::Range<usize>, usize)> {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if start == old.len() && start == new.len() {
        return None;
    }
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    Some((start..old.len() - end, new.len() - end - start))
}

/// Where the row at `anchor` of `old` is in `new`, so that it stays put.
fn moved_anchor(old: &[Row], new: &[Row], anchor: ListOffset) -> Option<ListOffset> {
    let mut ix = anchor.item_ix;
    let mut offset = anchor.offset_in_item;
    // The row that loads older items has no height: hold what is under it.
    if old.get(ix).is_some_and(|r| r.kind == RowKind::Older) {
        (ix, offset) = (ix + 1, px(0.));
    }
    let was = old.get(ix)?;
    let found = new.iter().position(|r| r.kind == was.kind).or_else(|| {
        let id = was.items().last()?;
        new.iter().position(|r| r.items().contains(id))
    })?;
    // Closed, or in a group now: from the top of what stands for it.
    if std::mem::discriminant(&new[found].kind) != std::mem::discriminant(&was.kind) {
        return Some(ListOffset {
            item_ix: found,
            offset_in_item: px(0.),
        });
    }
    let gap = px(f32::from(new[found].gap) - f32::from(was.gap));
    Some(ListOffset {
        item_ix: found,
        offset_in_item: (offset + gap).max(px(0.)),
    })
}

impl ChatView {
    /// Items changed: forget what was made of them.
    pub(super) fn items_changed(&mut self, applied: &Applied, cx: &mut Context<Self>) {
        if applied.reset {
            self.cuts.clear();
            self.codes.clear();
            self.counts.clear();
            self.texts.retain(|k, _| matches!(k, TextKey::Ask));
        }
        for id in &applied.changed {
            self.cuts.remove(id);
            self.counts.remove(id);
            for open in [false, true] {
                if let Some(c) = self.codes.get_mut(&(*id, open)) {
                    c.stale = true;
                }
            }
        }
        let settled = self.settle_sending(cx);
        if settled || applied.reset || !applied.changed.is_empty() || !self.same_rows(applied, cx) {
            self.sync_rows(cx);
        }
        for id in applied.changed.iter().chain(&applied.grown) {
            self.remeasure(*id);
        }
        cx.notify();
    }

    /// Whether texts that grew have the rows they had: by far the most
    /// common change, and every row is looked at for the others.
    fn same_rows(&mut self, applied: &Applied, cx: &mut Context<Self>) -> bool {
        let transcript = self.chat.read(cx).transcript();
        applied.grown.iter().all(|id| {
            let drawn = self.rows.iter().rev().any(|r| r.items().contains(id));
            let Some(item) = transcript.get(*id).filter(|_| drawn) else {
                return false;
            };
            match &item.body {
                ChatBody::Text { text, .. } => {
                    let cuts = self.cuts.entry(*id).or_default();
                    let had = cuts.len();
                    text_cuts(text, cuts);
                    cuts.len() == had
                }
                _ => true,
            }
        })
    }

    /// Measures an item's rows again. A row past a text's last one changes
    /// with it only by being there, which [`Self::sync_rows`] sees.
    fn remeasure(&self, id: u64) {
        // The newest items change most: look from the end.
        let mut end = None;
        for (ix, row) in self.rows.iter().enumerate().rev() {
            if row.items().contains(&id) {
                self.list.remeasure_items(ix..ix + 1);
                end = Some(ix);
            } else if end.is_some_and(|e| e > ix + 1) {
                break;
            }
        }
    }

    pub(super) fn text_laid_out(&mut self, key: &TextKey, cx: &mut Context<Self>) {
        match key {
            TextKey::Chunk(id, _) | TextKey::Detail(id) => self.remeasure(*id),
            TextKey::Ask => {}
        }
        cx.notify();
    }

    /// Brings the list in line with the transcript and what is open.
    pub(super) fn sync_rows(&mut self, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        let working = chat.working() && self.asks(cx) == 0;
        let (cuts, codes) = (&mut self.cuts, &mut self.codes);
        let rows = build_rows(RowInput {
            transcript: chat.transcript(),
            open: &self.open,
            open_groups: &self.open_groups,
            chunks: &mut |item| match &item.body {
                ChatBody::Text { text, .. } => {
                    let c = cuts.entry(item.id).or_default();
                    text_cuts(text, c);
                    c.len() + 1
                }
                _ => 1,
            },
            segments: &mut |item, open| match &item.body {
                ChatBody::Tool(t) if open => {
                    super::tools::code(codes, item.id, t, true).map_or(0, |c| c.body.segments())
                }
                ChatBody::Tool(t) => usize::from(Body::has_preview(t)),
                _ => 0,
            },
            sending: self.sending.len(),
            // What it waits for is asked below.
            working,
        });
        let Some((range, count)) = difference(&self.rows, &rows) else {
            return;
        };
        let top = self.list.logical_scroll_top();
        let anchor = (!self.list.is_following_tail())
            .then(|| moved_anchor(&self.rows, &rows, top))
            .flatten();
        self.list.splice(range, count);
        self.rows = rows;
        if let Some(a) = anchor
            && self.list.logical_scroll_top() != a
        {
            self.list.scroll_to(a);
        }
    }

    /// Whether the user opened an item.
    pub(super) fn is_open(&self, id: u64) -> bool {
        self.open.get(&id) == Some(&true)
    }

    /// How much of a tool call shows.
    pub(super) fn fold(&self, id: u64, t: &ChatTool) -> Fold {
        shown(t, self.open.get(&id).copied())
    }

    /// Whether anything shows under a tool call's line.
    pub(super) fn unfolded(&self, id: u64, t: &ChatTool) -> bool {
        match self.fold(id, t) {
            Fold::Nothing => false,
            Fold::Part => Body::has_preview(t),
            Fold::All => true,
        }
    }

    /// Opens or closes what is under an item.
    pub(super) fn toggle(&mut self, id: u64, cx: &mut Context<Self>) {
        let open = match self.chat.read(cx).transcript().get(id).map(|i| &i.body) {
            Some(ChatBody::Tool(t)) => self.unfolded(id, t),
            _ => self.is_open(id),
        };
        self.show(id, Some(!open), cx);
    }

    /// Shows all of an item (true), nothing of it (false), or what shows by
    /// itself (None).
    pub(super) fn show(&mut self, id: u64, open: Option<bool>, cx: &mut Context<Self>) {
        match open {
            Some(open) => self.open.insert(id, open),
            None => self.open.remove(&id),
        };
        self.hold_place(cx);
        self.sync_rows(cx);
        self.remeasure(id);
        cx.notify();
    }

    pub(super) fn toggle_group(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        let open = group_open(ids, &self.open_groups, &self.open);
        self.open_groups.extend(ids.iter().map(|id| (*id, !open)));
        self.hold_place(cx);
        self.sync_rows(cx);
        cx.notify();
    }

    /// What the user opens grows down from where it is, also at the end of
    /// the list. Following goes on once the end shows again.
    fn hold_place(&self, _: &mut Context<Self>) {
        self.list.pause_following_tail();
    }

    pub(super) fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(gpui::FollowMode::Tail);
        cx.notify();
    }

    /// Whether the end is out of sight.
    pub(super) fn scrolled_up(&self) -> bool {
        !self.list.is_following_tail()
            && self.list.max_offset_for_scrollbar().y > px(1.)
            && !self.list.is_scrolled_to_end().unwrap_or(false)
    }

    /// Side padding of the conversation's column.
    pub(super) fn pad(&self) -> f32 {
        if self.narrow() { 14. } else { 28. }
    }

    pub(super) fn narrow(&self) -> bool {
        self.width > px(0.) && self.width < px(560.)
    }

    pub(super) fn render_transcript(&mut self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let base = div().relative().flex_1().min_h_0().flex().flex_col();
        if self.rows.is_empty() {
            return base.child(self.render_empty(cx));
        }
        let view = cx.entity();
        let rows = list(self.list.clone(), move |ix, window, cx| {
            view.update(cx, |v, cx| v.render_row(ix, window, cx))
        })
        .size_full()
        .pt(px(16.))
        .pb(px(20.));
        let jump = self.scrolled_up();
        let loading =
            self.chat.read(cx).loading_older() && self.list.logical_scroll_top().item_ix < 3;
        base.child(rows)
            .child(Scrollbar::vertical(&self.list))
            .when(loading, |d| {
                d.child(
                    floating().top(px(8.)).child(
                        pill(&p)
                            .child(Spinner::new().xsmall().color(p.quiet))
                            .child("Loading older messages"),
                    ),
                )
            })
            .when(jump, |d| {
                let hover = p.muted;
                d.child(
                    floating().bottom(px(10.)).child(
                        pill(&p)
                            .id("chat-jump")
                            .debug_selector(|| "chat-jump".into())
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(|this, _, _, cx| this.jump_to_latest(cx)))
                            .child(icon(IconName::ArrowDown, 13., p.soft))
                            .child("Jump to latest"),
                    ),
                )
            })
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let chat = self.chat.read(cx);
        let center = div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .px(px(24.))
            .text_center()
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .text_color(p.quiet);
        let title = |s: &'static str| {
            div()
                .text_size(text::LG)
                .line_height(text::LG_LINE)
                .text_color(p.body)
                .child(s)
        };
        if let Some(e) = chat.error() {
            return center
                .debug_selector(|| "chat-failed".into())
                .child(title("Could not load the conversation"))
                .child(div().max_w(px(460.)).child(e.message.clone()))
                .child(
                    div()
                        .pt(px(8.))
                        .child(
                            button("chat-retry", "Try again")
                                .outline()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.chat.update(cx, |c, cx| c.retry(cx));
                                })),
                        ),
                );
        }
        if !chat.loaded() {
            return if chat.connected() {
                center.debug_selector(|| "chat-loading".into()).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(Spinner::new().small().color(p.quiet))
                        .child("Loading the conversation"),
                )
            } else {
                center
                    .child(title("Not connected"))
                    .child("The conversation shows once its host is back.")
            };
        }
        let (head, about) = if chat.state().read_only {
            (
                "Ask about this code",
                "The agent looks things up and answers. It changes nothing.",
            )
        } else {
            (
                "What should it do?",
                "@ mentions a file, / runs a command. Drop or paste files and images to attach them.",
            )
        };
        center
            .debug_selector(|| "chat-empty".into())
            .child(title(head))
            .child(div().max_w(px(420.)).child(about))
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        if row.kind == RowKind::Older {
            // On screen (or nearly): fetch what is before it.
            cx.defer_in(window, |this, _, cx| {
                this.chat.update(cx, |c, cx| c.load_older(cx));
            });
            return div().into_any_element();
        }
        let p = cx.palette().clone();
        let content = self.row_content(&row, window, cx);
        let mut el = div()
            .w_full()
            .min_w_0()
            .pt(px(f32::from(row.gap)))
            .child(content);
        // A rule per level of subagent, unbroken over the rows.
        for _ in 0..row.depth {
            el = div().w_full().min_w_0().pl(px(7.)).child(
                div()
                    .w_full()
                    .min_w_0()
                    .border_l_1()
                    .border_color(p.border_strong)
                    .pl(px(14.))
                    .child(el),
            );
        }
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(px(self.pad()))
            .child(div().w_full().min_w_0().max_w(px(COLUMN)).child(el))
            .into_any_element()
    }

    fn row_content(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &row.kind {
            RowKind::Sending(i) => {
                let input = self.sending.get(*i).map(|s| s.input.clone());
                return input
                    .map_or_else(div, |i| self.message(None, &i, Some("Sending"), cx))
                    .into_any_element();
            }
            RowKind::Working => return self.working_line(cx).into_any_element(),
            _ => {}
        }
        let id = row.items().first().copied().unwrap_or(0);
        let Some(item) = self.chat.read(cx).transcript().get(id).cloned() else {
            return div().into_any_element();
        };
        match (&row.kind, &item.body) {
            (RowKind::User(_), ChatBody::User { input, state }) => {
                let note = match state {
                    ChatDelivery::Waiting => Some("Taken at the next step"),
                    ChatDelivery::Lost => Some("Not delivered"),
                    ChatDelivery::Delivered => None,
                };
                self.message(Some(&item), input, note, cx)
                    .into_any_element()
            }
            (RowKind::Text { chunk, .. }, ChatBody::Text { text, .. }) => {
                let cuts = self.cuts.get(&id).map_or(&[][..], Vec::as_slice);
                let part = text_chunk(text, cuts, *chunk).trim_end().to_owned();
                self.markdown(TextKey::Chunk(id, *chunk), &part, cx)
                    .into_any_element()
            }
            (RowKind::Thinking(_), _) => self.thinking(&item, cx).into_any_element(),
            (RowKind::Group(ids), _) => {
                let ids = ids.clone();
                self.group_line(&ids, cx).into_any_element()
            }
            (RowKind::Tool(_), ChatBody::Tool(t)) => self.tool_line(id, t, cx).into_any_element(),
            (RowKind::Code { segment, .. }, ChatBody::Tool(t)) => {
                self.code_segment(id, t, *segment, window, cx)
            }
            (RowKind::Detail(_), ChatBody::Tool(t)) => self.detail(id, t, cx).into_any_element(),
            (RowKind::Notice(_), ChatBody::Notice(n)) => self.notice(id, n, cx).into_any_element(),
            (RowKind::Files(_), _) => self.files_changed(id, cx).into_any_element(),
            (
                RowKind::TurnEnd(_),
                ChatBody::TurnEnd {
                    outcome,
                    duration_ms,
                },
            ) => self
                .turn_end(id, *outcome, *duration_ms, cx)
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    /// An image where the message has it; a click opens it once it is on
    /// the host.
    fn message_image(
        &mut self,
        ix: usize,
        path: &str,
        sent: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let shown = if is_image_path(path) {
            self.image(path, cx)
        } else {
            Shown::Failed
        };
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        let base = div()
            .id(("image", ix))
            .debug_selector({
                let name = name.clone();
                move || format!("chat-image:{name}")
            })
            .max_w_full()
            .when(sent, |d| {
                let path = path.to_owned();
                d.cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ChatEvent::OpenFile {
                        path: path.clone(),
                        line: None,
                    })
                }))
            });
        match shown {
            Shown::Ready(pic) => base
                .role(gpui::Role::Image)
                .aria_label(name)
                .child(
                    img(pic.image)
                        .w(pic.size.width)
                        .h(pic.size.height)
                        .max_w_full()
                        .rounded(radius::MD)
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            Shown::Loading => base
                .w(px(160.))
                .h(px(100.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius::MD)
                .bg(p.hover_strong)
                .child(icon(IconName::FileImage, 16., p.faint))
                .into_any_element(),
            Shown::Failed => base.flex().child(file_chip(path, &p)).into_any_element(),
        }
    }

    /// The user's message, on the right.
    fn message(
        &mut self,
        item: Option<&ChatItem>,
        input: &ChatInput,
        note: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = cx.palette().clone();
        let id = item.map(|i| i.id);
        let lost = matches!(
            item.map(|i| &i.body),
            Some(ChatBody::User {
                state: ChatDelivery::Lost,
                ..
            })
        );
        let open = id.is_some_and(|id| self.is_open(id));
        let whole = input.text.trim();
        let short = shortened(whole);
        let shown = if open { whole } else { short.unwrap_or(whole) };
        let name =
            SharedString::from(id.map_or("chat-sending".into(), |i| format!("chat-user:{i}")));
        let copied = whole.to_owned();
        let again = input.clone();
        let (parts, rest) = pieces(shown, input.files.len());
        // What isn't in the part shown is not beside it either.
        let hidden: Vec<usize> = if shown.len() < whole.len() {
            let marked = image_marks(whole).into_iter().map(|m| m.1 - 1);
            marked.collect()
        } else {
            Vec::new()
        };
        let chips: Vec<Div> = rest
            .into_iter()
            .filter(|i| !hidden.contains(i))
            .map(|i| file_chip(&input.files[i], &p))
            .collect();
        let parts: Vec<AnyElement> = parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| match part {
                Piece::Text(t) => SelectableText::new(("text", i), t)
                    .selection_color(p.selection)
                    .into_any_element(),
                Piece::File(f) => self.message_image(i, &input.files[f], id.is_some(), cx),
            })
            .collect();
        let bubble = div()
            .min_w_0()
            .px(px(13.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(7.))
            .rounded(px(12.))
            .bg(p.muted)
            .when(note == Some("Sending"), |d| d.opacity(0.7))
            .text_size(px(BODY))
            .line_height(px(21.))
            .text_color(p.body)
            .children(parts)
            .when(!chips.is_empty(), |d| {
                d.child(div().flex().flex_wrap().gap(px(5.)).children(chips))
            })
            .when_some(id.filter(|_| short.is_some()), |d, id| {
                let label = if open { "Show less" } else { "Show all" };
                d.child(
                    small_link("more", label, cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx))),
                )
            });
        div()
            .id(name)
            .group("message")
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.))
            .child(
                div()
                    .max_w(gpui::relative(0.88))
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(4.))
                    .when(!copied.is_empty() && id.is_some(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .pt(px(6.))
                                .invisible()
                                .group_hover("message", |s| s.visible())
                                .child(copy_button("copy", "Copy message", cx, move |_| {
                                    copied.clone()
                                })),
                        )
                    })
                    .child(bubble),
            )
            .when_some(note, |d, note| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pr(px(4.))
                        .text_size(text::XXS)
                        .line_height(text::XXS_LINE)
                        .text_color(if lost { p.status_err_text } else { p.faint })
                        .child(note)
                        .when(lost, |d| {
                            d.child(
                                small_link("again", "Send again", cx)
                                    .text_size(text::XXS)
                                    .line_height(text::XXS_LINE)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.send(again.clone(), Vec::new(), w, cx);
                                    })),
                            )
                        }),
                )
            })
            .into_div()
    }

    fn thinking(&mut self, item: &ChatItem, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let ChatBody::Thinking {
            text: thought,
            streaming,
            duration_ms,
        } = &item.body
        else {
            return div();
        };
        let id = item.id;
        let some = !thought.trim().is_empty();
        let open = some && self.is_open(id);
        let label = match (streaming, duration_ms) {
            (true, _) => "Thinking".to_owned(),
            (false, Some(ms)) if *ms >= 1000 => format!("Thought for {}", took(*ms)),
            _ => "Thought".to_owned(),
        };
        let head = super::tools::line(("chat-thinking", id), some, open, cx)
            .debug_selector(move || format!("chat-thinking:{id}"))
            .text_size(text::XS)
            .child(icon(IconName::Brain, 14., p.faint).flex_none())
            .child(div().text_color(p.faint).child(label))
            .when(some, |d| {
                d.child(div().flex_1())
                    .child(super::tools::chevron(open, &p))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx)))
            });
        let mut out = div().w_full().child(head);
        if open {
            let thought = thought.trim().to_owned();
            let body = self
                .markdown(TextKey::Detail(id), &thought, cx)
                .text_size(text::SM)
                .text_color(p.quiet);
            out = out.child(
                div()
                    .mt(px(4.))
                    .ml(px(7.))
                    .pl(px(14.))
                    .border_l_1()
                    .border_color(p.border_strong)
                    .child(body),
            );
        }
        out
    }

    fn working_line(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette();
        let state = self.chat.read(cx).state();
        let base = div()
            .debug_selector(|| "chat-working".into())
            .h(px(24.))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(text::SM)
            .text_color(p.quiet);
        let what = state.activity.clone().unwrap_or_else(|| "Working".into());
        let since = state.turn_started_ms.unwrap_or_else(now_ms);
        let ran = now_ms().saturating_sub(since);
        // Not a spinner: it would draw the conversation on every frame for
        // as long as the agent works. The shimmer doesn't.
        base.child(crate::views::chrome::status_dot(
            crate::views::chrome::DotKind::Run,
            7.,
            cx,
        ))
        .child(shimmer(what, p.body, p.quiet, p.background))
        .when(ran >= 1000, |d| {
            d.child(div().text_color(p.faint).child(took(ran)))
        })
    }

    fn turn_end(
        &self,
        id: u64,
        outcome: ChatOutcome,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = cx.palette();
        let (label, color) = match outcome {
            ChatOutcome::Completed => (format!("Took {}", took(duration_ms)), p.faint),
            ChatOutcome::Interrupted => ("Stopped".to_owned(), p.quiet),
            ChatOutcome::Failed => ("Ended with an error".to_owned(), p.status_err_text),
        };
        let said = !turn_text(self.chat.read(cx).transcript(), id).is_empty();
        let chat = self.chat.clone();
        div()
            .id(("chat-turn", id))
            .h(px(24.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(text::XS)
            .text_color(color)
            .when(outcome == ChatOutcome::Interrupted, |d| {
                d.child(icon(IconName::Square, 11., p.quiet))
            })
            .child(label)
            .when(said, |d| {
                d.child(copy_button("copy-turn", "Copy answer", cx, move |cx| {
                    turn_text(chat.read(cx).transcript(), id)
                }))
            })
            .into_div()
    }

    fn notice(&self, id: u64, n: &ChatNotice, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let words = |color| {
            SelectableText::new(("chat-notice", id), n.text.clone())
                .selection_color(p.selection)
                .text_style(TextStyleRefinement {
                    color: Some(color),
                    ..TextStyleRefinement::default()
                })
        };
        let (name, tint) = match n.kind {
            ChatNoticeKind::Info => {
                return div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .child(
                        div()
                            .flex_none()
                            .pt(px(3.))
                            .child(icon(IconName::Info, 14., p.faint)),
                    )
                    .child(div().min_w_0().flex_1().child(words(p.quiet)));
            }
            ChatNoticeKind::Compacted => {
                let rule = || div().flex_1().h(px(1.)).bg(p.border);
                return div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .child(rule())
                    .child(div().min_w_0().text_center().child(words(p.faint)))
                    .child(rule());
            }
            ChatNoticeKind::RateLimit => (IconName::Gauge, p.status_wait),
            ChatNoticeKind::SignedOut => (IconName::LogIn, p.status_wait),
            ChatNoticeKind::Error => (IconName::CircleAlert, p.destructive),
        };
        div()
            .debug_selector(move || format!("chat-notice:{id}"))
            .px(px(13.))
            .py(px(10.))
            .flex()
            .items_start()
            .gap(px(10.))
            .rounded(radius::LG)
            .border_1()
            .border_color(tint.opacity(0.35))
            .bg(tint.opacity(0.07))
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .child(div().flex_none().pt(px(3.)).child(icon(name, 14., tint)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(9.))
                    .child(div().w_full().child(words(p.body)))
                    .when(n.kind == ChatNoticeKind::SignedOut, |d| {
                        d.child(
                            button("chat-sign-in", "Sign in with Claude in a terminal")
                                .debug_selector(|| "chat-sign-in".into())
                                .primary()
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ChatEvent::SignIn))),
                        )
                    }),
            )
    }

    /// The whole conversation held, as Markdown.
    pub fn conversation_text(&self, cx: &gpui::App) -> String {
        conversation(self.chat.read(cx).transcript(), &self.info.cwd)
    }

    /// Messages on their way whose item has come are done with.
    fn settle_sending(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.sending.len();
        if had == 0 {
            return false;
        }
        let transcript = self.chat.read(cx).transcript();
        let mut came: HashMap<&str, usize> = HashMap::new();
        let since = self.sending.iter().map(|s| s.after).min().unwrap_or(0);
        for i in transcript.items().rev().take_while(|i| i.id > since) {
            if let ChatBody::User { input, .. } = &i.body {
                *came.entry(input.text.trim()).or_default() += 1;
            }
        }
        self.sending
            .retain(|s| match came.get_mut(s.input.text.trim()) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            });
        self.sending.len() != had
    }

    /// The step a running subagent is at, or how many it took.
    pub(super) fn agent_progress(
        &self,
        call: &str,
        cx: &gpui::App,
    ) -> (usize, Option<Rc<ChatItem>>) {
        let mut n = 0;
        let mut last = None;
        for i in self.chat.read(cx).transcript().items() {
            if i.parent.as_deref() != Some(call) {
                continue;
            }
            if let ChatBody::Tool(t) = &i.body
                && !matches!(t.detail, ChatToolDetail::Todos(_))
            {
                n += 1;
                last = Some(i);
            }
        }
        (n, last.map(|i| Rc::new(i.clone())))
    }
}

/// The start of a long message, None when it is short.
fn shortened(text: &str) -> Option<&str> {
    let lines = text
        .match_indices('\n')
        .nth(MESSAGE_LINES - 1)
        .map(|(i, _)| i);
    let chars = text.char_indices().nth(MESSAGE_CHARS).map(|(i, _)| i);
    let end = lines.into_iter().chain(chars).min()?;
    Some(text[..end].trim_end())
}

/// A file that goes with a message, by its name.
fn file_chip(path: &str, p: &crate::theme::Palette) -> Div {
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    div()
        .h(px(22.))
        .max_w(px(240.))
        .px(px(7.))
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded(radius::SM)
        .bg(p.hover_strong)
        .text_size(text::XS)
        .text_color(p.soft)
        .child(icon(
            if is_image_path(path) {
                IconName::FileImage
            } else {
                IconName::FileText
            },
            12.,
            p.quiet,
        ))
        .child(div().min_w_0().truncate().child(name))
}

/// A row floating over the transcript.
fn floating() -> Div {
    div().absolute().left_0().right_0().flex().justify_center()
}

fn pill(p: &crate::theme::Palette) -> Div {
    div()
        .h(px(28.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .border_1()
        .border_color(p.border_strong)
        .bg(p.popover)
        .shadow_md()
        .text_size(text::XS)
        .text_color(p.soft)
}

/// Lets the branches of a row have one type.
trait IntoDiv {
    fn into_div(self) -> Div;
}

impl<E: IntoElement> IntoDiv for E {
    fn into_div(self) -> Div {
        div().w_full().child(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: RowKind, gap: u16) -> Row {
        Row {
            kind,
            depth: 0,
            gap,
        }
    }

    fn at(item_ix: usize, offset: f32) -> ListOffset {
        ListOffset {
            item_ix,
            offset_in_item: px(offset),
        }
    }

    #[test]
    fn only_what_differs_is_replaced() {
        let r = |id| row(RowKind::User(id), 0);
        let old = [r(1), r(2), r(3)];
        assert_eq!(difference(&old, &old), None);
        assert_eq!(difference(&old, &[r(1), r(2), r(3), r(4)]), Some((3..3, 1)));
        assert_eq!(difference(&old, &[r(1), r(9), r(8), r(3)]), Some((1..2, 2)));
        assert_eq!(difference(&old, &[r(3)]), Some((0..2, 0)));
        assert_eq!(difference(&[], &[r(1)]), Some((0..0, 1)));
        // A repeat isn't counted from both ends.
        assert_eq!(difference(&[r(1)], &[r(1), r(1)]), Some((1..1, 1)));
    }

    #[test]
    fn the_row_being_read_stays_put() {
        let old = [
            row(RowKind::Older, 0),
            row(RowKind::Group(vec![5, 6]), 8),
            row(RowKind::User(7), 28),
        ];
        let new = [
            row(RowKind::Older, 0),
            row(RowKind::User(1), 8),
            row(RowKind::Group(vec![4, 5, 6]), 18),
            row(RowKind::User(7), 28),
        ];
        assert_eq!(moved_anchor(&old, &new, at(2, 5.)), Some(at(3, 5.)));
        // Its space above grew by 10; it also took another call in.
        assert_eq!(moved_anchor(&old, &new, at(1, 5.)), Some(at(2, 15.)));
        assert_eq!(moved_anchor(&old, &new, at(0, 0.)), Some(at(2, 10.)));
        assert_eq!(moved_anchor(&old, &new, at(3, 0.)), None);
        // Output that closed: its call's line, not as far down as it was.
        let code = row(RowKind::Code { id: 5, segment: 0 }, 4);
        assert_eq!(moved_anchor(&[code], &new, at(0, 90.)), Some(at(2, 0.)));
    }

    #[test]
    fn long_messages_are_shortened() {
        assert_eq!(shortened("a\nb"), None);
        let long = "x\n".repeat(20);
        assert_eq!(shortened(&long).unwrap().lines().count(), MESSAGE_LINES);
        assert_eq!(
            shortened(&"é".repeat(2000)).unwrap().chars().count(),
            MESSAGE_CHARS
        );
    }
}
