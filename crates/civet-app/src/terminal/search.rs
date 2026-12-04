//! Find in a terminal (find-keys.ts + @xterm/addon-search): the matches of a
//! query in the local scrollback and screen, with case / whole-word / regex
//! options, and stepping through them as the search addon does.
//!
//! Lines are searched as xterm translates them: soft-wrapped rows joined
//! into one line, trailing blanks trimmed. Matches are kept by absolute line
//! number, so they stay on their text while output arrives. Older history
//! still on the host is not searched (as in the TS).

use gpui::Keystroke;
use regex::{Regex, RegexBuilder};

use super::options::FIND_HIGHLIGHT_LIMIT;
use super::screen::{Point, Screen};

/// The find bar's toggles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
}

/// A find shortcut (find-keys.ts `FindAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindAction {
    Open,
    Next,
    Previous,
}

/// What a key in the find bar's input does (`FindInputAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindInputAction {
    Find(FindAction),
    Close,
}

/// The pane-level find shortcut in `ks` (find-keys.ts `findShortcut`):
/// ⌘F / ⌘G / ⇧⌘G on macOS, Ctrl+Shift+F elsewhere (plain Ctrl+F is
/// forward-char in shells).
pub fn find_shortcut(ks: &Keystroke, is_mac: bool) -> Option<FindAction> {
    let m = &ks.modifiers;
    if m.alt {
        return None;
    }
    let key = ks.key.to_lowercase();
    if is_mac {
        if !m.platform || m.control {
            return None;
        }
        return match key.as_str() {
            "f" if !m.shift => Some(FindAction::Open),
            "g" if m.shift => Some(FindAction::Previous),
            "g" => Some(FindAction::Next),
            _ => None,
        };
    }
    (m.control && m.shift && !m.platform && key == "f").then_some(FindAction::Open)
}

/// What a key in the find bar's input does (`findInputAction`).
pub fn find_input_action(ks: &Keystroke, is_mac: bool) -> Option<FindInputAction> {
    let m = &ks.modifiers;
    match ks.key.as_str() {
        "escape" => return Some(FindInputAction::Close),
        "enter" if !m.platform && !m.control && !m.alt => {
            return Some(FindInputAction::Find(if m.shift {
                FindAction::Previous
            } else {
                FindAction::Next
            }));
        }
        _ => {}
    }
    find_shortcut(ks, is_mac).map(FindInputAction::Find)
}

fn build_regex(query: &str, opts: FindOptions) -> Result<Regex, String> {
    let pattern = if opts.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|e| e.to_string())
}

/// Why `query` cannot be searched (an invalid regex), or None
/// (`findQueryError`).
pub fn find_query_error(query: &str, opts: FindOptions) -> Option<String> {
    if !opts.regex || query.is_empty() {
        return None;
    }
    build_regex(query, opts).err()
}

/// The find bar's counter: "3 of 12", "No results", "1000+ matches"
/// (`findResultLabel`). `results` is (index of the selected match, count).
pub fn find_result_label(
    query: &str,
    results: Option<(Option<usize>, usize)>,
    limit: usize,
) -> String {
    let Some((index, count)) = results else {
        return String::new();
    };
    if query.is_empty() {
        return String::new();
    }
    if count == 0 {
        return "No results".into();
    }
    match index {
        None if count >= limit => format!("{limit}+ matches"),
        None => format!("{count} {}", if count == 1 { "match" } else { "matches" }),
        Some(i) => format!(
            "{} of {count}{}",
            i + 1,
            if count >= limit { "+" } else { "" }
        ),
    }
}

/// One match: first and last cell (inclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    pub start: Point,
    pub end: Point,
}

impl Match {
    /// Whether cell `p` is in the match.
    pub fn contains(&self, p: Point) -> bool {
        p >= self.start && p <= self.end
    }
}

/// Characters that end a whole word (the search addon's
/// `NON_WORD_CHARACTERS`).
const NON_WORD: &str = " ~!@#$%^&*()+`-=[]{}|\\;:\"',./<>?";

/// One logical line: text and the cell of each byte.
struct Logical {
    text: String,
    cells: Vec<Point>,
}

/// The lines of `screen` from `first` to `end`, wrapped rows joined.
fn logical_lines(screen: &Screen) -> Vec<Logical> {
    let mut out: Vec<Logical> = Vec::new();
    let mut joining = false;
    for line in screen.first_line()..screen.end_line() {
        let lc = screen.line_cells(line);
        if !joining {
            out.push(Logical {
                text: String::new(),
                cells: Vec::new(),
            });
        }
        let cur = out.last_mut().expect("a line");
        cur.text.push_str(&lc.text);
        cur.cells
            .extend(lc.cols.iter().map(|&col| Point { line, col }));
        joining = screen.row(line).is_some_and(|r| r.wrapped());
        if !joining {
            let trimmed = cur.text.trim_end_matches(' ').len();
            cur.text.truncate(trimmed);
            cur.cells.truncate(trimmed);
        }
    }
    out
}

/// Every match of `query` in `screen`, oldest first, at most `limit`.
pub fn find_all(
    screen: &Screen,
    query: &str,
    opts: FindOptions,
    limit: usize,
) -> Result<Vec<Match>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_regex(query, opts)?;
    let mut out = Vec::new();
    for l in logical_lines(screen) {
        for m in re.find_iter(&l.text) {
            if m.is_empty() {
                continue;
            }
            if opts.whole_word {
                let before = l.text[..m.start()].chars().next_back();
                let after = l.text[m.end()..].chars().next();
                let edge = |c: Option<char>| c.is_none_or(|c| NON_WORD.contains(c));
                if !edge(before) || !edge(after) {
                    continue;
                }
            }
            let start = l.cells[m.start()];
            // The last byte's cell; a wide character ends one column on.
            let mut end = l.cells[m.end() - 1];
            if screen.cell(end).flags.contains(civet_term::CellFlags::WIDE) {
                end.col += 1;
            }
            out.push(Match { start, end });
            if out.len() >= limit {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// The find state of one terminal: the query, its matches and the selected
/// one (the search addon's results tracker).
#[derive(Debug, Clone, Default)]
pub struct Find {
    pub query: String,
    pub options: FindOptions,
    pub matches: Vec<Match>,
    pub active: Option<Match>,
    /// A search ran (the counter shows); cleared by [`Find::clear`].
    pub searched: bool,
}

impl Find {
    /// (index of the active match, count) for the counter.
    pub fn results(&self) -> Option<(Option<usize>, usize)> {
        if !self.searched {
            return None;
        }
        let index = self
            .active
            .and_then(|a| self.matches.iter().position(|m| *m == a));
        Some((index, self.matches.len()))
    }

    /// The counter's text.
    pub fn label(&self) -> String {
        if find_query_error(&self.query, self.options).is_some() {
            return "Bad regex".into();
        }
        find_result_label(&self.query, self.results(), FIND_HIGHLIGHT_LIMIT)
    }

    /// Drop the highlights (the selected text stays selected).
    pub fn clear(&mut self) {
        self.matches.clear();
        self.active = None;
        self.searched = false;
    }

    /// Search `screen` for `query` and select the next or previous match.
    /// `incremental` (typing) keeps the current match while it still
    /// matches. Returns the selected match.
    pub fn search(
        &mut self,
        screen: &Screen,
        query: &str,
        options: FindOptions,
        action: FindAction,
        incremental: bool,
    ) -> Option<Match> {
        let changed = query != self.query || options != self.options;
        self.query = query.to_owned();
        self.options = options;
        match find_all(screen, query, options, FIND_HIGHLIGHT_LIMIT) {
            Ok(m) => self.matches = m,
            Err(_) => {
                self.clear();
                return None;
            }
        }
        self.searched = !query.is_empty();
        let keep = incremental || changed;
        self.active = match action {
            FindAction::Previous => self.previous(),
            _ => self.next(keep),
        };
        self.active
    }

    /// Re-run the search after output (the addon does it 200 ms after a
    /// write, without scrolling): keeps the selected match if it is still
    /// there, else the closest one before it.
    pub fn refresh(&mut self, screen: &Screen) {
        if !self.searched {
            return;
        }
        let Ok(m) = find_all(screen, &self.query, self.options, FIND_HIGHLIGHT_LIMIT) else {
            return;
        };
        self.matches = m;
        self.active = self.active.and_then(|a| {
            self.matches
                .iter()
                .find(|m| m.start == a.start)
                .or_else(|| self.matches.iter().rev().find(|m| m.start < a.start))
                .copied()
        });
    }

    /// The first match at (`keep`) or after the selected one, wrapping;
    /// the first match when nothing is selected.
    fn next(&self, keep: bool) -> Option<Match> {
        let Some(a) = self.active else {
            return self.matches.first().copied();
        };
        self.matches
            .iter()
            .find(|m| {
                if keep {
                    m.start >= a.start
                } else {
                    m.start > a.start
                }
            })
            .or_else(|| self.matches.first())
            .copied()
    }

    /// The last match before the selected one, wrapping; the last match
    /// when nothing is selected.
    fn previous(&self) -> Option<Match> {
        let Some(a) = self.active else {
            return self.matches.last().copied();
        };
        self.matches
            .iter()
            .rev()
            .find(|m| m.start < a.start)
            .or_else(|| self.matches.last())
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use civet_client::records::{RecordHeader, RecordKind, encode};
    use civet_proto::TermSize;

    use super::*;

    fn ks(s: &'static str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn find_shortcut_maps_cmd_f_cmd_g_shift_cmd_g_on_macos() {
        assert_eq!(find_shortcut(&ks("cmd-f"), true), Some(FindAction::Open));
        assert_eq!(find_shortcut(&ks("cmd-g"), true), Some(FindAction::Next));
        assert_eq!(
            find_shortcut(&ks("cmd-shift-g"), true),
            Some(FindAction::Previous)
        );
        // Ctrl+F (forward-char) and other modifiers are not find keys.
        assert_eq!(find_shortcut(&ks("ctrl-f"), true), None);
        assert_eq!(find_shortcut(&ks("f"), true), None);
        assert_eq!(find_shortcut(&ks("cmd-shift-f"), true), None);
        assert_eq!(find_shortcut(&ks("cmd-alt-f"), true), None);
        assert_eq!(find_shortcut(&ks("cmd-c"), true), None);
        // Ctrl+Shift+F elsewhere.
        assert_eq!(
            find_shortcut(&ks("ctrl-shift-f"), false),
            Some(FindAction::Open)
        );
        assert_eq!(find_shortcut(&ks("ctrl-f"), false), None);
        assert_eq!(find_shortcut(&ks("cmd-f"), false), None);
    }

    #[test]
    fn find_input_action_steps_closes_and_takes_pane_shortcuts() {
        use FindInputAction::*;
        assert_eq!(
            find_input_action(&ks("enter"), true),
            Some(Find(FindAction::Next))
        );
        assert_eq!(
            find_input_action(&ks("shift-enter"), true),
            Some(Find(FindAction::Previous))
        );
        assert_eq!(find_input_action(&ks("escape"), true), Some(Close));
        assert_eq!(
            find_input_action(&ks("cmd-g"), true),
            Some(Find(FindAction::Next))
        );
        assert_eq!(
            find_input_action(&ks("cmd-f"), true),
            Some(Find(FindAction::Open))
        );
        assert_eq!(find_input_action(&ks("a"), true), None);
        assert_eq!(find_input_action(&ks("cmd-enter"), true), None);
    }

    #[test]
    fn find_query_error_only_for_bad_regexes() {
        let re = FindOptions {
            regex: true,
            ..Default::default()
        };
        assert!(find_query_error("a(", re).is_some());
        assert!(find_query_error("a(", FindOptions::default()).is_none());
        assert!(find_query_error("a+b", re).is_none());
        assert!(find_query_error("", re).is_none());
    }

    #[test]
    fn find_result_label_formats_the_counter() {
        let l = |q: &str, r: Option<(Option<usize>, usize)>| find_result_label(q, r, 1000);
        assert_eq!(l("", Some((Some(0), 3))), "");
        assert_eq!(l("x", None), "");
        assert_eq!(l("x", Some((None, 0))), "No results");
        assert_eq!(l("x", Some((Some(2), 12))), "3 of 12");
        assert_eq!(l("x", Some((None, 1))), "1 match");
        assert_eq!(l("x", Some((None, 1000))), "1000+ matches");
        assert_eq!(l("x", Some((Some(4), 1000))), "5 of 1000+");
    }

    fn screen(text: &str, cols: u16, rows: u16) -> Screen {
        let mut s = Screen::new(TermSize::new(cols, rows));
        let mut h = RecordHeader::new(RecordKind::Screen);
        (h.cols, h.rows, h.state) = (cols, rows, 1);
        s.apply_message(&encode(&h, text.as_bytes())).unwrap();
        s
    }

    fn at(s: &Screen, row: u64, col: u16) -> Point {
        Point {
            line: s.first_line() + row,
            col,
        }
    }

    #[test]
    fn finds_with_case_word_and_regex_options() {
        let s = screen("Foo foo food\r\nbar_foo foo.x", 20, 4);
        let n = |q: &str, o: FindOptions| find_all(&s, q, o, 1000).unwrap().len();
        let d = FindOptions::default();
        assert_eq!(n("foo", d), 5);
        let case = FindOptions {
            case_sensitive: true,
            ..d
        };
        assert_eq!(n("Foo", case), 1);
        let word = FindOptions {
            whole_word: true,
            ..d
        };
        // "food" and "bar_foo" are not whole words ('_' is a word char).
        assert_eq!(n("foo", word), 3);
        let re = FindOptions { regex: true, ..d };
        assert_eq!(n("fo+d?", re), 5);
        assert_eq!(n("^bar", re), 1);
        assert!(find_all(&s, "a(", re, 1000).is_err());
        // Where: inclusive cells.
        let m = find_all(&s, "food", d, 1000).unwrap()[0];
        assert_eq!((m.start, m.end), (at(&s, 0, 8), at(&s, 0, 11)));
    }

    #[test]
    fn matches_span_wrapped_rows_and_wide_characters() {
        // A 10-column screen wraps "0123456789abc" after "9".
        let s = screen("0123456789abc\r\n界x", 10, 4);
        let m = find_all(&s, "89ab", FindOptions::default(), 1000).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].start, m[0].end), (at(&s, 0, 8), at(&s, 1, 1)));
        let w = find_all(&s, "界x", FindOptions::default(), 1000).unwrap();
        assert_eq!((w[0].start, w[0].end), (at(&s, 2, 0), at(&s, 2, 2)));
    }

    #[test]
    fn stepping_wraps_and_typing_keeps_the_current_match() {
        let s = screen("ab ab ab\r\nab", 20, 4);
        let mut f = Find::default();
        let d = FindOptions::default();
        let first = f.search(&s, "ab", d, FindAction::Next, true).unwrap();
        assert_eq!(first.start, at(&s, 0, 0));
        assert_eq!(f.results(), Some((Some(0), 4)));
        assert_eq!(f.label(), "1 of 4");
        f.search(&s, "ab", d, FindAction::Next, false);
        assert_eq!(f.results(), Some((Some(1), 4)));
        // Typing more of the query keeps the match it is on.
        f.search(&s, "ab ", d, FindAction::Next, true);
        assert_eq!(f.active.unwrap().start, at(&s, 0, 3));
        f.search(&s, "ab", d, FindAction::Next, true);
        assert_eq!(f.active.unwrap().start, at(&s, 0, 3));
        // Previous from the first wraps to the last.
        f.active = Some(f.matches[0]);
        f.search(&s, "ab", d, FindAction::Previous, false);
        assert_eq!(f.results(), Some((Some(3), 4)));
        // Next from the last wraps to the first.
        f.search(&s, "ab", d, FindAction::Next, false);
        assert_eq!(f.results(), Some((Some(0), 4)));
        // Nothing found.
        f.search(&s, "zz", d, FindAction::Next, true);
        assert_eq!(f.label(), "No results");
        f.clear();
        assert_eq!(f.label(), "");
    }

    #[test]
    fn highlights_stop_at_the_limit() {
        let text = "x ".repeat(40);
        let s = screen(&text, 20, 6);
        let all = find_all(&s, "x", FindOptions::default(), 1000).unwrap();
        assert_eq!(all.len(), 40);
        let capped = find_all(&s, "x", FindOptions::default(), 7).unwrap();
        assert_eq!(capped.len(), 7);
    }
}
