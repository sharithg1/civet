//! Unified diff text (`git diff` output for one file) → hunks of numbered
//! lines for the Changes tab (lib/diff.ts). Combined diffs of a conflicted
//! file (`diff --cc`, `@@@ … @@@`, one prefix column per parent) keep only
//! new-side line numbers.

/// What a diff line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
    /// `\ No newline at end of file`.
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    /// Text without the prefix column(s).
    pub text: String,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    /// The `@@ … @@` line.
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDiff {
    /// `diff --git`, `index`, `rename from`, `---`/`+++`, … lines before
    /// the first hunk.
    pub headers: Vec<String>,
    pub hunks: Vec<DiffHunk>,
    /// A combined diff (`diff --cc`) of an unmerged file.
    pub combined: bool,
    /// Lines over all hunks.
    pub line_count: usize,
}

/// `@@ -1,2 +3 @@ rest` (two or more `@`, the same run closing it): the
/// number of `@`, the ranges, and what follows.
fn hunk_header(line: &str) -> Option<(usize, &str)> {
    let ats = line.bytes().take_while(|&b| b == b'@').count();
    if ats < 2 {
        return None;
    }
    let fence = &line[..ats];
    let rest = line[ats..].strip_prefix(' ')?;
    // Lazy: the first ` @@…` closes it (`(.*?) \1`).
    let close = format!(" {fence}");
    let end = rest.find(&close)?;
    Some((ats, &rest[..end]))
}

pub fn parse_unified_diff(text: &str) -> ParsedDiff {
    let mut out = ParsedDiff::default();
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut parents = 1usize;
    let mut old_no = 0u32;
    let mut new_no = 0u32;
    for line in lines {
        if let Some((ats, ranges)) = hunk_header(line) {
            parents = ats - 1;
            out.combined |= parents > 1;
            let ranges: Vec<&str> = ranges.split(' ').collect();
            old_no = if parents == 1 {
                range_start(ranges.first().copied())
            } else {
                0
            };
            new_no = range_start(ranges.last().copied());
            out.hunks.push(DiffHunk {
                header: line.to_owned(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = out.hunks.last_mut() else {
            out.headers.push(line.to_owned());
            continue;
        };
        if line.starts_with('\\') {
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Note,
                text: line.get(2..).unwrap_or("").to_owned(),
                old_no: None,
                new_no: None,
            });
            out.line_count += 1;
            continue;
        }
        let split = line
            .char_indices()
            .nth(parents)
            .map_or(line.len(), |(i, _)| i);
        let (prefix, rest) = line.split_at(split);
        let kind = if prefix.contains('-') {
            DiffLineKind::Del
        } else if prefix.contains('+') {
            DiffLineKind::Add
        } else {
            DiffLineKind::Context
        };
        let single = parents == 1;
        hunk.lines.push(DiffLine {
            kind,
            text: rest.to_owned(),
            old_no: (single && kind != DiffLineKind::Add).then_some(old_no),
            new_no: (kind != DiffLineKind::Del).then_some(new_no),
        });
        if single && kind != DiffLineKind::Add {
            old_no += 1;
        }
        if kind != DiffLineKind::Del {
            new_no += 1;
        }
        out.line_count += 1;
    }
    out
}

/// `-12,5` / `+3` / `-0,0` → 12 / 3 / 0.
fn range_start(range: Option<&str>) -> u32 {
    let r = range.unwrap_or("");
    let digits = r.get(1..).unwrap_or("").split(',').next().unwrap_or("");
    // parseInt: leading digits.
    let n: String = digits.chars().take_while(char::is_ascii_digit).collect();
    n.parse().unwrap_or(0)
}

/// `src/a/b.rs` → (`b.rs`, `src/a`).
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[i + 1..], &path[..i]),
        None => (path, ""),
    }
}

/// Which side of a diff a line's code is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Old,
    New,
}

/// Where a hunk line landed in [`DiffSides`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SideRow {
    pub side: Side,
    pub row: usize,
}

/// A diff's two sides as code, for syntax highlighting: the old side
/// (context and deleted lines) and the new side (context and added lines),
/// each one line per row in hunk order, so a grammar sees continuous code
/// rather than single lines. `rows[h][i]` is where hunk h's line i landed:
/// the row of its side (context lines use the new side), or None for notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSides {
    pub old: String,
    pub new: String,
    pub rows: Vec<Vec<Option<SideRow>>>,
}

pub fn diff_sides(parsed: &ParsedDiff) -> DiffSides {
    let mut old: Vec<&str> = Vec::new();
    let mut new: Vec<&str> = Vec::new();
    let rows = parsed
        .hunks
        .iter()
        .map(|h| {
            h.lines
                .iter()
                .map(|l| match l.kind {
                    DiffLineKind::Note => None,
                    DiffLineKind::Del => {
                        old.push(&l.text);
                        Some(SideRow {
                            side: Side::Old,
                            row: old.len() - 1,
                        })
                    }
                    DiffLineKind::Context | DiffLineKind::Add => {
                        if l.kind == DiffLineKind::Context {
                            old.push(&l.text);
                        }
                        new.push(&l.text);
                        Some(SideRow {
                            side: Side::New,
                            row: new.len() - 1,
                        })
                    }
                })
                .collect()
        })
        .collect();
    DiffSides {
        old: old.join("\n"),
        new: new.join("\n"),
        rows,
    }
}

/// Header lines worth showing when a diff has no hunks (mode change, pure
/// rename), DiffView.tsx `metaLines`.
pub fn meta_lines(headers: &[String]) -> Vec<&str> {
    const META: [&str; 7] = [
        "old mode",
        "new mode",
        "similarity",
        "rename",
        "copy",
        "deleted file",
        "new file",
    ];
    headers
        .iter()
        .map(String::as_str)
        .filter(|l| META.iter().any(|m| l.starts_with(m)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiffLineKind::*;

    type Row = (DiffLineKind, Option<u32>, Option<u32>, &'static str);

    fn num(d: &ParsedDiff, h: usize) -> Vec<(DiffLineKind, Option<u32>, Option<u32>, String)> {
        d.hunks[h]
            .lines
            .iter()
            .map(|l| (l.kind, l.old_no, l.new_no, l.text.clone()))
            .collect()
    }

    fn rows(r: &[Row]) -> Vec<(DiffLineKind, Option<u32>, Option<u32>, String)> {
        r.iter()
            .map(|(k, o, n, t)| (*k, *o, *n, (*t).to_owned()))
            .collect()
    }

    #[test]
    fn numbers_context_added_and_deleted_lines() {
        let d = parse_unified_diff(
            &[
                "diff --git a/x.rs b/x.rs",
                "index 1..2 100644",
                "--- a/x.rs",
                "+++ b/x.rs",
                "@@ -10,4 +10,4 @@ fn main() {",
                " a",
                "-b",
                "+B",
                "+C",
                " c",
                "@@ -40 +40,0 @@",
                "-gone",
                "\\ No newline at end of file",
                "",
            ]
            .join("\n"),
        );
        assert!(!d.combined);
        assert_eq!(d.headers.len(), 4);
        assert_eq!(
            d.hunks
                .iter()
                .map(|h| h.header.as_str())
                .collect::<Vec<_>>(),
            ["@@ -10,4 +10,4 @@ fn main() {", "@@ -40 +40,0 @@"]
        );
        assert_eq!(
            num(&d, 0),
            rows(&[
                (Context, Some(10), Some(10), "a"),
                (Del, Some(11), None, "b"),
                (Add, None, Some(11), "B"),
                (Add, None, Some(12), "C"),
                (Context, Some(12), Some(13), "c"),
            ])
        );
        assert_eq!(
            num(&d, 1),
            rows(&[
                (Del, Some(40), None, "gone"),
                (Note, None, None, "No newline at end of file"),
            ])
        );
        assert_eq!(d.line_count, 7);
    }

    #[test]
    fn handles_a_new_file_and_an_empty_diff() {
        let d = parse_unified_diff("--- /dev/null\n+++ b/n\n@@ -0,0 +1,2 @@\n+x\n+\n");
        assert_eq!(
            num(&d, 0),
            rows(&[(Add, None, Some(1), "x"), (Add, None, Some(2), "")])
        );
        assert_eq!(parse_unified_diff(""), ParsedDiff::default());
    }

    #[test]
    fn reads_a_combined_diff_of_a_conflict() {
        let d = parse_unified_diff(
            &[
                "diff --cc a.txt",
                "@@@ -1,1 -1,1 +1,5 @@@",
                "++<<<<<<< HEAD",
                " +main",
                "++=======",
                "+ other",
                "++>>>>>>> other",
                "  same",
                "",
            ]
            .join("\n"),
        );
        assert!(d.combined);
        assert_eq!(
            num(&d, 0),
            rows(&[
                (Add, None, Some(1), "<<<<<<< HEAD"),
                (Add, None, Some(2), "main"),
                (Add, None, Some(3), "======="),
                (Add, None, Some(4), "other"),
                (Add, None, Some(5), ">>>>>>> other"),
                (Context, None, Some(6), "same"),
            ])
        );
    }

    #[test]
    fn keeps_non_ascii_text_and_short_lines() {
        let d = parse_unified_diff("@@ -1 +1 @@\n-é\n+ü\n");
        assert_eq!(
            num(&d, 0),
            rows(&[(Del, Some(1), None, "é"), (Add, None, Some(1), "ü")])
        );
        // An empty line inside a hunk (a context line whose space was eaten).
        let d = parse_unified_diff("@@ -1,2 +1,2 @@\n a\n\n b\n");
        assert_eq!(d.hunks[0].lines[1].kind, Context);
        assert_eq!(d.hunks[0].lines[1].text, "");
    }

    #[test]
    fn splits_name_and_directory() {
        assert_eq!(split_path("src/a/b.rs"), ("b.rs", "src/a"));
        assert_eq!(split_path("README"), ("README", ""));
    }

    #[test]
    fn splits_a_diff_into_old_and_new_code_mapping_each_line_to_its_row() {
        let d = parse_unified_diff(
            &[
                "@@ -1,3 +1,3 @@",
                " a",
                "-b",
                "+B",
                " c",
                "@@ -9 +9,0 @@",
                "-z",
                "\\ No newline at end of file",
            ]
            .join("\n"),
        );
        let s = diff_sides(&d);
        assert_eq!(s.old, "a\nb\nc\nz");
        assert_eq!(s.new, "a\nB\nc");
        let at = |side, row| Some(SideRow { side, row });
        assert_eq!(
            s.rows,
            vec![
                vec![
                    at(Side::New, 0),
                    at(Side::Old, 1),
                    at(Side::New, 1),
                    at(Side::New, 2)
                ],
                vec![at(Side::Old, 3), None],
            ]
        );
    }

    #[test]
    fn meta_lines_of_a_diff_without_hunks() {
        let d = parse_unified_diff(
            "diff --git a/a b/b\nsimilarity index 100%\nrename from a\nrename to b\n",
        );
        assert!(d.hunks.is_empty());
        assert_eq!(
            meta_lines(&d.headers),
            ["similarity index 100%", "rename from a", "rename to b"]
        );
    }
}
