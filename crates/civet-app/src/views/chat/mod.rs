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

mod asks;
mod composer;
mod files;
mod images;
mod markdown;
mod parts;
mod shimmer;
mod tools;
mod transcript;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::{PaneId, PaneInfo, QueuedPrompt};
use futures::channel::oneshot;
use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FollowMode,
    KeyDownEvent, ListAlignment, ListState, MouseButton, Pixels, Subscription, Task, Window,
    canvas, div, px,
};
use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, TextareaState,
};

use self::asks::AskState;
use self::composer::{Completions, Files, Sending, Strip};
use self::images::Images;
use self::markdown::{FenceHighlighter, TextKey, TextSlot, fence_highlighter};
use self::parts::COLUMN;
use self::tools::{Codes, Counts};
use crate::actions::Dismiss;
use crate::logic::attachments::Attachment;
use crate::logic::chat::Row;
use crate::models::chat::{Chat, ChatApi, ChatUpdate};
use crate::terminal::options::UNFOCUSED_PANE_OPACITY;
use crate::terminal::pane::{pane_dot, pane_title};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, text};
use crate::views::chrome::status_dot;
use crate::views::pasted_images::PastedImages;

/// Laid out above and below what shows.
const OVERDRAW: f32 = 400.;

/// What a chat asks of its owner.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// The pane was clicked or its composer focused.
    Focus,
    /// The user sent or answered something.
    Submitted,
    /// [`ChatView::draft`] changed.
    DraftChanged,
    /// The user picked this permission mode, and the chat took it.
    ModePicked(String),
    /// Open a file: `path` relative to the pane's directory when it is
    /// inside, else absolute; `line` is 1-based.
    OpenFile { path: String, line: Option<u32> },
    /// Show what changed in a file (`path` as for `OpenFile`).
    OpenDiff(String),
    /// Show all changes of the worktree.
    ReviewChanges,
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
    /// The pane outside its fields, after a click there.
    ground: FocusHandle,
    placeholder: String,

    /// The pane's width, as last laid out.
    width: Pixels,

    // The transcript.
    list: ListState,
    rows: Vec<Row>,
    /// Items and groups of calls the user opened (true) or closed; what
    /// isn't here shows as [`shown`] has it.
    ///
    /// [`shown`]: crate::logic::chat::rows::shown
    open: HashMap<u64, bool>,
    open_groups: HashMap<u64, bool>,
    /// Where each text is cut into rows.
    cuts: HashMap<u64, Vec<usize>>,
    codes: Codes,
    counts: Counts,
    texts: HashMap<TextKey, TextSlot>,
    images: Images,
    fences: FenceHighlighter,
    /// Counts draws, to tell which texts are on screen.
    frame: u64,
    /// Redraws the time the turn has taken.
    tick: Option<Task<()>>,

    // What waits for the user.
    ask: Option<AskState>,
    /// Asks answered that the state still lists.
    answered: HashSet<String>,

    // The composer.
    sending: Vec<Sending>,
    /// Ends when the last message is with the daemon (or failed): the next
    /// one waits for it.
    last_send: Option<oneshot::Receiver<()>>,
    /// Messages for the queue whose files are going up.
    queueing: usize,
    attachments: Vec<Attachment>,
    /// Those in the text.
    pasted: Entity<PastedImages>,
    next_id: u64,
    completions: Option<Completions>,
    /// Where the word is whose completions were closed.
    dismissed: Option<usize>,
    files: Files,
    strip: Option<Strip>,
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
        let pasted = cx.new(|cx| PastedImages::new(input.clone(), cx));
        let subs = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.observe(&pasted, |_, _, cx| cx.notify()),
            cx.subscribe_in(&chat, window, |this, _, e: &ChatUpdate, window, cx| {
                this.on_update(e, window, cx)
            }),
            cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| {
                this.on_input(e, window, cx)
            }),
            cx.observe_global::<Palette>(|this, cx| this.recolour(cx)),
        ];
        let list = ListState::new(0, ListAlignment::Top, px(OVERDRAW));
        list.set_follow_mode(FollowMode::Tail);
        list.set_scroll_handler({
            let this = cx.entity().downgrade();
            // Whether "Jump to latest" shows.
            move |_, _, cx| {
                let this = this.clone();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                });
            }
        });
        Self {
            chat,
            info,
            focused: true,
            multi_pane: false,
            queued: Vec::new(),
            input,
            ground: cx.focus_handle(),
            placeholder: String::new(),
            width: px(0.),
            list,
            rows: Vec::new(),
            open: HashMap::new(),
            open_groups: HashMap::new(),
            cuts: HashMap::new(),
            codes: Codes::new(),
            counts: Counts::new(),
            texts: HashMap::new(),
            images: Images::default(),
            fences: fence_highlighter(cx.palette()),
            frame: 0,
            tick: None,
            ask: None,
            answered: HashSet::new(),
            sending: Vec::new(),
            last_send: None,
            queueing: 0,
            attachments: Vec::new(),
            pasted,
            next_id: 0,
            completions: None,
            dismissed: None,
            files: Files::default(),
            strip: None,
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
        // Told at every change of anything, not only of the link.
        if connected && !self.chat.read(cx).connected() {
            self.images.retry();
        }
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

    /// The unsent text, without its images.
    pub fn draft(&self, cx: &App) -> String {
        self.pasted.read(cx).text_only(&self.input.read(cx).value())
    }

    /// Whether nothing is being written, no image either.
    pub fn is_blank(&self, cx: &App) -> bool {
        self.input.read(cx).value().is_empty()
    }

    /// Whether something would be lost with this view: files or images of a
    /// message being written (the owner only keeps its text), or a message
    /// on its way, which comes back if it fails.
    pub fn holds_unsent(&self, cx: &App) -> bool {
        !self.attachments.is_empty()
            || !self.sending.is_empty()
            || self.queueing > 0
            || self.pasted.read(cx).any_in(&self.input.read(cx).value())
    }

    /// Replaces the unsent text (no [`ChatEvent::DraftChanged`]).
    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.put_text(text, window, cx);
    }

    /// Attaches files of this Mac to the message being written.
    pub fn attach_files(&mut self, paths: &[String], cx: &mut Context<Self>) {
        self.attach(paths, cx);
    }

    /// Types `text` at the cursor, as the user would.
    pub fn type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.insert(text.to_owned(), window, cx));
    }

    fn on_update(&mut self, e: &ChatUpdate, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            ChatUpdate::Items(applied) => self.items_changed(applied, cx),
            ChatUpdate::Older => self.sync_rows(cx),
            ChatUpdate::State => {
                self.sync_ask(window, cx);
                self.sync_rows(cx);
                self.sync_tick(cx);
                self.update_completions(cx);
            }
        }
        cx.notify();
    }

    /// Redraws once a second while a turn runs.
    fn sync_tick(&mut self, cx: &mut Context<Self>) {
        if !self.chat.read(cx).working() {
            self.tick = None;
        } else if self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
    }

    fn recolour(&mut self, cx: &mut Context<Self>) {
        self.fences = fence_highlighter(cx.palette());
        for c in self.codes.values_mut() {
            c.recolour();
        }
        if let Some(a) = &mut self.ask {
            a.recolour();
        }
        cx.notify();
    }

    fn on_input(&mut self, e: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            InputEvent::Change => {
                self.update_completions(cx);
                cx.emit(ChatEvent::DraftChanged);
                cx.notify();
            }
            InputEvent::Focus => cx.emit(ChatEvent::Focus),
            InputEvent::PressEnter { shift: true, .. } => {}
            InputEvent::PressEnter {
                secondary: true, ..
            } => self.confirm(window, cx),
            InputEvent::PressEnter { .. } => self.submit(window, cx),
            InputEvent::Blur => {
                self.completions = None;
                cx.notify();
            }
        }
    }

    /// ⌘↩: allows what the agent asks; without one, queues the message while
    /// it works and sends it otherwise.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.key_allow(window, cx) {
            return;
        }
        if self.chat.read(cx).working() {
            self.queue(window, cx);
        } else {
            self.submit(window, cx);
        }
    }

    /// Esc: what is open closes, then the ask is refused, then the turn
    /// stops.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let used = self.close_completions(cx) || self.key_deny(window, cx) || self.interrupt(cx);
        if !used {
            cx.propagate();
        }
    }
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frame += 1;
        self.trim_texts();
        let p = cx.palette().clone();
        let ring = p.ring;
        let pad = px(self.pad() - 8.);
        let column = |d: Div| {
            div()
                .w_full()
                .flex()
                .justify_center()
                .px(pad)
                .child(d.w_full().min_w_0().max_w(px(COLUMN + 16.)))
        };
        let bottom = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(12.))
            .children(self.render_strips(cx).map(column))
            .children(self.render_ask(window, cx).map(column))
            .child(column(self.render_composer(window, cx)));
        div()
            .id("chat-pane")
            .key_context("ChatPane")
            .track_focus(&self.ground)
            .group("pane")
            .relative()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(p.background)
            .text_color(p.body)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if !this.focused {
                        cx.emit(ChatEvent::Focus);
                    }
                }),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.attach_dropped(paths, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.step_completion(true, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                let composing = this.input.focus_handle(cx).is_focused(window);
                if composing && (this.step_completion(false, cx) || this.recall(window, cx)) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, e: &Enter, window, cx| {
                if !e.secondary && !e.shift && this.take_completion(None, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.take_completion(None, window, cx) {
                    cx.stop_propagation();
                }
            }))
            // A field that submits passes ↩ on, and one nobody takes is
            // typed: a line break in what is left there.
            .on_action(|_: &Enter, _, _| {})
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.escape(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.escape(window, cx)))
            // With the keyboard outside the fields: ⌘↩, and text goes to the
            // composer.
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                let m = k.modifiers;
                if this.ground.is_focused(window)
                    && !(m.platform || m.control || m.function)
                    && let Some(text) = &k.key_char
                    && !text.chars().any(char::is_control)
                {
                    window.focus(&this.input.focus_handle(cx), cx);
                    this.type_text(text, window, cx);
                    cx.stop_propagation();
                    return;
                }
                if e.keystroke.key == "enter"
                    && e.keystroke.modifiers.platform
                    && this.key_allow(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .when(self.multi_pane, |d| {
                let dot = pane_dot(&self.info, self.chat.read(cx).connected());
                d.child(
                    div()
                        .h(px(22.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(12.))
                        .font_family(MONO_FONT)
                        .text_size(text::XXS)
                        .text_color(p.faint)
                        .child(status_dot(dot, 6., cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(self.focused, |d| d.text_color(p.quiet))
                                .child(pane_title(Some(&self.info), self.info.id)),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(self.multi_pane && !self.focused, |d| {
                        d.opacity(UNFOCUSED_PANE_OPACITY)
                    })
                    .child(self.render_transcript(cx))
                    .child(bottom),
            )
            .child({
                let this = cx.entity().downgrade();
                let laid_out = self.width;
                canvas(
                    move |bounds, _, cx| {
                        let width = bounds.size.width;
                        if width != laid_out {
                            cx.defer(move |cx| {
                                let _ = this.update(cx, |v, cx| {
                                    v.width = width;
                                    cx.notify();
                                });
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            })
            // Files dragged over the pane.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .group_drag_over::<ExternalPaths>("pane", move |s| {
                        s.border_color(ring).bg(ring.opacity(0.08))
                    }),
            )
    }
}
