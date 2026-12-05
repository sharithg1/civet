//! Links in a pane's output, as xterm.js finds them in the Tauri app
//! (pane-controller.ts + file-links.ts):
//!
//! 1. OSC 8 hyperlinks the program marks itself (Claude Code does for URLs
//!    and "PR #7"): xterm's own provider, first. They open like printed
//!    URLs (`http(s)` only).
//! 2. `http(s)://` URLs printed in a row (`webLinkProvider`).
//! 3. File paths printed in a row (`fileLinkProvider`), once the host says
//!    they are files (`stat_host_file`, cached for [`FILE_LINK_TTL`]).
//!
//! Links are per buffer row (xterm's providers read one row). A link shows
//! underlined with a pointer while hovered; a click (press and release on
//! the same link, no drag) activates it, no modifier needed.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use civet_client::hosts::HostFile;

use super::screen::{Point, Screen};
use crate::logic::terminal_paths::{find_path_candidates, find_urls};

/// file-links.ts `FILE_LINK_TTL_MS`: how long an answer about a path is
/// reused.
pub const FILE_LINK_TTL: Duration = Duration::from_secs(5);
/// file-links.ts `MAX_CACHED`.
pub const MAX_CACHED: usize = 500;
/// How long a link click on a path waits for the host's answer; a later
/// answer opens nothing (the user has moved on).
pub const LINK_CLICK_WAIT: Duration = Duration::from_secs(2);

/// What a link opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A web URL (OSC 8 or printed).
    Url(String),
    /// A file on the pane's host, with the line printed after it
    /// (`src/a.ts:12`).
    File { file: HostFile, line: Option<u32> },
}

/// A link on one row: columns `start..=end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub line: u64,
    pub start: u16,
    pub end: u16,
    pub target: LinkTarget,
}

impl Link {
    pub fn contains(&self, p: Point) -> bool {
        p.line == self.line && p.col >= self.start && p.col <= self.end
    }
}

/// What the host said about a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// Asked, no answer yet.
    Pending,
    Found(HostFile),
    /// Not a file (or the host can't say).
    Missing,
}

/// file-links.ts `FileResolver`: asks the host about a path once per
/// [`FILE_LINK_TTL`]; the oldest answers go first past [`MAX_CACHED`].
/// While a path is asked again its last answer still counts, so a link
/// under a resting pointer doesn't blink off each time its answer expires
/// (the view looks again on every screen change).
#[derive(Debug, Default)]
pub struct FileResolver {
    cache: HashMap<String, (Instant, Resolved)>,
    order: VecDeque<String>,
}

impl FileResolver {
    /// The fresh answer for `path`, if any.
    pub fn get(&self, path: &str, now: Instant) -> Option<&Resolved> {
        self.lookup(path, now)
            .and_then(|(r, fresh)| fresh.then_some(r))
    }

    /// The last answer for `path`, fresh or not.
    fn lookup(&self, path: &str, now: Instant) -> Option<(&Resolved, bool)> {
        self.cache
            .get(path)
            .map(|(at, r)| (r, now.duration_since(*at) < FILE_LINK_TTL))
    }

    /// Marks `path` as asked unless a fresh answer exists; true when the
    /// caller should ask the host now.
    pub fn start(&mut self, path: &str, now: Instant) -> bool {
        if self.get(path, now).is_some() {
            return false;
        }
        self.order.retain(|p| p != path);
        self.order.push_back(path.to_owned());
        // The last answer stands until the new one comes.
        let last = self
            .cache
            .remove(path)
            .map_or(Resolved::Pending, |(_, r)| r);
        self.cache.insert(path.to_owned(), (now, last));
        while self.cache.len() > MAX_CACHED {
            match self.order.pop_front() {
                Some(old) => {
                    self.cache.remove(&old);
                }
                None => break,
            }
        }
        true
    }

    /// Whether `path` was asked about and has no answer yet (a first ask:
    /// asking again keeps the last answer).
    pub fn is_pending(&self, path: &str) -> bool {
        matches!(self.cache.get(path), Some((_, Resolved::Pending)))
    }

    /// The host's answer for `path`.
    pub fn finish(&mut self, path: &str, file: Option<HostFile>) {
        if let Some((_, r)) = self.cache.get_mut(path) {
            *r = file.map_or(Resolved::Missing, Resolved::Found);
        }
    }
}

/// An OSC 8 URI that opens like a printed URL.
fn is_web(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The link at `p`, and the paths on its row to ask the host about (not
/// asked yet, or expired).
pub fn link_at(
    screen: &Screen,
    p: Point,
    resolver: &FileResolver,
    now: Instant,
) -> (Option<Link>, Vec<String>) {
    if let Some((uri, start, end)) = screen.hyperlink_at(p)
        && is_web(&uri)
    {
        let link = Link {
            line: p.line,
            start,
            end,
            target: LinkTarget::Url(Arc::<str>::clone(&uri).to_string()),
        };
        return (Some(link), Vec::new());
    }
    let lc = screen.line_cells(p.line);
    if lc.text.trim().is_empty() {
        return (None, Vec::new());
    }
    let span = |a: usize, b: usize| (lc.cols[a], lc.ends[b - 1]);
    for u in find_urls(&lc.text) {
        let (start, end) = span(u.start, u.end);
        if p.col >= start && p.col <= end {
            let link = Link {
                line: p.line,
                start,
                end,
                target: LinkTarget::Url(u.url),
            };
            return (Some(link), Vec::new());
        }
    }
    let mut ask = Vec::new();
    let mut found = None;
    for c in find_path_candidates(&lc.text) {
        let answer = resolver.lookup(&c.path, now);
        if !answer.is_some_and(|(_, fresh)| fresh) {
            ask.push(c.path.clone());
        }
        if let Some((Resolved::Found(file), _)) = answer {
            let (start, end) = span(c.start, c.end);
            if found.is_none() && p.col >= start && p.col <= end {
                found = Some(Link {
                    line: p.line,
                    start,
                    end,
                    target: LinkTarget::File {
                        file: file.clone(),
                        line: c.line,
                    },
                });
            }
        }
    }
    (found, ask)
}

/// The printed path (a file or not) at `p`, if any.
pub fn path_at(screen: &Screen, p: Point) -> Option<String> {
    let lc = screen.line_cells(p.line);
    find_path_candidates(&lc.text)
        .into_iter()
        .find(|c| p.col >= lc.cols[c.start] && p.col <= lc.ends[c.end - 1])
        .map(|c| c.path)
}

#[cfg(test)]
mod tests {
    use civet_client::records::{RecordHeader, RecordKind, encode};
    use civet_proto::TermSize;

    use super::*;

    fn screen(text: &str) -> Screen {
        let mut s = Screen::new(TermSize::new(60, 4));
        let mut h = RecordHeader::new(RecordKind::Screen);
        (h.cols, h.rows, h.state) = (60, 4, 1);
        s.apply_message(&encode(&h, text.as_bytes())).unwrap();
        s
    }

    fn pt(s: &Screen, col: u16) -> Point {
        Point {
            line: s.screen_top(),
            col,
        }
    }

    #[test]
    fn printed_urls_are_links_where_they_are() {
        let s = screen("see https://example.com/a. ok");
        let now = Instant::now();
        let r = FileResolver::default();
        let (l, _) = link_at(&s, pt(&s, 10), &r, now);
        let l = l.unwrap();
        assert_eq!((l.start, l.end), (4, 24));
        assert_eq!(l.target, LinkTarget::Url("https://example.com/a".into()));
        assert!(link_at(&s, pt(&s, 2), &r, now).0.is_none());
        assert!(
            link_at(&s, pt(&s, 25), &r, now).0.is_none(),
            "the full stop"
        );
    }

    #[test]
    fn osc8_links_come_first_and_only_for_the_web() {
        let s = screen(
            "\x1b]8;;https://github.com/o/r/pull/7\x1b\\PR #7\x1b]8;;\x1b\\ \
             \x1b]8;;file:///etc\x1b\\etc\x1b]8;;\x1b\\",
        );
        let r = FileResolver::default();
        let (l, _) = link_at(&s, pt(&s, 3), &r, Instant::now());
        let l = l.unwrap();
        assert_eq!((l.start, l.end), (0, 4));
        assert_eq!(
            l.target,
            LinkTarget::Url("https://github.com/o/r/pull/7".into())
        );
        assert!(link_at(&s, pt(&s, 7), &r, Instant::now()).0.is_none());
    }

    #[test]
    fn file_paths_become_links_once_the_host_says_they_are_files() {
        let s = screen("error at src/app.ts:12:5 and/or x");
        let mut r = FileResolver::default();
        let now = Instant::now();
        let (l, ask) = link_at(&s, pt(&s, 12), &r, now);
        assert!(l.is_none());
        assert_eq!(ask, ["src/app.ts", "and/or"]);
        for p in &ask {
            assert!(r.start(p, now));
        }
        // Asked once per TTL.
        assert!(!r.start("src/app.ts", now));
        assert!(link_at(&s, pt(&s, 12), &r, now).1.is_empty());
        let file = HostFile {
            path: "/w/src/app.ts".into(),
            size: 10,
        };
        r.finish("src/app.ts", Some(file.clone()));
        r.finish("and/or", None);
        let (l, _) = link_at(&s, pt(&s, 12), &r, now);
        let l = l.unwrap();
        assert_eq!((l.start, l.end), (9, 23));
        assert_eq!(
            l.target,
            LinkTarget::File {
                file,
                line: Some(12)
            }
        );
        assert!(link_at(&s, pt(&s, 26), &r, now).0.is_none(), "not a file");
        // Expired answers are asked again, and still link until the new
        // answer comes.
        let later = now + FILE_LINK_TTL;
        assert!(r.get("src/app.ts", later).is_none());
        let (l, ask) = link_at(&s, pt(&s, 12), &r, later);
        assert!(l.is_some(), "the last answer still links");
        assert_eq!(ask, ["src/app.ts", "and/or"]);
        assert!(r.start("src/app.ts", later));
        assert!(link_at(&s, pt(&s, 12), &r, later).0.is_some());
        r.finish("src/app.ts", None);
        assert!(link_at(&s, pt(&s, 12), &r, later).0.is_none(), "gone now");
    }

    #[test]
    fn the_cache_drops_the_oldest_answers() {
        let mut r = FileResolver::default();
        let now = Instant::now();
        for i in 0..=MAX_CACHED {
            r.start(&format!("f{i}"), now);
        }
        assert!(r.get("f0", now).is_none());
        assert!(r.get("f1", now).is_some());
        assert!(r.get(&format!("f{MAX_CACHED}"), now).is_some());
    }

    #[test]
    fn links_map_bytes_to_cells_past_wide_characters() {
        let s = screen("界界 https://a.dev/x");
        let r = FileResolver::default();
        let (l, _) = link_at(&s, pt(&s, 6), &r, Instant::now());
        let l = l.unwrap();
        assert_eq!((l.start, l.end), (5, 19));
    }
}
