//! Syntax highlighting for file tabs, diffs and Markdown code fences
//! (lib/highlight.ts). The Tauri app used Shiki's TextMate grammars with
//! GitHub's `github-dark-default` theme; here the grammars are tree-sitter's
//! (gpui-component's `highlighter`, features in Cargo.toml) and
//! [`SyntaxStyles`] maps their capture names onto the current colour
//! theme's [`Syntax`] the way that theme maps TextMate scopes (on the
//! default theme, the same `github-dark-default` colours). Callers pass the
//! theme's syntax colours in and highlight again when the theme changes.
//!
//! The file editor highlights as it is typed in through [`EditorHighlighter`]
//! (gpui-component's editor asks it for styled runs; it reparses
//! incrementally on every edit), with the same grammars and colours.
//!
//! Language ids stay Shiki's (`typescript`, `shellscript`…): the file and
//! fence names map to them exactly as in the TS, then [`grammar_for`] picks
//! the tree-sitter grammar. Shiki languages without a tree-sitter grammar
//! here are listed in [`NO_GRAMMAR`] (shown plain); a few borrow a close
//! grammar ([`grammar_for`]).

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    Context, FontStyle, FontWeight, HighlightStyle, Hsla, SharedString, StrikethroughStyle,
    UnderlineStyle, Window, px,
};
use gpui_component::highlighter::{LanguageRegistry, SyntaxHighlighter};
use gpui_component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope, RopeExt as _,
};
use kit::theme::Syntax;

/// Text longer than this (characters) stays plain: tokenizing is slow and
/// the result is a run per token.
pub const MAX_HIGHLIGHT_CHARS: usize = 100 * 1024;

/// The languages the Tauri app highlights, by Shiki id.
pub const LANGUAGES: [&str; 47] = [
    "c",
    "cpp",
    "csharp",
    "css",
    "dart",
    "diff",
    "docker",
    "elixir",
    "fish",
    "go",
    "graphql",
    "haskell",
    "hcl",
    "html",
    "ini",
    "java",
    "javascript",
    "json",
    "json5",
    "jsonc",
    "jsx",
    "kotlin",
    "less",
    "lua",
    "make",
    "markdown",
    "nix",
    "php",
    "powershell",
    "proto",
    "python",
    "ruby",
    "rust",
    "scala",
    "scss",
    "shellscript",
    "sql",
    "svelte",
    "swift",
    "terraform",
    "toml",
    "tsx",
    "typescript",
    "vue",
    "xml",
    "yaml",
    "zig",
];

/// Shiki languages with no tree-sitter grammar in this build: recognised
/// (so [`language_for_path`] matches the TS) but shown plain.
pub const NO_GRAMMAR: [&str; 7] = [
    "dart",
    "docker",
    "haskell",
    "hcl",
    "nix",
    "powershell",
    "terraform",
];

/// File extensions and fence names that aren't a Shiki id.
const ALIASES: [(&str, &str); 35] = [
    ("bash", "shellscript"),
    ("cc", "cpp"),
    ("cjs", "javascript"),
    ("cs", "csharp"),
    ("cts", "typescript"),
    ("cxx", "cpp"),
    ("dockerfile", "docker"),
    ("ex", "elixir"),
    ("exs", "elixir"),
    ("h", "c"),
    ("hh", "cpp"),
    ("hpp", "cpp"),
    ("hs", "haskell"),
    ("htm", "html"),
    ("js", "javascript"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("makefile", "make"),
    ("markdown", "markdown"),
    ("md", "markdown"),
    ("mjs", "javascript"),
    ("mk", "make"),
    ("mts", "typescript"),
    ("plist", "xml"),
    ("ps1", "powershell"),
    ("py", "python"),
    ("rb", "ruby"),
    ("rs", "rust"),
    ("sh", "shellscript"),
    ("shell", "shellscript"),
    ("svg", "xml"),
    ("tf", "terraform"),
    ("ts", "typescript"),
    ("yml", "yaml"),
    ("zsh", "shellscript"),
];

/// Files known by name rather than extension (lower-cased basename).
const FILE_NAMES: [(&str, &str); 11] = [
    (".bashrc", "shellscript"),
    (".bash_profile", "shellscript"),
    (".gitconfig", "ini"),
    (".profile", "shellscript"),
    (".zprofile", "shellscript"),
    (".zshrc", "shellscript"),
    ("cargo.lock", "toml"),
    ("containerfile", "docker"),
    ("dockerfile", "docker"),
    ("gnumakefile", "make"),
    ("makefile", "make"),
];

fn resolve(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    let id = ALIASES
        .iter()
        .find(|(alias, _)| *alias == n)
        .map_or(n.as_str(), |(_, id)| id);
    LANGUAGES.iter().find(|l| **l == id).copied()
}

/// The Shiki language for a file, by name or extension; None if we have
/// none.
pub fn language_for_path(path: &str) -> Option<&'static str> {
    let base = path.rsplit('/').next().unwrap_or("").to_lowercase();
    if let Some((_, id)) = FILE_NAMES.iter().find(|(name, _)| *name == base) {
        return Some(id);
    }
    if base.starts_with("dockerfile.") {
        return Some("docker");
    }
    match base.rfind('.') {
        Some(dot) if dot > 0 => resolve(&base[dot + 1..]),
        _ => None,
    }
}

/// The Shiki language for a Markdown fence's info string (```` ```ts title=x ````),
/// Pandoc-style `{.python}` too.
pub fn language_for_fence(info: &str) -> Option<&'static str> {
    let s = info.trim();
    let s = s.strip_prefix('{').unwrap_or(s);
    let s = s.strip_prefix('.').unwrap_or(s);
    let word: &str = s.split(|c: char| c.is_whitespace() || c == '}').next()?;
    if word.is_empty() {
        return None;
    }
    resolve(word)
}

/// The tree-sitter grammar (gpui-component's language name) that
/// highlights Shiki language `lang`, or None (see [`NO_GRAMMAR`]). Some
/// borrow a close grammar: JSON5 / JSONC → JSON, SCSS / Less → CSS, XML /
/// Vue → HTML, fish → bash, INI → TOML.
pub fn grammar_for(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "shellscript" | "fish" => "bash",
        "json" | "json5" | "jsonc" => "json",
        "jsx" | "javascript" => "javascript",
        "css" | "scss" | "less" => "css",
        "html" | "xml" | "vue" => "html",
        "ini" | "toml" => "toml",
        "c" => "c",
        "cpp" => "cpp",
        "csharp" => "csharp",
        "diff" => "diff",
        "elixir" => "elixir",
        "go" => "go",
        "graphql" => "graphql",
        "java" => "java",
        "kotlin" => "kotlin",
        "lua" => "lua",
        "make" => "make",
        "markdown" => "markdown",
        "php" => "php",
        "proto" => "proto",
        "python" => "python",
        "ruby" => "ruby",
        "rust" => "rust",
        "scala" => "scala",
        "sql" => "sql",
        "svelte" => "svelte",
        "swift" => "swift",
        "tsx" => "tsx",
        "typescript" => "typescript",
        "yaml" => "yaml",
        "zig" => "zig",
        _ => return None,
    })
}

/// Query patterns added to gpui-component's grammars where Shiki's
/// TextMate scopes colour what the tree-sitter queries leave plain, by
/// grammar: (grammar, prepended, appended). The highlighter keeps the
/// *first* name of two captures of one node, so patterns that rename a
/// node captured upstream go first; for nested nodes the later capture
/// wins, so patterns that colour a child over its parent go last.
const QUERY_PATCHES: [(&str, &str, &str); 4] = [
    (
        "bash",
        // `entity.name.command` and `string.unquoted.argument` (flags
        // stay the upstream `@constant`).
        "(command_name) @function.command\n\
         ((command argument: (word) @string.argument) (#not-match? @string.argument \"^-\"))\n",
        "",
    ),
    (
        "rust",
        // `keyword.operator.*`: access, arrows, `?`, `=` and the binary /
        // unary operators; a type's path (`Error::NoToken`) is all
        // `entity.name.type`, `::` too.
        "(scoped_identifier path: (identifier) @type \"::\" @type (#match? @type \"^([A-Z]|::)\"))\n\
         [\".\" \"->\" \"=>\" \"?\" \"=\"] @operator\n\
         (binary_expression operator: _ @operator)\n\
         (compound_assignment_expr operator: _ @operator)\n\
         (unary_expression [\"-\" \"!\"] @operator)\n",
        "",
    ),
    (
        "markdown",
        // `markup.quote` (marker and text); a fence's info string is plain.
        "[(block_quote_marker) (block_continuation)] @markup.quote\n",
        "\n(block_quote) @markup.quote\n(info_string) @none\n",
    ),
    (
        "markdown_inline",
        // `markup.strikethrough`.
        "",
        "\n((strikethrough) @strikethrough (#set! highlight.allow-overlap))\n",
    ),
];

/// Adds [`QUERY_PATCHES`] to the grammar registry, once.
fn patch_grammars() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let registry = LanguageRegistry::singleton();
        for (name, before, after) in QUERY_PATCHES {
            let Some(mut config) = registry.language(name) else {
                continue;
            };
            config.highlights = format!("{before}{}{after}", config.highlights).into();
            registry.register(name, &config);
        }
    });
}

/// The syntax colours of the default theme (`github-dark-default`, what
/// the Tauri app highlighted with): what tests compare against.
pub fn default_syntax() -> Syntax {
    kit::theme::Palette::dark().syntax
}

/// Resolves tree-sitter capture names (`keyword`, `function.method`…) to
/// the theme's [`Syntax`] colours (mapped the way `github-dark-default`
/// maps TextMate scopes), for one Shiki language (a few captures
/// colour differently per language, as Shiki's scopes do).
#[derive(Debug, Clone, Copy)]
pub struct SyntaxStyles {
    lang: &'static str,
    syntax: Syntax,
}

impl SyntaxStyles {
    pub fn new(lang: &'static str, syntax: &Syntax) -> Self {
        Self {
            lang,
            syntax: *syntax,
        }
    }

    fn color(c: Hsla) -> HighlightStyle {
        HighlightStyle {
            color: Some(c),
            ..HighlightStyle::default()
        }
    }

    fn bold(c: Hsla) -> HighlightStyle {
        HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Self::color(c)
        }
    }

    /// The style of one exact capture name, None to try its parent.
    fn exact(&self, name: &str) -> Option<HighlightStyle> {
        let s = &self.syntax;
        let (foreground, comment, keyword, operator) =
            (|| s.plain, || s.comment, || s.keyword, || s.operator);
        let (constant, number, entity, function) =
            (|| s.constant, || s.number, || s.type_, || s.function);
        let (tag, string, deleted) = (|| s.tag, || s.string, || s.invalid);
        let lang = self.lang;
        if lang == "diff" {
            // tree-sitter-diff's own (arbitrary) captures.
            match name {
                "string" => return Some(Self::color(tag())),
                "keyword" => return Some(Self::color(deleted())),
                "attribute" => return Some(Self::bold(function())),
                "constant" => return Some(Self::color(constant())),
                "variable.builtin" => return Some(Self::bold(constant())),
                _ => {}
            }
        }
        if (matches!(lang, "shellscript" | "fish" | "make") && name.starts_with("function"))
            || name == "function.command"
        {
            // Shiki scopes a command name `entity.name.command` (in a
            // Markdown fence too).
            return Some(Self::color(entity()));
        }
        let js = matches!(lang, "javascript" | "jsx" | "typescript" | "tsx");
        Some(match name {
            "comment" => Self::color(comment()),
            // Shiki's TOML / INI leave `=` plain.
            "operator" if matches!(lang, "toml" | "ini") => Self::color(foreground()),
            "operator" => Self::color(operator()),
            "keyword" | "preproc" | "conditional" | "repeat" | "include" => Self::color(keyword()),
            "string" | "string.regex" | "string.special" | "text.reference" | "link_text"
            | "text.uri" => Self::color(string()),
            // `markup.underline.link`: underlined, in the foreground.
            "link_uri" => HighlightStyle {
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    ..UnderlineStyle::default()
                }),
                ..Self::color(foreground())
            },
            "markup.quote" => Self::color(tag()),
            // Keeps the colour of what it strikes.
            "strikethrough" => HighlightStyle {
                strikethrough: Some(StrikethroughStyle {
                    thickness: px(1.),
                    ..StrikethroughStyle::default()
                }),
                ..HighlightStyle::default()
            },
            "number" => Self::color(number()),
            "string.escape"
            | "string.special.symbol"
            | "boolean"
            | "constant"
            | "variable.builtin"
            | "variable.special"
            | "text.literal"
            | "text.code.span" => Self::color(constant()),
            "function" | "function.method" | "function.call" | "function.macro" => {
                Self::color(function())
            }
            "type.builtin" if js => Self::color(constant()),
            "type" | "constructor" | "label" | "punctuation.list_marker" => Self::color(entity()),
            "property" if matches!(lang, "json" | "json5" | "jsonc" | "yaml") => Self::color(tag()),
            "tag" => Self::color(tag()),
            "attribute" => Self::color(constant()),
            "title" => Self::bold(constant()),
            "punctuation.special" if lang == "markdown" => Self::bold(constant()),
            "punctuation.special" => Self::color(keyword()),
            "emphasis" => HighlightStyle {
                font_style: Some(FontStyle::Italic),
                ..Self::color(foreground())
            },
            "emphasis.strong" => Self::bold(foreground()),
            "variable" | "property" | "punctuation" | "embedded" | "none" => {
                Self::color(foreground())
            }
            _ => return None,
        })
    }
}

impl HighlightStyleResolver for SyntaxStyles {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        // `function.method.call` → `function.method` → `function`.
        let mut name = name;
        loop {
            if let Some(style) = self.exact(name) {
                return Some(style);
            }
            name = &name[..name.rfind('.')?];
        }
    }
}

/// One line's style runs: byte ranges into the line (without its `\n`),
/// in order, covering it.
pub type HighlightLine = Vec<(Range<usize>, HighlightStyle)>;

/// Runs per line (lines split on `\n`, without it).
pub type HighlightLines = Vec<HighlightLine>;

/// Style runs over the whole of `text` for Shiki language `lang`, gaps in
/// the theme's foreground; None when it has no grammar or is too long.
pub fn highlight_runs(
    text: &str,
    lang: &str,
    syntax: &Syntax,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
    let grammar = grammar_for(lang)?;
    let lang = LANGUAGES.iter().find(|l| **l == lang).copied()?;
    if text.chars().count() > MAX_HIGHLIGHT_CHARS {
        return None;
    }
    if text.is_empty() {
        return Some(Vec::new());
    }
    patch_grammars();
    let mut highlighter = SyntaxHighlighter::new(grammar);
    highlighter.update(None, &Rope::from_str(text), None);
    let fg = syntax.plain;
    let runs = highlighter
        .styles(&(0..text.len()), &SyntaxStyles::new(lang, syntax))
        .into_iter()
        .filter(|(r, _)| !r.is_empty())
        .map(|(r, mut style)| {
            style.color.get_or_insert(fg);
            if matches!(grammar, "toml") && !in_table_header(text, r.start) {
                // tree-sitter-toml captures every bare key `@type`; Shiki
                // colours only the `[table]` names, keys stay plain.
                if style.color == Some(syntax.type_) {
                    style.color = Some(fg);
                }
            }
            (r, style)
        })
        .collect();
    Some(runs)
}

/// Fills the gaps between `runs` (ordered, within `range`) with the
/// theme's foreground, so they cover `range`; TOML keys outside table
/// headers stay plain (see [`highlight_runs`]).
fn cover(
    text: &Rope,
    grammar: &str,
    range: &Range<usize>,
    runs: Vec<(Range<usize>, HighlightStyle)>,
    syntax: &Syntax,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let fg = plain_style(syntax);
    let mut out = Vec::with_capacity(runs.len() * 2 + 1);
    let mut at = range.start;
    for (r, mut style) in runs {
        let r = r.start.max(at)..r.end.min(range.end);
        if r.is_empty() {
            continue;
        }
        if r.start > at {
            out.push((at..r.start, fg));
        }
        style.color.get_or_insert(syntax.plain);
        if grammar == "toml" && style.color == Some(syntax.type_) {
            let start = text.line_start_offset(text.offset_to_point(r.start).row);
            let header = text
                .chars_at(start)
                .find(|c| !c.is_whitespace() || *c == '\n')
                .is_some_and(|c| c == '[');
            if !header {
                style.color = Some(syntax.plain);
            }
        }
        at = r.end;
        out.push((r, style));
    }
    if at < range.end {
        out.push((at..range.end, fg));
    }
    out
}

/// The file editor's highlighter: gpui-component's tree-sitter
/// [`SyntaxHighlighter`] for the Shiki language's grammar, reparsed
/// incrementally on each edit, its captures resolved with [`SyntaxStyles`]
/// (not the editor theme's resolver, so an edited file looks like a read
/// one). Folding is off.
pub struct EditorHighlighter {
    lang: &'static str,
    grammar: &'static str,
    syntax: Syntax,
    inner: SyntaxHighlighter,
}

impl std::fmt::Debug for EditorHighlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorHighlighter")
            .field("lang", &self.lang)
            .finish_non_exhaustive()
    }
}

impl EditorHighlighter {
    /// The highlighter for Shiki language `lang`, None without a grammar.
    pub fn new(lang: &str, syntax: &Syntax) -> Option<Self> {
        let lang = LANGUAGES.iter().find(|l| **l == lang).copied()?;
        let grammar = grammar_for(lang)?;
        patch_grammars();
        Some(Self {
            lang,
            grammar,
            syntax: *syntax,
            inner: SyntaxHighlighter::new(grammar),
        })
    }

    /// The factory to install on a file's [`EditorState`] (its language is
    /// the Shiki id). Text over [`MAX_HIGHLIGHT_CHARS`] stays plain, as in
    /// a read-only tab: the editor asks once, when it first lays out.
    /// Install a new one when the theme changes (`syntax` is baked in).
    pub fn factory(chars: usize, syntax: &Syntax) -> InputHighlighterFactory {
        let syntax = *syntax;
        Rc::new(move |lang| {
            if chars > MAX_HIGHLIGHT_CHARS {
                return None;
            }
            Self::new(lang, &syntax).map(|h| Box::new(h) as Box<dyn InputHighlighter>)
        })
    }
}

fn tree_sitter_edit(e: InputEdit) -> tree_sitter::InputEdit {
    let point = |p: gpui_component::input::Point| tree_sitter::Point::new(p.row, p.column);
    tree_sitter::InputEdit {
        start_byte: e.start_byte,
        old_end_byte: e.old_end_byte,
        new_end_byte: e.new_end_byte,
        start_position: point(e.start_position),
        old_end_position: point(e.old_end_position),
        new_end_position: point(e.new_end_position),
    }
}

impl InputHighlighter for EditorHighlighter {
    fn language(&self) -> SharedString {
        SharedString::new_static(self.lang)
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        // Files here are at most 256 KB: an unbounded incremental parse is
        // a few milliseconds.
        self.inner.update(edit.map(tree_sitter_edit), text, None);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        _: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let runs = self
            .inner
            .styles(range, &SyntaxStyles::new(self.lang, &self.syntax));
        cover(self.inner.text(), self.grammar, range, runs, &self.syntax)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// Whether byte `at` is on a line that opens with `[` (a TOML / INI table
/// header).
fn in_table_header(text: &str, at: usize) -> bool {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    text[start..].trim_start().starts_with('[')
}

/// `text` highlighted as Shiki language `lang` (from [`language_for_path`] /
/// [`language_for_fence`]), as runs per line; None when there is no grammar
/// for it or the text is too long.
pub fn highlight(text: &str, lang: &str, syntax: &Syntax) -> Option<HighlightLines> {
    let runs = highlight_runs(text, lang, syntax)?;
    Some(split_lines(text, &runs, syntax))
}

/// Cuts runs over a whole text into runs per line, relative to each line.
pub fn split_lines(
    text: &str,
    runs: &[(Range<usize>, HighlightStyle)],
    syntax: &Syntax,
) -> HighlightLines {
    let fg = plain_style(syntax);
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let mut out: HighlightLine = Vec::new();
        let mut covered = start;
        // Runs that end before this line are done.
        while i < runs.len() && runs[i].0.end <= start {
            i += 1;
        }
        let mut j = i;
        while j < runs.len() && runs[j].0.start < end {
            let (r, style) = &runs[j];
            let s = r.start.max(start);
            let e = r.end.min(end);
            if s > covered {
                out.push((covered - start..s - start, fg));
            }
            if e > s {
                out.push((s - start..e - start, *style));
                covered = e;
            }
            j += 1;
        }
        if covered < end {
            out.push((covered - start..end - start, fg));
        }
        lines.push(out);
        start = end + 1;
    }
    lines
}

/// The default foreground as a style (plain code).
pub fn plain_style(syntax: &Syntax) -> HighlightStyle {
    HighlightStyle {
        color: Some(syntax.plain),
        ..HighlightStyle::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> Syntax {
        default_syntax()
    }

    #[test]
    fn maps_extensions_to_shiki_ids() {
        assert_eq!(language_for_path("src/main.rs"), Some("rust"));
        assert_eq!(language_for_path("src/App.tsx"), Some("tsx"));
        assert_eq!(language_for_path("lib/a.TS"), Some("typescript"));
        assert_eq!(language_for_path("ci.yml"), Some("yaml"));
        assert_eq!(language_for_path("Cargo.toml"), Some("toml"));
        assert_eq!(language_for_path("scripts/x.sh"), Some("shellscript"));
    }

    #[test]
    fn knows_some_files_by_name() {
        assert_eq!(language_for_path("Dockerfile"), Some("docker"));
        assert_eq!(language_for_path("docker/Dockerfile.dev"), Some("docker"));
        assert_eq!(language_for_path("Makefile"), Some("make"));
        assert_eq!(language_for_path("Cargo.lock"), Some("toml"));
        assert_eq!(language_for_path("home/.zshrc"), Some("shellscript"));
    }

    #[test]
    fn returns_none_for_unknown_or_missing_extensions() {
        assert_eq!(language_for_path("LICENSE"), None);
        assert_eq!(language_for_path("notes.txt"), None);
        assert_eq!(language_for_path(".gitignore"), None);
        assert_eq!(language_for_path("a.toString"), None);
    }

    #[test]
    fn reads_the_first_word_of_the_info_string() {
        assert_eq!(language_for_fence("ts"), Some("typescript"));
        assert_eq!(language_for_fence("rust ignore"), Some("rust"));
        assert_eq!(language_for_fence(" Bash "), Some("shellscript"));
        assert_eq!(language_for_fence("{.python}"), Some("python"));
        assert_eq!(language_for_fence("json"), Some("json"));
    }

    #[test]
    fn fences_return_none_for_unknown_or_empty() {
        assert_eq!(language_for_fence(""), None);
        assert_eq!(language_for_fence("text"), None);
        assert_eq!(language_for_fence("constructor"), None);
        assert_eq!(language_for_fence("{}"), None);
    }

    #[test]
    fn every_language_has_a_grammar_or_is_listed_as_a_gap() {
        for lang in LANGUAGES {
            assert_eq!(
                grammar_for(lang).is_none(),
                NO_GRAMMAR.contains(&lang),
                "{lang}"
            );
        }
        // Every grammar builds (not the plain-text fallback), patched too.
        patch_grammars();
        for lang in LANGUAGES
            .iter()
            .filter_map(|l| grammar_for(l))
            .chain(["markdown_inline"])
        {
            let h = SyntaxHighlighter::new(lang);
            assert_eq!(h.language().as_ref(), lang);
        }
    }

    fn color_of(lines: &HighlightLines, line: usize, text: &str, word: &str) -> Option<Hsla> {
        let at = text.split('\n').nth(line)?.find(word)?;
        lines[line]
            .iter()
            .find(|(r, _)| r.start <= at && at < r.end)
            .and_then(|(_, s)| s.color)
    }

    #[test]
    fn tokenizes_with_the_github_dark_colours() {
        let text = "const a = 1\nlet b";
        let lines = highlight(text, "typescript", &colors()).unwrap();
        assert_eq!(lines.len(), 2);
        // The runs cover each line exactly.
        for (i, line) in text.split('\n').enumerate() {
            assert_eq!(lines[i].first().map(|r| r.0.start), Some(0));
            assert_eq!(lines[i].last().map(|r| r.0.end), Some(line.len()));
            assert!(lines[i].windows(2).all(|w| w[0].0.end == w[1].0.start));
        }
        assert_eq!(color_of(&lines, 0, text, "const"), Some(colors().keyword));
        assert_eq!(color_of(&lines, 0, text, "1"), Some(colors().constant));
        assert_eq!(color_of(&lines, 0, text, "a"), Some(colors().plain));
    }

    #[test]
    fn rust_looks_like_shiki() {
        let text =
            "pub fn resume(&mut self) -> Result<(), Error> {\n    // hi\n    let s = \"x\";\n}";
        let lines = highlight(text, "rust", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, text, "pub"), Some(colors().keyword));
        assert_eq!(color_of(&lines, 0, text, "resume"), Some(colors().function));
        assert_eq!(color_of(&lines, 0, text, "self"), Some(colors().constant));
        assert_eq!(color_of(&lines, 0, text, "Result"), Some(colors().type_));
        assert_eq!(color_of(&lines, 1, text, "// hi"), Some(colors().comment));
        assert_eq!(color_of(&lines, 2, text, "\"x\""), Some(colors().string));
    }

    #[test]
    fn toml_tables_and_json_keys() {
        let toml = "[workspace]\nmembers = [\"crates/*\"]";
        let lines = highlight(toml, "toml", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, toml, "workspace"), Some(colors().type_));
        assert_eq!(color_of(&lines, 1, toml, "members"), Some(colors().plain));
        assert_eq!(color_of(&lines, 1, toml, "\"crates"), Some(colors().string));
        let json = "{\"a\": true}";
        let lines = highlight(json, "jsonc", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, json, "\"a\""), Some(colors().tag));
        assert_eq!(color_of(&lines, 0, json, "true"), Some(colors().constant));
    }

    fn style_of(lines: &HighlightLines, line: usize, text: &str, word: &str) -> HighlightStyle {
        let at = text.split('\n').nth(line).unwrap().find(word).unwrap();
        lines[line]
            .iter()
            .find(|(r, _)| r.start <= at && at < r.end)
            .map(|(_, s)| *s)
            .unwrap()
    }

    #[test]
    fn rust_operators_are_keywords_as_in_shiki() {
        let text = "let t = self.token.clone().ok_or(Error::NoToken)?;\nfn f() -> u8 { a + b }";
        let lines = highlight(text, "rust", &colors()).unwrap();
        for op in ["=", ".", "?"] {
            assert_eq!(
                color_of(&lines, 0, text, op),
                Some(colors().keyword),
                "{op}"
            );
        }
        // `Error::NoToken` is a type, `::` included.
        assert_eq!(color_of(&lines, 0, text, "::"), Some(colors().type_));
        assert_eq!(color_of(&lines, 0, text, "Error"), Some(colors().type_));
        assert_eq!(color_of(&lines, 0, text, "NoToken"), Some(colors().type_));
        assert_eq!(color_of(&lines, 1, text, "->"), Some(colors().keyword));
        assert_eq!(color_of(&lines, 1, text, "+"), Some(colors().keyword));
        assert_eq!(color_of(&lines, 0, text, ";"), Some(colors().plain));
    }

    #[test]
    fn shell_commands_and_arguments_as_in_shiki() {
        let text = "cargo build --release";
        let lines = highlight(text, "shellscript", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, text, "cargo"), Some(colors().type_));
        assert_eq!(color_of(&lines, 0, text, "build"), Some(colors().string));
        assert_eq!(
            color_of(&lines, 0, text, "--release"),
            Some(colors().constant)
        );
        let md = "```sh\ncargo build --release\n```";
        let lines = highlight(md, "markdown", &colors()).unwrap();
        assert_eq!(color_of(&lines, 1, md, "cargo"), Some(colors().type_));
        assert_eq!(color_of(&lines, 1, md, "build"), Some(colors().string));
        // The info string is plain.
        assert_eq!(color_of(&lines, 0, md, "sh"), Some(colors().plain));
    }

    #[test]
    fn markdown_quotes_strikes_and_links_as_in_shiki() {
        let md = "> quoted *text*\n\n~~gone~~ and [a](https://x.dev/a)";
        let lines = highlight(md, "markdown", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, md, ">"), Some(colors().tag));
        assert_eq!(color_of(&lines, 0, md, "quoted"), Some(colors().tag));
        assert!(style_of(&lines, 2, md, "gone").strikethrough.is_some());
        assert!(style_of(&lines, 2, md, "and").strikethrough.is_none());
        let link = style_of(&lines, 2, md, "https");
        assert_eq!(link.color, Some(colors().plain));
        assert!(link.underline.is_some());
    }

    #[test]
    fn toml_equals_is_plain() {
        let toml = "name = \"civet\"";
        let lines = highlight(toml, "toml", &colors()).unwrap();
        assert_eq!(color_of(&lines, 0, toml, "="), Some(colors().plain));
    }

    #[test]
    fn skips_unknown_languages_and_long_text() {
        assert_eq!(highlight("x", "nope", &colors()), None);
        assert_eq!(highlight("x", "haskell", &colors()), None);
        assert_eq!(
            highlight(
                &"x".repeat(MAX_HIGHLIGHT_CHARS + 1),
                "typescript",
                &colors()
            ),
            None
        );
        assert_eq!(highlight("", "rust", &colors()), Some(vec![vec![]]));
    }

    #[test]
    fn splits_runs_at_newlines() {
        let s = plain_style(&colors());
        let k = SyntaxStyles::color(colors().keyword);
        // One run across a newline is cut in two; a gap is filled.
        let lines = split_lines("ab\ncd", &[(1..4, k)], &colors());
        assert_eq!(
            lines,
            vec![vec![(0..1, s), (1..2, k)], vec![(0..1, k), (1..2, s)]]
        );
        assert_eq!(
            split_lines("a\n", &[], &colors()),
            vec![vec![(0..1, s)], vec![]]
        );
    }

    #[test]
    fn capture_names_fall_back_to_their_parents() {
        let r = SyntaxStyles::new("rust", &colors());
        assert_eq!(
            r.style("function.method.call").and_then(|s| s.color),
            Some(colors().function)
        );
        assert_eq!(r.style("nothing.here"), None);
        let d = SyntaxStyles::new("diff", &colors());
        assert_eq!(d.style("string").and_then(|s| s.color), Some(colors().tag));
    }
}
