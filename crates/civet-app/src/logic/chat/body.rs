//! What is under a tool call as lines of code: a command's output, a diff,
//! a written file, a tool's input. Long ones are drawn in segments, each a
//! row of the transcript's list, so only what is on screen is laid out.

use civet_proto::{ChatEdit, ChatText, ChatTool, ChatToolDetail};

use crate::logic::highlight::language_for_path;
use crate::logic::terminal_paths::format_file_size;

/// Lines per segment.
pub const SEGMENT: usize = 40;
/// Lines of output a closed command shows (its last ones).
const OUTPUT_PREVIEW: usize = 6;
/// Lines of a diff or a written file shown closed (the first ones).
const CODE_PREVIEW: usize = 14;
/// Unchanged lines kept around a change.
const CONTEXT: usize = 3;
/// Most line pairs compared for a diff; past it a replacement is all of the
/// old lines, then all of the new ones.
const MAX_COMPARED: usize = 1_000_000;

/// What a line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// Output, or a diff's unchanged line.
    Plain,
    /// A command line.
    Command,
    Add,
    Del,
    /// Left out here; the text says what.
    Gap,
}

/// One line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    pub text: String,
    /// Its number in the file (a deleted line's in the old one).
    pub no: Option<u64>,
    /// Its row in [`Body::old`] (deleted lines) or [`Body::new`].
    pub row: usize,
}

impl Line {
    fn new(kind: LineKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            no: None,
            row: 0,
        }
    }
}

/// The lines under a tool call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Body {
    pub lines: Vec<Line>,
    /// The language to highlight in, and both sides' text in it.
    pub lang: Option<&'static str>,
    pub old: String,
    pub new: String,
    /// A diff or a file: how many lines it adds and takes away.
    pub counts: Option<(usize, usize)>,
    /// The closed preview is the end of it, not the start.
    tail: bool,
}

impl Body {
    /// What is under `tool`: always for commands and changed files, only
    /// when `open` for the rest. None when there is nothing.
    pub fn of(tool: &ChatTool, open: bool) -> Option<Self> {
        let body = match &tool.detail {
            ChatToolDetail::Command {
                command,
                description,
                ..
            } => {
                let mut b = Self {
                    tail: true,
                    ..Self::default()
                };
                if open && command_apart(command, description.as_deref()) {
                    b.lang = Some("bash");
                    b.new = command.clone();
                    b.lines = numbered_rows(LineKind::Command, command);
                }
                b.output(tool.output.as_ref());
                b
            }
            ChatToolDetail::Edit { path, edits } => Self::edits(path, edits),
            ChatToolDetail::Write { path, content } => {
                let mut b = Self {
                    lang: language_for_path(path),
                    new: content.text.clone(),
                    lines: numbered_rows(LineKind::Plain, &content.text),
                    ..Self::default()
                };
                for (i, l) in b.lines.iter_mut().enumerate() {
                    l.no = Some(i as u64 + 1);
                }
                b.counts = Some((b.lines.len(), 0));
                b.clipped(content.clipped);
                b
            }
            ChatToolDetail::Other { input, .. } if open => {
                let mut b = Self {
                    lang: Some("json"),
                    new: input.text.clone(),
                    lines: numbered_rows(LineKind::Plain, &input.text),
                    ..Self::default()
                };
                b.clipped(input.clipped);
                if tool.output.as_ref().is_some_and(|o| !o.text.is_empty()) {
                    b.lines.push(Line::new(LineKind::Gap, "Result"));
                }
                b.output(tool.output.as_ref());
                b
            }
            ChatToolDetail::Read { .. }
            | ChatToolDetail::Search { .. }
            | ChatToolDetail::Web { .. }
                if open =>
            {
                let mut b = Self::default();
                b.output(tool.output.as_ref());
                b
            }
            _ => return None,
        };
        (!body.lines.is_empty()).then_some(body)
    }

    /// Whether anything is under `tool` while it is closed, without making
    /// it.
    pub fn has_preview(tool: &ChatTool) -> bool {
        match &tool.detail {
            ChatToolDetail::Command { .. } => {
                // Short ones may be nothing but escapes; a long one isn't.
                let some = |t: &str| t.len() > 256 || !strip_ansi(t).trim().is_empty();
                tool.output.as_ref().is_some_and(|o| some(&o.text))
            }
            ChatToolDetail::Edit { edits, .. } => edits
                .iter()
                .any(|e| !e.old.text.is_empty() || !e.new.text.is_empty()),
            ChatToolDetail::Write { content, .. } => !content.text.is_empty(),
            _ => false,
        }
    }

    /// What a call would do, all of it, for the user to judge.
    pub fn proposed(detail: &ChatToolDetail) -> Option<Self> {
        let body = match detail {
            ChatToolDetail::Command { command, .. } => Self {
                lang: Some("bash"),
                new: command.clone(),
                lines: numbered_rows(LineKind::Command, command),
                ..Self::default()
            },
            _ => Self::of(
                &ChatTool {
                    call: String::new(),
                    name: String::new(),
                    detail: detail.clone(),
                    state: civet_proto::ChatToolState::Asking,
                    output: None,
                    duration_ms: None,
                },
                true,
            )?,
        };
        (!body.lines.is_empty()).then_some(body)
    }

    /// `edits` as one diff, a gap between them.
    pub fn edits(path: &str, edits: &[ChatEdit]) -> Self {
        let mut b = Self {
            lang: language_for_path(path),
            ..Self::default()
        };
        let mut counts = (0, 0);
        for (i, e) in edits.iter().enumerate() {
            if i > 0 {
                b.lines.push(Line::new(LineKind::Gap, ""));
            }
            if e.all {
                b.lines.push(Line::new(LineKind::Gap, "Every occurrence"));
            }
            let (old_base, new_base) = (rows_of(&b.old), rows_of(&b.new));
            let lines = diff_lines(&e.old.text, &e.new.text, e.line);
            for mut l in lines {
                match l.kind {
                    LineKind::Add => counts.0 += 1,
                    LineKind::Del => counts.1 += 1,
                    _ => {}
                }
                l.row += if l.kind == LineKind::Del {
                    old_base
                } else {
                    new_base
                };
                b.lines.push(l);
            }
            for (side, text) in [(&mut b.old, &e.old.text), (&mut b.new, &e.new.text)] {
                side.push_str(text);
                if !text.is_empty() && !text.ends_with('\n') {
                    side.push('\n');
                }
            }
            b.clipped(e.old.clipped + e.new.clipped);
        }
        b.counts = Some(counts);
        b
    }

    fn output(&mut self, output: Option<&ChatText>) {
        let Some(o) = output else { return };
        let text = strip_ansi(&o.text);
        let text = text.trim_end();
        if text.is_empty() {
            return;
        }
        // Past the end of `new`: it isn't highlighted.
        self.lines.extend(text.lines().map(|l| Line {
            row: usize::MAX,
            ..Line::new(LineKind::Plain, l)
        }));
        self.clipped(o.clipped);
    }

    fn clipped(&mut self, bytes: u64) {
        if bytes > 0 {
            let text = format!("{} not shown", format_file_size(bytes));
            self.lines.push(Line::new(LineKind::Gap, text));
        }
    }

    /// The lines a closed one shows.
    pub fn preview(&self) -> std::ops::Range<usize> {
        let n = self.lines.len();
        if self.tail {
            // One more line isn't worth a button.
            let keep = OUTPUT_PREVIEW + 1;
            return if n <= keep {
                0..n
            } else {
                n - OUTPUT_PREVIEW..n
            };
        }
        if n <= CODE_PREVIEW + 1 {
            0..n
        } else {
            0..CODE_PREVIEW
        }
    }

    /// How many segments it is drawn in when open.
    pub fn segments(&self) -> usize {
        self.lines.len().div_ceil(SEGMENT).max(1)
    }

    /// Segment `i`'s lines.
    pub fn segment(&self, i: usize) -> std::ops::Range<usize> {
        let n = self.lines.len();
        (i * SEGMENT).min(n)..((i + 1) * SEGMENT).min(n)
    }

    /// The lines as text, as they are copied (a diff's with its signs).
    pub fn text(&self) -> String {
        let diff = self
            .lines
            .iter()
            .any(|l| matches!(l.kind, LineKind::Add | LineKind::Del));
        let mut out = String::new();
        for l in &self.lines {
            if diff {
                out.push(match l.kind {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    _ => ' ',
                });
            }
            out.push_str(&l.text);
            out.push('\n');
        }
        out
    }
}

/// Whether an open command has the command itself under its line: the line
/// has it already when it is short and nothing else describes it.
pub fn command_apart(command: &str, description: Option<&str>) -> bool {
    description.is_some_and(|d| !d.is_empty())
        || command.contains('\n')
        || command.chars().count() > 80
}

/// The lines of `text` as `kind`, each at its own row.
fn numbered_rows(kind: LineKind, text: &str) -> Vec<Line> {
    text.lines()
        .enumerate()
        .map(|(row, l)| Line {
            row,
            ..Line::new(kind, l)
        })
        .collect()
}

fn rows_of(text: &str) -> usize {
    text.lines().count()
}

/// The lines that turn `old` into `new` with a few around them, numbered
/// from `line`.
fn diff_lines(old: &str, new: &str, line: Option<u64>) -> Vec<Line> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_a, mid_b) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let mut ops: Vec<LineKind> = vec![LineKind::Plain; start];
    ops.extend(changes(mid_a, mid_b));
    ops.extend(vec![LineKind::Plain; end]);

    let near = |i: usize| {
        let from = i.saturating_sub(CONTEXT);
        ops[from..(i + CONTEXT + 1).min(ops.len())]
            .iter()
            .any(|k| *k != LineKind::Plain)
    };
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    let mut skipped = false;
    for (n, kind) in ops.iter().enumerate() {
        let (text, row) = match kind {
            LineKind::Del => (a[i], i),
            _ => (b[j], j),
        };
        if *kind == LineKind::Plain && !near(n) {
            skipped = true;
        } else {
            if skipped && !out.is_empty() {
                out.push(Line::new(LineKind::Gap, ""));
            }
            skipped = false;
            out.push(Line {
                kind: *kind,
                text: text.to_owned(),
                no: line.map(|l| l + row as u64),
                row,
            });
        }
        i += usize::from(*kind != LineKind::Add);
        j += usize::from(*kind != LineKind::Del);
    }
    out
}

/// `a` to `b` by their longest common subsequence, deletions first.
fn changes(a: &[&str], b: &[&str]) -> Vec<LineKind> {
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 || n * m > MAX_COMPARED {
        let mut out = vec![LineKind::Del; n];
        out.extend(vec![LineKind::Add; m]);
        return out;
    }
    let w = m + 1;
    let mut len = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i * w + j] = if a[i] == b[j] {
                len[(i + 1) * w + j + 1] + 1
            } else {
                len[(i + 1) * w + j].max(len[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(n + m);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            out.push(LineKind::Plain);
            i += 1;
            j += 1;
        } else if i < n && (j == m || len[(i + 1) * w + j] >= len[i * w + j + 1]) {
            out.push(LineKind::Del);
            i += 1;
        } else {
            out.push(LineKind::Add);
            j += 1;
        }
    }
    out
}

/// `text` without terminal escapes, and a line redrawn with `\r` as it was
/// last.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut line = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: up to its final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') || chars.peek().is_none() => {}
            '\r' => out.truncate(line),
            '\n' => {
                out.push('\n');
                line = out.len();
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use civet_proto::ChatToolState;

    use super::*;

    fn text(s: &str) -> ChatText {
        ChatText {
            text: s.into(),
            clipped: 0,
        }
    }

    fn edit(old: &str, new: &str, line: Option<u64>) -> ChatEdit {
        ChatEdit {
            old: text(old),
            new: text(new),
            all: false,
            line,
        }
    }

    fn tool(detail: ChatToolDetail, output: Option<&str>) -> ChatTool {
        ChatTool {
            call: "c".into(),
            name: "T".into(),
            detail,
            state: ChatToolState::Done,
            output: output.map(text),
            duration_ms: None,
        }
    }

    fn drawn(b: &Body) -> Vec<String> {
        b.lines
            .iter()
            .map(|l| {
                let sign = match l.kind {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    LineKind::Gap => '~',
                    LineKind::Plain => ' ',
                    LineKind::Command => '$',
                };
                format!(
                    "{}{sign}{}",
                    l.no.map_or(String::new(), |n| n.to_string()),
                    l.text
                )
            })
            .collect()
    }

    #[test]
    fn an_edit_is_a_diff_of_its_lines() {
        let b = Body::edits(
            "a.rs",
            &[edit(
                "fn a() {\n    1\n}",
                "fn a() {\n    2\n    3\n}",
                Some(10),
            )],
        );
        assert_eq!(
            drawn(&b),
            ["10 fn a() {", "11-    1", "11+    2", "12+    3", "13 }"]
        );
        assert_eq!((b.counts, b.lang), (Some((2, 1)), Some("rust")));
        // The rows point into the sides that are highlighted.
        for l in &b.lines {
            let side = if l.kind == LineKind::Del {
                &b.old
            } else {
                &b.new
            };
            assert_eq!(side.lines().nth(l.row), Some(l.text.as_str()));
        }
    }

    #[test]
    fn far_unchanged_lines_and_edits_apart_are_gaps() {
        let old: Vec<String> = (0..20).map(|i| format!("l{i}")).collect();
        let mut new = old.clone();
        new[0] = "first".into();
        new[19] = "last".into();
        let b = Body::edits(
            "x",
            &[
                edit(&old.join("\n"), &new.join("\n"), None),
                edit("a", "b", None),
            ],
        );
        assert_eq!(
            drawn(&b),
            [
                "-l0", "+first", " l1", " l2", " l3", "~", " l16", " l17", " l18", "-l19", "+last",
                "~", "-a", "+b"
            ]
        );
        let last = b.lines.last().unwrap();
        assert_eq!(b.new.lines().nth(last.row), Some("b"));
    }

    #[test]
    fn a_huge_replacement_is_not_compared() {
        let old = "x\n".repeat(3000);
        let new = "y\n".repeat(3000);
        assert_eq!(
            Body::edits("x", &[edit(&old, &new, None)]).counts,
            Some((3000, 3000))
        );
    }

    #[test]
    fn a_command_shows_the_end_of_its_output_until_opened() {
        let cmd = |command: &str| ChatToolDetail::Command {
            command: command.into(),
            description: None,
            background: false,
        };
        let out: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let b = Body::of(&tool(cmd("ls"), Some(&out)), false).unwrap();
        assert_eq!((b.lines.len(), b.preview()), (30, 24..30));
        let short = Body::of(&tool(cmd("ls"), Some("a\nb\n\n")), false).unwrap();
        assert_eq!(short.preview(), 0..2);
        assert_eq!(Body::of(&tool(cmd("ls"), Some("\n")), true), None);
        // Opened, one that didn't fit the header is there in full.
        let b = Body::of(&tool(cmd("a\nb"), Some("out")), true).unwrap();
        assert_eq!(drawn(&b), ["$a", "$b", " out"]);
        assert_eq!(b.lines[2].row, usize::MAX, "output isn't highlighted");
        let described = ChatToolDetail::Command {
            command: "ls".into(),
            description: Some("List".into()),
            background: false,
        };
        let b = Body::of(&tool(described, Some("out")), true).unwrap();
        assert_eq!(drawn(&b), ["$ls", " out"], "its line has the words only");
        let b = Body::proposed(&cmd("ls")).unwrap();
        assert_eq!(drawn(&b), ["$ls"], "asked about, it is there however short");
        assert!(!Body::has_preview(&tool(cmd("ls"), Some("\u{1b}[0m\n"))));
    }

    #[test]
    fn long_bodies_are_cut_into_segments() {
        let b = Body::of(
            &tool(
                ChatToolDetail::Write {
                    path: "a.txt".into(),
                    content: ChatText {
                        text: "x\n".repeat(90),
                        clipped: 2048,
                    },
                },
                None,
            ),
            true,
        )
        .unwrap();
        assert_eq!(b.lines.last().unwrap().text, "2.0 KB not shown");
        assert_eq!((b.counts, b.segments()), (Some((90, 0)), 3));
        assert_eq!((b.segment(0), b.segment(2)), (0..40, 80..91));
        assert_eq!(b.preview(), 0..CODE_PREVIEW);
    }

    #[test]
    fn quiet_tools_have_a_body_only_when_open() {
        let read = tool(
            ChatToolDetail::Read {
                path: "a".into(),
                offset: None,
                limit: None,
            },
            Some("1 a"),
        );
        assert_eq!(Body::of(&read, false), None);
        assert_eq!(drawn(&Body::of(&read, true).unwrap()), [" 1 a"]);
        let other = tool(
            ChatToolDetail::Other {
                server: None,
                label: "x".into(),
                input: text("{\n}"),
            },
            Some("ok"),
        );
        assert_eq!(
            drawn(&Body::of(&other, true).unwrap()),
            [" {", " }", "~Result", " ok"]
        );
    }

    #[test]
    fn escapes_and_redrawn_lines_are_cleaned() {
        assert_eq!(strip_ansi("\u{1b}[1;32mok\u{1b}[0m\r\n"), "ok\n");
        assert_eq!(strip_ansi("a\n10%\r50%\r100%\nb"), "a\n100%\nb");
        assert_eq!(
            strip_ansi("\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\!"),
            "link!"
        );
        assert_eq!(strip_ansi("a\tb\u{8}"), "a    b");
    }
}
