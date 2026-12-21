//! `TerminalView`: one attached pane (pane-controller.ts). Records from the
//! pane's channel → [`Screen`]; keys, text input (IME), the mouse and the
//! clipboard → the pane's input; the element's fitted size → a debounced
//! `resize_pane` (the screen resizes when the daemon's record says so: the
//! server's size is authoritative).
//!
//! Also what xterm and its addons did around the grid: find (the search
//! addon), links (OSC 8, URLs, file paths), the blinking cursor, focus
//! reports (`?1004`), ⌥-click cursor moves, the scrollbar, image paste,
//! Paste as File, file drops and the lazy scrollback pager.
//!
//! A read-only view ([`TerminalView::read_only`]) is the history view's
//! terminal: no input, a bar cursor, its own rows.

use std::cell::Cell as StdCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use civet_client::hosts::HostFile;
use civet_proto::TermSize;
use civet_term::{CursorShape, MouseMode};
use futures::StreamExt as _;
use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, Context, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _,
    Styled, Subscription, Task, UTF16Selection, Window, actions, div, px,
};

use super::element::{Geometry, GeometryCell, Padding, SliderLook, TerminalElement};
use super::events::Toast;
use super::keys::{self, KeyModes};
use super::links::{FileResolver, LINK_CLICK_WAIT, Link, LinkTarget, link_at, path_at};
use super::options::{
    ALT_CLICK_MOVE_CURSOR_TIME, CURSOR_BLINK_IDLE, CURSOR_BLINK_INTERVAL, FAST_SCROLL_SENSITIVITY,
    FIND_REFRESH_DELAY, RESIZE_DEBOUNCE, SCROLL_SENSITIVITY,
};
use super::screen::{Point as CellPoint, Screen, SelectionMode};
use super::scrollback::ScrollbackPager;
use super::search::{Find, FindAction, FindOptions, Match};
use crate::logic::file_drop::{
    DropChunk, clipboard_image_name, drop_chunks, is_large_paste, paste_file_name,
};
use crate::theme::ActivePalette as _;

pub use super::io::{PaneIo, RecordingIo};
pub use super::options::SCROLLBAR_WIDTH;

/// input-queue.ts `INPUT_ERROR_INTERVAL_MS`: at most one input error toast
/// per this long.
pub const INPUT_ERROR_INTERVAL: Duration = Duration::from_millis(5000);

/// [`ViewEvent::Input`] is emitted at most this often.
pub const INPUT_EVENT_INTERVAL: Duration = Duration::from_secs(30);
/// How long the slider stays after a scroll with the pointer elsewhere
/// (VS Code's scrollbar fade).
const SLIDER_LINGER: Duration = Duration::from_millis(800);
/// Gaps the pane remembers (TerminalPane.tsx keeps the last 10).
const MAX_GAPS: usize = 10;
/// The history view's local scrollback (HistoryView.tsx `scrollback`).
pub const HISTORY_SCROLLBACK_ROWS: usize = 100_000;

actions!(
    terminal,
    [
        /// ⌘C: copy the selection (nothing without one; ^C is Ctrl+C).
        Copy,
        /// ⌘V: paste the clipboard's text (bracketed when the program
        /// asks), or upload an image on it and paste its path.
        Paste,
        /// ⌘A: select everything kept locally.
        SelectAll,
        /// ⌘F (Ctrl+Shift+F off macOS): open the find bar, or focus it and
        /// select its query.
        FindOpen,
        /// ⌘G / ↩ in the find bar: next match.
        FindNext,
        /// ⇧⌘G / ⇧↩ in the find bar: previous match.
        FindPrevious,
        /// Esc in the find bar: close it.
        FindClose,
    ]
);

/// What a [`TerminalView`] reports to its pane.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    /// Find results changed without a search (output re-highlighted).
    FindResults,
    /// An `http(s)` link was clicked.
    OpenUrl(String),
    /// A file link was clicked at `position` (window coordinates): the
    /// pane shows its menu there.
    FileLink {
        file: HostFile,
        line: Option<u32>,
        position: gpui::Point<Pixels>,
    },
    /// An error for the pane's toast ("input: …", "paste image: …").
    Error(String),
    /// A toast with its own title (drop failures).
    Toast(Toast),
    /// A large plain paste (the Paste as File tip).
    LargePaste,
    /// The pane's channel closed.
    Closed,
    /// The user scrolled to (or past) the top of the local scrollback.
    ScrollTop,
    /// History skipped by coalescing (`HISTORY_GAP`).
    Gap(Range<u64>),
    /// OSC 0/2 title.
    TitleChanged(String),
    /// The terminal took focus.
    Focused,
    /// The user typed or pasted into the pane (at most once per
    /// [`INPUT_EVENT_INTERVAL`]).
    Input,
    /// Bytes went to the pane from the user: every time, with whether
    /// they submit a line (↩).
    Sent { submit: bool },
}

/// Timings for the Phase 0 measurements (docs/GPUI-PORT.md): how long the
/// element takes to lay out a frame, and keystroke → frame with the echo.
#[derive(Debug, Default)]
pub struct FrameStats {
    /// Prepaint durations (µs) of recent frames.
    prepaint_us: std::cell::RefCell<Vec<u32>>,
    /// Keystroke sent at; cleared when the next changed screen is laid out.
    pending_input: StdCell<Option<Instant>>,
    /// A record changed the screen since the input was sent.
    changed_after_input: StdCell<bool>,
    /// Keystroke → first frame with a changed screen (µs).
    input_latency_us: std::cell::RefCell<Vec<u32>>,
    /// Keystroke → the echo's record applied to the screen (µs): the
    /// network + daemon path, without the frame.
    input_to_applied_us: std::cell::RefCell<Vec<u32>>,
    /// Keystroke sent at, until a record changes the screen.
    pending_echo: StdCell<Option<Instant>>,
    /// Record received → frame laid out (µs).
    record_to_frame_us: std::cell::RefCell<Vec<u32>>,
    record_at: StdCell<Option<Instant>>,
}

/// Samples each series keeps: the oldest half goes when it fills, so a
/// pane nobody reads the stats of stays bounded.
const MAX_SAMPLES: usize = 4096;

fn push_sample(v: &std::cell::RefCell<Vec<u32>>, sample: u32) {
    let mut v = v.borrow_mut();
    if v.len() >= MAX_SAMPLES {
        v.drain(..MAX_SAMPLES / 2);
    }
    v.push(sample);
}

fn micros(d: Duration) -> u32 {
    u32::try_from(d.as_micros()).unwrap_or(u32::MAX)
}

impl FrameStats {
    pub fn record_prepaint(&self, d: Duration) {
        push_sample(&self.prepaint_us, micros(d));
        let now = Instant::now();
        if let Some(at) = self.record_at.take() {
            push_sample(&self.record_to_frame_us, micros(now.duration_since(at)));
        }
        if self.changed_after_input.get()
            && let Some(at) = self.pending_input.take()
        {
            self.changed_after_input.set(false);
            push_sample(&self.input_latency_us, micros(now.duration_since(at)));
        }
    }

    fn input_sent(&self) {
        if self.pending_echo.get().is_none() {
            self.pending_echo.set(Some(Instant::now()));
        }
        if self.pending_input.get().is_none() {
            self.pending_input.set(Some(Instant::now()));
            self.changed_after_input.set(false);
        }
    }

    fn record_applied(&self, changed: bool, received: Instant) {
        if changed {
            if self.record_at.get().is_none() {
                self.record_at.set(Some(received));
            }
            if self.pending_input.get().is_some() {
                self.changed_after_input.set(true);
            }
            if let Some(at) = self.pending_echo.take() {
                push_sample(
                    &self.input_to_applied_us,
                    micros(received.duration_since(at)),
                );
            }
        }
    }

    /// (p50, p95, max, count) of each series, in µs: prepaint,
    /// input → frame, record → frame, input → record applied.
    pub fn summary(&self) -> [(u32, u32, u32, usize); 4] {
        [
            percentiles(&self.prepaint_us.borrow()),
            percentiles(&self.input_latency_us.borrow()),
            percentiles(&self.record_to_frame_us.borrow()),
            percentiles(&self.input_to_applied_us.borrow()),
        ]
    }

    pub fn reset(&self) {
        self.prepaint_us.borrow_mut().clear();
        self.input_latency_us.borrow_mut().clear();
        self.record_to_frame_us.borrow_mut().clear();
        self.input_to_applied_us.borrow_mut().clear();
    }
}

fn percentiles(v: &[u32]) -> (u32, u32, u32, usize) {
    if v.is_empty() {
        return (0, 0, 0, 0);
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let at = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
    (at(0.5), at(0.95), s[s.len() - 1], s.len())
}

/// The arrow keys that move the shell's cursor from `from` to `to` (both
/// on the screen: row, col), as xterm's `moveToCellSequence` for
/// `altClickMovesCursor`. In the normal buffer a shell only understands
/// left / right, so the cursor walks along the rows; in the alternate
/// buffer (an editor) it goes up / down, then across.
pub fn cursor_move_keys(
    from: (u16, u16),
    to: (u16, u16),
    cols: u16,
    alt_screen: bool,
) -> Vec<&'static str> {
    let (fr, fc) = (i32::from(from.0), i32::from(from.1));
    let (tr, tc) = (i32::from(to.0), i32::from(to.1));
    let cols = i32::from(cols);
    let mut out = Vec::new();
    let mut push = |key: &'static str, n: i32| {
        for _ in 0..n.max(0) {
            out.push(key);
        }
    };
    if alt_screen {
        if tr < fr {
            push("up", fr - tr);
        } else {
            push("down", tr - fr);
        }
        if tc < fc {
            push("left", fc - tc);
        } else {
            push("right", tc - fc);
        }
    } else if fr == tr {
        if tc < fc {
            push("left", fc - tc);
        } else {
            push("right", tc - fc);
        }
    } else if tr > fr {
        push("right", (cols - fc) + (tr - fr - 1) * cols + tc);
    } else {
        push("left", fc + (fr - tr - 1) * cols + (cols - tc));
    }
    out
}

/// A [`link_modifier`] press while the program reports the mouse
/// ([`TerminalView::link_press`]).
struct LinkPress {
    /// The link pressed on, or None for a path not answered for yet.
    link: Option<Link>,
    /// The path pressed on when it had no answer yet.
    path: Option<String>,
    /// The first click of a series: a double click opens nothing again.
    first: bool,
}

/// A link click waiting for the host's answer about `path`, printed at
/// `cell` (buffer rows keep their numbers as output scrolls).
struct PendingLinkClick {
    path: String,
    cell: CellPoint,
    position: gpui::Point<Pixels>,
    deadline: Instant,
}

/// A left press on the grid, for ⌥-click and link activation on release.
#[derive(Debug, Clone)]
struct Press {
    at: Instant,
    cell: CellPoint,
    alt: bool,
    link: Option<Link>,
}

/// One pane's terminal.
pub struct TerminalView {
    pub screen: Screen,
    pub stats: FrameStats,
    io: Option<Rc<dyn PaneIo>>,
    focus: FocusHandle,
    geometry: GeometryCell,
    padding: Padding,
    /// The history view's terminal: no input, its own size.
    pub(super) read_only: bool,
    /// Last size asked of the daemon.
    requested: Option<TermSize>,
    resize_task: Option<Task<()>>,
    /// The fit the pending debounced resize was scheduled for: a frame
    /// with the same fit leaves the timer running instead of restarting it.
    pending_fit: Option<TermSize>,
    /// A left-button drag is selecting.
    selecting: bool,
    press: Option<Press>,
    /// Fractional scroll (rows) carried between wheel events.
    scroll_rest: f32,
    /// IME composition shown at the cursor (not yet sent).
    pub(super) marked: Option<String>,
    /// Find state (highlights painted by the element).
    pub(super) find: Find,
    find_refresh: Option<Task<()>>,
    /// The link under the pointer (underlined, pointer cursor).
    pub(super) hover_link: Option<Link>,
    /// Where the pointer rests while links are looked up under it: output
    /// that changes the screen (an agent's spinner) and scrolling look
    /// again there, so a resting pointer keeps its link.
    link_pointer: Option<gpui::Point<Pixels>>,
    /// A [`link_modifier`] left press on a link (or on a path the host is
    /// still being asked about) while the program reports the mouse: Civet's,
    /// so neither it nor its left release goes to the program.
    link_press: Option<LinkPress>,
    /// Such a click released on a path the host hadn't answered for yet: it
    /// opens once the answer says it is a file, if that comes soon enough.
    link_click_pending: Option<PendingLinkClick>,
    resolver: FileResolver,
    /// The pane's starting directory: relative file links resolve there.
    cwd: Option<String>,
    /// File links on (the host is connected and can stat files).
    file_links: bool,
    /// Cursor blink phase (shown when true).
    pub(super) cursor_on: bool,
    blink_epoch: u64,
    blink_task: Option<Task<()>>,
    last_activity: Instant,
    focused: bool,
    /// Scrollbar.
    pub(super) slider_look: SliderLook,
    hovered: bool,
    scrolled_at: Option<Instant>,
    /// Pointer offset into the slider while dragging it.
    slider_drag: Option<Pixels>,
    slider_task: Option<Task<()>>,
    /// Older history paged from the daemon (scrollback-pager.ts).
    pub pager: ScrollbackPager,
    /// Ranges skipped by coalescing, newest last.
    pub gaps: Vec<Range<u64>>,
    /// Input errors: when the last was reported, and whether they may be
    /// (the host is connected).
    last_input_error: Option<Instant>,
    /// When [`ViewEvent::Input`] was last emitted.
    last_input_event: Option<Instant>,
    report_input_errors: bool,
    title: String,
    _records: Option<Task<()>>,
    _focus_subs: Vec<Subscription>,
}

impl EventEmitter<ViewEvent> for TerminalView {}

impl TerminalView {
    pub fn new(size: TermSize, cx: &mut Context<Self>) -> Self {
        Self::with_screen(Screen::new(size), false, cx)
    }

    /// A read-only terminal of `cols` columns (the history view's).
    pub fn read_only(cols: u16, cx: &mut Context<Self>) -> Self {
        let screen = Screen::with_scrollback(TermSize::new(cols, 10), HISTORY_SCROLLBACK_ROWS);
        let mut view = Self::with_screen(screen, true, cx);
        view.padding = Padding::HISTORY;
        view
    }

    fn with_screen(screen: Screen, read_only: bool, cx: &mut Context<Self>) -> Self {
        Self {
            screen,
            stats: FrameStats::default(),
            io: None,
            focus: cx.focus_handle(),
            geometry: Rc::new(StdCell::new(Geometry::default())),
            padding: Padding::SINGLE,
            read_only,
            requested: None,
            resize_task: None,
            pending_fit: None,
            selecting: false,
            press: None,
            scroll_rest: 0.,
            marked: None,
            find: Find::default(),
            find_refresh: None,
            hover_link: None,
            link_pointer: None,
            link_press: None,
            link_click_pending: None,
            resolver: FileResolver::default(),
            cwd: None,
            file_links: true,
            cursor_on: true,
            blink_epoch: 0,
            blink_task: None,
            last_activity: Instant::now(),
            focused: false,
            slider_look: SliderLook::Hidden,
            hovered: false,
            scrolled_at: None,
            slider_drag: None,
            slider_task: None,
            pager: ScrollbackPager::default(),
            gaps: Vec::new(),
            last_input_error: None,
            last_input_event: None,
            report_input_errors: true,
            title: String::new(),
            _records: None,
            _focus_subs: Vec::new(),
        }
    }

    /// Connect the view to its pane: input goes to `io`, channel messages
    /// arrive on `records`.
    pub fn attach(
        &mut self,
        io: Rc<dyn PaneIo>,
        mut records: futures::channel::mpsc::UnboundedReceiver<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        self.io = Some(io);
        self.requested = None;
        self._records = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = records.next().await {
                let received = Instant::now();
                // Everything already queued goes into one frame.
                let mut batch = vec![first];
                while let Ok(more) = records.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |view, cx| {
                    for msg in &batch {
                        view.on_message(msg, received, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Where the grid was last laid out (mouse hit testing, tests).
    pub fn geometry(&self) -> Geometry {
        self.geometry.get()
    }

    pub fn set_padding(&mut self, padding: Padding, cx: &mut Context<Self>) {
        if self.padding != padding {
            self.padding = padding;
            cx.notify();
        }
    }

    /// The pane's starting directory (relative file links resolve there).
    pub fn set_cwd(&mut self, cwd: Option<String>) {
        self.cwd = cwd;
    }

    /// Whether the host is connected: file links need it, and input errors
    /// are only reported while it is (input-queue.ts `shouldReport`).
    pub fn set_host_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.report_input_errors = connected;
        self.file_links = connected;
        if connected {
            self.refit(cx);
        }
    }

    /// Re-check the size (a host came back, a tab became visible).
    pub fn refit(&mut self, cx: &mut Context<Self>) {
        self.requested = None;
        self.schedule_resize(Duration::ZERO, cx);
    }

    /// Apply one channel message.
    pub fn on_message(&mut self, msg: &[u8], received: Instant, cx: &mut Context<Self>) {
        match self.screen.apply_message(msg) {
            Ok(applied) => {
                self.stats.record_applied(applied.changed, received);
                if applied.changed {
                    self.refresh_hover_link(cx);
                    self.schedule_find_refresh(cx);
                    cx.notify();
                }
                if applied.resized.is_some() {
                    // Re-check against what fits (the daemon may have kept
                    // another client's size).
                    self.schedule_resize(Duration::ZERO, cx);
                }
                for gap in applied.gaps {
                    if self.gaps.len() >= MAX_GAPS {
                        self.gaps.remove(0);
                    }
                    self.gaps.push(gap.clone());
                    cx.emit(ViewEvent::Gap(gap));
                }
                if applied.closed {
                    self.marked = None;
                    cx.emit(ViewEvent::Closed);
                }
                if self.screen.title() != self.title {
                    self.title = self.screen.title().to_owned();
                    cx.emit(ViewEvent::TitleChanged(self.title.clone()));
                }
            }
            Err(e) => tracing::error!(error = %e, "malformed channel message"),
        }
    }

    /// Send bytes to the pane (typing scrolls back to the live screen, as
    /// xterm's `scrollOnUserInput`). Keystrokes keep their order: writes
    /// are queued synchronously. Errors are reported at most once per
    /// [`INPUT_ERROR_INTERVAL`] and only while the host is connected.
    pub fn send(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        self.write_input(data, true, cx);
    }

    /// [`Self::send`]; `typed`: the user's input (a focus report isn't:
    /// no [`ViewEvent::Sent`], so focusing a waiting agent's pane never
    /// counts as answering it).
    fn write_input(&mut self, data: Vec<u8>, typed: bool, cx: &mut Context<Self>) {
        if self.screen.closed || data.is_empty() || self.read_only {
            return;
        }
        let Some(io) = &self.io else { return };
        self.stats.input_sent();
        let submit = crate::logic::threads::submits(&data);
        if let Err(e) = io.write(data) {
            let now = Instant::now();
            let quiet = self
                .last_input_error
                .is_some_and(|at| now.duration_since(at) < INPUT_ERROR_INTERVAL);
            if self.report_input_errors && !quiet {
                self.last_input_error = Some(now);
                cx.emit(ViewEvent::Error(format!("input: {e}")));
            }
        }
        let now = Instant::now();
        if self
            .last_input_event
            .is_none_or(|at| now.duration_since(at) >= INPUT_EVENT_INTERVAL)
        {
            self.last_input_event = Some(now);
            cx.emit(ViewEvent::Input);
        }
        if typed {
            cx.emit(ViewEvent::Sent { submit });
        }
        self.restart_blink(cx);
        if self.screen.scroll_to_bottom() {
            cx.notify();
        }
    }

    fn key_modes(&self) -> KeyModes {
        KeyModes {
            app_cursor: self.screen.modes().app_cursor,
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // ⇧PageUp / ⇧PageDown scroll the viewport (xterm).
        let m = ev.keystroke.modifiers;
        if m.shift && !m.control && !m.alt && !m.platform {
            let rows = (self.screen.size().rows.max(2) - 1) as isize;
            let delta = match ev.keystroke.key.as_str() {
                "pageup" => Some(rows),
                "pagedown" => Some(-rows),
                _ => None,
            };
            if let Some(d) = delta {
                if self.screen.scroll_by(d) {
                    self.scrolled(cx);
                }
                cx.stop_propagation();
                return;
            }
        }
        if self.marked.is_some() || self.read_only {
            // The IME owns keys while composing.
            return;
        }
        if let Some(bytes) = keys::encode(&ev.keystroke, self.key_modes()) {
            self.send(bytes, cx);
            cx.stop_propagation();
        }
    }

    // ── Focus ──────────────────────────────────────────────────────────

    fn on_focus_in(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.focused = true;
        // DECSET 1004: the program asked to hear about focus.
        if self.screen.modes().focus_events {
            self.write_input(b"\x1b[I".to_vec(), false, cx);
        }
        self.restart_blink(cx);
        cx.emit(ViewEvent::Focused);
        cx.notify();
    }

    fn on_focus_out(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.focused = false;
        // Not through `send`: losing focus doesn't scroll or restart the
        // blink.
        if self.screen.modes().focus_events
            && !self.read_only
            && !self.screen.closed
            && let Some(io) = &self.io
        {
            let _ = io.write(b"\x1b[O".to_vec());
        }
        self.blink_task = None;
        self.cursor_on = true;
        cx.notify();
    }

    // ── Cursor blink ───────────────────────────────────────────────────

    /// Whether the cursor blinks: `cursorBlink: true`, unless the program
    /// chose a steady underline or bar (DECSCUSR; the default block code 0
    /// means "the user's default", which blinks).
    fn blinks(&self) -> bool {
        !self.read_only
            && !matches!(
                self.screen.cursor().shape,
                CursorShape::Underline | CursorShape::Bar
            )
    }

    /// Show the cursor and start blinking again (input, focus).
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.last_activity = Instant::now();
        self.cursor_on = true;
        self.blink_epoch += 1;
        if !self.focused || !self.blinks() {
            self.blink_task = None;
            return;
        }
        let epoch = self.blink_epoch;
        self.blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CURSOR_BLINK_INTERVAL).await;
                let go_on = this
                    .update(cx, |view, cx| {
                        if view.blink_epoch != epoch || !view.focused {
                            return false;
                        }
                        if view.last_activity.elapsed() >= CURSOR_BLINK_IDLE {
                            // xterm stops blinking (cursor shown) when idle.
                            view.cursor_on = true;
                            cx.notify();
                            return false;
                        }
                        view.cursor_on = !view.cursor_on;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
        }));
    }

    // ── Clipboard ──────────────────────────────────────────────────────

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.screen.selection_text()
            && !text.is_empty()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        match item.text() {
            Some(text) if !text.is_empty() => {
                if !self.screen.closed && is_large_paste(&text) {
                    cx.emit(ViewEvent::LargePaste);
                }
                self.paste_text(&text, cx);
            }
            _ => {
                // Only an image (a screenshot): store it on the pane's
                // host and paste its path (agents attach it).
                let image = item.entries().iter().find_map(|e| match e {
                    ClipboardEntry::Image(i) => Some(i.clone()),
                    _ => None,
                });
                if let Some(image) = image {
                    let name = clipboard_image_name(image.format.mime_type(), SystemTime::now());
                    self.paste_image(name, image.bytes, cx);
                }
            }
        }
    }

    /// Upload `data` as `name` and paste its path (`pasteImage`).
    pub fn paste_image(&mut self, name: String, data: Vec<u8>, cx: &mut Context<Self>) {
        if self.screen.closed || self.read_only {
            return;
        }
        self.upload_and_drop(name, data, "paste image", cx);
    }

    /// Paste as File (⇧⌘V): the clipboard text saved as a file on the
    /// pane's host, its path typed (`pasteAsFile`).
    pub fn paste_as_file(&mut self, cx: &mut Context<Self>) {
        if self.screen.closed || self.read_only {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|i| i.text())
            .unwrap_or_default();
        if text.is_empty() {
            cx.emit(ViewEvent::Error(
                "paste as file: the clipboard has no text".into(),
            ));
            return;
        }
        let name = paste_file_name(SystemTime::now());
        self.upload_and_drop(name, text.into_bytes(), "paste as file", cx);
    }

    fn upload_and_drop(
        &mut self,
        name: String,
        data: Vec<u8>,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(io) = self.io.clone() else { return };
        let upload = io.upload_file(name, data);
        cx.spawn(async move |this, cx| {
            let r = upload.await;
            let _ = this.update(cx, |view, cx| match r {
                Ok(path) => view.drop_paths(&[path], cx),
                Err(e) => cx.emit(ViewEvent::Error(format!("{what}: {e}"))),
            });
        })
        .detach();
    }

    /// Hand file paths already on the pane's host to the program: images
    /// as a bracketed paste (agents attach them), others typed, shell-quoted
    /// (`dropPaths`).
    pub fn drop_paths(&mut self, paths: &[String], cx: &mut Context<Self>) {
        if self.screen.closed || self.read_only {
            return;
        }
        for chunk in drop_chunks(paths) {
            match chunk {
                DropChunk::Paste(text) => self.paste_text(&text, cx),
                DropChunk::Type(text) => self.send(text.into_bytes(), cx),
            }
        }
    }

    /// Files dropped from Finder (`deliver` in file-drop.ts): made usable
    /// on the pane's host (uploaded to a remote one), then dropped.
    pub fn drop_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.read_only {
            return;
        }
        let Some(io) = self.io.clone() else { return };
        let prepare = io.prepare_file_drop(paths);
        cx.spawn(async move |this, cx| {
            let r = prepare.await;
            let _ = this.update(cx, |view, cx| {
                let files = match r {
                    Ok(f) => f,
                    Err(e) => {
                        cx.emit(ViewEvent::Toast(Toast::error("Could not drop files", e)));
                        return;
                    }
                };
                let failed: Vec<String> = files
                    .iter()
                    .filter(|f| f.path.is_none())
                    .map(|f| f.error.clone().unwrap_or_else(|| f.source.clone()))
                    .collect();
                if !failed.is_empty() {
                    let n = failed.len();
                    let title = format!("Could not drop {n} file{}", if n > 1 { "s" } else { "" });
                    cx.emit(ViewEvent::Toast(Toast::error(title, failed.join("\n"))));
                }
                let ready: Vec<String> = files.into_iter().filter_map(|f| f.path).collect();
                if !ready.is_empty() {
                    view.drop_paths(&ready, cx);
                }
            });
        })
        .detach();
    }

    /// xterm's paste: line breaks become CR, bracketed when the program
    /// turned `?2004` on.
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let body = text.replace("\r\n", "\r").replace('\n', "\r");
        let data = if self.screen.modes().bracketed_paste {
            // A pasted end marker must not end the paste early.
            let body = body.replace("\x1b[201~", "");
            format!("\x1b[200~{body}\x1b[201~")
        } else {
            body
        };
        self.send(data.into_bytes(), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.screen.select_all();
        cx.notify();
    }

    fn on_paste_as_file(
        &mut self,
        _: &crate::actions::PasteAsFile,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.paste_as_file(cx);
    }

    // ── Find ───────────────────────────────────────────────────────────

    /// Select the next / previous match of `query` in the local buffer
    /// (older history still on the host is not searched) and highlight all
    /// of them; `incremental` keeps the current match while it still
    /// matches (typing). Returns whether there is a match.
    pub fn find(
        &mut self,
        query: &str,
        options: FindOptions,
        action: FindAction,
        incremental: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if query.is_empty() {
            self.clear_find(cx);
            return false;
        }
        let found = self
            .find
            .search(&self.screen, query, options, action, incremental);
        if let Some(m) = found {
            self.select_match(m);
        }
        cx.notify();
        found.is_some()
    }

    fn select_match(&mut self, m: Match) {
        self.screen.select_range(m.start, m.end);
        if self.screen.scroll_to_line(m.start.line) {
            self.scrolled_at = Some(Instant::now());
        }
    }

    /// Drop the highlights; the selected match stays selected (⌘C).
    pub fn clear_find(&mut self, cx: &mut Context<Self>) {
        self.find.clear();
        self.find_refresh = None;
        cx.notify();
    }

    /// The counter's text ("3 of 12", "No results", "Bad regex").
    pub fn find_label(&self) -> String {
        self.find.label()
    }

    /// (index of the selected match, count), once a search ran.
    pub fn find_results(&self) -> Option<(Option<usize>, usize)> {
        self.find.results()
    }

    /// Output arrived while finding: re-highlight after
    /// [`FIND_REFRESH_DELAY`], without scrolling.
    fn schedule_find_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.find.searched || self.find_refresh.is_some() {
            return;
        }
        self.find_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIND_REFRESH_DELAY).await;
            let _ = this.update(cx, |view, cx| {
                view.find_refresh = None;
                view.find.refresh(&view.screen);
                cx.emit(ViewEvent::FindResults);
                cx.notify();
            });
        }));
    }

    // ── History ────────────────────────────────────────────────────────

    /// Fetch the page of history before the oldest line we have
    /// (`loadOlderHistory`); the pager notifies through this view.
    pub fn load_older_history(&mut self, cx: &mut Context<Self>) {
        let Some(io) = self.io.clone() else { return };
        let Some(query) = self.pager.begin_older(self.screen.oldest_local_line()) else {
            return;
        };
        cx.notify();
        let fetch = io.fetch_scrollback(query);
        cx.spawn(async move |this, cx| {
            let r = fetch.await;
            let _ = this.update(cx, |view, cx| {
                view.pager.finish_older(query, r);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the daemon has nothing older than what is shown.
    pub fn history_exhausted(&self) -> bool {
        self.pager.exhausted(self.screen.oldest_local_line())
    }

    /// Whether the history view would show anything: pages already loaded,
    /// or older lines the daemon still retains. False when the live
    /// scrollback already reaches the start of the pane's output.
    pub fn has_older_history(&self) -> bool {
        !self.pager.lines.is_empty() || !self.history_exhausted()
    }

    /// The I/O (the history view fetches gaps with it).
    pub fn io(&self) -> Option<Rc<dyn PaneIo>> {
        self.io.clone()
    }

    /// Replace a read-only view's content with `vt` (`term.reset()` +
    /// `term.write`).
    pub fn set_content(&mut self, vt: &str, cx: &mut Context<Self>) {
        self.screen.reset_local();
        self.screen.feed_local(vt.as_bytes());
        self.find.clear();
        cx.notify();
    }

    // ── Mouse ──────────────────────────────────────────────────────────

    fn cell_at(&self, pos: gpui::Point<Pixels>) -> (u16, u16) {
        let size = self.screen.size();
        self.geometry.get().cell_at(pos, size.cols, size.rows)
    }

    fn buffer_point(&self, pos: gpui::Point<Pixels>) -> CellPoint {
        let (row, col) = self.cell_at(pos);
        CellPoint {
            line: self.screen.viewport_top() + u64::from(row),
            col,
        }
    }

    /// The program asked for mouse reports, and ⌥ isn't forcing a
    /// selection (`macOptionClickForcesSelection`; ⇧ elsewhere).
    fn reports_mouse(&self, modifiers: &Modifiers) -> bool {
        let force = if cfg!(target_os = "macos") {
            modifiers.alt
        } else {
            modifiers.shift
        };
        !self.read_only && self.screen.modes().mouse != MouseMode::Off && !force
    }

    fn mouse_report(
        &self,
        button: u8,
        pressed: bool,
        row: u16,
        col: u16,
        m: &Modifiers,
    ) -> Vec<u8> {
        let mods = 4 * u8::from(m.shift) + 8 * u8::from(m.alt) + 16 * u8::from(m.control);
        let b = button | mods;
        let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
        if self.screen.modes().mouse_sgr {
            format!("\x1b[<{b};{x};{y}{}", if pressed { 'M' } else { 'm' }).into_bytes()
        } else {
            let b = if pressed { b } else { 3 | mods };
            let enc = |v: u32| (v.min(223) + 32) as u8;
            vec![0x1b, b'[', b'M', b + 32, enc(x), enc(y)]
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // A new press ends any link click before it (its release may have
        // been outside the pane, where no mouse up reaches this view).
        self.link_click_pending = None;
        if ev.button == MouseButton::Left {
            self.link_press = None;
        }
        let g = self.geometry.get();
        if ev.button == MouseButton::Left && g.in_scrollbar(ev.position) {
            self.start_slider_drag(ev.position, cx);
            return;
        }
        if self.reports_mouse(&ev.modifiers) {
            // ⌘-click on a link opens it even though the program has the
            // mouse (Claude Code's fullscreen mode), as iTerm2 and Ghostty do.
            if ev.button == MouseButton::Left && link_modifier(&ev.modifiers) {
                self.update_hover_link(ev.position, cx);
                let p = self.buffer_point(ev.position);
                let link = self.hover_link.clone().filter(|l| l.contains(p));
                // A path seen for the first time is asked about just now:
                // it may be a file, so the click waits for the answer.
                let path = match link {
                    Some(_) => None,
                    None => path_at(&self.screen, p).filter(|path| self.resolver.is_pending(path)),
                };
                if link.is_some() || path.is_some() {
                    self.link_press = Some(LinkPress {
                        link,
                        path,
                        first: ev.click_count <= 1,
                    });
                    return;
                }
            }
            let (row, col) = self.cell_at(ev.position);
            let button = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            let bytes = self.mouse_report(button, true, row, col, &ev.modifiers);
            self.send(bytes, cx);
            return;
        }
        let p = self.buffer_point(ev.position);
        match ev.button {
            // The link under the press, looked up now: the screen may have
            // changed since the pointer last moved.
            MouseButton::Left => self.update_hover_link(ev.position, cx),
            // xterm's `rightClickSelectsWord` (on by default on macOS):
            // the word under the pointer, unless it is in the selection.
            MouseButton::Right => {
                let inside = self
                    .screen
                    .selection_span()
                    .is_some_and(|s| p >= s.0 && p <= s.1);
                if !inside {
                    self.screen.start_selection(p, SelectionMode::Word);
                    cx.notify();
                }
                return;
            }
            // Middle click pastes the primary selection on Linux only.
            _ => return,
        }
        let mode = match ev.click_count {
            0 | 1 => SelectionMode::Cell,
            2 => SelectionMode::Word,
            _ => SelectionMode::Line,
        };
        if ev.modifiers.shift && self.screen.selection().is_some() {
            self.screen.extend_selection(p);
        } else {
            self.screen.start_selection(p, mode);
        }
        self.selecting = true;
        self.press = Some(Press {
            at: Instant::now(),
            cell: p,
            alt: ev.modifiers.alt,
            link: self.hover_link.clone().filter(|l| l.contains(p)),
        });
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.hovered {
            self.hovered = true;
            self.update_slider(cx);
        }
        if let Some(offset) = self.slider_drag {
            if ev.pressed_button == Some(MouseButton::Left) {
                self.drag_slider(ev.position.y - offset, cx);
            } else {
                self.slider_drag = None;
                self.update_slider(cx);
            }
            return;
        }
        let over_slider = self
            .geometry
            .get()
            .slider
            .is_some_and(|s| s.contains(&ev.position));
        let look = self.slider_target(over_slider);
        if look != self.slider_look {
            self.slider_look = look;
            cx.notify();
        }
        if self.selecting && ev.pressed_button == Some(MouseButton::Left) {
            let p = self.buffer_point(ev.position);
            self.screen.extend_selection(p);
            self.link_pointer = None;
            cx.notify();
            return;
        }
        let mode = self.screen.modes().mouse;
        if self.link_press.is_some() {
            if ev.pressed_button == Some(MouseButton::Left) {
                return;
            }
            // Released outside the pane.
            self.link_press = None;
        }
        if self.reports_mouse(&ev.modifiers) {
            let dragging = ev.pressed_button.is_some() && mode == MouseMode::Drag;
            if mode == MouseMode::Motion || dragging {
                let (row, col) = self.cell_at(ev.position);
                let button = match ev.pressed_button {
                    Some(MouseButton::Left) => 0,
                    Some(MouseButton::Middle) => 1,
                    Some(MouseButton::Right) => 2,
                    _ => 3,
                };
                let bytes = self.mouse_report(32 + button, true, row, col, &ev.modifiers);
                self.send(bytes, cx);
            }
            if link_modifier(&ev.modifiers) && ev.pressed_button.is_none() {
                self.update_hover_link(ev.position, cx);
            } else {
                self.clear_hover_link(cx);
            }
            return;
        }
        if ev.pressed_button.is_none() && !self.geometry.get().in_scrollbar(ev.position) {
            self.update_hover_link(ev.position, cx);
        } else {
            self.clear_hover_link(cx);
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.slider_drag.take().is_some() {
            self.update_slider(cx);
            return;
        }
        if ev.button == MouseButton::Left
            && let Some(press) = self.link_press.take()
        {
            self.link_release(press, ev.position, cx);
            return;
        }
        let press = self.press.take();
        if self.selecting {
            self.selecting = false;
            let p = self.buffer_point(ev.position);
            let clicked = self.screen.selection_span().is_none();
            if let Some(press) = press
                && ev.button == MouseButton::Left
                && clicked
            {
                // A link activates on release over the link it was pressed
                // on (no drag).
                if let Some(link) = press.link.clone()
                    && link.contains(p)
                {
                    self.activate(link, ev.position, cx);
                    return;
                }
                if press.alt && press.cell == p {
                    self.alt_click(press, cx);
                }
            }
            return;
        }
        if self.reports_mouse(&ev.modifiers) {
            let (row, col) = self.cell_at(ev.position);
            let button = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            let bytes = self.mouse_report(button, false, row, col, &ev.modifiers);
            self.send(bytes, cx);
        }
    }

    /// xterm's `altClickMovesCursor`: a short ⌥-click on the live screen
    /// moves the shell's cursor there with arrow keys.
    fn alt_click(&mut self, press: Press, cx: &mut Context<Self>) {
        if press.at.elapsed() >= ALT_CLICK_MOVE_CURSOR_TIME
            || self.screen.scroll() != 0
            || self.screen.modes().mouse != MouseMode::Off
            || self.read_only
        {
            return;
        }
        let top = self.screen.screen_top();
        if press.cell.line < top {
            return;
        }
        let target = ((press.cell.line - top) as u16, press.cell.col);
        let c = self.screen.cursor();
        let cols = self.screen.size().cols;
        let modes = self.key_modes();
        let mut bytes = Vec::new();
        for key in cursor_move_keys((c.row, c.col), target, cols, self.screen.modes().alt_screen) {
            if let Ok(ks) = gpui::Keystroke::parse(key)
                && let Some(b) = keys::encode(&ks, modes)
            {
                bytes.extend(b);
            }
        }
        self.send(bytes, cx);
    }

    /// The left release of a [`LinkPress`]: a single click opens the link
    /// it was pressed on, or waits for the host's answer about the path.
    fn link_release(
        &mut self,
        press: LinkPress,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !press.first {
            return;
        }
        let p = self.buffer_point(position);
        if let Some(link) = press.link {
            if link.contains(p) {
                self.activate(link, position, cx);
            }
            return;
        }
        let Some(path) = press.path else { return };
        if path_at(&self.screen, p).as_ref() != Some(&path) {
            return;
        }
        self.link_click_pending = Some(PendingLinkClick {
            path,
            cell: p,
            position,
            deadline: Instant::now() + LINK_CLICK_WAIT,
        });
        // The answer may have come between the press and the release.
        if !self
            .link_click_pending
            .as_ref()
            .is_some_and(|c| self.resolver.is_pending(&c.path))
        {
            self.finish_link_click(cx);
        }
    }

    /// The host answered about a pending link click's path: it opens if the
    /// path is a file, still printed where it was clicked, and the answer
    /// came in time.
    fn finish_link_click(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.link_click_pending.take() else {
            return;
        };
        if Instant::now() > c.deadline || path_at(&self.screen, c.cell).as_ref() != Some(&c.path) {
            return;
        }
        if let (Some(link), _) = link_at(&self.screen, c.cell, &self.resolver, Instant::now())
            && matches!(link.target, LinkTarget::File { .. })
        {
            self.activate(link, c.position, cx);
        }
    }

    fn activate(&mut self, link: Link, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        match link.target {
            LinkTarget::Url(url) => cx.emit(ViewEvent::OpenUrl(url)),
            LinkTarget::File { file, line } => cx.emit(ViewEvent::FileLink {
                file,
                line,
                position,
            }),
        }
    }

    fn set_hover_link(&mut self, link: Option<Link>, cx: &mut Context<Self>) {
        if self.hover_link != link {
            self.hover_link = link;
            cx.notify();
        }
    }

    /// No link under the pointer, and none looked up until it moves.
    fn clear_hover_link(&mut self, cx: &mut Context<Self>) {
        self.link_pointer = None;
        self.set_hover_link(None, cx);
    }

    /// The screen or the viewport changed: the link under a resting pointer
    /// again.
    fn refresh_hover_link(&mut self, cx: &mut Context<Self>) {
        match self.link_pointer {
            Some(pos) => self.update_hover_link(pos, cx),
            None => self.set_hover_link(None, cx),
        }
    }

    /// The link under the pointer; asks the host about printed paths not
    /// asked yet.
    fn update_hover_link(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.link_pointer = Some(pos);
        let p = self.buffer_point(pos);
        let now = Instant::now();
        let (link, ask) = link_at(&self.screen, p, &self.resolver, now);
        self.set_hover_link(link, cx);
        if !self.file_links {
            return;
        }
        let Some(io) = self.io.clone() else { return };
        for path in ask {
            if !self.resolver.start(&path, now) {
                continue;
            }
            let stat = io.stat_host_file(path.clone(), self.cwd.clone());
            cx.spawn(async move |this, cx| {
                let r = stat.await;
                let _ = this.update(cx, |view, cx| {
                    view.resolver.finish(&path, r.ok());
                    // The answer may change the link under a resting pointer.
                    if let Some(pos) = view.link_pointer {
                        let p = view.buffer_point(pos);
                        let (link, _) = link_at(&view.screen, p, &view.resolver, Instant::now());
                        view.set_hover_link(link, cx);
                    }
                    // A ⌘-click that came before the answer opens it now.
                    if view
                        .link_click_pending
                        .as_ref()
                        .is_some_and(|c| c.path == path)
                    {
                        view.finish_link_click(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// While the program reports the mouse, links show only with
    /// [`link_modifier`] held: pressing or releasing it shows or hides the
    /// one under a resting pointer.
    fn on_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.hovered || self.screen.modes().mouse == MouseMode::Off || self.link_press.is_some()
        {
            return;
        }
        let pos = window.mouse_position();
        if self.geometry.get().in_scrollbar(pos) {
            return;
        }
        if self.reports_mouse(&ev.modifiers) && !link_modifier(&ev.modifiers) {
            self.clear_hover_link(cx);
        } else {
            self.update_hover_link(pos, cx);
        }
    }

    fn on_hover(&mut self, hovered: &bool, _: &mut Window, cx: &mut Context<Self>) {
        self.hovered = *hovered;
        if !*hovered {
            self.clear_hover_link(cx);
            self.link_press = None;
            self.link_click_pending = None;
        }
        self.update_slider(cx);
    }

    // ── Scrolling and the scrollbar ────────────────────────────────────

    fn on_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let cell_h = self.geometry.get().cell.height;
        let sensitivity = if ev.modifiers.alt {
            FAST_SCROLL_SENSITIVITY
        } else {
            SCROLL_SENSITIVITY
        };
        let rows = match ev.delta {
            ScrollDelta::Lines(p) => p.y * sensitivity,
            ScrollDelta::Pixels(p) => {
                if cell_h > px(0.) {
                    p.y / cell_h * sensitivity
                } else {
                    0.
                }
            }
        } + self.scroll_rest;
        let whole = rows.trunc();
        self.scroll_rest = rows - whole;
        let n = whole as isize;
        if n == 0 {
            return;
        }
        if self.reports_mouse(&ev.modifiers) {
            let (row, col) = self.cell_at(ev.position);
            let button = if n > 0 { 64 } else { 65 };
            for _ in 0..n.unsigned_abs().min(10) {
                let bytes = self.mouse_report(button, true, row, col, &ev.modifiers);
                self.send(bytes, cx);
            }
        } else if self.screen.modes().alt_screen {
            // xterm: no scrollback in the alternate screen, so the wheel
            // sends arrow keys (less, vim, …).
            let key = if n > 0 { "up" } else { "down" };
            let ks = gpui::Keystroke::parse(key).expect("arrow keystroke");
            if let Some(bytes) = keys::encode(&ks, self.key_modes()) {
                let all = bytes.repeat(n.unsigned_abs().min(20));
                self.send(all, cx);
            }
        } else {
            if self.screen.scroll_by(n) {
                self.scrolled(cx);
                self.refresh_hover_link(cx);
            }
            // Scrolling up at the top (or with no local scrollback yet):
            // older history comes from the daemon.
            if n > 0 && self.screen.at_top() {
                cx.emit(ViewEvent::ScrollTop);
            }
        }
    }

    /// The viewport moved: show the slider for a moment.
    fn scrolled(&mut self, cx: &mut Context<Self>) {
        self.scrolled_at = Some(Instant::now());
        self.update_slider(cx);
        cx.notify();
        self.slider_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLIDER_LINGER).await;
            let _ = this.update(cx, |view, cx| view.update_slider(cx));
        }));
    }

    fn slider_target(&self, over_slider: bool) -> SliderLook {
        if self.slider_drag.is_some() {
            SliderLook::Dragging
        } else if self.hovered && over_slider {
            SliderLook::Hover
        } else if self.hovered
            || self
                .scrolled_at
                .is_some_and(|at| at.elapsed() < SLIDER_LINGER)
        {
            SliderLook::Visible
        } else {
            SliderLook::Hidden
        }
    }

    fn update_slider(&mut self, cx: &mut Context<Self>) {
        let look = self.slider_target(self.slider_look == SliderLook::Hover);
        if look != self.slider_look {
            self.slider_look = look;
            cx.notify();
        }
    }

    fn start_slider_drag(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let g = self.geometry.get();
        let Some(slider) = g.slider else { return };
        let offset = if slider.contains(&pos) {
            pos.y - slider.origin.y
        } else {
            // A click on the track centres the slider there.
            let half = slider.size.height / 2.;
            self.drag_slider(pos.y - half, cx);
            half
        };
        self.slider_drag = Some(offset);
        self.slider_look = SliderLook::Dragging;
        cx.notify();
    }

    /// Put the slider's top at `y` (window coordinates).
    fn drag_slider(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let g = self.geometry.get();
        let Some(slider) = g.slider else { return };
        let room = g.track.size.height - slider.size.height;
        if room <= px(0.) {
            return;
        }
        let frac = ((y - g.track.origin.y) / room).clamp(0., 1.);
        let max = self.screen.max_scroll();
        let from_top = (frac * max as f32).round() as usize;
        if self.screen.scroll_to_row(from_top) {
            self.scrolled_at = Some(Instant::now());
            cx.notify();
            if from_top == 0 {
                cx.emit(ViewEvent::ScrollTop);
            }
        }
    }

    // ── Size ───────────────────────────────────────────────────────────

    /// The size the element fits, after layout.
    fn fit(&self) -> Option<TermSize> {
        let g = self.geometry.get();
        (g.fit_cols > 0 && g.fit_rows > 0).then(|| TermSize::new(g.fit_cols, g.fit_rows))
    }

    /// Debounced `resize_pane` to the fitted size (`scheduleResize`).
    pub fn schedule_resize(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.pending_fit = self.fit();
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let _ = this.update(cx, |view, cx| {
                view.pending_fit = None;
                view.request_resize(cx);
            });
        }));
    }

    fn request_resize(&mut self, cx: &mut Context<Self>) {
        let (Some(io), Some(fit)) = (self.io.clone(), self.fit()) else {
            return;
        };
        if self.screen.closed {
            return;
        }
        let current = self.screen.size();
        if fit.cols == current.cols && fit.rows == current.rows {
            self.requested = Some(fit);
            return;
        }
        if self.requested == Some(fit) {
            return;
        }
        self.requested = Some(fit);
        let resize = io.resize(fit);
        // A resize sent on a stalled link fails when the link is replaced,
        // after the host is connected again; reconnecting refits anyway, so
        // only report failures of resizes sent and failed while connected.
        let sent_connected = self.report_input_errors;
        cx.spawn(async move |this, cx| {
            if let Err(e) = resize.await {
                let _ = this.update(cx, |view, cx| {
                    view.requested = None;
                    if sent_connected && view.report_input_errors {
                        cx.emit(ViewEvent::Error(format!("resize: {e}")));
                    }
                });
            }
        })
        .detach();
    }

    /// Called after each layout: ask for a new size when the fit changed.
    fn check_fit(&mut self, cx: &mut Context<Self>) {
        let Some(fit) = self.fit() else { return };
        if self.read_only {
            // The history view keeps the live terminal's columns and fits
            // its rows.
            let size = self.screen.size();
            if fit.rows != size.rows {
                let bottom = self.screen.scroll() == 0;
                self.screen.resize_local(TermSize::new(size.cols, fit.rows));
                if bottom {
                    self.screen.scroll_to_bottom();
                }
                cx.notify();
            }
            return;
        }
        // Output renders more often than the debounce, so only a changed
        // fit restarts the timer; otherwise a busy pane never resizes.
        if self.requested != Some(fit) && self.pending_fit != Some(fit) && self.io.is_some() {
            self.schedule_resize(RESIZE_DEBOUNCE, cx);
        }
    }

    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let g = self.geometry.get();
        let c = self.screen.cursor();
        let line = self.screen.screen_top() + u64::from(c.row);
        let row = self.screen.viewport_row(line)?;
        Some(Bounds::new(
            gpui::point(
                g.origin.x + g.cell.width * f32::from(c.col),
                g.origin.y + g.cell.height * f32::from(row),
            ),
            g.cell,
        ))
    }
}

impl std::fmt::Debug for TerminalView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalView").finish_non_exhaustive()
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._focus_subs.is_empty() {
            let focus = self.focus.clone();
            self._focus_subs = vec![
                cx.on_focus(&focus, window, Self::on_focus_in),
                cx.on_blur(&focus, window, Self::on_focus_out),
            ];
            if focus.is_focused(window) && !self.focused {
                self.on_focus_in(window, cx);
            }
        }
        // The size laid out last frame; a change asks the daemon.
        self.check_fit(cx);
        let element = TerminalElement::new(
            cx.entity(),
            self.focus.clone(),
            self.geometry.clone(),
            self.padding,
        );
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .bg(cx.palette().term.background)
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            // The Edit menu's items dispatch the input actions.
            .on_action(cx.listener(|v, _: &gpui_component::input::Copy, w, cx| {
                v.copy(&Copy, w, cx);
            }))
            .on_action(cx.listener(|v, _: &gpui_component::input::Paste, w, cx| {
                v.paste(&Paste, w, cx);
            }))
            .on_action(
                cx.listener(|v, _: &gpui_component::input::SelectAll, w, cx| {
                    v.select_all(&SelectAll, w, cx);
                }),
            )
            .on_action(cx.listener(Self::on_paste_as_file))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_hover(cx.listener(Self::on_hover))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .child(element)
    }
}

/// The modifier that reaches links while the program reports the mouse:
/// ⌘ on macOS, Ctrl elsewhere.
fn link_modifier(m: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        m.platform
    } else {
        m.control
    }
}

/// Text input from the platform (typed characters, IME compositions, dead
/// keys): the terminal has no editable text, so the "document" is just the
/// composition in progress.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let marked = self.marked.as_deref().unwrap_or("");
        let units: Vec<u16> = marked.encode_utf16().collect();
        let end = range.end.min(units.len());
        let start = range.start.min(end);
        *adjusted = Some(start..end);
        Some(String::from_utf16_lossy(&units[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .marked
            .as_deref()
            .map_or(0, |m| m.encode_utf16().count());
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_deref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        if !text.is_empty() {
            self.send(text.as_bytes().to_vec(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || self.screen.closed {
            return;
        }
        self.marked = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The IME's candidate window opens at the cursor.
        self.cursor_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_click_walks_the_shell_cursor_along_rows() {
        // Same row: across.
        assert_eq!(cursor_move_keys((3, 10), (3, 7), 80, false), ["left"; 3]);
        assert_eq!(cursor_move_keys((3, 2), (3, 4), 80, false), ["right"; 2]);
        // Next row in the normal buffer: to the row's end and on.
        assert_eq!(cursor_move_keys((0, 8), (1, 2), 10, false).len(), 2 + 2);
        assert_eq!(
            cursor_move_keys((2, 1), (0, 9), 10, false).len(),
            1 + 10 + 1
        );
        assert!(
            cursor_move_keys((2, 1), (0, 9), 10, false)
                .iter()
                .all(|k| *k == "left")
        );
        // The alternate buffer: rows first.
        assert_eq!(
            cursor_move_keys((1, 1), (3, 0), 10, true),
            ["down", "down", "left"]
        );
        assert!(cursor_move_keys((4, 4), (4, 4), 10, false).is_empty());
    }
}
