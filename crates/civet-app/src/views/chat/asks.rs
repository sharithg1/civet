//! What waits for the user, above the composer: may a tool run, questions,
//! is a plan right. The first of several shows. ⌘↩ says yes and esc no,
//! also while the composer has the keyboard; ↩ in the composer never
//! answers anything, and neither key does in the moment something appears.

use std::collections::BTreeSet;
use std::time::Duration;

use civet_proto::{ChatAnswer, ChatAsk, ChatAskKind, ChatQuestion, ChatToolDetail, ChatToolState};
use gpui::prelude::*;
use gpui::{Context, Div, Entity, ScrollHandle, SharedString, Subscription, Window, div, px};
use gpui_component::Disableable as _;
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::scroll::Scrollbar;

use super::markdown::TextKey;
use super::parts::{button, quiet_button, small_link};
use super::tools::{Code, code_lines, colour, todo_list};
use super::{ChatEvent, ChatView};
use crate::logic::chat::Body;
use crate::logic::chat::words::detail_label;
use crate::theme::{ActivePalette as _, ButtonDisabledExt as _, MONO_FONT, Palette, radius, text};
use crate::views::chrome::{DotKind, IconName, icon, status_dot};

/// Keys typed for something else don't answer what just appeared.
const SETTLE: Duration = Duration::from_millis(500);

/// Lines of a change drawn until all are asked for: they are drawn on every
/// frame, unlike the transcript's.
const LINES: usize = 200;

/// Modes a plan starts in ([`civet_proto::ChatOption::value`]).
const MODE_ASK: &str = "default";
const MODE_EDIT: &str = "acceptEdits";

/// What the user picked for one question.
struct Picked {
    options: BTreeSet<usize>,
    /// Their own words count.
    own: bool,
    words: Entity<InputState>,
}

/// The ask on screen.
pub struct AskState {
    pub ask: ChatAsk,
    since: std::time::Instant,
    /// The answer is on its way.
    busy: bool,
    /// The field for what to do instead is open.
    pub denying: bool,
    note: Entity<TextareaState>,
    picked: Vec<Picked>,
    code: Option<Code>,
    /// All of [`Self::code`] shows.
    whole: bool,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl ChatView {
    /// How many asks wait.
    pub(super) fn asks(&self, cx: &gpui::App) -> usize {
        let pending = &self.chat.read(cx).state().pending;
        pending
            .iter()
            .filter(|a| !self.answered.contains(&a.id))
            .count()
    }

    /// Shows the first ask that waits.
    pub(super) fn sync_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.chat.read(cx).state().pending.clone();
        self.answered
            .retain(|id| pending.iter().any(|a| a.id == *id));
        let first = pending.into_iter().find(|a| !self.answered.contains(&a.id));
        if self.ask.as_ref().map(|a| &a.ask) == first.as_ref() {
            return;
        }
        let had_focus = self.ask.as_ref().is_some_and(|a| a.has_focus(window, cx));
        self.texts.remove(&TextKey::Ask);
        self.ask = first.map(|ask| {
            let same = self.ask.take().filter(|a| a.ask.id == ask.id);
            AskState::new(ask, same.map(|a| a.since), window, cx)
        });
        if had_focus {
            self.input.update(cx, |i, cx| i.focus(window, cx));
        }
    }

    /// Whether a key may answer what shows.
    fn settled(&self, cx: &gpui::App) -> bool {
        self.ask
            .as_ref()
            .is_some_and(|a| !a.busy && cx.background_executor().now() - a.since >= SETTLE)
    }

    /// ⌘↩: yes to what shows. False when nothing does.
    pub(super) fn key_allow(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(a) = &self.ask else {
            return false;
        };
        if !self.settled(cx) {
            return true;
        }
        if a.denying {
            self.deny(window, cx);
            return true;
        }
        match &a.ask.kind {
            ChatAskKind::Approval { .. } => self.allow(false, None, window, cx),
            ChatAskKind::Question(_) => self.submit_answers(window, cx),
            ChatAskKind::Plan { .. } if self.chat.read(cx).state().read_only => {}
            ChatAskKind::Plan { .. } => self.allow(false, Some(MODE_ASK), window, cx),
        }
        true
    }

    /// Esc: closes the message, then says no. False when nothing shows.
    pub(super) fn key_deny(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(a) = &mut self.ask else {
            return false;
        };
        if a.denying {
            a.denying = false;
            self.input.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
        } else if self.settled(cx) {
            self.deny(window, cx);
        }
        true
    }

    fn allow(
        &mut self,
        always: bool,
        mode: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = mode.map(str::to_owned);
        self.answer(ChatAnswer::Allow { always, mode }, window, cx);
    }

    fn deny(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = match &self.ask {
            Some(a) if a.denying => a.note.read(cx).value().trim().to_owned(),
            _ => String::new(),
        };
        self.answer(ChatAnswer::Deny { message }, window, cx);
    }

    fn submit_answers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(a) = self.ask.as_ref().and_then(|a| a.answers(cx)) {
            self.answer(ChatAnswer::Answers(a), window, cx);
        }
    }

    fn answer(&mut self, answer: ChatAnswer, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat.read(cx).connected() {
            return;
        }
        let Some(a) = self.ask.as_mut().filter(|a| !a.busy) else {
            return;
        };
        a.busy = true;
        let id = a.ask.id.clone();
        let c = self.chat.read(cx);
        let call = c.api().answer(c.host(), c.pane(), id.clone(), answer);
        cx.emit(ChatEvent::Submitted);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let done = call.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match done {
                    // The next one shows without waiting for the state.
                    Ok(()) => {
                        this.answered.insert(id);
                        this.sync_ask(window, cx);
                        this.sync_rows(cx);
                    }
                    Err(e) => {
                        if let Some(a) = this.ask.as_mut().filter(|a| a.ask.id == id) {
                            a.busy = false;
                        }
                        cx.emit(ChatEvent::Error("Could not answer".into(), e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(a) = &mut self.ask {
            a.denying = true;
            a.note.update(cx, |n, cx| n.focus(window, cx));
            cx.notify();
        }
    }

    pub(super) fn show_whole_ask(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = &mut self.ask {
            a.whole = true;
            cx.notify();
        }
    }

    pub(super) fn render_ask(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let waiting = self.asks(cx);
        let p = cx.palette().clone();
        if let Some(c) = self.ask.as_mut().and_then(|a| a.code.as_mut()) {
            colour(c, cx, |v| v.ask.as_mut()?.code.as_mut());
        }
        let kind = self.ask.as_ref()?.ask.kind.clone();
        let read_only = self.chat.read(cx).state().read_only;
        let plan = match &kind {
            ChatAskKind::Plan { plan } => {
                let plan = plan.trim().to_owned();
                Some(self.markdown(TextKey::Ask, &plan, cx))
            }
            _ => None,
        };
        let a = self.ask.as_ref()?;
        let (title, body, actions) = match &kind {
            ChatAskKind::Approval {
                tool,
                detail,
                reason,
                always,
            } => (
                approval_title(detail, tool),
                self.approval_body(a, detail, reason.as_deref(), always.as_deref(), window, cx),
                self.approval_actions(always.as_deref(), cx),
            ),
            ChatAskKind::Question(q) => (
                if q.len() == 1 {
                    "It has a question".to_owned()
                } else {
                    format!("It has {} questions", q.len())
                },
                div().flex().flex_col().gap(px(18.)).children(
                    q.iter()
                        .enumerate()
                        .map(|(i, q)| self.question(a, i, q, cx)),
                ),
                self.question_actions(cx),
            ),
            ChatAskKind::Plan { .. } => (
                "Is this plan right?".to_owned(),
                div().children(plan),
                self.plan_actions(read_only, cx),
            ),
        };
        // The conversation stays in sight above it.
        let room = (window.viewport_size().height * 0.45).max(px(140.));
        let note = a.denying.then(|| {
            div()
                .px(px(6.))
                .rounded(radius::MD)
                .border_1()
                .border_color(p.input)
                .bg(p.field)
                .child(
                    Textarea::new(&a.note)
                        .appearance(false)
                        .text_size(text::SM)
                        .line_height(text::SM_LINE)
                        .aria_label("What to do instead"),
                )
        });
        Some(
            div()
                .debug_selector(|| "chat-ask".into())
                .w_full()
                .flex()
                .flex_col()
                .rounded(radius::XL)
                .border_1()
                .border_color(p.status_wait.opacity(0.45))
                .bg(p.card)
                .child(
                    div()
                        .px(px(14.))
                        .pt(px(11.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .text_size(text::SM)
                        .line_height(text::SM_LINE)
                        .child(status_dot(DotKind::Wait, 7., cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(p.body)
                                .child(title),
                        )
                        .when(waiting > 1, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(text::XS)
                                    .text_color(p.quiet)
                                    .child(format!("1 of {waiting}")),
                            )
                        }),
                )
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id("chat-ask-body")
                                .max_h(room)
                                .overflow_y_scroll()
                                .track_scroll(&a.scroll)
                                .px(px(14.))
                                // Padding of its own isn't scrolled to.
                                .child(div().py(px(10.)).child(body)),
                        )
                        .child(Scrollbar::vertical(&a.scroll)),
                )
                .child(
                    div()
                        .px(px(14.))
                        .pb(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .children(note)
                        .child(actions.flex().flex_wrap().items_center().gap(px(8.))),
                ),
        )
    }

    fn approval_body(
        &self,
        a: &AskState,
        detail: &ChatToolDetail,
        reason: Option<&str>,
        always: Option<&str>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = &cx.palette().clone();
        let hidden = a.hidden_lines();
        let label = detail_label(detail, ChatToolState::Asking, &self.info.cwd);
        let command = matches!(detail, ChatToolDetail::Command { .. });
        // A command is the code; its own words say what for.
        let says = match detail {
            ChatToolDetail::Command { description, .. } => description.clone(),
            _ => None,
        };
        let target = label.target.filter(|_| !command);
        let prompt = match detail {
            ChatToolDetail::Agent { prompt, .. } => Some(prompt.text.trim().to_owned()),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .text_color(p.quiet)
            .children(says.filter(|s| !s.is_empty()))
            .when_some(target, |d, t| {
                d.child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(text::XS)
                        .text_color(p.soft)
                        .child(match label.note {
                            Some(n) => format!("{t}  {n}"),
                            None => t,
                        }),
                )
            })
            .when_some(prompt, |d, t| d.child(t))
            .when_some(a.code.as_ref(), |d, c| {
                d.child(
                    div()
                        .py(px(6.))
                        .rounded(radius::MD)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.background)
                        .overflow_hidden()
                        .child(code_lines(
                            c,
                            0..c.body.lines.len() - hidden,
                            1 << 62,
                            window,
                            p,
                        )),
                )
            })
            .when(hidden > 0, |d| {
                d.child(
                    small_link("chat-ask-all", format!("Show {hidden} more lines"), cx)
                        .debug_selector(|| "chat-ask-all".into())
                        .on_click(cx.listener(|this, _, _, cx| this.show_whole_ask(cx))),
                )
            })
            .when_some(
                match detail {
                    ChatToolDetail::Todos(t) => Some(t),
                    _ => None,
                },
                |d, t| d.child(todo_list(t, p)),
            )
            .children(reason.map(|r| div().child(r.to_owned())))
            // All of what it grants must be readable before it is granted.
            .children(always.filter(|a| long_always(a)).map(|a| {
                div()
                    .debug_selector(|| "chat-always-what".into())
                    .child(format!("“Always allow” covers {a}."))
            }))
    }

    fn approval_actions(&self, always: Option<&str>, cx: &mut Context<Self>) -> Div {
        let off = self.answer_off(cx);
        div()
            .child(
                button("chat-allow", "Allow")
                    .debug_selector(|| "chat-allow".into())
                    .primary_disabled(off, cx)
                    .child(key("⌘↩"))
                    .on_click(cx.listener(|this, _, w, cx| this.allow(false, None, w, cx))),
            )
            .when_some(always, |d, always| {
                d.child(
                    button(
                        "chat-always",
                        if long_always(always) {
                            "Always allow".to_owned()
                        } else {
                            format!("Always allow {always}")
                        },
                    )
                    .debug_selector(|| "chat-always".into())
                    .max_w_full()
                    .outline()
                    .disabled(off)
                    .on_click(cx.listener(|this, _, w, cx| this.allow(true, None, w, cx))),
                )
            })
            .child(self.deny_button("Deny", off, cx))
            .children(self.note_link("Tell it what to do instead", cx))
    }

    fn plan_actions(&self, read_only: bool, cx: &mut Context<Self>) -> Div {
        let off = self.answer_off(cx);
        let edits = self
            .chat
            .read(cx)
            .catalog()
            .modes
            .iter()
            .any(|m| m.value == MODE_EDIT);
        div()
            .when(!read_only, |d| {
                d.child(
                    button("chat-plan-ask", "Approve, ask before edits")
                        .debug_selector(|| "chat-plan-ask".into())
                        .primary_disabled(off, cx)
                        .child(key("⌘↩"))
                        .on_click(
                            cx.listener(|this, _, w, cx| this.allow(false, Some(MODE_ASK), w, cx)),
                        ),
                )
                .when(edits, |d| {
                    d.child(
                        button("chat-plan-edits", "Approve and accept edits")
                            .debug_selector(|| "chat-plan-edits".into())
                            .outline()
                            .disabled(off)
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.allow(false, Some(MODE_EDIT), w, cx)
                            })),
                    )
                })
            })
            .child(self.deny_button(
                if read_only {
                    "Dismiss"
                } else {
                    "Keep planning"
                },
                off,
                cx,
            ))
            .children(self.note_link("Say what to change", cx))
    }

    fn question_actions(&self, cx: &mut Context<Self>) -> Div {
        let off = self.answer_off(cx);
        let ready = self.ask.as_ref().is_some_and(|a| a.answers(cx).is_some());
        div()
            .child(
                button("chat-answer", "Answer")
                    .debug_selector(|| "chat-answer".into())
                    .primary_disabled(off || !ready, cx)
                    .child(key("⌘↩"))
                    .on_click(cx.listener(|this, _, w, cx| this.submit_answers(w, cx))),
            )
            .child(self.deny_button("Skip", off, cx))
    }

    fn answer_off(&self, cx: &gpui::App) -> bool {
        !self.chat.read(cx).connected() || self.ask.as_ref().is_none_or(|a| a.busy)
    }

    /// The button that says no, with the message if one is being written.
    fn deny_button(
        &self,
        label: &'static str,
        off: bool,
        cx: &mut Context<Self>,
    ) -> gpui_component::button::Button {
        let denying = self.ask.as_ref().is_some_and(|a| a.denying);
        let label = if denying { "Send" } else { label };
        quiet_button("chat-deny", label)
            .debug_selector(|| "chat-deny".into())
            .disabled(off)
            .child(key(if denying { "↩" } else { "esc" }))
            .on_click(cx.listener(|this, _, w, cx| this.deny(w, cx)))
    }

    fn note_link(
        &self,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let denying = self.ask.as_ref().is_some_and(|a| a.denying);
        (!denying).then(|| {
            small_link("chat-deny-note", label, cx)
                .debug_selector(|| "chat-deny-note".into())
                .on_click(cx.listener(|this, _, w, cx| this.open_note(w, cx)))
        })
    }

    fn question(&self, a: &AskState, i: usize, q: &ChatQuestion, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let picked = &a.picked[i];
        let options = q.options.iter().enumerate().map(|(o, option)| {
            let on = picked.options.contains(&o);
            choice(
                SharedString::from(format!("chat-option:{i}:{o}")),
                q.multi,
                on,
                &p,
            )
            .aria_label(option.label.clone())
            .on_click(cx.listener(move |this, _, _, cx| this.pick(i, o, cx)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().text_color(p.body).child(option.label.clone()))
                    .when(!option.description.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(text::XS)
                                .line_height(text::XS_LINE)
                                .text_color(p.quiet)
                                .child(option.description.clone()),
                        )
                    }),
            )
        });
        let words = picked.words.clone();
        let own = choice(
            SharedString::from(format!("chat-own:{i}")),
            q.multi,
            picked.own,
            &p,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            if let Some(k) = this.ask.as_mut().and_then(|a| a.picked.get_mut(i)) {
                k.words.update(cx, |w, cx| w.focus(window, cx));
            }
        }))
        .child(
            div().min_w_0().flex_1().mt(px(-3.)).child(
                Input::new(&words)
                    .appearance(false)
                    .h(px(20.))
                    .px(px(0.))
                    .text_size(text::SM)
                    .aria_label("Your own answer"),
            ),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .child(
                div()
                    .pb(px(6.))
                    .text_color(p.body)
                    .child(q.question.clone())
                    .when(q.multi, |d| {
                        d.child(
                            div()
                                .text_size(text::XS)
                                .line_height(text::XS_LINE)
                                .text_color(p.quiet)
                                .child("Pick all that fit"),
                        )
                    }),
            )
            .children(options)
            .child(own)
    }

    fn pick(&mut self, question: usize, option: usize, cx: &mut Context<Self>) {
        let Some(a) = &mut self.ask else { return };
        let ChatAskKind::Question(q) = &a.ask.kind else {
            return;
        };
        let multi = q.get(question).is_some_and(|q| q.multi);
        let Some(k) = a.picked.get_mut(question) else {
            return;
        };
        if multi {
            if !k.options.remove(&option) {
                k.options.insert(option);
            }
        } else {
            k.options = BTreeSet::from([option]);
            k.own = false;
        }
        cx.notify();
    }
}

impl AskState {
    fn new(
        ask: ChatAsk,
        since: Option<std::time::Instant>,
        window: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Self {
        let plan = matches!(ask.kind, ChatAskKind::Plan { .. });
        let note = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder(if plan {
                    "What should change?"
                } else {
                    "What should it do instead?"
                })
        });
        let mut subs =
            vec![
                cx.subscribe_in(&note, window, |this, _, e: &InputEvent, window, cx| {
                    if matches!(e, InputEvent::PressEnter { shift: false, .. }) {
                        this.deny(window, cx);
                    }
                }),
            ];
        let questions = match &ask.kind {
            ChatAskKind::Question(q) => q.len(),
            _ => 0,
        };
        let picked = (0..questions)
            .map(|i| {
                let words = cx.new(|cx| InputState::new(window, cx).placeholder("Something else"));
                subs.push(cx.subscribe_in(
                    &words,
                    window,
                    move |this, words, e: &InputEvent, window, cx| match e {
                        InputEvent::Change => {
                            let some = !words.read(cx).value().trim().is_empty();
                            this.own_words(i, some, cx);
                        }
                        // Plain ↩ too, once every question has an answer.
                        InputEvent::PressEnter { .. } => this.submit_answers(window, cx),
                        _ => {}
                    },
                ));
                Picked {
                    options: BTreeSet::new(),
                    own: false,
                    words,
                }
            })
            .collect();
        let code = match &ask.kind {
            ChatAskKind::Approval { detail, .. } => Body::proposed(detail).map(Code::new),
            _ => None,
        };
        Self {
            since: since.unwrap_or_else(|| cx.background_executor().now()),
            ask,
            busy: false,
            denying: false,
            note,
            picked,
            code,
            whole: false,
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    pub fn recolour(&mut self) {
        if let Some(c) = &mut self.code {
            c.recolour();
        }
    }

    /// Lines that don't show.
    pub fn hidden_lines(&self) -> usize {
        let lines = self.code.as_ref().map_or(0, |c| c.body.lines.len());
        if self.whole {
            0
        } else {
            lines.saturating_sub(LINES)
        }
    }

    fn has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        use gpui::Focusable as _;
        self.note.focus_handle(cx).is_focused(window)
            || self
                .picked
                .iter()
                .any(|k| k.words.focus_handle(cx).is_focused(window))
    }

    /// An answer per question; None while one has none.
    fn answers(&self, cx: &gpui::App) -> Option<Vec<Vec<String>>> {
        let ChatAskKind::Question(questions) = &self.ask.kind else {
            return None;
        };
        questions
            .iter()
            .zip(&self.picked)
            .map(|(q, k)| {
                let mut out: Vec<String> = k
                    .options
                    .iter()
                    .filter_map(|o| q.options.get(*o))
                    .map(|o| o.label.clone())
                    .collect();
                let words = k.words.read(cx).value().trim().to_owned();
                if k.own && !words.is_empty() {
                    out.push(words);
                }
                (!out.is_empty()).then_some(out)
            })
            .collect()
    }
}

impl ChatView {
    /// The user's own answer to a question came or went.
    fn own_words(&mut self, question: usize, some: bool, cx: &mut Context<Self>) {
        let Some(a) = &mut self.ask else { return };
        let multi = matches!(&a.ask.kind, ChatAskKind::Question(q)
            if q.get(question).is_some_and(|q| q.multi));
        if let Some(k) = a.picked.get_mut(question) {
            k.own = some;
            if some && !multi {
                k.options.clear();
            }
        }
        cx.notify();
    }
}

/// A row of a question: a radio button or a checkbox, and what it is for.
fn choice(id: SharedString, multi: bool, on: bool, p: &Palette) -> gpui::Stateful<Div> {
    let sel = id.clone();
    let hover = p.hover;
    let mark = div()
        .flex_none()
        .mt(px(3.))
        .size(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .map(|d| {
            if multi {
                d.rounded(px(4.))
            } else {
                d.rounded_full()
            }
        })
        .map(|d| match (on, multi) {
            (false, _) => d.border_color(p.dim),
            (true, true) => {
                d.border_color(p.ring)
                    .bg(p.ring)
                    .child(icon(IconName::Check, 10., p.background))
            }
            (true, false) => d
                .border_color(p.ring)
                .child(div().size(px(6.)).rounded_full().bg(p.ring)),
        });
    div()
        .id(id)
        .debug_selector(move || sel.to_string())
        .mx(px(-8.))
        .px(px(8.))
        .py(px(5.))
        .flex()
        .items_start()
        .gap(px(10.))
        .rounded(radius::MD)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .role(if multi {
            gpui::Role::CheckBox
        } else {
            gpui::Role::RadioButton
        })
        .child(mark)
}

/// A button's key, in the button's colour.
fn key(keys: &'static str) -> Div {
    div().text_size(text::XS).opacity(0.55).child(keys)
}

fn approval_title(detail: &ChatToolDetail, tool: &str) -> String {
    match detail {
        ChatToolDetail::Command { .. } => "Run this command?".into(),
        ChatToolDetail::Read { .. } => "Read this file?".into(),
        ChatToolDetail::Search { .. } => "Search here?".into(),
        ChatToolDetail::Edit { .. } => "Make this change?".into(),
        ChatToolDetail::Write { .. } => "Write this file?".into(),
        ChatToolDetail::Web { .. } => "Go to the web for this?".into(),
        ChatToolDetail::Agent { .. } => "Start a subagent?".into(),
        _ => format!("Use {tool}?"),
    }
}

/// Whether what "always" grants is too long for its button.
fn long_always(always: &str) -> bool {
    always.chars().count() > 48
}
