//! One pane's screen on the client: the channel records applied to a local
//! civet-term mirror, as xterm.js applies them today (`pane-stream.ts`),
//! plus what xterm kept for us: the local scrollback, the viewport's scroll
//! position and the selection. Pure (no GPUI), so it is unit-tested against
//! a server-side `PaneTerminal`.
//!
//! Lines are addressed by absolute number: the mirror's history counter
//! counts every line that scrolled off its top, so history row `i` (oldest
//! kept first) is line `history_end - kept + i` and screen row `r` is line
//! `history_end + r`. Numbers never move, so a selection or a scrolled
//! viewport stays on its text while output arrives.

use std::ops::Range;
use std::sync::Arc;

use civet_client::records::{DecodeError, RecordHeader, RecordKind, decode_all, flags};
use civet_proto::TermSize;
use civet_term::{
    Cell, CellFlags, CursorState, PaneTerminal, Row, Snapshot, TermConfig, TermModes,
};

pub use super::options::SCROLLBACK_ROWS;

/// What applying a message changed, for the view.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Anything visible changed (screen, scrollback, cursor).
    pub changed: bool,
    /// The server's size changed to this (the mirror was resized).
    pub resized: Option<TermSize>,
    /// History skipped by coalescing (`HISTORY_GAP`): only reachable with
    /// `fetch_scrollback`.
    pub gaps: Vec<Range<u64>>,
    /// The pane closed (record kind 3), first time only.
    pub closed: bool,
}

/// A point in the buffer: absolute line, column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: u64,
    pub col: u16,
}

/// How a drag extends the selection (single, double, triple click).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMode {
    Cell,
    /// Exactly `anchor..=head`, even one cell (a find match).
    Exact,
    Word,
    Line,
}

/// The selection: from `anchor` to `head`, inclusive of both cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Point,
    pub head: Point,
    pub mode: SelectionMode,
}

/// A row's text with the cell of each byte (see [`Screen::line_cells`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineCells {
    pub text: String,
    /// First column of the cell of each byte of `text`.
    pub cols: Vec<u16>,
    /// Last column of that cell (wide characters: the next one).
    pub ends: Vec<u16>,
}

/// One pane's client-side screen.
#[derive(Debug)]
pub struct Screen {
    term: PaneTerminal,
    snapshot: Arc<Snapshot>,
    /// Latest server state applied (screen records; predictions overlay it).
    pub state: u64,
    pub acked_input_seq: u64,
    /// The server's absolute history count (one past its newest line).
    pub history_lines: u64,
    pub closed: bool,
    /// Rows scrolled up from the live screen (0 = following output).
    scroll: usize,
    selection: Option<Selection>,
    /// Server history ranges replayed into the local scrollback since the
    /// last Full, oldest first (pane-stream.ts `segments`).
    segments: Vec<Range<u64>>,
}

impl Screen {
    /// A blank screen of `size` until the first record.
    pub fn new(size: TermSize) -> Self {
        Self::with_scrollback(size, SCROLLBACK_ROWS)
    }

    /// A screen keeping `rows` rows of local scrollback (the history view
    /// keeps 100 000).
    pub fn with_scrollback(size: TermSize, rows: usize) -> Self {
        let mut term = PaneTerminal::new(TermConfig {
            size,
            // The VT store is the daemon's business; the mirror keeps cells.
            scrollback_limit: 1,
        });
        term.keep_history_rows(rows);
        let snapshot = term.snapshot();
        Self {
            term,
            snapshot,
            state: 0,
            acked_input_seq: 0,
            history_lines: 0,
            closed: false,
            scroll: 0,
            selection: None,
            segments: Vec::new(),
        }
    }

    /// Apply one channel message (one or more records). A malformed tail is
    /// dropped after applying what parsed.
    pub fn apply_message(&mut self, msg: &[u8]) -> Result<Applied, DecodeError> {
        let mut applied = Applied::default();
        let records = decode_all(msg)?;
        for (h, payload) in records {
            self.apply_record(&h, payload, &mut applied);
        }
        Ok(applied)
    }

    /// Apply one record (`PaneStream.apply` for one record).
    pub fn apply_record(&mut self, h: &RecordHeader, payload: &[u8], out: &mut Applied) {
        match h.kind {
            RecordKind::PaneClosed => {
                if !self.closed {
                    self.closed = true;
                    out.closed = true;
                    out.changed = true;
                }
            }
            RecordKind::InputAck => {
                self.acked_input_seq = self.acked_input_seq.max(h.acked_input_seq);
            }
            RecordKind::Screen | RecordKind::Predict => self.apply_screen(h, payload, out),
        }
    }

    fn apply_screen(&mut self, h: &RecordHeader, payload: &[u8], out: &mut Applied) {
        let full = h.kind == RecordKind::Screen && h.flags & flags::FULL != 0;
        let end_before = self.term.history_lines();
        // The server's size is authoritative: resize before writing.
        let size = self.term.size();
        if h.cols > 0 && h.rows > 0 && (h.cols != size.cols || h.rows != size.rows) {
            let new = TermSize::new(h.cols, h.rows);
            if self.term.resize(new).is_ok() {
                out.resized = Some(self.term.size());
                out.changed = true;
            }
        }
        if full {
            // A Full starts with RIS and replays the newest history: the
            // local scrollback starts over, at the bottom.
            self.term.clear_history_rows();
            self.scroll = 0;
            self.selection = None;
        }
        if !payload.is_empty() {
            let outcome = self.term.feed(payload);
            out.changed |= outcome.changed;
        }
        self.snapshot = self.term.snapshot();
        if !full && self.scroll > 0 {
            // Keep a scrolled-up viewport on the same text: it moves up by
            // the lines that scrolled off (minus any dropped off the top).
            let pushed = usize::try_from(self.term.history_lines() - end_before).unwrap_or(0);
            self.scroll = (self.scroll + pushed).min(self.max_scroll());
        }
        if h.kind != RecordKind::Screen {
            return;
        }
        self.state = h.state;
        self.acked_input_seq = self.acked_input_seq.max(h.acked_input_seq);
        if full {
            // Full starts with RIS: the local scrollback is cleared, then
            // history_start..history_lines is replayed.
            self.segments.clear();
            if h.history_lines > h.history_start {
                self.segments.push(h.history_start..h.history_lines);
            }
        } else if h.flags & flags::HISTORY_GAP != 0 || h.history_start > self.history_lines {
            let gap = self.history_lines..h.history_start;
            if gap.end > gap.start {
                out.gaps.push(gap);
            }
            if h.history_lines > h.history_start {
                self.segments.push(h.history_start..h.history_lines);
            }
        } else if h.history_lines > self.history_lines {
            match self.segments.last_mut() {
                Some(last) if last.end == h.history_start => last.end = h.history_lines,
                _ => self.segments.push(h.history_start..h.history_lines),
            }
        }
        self.history_lines = h.history_lines;
    }

    // ── Read-only screens (the history view) ───────────────────────────

    /// Write VT straight into the mirror (no record: a read-only view of
    /// history). Returns whether anything changed.
    pub fn feed_local(&mut self, data: &[u8]) -> bool {
        let changed = self.term.feed(data).changed;
        self.snapshot = self.term.snapshot();
        changed
    }

    /// Start over: blank screen, no scrollback, at the bottom (xterm's
    /// `reset()`).
    pub fn reset_local(&mut self) {
        self.term.feed(b"\x1bc");
        self.term.clear_history_rows();
        self.snapshot = self.term.snapshot();
        self.scroll = 0;
        self.selection = None;
    }

    /// Resize without a server (the history view follows its own fit).
    pub fn resize_local(&mut self, size: TermSize) -> bool {
        let changed = matches!(self.term.resize(size), Ok(true));
        self.snapshot = self.term.snapshot();
        self.scroll = self.scroll.min(self.max_scroll());
        changed
    }

    /// The mirror's current snapshot (visible screen, cursor, modes, title).
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snapshot
    }

    /// Size in cells.
    pub fn size(&self) -> TermSize {
        self.snapshot.size()
    }

    pub fn modes(&self) -> TermModes {
        self.snapshot.modes()
    }

    pub fn cursor(&self) -> CursorState {
        self.snapshot.cursor()
    }

    pub fn title(&self) -> &str {
        self.snapshot.title()
    }

    /// Server number of the oldest history line still in the local
    /// scrollback (pane-stream.ts `oldestLocalLine`): where paging older
    /// history from the daemon starts. The local scrollback drops its
    /// oldest rows past [`SCROLLBACK_ROWS`].
    pub fn oldest_local_line(&self) -> u64 {
        self.oldest_line_with(self.history_len() as u64)
    }

    /// [`Self::oldest_local_line`] for a scrollback of `rows` rows.
    pub fn oldest_line_with(&self, rows: u64) -> u64 {
        let total: u64 = self.segments.iter().map(|s| s.end - s.start).sum();
        let mut drop = total.saturating_sub(rows);
        for s in &self.segments {
            let len = s.end - s.start;
            if drop < len {
                return s.start + drop;
            }
            drop -= len;
        }
        self.history_lines
    }

    /// Local scrollback rows kept (not counting the screen).
    pub fn history_len(&self) -> usize {
        self.term.history_rows().len()
    }

    /// Absolute number of the first visible screen row.
    pub fn screen_top(&self) -> u64 {
        self.term.history_lines()
    }

    /// Absolute number of the oldest line kept locally.
    pub fn first_line(&self) -> u64 {
        self.screen_top() - self.history_len() as u64
    }

    /// One past the last line (the screen's bottom row + 1).
    pub fn end_line(&self) -> u64 {
        self.screen_top() + u64::from(self.size().rows)
    }

    /// The row at absolute `line`, if kept. History rows are trimmed of
    /// trailing blanks; screen rows have one cell per column.
    pub fn row(&self, line: u64) -> Option<&Arc<Row>> {
        let top = self.screen_top();
        if line >= top {
            return self.snapshot.rows().get(usize::try_from(line - top).ok()?);
        }
        let first = self.first_line();
        if line < first {
            return None;
        }
        self.term
            .history_rows()
            .get(usize::try_from(line - first).ok()?)
    }

    /// The cell at `p` (blank past a trimmed history row's end).
    pub fn cell(&self, p: Point) -> &Cell {
        self.row(p.line)
            .and_then(|r| r.cells().get(usize::from(p.col)))
            .unwrap_or(&Cell::BLANK)
    }

    // ── Viewport ────────────────────────────────────────────────────────

    /// Rows scrolled up from the live screen.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// No scrollback in the alternate screen (xterm's alt buffer has none).
    pub fn max_scroll(&self) -> usize {
        if self.modes().alt_screen {
            0
        } else {
            self.history_len()
        }
    }

    /// Scroll by `delta` rows (positive = up, into history). Returns
    /// whether the viewport moved.
    pub fn scroll_by(&mut self, delta: isize) -> bool {
        let max = self.max_scroll();
        let new = self.scroll.saturating_add_signed(delta).min(max);
        let moved = new != self.scroll;
        self.scroll = new;
        moved
    }

    /// Back to the live screen (typing does this, as xterm's
    /// `scrollOnUserInput`).
    pub fn scroll_to_bottom(&mut self) -> bool {
        let moved = self.scroll != 0;
        self.scroll = 0;
        moved
    }

    /// Put the viewport's top row `from_top` rows below the oldest kept
    /// line (xterm's `scrollToLine`).
    pub fn scroll_to_row(&mut self, from_top: usize) -> bool {
        let max = self.max_scroll();
        let new = max.saturating_sub(from_top);
        let moved = new != self.scroll;
        self.scroll = new;
        moved
    }

    /// Bring `line` into view, centred when it was out of view (the search
    /// addon's scroll to a match). Returns whether the viewport moved.
    pub fn scroll_to_line(&mut self, line: u64) -> bool {
        if self.viewport_row(line).is_some() {
            return false;
        }
        let half = u64::from(self.size().rows / 2);
        let first = self.first_line();
        let top = line.saturating_sub(half).max(first);
        self.scroll_to_row(usize::try_from(top - first).unwrap_or(usize::MAX))
    }

    /// Absolute number of the viewport's top row.
    pub fn viewport_top(&self) -> u64 {
        self.screen_top() - self.scroll.min(self.max_scroll()) as u64
    }

    /// Whether the viewport is at the top of the local scrollback (paging
    /// older history from the daemon starts here).
    pub fn at_top(&self) -> bool {
        self.scroll >= self.max_scroll()
    }

    /// The viewport row of absolute `line`, if visible.
    pub fn viewport_row(&self, line: u64) -> Option<u16> {
        let top = self.viewport_top();
        let rows = u64::from(self.size().rows);
        (line >= top && line < top + rows).then(|| (line - top) as u16)
    }

    // ── Selection ───────────────────────────────────────────────────────

    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }

    pub fn clear_selection(&mut self) -> bool {
        self.selection.take().is_some()
    }

    /// Start a selection at `p` (a mouse down).
    pub fn start_selection(&mut self, p: Point, mode: SelectionMode) {
        self.selection = Some(Selection {
            anchor: p,
            head: p,
            mode,
        });
    }

    /// Move the selection's head (a drag).
    pub fn extend_selection(&mut self, p: Point) {
        if let Some(s) = &mut self.selection {
            s.head = p;
        }
    }

    /// Select `start..=end` (a find match: xterm selects it, so ⌘C copies
    /// it).
    pub fn select_range(&mut self, start: Point, end: Point) {
        self.selection = Some(Selection {
            anchor: start,
            head: end,
            mode: SelectionMode::Exact,
        });
    }

    /// Select everything kept (⌘A).
    pub fn select_all(&mut self) {
        let last = self.end_line().saturating_sub(1);
        self.selection = Some(Selection {
            anchor: Point {
                line: self.first_line(),
                col: 0,
            },
            head: Point {
                line: last,
                col: self.size().cols.saturating_sub(1),
            },
            mode: SelectionMode::Cell,
        });
    }

    /// The selected span, ordered and expanded to words / lines by mode:
    /// `(start, end)` inclusive.
    pub fn selection_span(&self) -> Option<(Point, Point)> {
        let s = self.selection?;
        let (mut a, mut b) = if s.anchor <= s.head {
            (s.anchor, s.head)
        } else {
            (s.head, s.anchor)
        };
        match s.mode {
            SelectionMode::Cell => {
                if a == b && s.anchor == s.head {
                    // A click without a drag selects nothing.
                    return None;
                }
            }
            SelectionMode::Exact => {}
            SelectionMode::Word => {
                a = self.word_start(a);
                b = self.word_end(b);
            }
            SelectionMode::Line => {
                a.col = 0;
                b.col = self.size().cols.saturating_sub(1);
            }
        }
        Some((a, b))
    }

    /// Whether cell `p` is selected.
    pub fn is_selected(&self, span: (Point, Point), p: Point) -> bool {
        p >= span.0 && p <= span.1
    }

    /// The selected text: rows joined with `\n` unless soft-wrapped,
    /// trailing blanks of each row trimmed (as xterm's `getSelection`).
    pub fn selection_text(&self) -> Option<String> {
        let (a, b) = self.selection_span()?;
        let cols = self.size().cols;
        let mut out = String::new();
        for line in a.line..=b.line {
            let from = if line == a.line { a.col } else { 0 };
            let to = if line == b.line { b.col } else { cols - 1 };
            let mut text = String::new();
            for col in from..=to {
                let c = self.cell(Point { line, col });
                if c.flags.contains(CellFlags::WIDE_SPACER) {
                    continue;
                }
                text.push(c.ch);
                if let Some(z) = &c.zerowidth {
                    text.push_str(z);
                }
            }
            let wrapped = self.row(line).is_some_and(|r| r.wrapped()) && line != b.line;
            if wrapped {
                out.push_str(&text);
            } else {
                out.push_str(text.trim_end_matches(' '));
                if line != b.line {
                    out.push('\n');
                }
            }
        }
        // Blank rows below the text (⌘A on a short screen) are not copied.
        out.truncate(out.trim_end_matches('\n').len());
        Some(out)
    }

    /// A row's text and, per byte of it, the first and last column of the
    /// cell it is drawn in (file-links.ts `lineCells`: wide characters take
    /// two cells, so string offsets are not columns). Blank past the end of
    /// a trimmed history row.
    pub fn line_cells(&self, line: u64) -> LineCells {
        let mut out = LineCells::default();
        let Some(row) = self.row(line) else {
            return out;
        };
        for (x, c) in row.cells().iter().enumerate() {
            if c.flags.contains(CellFlags::WIDE_SPACER) {
                continue;
            }
            let col = x as u16;
            let end = if c.flags.contains(CellFlags::WIDE) {
                col + 1
            } else {
                col
            };
            let start = out.text.len();
            out.text.push(c.ch);
            if let Some(z) = &c.zerowidth {
                out.text.push_str(z);
            }
            for _ in start..out.text.len() {
                out.cols.push(col);
                out.ends.push(end);
            }
        }
        out
    }

    /// The OSC 8 hyperlink at `p` and the columns of its run on that row
    /// (xterm's OscLinkProvider: adjacent cells with the same URI).
    pub fn hyperlink_at(&self, p: Point) -> Option<(std::sync::Arc<str>, u16, u16)> {
        let row = self.row(p.line)?;
        let cells = row.cells();
        let uri = cells.get(usize::from(p.col))?.hyperlink.clone()?;
        let same = |i: usize| {
            cells
                .get(i)
                .and_then(|c| c.hyperlink.as_ref())
                .is_some_and(|u| *u == uri)
        };
        let mut a = usize::from(p.col);
        while a > 0 && same(a - 1) {
            a -= 1;
        }
        let mut b = usize::from(p.col);
        while same(b + 1) {
            b += 1;
        }
        Some((uri, a as u16, b as u16))
    }

    fn is_word(&self, p: Point) -> bool {
        let c = self.cell(p);
        c.ch.is_alphanumeric()
            || "-_./~:@%+#?=&".contains(c.ch)
            || c.flags.contains(CellFlags::WIDE_SPACER)
    }

    fn word_start(&self, mut p: Point) -> Point {
        if !self.is_word(p) {
            return p;
        }
        while p.col > 0
            && self.is_word(Point {
                col: p.col - 1,
                ..p
            })
        {
            p.col -= 1;
        }
        p
    }

    fn word_end(&self, mut p: Point) -> Point {
        if !self.is_word(p) {
            return p;
        }
        let last = self.size().cols.saturating_sub(1);
        while p.col < last
            && self.is_word(Point {
                col: p.col + 1,
                ..p
            })
        {
            p.col += 1;
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use civet_client::records::encode;
    use civet_proto::PaneId;

    /// The daemon's side: a pane terminal and the last snapshot sent.
    struct Server {
        term: PaneTerminal,
        sent: Option<Arc<Snapshot>>,
    }

    impl Server {
        fn new(cols: u16, rows: u16) -> Self {
            Self {
                term: PaneTerminal::new(TermConfig {
                    size: TermSize::new(cols, rows),
                    scrollback_limit: 10_000,
                }),
                sent: None,
            }
        }

        /// The next update as one channel record (what `PaneView` sends).
        fn record(&mut self) -> Vec<u8> {
            let enc = self.term.encode_update(self.sent.as_deref());
            self.sent = Some(self.term.snapshot());
            let u = enc.into_screen_update(PaneId(1), 0);
            let mut h = RecordHeader::new(RecordKind::Screen);
            h.cols = u.size.cols;
            h.rows = u.size.rows;
            h.state = u.state;
            h.history_start = u.history_start;
            h.history_lines = u.history_lines;
            if u.kind == civet_proto::UpdateKind::Full {
                h.flags |= flags::FULL;
            }
            encode(&h, &u.payload)
        }

        fn full(&mut self) -> Vec<u8> {
            self.sent = None;
            self.record()
        }
    }

    fn text(s: &Screen, line: u64) -> String {
        let Some(row) = s.row(line) else {
            return String::new();
        };
        let t: String = row.cells().iter().map(|c| c.ch).collect();
        t.trim_end().to_owned()
    }

    #[test]
    fn screen_and_scrollback_follow_the_server() {
        let mut srv = Server::new(20, 4);
        let mut s = Screen::new(TermSize::new(80, 24));
        for i in 0..10 {
            srv.term.feed(format!("line {i}\r\n").as_bytes());
        }
        let a = s.apply_message(&srv.record()).unwrap();
        assert_eq!(a.resized, Some(TermSize::new(20, 4)));
        assert_eq!(s.snapshot().screen_text(), srv.term.screen_text());
        // 10 lines + the cursor's empty row on a 4-row screen: 7 scrolled off,
        // replayed into the local scrollback in order.
        assert_eq!(s.history_len(), 7);
        assert_eq!(text(&s, s.first_line()), "line 0");
        assert_eq!(text(&s, s.screen_top() - 1), "line 6");
        assert_eq!(text(&s, s.screen_top()), "line 7");

        // Diffs keep appending.
        srv.term.feed(b"line 10\r\nline 11\r\n");
        s.apply_message(&srv.record()).unwrap();
        assert_eq!(s.snapshot().screen_text(), srv.term.screen_text());
        assert_eq!(s.history_len(), 9);
        assert_eq!(text(&s, s.screen_top() - 1), "line 8");
    }

    #[test]
    fn a_full_restarts_the_scrollback() {
        let mut srv = Server::new(20, 4);
        let mut s = Screen::new(TermSize::new(20, 4));
        for i in 0..10 {
            srv.term.feed(format!("line {i}\r\n").as_bytes());
        }
        s.apply_message(&srv.record()).unwrap();
        s.apply_message(&srv.full()).unwrap();
        assert_eq!(s.history_len(), 7, "replayed once, not appended twice");
        assert_eq!(text(&s, s.first_line()), "line 0");
    }

    #[test]
    fn a_scrolled_viewport_stays_on_its_text() {
        let mut srv = Server::new(20, 4);
        let mut s = Screen::new(TermSize::new(20, 4));
        for i in 0..10 {
            srv.term.feed(format!("line {i}\r\n").as_bytes());
        }
        s.apply_message(&srv.record()).unwrap();
        assert!(s.scroll_by(3));
        let top = s.viewport_top();
        assert_eq!(text(&s, top), "line 4");
        srv.term.feed(b"line 10\r\nline 11\r\n");
        s.apply_message(&srv.record()).unwrap();
        assert_eq!(s.viewport_top(), top);
        assert_eq!(text(&s, s.viewport_top()), "line 4");
        assert!(s.scroll_to_bottom());
        assert_eq!(s.viewport_top(), s.screen_top());
        // Can't scroll past the oldest kept line.
        s.scroll_by(1000);
        assert_eq!(s.viewport_top(), s.first_line());
        assert!(s.at_top());
    }

    #[test]
    fn records_track_state_acks_gaps_and_close() {
        let mut s = Screen::new(TermSize::new(20, 4));
        let mut h = RecordHeader::new(RecordKind::Screen);
        (h.cols, h.rows, h.state, h.acked_input_seq) = (20, 4, 5, 3);
        (h.history_start, h.history_lines) = (0, 0);
        s.apply_message(&encode(&h, b"hi")).unwrap();
        assert_eq!((s.state, s.acked_input_seq), (5, 3));

        let mut ack = RecordHeader::new(RecordKind::InputAck);
        ack.acked_input_seq = 9;
        s.apply_message(&encode(&ack, &[])).unwrap();
        assert_eq!(s.acked_input_seq, 9);

        let mut gap = h;
        (gap.state, gap.flags, gap.history_start, gap.history_lines) =
            (6, flags::HISTORY_GAP, 50, 60);
        let a = s.apply_message(&encode(&gap, &[])).unwrap();
        assert_eq!(a.gaps, vec![0..50]);
        assert_eq!(s.history_lines, 60);

        // A prediction overlay paints but does not move the server state.
        let mut p = RecordHeader::new(RecordKind::Predict);
        (p.cols, p.rows, p.state) = (20, 4, 99);
        s.apply_message(&encode(&p, b"x")).unwrap();
        assert_eq!(s.state, 6);
        assert_eq!(s.snapshot().row_text(0), "hix");

        let closed = encode(&RecordHeader::new(RecordKind::PaneClosed), &[]);
        assert!(s.apply_message(&closed).unwrap().closed);
        assert!(!s.apply_message(&closed).unwrap().closed, "reported once");
    }

    #[test]
    fn selection_text_words_and_lines() {
        let mut srv = Server::new(20, 4);
        let mut s = Screen::new(TermSize::new(20, 4));
        srv.term.feed(b"hello wide world\r\nfoo/bar.rs:12 x\r\n");
        // A soft-wrapped row joins without a newline.
        srv.term.feed(b"0123456789abcdefghijKLM");
        s.apply_message(&srv.record()).unwrap();
        let top = s.screen_top();
        let p = |line: u64, col: u16| Point {
            line: top + line,
            col,
        };

        s.start_selection(p(0, 6), SelectionMode::Cell);
        assert_eq!(s.selection_text(), None, "a click selects nothing");
        s.extend_selection(p(1, 2));
        assert_eq!(s.selection_text().unwrap(), "wide world\nfoo");

        s.start_selection(p(1, 5), SelectionMode::Word);
        assert_eq!(s.selection_text().unwrap(), "foo/bar.rs:12");

        s.start_selection(p(0, 3), SelectionMode::Line);
        s.extend_selection(p(0, 3));
        assert_eq!(s.selection_text().unwrap(), "hello wide world");

        // Soft wraps survive in history (the replay keeps them); visible
        // rows are repainted cell by cell and lose them, as in xterm.js.
        srv.term.feed(b"\r\n\r\n\r\n\r\n");
        s.apply_message(&srv.record()).unwrap();
        let wrapped = s.first_line() + 2;
        assert!(s.row(wrapped).unwrap().wrapped());
        s.start_selection(
            Point {
                line: wrapped,
                col: 0,
            },
            SelectionMode::Cell,
        );
        s.extend_selection(Point {
            line: wrapped + 1,
            col: 2,
        });
        assert_eq!(s.selection_text().unwrap(), "0123456789abcdefghijKLM");
    }

    fn hdr(flags_: u8, state: u64, start: u64, lines: u64) -> Vec<u8> {
        let mut h = RecordHeader::new(RecordKind::Screen);
        (h.cols, h.rows, h.state, h.flags) = (20, 4, state, flags_);
        (h.history_start, h.history_lines) = (start, lines);
        encode(&h, &[])
    }

    #[test]
    fn segments_gaps_and_the_oldest_local_line() {
        // pane-stream.test.ts.
        let mut s = Screen::new(TermSize::new(20, 4));
        assert_eq!(s.oldest_line_with(0), 0);
        s.apply_message(&hdr(flags::FULL, 1, 1000, 2000)).unwrap();
        assert_eq!(s.segments, vec![1000..2000]);
        assert_eq!(s.oldest_line_with(1000), 1000);
        assert_eq!(s.oldest_line_with(5000), 1000, "more rows than replayed");
        assert_eq!(s.oldest_line_with(400), 1600, "oldest rows trimmed");
        assert_eq!(s.oldest_line_with(0), 2000);
        // A contiguous diff extends the segment.
        s.apply_message(&hdr(0, 2, 2000, 2050)).unwrap();
        assert_eq!(s.segments, vec![1000..2050]);
        // A coalesced burst: 2050..5000 skipped, 5000..7000 replayed.
        let a = s
            .apply_message(&hdr(flags::HISTORY_GAP, 3, 5000, 7000))
            .unwrap();
        assert_eq!(a.gaps, vec![2050..5000]);
        assert_eq!(s.segments, vec![1000..2050, 5000..7000]);
        assert_eq!(s.history_lines, 7000);
        assert_eq!(s.oldest_line_with(2000), 5000);
        assert_eq!(s.oldest_line_with(2100), 1950);
        // A new Full starts over.
        s.apply_message(&hdr(flags::FULL, 9, 6500, 7500)).unwrap();
        assert_eq!(s.segments, vec![6500..7500]);
    }

    #[test]
    fn line_cells_map_bytes_to_columns_and_links_to_runs() {
        let mut srv = Server::new(20, 4);
        let mut s = Screen::new(TermSize::new(20, 4));
        srv.term
            .feed("a界b \x1b]8;;https://x.dev\x1b\\link\x1b]8;;\x1b\\ z".as_bytes());
        s.apply_message(&srv.record()).unwrap();
        let top = s.screen_top();
        let lc = s.line_cells(top);
        assert!(lc.text.starts_with("a界b link z"), "{:?}", lc.text);
        // The wide character is 3 bytes in cell 1 (ending in 2); "b" is in
        // cell 3.
        assert_eq!(&lc.cols[..5], &[0, 1, 1, 1, 3]);
        assert_eq!(&lc.ends[..5], &[0, 2, 2, 2, 3]);
        let (uri, a, b) = s.hyperlink_at(Point { line: top, col: 6 }).unwrap();
        assert_eq!((&*uri, a, b), ("https://x.dev", 5, 8));
        assert!(s.hyperlink_at(Point { line: top, col: 10 }).is_none());
    }
}
