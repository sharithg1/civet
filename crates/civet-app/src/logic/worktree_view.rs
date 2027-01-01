//! lib/worktree-view.ts (+ `basename` from lib/utils.ts): pure view helpers
//! for the workspace chrome: status dots, labels, project tiles, relative
//! times and the worktree switcher's fuzzy matcher. Everything is derived
//! from what the daemon reports (`WorktreeInfo`, [`Pane`]).
//!
//! Indices returned by the fuzzy matcher are `char` indices (the TS used
//! UTF-16 units; they agree on ASCII).

use std::ops::Deref;

use civet_proto::{AgentStatus, PaneInfo, WorktreeInfo};

/// A pane as the UI knows it: the daemon's [`PaneInfo`] plus `prompt`, the
/// session label from its first submitted prompt (store.ts sets it from a
/// hook `running` status with a message; never sent by the daemon).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub info: PaneInfo,
    pub prompt: Option<String>,
}

impl Pane {
    pub fn new(info: PaneInfo) -> Self {
        Self { info, prompt: None }
    }
}

impl Deref for Pane {
    type Target = PaneInfo;

    fn deref(&self) -> &PaneInfo {
        &self.info
    }
}

/// Last path segment, for compact labels (utils.ts `basename`).
pub fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(i) if i + 1 < trimmed.len() => &trimmed[i + 1..],
        Some(_) | None => trimmed,
    }
}

/// Status dot vocabulary (plus `Ok`: an unread "agent finished").
pub use kit::chrome::DotKind;

/// `DOT_LABEL`.
pub fn dot_label(kind: DotKind) -> &'static str {
    match kind {
        DotKind::Run => "Running",
        DotKind::Wait => "Waiting for you",
        DotKind::Err => "Error",
        DotKind::Ok => "Finished",
        DotKind::Idle => "Idle",
        DotKind::Disc => "Disconnected",
    }
}

/// Status of one pane's agent (terminals are always idle).
pub fn pane_dot(p: Option<&Pane>, connected: bool) -> DotKind {
    if !connected {
        return DotKind::Disc;
    }
    let Some(p) = p.filter(|p| p.agent.is_some()) else {
        return DotKind::Idle;
    };
    if p.exited && p.exit_code.is_some_and(|c| c != 0) {
        return DotKind::Err;
    }
    if p.exited {
        return DotKind::Idle;
    }
    match p.status {
        AgentStatus::NeedsInput => DotKind::Wait,
        AgentStatus::Failed => DotKind::Err,
        AgentStatus::Running => DotKind::Run,
        _ => DotKind::Idle,
    }
}

/// Worktree dot: the most attention-worthy agent status among its panes. An
/// unread "done" shows as `Ok` until the worktree is visited.
pub fn worktree_dot<'a>(
    panes: impl IntoIterator<Item = &'a Pane>,
    connected: bool,
    unread: Option<AgentStatus>,
) -> DotKind {
    if !connected {
        return DotKind::Disc;
    }
    let mut kinds: Vec<DotKind> = panes.into_iter().map(|p| pane_dot(Some(p), true)).collect();
    match unread {
        Some(AgentStatus::Done) => kinds.push(DotKind::Ok),
        Some(AgentStatus::NeedsInput) => kinds.push(DotKind::Wait),
        Some(AgentStatus::Failed) => kinds.push(DotKind::Err),
        _ => {}
    }
    [DotKind::Wait, DotKind::Err, DotKind::Run, DotKind::Ok]
        .into_iter()
        .find(|k| kinds.contains(k))
        .unwrap_or(DotKind::Idle)
}

/// `NO-TICKET/short-task` → (`NO-TICKET/`, `short-task`).
pub fn split_branch(branch: &str) -> (&str, &str) {
    match branch.rfind('/') {
        Some(i) => (&branch[..=i], &branch[i + 1..]),
        None => ("", branch),
    }
}

pub fn worktree_branch(wt: &WorktreeInfo) -> String {
    wt.branch
        .clone()
        .unwrap_or_else(|| basename(&wt.path).to_owned())
}

/// The branch's last segment cut at a word boundary (`-`, `_`, `.`) to about
/// `max` characters, for the title bar. A first word longer than `max` is
/// kept whole.
pub fn compact_worktree_name(branch: &str, max: usize) -> String {
    let name = match split_branch(branch).1 {
        "" => branch,
        n => n,
    };
    if name.chars().count() <= max {
        return name.to_owned();
    }
    // Split before every '-', '_' or '.' (JS `split(/(?=[-_.])/)`).
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    for (i, c) in name.char_indices() {
        if i > 0 && matches!(c, '-' | '_' | '.') {
            parts.push(&name[start..i]);
            start = i;
        }
    }
    parts.push(&name[start..]);
    let mut out = parts[0].to_owned();
    for w in &parts[1..] {
        if out.chars().count() + w.chars().count() > max {
            break;
        }
        out.push_str(w);
    }
    out
}

/// Strips leading spinner / status glyphs agents put in titles ("✳ Fix …").
pub fn clean_title(title: &str) -> &str {
    title
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim()
}

const GENERIC_AGENT_TITLES: [&str; 3] = ["claude code", "claude", "codex"];

/// `agentTitle` over a pane's parts: its title, agent and command.
pub fn agent_title_of<'a>(
    title: &'a str,
    agent: Option<&str>,
    command: &[String],
) -> Option<&'a str> {
    let t = clean_title(title);
    let low = t.to_lowercase();
    if t.is_empty() || GENERIC_AGENT_TITLES.contains(&low.as_str()) {
        return None;
    }
    if low == agent.unwrap_or("").to_lowercase() || low == command.join(" ").to_lowercase() {
        return None;
    }
    Some(t)
}

/// An agent pane's own title, or None while it is a placeholder or the
/// command line.
pub fn agent_title(p: &Pane) -> Option<String> {
    agent_title_of(&p.title, p.agent.as_deref(), &p.command).map(str::to_owned)
}

/// The session label from a submitted prompt: its first non-empty line,
/// whitespace collapsed, at most 80 characters. Slash commands are None.
pub fn prompt_label(message: Option<&str>) -> Option<String> {
    let line = message?
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|l| !l.is_empty())?;
    if line.starts_with('/') {
        return None;
    }
    if line.chars().count() > 80 {
        let cut: String = line.chars().take(79).collect();
        return Some(format!("{}…", cut.trim_end()));
    }
    Some(line)
}

/// The worktree's "task": the title of its oldest agent pane, else that
/// pane's first prompt, when it says more than the branch does.
pub fn worktree_task<'a>(
    wt: &WorktreeInfo,
    panes: impl IntoIterator<Item = &'a Pane>,
) -> Option<String> {
    let mut agents: Vec<&Pane> = panes.into_iter().filter(|p| p.agent.is_some()).collect();
    agents.sort_by_key(|p| p.id);
    let branch = worktree_branch(wt);
    let branch_low = branch.to_lowercase();
    let name_low = split_branch(&branch).1.to_lowercase();
    for p in agents {
        let Some(t) = agent_title(p).or_else(|| p.prompt.clone()) else {
            continue;
        };
        let low = t.to_lowercase();
        if low == branch_low || low == name_low {
            continue;
        }
        return Some(t);
    }
    None
}

/// What "Clear label" hid on a worktree row (prefs `clearedLabels`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ClearedLabel {
    pub branch: Option<String>,
    pub task: Option<String>,
}

/// Which parts of a row stay hidden (`clearedParts`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearedParts {
    pub branch: bool,
    pub task: bool,
    /// Nothing matches any more: the record can be dropped.
    pub stale: bool,
}

pub fn cleared_parts(cleared: Option<&ClearedLabel>, cur: &ClearedLabel) -> ClearedParts {
    let hit = |a: &Option<String>, b: &Option<String>| cleared.is_some() && b.is_some() && a == b;
    let (branch, task) = match cleared {
        Some(c) => (hit(&c.branch, &cur.branch), hit(&c.task, &cur.task)),
        None => (false, false),
    };
    ClearedParts {
        branch,
        task,
        stale: cleared.is_some() && !branch && !task,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// "claude" → "Claude"; custom commands use their program name.
pub fn agent_name(p: &PaneInfo) -> String {
    let raw = p
        .agent
        .as_deref()
        .or(p.command.first().map(String::as_str))
        .unwrap_or("agent");
    capitalize(basename(raw))
}

/// A tab's label and its first agent pane.
#[derive(Debug, Clone, PartialEq)]
pub struct TabLabel {
    pub label: String,
    pub agent: Option<Pane>,
}

/// Labels for a worktree's tabs: "Claude 1", "Claude 2", "Terminal",
/// "Terminal 2", numbered by kind in tab order. A tab is named after its
/// first agent pane, else it is a terminal.
pub fn tab_labels(tab_panes: &[Vec<Option<&Pane>>]) -> Vec<TabLabel> {
    let mut counts: std::collections::HashMap<String, usize> = Default::default();
    tab_panes
        .iter()
        .map(|panes| {
            let agent = panes
                .iter()
                .flatten()
                .find(|p| p.agent.is_some())
                .map(|p| (*p).clone());
            let kind = agent
                .as_ref()
                .map_or_else(|| "Terminal".to_owned(), |a| agent_name(a));
            let n = counts.entry(kind.clone()).or_insert(0);
            *n += 1;
            let label = if agent.is_some() {
                format!("{kind} {n}")
            } else if *n == 1 {
                "Terminal".to_owned()
            } else {
                format!("Terminal {n}")
            };
            TabLabel { label, agent }
        })
        .collect()
}

/// What a pane is doing (sidebar tab list, tooltips): text, and whether it
/// is shown in mono.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneWhat {
    pub text: String,
    pub mono: bool,
}

pub fn pane_what(p: Option<&Pane>) -> PaneWhat {
    let Some(p) = p else {
        return PaneWhat {
            text: "shell".into(),
            mono: true,
        };
    };
    if p.agent.is_some() {
        return PaneWhat {
            text: agent_title(p)
                .or_else(|| p.prompt.clone())
                .unwrap_or_else(|| "new session".into()),
            mono: false,
        };
    }
    let t = clean_title(&p.title);
    let text = if !t.is_empty() {
        t.to_owned()
    } else if !p.command.is_empty() && !p.command.join(" ").is_empty() {
        p.command.join(" ")
    } else {
        "shell".into()
    };
    PaneWhat { text, mono: true }
}

/// `/home/me/x` or `/Users/me/x` → `~/x`.
pub fn short_path(path: &str) -> String {
    for prefix in ["/home/", "/Users/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let user_end = rest.find('/').unwrap_or(rest.len());
            if user_end == 0 {
                break;
            }
            return format!("~{}", &rest[user_end..]);
        }
    }
    path.to_owned()
}

/// Compact age: now, 4m, 3h, 2d.
pub fn ago(ms: u64, now: u64) -> String {
    let m = ((now as f64 - ms as f64) / 60000.).round();
    if m < 1. {
        "now".into()
    } else if m < 60. {
        format!("{m}m")
    } else if m < 1440. {
        format!("{}h", (m / 60.).round())
    } else {
        format!("{}d", (m / 1440.).round())
    }
}

/// Session age for the status bar: 58m, 3h 12m, 2d 4h.
pub fn duration(ms: u64, now: u64) -> String {
    let m = now.saturating_sub(ms) / 60000;
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h {}m", m % 60);
    }
    format!("{}d {}h", h / 24, h % 24)
}

/// Now, in ms since the epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

const TILE_HUES: [u32; 8] = [195, 300, 70, 20, 155, 250, 110, 340];

/// Stable per-project hue for the coloured initial tile
/// (`oklch(0.76 0.09 <hue>)`, see `theme::tile_color`).
pub fn tile_hue(name: &str) -> u32 {
    let mut h: u32 = 0;
    for unit in name.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    TILE_HUES[(h % TILE_HUES.len() as u32) as usize]
}

/// `--tile-l` / `--tile-c`: the project tiles' lightness and chroma.
pub const TILE_L: f64 = 0.76;
pub const TILE_C: f64 = 0.09;

/// CSS `oklch(l c h)` as `0xRRGGBB` (sRGB, clamped).
pub fn oklch_rgb(l: f64, c: f64, hue_deg: f64) -> u32 {
    let h = hue_deg.to_radians();
    let (a, b) = (c * h.cos(), c * h.sin());
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548 * b;
    let (l3, m3, s3) = (l_.powi(3), m_.powi(3), s_.powi(3));
    let lin = [
        4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3,
        -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701 * s3,
    ];
    let to8 = |x: f64| {
        let v = if x <= 0.003_130_8 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (v.clamp(0., 1.) * 255.).round() as u32
    };
    (to8(lin[0]) << 16) | (to8(lin[1]) << 8) | to8(lin[2])
}

/// `tileColor`: a project's tile colour as `0xRRGGBB`.
pub fn tile_rgb(name: &str) -> u32 {
    oklch_rgb(TILE_L, TILE_C, f64::from(tile_hue(name)))
}

// ── Fuzzy matching (worktree switcher) ─────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyHit {
    pub score: f64,
    pub idxs: Vec<usize>,
}

/// Lowercase, one char per char, so match indexes line up with the text's
/// characters (a char whose lowercase is several, as `İ`, stays as is).
pub fn lower_chars(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

/// Subsequence match; consecutive and word-start characters score higher.
pub fn fuzzy(q: &str, text: &str) -> Option<FuzzyHit> {
    let t = lower_chars(text);
    let mut i = 0;
    let mut score = 0.;
    let mut last: isize = -2;
    let mut idxs = Vec::new();
    for ch in q.chars() {
        let j = t[i.min(t.len())..].iter().position(|c| *c == ch)? + i;
        let mut sc = 1.;
        if j as isize == last + 1 {
            sc += 3.;
        }
        if j == 0 || matches!(t[j - 1], c if c.is_whitespace() || "/-_.".contains(c)) {
            sc += 2.;
        }
        score += sc;
        idxs.push(j);
        last = j as isize;
        i = j + 1;
    }
    Some(FuzzyHit {
        score: score - t.len() as f64 * 0.01,
        idxs,
    })
}

/// Every token must match one of the fields; each goes to its best field.
/// The first field gets a bonus.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldsMatch {
    pub score: f64,
    pub hits: Vec<Vec<usize>>,
}

pub fn match_fields(tokens: &[impl AsRef<str>], fields: &[&str]) -> Option<FieldsMatch> {
    let mut total = 0.;
    let mut hits = vec![Vec::new(); fields.len()];
    for tk in tokens {
        let mut best: Option<(f64, Vec<usize>, usize)> = None;
        for (i, f) in fields.iter().enumerate() {
            let Some(r) = fuzzy(tk.as_ref(), f) else {
                continue;
            };
            let sc = r.score + if i == 0 { 0.5 } else { 0. };
            if best.as_ref().is_none_or(|b| sc > b.0) {
                best = Some((sc, r.idxs, i));
            }
        }
        let (sc, idxs, bi) = best?;
        total += sc;
        hits[bi].extend(idxs);
    }
    Some(FieldsMatch { score: total, hits })
}

/// Runs of matched / unmatched characters.
pub fn highlight_runs(text: &str, idxs: &[usize]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for (i, ch) in text.chars().enumerate() {
        let hit = idxs.contains(&i);
        match out.last_mut() {
            Some((s, h)) if *h == hit => s.push(ch),
            _ => out.push((ch.to_string(), hit)),
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use civet_proto::{PaneId, TermSize, WorktreeId};

    pub(crate) fn pane(id: u64) -> Pane {
        Pane::new(PaneInfo {
            id: PaneId(id),
            worktree: Some(WorktreeId("/wt".into())),
            cwd: "/wt".into(),
            command: vec!["bash".into()],
            title: String::new(),
            size: TermSize::new(80, 24),
            agent: None,
            status: AgentStatus::Unknown,
            exit_code: None,
            exited: false,
            created_at_ms: 0,
            state: 1,
        })
    }

    fn with(mut p: Pane, f: impl FnOnce(&mut Pane)) -> Pane {
        f(&mut p);
        p
    }

    fn agent(id: u64, status: AgentStatus) -> Pane {
        with(pane(id), |p| {
            p.info.agent = Some("claude".into());
            p.info.status = status;
        })
    }

    fn wt() -> WorktreeInfo {
        WorktreeInfo {
            id: WorktreeId("/wt".into()),
            repo: "r".into(),
            path: "/wt".into(),
            branch: Some("NO-TICKET/fix-pdf".into()),
            head: None,
            is_main: false,
            locked: false,
        }
    }

    #[test]
    fn status_dots_map_panes() {
        use AgentStatus::*;
        assert_eq!(pane_dot(Some(&agent(1, Running)), true), DotKind::Run);
        assert_eq!(pane_dot(Some(&agent(1, NeedsInput)), true), DotKind::Wait);
        let err = with(agent(1, Unknown), |p| {
            p.info.exited = true;
            p.info.exit_code = Some(2);
        });
        assert_eq!(pane_dot(Some(&err), true), DotKind::Err);
        assert_eq!(pane_dot(Some(&agent(1, Done)), true), DotKind::Idle);
        assert_eq!(pane_dot(Some(&pane(1)), true), DotKind::Idle);
        assert_eq!(pane_dot(Some(&agent(1, Running)), false), DotKind::Disc);
    }

    #[test]
    fn status_dots_aggregate_with_attention_priority_and_unread_done() {
        use AgentStatus::*;
        let panes = [agent(1, Running), agent(2, NeedsInput)];
        assert_eq!(worktree_dot(&panes, true, None), DotKind::Wait);
        assert_eq!(
            worktree_dot(&[agent(1, Done)], true, Some(Done)),
            DotKind::Ok
        );
        assert_eq!(worktree_dot(&[], true, None), DotKind::Idle);
        assert_eq!(worktree_dot(&panes, false, None), DotKind::Disc);
    }

    #[test]
    fn labels_split_branches_and_clean_titles() {
        assert_eq!(split_branch("NO-TICKET/fix-pdf"), ("NO-TICKET/", "fix-pdf"));
        assert_eq!(split_branch("main"), ("", "main"));
        assert_eq!(clean_title("✳ Worktree cleanup"), "Worktree cleanup");
        assert_eq!(basename("/a/b/"), "b");
        assert_eq!(basename("x"), "x");
    }

    #[test]
    fn derives_the_task_from_the_oldest_agent_pane_title() {
        let titled =
            |id, t: &str| with(agent(id, AgentStatus::Unknown), |p| p.info.title = t.into());
        assert_eq!(worktree_task(&wt(), &[titled(1, "fix-pdf")]), None);
        let shell = with(pane(1), |p| p.info.title = "zsh".into());
        assert_eq!(
            worktree_task(&wt(), &[titled(3, "⠂ Fix blank pages"), shell]).as_deref(),
            Some("Fix blank pages")
        );
    }

    #[test]
    fn numbers_tabs_by_kind() {
        let c = agent(1, AgentStatus::Unknown);
        let t = pane(2);
        let labels: Vec<String> =
            tab_labels(&[vec![Some(&c)], vec![None], vec![Some(&c)], vec![Some(&t)]])
                .into_iter()
                .map(|l| l.label)
                .collect();
        assert_eq!(labels, ["Claude 1", "Terminal", "Claude 2", "Terminal 2"]);
    }

    #[test]
    fn formats_paths_and_times() {
        assert_eq!(short_path("/home/ubuntu/wt/x"), "~/wt/x");
        assert_eq!(short_path("/Users/me"), "~");
        assert_eq!(ago(0, 30 * 60000), "30m");
        assert_eq!(ago(0, 3 * 3600000), "3h");
        assert_eq!(duration(0, (3 * 60 + 12) * 60000), "3h 12m");
    }

    #[test]
    fn compact_worktree_name_keeps_the_last_segment_cut_at_a_word_boundary() {
        assert_eq!(
            compact_worktree_name("desktop/codex-tabs-resizable-sidebar", 18),
            "codex-tabs"
        );
        assert_eq!(compact_worktree_name("main", 18), "main");
        assert_eq!(compact_worktree_name("NO-TICKET/fix-pdf", 18), "fix-pdf");
        assert_eq!(
            compact_worktree_name("a/supercalifragilisticexpialidocious-x", 18),
            "supercalifragilisticexpialidocious"
        );
        assert_eq!(
            compact_worktree_name("feat/short_name.with.dots-and-more", 18),
            "short_name.with"
        );
    }

    #[test]
    fn fuzzy_matches_subsequences_and_prefers_word_starts() {
        assert!(fuzzy("pdf", "fix blank pages in the pdf").is_some());
        assert!(fuzzy("xyz", "abc").is_none());
        let start = fuzzy("fb", "fix-blank").unwrap();
        let mid = fuzzy("fb", "xfxb").unwrap();
        assert!(start.score > mid.score);
    }

    #[test]
    fn fuzzy_requires_every_token_to_hit_some_field() {
        let m = match_fields(&["pdf", "nucleus"], &["Fix PDF", "fix-pdf", "nucleus-api"]).unwrap();
        assert_eq!(m.hits[2], [0, 1, 2, 3, 4, 5, 6]);
        assert!(match_fields(&["zzz"], &["a", "b"]).is_none());
    }

    #[test]
    fn splits_highlight_runs() {
        assert_eq!(
            highlight_runs("abc", &[1]),
            [
                ("a".to_owned(), false),
                ("b".to_owned(), true),
                ("c".to_owned(), false)
            ]
        );
    }

    #[test]
    fn session_label_from_the_first_prompt() {
        assert_eq!(
            prompt_label(Some("  fix the   copay\ndisplay\n")).as_deref(),
            Some("fix the copay")
        );
        assert_eq!(prompt_label(Some("\n\nhi")).as_deref(), Some("hi"));
        assert_eq!(prompt_label(Some("/clear")), None);
        assert_eq!(prompt_label(None), None);
        assert_eq!(
            prompt_label(Some(&"x".repeat(100)))
                .unwrap()
                .chars()
                .count(),
            80
        );

        let claude = |title: &str, prompt: Option<&str>| {
            with(agent(1, AgentStatus::Unknown), |p| {
                p.info.command = vec!["claude".into()];
                p.info.title = title.into();
                p.prompt = prompt.map(Into::into);
            })
        };
        assert_eq!(
            pane_what(Some(&claude("✳ Claude Code", None))).text,
            "new session"
        );
        assert_eq!(
            pane_what(Some(&claude("✳ Claude Code", Some("hi")))).text,
            "hi"
        );
        assert_eq!(
            pane_what(Some(&claude("✳ Worktree cleanup", Some("hi")))).text,
            "Worktree cleanup"
        );
        assert_eq!(
            worktree_task(&wt(), &[claude("✳ Claude Code", Some("Fix copay"))]).as_deref(),
            Some("Fix copay")
        );
        assert_eq!(worktree_task(&wt(), &[claude("✳ Claude Code", None)]), None);
    }

    #[test]
    fn cleared_labels_hide_each_part_only_while_it_still_matches() {
        let cur = ClearedLabel {
            branch: Some("feat".into()),
            task: Some("Fix it".into()),
        };
        assert_eq!(cleared_parts(None, &cur), ClearedParts::default());
        assert_eq!(
            cleared_parts(Some(&cur), &cur),
            ClearedParts {
                branch: true,
                task: true,
                stale: false
            }
        );
        let next = ClearedLabel {
            branch: Some("feat".into()),
            task: Some("Next".into()),
        };
        assert_eq!(
            cleared_parts(Some(&cur), &next),
            ClearedParts {
                branch: true,
                task: false,
                stale: false
            }
        );
        let other = ClearedLabel {
            branch: Some("other".into()),
            task: None,
        };
        assert!(cleared_parts(Some(&cur), &other).stale);
    }

    #[test]
    fn oklch_matches_css() {
        assert_eq!(oklch_rgb(1., 0., 0.), 0xffffff);
        assert_eq!(oklch_rgb(0., 0., 0.), 0x000000);
        // oklch(0.76 0.09 300) is about #c0a8e0 (a light violet).
        let c = oklch_rgb(0.76, 0.09, 300.);
        let ch = |s: u32| ((c >> s) & 0xff) as i32;
        assert!(ch(0) > ch(16) && ch(16) > ch(8), "{c:06x}");
        assert!(
            (ch(16) - 0xc0).abs() <= 8 && (ch(0) - 0xe0).abs() <= 8,
            "{c:06x}"
        );
    }

    #[test]
    fn tile_hues_are_stable() {
        assert!(TILE_HUES.contains(&tile_hue("civet")));
        assert_eq!(tile_hue("civet"), tile_hue("civet"));
    }
}
