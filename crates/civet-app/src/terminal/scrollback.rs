//! Lazy scrollback paging (scrollback-pager.ts, docs/ARCHITECTURE.md
//! "Scrollback").
//!
//! History older than what was replayed into the live terminal is fetched
//! page by page with `fetch_scrollback { before: { end, limit } }` when the
//! user scrolls to the top, and shown in the history view above the live
//! terminal (`history`). Lines skipped by coalescing (`HISTORY_GAP`) are
//! fetched on demand with `range`.
//!
//! The pager is a plain state machine: [`ScrollbackPager::begin_older`]
//! hands out the query, the caller runs it on the pane's I/O and passes the
//! answer to [`ScrollbackPager::finish_older`].

use std::ops::Range;

use civet_client::events::ScrollbackPageView;
use civet_proto::ScrollbackQuery;

/// scrollback-pager.ts `SCROLLBACK_PAGE_LINES`.
pub const SCROLLBACK_PAGE_LINES: u32 = 500;
/// `MAX_GAP_FETCH_LINES`: the newest lines of a gap fetched at most.
pub const MAX_GAP_FETCH_LINES: u64 = 5000;

/// One history line from the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryLine {
    pub line: u64,
    pub vt: String,
    pub wrapped: bool,
}

/// Older history of one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollbackPager {
    /// Older history (contiguous, oldest first) loaded above the live
    /// terminal.
    pub lines: Vec<HistoryLine>,
    /// Oldest line the daemon still retains (known after the first fetch).
    pub oldest_available: Option<u64>,
    pub loading: bool,
    pub error: Option<String>,
    page_lines: u32,
}

impl Default for ScrollbackPager {
    fn default() -> Self {
        Self::new(SCROLLBACK_PAGE_LINES)
    }
}

impl ScrollbackPager {
    pub fn new(page_lines: u32) -> Self {
        Self {
            lines: Vec::new(),
            oldest_available: None,
            loading: false,
            error: None,
            page_lines,
        }
    }

    /// Absolute number of the oldest loaded line.
    pub fn oldest_loaded(&self) -> Option<u64> {
        self.lines.first().map(|l| l.line)
    }

    /// True when the daemon has nothing older than what is shown.
    pub fn exhausted(&self, oldest_local: u64) -> bool {
        let oldest = self.oldest_loaded().unwrap_or(oldest_local);
        match self.oldest_available {
            Some(a) => oldest <= a,
            None => oldest == 0,
        }
    }

    /// The query for the page before the oldest line we have
    /// (`oldest_local`: the oldest line still in the live terminal's
    /// scrollback, when nothing has been paged yet), or None while loading
    /// or when nothing older is retained. Marks the pager loading.
    pub fn begin_older(&mut self, oldest_local: u64) -> Option<ScrollbackQuery> {
        if self.loading || self.exhausted(oldest_local) {
            return None;
        }
        let end = self.oldest_loaded().unwrap_or(oldest_local);
        self.loading = true;
        self.error = None;
        Some(ScrollbackQuery::Before {
            end: Some(end),
            limit: self.page_lines,
        })
    }

    /// The answer to [`Self::begin_older`]'s `query`; returns the number of
    /// lines added.
    pub fn finish_older(
        &mut self,
        query: ScrollbackQuery,
        result: Result<ScrollbackPageView, String>,
    ) -> usize {
        self.loading = false;
        let ScrollbackQuery::Before { end: Some(end), .. } = query else {
            return 0;
        };
        match result {
            Ok(page) => {
                self.oldest_available = Some(page.oldest_available);
                let fresh: Vec<HistoryLine> = to_lines(&page)
                    .into_iter()
                    .filter(|l| l.line < end)
                    .collect();
                let n = fresh.len();
                if n == 0 && page.start >= end {
                    // Nothing older is retained (evicted): stop asking.
                    self.oldest_available = Some(end);
                }
                self.lines.splice(0..0, fresh);
                n
            }
            Err(e) => {
                self.error = Some(e);
                0
            }
        }
    }

    /// The query for lines skipped by coalescing: the newest
    /// [`MAX_GAP_FETCH_LINES`] of `gap`.
    pub fn gap_query(gap: &Range<u64>) -> ScrollbackQuery {
        let start = gap.start.max(gap.end.saturating_sub(MAX_GAP_FETCH_LINES));
        ScrollbackQuery::Range {
            start,
            end: gap.end,
        }
    }

    /// Forget what was loaded (a Full replaced the live terminal).
    pub fn reset(&mut self) {
        self.lines.clear();
        self.oldest_available = None;
        self.error = None;
    }
}

/// The lines of a page.
pub fn to_lines(page: &ScrollbackPageView) -> Vec<HistoryLine> {
    page.lines
        .iter()
        .enumerate()
        .map(|(i, vt)| HistoryLine {
            line: page.start + i as u64,
            vt: vt.clone(),
            wrapped: page.wrapped.get(i).copied().unwrap_or(false),
        })
        .collect()
}

/// History lines as VT for a read-only terminal: wrapped rows continue
/// without CRLF (`historyToVt`).
pub fn history_to_vt(lines: &[HistoryLine]) -> String {
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        out.push_str(&l.vt);
        if i + 1 < lines.len() && !l.wrapped {
            out.push_str("\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon's side: lines `oldest..end_available`.
    fn server(oldest: u64, end_available: u64, q: &ScrollbackQuery) -> ScrollbackPageView {
        let (start, end) = match *q {
            ScrollbackQuery::Before { end, limit } => {
                let end = end.unwrap_or(end_available).min(end_available);
                (oldest.max(end.saturating_sub(u64::from(limit))), end)
            }
            ScrollbackQuery::Range { start, end } => (oldest.max(start), end_available.min(end)),
        };
        let lines: Vec<String> = (start..end.max(start)).map(|i| format!("L{i}")).collect();
        ScrollbackPageView {
            start,
            oldest_available: oldest,
            end_available,
            wrapped: vec![false; lines.len()],
            lines,
        }
    }

    fn load(
        p: &mut ScrollbackPager,
        local: u64,
        oldest: u64,
        end: u64,
    ) -> Option<(ScrollbackQuery, usize)> {
        let q = p.begin_older(local)?;
        let n = p.finish_older(q, Ok(server(oldest, end, &q)));
        Some((q, n))
    }

    #[test]
    fn pages_upward_from_the_oldest_local_line_until_the_retained_start() {
        let mut p = ScrollbackPager::new(300);
        let (q, n) = load(&mut p, 1000, 100, 2000).unwrap();
        assert_eq!(
            q,
            ScrollbackQuery::Before {
                end: Some(1000),
                limit: 300
            }
        );
        assert_eq!(n, 300);
        assert_eq!(p.oldest_loaded(), Some(700));
        assert_eq!(p.lines.last().unwrap().line, 999);
        let (q, n) = load(&mut p, 1000, 100, 2000).unwrap();
        assert_eq!(
            q,
            ScrollbackQuery::Before {
                end: Some(700),
                limit: 300
            }
        );
        assert_eq!(n, 300);
        assert_eq!(load(&mut p, 1000, 100, 2000).unwrap().1, 300);
        assert_eq!(p.oldest_loaded(), Some(100));
        assert!(p.exhausted(1000));
        assert!(load(&mut p, 1000, 100, 2000).is_none());
        let lines: Vec<u64> = p.lines.iter().map(|l| l.line).collect();
        assert_eq!(lines, (100..1000).collect::<Vec<_>>());
    }

    #[test]
    fn does_nothing_when_the_local_scrollback_reaches_line_0() {
        let mut p = ScrollbackPager::default();
        assert!(p.begin_older(0).is_none());
    }

    #[test]
    fn one_load_at_a_time() {
        let mut p = ScrollbackPager::new(10);
        let q = p.begin_older(100).unwrap();
        assert!(p.loading);
        assert!(p.begin_older(100).is_none());
        assert_eq!(p.finish_older(q, Ok(server(0, 5000, &q))), 10);
        assert!(!p.loading);
    }

    #[test]
    fn records_fetch_errors() {
        let mut p = ScrollbackPager::default();
        let q = p.begin_older(10).unwrap();
        assert_eq!(p.finish_older(q, Err("connection lost".into())), 0);
        assert_eq!(p.error.as_deref(), Some("connection lost"));
        assert!(!p.loading);
    }

    #[test]
    fn stops_when_older_history_was_evicted() {
        let mut p = ScrollbackPager::new(10);
        let q = p.begin_older(50).unwrap();
        // The daemon no longer has anything before 50.
        let page = ScrollbackPageView {
            start: 50,
            oldest_available: 0,
            end_available: 60,
            lines: Vec::new(),
            wrapped: Vec::new(),
        };
        assert_eq!(p.finish_older(q, Ok(page)), 0);
        assert!(p.exhausted(50));
    }

    #[test]
    fn gaps_are_fetched_with_a_bounded_range() {
        assert_eq!(
            ScrollbackPager::gap_query(&(10..20)),
            ScrollbackQuery::Range { start: 10, end: 20 }
        );
        assert_eq!(
            ScrollbackPager::gap_query(&(0..90_000)),
            ScrollbackQuery::Range {
                start: 85_000,
                end: 90_000
            }
        );
    }

    #[test]
    fn history_to_vt_joins_with_crlf_except_after_wrapped_rows() {
        let l = |line, vt: &str, wrapped| HistoryLine {
            line,
            vt: vt.into(),
            wrapped,
        };
        assert_eq!(
            history_to_vt(&[l(1, "a", true), l(2, "b", false), l(3, "c", false)]),
            "ab\r\nc"
        );
    }
}
