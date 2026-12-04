//! Helpers for the Markdown preview of file tabs (lib/markdown.ts): which
//! files get one, where a link in them points, and heading anchors.

use std::collections::HashSet;

/// `.md`, `.markdown`, `.mdown`, `.mkd` (any case).
pub fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".md", ".markdown", ".mdown", ".mkd"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Where a link in a Markdown file points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownLink {
    /// `http(s)://`: opened in the browser.
    Web { url: String },
    /// Another file of the worktree (worktree-relative), maybe with a
    /// `#heading` (empty when none).
    File { path: String, hash: String },
    /// `#heading` in this file.
    Anchor { id: String },
}

/// `[a-z][a-z0-9+.-]*:` at the start (case-insensitive): a URL scheme.
fn has_scheme(h: &str) -> bool {
    let Some(colon) = h.find(':') else {
        return false;
    };
    let scheme = &h[..colon];
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// Where `href` in the Markdown file at `from` (worktree-relative) points;
/// None for links that go nowhere openable (other schemes, outside the
/// worktree).
pub fn resolve_link(from: &str, href: &str) -> Option<MarkdownLink> {
    let h = href.trim();
    if h.is_empty() {
        return None;
    }
    if h.starts_with("http://") || h.starts_with("https://") {
        return Some(MarkdownLink::Web { url: h.to_owned() });
    }
    if let Some(id) = h.strip_prefix('#') {
        return (!id.is_empty()).then(|| MarkdownLink::Anchor { id: decode(id) });
    }
    // Any other scheme (`file:`, `javascript:`, `vscode:` …) or
    // protocol-relative.
    if has_scheme(h) || h.starts_with("//") {
        return None;
    }
    let (target, hash) = match h.find('#') {
        Some(i) => (&h[..i], decode(&h[i + 1..])),
        None => (h, String::new()),
    };
    let target = target.split('?').next().unwrap_or("");
    // `/x` is relative to the worktree root (as on GitHub), anything else to
    // the file.
    let mut parts: Vec<String> = if target.starts_with('/') {
        Vec::new()
    } else {
        let mut base: Vec<String> = from.split('/').map(str::to_owned).collect();
        base.pop();
        base
    };
    for seg in decode(target).split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(seg.to_owned()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(MarkdownLink::File {
        path: parts.join("/"),
        hash,
    })
}

/// `decodeURIComponent`, or `s` unchanged when it isn't valid
/// percent-encoded UTF-8.
pub fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            let Some(b) = hex else {
                return s.to_owned();
            };
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// GitHub-style heading id: lowercase, punctuation dropped, whitespace to
/// `-`.
pub fn slugify(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter(|c| {
            c.is_alphabetic() || c.is_numeric() || c.is_whitespace() || matches!(c, '_' | '-')
        })
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect()
}

/// Ids for a document's headings in order, de-duplicated like GitHub (`x`,
/// `x-1`, …), skipping suffixes another heading already took (`A-1`, `A`,
/// `A` → `a-1`, `a`, `a-2`).
#[derive(Debug, Default, Clone)]
pub struct Slugger {
    used: HashSet<String>,
}

impl Slugger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn slug(&mut self, text: &str) -> String {
        let base = slugify(text);
        let mut id = base.clone();
        let mut n = 1;
        while self.used.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        self.used.insert(id.clone());
        id
    }
}

/// `data:` URLs of raster images, the only images the preview shows.
pub fn is_data_image(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("data:image/") else {
        return false;
    };
    ["png", "jpeg", "jpg", "gif", "webp", "avif"]
        .iter()
        .any(|t| {
            rest.strip_prefix(t)
                .is_some_and(|r| r.starts_with([';', ',']))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, hash: &str) -> Option<MarkdownLink> {
        Some(MarkdownLink::File {
            path: path.into(),
            hash: hash.into(),
        })
    }

    #[test]
    fn matches_markdown_extensions_only() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/a.MARKDOWN"));
        assert!(is_markdown_path("x.mdown"));
        assert!(is_markdown_path("x.mkd"));
        assert!(!is_markdown_path("src/md.ts"));
        assert!(!is_markdown_path("md"));
    }

    #[test]
    fn opens_web_links_in_the_browser() {
        assert_eq!(
            resolve_link("a.md", "https://x.dev/a"),
            Some(MarkdownLink::Web {
                url: "https://x.dev/a".into()
            })
        );
    }

    #[test]
    fn refuses_other_schemes() {
        assert_eq!(resolve_link("a.md", "javascript:alert(1)"), None);
        assert_eq!(resolve_link("a.md", "file:///etc/passwd"), None);
        assert_eq!(resolve_link("a.md", "//evil.com/x"), None);
        assert_eq!(resolve_link("a.md", "mailto:a@b.c"), None);
        // The desktop's open_web_url only takes lowercase schemes.
        assert_eq!(resolve_link("a.md", "HTTP://x.dev"), None);
        assert_eq!(resolve_link("a.md", ""), None);
    }

    #[test]
    fn resolves_anchors_in_the_same_file() {
        assert_eq!(
            resolve_link("a.md", "#getting-started"),
            Some(MarkdownLink::Anchor {
                id: "getting-started".into()
            })
        );
        assert_eq!(resolve_link("a.md", "#"), None);
    }

    #[test]
    fn resolves_worktree_files_relative_to_the_file() {
        assert_eq!(
            resolve_link("docs/guide/a.md", "b.md"),
            file("docs/guide/b.md", "")
        );
        assert_eq!(
            resolve_link("docs/guide/a.md", "./../INTERFACES.md#types"),
            file("docs/INTERFACES.md", "types")
        );
        assert_eq!(
            resolve_link("docs/a.md", "/crates/x/README.md?plain=1"),
            file("crates/x/README.md", "")
        );
        assert_eq!(
            resolve_link("a.md", "my%20notes.md"),
            file("my notes.md", "")
        );
    }

    #[test]
    fn refuses_paths_outside_the_worktree() {
        assert_eq!(resolve_link("docs/a.md", "../../x.md"), None);
        assert_eq!(resolve_link("a.md", "."), None);
    }

    #[test]
    fn bad_escapes_stay_as_written() {
        assert_eq!(resolve_link("a.md", "100%.md"), file("100%.md", ""));
        assert_eq!(decode("%E2%86%92"), "→");
        assert_eq!(decode("%FF"), "%FF");
    }

    #[test]
    fn slugs_follow_github() {
        assert_eq!(slugify("Getting Started!"), "getting-started");
        assert_eq!(slugify("`civet handoff` & co."), "civet-handoff--co");
        assert_eq!(slugify("Über Café 2"), "über-café-2");
        let mut s = Slugger::new();
        assert_eq!(
            [s.slug("Usage"), s.slug("Usage"), s.slug("Usage")],
            ["usage", "usage-1", "usage-2"]
        );
        let mut t = Slugger::new();
        assert_eq!(
            [t.slug("A-1"), t.slug("A"), t.slug("A")],
            ["a-1", "a", "a-2"]
        );
    }

    #[test]
    fn takes_raster_data_urls_only() {
        assert!(is_data_image("data:image/png;base64,iVBOR"));
        assert!(is_data_image("data:image/jpeg,xyz"));
        assert!(!is_data_image("data:image/svg+xml,<svg/>"));
        assert!(!is_data_image("data:text/html,<b>"));
        assert!(!is_data_image("https://x.dev/a.png"));
    }
}
