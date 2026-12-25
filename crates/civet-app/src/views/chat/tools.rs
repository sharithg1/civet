//! Tool calls in the transcript: a line that says what is done, and under
//! it the output, the diff, the file, the answers…

use std::collections::HashMap;
use std::sync::Arc;

use civet_proto::{
    ChatBody, ChatQuestion, ChatTodo, ChatTodoState, ChatTool, ChatToolDetail, ChatToolState,
};
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Div, ElementId, Pixels, Stateful, Task, Window, div, px};
use gpui_base::SelectableText;

use super::markdown::TextKey;
use super::parts::{copy_button, small_link};
use super::{ChatEvent, ChatView};
use crate::logic::chat::body::command_apart;
use crate::logic::chat::rows::group_open;
use crate::logic::chat::words::{LineCounts, answers, group_label, is_over, took, tool_label};
use crate::logic::chat::{Body, Fold, Line, LineKind};
use crate::logic::highlight::{HighlightLines, highlight};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};
use crate::views::chrome::{IconName, icon};
use crate::views::highlighted_text::mono_advance;

/// The height of a line of code, px.
const LINE: f32 = 18.;

/// The code under a tool call, highlighted once it was on screen.
pub struct Code {
    pub body: Body,
    /// The item changed since it was made.
    pub stale: bool,
    old: Option<Arc<HighlightLines>>,
    new: Option<Arc<HighlightLines>>,
    asked: bool,
    task: Option<Task<()>>,
}

impl Code {
    pub fn new(body: Body) -> Self {
        Self {
            body,
            stale: false,
            old: None,
            new: None,
            asked: false,
            task: None,
        }
    }

    /// Forgets the colours (the theme changed).
    pub fn recolour(&mut self) {
        (self.asked, self.task) = (false, None);
    }

    fn runs(&self, line: &Line) -> Option<&crate::logic::highlight::HighlightLine> {
        let side = match line.kind {
            LineKind::Gap => return None,
            LineKind::Del => &self.old,
            _ => &self.new,
        };
        side.as_ref()?.get(line.row)
    }
}

/// Code by item, open or closed.
pub type Codes = HashMap<(u64, bool), Code>;

/// Lines added and taken away, by item.
pub type Counts = HashMap<u64, LineCounts>;

/// The lines `tool` adds and takes away, compared once.
pub fn line_counts(known: &mut Counts, id: u64, tool: &ChatTool) -> LineCounts {
    let edits = matches!(
        tool.detail,
        ChatToolDetail::Edit { .. } | ChatToolDetail::Write { .. }
    );
    if !edits {
        return None;
    }
    *known
        .entry(id)
        .or_insert_with(|| Body::of(tool, false)?.counts)
}

/// The code under `tool`, made again if the item changed.
pub fn code<'a>(codes: &'a mut Codes, id: u64, tool: &ChatTool, open: bool) -> Option<&'a Code> {
    let key = (id, open);
    if codes.get(&key).is_none_or(|c| c.stale) {
        match Body::of(tool, open) {
            Some(body) => match codes.get_mut(&key) {
                // Only its state changed: the colours stay.
                Some(c) if c.body == body => c.stale = false,
                _ => {
                    codes.insert(key, Code::new(body));
                }
            },
            None => {
                codes.remove(&key);
            }
        }
    }
    codes.get(&key)
}

/// A line of the transcript that says what the agent does.
pub fn line(id: impl Into<ElementId>, clicks: bool, open: bool, cx: &App) -> Stateful<Div> {
    let p = cx.palette();
    let hover = p.hover;
    div()
        .id(id)
        .min_h(px(26.))
        .mx(px(-6.))
        .px(px(6.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(radius::SM)
        .text_size(text::SM)
        .line_height(text::SM_LINE)
        .when(clicks, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .aria_expanded(open)
        })
}

pub fn chevron(open: bool, p: &Palette) -> gpui_component::Icon {
    let name = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    icon(name, 12., p.faint).flex_none()
}

pub fn tool_icon(detail: &ChatToolDetail) -> IconName {
    match detail {
        ChatToolDetail::Command { .. } => IconName::SquareTerminal,
        ChatToolDetail::Read { .. } => IconName::FileText,
        ChatToolDetail::Search { .. } => IconName::Search,
        ChatToolDetail::Edit { .. } => IconName::FilePen,
        ChatToolDetail::Write { .. } => IconName::FilePlus,
        ChatToolDetail::Web { .. } => IconName::Globe,
        ChatToolDetail::Todos(_) => IconName::ListTodo,
        ChatToolDetail::Agent { .. } => IconName::Bot,
        ChatToolDetail::Question(_) => IconName::CircleQuestionMark,
        ChatToolDetail::Plan { .. } => IconName::Map,
        ChatToolDetail::Other { .. } => IconName::Plug,
    }
}

/// Whether a click shows more of it.
fn opens(tool: &ChatTool) -> bool {
    let out = tool.output.as_ref().is_some_and(|o| !o.text.is_empty());
    match &tool.detail {
        ChatToolDetail::Command {
            command,
            description,
            ..
        } => out || command_apart(command, description.as_deref()),
        ChatToolDetail::Read { .. }
        | ChatToolDetail::Search { .. }
        | ChatToolDetail::Web { .. } => out,
        ChatToolDetail::Edit { .. } | ChatToolDetail::Write { .. } => Body::has_preview(tool),
        ChatToolDetail::Todos(_) | ChatToolDetail::Agent { .. } | ChatToolDetail::Other { .. } => {
            true
        }
        ChatToolDetail::Question(_) | ChatToolDetail::Plan { .. } => false,
    }
}

/// `+12 −3`.
pub fn counts((add, del): (usize, usize), p: &Palette) -> Div {
    div()
        .flex_none()
        .flex()
        .gap(px(6.))
        .font_family(MONO_FONT)
        .text_size(text::XXS)
        .when(add > 0, |d| {
            d.child(div().text_color(p.status_ok).child(format!("+{add}")))
        })
        .when(del > 0, |d| {
            d.child(
                div()
                    .text_color(p.status_err_text)
                    .child(format!("\u{2212}{del}")),
            )
        })
}

/// One line of code: its number, a diff's sign, the text (which wraps).
fn code_line(
    code: &Code,
    ix: usize,
    order: u64,
    digits: usize,
    advance: Pixels,
    signs: bool,
    p: &Palette,
) -> Div {
    let l = &code.body.lines[ix];
    let row = div().w_full().flex().px(px(12.)).min_h(px(LINE));
    if l.kind == LineKind::Gap {
        let said = if l.text.is_empty() {
            "\u{22ef}".into()
        } else {
            l.text.clone()
        };
        return row.text_color(p.faint).child(said);
    }
    let (bg, sign, tint) = match l.kind {
        LineKind::Add => (Some(p.status_ok.opacity(0.12)), "+", p.status_ok),
        LineKind::Del => (Some(p.destructive.opacity(0.12)), "\u{2212}", p.destructive),
        LineKind::Command => (None, if l.row == 0 { "$" } else { "" }, p.faint),
        _ => (None, "", p.faint),
    };
    let line = if l.text.is_empty() { " " } else { &l.text };
    let runs = code.runs(l).into_iter().flatten().filter(|(r, _)| {
        r.end <= line.len() && line.is_char_boundary(r.start) && line.is_char_boundary(r.end)
    });
    row.when_some(bg, |d, bg| d.bg(bg))
        .when(digits > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .w(advance * digits as f32)
                    .mr(px(10.))
                    .text_right()
                    .text_color(p.faint)
                    .children(l.no.map(|n| n.to_string())),
            )
        })
        .when(signs, |d| {
            d.child(
                div()
                    .flex_none()
                    .w(advance)
                    .mr(px(8.))
                    .text_color(tint)
                    .child(sign),
            )
        })
        .child(
            div().min_w_0().flex_1().child(
                SelectableText::new(("line", ix), line.to_owned())
                    .highlights(runs.cloned())
                    .document_order(order + ix as u64)
                    .selection_color(p.selection),
            ),
        )
}

/// Lines `range` of `code`.
pub fn code_lines(
    code: &Code,
    range: std::ops::Range<usize>,
    order: u64,
    window: &Window,
    p: &Palette,
) -> Div {
    let digits = code
        .body
        .lines
        .iter()
        .filter_map(|l| l.no)
        .max()
        .map_or(0, |n| n.to_string().len());
    let advance = mono_advance(text::XS, window);
    let signs = code
        .body
        .lines
        .iter()
        .any(|l| matches!(l.kind, LineKind::Add | LineKind::Del | LineKind::Command));
    div()
        .w_full()
        .min_w_0()
        .font_family(MONO_FONT)
        .text_size(text::XS)
        .line_height(px(LINE))
        .text_color(p.soft)
        .children(range.map(|ix| code_line(code, ix, order, digits, advance, signs, p)))
}

/// Colours `code` in the background; `set` finds it again.
pub fn colour(
    code: &mut Code,
    cx: &mut Context<ChatView>,
    set: impl Fn(&mut ChatView) -> Option<&mut Code> + 'static,
) {
    let Some(lang) = code.body.lang.filter(|_| !code.asked) else {
        return;
    };
    code.asked = true;
    let syntax = cx.palette().syntax;
    let (old, new) = (code.body.old.clone(), code.body.new.clone());
    let work = cx.background_executor().spawn(async move {
        let side = |t: &str| {
            (!t.is_empty())
                .then(|| highlight(t, lang, &syntax))
                .flatten()
                .map(Arc::new)
        };
        (side(&old), side(&new))
    });
    code.task = Some(cx.spawn(async move |this, cx| {
        let (old, new) = work.await;
        let _ = this.update(cx, |this, cx| {
            if let Some(c) = set(this) {
                (c.old, c.new) = (old, new);
                cx.notify();
            }
        });
    }));
}

impl ChatView {
    pub(super) fn tool_line(&mut self, id: u64, t: &ChatTool, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let mut label = tool_label(t, &self.info.cwd);
        let (opens, open) = (opens(t), self.unfolded(id, t));
        let all = self.fold(id, t) == Fold::All;
        let done = t.state == ChatToolState::Done;
        // Its words say what it did; the command is under them.
        if done
            && let ChatToolDetail::Command {
                description: Some(d),
                ..
            } = &t.detail
            && !d.is_empty()
        {
            label.target = None;
        }
        let bad = matches!(t.state, ChatToolState::Failed);
        let status = match t.state {
            ChatToolState::Failed => Some(("Failed", p.status_err_text)),
            ChatToolState::Denied if !matches!(t.detail, ChatToolDetail::Plan { .. }) => {
                Some(("Denied", p.quiet))
            }
            ChatToolState::Interrupted => Some(("Stopped", p.quiet)),
            ChatToolState::Asking => Some(("Waiting for you", p.status_wait)),
            ChatToolState::Done if open => Some(("Done", p.faint)),
            _ => None,
        };
        let tint = match t.state {
            ChatToolState::Failed => p.status_err_text,
            ChatToolState::Asking => p.status_wait,
            ChatToolState::Running | ChatToolState::Preparing => p.status_run,
            _ => p.faint,
        };
        let changed = line_counts(&mut self.counts, id, t);
        let mut note = label.note.clone();
        let mut now = None;
        if let ChatToolDetail::Agent { .. } = &t.detail {
            let (steps, last) = self.agent_progress(&t.call, cx);
            if steps > 0 {
                let n = format!("{steps} step{}", if steps == 1 { "" } else { "s" });
                note = Some(match note {
                    Some(k) => format!("{k} \u{b7} {n}"),
                    None => n,
                });
            }
            if !is_over(t.state)
                && !open
                && let Some(ChatBody::Tool(t)) = last.as_deref().map(|i| &i.body)
            {
                let l = tool_label(t, &self.info.cwd);
                now = Some(match l.target {
                    Some(target) => format!("{} {target}", l.text),
                    None => l.text,
                });
            }
        }
        let file = label.file.clone();
        let link = p.link;
        let head = line(("chat-tool", id), opens, open, cx)
            .debug_selector(move || format!("chat-tool:{id}"))
            .when(opens, |d| {
                d.on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx)))
            })
            .child(icon(tool_icon(&t.detail), 14., tint).flex_none())
            .child(
                div()
                    .when(label.target.is_some(), |d| {
                        d.flex_shrink_0().max_w(gpui::relative(0.6))
                    })
                    .min_w_0()
                    .truncate()
                    // Under the agent's words, unless it needs a look.
                    .text_color(if done && !open { p.quiet } else { p.soft })
                    .child(label.text),
            )
            .when_some(label.target, |d, target| {
                d.child(
                    div()
                        .id("target")
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(text::XS)
                        .text_color(if done { p.faint } else { p.quiet })
                        .when_some(file, |d, (path, line)| {
                            d.debug_selector(move || format!("chat-file:{id}"))
                                .cursor_pointer()
                                .hover(move |s| s.text_color(link).underline())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ChatEvent::OpenFile {
                                        path: path.clone(),
                                        line,
                                    });
                                }))
                        })
                        .child(target),
                )
            })
            .when_some(note, |d, n| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(text::XS)
                        .text_color(p.faint)
                        .child(n),
                )
            })
            .when_some(changed, |d, c| d.child(counts(c, &p)))
            .child(div().flex_1())
            .when_some(status, |d, (s, color)| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(text::XS)
                        .text_color(color)
                        .child(s),
                )
            })
            .when_some(t.duration_ms.filter(|ms| *ms >= 1000), |d, ms| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(text::XS)
                        .text_color(p.faint)
                        .child(took(ms)),
                )
            })
            .when(opens, |d| d.child(chevron(open, &p)));
        // Not where the output shows anyway; a change's never does.
        let edits = matches!(
            t.detail,
            ChatToolDetail::Edit { .. } | ChatToolDetail::Write { .. }
        );
        let command = matches!(t.detail, ChatToolDetail::Command { .. });
        let lines = if all { usize::MAX } else { 3 };
        let why = (bad && (edits || !all) && !(command && open))
            .then_some(t.output.as_ref())
            .flatten()
            .map(|o| {
                o.text
                    .trim()
                    .lines()
                    .take(lines)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|w| !w.is_empty());
        let under = |d: Div| d.pl(px(22.)).text_size(text::XS).line_height(text::XS_LINE);
        div()
            .w_full()
            .child(head)
            .when_some(why, |d, why| {
                d.child(
                    under(div()).text_color(p.status_err_text).child(
                        SelectableText::new(("chat-why", id), why).selection_color(p.selection),
                    ),
                )
            })
            .when_some(now, |d, now| {
                d.child(under(div()).truncate().text_color(p.faint).child(now))
            })
    }

    pub(super) fn group_line(&mut self, ids: &[u64], cx: &mut Context<Self>) -> Stateful<Div> {
        let p = cx.palette().clone();
        let transcript = self.chat.read(cx).transcript();
        let tools: Vec<&ChatTool> = ids
            .iter()
            .filter_map(|id| match &transcript.get(*id)?.body {
                ChatBody::Tool(t) => Some(t),
                _ => None,
            })
            .collect();
        let busy = tools.iter().any(|t| !is_over(t.state));
        let looks = tools.iter().all(|t| {
            matches!(
                t.detail,
                ChatToolDetail::Read { .. }
                    | ChatToolDetail::Search { .. }
                    | ChatToolDetail::Web { .. }
            )
        });
        let ran: u64 = tools.iter().filter_map(|t| t.duration_ms).sum();
        let label = group_label(tools.iter().copied());
        // While it goes on: what it is at.
        let now = tools
            .last()
            .filter(|_| busy)
            .and_then(|t| tool_label(t, &self.info.cwd).target);
        let open = group_open(ids, &self.open_groups, &self.open);
        let known = &mut self.counts;
        let changed = ids
            .iter()
            .filter_map(|id| match &transcript.get(*id)?.body {
                ChatBody::Tool(t) => line_counts(known, *id, t),
                _ => None,
            })
            .reduce(|a, b| (a.0 + b.0, a.1 + b.1));
        let first = ids.first().copied().unwrap_or(0);
        let ids = ids.to_vec();
        line(("chat-group", first), true, open, cx)
            .debug_selector(move || format!("chat-group:{first}"))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&ids, cx)))
            .child(
                icon(
                    if looks {
                        IconName::Search
                    } else {
                        IconName::Layers
                    },
                    14.,
                    if busy { p.status_run } else { p.faint },
                )
                .flex_none(),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(if open { p.soft } else { p.quiet })
                    .child(label),
            )
            .when_some(now, |d, now| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .child(now),
                )
            })
            .when_some(changed, |d, c| d.child(counts(c, &p)))
            .child(div().flex_1())
            .when(ran >= 1000 && !busy, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(text::XS)
                        .text_color(p.faint)
                        .child(took(ran)),
                )
            })
            .child(chevron(open, &p))
    }

    pub(super) fn code_segment(
        &mut self,
        id: u64,
        t: &ChatTool,
        segment: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.fold(id, t) == Fold::All;
        if code(&mut self.codes, id, t, open).is_none() {
            return div().into_any_element();
        }
        let code = self.codes.get_mut(&(id, open)).expect("just made");
        colour(code, cx, move |v| v.codes.get_mut(&(id, open)));
        let code = &self.codes[&(id, open)];
        let p = cx.palette().clone();
        let total = code.body.lines.len();
        let preview = code.body.preview();
        let short = preview.len() == total;
        let (range, last) = if open {
            (
                code.body.segment(segment),
                segment + 1 == code.body.segments(),
            )
        } else {
            (preview, true)
        };
        let first = segment == 0;
        let tail = range.start > 0 && !open;
        let more = (!open && !short).then(|| format!("Show all {total} lines"));
        let less = (open && last && total > 20).then(|| "Show less".to_owned());
        let link = more.or(less).map(|label| {
            div()
                .px(px(12.))
                .pt(px(if tail { 0. } else { 4. }))
                .pb(px(if tail { 4. } else { 0. }))
                .child(
                    small_link("more", label, cx)
                        .debug_selector(move || format!("chat-more:{id}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show(id, (!open).then_some(true), cx)
                        })),
                )
        });
        let chat = self.chat.clone();
        let order = (id << 20) | (1 << 19);
        div()
            .id(("chat-code", id))
            .debug_selector(move || format!("chat-code:{id}:{segment}"))
            .group("code")
            .relative()
            .w_full()
            .min_w_0()
            .border_color(p.border)
            .bg(p.chrome)
            .border_l_1()
            .border_r_1()
            .when(first, |d| d.border_t_1().rounded_t(radius::MD).pt(px(6.)))
            .when(last, |d| d.border_b_1().rounded_b(radius::MD).pb(px(6.)))
            .map(|d| match (link, tail) {
                // Output shows its end: what is missing is above it.
                (Some(l), true) => d.child(l).child(code_lines(code, range, order, window, &p)),
                (l, _) => d
                    .child(code_lines(code, range, order, window, &p))
                    .children(l),
            })
            .when(first, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(3.))
                        .right(px(3.))
                        .rounded(radius::SM)
                        .bg(p.chrome)
                        .invisible()
                        .group_hover("code", |s| s.visible())
                        .child(copy_button("copy", "Copy", cx, move |cx| {
                            match chat.read(cx).transcript().get(id).map(|i| &i.body) {
                                Some(ChatBody::Tool(t)) => {
                                    // A command's output, without the command.
                                    let all = !matches!(t.detail, ChatToolDetail::Command { .. });
                                    Body::of(t, all).map_or_else(String::new, |b| b.text())
                                }
                                _ => String::new(),
                            }
                        })),
                )
            })
            .into_any_element()
    }

    /// What is under a tool call besides code.
    pub(super) fn detail(&mut self, id: u64, t: &ChatTool, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let out = t.output.as_ref().map(|o| o.text.trim()).unwrap_or_default();
        match &t.detail {
            ChatToolDetail::Question(questions) => div()
                .pl(px(22.))
                .child(answered(id, questions, out, t.state, &p)),
            ChatToolDetail::Plan { plan } => {
                let plan = plan.trim().to_owned();
                div()
                    .w_full()
                    .px(px(16.))
                    .py(px(12.))
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(p.border)
                    .child(self.markdown(TextKey::Detail(id), &plan, cx))
            }
            ChatToolDetail::Todos(todos) => div().pl(px(22.)).child(todo_list(todos, &p)),
            _ => {
                let out = out.to_owned();
                div()
                    .w_full()
                    .child(self.markdown(TextKey::Detail(id), &out, cx))
            }
        }
    }
}

/// The questions, and what the user said.
fn answered(
    id: u64,
    questions: &[ChatQuestion],
    out: &str,
    state: ChatToolState,
    p: &Palette,
) -> Div {
    let said = answers(questions, out);
    let list = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .text_size(text::SM)
        .line_height(text::SM_LINE);
    // Not in the form expected: as it is.
    if said.iter().all(Option::is_none) && state == ChatToolState::Done && !out.is_empty() {
        return list.text_color(p.quiet).child(
            SelectableText::new(("chat-answer", id), out.to_owned()).selection_color(p.selection),
        );
    }
    list.children(questions.iter().zip(said).enumerate().map(|(i, (q, a))| {
        div()
            .id(i)
            .flex()
            .flex_col()
            .child(div().text_color(p.quiet).child(
                SelectableText::new("question", q.question.clone()).selection_color(p.selection),
            ))
            .child(match a {
                Some(a) => div()
                    .text_color(p.body)
                    .child(SelectableText::new("answer", a).selection_color(p.selection)),
                None => div().text_color(p.faint).child("Not answered"),
            })
    }))
}

/// A to-do list.
pub fn todo_list(todos: &[ChatTodo], p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .text_size(text::SM)
        .line_height(text::SM_LINE)
        .children(todos.iter().map(|t| {
            let (name, tint, words) = match t.state {
                ChatTodoState::Done => (IconName::CircleCheck, p.status_ok, p.quiet),
                ChatTodoState::Active => (IconName::CircleDot, p.status_run, p.body),
                ChatTodoState::Pending => (IconName::Circle, p.dim, p.soft),
            };
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(div().flex_none().pt(px(3.)).child(icon(name, 14., tint)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_color(words)
                        .child(t.text.clone()),
                )
        }))
}
