//! File paths and web URLs in a line of terminal output (lib/terminal-paths.ts):
//! what an agent prints when it names a file ("Saved the report to
//! /tmp/report.pdf", "src/app.ts:12"). Path matches are only candidates: the
//! terminal checks each one against the host before it becomes a link
//! (`terminal::links`), so prose that merely looks like a path ("and/or")
//! never does.
//!
//! Offsets are byte offsets into the line (the TS uses UTF-16 indices; the
//! terminal maps both to cells itself).

use std::sync::LazyLock;

use regex::Regex;

/// A possible file path in a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCandidate {
    /// Start in the line (byte offset) …
    pub start: usize,
    /// … and end (exclusive), `:line:col` suffix included.
    pub end: usize,
    /// The path as printed: absolute, `~/…` or relative.
    pub path: String,
    /// Line number from a `:12` / `:12:5` suffix.
    pub line: Option<u32>,
}

/// At most this many candidates per line (each costs a request to the host).
pub const MAX_CANDIDATES_PER_LINE: usize = 6;

// A run of characters a path is usually printed with (no spaces, quotes or
// brackets), then an optional `:line` / `:line:col`. Marks too: a decomposed
// "é" is a letter and a combining accent.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{L}\p{M}\p{N}_.~/+@%-]+(?::\d+(?::\d+)?)?").expect("token regex")
});
static SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":(\d+)(?::\d+)?$").expect("suffix regex"));
/// `name.ext`, the extension starting with a letter (not `0.6.1`).
static BARE_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^/]*[^/.]\.[A-Za-z][A-Za-z0-9]{0,9}$").expect("bare regex"));

fn looks_like_path(p: &str) -> bool {
    if p.starts_with("//") {
        return false;
    }
    // Something besides separators and dots: not "/", "..", "~/".
    if !p.chars().any(|c| !matches!(c, '/' | '.' | '~')) {
        return false;
    }
    if p.contains('/') {
        return true;
    }
    BARE_FILE.is_match(p)
}

/// The file path candidates in `text`, left to right.
pub fn find_path_candidates(text: &str) -> Vec<PathCandidate> {
    let mut out = Vec::new();
    for m in TOKEN.find_iter(text) {
        if out.len() >= MAX_CANDIDATES_PER_LINE {
            break;
        }
        let start = m.start();
        // The rest of a URL ("https" ":" "//host/a.html") or of an scp-style
        // remote ("host:/path").
        if text[..start].ends_with(':') {
            continue;
        }
        let mut token = m.as_str();
        let mut line = None;
        let mut end = m.end();
        if let Some(s) = SUFFIX.captures(token) {
            line = s[1].parse().ok();
            token = &token[..s.get(0).map_or(token.len(), |g| g.start())];
        } else {
            // The end of a sentence is not part of the name.
            let trimmed = token.trim_end_matches('.');
            end -= token.len() - trimmed.len();
            token = trimmed;
        }
        if !looks_like_path(token) {
            continue;
        }
        // An email address or user@host.
        if !token.contains('/') && token.contains('@') {
            continue;
        }
        out.push(PathCandidate {
            start,
            end,
            path: token.to_owned(),
            line,
        });
    }
    out
}

/// `path` relative to the directory `root`, or None when it is not inside.
pub fn relative_to<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    let base = if root.ends_with('/') {
        root.to_owned()
    } else {
        format!("{root}/")
    };
    (path.starts_with(&base) && path.len() > base.len()).then(|| &path[base.len()..])
}

/// "1.2 MB", "340 KB", "12 B".
pub fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut n = bytes as f64;
    let mut u = 0;
    while n >= 1000. && u < UNITS.len() - 1 {
        n /= 1000.;
        u += 1;
    }
    if u == 0 || n >= 100. {
        format!("{} {}", n.round(), UNITS[u])
    } else {
        format!("{n:.1} {}", UNITS[u])
    }
}

/// An `http(s)://` URL in a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlMatch {
    /// Start in the line (byte offset) …
    pub start: usize,
    /// … and end (exclusive).
    pub end: usize,
    pub url: String,
}

// Up to whitespace, quotes, angle brackets or a box-drawing border.
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s"'`<>\x{2500}-\x{257f}]+"#).expect("url regex"));
static URL_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^/?#]").expect("url host regex"));

/// The web URLs in `text`, without the punctuation of the sentence around
/// them.
pub fn find_urls(text: &str) -> Vec<UrlMatch> {
    let mut out = Vec::new();
    for m in URL.find_iter(text) {
        let mut url = m.as_str();
        while let Some(last) = url.chars().last() {
            let opener = match last {
                ')' => Some('('),
                ']' => Some('['),
                '}' => Some('{'),
                _ => None,
            };
            // "(see https://a.b/c)" ends before the bracket;
            // ".../Rust_(language)" keeps its own.
            let unbalanced =
                opener.is_some_and(|o| url.matches(o).count() < url.matches(last).count());
            if !unbalanced && !".,;:!?*".contains(last) {
                break;
            }
            url = &url[..url.len() - last.len_utf8()];
        }
        // Something after the scheme.
        if !URL_HOST.is_match(url) {
            continue;
        }
        out.push(UrlMatch {
            start: m.start(),
            end: m.start() + url.len(),
            url: url.to_owned(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(text: &str) -> Vec<String> {
        find_path_candidates(text)
            .into_iter()
            .map(|c| c.path)
            .collect()
    }

    #[test]
    fn finds_absolute_home_and_relative_paths() {
        assert_eq!(
            paths("Saved the screenshot to /tmp/shots/home.png"),
            ["/tmp/shots/home.png"]
        );
        assert_eq!(
            paths("see ~/notes/plan.md and ./out/report.pdf"),
            ["~/notes/plan.md", "./out/report.pdf"]
        );
        assert_eq!(
            paths("⏺ Update(src/components/App.tsx)"),
            ["src/components/App.tsx"]
        );
        assert_eq!(
            paths("wrote ../sibling/a_b-c.txt"),
            ["../sibling/a_b-c.txt"]
        );
        assert_eq!(
            paths("│ README.md │ package.json │"),
            ["README.md", "package.json"]
        );
        assert_eq!(
            paths("\"/var/log/app.log\", `dist/a.js`"),
            ["/var/log/app.log", "dist/a.js"]
        );
    }

    #[test]
    fn reports_where_the_candidate_is_with_its_line_suffix() {
        let text = "error at src/app.ts:12:5, then lib/x.rs:7.";
        let c = find_path_candidates(text);
        assert_eq!(
            c[0],
            PathCandidate {
                start: 9,
                end: 24,
                path: "src/app.ts".into(),
                line: Some(12)
            }
        );
        assert_eq!(&text[c[0].start..c[0].end], "src/app.ts:12:5");
        assert_eq!((c[1].path.as_str(), c[1].line), ("lib/x.rs", Some(7)));
        assert_eq!(&text[c[1].start..c[1].end], "lib/x.rs:7");
    }

    #[test]
    fn keeps_a_decomposed_accent_in_the_name() {
        let text = "saved /tmp/cafe\u{301}.png ok";
        let c = &find_path_candidates(text)[0];
        // Byte offsets: the combining accent is 2 bytes (1 UTF-16 unit in
        // the TS, whose end is 20).
        assert_eq!((c.start, c.end), (6, 21));
        assert_eq!(c.path, "/tmp/cafe\u{301}.png");
        assert_eq!(c.line, None);
    }

    #[test]
    fn drops_the_end_of_a_sentence() {
        let text = "It is in docs/guide.md.";
        let c = &find_path_candidates(text)[0];
        assert_eq!(&text[c.start..c.end], "docs/guide.md");
        assert_eq!(paths("See /tmp/out..."), ["/tmp/out"]);
    }

    #[test]
    fn leaves_out_what_is_not_a_file_path() {
        assert!(paths("visit https://example.com/docs/a.html now").is_empty());
        assert!(paths("scp host:/srv/a.txt .").is_empty());
        assert!(paths("civetd 0.6.1 and v1.2").is_empty());
        assert!(paths("mail me@example.com").is_empty());
        assert!(paths("cd / && cd .. && cd ~/ && ls ./").is_empty());
        assert!(paths("plain words, no paths here").is_empty());
        assert!(paths("git@github.com:owner/repo.git").is_empty());
    }

    #[test]
    fn keeps_prose_that_only_looks_like_a_path() {
        assert_eq!(paths("read and/or write"), ["and/or"]);
    }

    #[test]
    fn caps_the_candidates_of_one_line() {
        let text: Vec<String> = (0..20).map(|i| format!("d/f{i}.txt")).collect();
        assert_eq!(
            find_path_candidates(&text.join(" ")).len(),
            MAX_CANDIDATES_PER_LINE
        );
    }

    #[test]
    fn relative_to_is_the_path_inside_the_directory() {
        assert_eq!(relative_to("/w/repo", "/w/repo/src/a.ts"), Some("src/a.ts"));
        assert_eq!(relative_to("/w/repo/", "/w/repo/a"), Some("a"));
        assert_eq!(relative_to("/w/repo", "/w/repo-2/a"), None);
        assert_eq!(relative_to("/w/repo", "/w/repo"), None);
        assert_eq!(relative_to("/w/repo", "/tmp/a"), None);
    }

    #[test]
    fn format_file_size_uses_the_largest_unit_that_fits() {
        assert_eq!(format_file_size(0), "0 B");
        assert_eq!(format_file_size(999), "999 B");
        assert_eq!(format_file_size(1500), "1.5 KB");
        assert_eq!(format_file_size(340_000), "340 KB");
        assert_eq!(format_file_size(2_340_000), "2.3 MB");
    }

    fn urls(text: &str) -> Vec<String> {
        find_urls(text).into_iter().map(|u| u.url).collect()
    }

    #[test]
    fn finds_web_urls_and_where_they_are() {
        let text = "Local: http://localhost:5173/ and docs at https://example.com/a?b=1#c";
        let found = find_urls(text);
        assert_eq!(
            found.iter().map(|u| u.url.as_str()).collect::<Vec<_>>(),
            ["http://localhost:5173/", "https://example.com/a?b=1#c"]
        );
        assert_eq!(
            &text[found[1].start..found[1].end],
            "https://example.com/a?b=1#c"
        );
    }

    #[test]
    fn leaves_the_surrounding_punctuation_out() {
        assert_eq!(
            urls("See https://example.com/docs."),
            ["https://example.com/docs"]
        );
        assert_eq!(
            urls("(PR: https://github.com/o/r/pull/48), merged"),
            ["https://github.com/o/r/pull/48"]
        );
        assert_eq!(
            urls("https://en.wikipedia.org/wiki/Rust_(language)"),
            ["https://en.wikipedia.org/wiki/Rust_(language)"]
        );
        assert_eq!(
            urls("\"https://a.dev/x\" <https://b.dev/y> │https://c.dev/z│"),
            ["https://a.dev/x", "https://b.dev/y", "https://c.dev/z"]
        );
    }

    #[test]
    fn ignores_other_schemes_and_bare_schemes() {
        assert!(urls("file:///etc/passwd ftp://x.y/z ssh://h javascript:alert(1)").is_empty());
        assert!(urls("use https:// or http://.").is_empty());
    }
}
