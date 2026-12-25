//! [`ChatView`]: an agent chat pane (docs/CHAT.md), the native counterpart
//! of [`crate::terminal::TerminalPane`]. The workspace creates one for a
//! pane that [`PaneInfo::is_chat`], places it, tells it about its layout
//! and the daemon's pane info, and handles its [`ChatEvent`]s; the
//! transcript, what the agent asks and the composer are this view's.
//!
//! The workspace calls:
//! - [`ChatView::new`] (reads the chat right away, until dropped);
//! - [`ChatView::set_multi_pane`], [`ChatView::set_focused`],
//!   [`ChatView::set_info`], [`ChatView::set_host_connected`], as for a
//!   terminal pane;
//! - [`ChatView::set_queued`] whenever the pane's prompt queue changes;
//! - [`ChatView::draft`] / [`ChatView::set_draft`] to keep unsent text
//!   ([`ChatEvent::DraftChanged`] says when);
//! - `cx.subscribe_in(&view, window, …)` for [`ChatEvent`].

use std::rc::Rc;

use civet_client::error::CmdError;
use civet_proto::{ChatBody, ChatInput, PaneId, PaneInfo, QueuedPrompt};
use gpui::prelude::*;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Window, div, px,
};
use gpui_component::input::{InputEvent, Textarea, TextareaState};

use crate::models::chat::{Chat, ChatApi};
use crate::theme::ActivePalette as _;

/// What a chat asks of its owner.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// The pane was clicked or its composer focused.
    Focus,
    /// The user sent or answered something.
    Submitted,
    /// [`ChatView::draft`] changed.
    DraftChanged,
    /// Open a file: `path` relative to the pane's directory when it is
    /// inside, else absolute; `line` is 1-based.
    OpenFile { path: String, line: Option<u32> },
    /// Open a web page.
    OpenWeb(String),
    /// Open a terminal on the agent's own login.
    SignIn,
    /// The session went to the agent's terminal UI, in this new pane.
    OpenInTerminal(PaneInfo),
    /// Show the terminal pane that has the session.
    OpenTerminalPane(PaneId),
    /// Queue the text for when the agent is done (the prompt queue).
    Queue(String),
    /// Edit a queued prompt.
    EditQueued(u64),
    /// Take a prompt off the queue.
    CancelQueued(u64),
    /// Something failed: a title and why.
    Error(String, CmdError),
}

/// One agent chat pane.
pub struct ChatView {
    chat: Entity<Chat>,
    info: PaneInfo,
    focused: bool,
    multi_pane: bool,
    queued: Vec<QueuedPrompt>,
    input: Entity<TextareaState>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl std::fmt::Debug for ChatView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatView")
            .field("pane", &self.info.id)
            .finish_non_exhaustive()
    }
}

impl ChatView {
    /// The chat of `info` on `host_id`, which is connected.
    pub fn new(
        api: Rc<dyn ChatApi>,
        host_id: String,
        info: PaneInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = cx.new(|cx| Chat::new(api, host_id, info.id, cx));
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Message")
        });
        let subs = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => cx.emit(ChatEvent::DraftChanged),
                    InputEvent::Focus => cx.emit(ChatEvent::Focus),
                    InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                    _ => {}
                },
            ),
        ];
        Self {
            chat,
            info,
            focused: true,
            multi_pane: false,
            queued: Vec::new(),
            input,
            _subs: subs,
        }
    }

    /// The daemon's `PaneInfo` for this pane.
    pub fn set_info(&mut self, info: PaneInfo, cx: &mut Context<Self>) {
        self.info = info;
        cx.notify();
    }

    /// The host connected or dropped.
    pub fn set_host_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.set_connected(connected, cx));
    }

    /// The focused pane of its tab (unfocused split panes dim). Focusing it
    /// is the owner's: `window.focus(&view.focus_handle(cx))`.
    pub fn set_focused(&mut self, focused: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.focused = focused;
        cx.notify();
    }

    /// One of several panes in its tab (title strip).
    pub fn set_multi_pane(&mut self, multi: bool, cx: &mut Context<Self>) {
        self.multi_pane = multi;
        cx.notify();
    }

    /// The pane's prompt queue, first to go first.
    pub fn set_queued(&mut self, queued: Vec<QueuedPrompt>, cx: &mut Context<Self>) {
        self.queued = queued;
        cx.notify();
    }

    /// The unsent text.
    pub fn draft(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Replaces the unsent text (no [`ChatEvent::DraftChanged`]).
    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft(cx);
        if text.trim().is_empty() {
            return;
        }
        let send = {
            let c = self.chat.read(cx);
            let input = ChatInput {
                text: text.clone(),
                files: Vec::new(),
            };
            c.api().send(c.host(), c.pane(), input)
        };
        self.set_draft("", window, cx);
        cx.emit(ChatEvent::DraftChanged);
        cx.emit(ChatEvent::Submitted);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(e) = send.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.set_draft(&text, window, cx);
                    cx.emit(ChatEvent::Error("Could not send".into(), e));
                });
            }
        })
        .detach();
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let items = self.chat.read(cx).transcript().items().map(|i| {
            div().child(match &i.body {
                ChatBody::User { input, .. } => input.text.clone(),
                ChatBody::Text { text, .. } => text.clone(),
                b => format!("{b:?}"),
            })
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.background)
            .text_color(p.body)
            .child(
                div()
                    .id("chat-list")
                    .flex_1()
                    .min_h_0()
                    .p(px(16.))
                    .overflow_y_scroll()
                    .children(items),
            )
            .child(div().p(px(12.)).child(Textarea::new(&self.input)))
    }
}
