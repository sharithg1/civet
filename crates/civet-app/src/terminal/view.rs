//! `TerminalView`: one attached pane (pane-controller.ts). Records from the
//! pane's channel → [`Screen`]; keys, text input (IME), the mouse and the
//! clipboard → the pane's input; the element's fitted size → a debounced
//! `resize_pane` (the screen resizes when the daemon's record says so: the
//! server's size is authoritative).

use std::cell::Cell as StdCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use civet_proto::TermSize;
use civet_term::MouseMode;
use futures::StreamExt as _;
use gpui::{
    App, Bounds, ClipboardItem, Context, EntityInputHandler, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, ScrollDelta, ScrollEvent, Styled,
    Task, UTF16Selection, Window, actions, div, px,
};

use super::element::{Geometry, GeometryCell, Padding, TerminalElement};
use super::keys::{self, KeyModes};
use super::screen::{Point as CellPoint, Screen, SelectionMode};
use crate::theme::ActivePalette as _;

/// pane-controller.ts `RESIZE_DEBOUNCE_MS`.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(100);
/// terminal-options.ts `scrollbar.width`: kept out of the grid like xterm's
/// overlay scrollbar gutter.
pub const SCROLLBAR_WIDTH: Pixels = px(7.);
/// terminal-options.ts `scrollSensitivity`.
const SCROLL_SENSITIVITY: f32 = 1.15;

actions!(
    terminal,
    [
        /// ⌘C: copy the selection (nothing without one; ^C is Ctrl+C).
        Copy,
        /// ⌘V: paste the clipboard's text (bracketed when the program asks).
        Paste,
        /// ⌘A: select everything kept locally.
        SelectAll,
        /// ⌘K: clear the local scrollback and selection (xterm's clear).
        ClearScrollback,
    ]
);

/// Where a pane's input and resizes go: the daemon (through civet-client's
/// `HostManager`) or a test double.
pub trait PaneIo: 'static {
    /// Send input bytes; returns the input seq (0 if nothing was sent).
    fn write(&self, data: Vec<u8>) -> Result<u64, String>;
    /// Ask the daemon for this size (fire and forget; the daemon's record
    /// carries the answer).
    fn resize(&self, size: TermSize);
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

fn micros(d: Duration) -> u32 {
    u32::try_from(d.as_micros()).unwrap_or(u32::MAX)
}

impl FrameStats {
    pub fn record_prepaint(&self, d: Duration) {
        self.prepaint_us.borrow_mut().push(micros(d));
        let now = Instant::now();
        if let Some(at) = self.record_at.take() {
            self.record_to_frame_us
                .borrow_mut()
                .push(micros(now.duration_since(at)));
        }
        if self.changed_after_input.get()
            && let Some(at) = self.pending_input.take()
        {
            self.changed_after_input.set(false);
            self.input_latency_us
                .borrow_mut()
                .push(micros(now.duration_since(at)));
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
                self.input_to_applied_us
                    .borrow_mut()
                    .push(micros(received.duration_since(at)));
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

/// One pane's terminal.
pub struct TerminalView {
    pub screen: Screen,
    pub stats: FrameStats,
    io: Option<Rc<dyn PaneIo>>,
    focus: FocusHandle,
    geometry: GeometryCell,
    padding: Padding,
    /// Last size asked of the daemon.
    requested: Option<TermSize>,
    resize_task: Option<Task<()>>,
    /// A left-button drag is selecting.
    selecting: bool,
    /// Fractional scroll (rows) carried between wheel events.
    scroll_rest: f32,
    /// IME composition shown at the cursor (not yet sent).
    marked: Option<String>,
    _records: Option<Task<()>>,
}

impl TerminalView {
    pub fn new(size: TermSize, cx: &mut Context<Self>) -> Self {
        Self {
            screen: Screen::new(size),
            stats: FrameStats::default(),
            io: None,
            focus: cx.focus_handle(),
            geometry: Rc::new(StdCell::new(Geometry::default())),
            padding: Padding::SINGLE,
            requested: None,
            resize_task: None,
            selecting: false,
            scroll_rest: 0.,
            marked: None,
            _records: None,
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

    pub fn set_padding(&mut self, padding: Padding) {
        self.padding = padding;
    }

    /// Apply one channel message.
    pub fn on_message(&mut self, msg: &[u8], received: Instant, cx: &mut Context<Self>) {
        match self.screen.apply_message(msg) {
            Ok(applied) => {
                self.stats.record_applied(applied.changed, received);
                if applied.changed {
                    cx.notify();
                }
                if applied.resized.is_some() {
                    // Re-check against what fits (the daemon may have kept
                    // another client's size).
                    self.schedule_resize(Duration::ZERO, cx);
                }
            }
            Err(e) => tracing::error!(error = %e, "malformed channel message"),
        }
    }

    /// Send bytes to the pane (typing scrolls back to the live screen, as
    /// xterm's `scrollOnUserInput`).
    pub fn send(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        if self.screen.closed || data.is_empty() {
            return;
        }
        let Some(io) = &self.io else { return };
        self.stats.input_sent();
        if let Err(e) = io.write(data) {
            tracing::debug!(error = %e, "input not sent");
        }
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
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
        }
        if self.marked.is_some() {
            // The IME owns keys while composing.
            return;
        }
        if let Some(bytes) = keys::encode(&ev.keystroke, self.key_modes()) {
            self.send(bytes, cx);
            cx.stop_propagation();
        }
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
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.paste_text(&text, cx);
        }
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

    fn clear_scrollback(&mut self, _: &ClearScrollback, _: &mut Window, cx: &mut Context<Self>) {
        self.screen.clear_selection();
        self.screen.scroll_to_bottom();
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

    /// The program asked for mouse reports (and ⇧ isn't forcing a
    /// selection, as in xterm).
    fn reports_mouse(&self, modifiers: &Modifiers) -> bool {
        self.screen.modes().mouse != MouseMode::Off && !modifiers.shift && self.screen.scroll() == 0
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
        if self.reports_mouse(&ev.modifiers) {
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
        if ev.button != MouseButton::Left {
            return;
        }
        let p = self.buffer_point(ev.position);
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
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting && ev.pressed_button == Some(MouseButton::Left) {
            let p = self.buffer_point(ev.position);
            self.screen.extend_selection(p);
            cx.notify();
            return;
        }
        let mode = self.screen.modes().mouse;
        let dragging = ev.pressed_button.is_some() && mode == MouseMode::Drag;
        if self.reports_mouse(&ev.modifiers) && (mode == MouseMode::Motion || dragging) {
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
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting {
            self.selecting = false;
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

    fn on_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let cell_h = self.geometry.get().cell.height;
        let rows = match ev.delta {
            ScrollDelta::Lines(p) => p.y * SCROLL_SENSITIVITY,
            ScrollDelta::Pixels(p) => {
                if cell_h > px(0.) {
                    p.y / cell_h * SCROLL_SENSITIVITY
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
        } else if self.screen.scroll_by(n) {
            cx.notify();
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
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let _ = this.update(cx, |view, _| view.request_resize());
        }));
    }

    fn request_resize(&mut self) {
        let (Some(io), Some(fit)) = (&self.io, self.fit()) else {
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
        io.resize(fit);
    }

    /// Called after each layout: ask for a new size when the fit changed.
    fn check_fit(&mut self, cx: &mut Context<Self>) {
        if let Some(fit) = self.fit()
            && self.requested != Some(fit)
            && self.io.is_some()
        {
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
        // The size laid out last frame; a change asks the daemon.
        self.check_fit(cx);
        let _ = window;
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
            .on_action(cx.listener(Self::clear_scrollback))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(element)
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

/// A [`PaneIo`] for tests: records what was sent.
#[derive(Debug, Default)]
pub struct RecordingIo {
    pub sent: std::cell::RefCell<Vec<Vec<u8>>>,
    pub resizes: std::cell::RefCell<Vec<TermSize>>,
}

impl PaneIo for RecordingIo {
    fn write(&self, data: Vec<u8>) -> Result<u64, String> {
        let mut sent = self.sent.borrow_mut();
        sent.push(data);
        Ok(sent.len() as u64)
    }

    fn resize(&self, size: TermSize) {
        self.resizes.borrow_mut().push(size);
    }
}
