//! The composer: the message being written with its files, completions,
//! and what goes on beside the conversation (to-dos, background work,
//! queued messages); the agent's model, permissions and usage under it.

use std::sync::Arc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::{
    ChatBody, ChatCommand, ChatInput, ChatOption, ChatProcess, ChatSetting, ChatTodoState,
    without_image_marks,
};
use futures::channel::oneshot;
use gpui::prelude::*;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, ExternalPaths, PathPromptOptions, ScrollHandle,
    SharedString, Window, deferred, div, px, relative,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Textarea;
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::popover::Popover;
use gpui_component::progress::ProgressCircle;
use gpui_component::{Disableable as _, Sizable as _};

use super::parts::{button, quiet_button, small_link, strip_line};
use super::tools::todo_list;
use super::{ChatEvent, ChatView};
use crate::logic::attachments::{Attachment, add_local, prompt_with};
use crate::logic::chat::compose::{
    Completing, Token, complete, matching_commands, matching_files, token_at,
};
use crate::logic::chat::words::{local_limit_line, todo_count, took};
use crate::logic::usage::{format_tokens, format_usd};
use crate::logic::worktree_view::{agent_name, now_ms};
use crate::models::chat::Chat;
use crate::theme::{ActivePalette as _, ButtonDisabledExt as _, MONO_FONT, radius, text};
use crate::views::chrome::{IconName, TooltipExt as _, file_icon, icon, icon_button};
use crate::views::pasted_images::{Paste, PastedImages};

/// How long a list of the worktree's files is good for.
const FILES_FRESH: Duration = Duration::from_secs(30);
/// A message that was taken but never came up in the conversation (a
/// command that isn't one) stops showing after this.
const UNSEEN: Duration = Duration::from_secs(5);

/// A message on its way.
#[derive(Debug, Clone)]
pub struct Sending {
    pub key: u64,
    pub input: ChatInput,
    /// The newest item when it was sent.
    pub after: u64,
}

/// One completion.
#[derive(Debug, Clone, PartialEq)]
enum Completion {
    File(String),
    Command(ChatCommand),
}

/// The completions on screen.
pub struct Completions {
    token: Token,
    items: Vec<Completion>,
    active: usize,
    scroll: ScrollHandle,
}

/// The worktree's files, as last listed.
#[derive(Default)]
pub struct Files {
    list: Arc<Vec<String>>,
    at: Option<std::time::Instant>,
    asked: bool,
}

/// What the strip above the composer shows in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strip {
    Todos,
    Background,
}

impl ChatView {
    fn text(&self, cx: &gpui::App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Puts `text` in the composer, the cursor at its end.
    pub(super) fn put_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| {
            i.set_value(text.to_owned(), window, cx);
            i.set_selected_range(text.len()..text.len(), cx);
        });
        self.pasted.update(cx, |p, cx| p.sync(cx));
        self.completions = None;
        cx.notify();
    }

    /// Whether messages can go now.
    fn can_send(&self, cx: &gpui::App) -> bool {
        let c = self.chat.read(cx);
        c.connected() && c.loaded() && c.state().terminal.is_none()
    }

    fn has_message(&self, cx: &gpui::App) -> bool {
        !self.attachments.is_empty() || !self.input.read(cx).value().trim().is_empty()
    }

    /// ↩: sends the message, also while the agent works.
    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) || !self.has_message(cx) {
            return;
        }
        let (text, files) = self.take_message(window, cx);
        let input = ChatInput {
            text,
            files: Vec::new(),
        };
        self.send(input, files, true, window, cx);
    }

    /// Sends a message of the conversation again that was not delivered. If
    /// that fails too, it is still there to try once more, with its files.
    pub(super) fn send_again(
        &mut self,
        input: ChatInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send(input, Vec::new(), false, window, cx);
    }

    /// Sends `input` with `files`, after the messages sent before; what
    /// fails comes back to the composer if `back`.
    fn send(
        &mut self,
        input: ChatInput,
        files: Vec<Attachment>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.next_id += 1;
        let key = self.next_id;
        let mut shown = input.clone();
        // Each under a name of its own until it has a path.
        let names: Vec<String> = files
            .iter()
            .enumerate()
            .map(|(i, f)| format!("sending:{key}:{i}/{}", f.name))
            .collect();
        for (name, file) in names.iter().zip(&files) {
            self.image_from(name, file, cx);
        }
        shown.files.extend(names.iter().cloned());
        let c = self.chat.read(cx);
        self.sending.push(Sending {
            key,
            input: shown,
            after: c.transcript().newest().unwrap_or(0),
        });
        let (api, host, pane) = (c.api().clone(), c.host().to_owned(), c.pane());
        self.sync_rows(cx);
        self.jump_to_latest(cx);
        cx.emit(ChatEvent::Submitted);
        let (gone, next) = oneshot::channel();
        let before = self.last_send.replace(next);
        cx.spawn_in(window, async move |this, cx| {
            let sent = async {
                let mut message = input.clone();
                if !files.is_empty() {
                    let paths = api.upload(&host, files.clone()).await?;
                    let _ = this.update(cx, |this, _| {
                        for (name, path) in names.iter().zip(&paths) {
                            this.image_is_at(name, path);
                        }
                    });
                    message.files.extend(paths);
                }
                if let Some(before) = before {
                    // An error when it is through: its sender was dropped.
                    let _ = before.await;
                }
                api.send(&host, pane, message).await
            }
            .await;
            drop(gone);
            if sent.is_ok() {
                cx.background_executor().timer(UNSEEN).await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.sending.retain(|s| s.key != key);
                this.sync_rows(cx);
                if let Err(e) = sent {
                    if back {
                        this.give_back(&input.text, files, window, cx);
                    }
                    cx.emit(ChatEvent::Error("Could not send".into(), e));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A message that could not go, before what was written since.
    fn give_back(
        &mut self,
        text: &str,
        files: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let newer = self.text(cx);
        let (text, files) = self
            .pasted
            .update(cx, |p, cx| p.give_back(text, &newer, files, cx));
        self.put_text(&text, window, cx);
        self.attachments.splice(0..0, files);
        cx.emit(ChatEvent::DraftChanged);
    }

    /// Empties the composer: its text and files, as they go.
    fn take_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (String, Vec<Attachment>) {
        let others = std::mem::take(&mut self.attachments);
        let text = self.text(cx);
        let message = self.pasted.read(cx).message(text.trim_end(), others);
        self.put_text("", window, cx);
        self.pasted.update(cx, |p, _| p.clear());
        cx.emit(ChatEvent::DraftChanged);
        message
    }

    /// Hands the message to the owner's queue, for when the agent is done.
    pub(super) fn queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) || !self.has_message(cx) {
            return;
        }
        let (text, files) = self.take_message(window, cx);
        let text = text.trim().to_owned();
        if files.is_empty() {
            return cx.emit(ChatEvent::Queue(text));
        }
        // The queue takes text only: the files go up now, and by path.
        let c = self.chat.read(cx);
        let up = c.api().upload(c.host(), files.clone());
        self.queueing += 1;
        cx.spawn_in(window, async move |this, cx| {
            let up = up.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.queueing -= 1;
                match up {
                    Ok(paths) => cx.emit(ChatEvent::Queue(prompt_with(&text, &paths))),
                    Err(e) => {
                        this.give_back(&text, files, window, cx);
                        cx.emit(ChatEvent::Error("Could not upload the files".into(), e));
                    }
                }
            });
        })
        .detach();
    }

    /// Runs a call whose failure is said and nothing else.
    fn run(
        &self,
        title: &'static str,
        call: futures::future::LocalBoxFuture<'static, Result<(), CmdError>>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if let Err(e) = call.await {
                let _ = this.update(cx, |_, cx| cx.emit(ChatEvent::Error(title.into(), e)));
            }
        })
        .detach();
    }

    /// Stops the turn. False when none runs.
    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) -> bool {
        let c = self.chat.read(cx);
        if !c.working() || !c.connected() {
            return false;
        }
        let call = c.api().interrupt(c.host(), c.pane());
        self.run("Could not stop the agent", call, cx);
        true
    }

    fn set_option(&mut self, setting: ChatSetting, cx: &mut Context<Self>) {
        let c = self.chat.read(cx);
        let call = c.api().set_option(c.host(), c.pane(), setting.clone());
        cx.spawn(async move |this, cx| {
            let done = call.await;
            let _ = this.update(cx, |_, cx| match (done, setting) {
                (Ok(()), ChatSetting::Mode(mode)) => cx.emit(ChatEvent::ModePicked(mode)),
                (Ok(()), ChatSetting::Model(_)) => {}
                (Err(e), _) => cx.emit(ChatEvent::Error("Could not change the setting".into(), e)),
            });
        })
        .detach();
    }

    fn stop_process(&mut self, cx: &mut Context<Self>) {
        let c = self.chat.read(cx);
        let call = c.api().stop(c.host(), c.pane());
        self.run("Could not stop the agent", call, cx);
    }

    fn open_in_terminal(&mut self, cx: &mut Context<Self>) {
        let c = self.chat.read(cx);
        let call = c.api().open_in_terminal(c.host(), c.pane());
        cx.spawn(async move |this, cx| {
            let done = call.await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(match done {
                    Ok(info) => ChatEvent::OpenInTerminal(info),
                    Err(e) => ChatEvent::Error("Could not open a terminal".into(), e),
                });
            });
        })
        .detach();
    }

    // ── Files ───────────────────────────────────────────────────────────

    pub(super) fn attach(&mut self, paths: &[String], cx: &mut Context<Self>) {
        add_local(&mut self.attachments, &mut self.next_id, paths);
        cx.notify();
    }

    pub(super) fn attach_dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let paths: Vec<String> = paths
            .paths()
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        self.attach(&paths, cx);
    }

    /// Images pasted go in the text, other files with it; false: it is
    /// text.
    pub fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.pasted.update(cx, |p, cx| p.paste(item, window, cx)) {
            Paste::Text => false,
            Paste::Taken(files) => {
                self.attach(&files, cx);
                true
            }
        }
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            let _ = this.update(cx, |this, cx| this.attach(&paths, cx));
        })
        .detach();
    }

    // ── Completions ─────────────────────────────────────────────────────

    /// The text changed: what is completed now.
    pub(super) fn update_completions(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let token = token_at(&input.value(), input.cursor());
        let Some(token) = token else {
            self.completions = None;
            self.dismissed = None;
            return;
        };
        // Closed with esc: not again for the same word.
        if self.dismissed == Some(token.range.start) {
            return;
        }
        let items: Vec<Completion> = match token.what {
            Completing::File => {
                self.want_files(cx);
                matching_files(&token.query, &self.files.list)
                    .into_iter()
                    .map(Completion::File)
                    .collect()
            }
            Completing::Command => {
                matching_commands(&token.query, &self.chat.read(cx).catalog().commands)
                    .into_iter()
                    .map(Completion::Command)
                    .collect()
            }
        };
        self.completions = (!items.is_empty()).then(|| Completions {
            token,
            items,
            active: 0,
            scroll: ScrollHandle::new(),
        });
    }

    /// Lists the worktree's files unless that was just done.
    fn want_files(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let fresh = self.files.at.is_some_and(|t| now - t < FILES_FRESH);
        let Some(worktree) = self.info.worktree.clone().filter(|_| !fresh) else {
            return;
        };
        if std::mem::replace(&mut self.files.asked, true) {
            return;
        }
        let c = self.chat.read(cx);
        let list = c.api().list_files(c.host(), worktree);
        cx.spawn(async move |this, cx| {
            let list = list.await;
            let _ = this.update(cx, |this, cx| {
                this.files.asked = false;
                this.files.at = Some(cx.background_executor().now());
                match list {
                    Ok(l) => {
                        this.files.list = Arc::new(l);
                        this.update_completions(cx);
                        cx.notify();
                    }
                    Err(e) => tracing::warn!(error = %e, "list files for a mention"),
                }
            });
        })
        .detach();
    }

    /// Moves in the completions. False when there are none.
    pub(super) fn step_completion(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let Some(c) = &mut self.completions else {
            return false;
        };
        let n = c.items.len();
        c.active = (c.active + if down { 1 } else { n - 1 }) % n;
        c.scroll.scroll_to_item(c.active);
        cx.notify();
        true
    }

    /// Takes completion `ix` (None: the active one). False when there is
    /// none.
    pub(super) fn take_completion(
        &mut self,
        ix: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(c) = self.completions.take() else {
            return false;
        };
        let value = match c.items.get(ix.unwrap_or(c.active)) {
            Some(Completion::File(f)) => f.clone(),
            Some(Completion::Command(k)) => k.name.clone(),
            None => return false,
        };
        let (text, cursor) = complete(&self.text(cx), &c.token, &value);
        self.input.update(cx, |i, cx| {
            i.set_value(text, window, cx);
            i.set_selected_range(cursor..cursor, cx);
            i.focus(window, cx);
        });
        cx.emit(ChatEvent::DraftChanged);
        cx.notify();
        true
    }

    /// Closes the completions. False when there are none.
    pub(super) fn close_completions(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.completions.take() else {
            return false;
        };
        self.dismissed = Some(c.token.range.start);
        cx.notify();
        true
    }

    /// ↑ in an empty composer: the last message again.
    pub(super) fn recall(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.text(cx).is_empty() {
            return false;
        }
        let last = self
            .chat
            .read(cx)
            .transcript()
            .items()
            .rev()
            .find_map(|i| match &i.body {
                ChatBody::User { input, .. } => {
                    Some(without_image_marks(&input.text)).filter(|t| !t.trim().is_empty())
                }
                _ => None,
            });
        let Some(last) = last else { return false };
        self.put_text(&last, window, cx);
        cx.emit(ChatEvent::DraftChanged);
        true
    }

    // ── Drawing ─────────────────────────────────────────────────────────

    pub(super) fn render_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let chat = self.chat.read(cx);
        if let Some(terminal) = chat.state().terminal {
            return div()
                .debug_selector(|| "chat-in-terminal".into())
                .w_full()
                .px(px(14.))
                .py(px(12.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .rounded(radius::XL)
                .border_1()
                .border_color(p.border_strong)
                .bg(p.card)
                .text_size(text::SM)
                .line_height(text::SM_LINE)
                .child(icon(IconName::SquareTerminal, 15., p.quiet).flex_none())
                .child(
                    div()
                        .min_w(px(180.))
                        .flex_1()
                        .child(div().text_color(p.body).child("Open in the terminal"))
                        .child(
                            div()
                                .text_size(text::XS)
                                .line_height(text::XS_LINE)
                                .text_color(p.quiet)
                                .child(
                                    "Continue there. It comes back here when the terminal ends.",
                                ),
                        ),
                )
                .child(
                    button("chat-go-terminal", "Go to the terminal")
                        .debug_selector(|| "chat-go-terminal".into())
                        .outline()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ChatEvent::OpenTerminalPane(terminal))
                        })),
                );
        }
        let placeholder = match chat.state() {
            _ if !chat.connected() => "Not connected".to_owned(),
            _ if chat.working() => "Add instructions while working\u{2026}".to_owned(),
            s if s.read_only => "Ask about this code".to_owned(),
            _ => format!("Message {}\u{2026}", agent_name(&self.info)),
        };
        let ring = p.ring;
        let field = Textarea::new(&self.input)
            .appearance(false)
            .text_size(text::BASE)
            .line_height(px(21.))
            .aria_label("Message")
            .on_paste({
                let this = cx.entity().downgrade();
                move |item, window, cx| {
                    this.update(cx, |v, cx| v.paste(item, window, cx))
                        .unwrap_or(false)
                }
            })
            .token({
                let pasted = self.pasted.clone();
                move |token, _, cx| PastedImages::render_token(&pasted, token, cx)
            });
        if self.placeholder != placeholder {
            self.placeholder.clone_from(&placeholder);
            self.input
                .update(cx, |i, cx| i.set_placeholder(placeholder, window, cx));
        }
        div()
            .relative()
            .w_full()
            .child(
                div()
                    .debug_selector(|| "chat-composer".into())
                    .w_full()
                    .flex()
                    .flex_col()
                    .rounded(radius::XL)
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.field)
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(ring))
                    .children(self.render_attachments(cx))
                    .child(div().px(px(4.)).pt(px(4.)).child(field))
                    .child(self.render_toolbar(cx)),
            )
            .children(self.render_completions(cx))
    }

    fn render_attachments(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.attachments.is_empty() {
            return None;
        }
        let p = cx.palette().clone();
        Some(
            div()
                .px(px(10.))
                .pt(px(10.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(self.attachments.iter().map(|a| {
                    let id = a.id;
                    let sel = format!("chat-attachment:{}", a.name);
                    div()
                        .debug_selector(move || sel)
                        .h(px(24.))
                        .max_w(px(240.))
                        .pl(px(8.))
                        .pr(px(2.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(radius::MD)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.muted)
                        .text_size(text::XS)
                        .text_color(p.soft)
                        .child(icon(
                            if a.is_image() {
                                IconName::FileImage
                            } else {
                                IconName::FileText
                            },
                            12.,
                            p.quiet,
                        ))
                        .child(div().min_w_0().truncate().child(a.name.clone()))
                        .child(
                            icon_button(
                                ("chat-attachment-remove", id),
                                IconName::X,
                                12.,
                                "Remove",
                                cx,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.attachments.retain(|a| a.id != id);
                                    cx.notify();
                                },
                            )),
                        )
                })),
        )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let chat = self.chat.read(cx);
        let (state, catalog) = (chat.state().clone(), chat.catalog().clone());
        let (working, connected) = (chat.working(), chat.connected());
        let ready = self.has_message(cx) && self.can_send(cx);
        let narrow = self.narrow();
        let model = picker(
            "chat-model",
            "Model",
            state.model.as_deref(),
            &catalog.models,
            !connected,
            ChatSetting::Model,
            cx,
        );
        let mode = if state.read_only {
            Some(
                div()
                    .id("chat-read-only")
                    .debug_selector(|| "chat-read-only".into())
                    .px(px(6.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(icon(IconName::Lock, 12., p.faint))
                    .child("Read only")
                    .tip("The agent may look at anything here and change nothing")
                    .into_any_element(),
            )
        } else {
            picker(
                "chat-mode",
                "Permissions",
                state.mode.as_deref(),
                &catalog.modes,
                !connected,
                ChatSetting::Mode,
                cx,
            )
        };
        let can_stop = state.process != ChatProcess::Stopped && connected;
        let this = cx.entity().downgrade();
        let menu = Button::new("chat-menu")
            .ghost()
            .size(px(26.))
            .p(px(0.))
            .debug_selector(|| "chat-menu".into())
            .accessibility_label("More")
            .child(icon(IconName::Ellipsis, 15., p.quiet))
            .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |m: PopupMenu, _, _| {
                let on = |f: fn(&mut Self, &mut Context<Self>)| {
                    let this = this.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        let _ = this.update(cx, f);
                    }
                };
                m.item(
                    PopupMenuItem::new("Open in a terminal")
                        .icon(IconName::SquareTerminal)
                        .disabled(!connected)
                        .on_click(on(Self::open_in_terminal)),
                )
                .item(
                    PopupMenuItem::new("Copy conversation")
                        .icon(IconName::Copy)
                        .on_click(on(|v, cx| {
                            let text = v.conversation_text(cx);
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        })),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Stop the agent's process")
                        .icon(IconName::Square)
                        .disabled(!can_stop)
                        .on_click(on(Self::stop_process)),
                )
            });
        div()
            .px(px(8.))
            .pb(px(8.))
            .pt(px(2.))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                icon_button("chat-attach", IconName::Paperclip, 15., "Attach files", cx)
                    .on_click(cx.listener(|this, _, w, cx| this.pick_files(w, cx))),
            )
            .children(model)
            .children(mode)
            .child(div().flex_1())
            .children(self.render_meter(cx))
            .child(menu)
            .when(working && ready, |d| {
                d.child(
                    quiet_button(
                        "chat-queue",
                        if narrow { "Later" } else { "Send when done" },
                    )
                    .debug_selector(|| "chat-queue".into())
                    .h(px(26.))
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .tooltip("Queue it for when the agent is done (⌘↩)")
                    .on_click(cx.listener(|this, _, w, cx| this.queue(w, cx))),
                )
            })
            .when(working, |d| {
                d.child(
                    round("chat-stop", IconName::Square, "Stop")
                        .debug_selector(|| "chat-stop".into())
                        .outline()
                        .disabled(!connected)
                        .tooltip("Stop (esc)")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.interrupt(cx);
                        })),
                )
            })
            .when(!working || ready, |d| {
                d.child(
                    div().pl(px(4.)).child(
                        round("chat-send", IconName::ArrowUp, "Send")
                            .debug_selector(|| "chat-send".into())
                            .primary_disabled(!ready, cx)
                            .tooltip(if working {
                                "Send now: it is taken at the next step (↩)"
                            } else {
                                "Send (↩)"
                            })
                            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                    ),
                )
            })
    }

    /// How full the context is; a click shows the tokens, limits and cost.
    fn render_meter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = cx.palette();
        let chat = self.chat.read(cx);
        let s = chat.state();
        let context = s.context.filter(|c| c.max > 0);
        if context.is_none() && s.limits.is_empty() && s.cost_micros == 0 {
            return None;
        }
        let percent = context.map_or(0., |c| (c.used as f32 / c.max as f32 * 100.).min(100.));
        let limit = s.limits.iter().map(|l| l.used_percent).max().unwrap_or(0);
        let reached = s.limits.iter().any(|l| l.reached);
        let color = if reached || percent >= 95. {
            p.destructive
        } else if limit >= 90 || percent >= 80. {
            p.status_wait
        } else {
            p.quiet
        };
        let trigger = Button::new("chat-meter")
            .ghost()
            .h(px(26.))
            .px(px(6.))
            .debug_selector(|| "chat-meter".into())
            .accessibility_label(format!("Context: {percent:.0}% used"))
            .tooltip("Context and usage")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(
                        ProgressCircle::new("chat-context")
                            .with_size(px(13.))
                            .color(color)
                            .value(percent),
                    )
                    .when(!self.narrow(), |d| d.child(format!("{percent:.0}%"))),
            );
        let chat = self.chat.clone();
        Some(
            Popover::new("chat-usage")
                .anchor(gpui::Anchor::BottomRight)
                .offset(px(6.))
                .p_0()
                .trigger(trigger)
                .content(move |_, _, cx| usage(chat.read(cx), cx))
                .into_any_element(),
        )
    }

    fn render_completions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let c = self.completions.as_ref()?;
        let p = cx.palette().clone();
        let rows = c.items.iter().enumerate().map(|(i, item)| {
            let on = i == c.active;
            let (strong, hover) = (p.hover_strong, p.hover);
            let base = div()
                .id(("chat-completion", i))
                .debug_selector(move || format!("chat-completion:{i}"))
                .px(px(8.))
                .min_h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(radius::MD)
                .cursor_pointer()
                .map(|d| {
                    if on {
                        d.bg(strong)
                    } else {
                        d.hover(move |s| s.bg(hover))
                    }
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.take_completion(Some(i), w, cx);
                }));
            match item {
                Completion::File(f) => {
                    let (dir, name) = f.rsplit_once('/').unwrap_or(("", f));
                    base.child(icon(file_icon(f), 13., p.quiet).flex_none())
                        .child(div().flex_none().text_color(p.body).child(name.to_owned()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text::XS)
                                .text_color(p.faint)
                                .child(dir.to_owned()),
                        )
                }
                Completion::Command(k) => base
                    .child(
                        div()
                            .flex_none()
                            .font_family(MONO_FONT)
                            .text_size(text::XS)
                            .text_color(p.body)
                            .child(format!("/{}", k.name)),
                    )
                    .when(!k.hint.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .font_family(MONO_FONT)
                                .text_size(text::XS)
                                .text_color(p.faint)
                                .child(k.hint.clone()),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(text::XS)
                            .text_color(p.quiet)
                            .child(k.description.clone()),
                    ),
            }
        });
        Some(deferred(
            div()
                .absolute()
                .bottom(relative(1.))
                .left_0()
                .right_0()
                .pb(px(6.))
                .child(
                    div()
                        .id("chat-completions")
                        .occlude()
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .track_scroll(&c.scroll)
                        .p(px(4.))
                        .rounded(radius::LG)
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.popover)
                        .shadow_lg()
                        .text_size(text::SM)
                        .children(rows),
                ),
        ))
    }

    /// What goes on beside the conversation, a line each.
    pub(super) fn render_strips(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let p = cx.palette().clone();
        let chat = self.chat.read(cx);
        let s = chat.state().clone();
        let (loaded, connected) = (chat.loaded(), chat.connected());
        let error = chat.error().map(|e| e.message.clone());
        let mut lines: Vec<AnyElement> = Vec::new();
        if loaded {
            if let Some(e) = error {
                lines.push(
                    strip_line(IconName::CircleAlert, p.status_err_text)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(p.status_err_text)
                                .child(format!("Out of date: {e}")),
                        )
                        .child(small_link("chat-retry", "Try again", cx).on_click(
                            cx.listener(|this, _, _, cx| this.chat.update(cx, |c, cx| c.retry(cx))),
                        ))
                        .into_any_element(),
                );
            } else if !connected {
                lines.push(
                    strip_line(IconName::Unplug, p.quiet)
                        .debug_selector(|| "chat-offline".into())
                        .text_color(p.quiet)
                        .child(
                            "Not connected. The agent goes on; you see it once the host is back.",
                        )
                        .into_any_element(),
                );
            } else if s.process == ChatProcess::Starting {
                lines.push(
                    strip_line(IconName::CircleDashed, p.quiet)
                        .text_color(p.quiet)
                        .child("Starting the agent")
                        .into_any_element(),
                );
            }
        }
        // A list that is done says nothing any more.
        let todos = s.todos.iter().any(|t| t.state != ChatTodoState::Done);
        if todos {
            let open = self.strip == Some(Strip::Todos);
            let now = s
                .todos
                .iter()
                .find(|t| t.state == ChatTodoState::Active)
                .or_else(|| s.todos.iter().find(|t| t.state == ChatTodoState::Pending))
                .map(|t| t.text.clone())
                .unwrap_or_default();
            lines.push(
                self.strip_head("chat-todos", Strip::Todos, IconName::ListTodo, cx)
                    .child(
                        div()
                            .flex_none()
                            .text_color(p.quiet)
                            .child(todo_count(&s.todos)),
                    )
                    .when(!open, |d| {
                        d.child(div().min_w_0().truncate().text_color(p.soft).child(now))
                    })
                    .child(super::tools::chevron(open, &p))
                    .into_any_element(),
            );
            if open {
                lines.push(
                    div()
                        .id("chat-todos-list")
                        .pl(px(21.))
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .child(todo_list(&s.todos, &p))
                        .into_any_element(),
                );
            }
        }
        if !s.background.is_empty() {
            let open = self.strip == Some(Strip::Background);
            let n = s.background.len();
            lines.push(
                self.strip_head("chat-background", Strip::Background, IconName::Clock, cx)
                    .child(
                        div()
                            .flex_none()
                            .text_color(p.quiet)
                            .child(format!("{n} in the background")),
                    )
                    .when(!open, |d| {
                        let first = s.background[0].title.clone();
                        d.child(div().min_w_0().truncate().text_color(p.soft).child(first))
                    })
                    .child(super::tools::chevron(open, &p))
                    .into_any_element(),
            );
            if open {
                let now = now_ms();
                lines.extend(s.background.iter().map(|t| {
                    div()
                        .pl(px(21.))
                        .flex()
                        .gap(px(8.))
                        .text_size(text::SM)
                        .line_height(text::SM_LINE)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(p.soft)
                                .child(t.title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(p.faint)
                                .child(took(now.saturating_sub(t.started_ms))),
                        )
                        .into_any_element()
                }));
            }
        }
        lines.extend(self.queued.iter().map(|q| {
            let id = q.id;
            strip_line(IconName::CornerDownRight, p.faint)
                .debug_selector(move || format!("chat-queued:{id}"))
                .child(div().flex_none().text_color(p.quiet).child("When done"))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_color(p.soft)
                        .child(q.text.lines().next().unwrap_or_default().to_owned()),
                )
                .child(
                    icon_button(("chat-queued-edit", id), IconName::Pencil, 12., "Edit", cx)
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::EditQueued(id))),
                        ),
                )
                .child(
                    icon_button(("chat-queued-cancel", id), IconName::X, 12., "Remove", cx)
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::CancelQueued(id))),
                        ),
                )
                .into_any_element()
        }));
        (!lines.is_empty()).then(|| {
            div()
                .w_full()
                .px(px(12.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .children(lines)
        })
    }

    fn strip_head(
        &self,
        id: &'static str,
        strip: Strip,
        name: IconName,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let p = cx.palette();
        strip_line(name, p.quiet)
            .id(id)
            .debug_selector(move || id.into())
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.strip = (this.strip != Some(strip)).then_some(strip);
                cx.notify();
            }))
    }
}

/// The context, limits and cost of `chat`, a line each.
fn usage(chat: &Chat, cx: &gpui::App) -> Div {
    let p = cx.palette();
    let s = chat.state();
    let line = |what: &'static str, n: String| {
        div()
            .flex()
            .justify_between()
            .gap(px(16.))
            .child(div().text_color(p.quiet).child(what))
            .child(div().text_color(p.body).child(n))
    };
    let now = now_ms();
    let mut lines = Vec::new();
    if let Some(c) = s.context.filter(|c| c.max > 0) {
        let tokens = |n| format!("{} tokens", format_tokens(n));
        lines.push(line("Context used", tokens(c.used)));
        lines.push(line("Context free", tokens(c.max.saturating_sub(c.used))));
        lines.push(line("Context size", tokens(c.max)));
    }
    if s.cost_micros > 0 {
        lines.push(line(
            "Cost so far",
            format!("about {}", format_usd(s.cost_micros)),
        ));
    }
    if let Some(plan) = &chat.catalog().plan {
        lines.push(line("Plan", plan.clone()));
    }
    lines.extend(
        s.limits
            .iter()
            .map(|l| div().text_color(p.quiet).child(local_limit_line(l, now))),
    );
    div()
        .debug_selector(|| "chat-usage".into())
        .w(px(260.))
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .children(lines)
}

/// A round button with an icon.
fn round(id: &'static str, name: IconName, label: &'static str) -> Button {
    Button::new(id)
        .size(px(28.))
        .p(px(0.))
        .rounded(px(14.))
        .accessibility_label(label)
        .icon(gpui_component::Icon::new(name).with_size(px(16.)))
}

/// A choice from the catalog; None when there is nothing to say.
fn picker(
    id: &'static str,
    heading: &'static str,
    value: Option<&str>,
    options: &[ChatOption],
    off: bool,
    setting: fn(String) -> ChatSetting,
    cx: &mut Context<ChatView>,
) -> Option<AnyElement> {
    let p = cx.palette();
    let label = match options.iter().find(|o| Some(o.value.as_str()) == value) {
        Some(o) => o.label.clone(),
        None => value
            .map(str::to_owned)
            .or_else(|| (!options.is_empty()).then(|| heading.to_owned()))?,
    };
    let (options, now) = (options.to_vec(), value.map(str::to_owned));
    let this = cx.entity().downgrade();
    let pick = Button::new(id)
        .ghost()
        .h(px(26.))
        .px(px(6.))
        .min_w_0()
        .disabled(off || options.is_empty())
        .debug_selector(move || id.into())
        .accessibility_label(SharedString::from(format!("{heading}: {label}")))
        .child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(4.))
                .text_size(text::XS)
                .text_color(p.quiet)
                .child(div().min_w_0().max_w(px(150.)).truncate().child(label))
                .child(icon(IconName::ChevronDown, 11., p.faint).flex_none()),
        )
        .dropdown_menu_with_anchor(gpui::Anchor::BottomLeft, move |m: PopupMenu, _, _| {
            let mut m = m
                .min_w(px(280.))
                .max_w(px(280.))
                .max_h(px(380.))
                .scrollable(true)
                .item(PopupMenuItem::label(heading));
            for (i, o) in options.iter().enumerate() {
                let (this, value) = (this.clone(), o.value.clone());
                let on = now.as_deref() == Some(o.value.as_str());
                let o = o.clone();
                m = m.item(
                    PopupMenuItem::element(move |_, cx| {
                        option_row(&o, on, format!("{id}:{i}"), cx)
                    })
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |v, cx| v.set_option(setting(value.clone()), cx));
                    }),
                );
            }
            m
        });
    Some(div().min_w_0().child(pick).into_any_element())
}

fn option_row(o: &ChatOption, on: bool, sel: String, cx: &gpui::App) -> Div {
    let p = cx.palette();
    div()
        .debug_selector(move || sel)
        .w(px(250.))
        .py(px(3.))
        .flex()
        .items_start()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_size(text::SM)
                        .line_height(px(19.))
                        .text_color(p.body)
                        .child(o.label.clone()),
                )
                .when(!o.description.is_empty(), |d| {
                    d.child(
                        div()
                            .whitespace_normal()
                            .text_size(text::XS)
                            .line_height(px(17.))
                            .text_color(p.quiet)
                            .child(o.description.clone()),
                    )
                }),
        )
        .when(on, |d| {
            d.child(
                div()
                    .flex_none()
                    .pt(px(3.))
                    .child(icon(IconName::Check, 13., p.link)),
            )
        })
}
