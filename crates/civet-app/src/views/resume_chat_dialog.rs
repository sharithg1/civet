//! "Resume a conversation": Claude's past conversations in a worktree
//! (`Store::chat_sessions`), newest first, filtered by what is typed. ↩ or
//! a click goes on with one: in the thread that has it, else in a new
//! thread with its history.

use civet_proto::ChatSession;
use gpui::prelude::*;
use gpui::{Context, Entity, KeyDownEvent, ScrollHandle, SharedString, Subscription, Window};
use gpui::{div, px};
use gpui_component::input::{Input, InputEvent, InputState};

use super::dialogs::{busy_line, error_line, header, note, scrim, surface};
use crate::actions::Dismiss;
use crate::app_state::AppState;
use crate::logic::worktree_view::{ago, now_ms, worktree_branch};
use crate::models::layout::WorktreeRef;
use crate::theme::ActivePalette as _;

/// The dialog.
pub struct ResumeChatDialog {
    state: AppState,
    target: WorktreeRef,
    filter: Entity<InputState>,
    /// None while they load.
    sessions: Option<Vec<ChatSession>>,
    error: Option<String>,
    /// Into [`Self::shown`].
    selected: usize,
    /// One is being resumed.
    busy: bool,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ResumeChatDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResumeChatDialog")
            .field("target", &self.target)
            .field("sessions", &self.sessions)
            .finish_non_exhaustive()
    }
}

impl ResumeChatDialog {
    pub fn new(target: &WorktreeRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        filter.update(cx, |f, cx| f.focus(window, cx));
        let subs = vec![cx.subscribe(&filter, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.selected = 0;
                cx.notify();
            }
        })];
        let list = state
            .store
            .read(cx)
            .chat_sessions(&target.host_id, &target.worktree, cx);
        cx.spawn(async move |this, cx| {
            let r = list.await;
            let _ = this.update(cx, |this, cx| this.loaded(r.map_err(|e| e.message), cx));
        })
        .detach();
        Self {
            state,
            target: target.clone(),
            filter,
            sessions: None,
            error: None,
            selected: 0,
            busy: false,
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    /// The list arrived.
    pub fn loaded(&mut self, r: Result<Vec<ChatSession>, String>, cx: &mut Context<Self>) {
        match r {
            Ok(list) => self.sessions = Some(list),
            Err(e) => {
                self.sessions = Some(Vec::new());
                self.error = Some(e);
            }
        }
        cx.notify();
    }

    /// The conversations the filter leaves.
    pub fn shown(&self, cx: &gpui::App) -> Vec<ChatSession> {
        let q = self.filter.read(cx).value().trim().to_lowercase();
        self.sessions
            .iter()
            .flatten()
            .filter(|s| s.title.to_lowercase().contains(&q))
            .cloned()
            .collect()
    }

    fn close(&self, cx: &mut Context<Self>) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_resume_chat(None, cx));
    }

    /// Goes on with the `i`th conversation shown.
    pub fn resume(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(session) = self.shown(cx).get(i).cloned().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let t = self.target.clone();
        let task = self.state.store.update(cx, |s, cx| {
            s.resume_chat(&t.host_id, &t.worktree, session, cx)
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok(()) => {
                        this.state
                            .layout
                            .update(cx, |l, cx| l.set_new_thread(None, cx));
                        this.close(cx);
                    }
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.shown(cx).len();
        match e.keystroke.key.as_str() {
            "escape" => self.close(cx),
            "down" if n > 0 => self.selected = (self.selected + 1).min(n - 1),
            "up" => self.selected = self.selected.saturating_sub(1),
            "enter" => self.resume(self.selected, cx),
            _ => return,
        }
        self.scroll.scroll_to_item(self.selected);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for ResumeChatDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let place = self
            .state
            .store
            .read(cx)
            .worktree(&self.target.host_id, &self.target.worktree)
            .map(worktree_branch)
            .unwrap_or_default();
        let shown = self.shown(cx);
        let now = now_ms();
        let (hover, on) = (p.hover, p.hover_strong);
        let rows = shown.iter().enumerate().map(|(i, s)| {
            div()
                .id(SharedString::from(format!("resume-{}", s.id)))
                .debug_selector(move || format!("resume-{i}"))
                .flex_none()
                .h(px(32.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(kit::theme::radius::MD)
                .cursor_pointer()
                .hover(move |d| d.bg(hover))
                .when(i == self.selected, |d| d.bg(on))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.body)
                        .child(s.title.lines().next().unwrap_or_default().to_owned()),
                )
                .when(s.pane.is_some(), |d| {
                    d.child(div().text_color(p.dim).child("Open"))
                })
                .child(div().text_color(p.dim).child(ago(s.updated_ms, now)))
                .on_click(cx.listener(move |this, _, _, cx| this.resume(i, cx)))
        });
        let empty = match &self.sessions {
            None => Some(busy_line("Looking for conversations…", cx)),
            Some(_) if self.error.is_some() => None,
            Some(l) if l.is_empty() => Some(note("No past conversations here.", cx)),
            Some(_) if shown.is_empty() => Some(note("None match.", cx)),
            Some(_) => None,
        };
        let this = cx.entity().downgrade();
        scrim(
            "resume-chat-scrim",
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.close(cx));
            },
            cx,
        )
        .child(
            surface("resume-chat-dialog", 560., cx)
                .gap(px(10.))
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
                .capture_key_down(cx.listener(Self::on_key))
                .child(header(
                    "Resume a conversation",
                    format!("Claude's past conversations in {place}."),
                    cx,
                ))
                .child(Input::new(&self.filter))
                .children(empty)
                .child(
                    div()
                        .id("resume-chat-list")
                        .max_h(px(320.))
                        .flex()
                        .flex_col()
                        .text_size(kit::theme::text::SM)
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(rows),
                )
                .when(self.busy, |d| d.child(busy_line("Resuming…", cx)))
                .children(self.error.clone().map(|e| error_line(e, cx))),
        )
    }
}
