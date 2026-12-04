//! FolderPathInput.tsx: the Add project / workspace dialogs' folder field.
//! A text input that lists matching subfolders of the selected host (any
//! host, over `list_dirs`) while the user types, git repositories marked.
//! ↑↓ move through the list, Enter or Tab picks; a picked folder ends in
//! `/` so its own subfolders show next; Escape closes the list (not the
//! dialog). Plain input on hosts that are not connected or run a civetd
//! older than `LIST_DIRS_MIN_DAEMON_VERSION`.

use std::collections::HashMap;
use std::time::Duration;

use civet_proto::HostDir;
use gpui::prelude::*;
use gpui::{
    App, Context, Entity, EventEmitter, Focusable as _, MouseButton, ScrollHandle, SharedString,
    Subscription, Task, Window, deferred, div, px,
};
use gpui_component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp,
};

use crate::app_state::AppState;
use crate::logic::folder_complete::{
    FolderQuery, LIST_DIRS_MIN_DAEMON_VERSION, complete_folder, folder_query, match_folders,
};
use crate::models::floating::version_at_least;
use crate::theme::ActivePalette as _;
use crate::views::chrome::{IconName, icon};

/// Most suggestions shown at once.
pub const MAX_SHOWN: usize = 200;

/// How long typing must pause in a directory before it is listed.
pub const LIST_DELAY: Duration = Duration::from_millis(80);

/// A directory's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Loading,
    Dirs(Vec<HostDir>),
    /// Listing failed; retried only after moving to another directory and
    /// back, never in a loop.
    Failed,
}

/// What the field tells its dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderInputEvent {
    Change(String),
    /// Enter with no suggestion picked: submit the form.
    Submit,
}

/// The folder field.
pub struct FolderPathInput {
    state: AppState,
    host_id: String,
    input: Entity<InputState>,
    /// By `host\0dir`.
    listings: HashMap<String, Listing>,
    focused: bool,
    dismissed: bool,
    active: Option<usize>,
    disabled: bool,
    scroll: ScrollHandle,
    pending: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for FolderPathInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderPathInput")
            .field("host_id", &self.host_id)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<FolderInputEvent> for FolderPathInput {}

impl FolderPathInput {
    pub fn new(
        host_id: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = AppState::global(cx).clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.to_owned()));
        let subs = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => this.changed(window, cx),
                    InputEvent::Focus => {
                        this.focused = true;
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.focused = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => cx.emit(FolderInputEvent::Submit),
                },
            ),
            cx.observe(&state.store, |this, _, cx| {
                this.sync(cx);
                cx.notify();
            }),
        ];
        Self {
            state,
            host_id: host_id.to_owned(),
            input,
            listings: HashMap::new(),
            focused: false,
            dismissed: false,
            active: None,
            disabled: false,
            scroll: ScrollHandle::new(),
            pending: None,
            _subs: subs,
        }
    }

    pub fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn set_value(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_value(value.to_owned(), window, cx));
        self.changed(window, cx);
    }

    pub fn set_placeholder(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_placeholder(text.to_owned(), window, cx));
    }

    pub fn set_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.host_id = host_id.to_owned();
        self.changed(window, cx);
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// The host lists directories (connected, a new enough daemon).
    fn supported(&self, cx: &App) -> bool {
        let store = self.state.store.read(cx);
        store.hosts.get(&self.host_id).is_some_and(|h| {
            h.connected()
                && h.daemon_version
                    .as_deref()
                    .is_some_and(|v| version_at_least(v, LIST_DIRS_MIN_DAEMON_VERSION))
        })
    }

    fn query(&self, cx: &App) -> Option<FolderQuery> {
        if !self.supported(cx) {
            return None;
        }
        folder_query(&self.value(cx))
    }

    fn key(&self, q: &FolderQuery) -> String {
        format!("{}\0{}", self.host_id, q.dir)
    }

    /// The suggestions for what is typed.
    pub fn matches(&self, cx: &App) -> Vec<HostDir> {
        let Some(q) = self.query(cx) else {
            return Vec::new();
        };
        match self.listings.get(&self.key(&q)) {
            Some(Listing::Dirs(dirs)) => match_folders(dirs, &q.prefix)
                .into_iter()
                .take(MAX_SHOWN)
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The list shows.
    pub fn is_open(&self, cx: &App) -> bool {
        self.focused && !self.dismissed && !self.matches(cx).is_empty()
    }

    pub fn active(&self) -> Option<usize> {
        self.active
    }

    pub fn listing(&self, dir: &str) -> Option<&Listing> {
        self.listings.get(&format!("{}\0{dir}", self.host_id))
    }

    /// A directory's listing as if the host had sent it.
    #[cfg(test)]
    pub fn set_listing(&mut self, dir: &str, dirs: Vec<HostDir>) {
        self.listings
            .insert(format!("{}\0{dir}", self.host_id), Listing::Dirs(dirs));
    }

    fn changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.active = None;
        self.dismissed = false;
        self.sync(cx);
        cx.emit(FolderInputEvent::Change(self.value(cx)));
        cx.notify();
    }

    /// Lists the typed directory once, shortly after typing stops in it.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let key = self.query(cx).map(|q| (self.key(&q), q.dir));
        // A failed directory is tried again after moving away and back.
        let cur = key.as_ref().map(|(k, _)| k.clone());
        self.listings
            .retain(|k, l| *l != Listing::Failed || Some(k) == cur.as_ref());
        let Some((key, dir)) = key else {
            self.pending = None;
            return;
        };
        if self.listings.contains_key(&key) {
            return;
        }
        let (client, host) = (self.state.client.clone(), self.host_id.clone());
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LIST_DELAY).await;
            let call = this.update(cx, |this, cx| {
                this.listings.insert(key.clone(), Listing::Loading);
                cx.notify();
                client.call(move |m| async move { m.list_dirs(&host, dir).await })
            });
            let Ok(call) = call else { return };
            let r = call.await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(l) => {
                        this.listings.insert(key, Listing::Dirs(l.dirs));
                    }
                    Err(_) => {
                        // Failing after the user moved on: forget it, so
                        // coming back retries.
                        let here = this.query(cx).map(|q| this.key(&q));
                        if here.as_deref() == Some(key.as_str()) {
                            this.listings.insert(key, Listing::Failed);
                        } else {
                            this.listings.remove(&key);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Picks suggestion `i`: the path completes to it (with a `/`).
    pub fn pick(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.query(cx) else { return };
        let Some(d) = self.matches(cx).into_iter().nth(i) else {
            return;
        };
        let path = complete_folder(&q, &d.name);
        self.set_value(&path, window, cx);
        self.focus(window, cx);
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let n = self.matches(cx).len();
        if !self.is_open(cx) {
            if self.dismissed && n > 0 {
                self.dismissed = false;
                cx.notify();
                return true;
            }
            return false;
        }
        self.active = Some(match (self.active, down) {
            (None, true) => 0,
            (Some(a), true) => (a + 1) % n,
            (None | Some(0), false) => n - 1,
            (Some(a), false) => a - 1,
        });
        if let Some(a) = self.active {
            self.scroll.scroll_to_item(a);
        }
        cx.notify();
        true
    }
}

impl Render for FolderPathInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Focus events only fire on a change seen after a frame; a field
        // focused as its dialog opens has none.
        self.focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let p = cx.palette().clone();
        let open = self.is_open(cx);
        let matches = if open { self.matches(cx) } else { Vec::new() };
        let active = self.active;
        let hs = p.hover_strong;
        let list = open.then(|| {
            let rows = matches.iter().enumerate().map(|(i, d)| {
                div()
                    .id(SharedString::from(format!("folder-option:{}", d.name)))
                    .debug_selector({
                        let s = format!("folder-option:{}", d.name);
                        move || s
                    })
                    .h(px(26.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(4.))
                    .px(px(8.))
                    .text_size(kit::theme::text::SM)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hs))
                    .when(active == Some(i), |d| d.bg(hs))
                    // Keep focus in the input.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, w, cx| this.pick(i, w, cx)))
                    .child(if d.git_repo {
                        icon(IconName::FolderGit2, 14., p.quiet)
                    } else {
                        icon(IconName::Folder, 14., p.faint)
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(kit::theme::MONO_FONT)
                            .child(d.name.clone()),
                    )
                    .when(d.git_repo, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .rounded(px(3.))
                                .bg(p.muted)
                                .px(px(5.))
                                .text_size(kit::theme::text::XXS)
                                .line_height(px(16.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(p.body)
                                .child("git"),
                        )
                    })
            });
            deferred(
                div()
                    .id("folder-list")
                    .debug_selector(|| "folder-list".into())
                    .absolute()
                    .top_full()
                    .left_0()
                    .right_0()
                    .mt(px(4.))
                    .max_h(px(232.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .rounded(kit::theme::radius::LG)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.popover)
                    .p(px(4.))
                    .shadow_lg()
                    .occlude()
                    .children(rows),
            )
            .with_priority(1)
        });
        div()
            .id("folder-path-input")
            .debug_selector(|| "folder-path-input".into())
            .relative()
            .min_w_0()
            .flex_1()
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.step(true, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.step(false, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, e: &Enter, w, cx| {
                if e.secondary || !this.is_open(cx) {
                    return;
                }
                if let Some(a) = this.active {
                    cx.stop_propagation();
                    this.pick(a, w, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, w, cx| {
                if this.is_open(cx) {
                    cx.stop_propagation();
                    let a = this.active.unwrap_or(0);
                    this.pick(a, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.is_open(cx) {
                    this.dismissed = true;
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .child(
                Input::new(&self.input)
                    // `Input::h` sizes only multi-line inputs: pin the field's height.
                    .min_h(px(32.))
                    .max_h(px(32.))
                    .font_family(kit::theme::MONO_FONT)
                    .text_size(kit::theme::text::SM)
                    .disabled(self.disabled),
            )
            .children(list)
    }
}
