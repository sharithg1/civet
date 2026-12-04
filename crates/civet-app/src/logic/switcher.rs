//! The ⌘K worktree switcher's model (lib/switcher.ts): which rows to show,
//! in what order and under which headers. The dialog only renders it.
//!
//! Empty query: the current worktree, then recently visited ones (MRU),
//! then the rest in sidebar order. A handful of worktrees is one flat list;
//! more get a "Recent" section followed by one section per project.
//! Query: fuzzy match on worktree name, task, project and directory name.
//! Exact names rank first, recency breaks near-ties, and rows are grouped
//! by project only when several projects each contribute more than one row.
//!
//! Hit indexes are char indexes (the TS counts UTF-16 units).

/// One worktree the switcher can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherEntry {
    /// `wsKey(hostId, worktree id)`.
    pub key: String,
    pub host_id: String,
    /// Repo id, for grouping (names can repeat across hosts).
    pub repo: String,
    /// Worktree name: the branch (or the directory for a detached HEAD).
    pub name: String,
    pub path: String,
    pub project: String,
    /// Host label ("This Mac", an ssh destination).
    pub host: String,
    pub local: bool,
    pub task: Option<String>,
}

/// Matched char indexes in `name`, `project` and `task`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitcherHits {
    pub name: Vec<usize>,
    pub project: Vec<usize>,
    pub task: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitcherRow {
    pub entry: SwitcherEntry,
    pub current: bool,
    pub score: f64,
    pub hits: SwitcherHits,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitcherGroup {
    /// None: no header (flat list).
    pub label: Option<String>,
    /// Host label next to a project header.
    pub host: Option<String>,
    /// A project section (its rows can leave the project out).
    pub project: bool,
    pub rows: Vec<SwitcherRow>,
}

/// Up to this many worktrees, the empty-query view is one flat list.
pub const FEW_WORKTREES: usize = 8;

/// The switcher's inputs besides the entries.
#[derive(Debug, Clone, Copy)]
pub struct SwitcherOpts<'a> {
    pub query: &'a str,
    /// Most recently visited first.
    pub mru: &'a [String],
    pub current_key: Option<&'a str>,
    pub recent_count: usize,
}

/// Lowercase, one char per char (indexes line up with the text's).
fn lower_chars(s: &str) -> Vec<char> {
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

/// Subsequence match; consecutive and word-start characters score higher
/// (worktree-view.ts `fuzzy`).
fn fuzzy(q: &str, text: &str) -> Option<(f64, Vec<usize>)> {
    let t = lower_chars(text);
    let mut i = 0;
    let mut score = 0.0;
    let mut last: isize = -2;
    let mut idxs = Vec::new();
    for ch in q.chars() {
        let j = (i..t.len()).find(|&k| t[k] == ch)?;
        let mut sc = 1.0;
        if j as isize == last + 1 {
            sc += 3.0;
        }
        if j == 0 || matches!(t[j - 1], '/' | '-' | '_' | '.') || t[j - 1].is_whitespace() {
            sc += 2.0;
        }
        score += sc;
        idxs.push(j);
        last = j as isize;
        i = j + 1;
    }
    Some((score - t.len() as f64 * 0.01, idxs))
}

/// Every token must match one of the fields; each token goes to its best
/// field. The first field (the primary label) gets a bonus
/// (worktree-view.ts `matchFields`).
fn match_fields(tokens: &[String], fields: &[&str]) -> Option<(f64, Vec<Vec<usize>>)> {
    let mut total = 0.0;
    let mut hits = vec![Vec::new(); fields.len()];
    for tk in tokens {
        let mut best: Option<(f64, Vec<usize>, usize)> = None;
        for (i, f) in fields.iter().enumerate() {
            let Some((score, idxs)) = fuzzy(tk, f) else {
                continue;
            };
            let sc = score + if i == 0 { 0.5 } else { 0.0 };
            if best.as_ref().is_none_or(|b| sc > b.0) {
                best = Some((sc, idxs, i));
            }
        }
        let (sc, idxs, bi) = best?;
        total += sc;
        hits[bi].extend(idxs);
    }
    Some((total, hits))
}

/// The branch's last segment (`team/tabs` → `tabs`).
fn short_name(branch: &str) -> &str {
    branch.rsplit('/').next().unwrap_or(branch)
}

fn basename(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

pub fn switcher_groups(entries: &[SwitcherEntry], opts: SwitcherOpts<'_>) -> Vec<SwitcherGroup> {
    let tokens: Vec<String> = opts
        .query
        .trim()
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    // Current first, then most recently visited; never visited last.
    let rank = |k: &str| -> f64 {
        if Some(k) == opts.current_key {
            return -1.0;
        }
        opts.mru
            .iter()
            .position(|m| m == k)
            .map_or(f64::INFINITY, |i| i as f64)
    };
    let row = |e: &SwitcherEntry, score: f64, hits: SwitcherHits| SwitcherRow {
        entry: e.clone(),
        current: Some(e.key.as_str()) == opts.current_key,
        score,
        hits,
    };

    if tokens.is_empty() {
        let mut recent: Vec<&SwitcherEntry> = entries
            .iter()
            .filter(|e| rank(&e.key).is_finite())
            .collect();
        recent.sort_by(|a, b| rank(&a.key).total_cmp(&rank(&b.key)));
        recent.truncate(opts.recent_count + usize::from(opts.current_key.is_some()));
        let rest: Vec<&SwitcherEntry> = entries
            .iter()
            .filter(|e| !recent.iter().any(|r| std::ptr::eq(*r, *e)))
            .collect();
        if entries.len() <= FEW_WORKTREES {
            return vec![SwitcherGroup {
                label: None,
                host: None,
                project: false,
                rows: recent
                    .iter()
                    .chain(&rest)
                    .map(|e| row(e, 0.0, SwitcherHits::default()))
                    .collect(),
            }];
        }
        let mut groups = Vec::new();
        if !recent.is_empty() {
            groups.push(SwitcherGroup {
                label: Some("Recent".into()),
                host: None,
                project: false,
                rows: recent
                    .iter()
                    .map(|e| row(e, 0.0, SwitcherHits::default()))
                    .collect(),
            });
        }
        for list in by_project(rest, |e| e) {
            groups.push(SwitcherGroup {
                label: Some(list[0].project.clone()),
                host: Some(list[0].host.clone()),
                project: true,
                rows: list
                    .iter()
                    .map(|e| row(e, 0.0, SwitcherHits::default()))
                    .collect(),
            });
        }
        return groups;
    }

    let q = tokens.join(" ");
    let mut rows: Vec<SwitcherRow> = Vec::new();
    for e in entries {
        let dir = basename(&e.path);
        let Some((base, hits)) = match_fields(
            &tokens,
            &[&e.name, &e.project, e.task.as_deref().unwrap_or(""), dir],
        ) else {
            continue;
        };
        let name = e.name.to_lowercase();
        let short = short_name(&e.name).to_lowercase();
        let mut score = base;
        if name == q || short == q || dir.to_lowercase() == q {
            score += 20.0;
        } else if short.starts_with(&q) || name.starts_with(&q) {
            score += 6.0;
        } else if e.project.to_lowercase() == q {
            score += 4.0;
        }
        let r = rank(&e.key);
        // Recency nudges near-ties; the current worktree gets none (you're
        // there).
        if r >= 0.0 && r.is_finite() {
            score += (2.0 - r * 0.25).max(0.0);
        }
        let mut hits = hits.into_iter();
        let hits = SwitcherHits {
            name: hits.next().unwrap_or_default(),
            project: hits.next().unwrap_or_default(),
            task: hits.next().unwrap_or_default(),
        };
        rows.push(row(e, score, hits));
    }
    rows.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(rank(&a.entry.key).total_cmp(&rank(&b.entry.key)))
    });
    let mut projects = by_project(rows.iter().collect(), |r| &r.entry);
    if projects.len() > 1 && projects.iter().filter(|l| l.len() > 1).count() > 1 {
        projects.sort_by(|a, b| b[0].score.total_cmp(&a[0].score));
        return projects
            .into_iter()
            .map(|list| SwitcherGroup {
                label: Some(list[0].entry.project.clone()),
                host: Some(list[0].entry.host.clone()),
                project: true,
                rows: list.into_iter().cloned().collect(),
            })
            .collect();
    }
    vec![SwitcherGroup {
        label: None,
        host: None,
        project: false,
        rows,
    }]
}

/// Group by host + repo, keeping first-seen order.
fn by_project<T>(list: Vec<&T>, entry: impl Fn(&T) -> &SwitcherEntry) -> Vec<Vec<&T>> {
    let mut groups: Vec<(String, Vec<&T>)> = Vec::new();
    for item in list {
        let e = entry(item);
        let k = format!("{}\u{0}{}", e.host_id, e.repo);
        match groups.iter_mut().find(|(g, _)| *g == k) {
            Some((_, v)) => v.push(item),
            None => groups.push((k, vec![item])),
        }
    }
    groups.into_iter().map(|(_, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> SwitcherEntry {
        SwitcherEntry {
            key: format!("local\u{0}/wt/{name}"),
            host_id: "local".into(),
            repo: "civet".into(),
            name: name.into(),
            path: format!("/wt/{}", name.rsplit('/').next().unwrap()),
            project: "civet".into(),
            host: "This Mac".into(),
            local: true,
            task: None,
        }
    }

    fn opts<'a>(query: &'a str, mru: &'a [String], current: Option<&'a str>) -> SwitcherOpts<'a> {
        SwitcherOpts {
            query,
            mru,
            current_key: current,
            recent_count: 5,
        }
    }

    fn keys(gs: &[SwitcherGroup]) -> Vec<(Option<String>, Vec<String>)> {
        gs.iter()
            .map(|g| {
                (
                    g.label.clone(),
                    g.rows.iter().map(|r| r.entry.name.clone()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn lists_current_then_recent_then_the_rest_flat_when_there_are_few() {
        let (a, b, c) = (
            entry("main"),
            entry("desktop/codex-tabs"),
            entry("fix-upload"),
        );
        let mru = [c.key.clone(), b.key.clone()];
        let gs = switcher_groups(&[a, b, c.clone()], opts("", &mru, Some(&c.key)));
        assert_eq!(
            keys(&gs),
            [(
                None,
                vec![
                    "fix-upload".to_owned(),
                    "desktop/codex-tabs".to_owned(),
                    "main".to_owned()
                ]
            )]
        );
        let current: Vec<bool> = gs[0].rows.iter().map(|r| r.current).collect();
        assert_eq!(current, [true, false, false]);
    }

    #[test]
    fn groups_the_rest_by_project_when_there_are_many() {
        let many: Vec<SwitcherEntry> = (0..FEW_WORKTREES)
            .map(|i| entry(&format!("b{i}")))
            .collect();
        let other = SwitcherEntry {
            key: "h\u{0}/x".into(),
            host_id: "h".into(),
            repo: "api".into(),
            project: "api".into(),
            host: "devbox".into(),
            local: false,
            ..entry("x")
        };
        let mut all = many.clone();
        all.push(other);
        let mru = ["h\u{0}/x".to_owned(), many[3].key.clone()];
        let gs = switcher_groups(
            &all,
            SwitcherOpts {
                recent_count: 1,
                ..opts("", &mru, Some("h\u{0}/x"))
            },
        );
        let shape: Vec<_> = gs
            .iter()
            .map(|g| (g.label.clone(), g.host.clone(), g.rows.len()))
            .collect();
        assert_eq!(
            shape,
            [
                (Some("Recent".to_owned()), None, 2),
                (
                    Some("civet".to_owned()),
                    Some("This Mac".to_owned()),
                    FEW_WORKTREES - 1
                )
            ]
        );
        let recent: Vec<&str> = gs[0].rows.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(recent, ["x", "b3"]);
    }

    #[test]
    fn matches_name_project_task_and_directory() {
        let t = SwitcherEntry {
            task: Some("Fix the PDF export".into()),
            ..entry("feat/a")
        };
        let d = SwitcherEntry {
            path: "/wt/pdf-dir".into(),
            ..entry("feat/b")
        };
        let gs = switcher_groups(&[t, d, entry("other")], opts("pdf", &[], None));
        let mut names: Vec<&str> = gs[0].rows.iter().map(|r| r.entry.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["feat/a", "feat/b"]);
        let a = gs[0]
            .rows
            .iter()
            .find(|r| r.entry.name == "feat/a")
            .unwrap();
        assert_eq!(a.hits.task.len(), 3);
    }

    #[test]
    fn ranks_an_exact_name_first_then_recency_on_ties() {
        let exact = entry("team/tabs");
        let fuzzy_hit = entry("tab-strip");
        let fuzzy_old = entry("tabular");
        let mru = [fuzzy_hit.key.clone()];
        let gs = switcher_groups(&[fuzzy_old, fuzzy_hit, exact], opts("tabs", &mru, None));
        assert_eq!(gs[0].rows[0].entry.name, "team/tabs");
        let mru = [entry("b-x").key];
        let tie = switcher_groups(&[entry("a-x"), entry("b-x")], opts("x", &mru, None));
        let names: Vec<&str> = tie[0].rows.iter().map(|r| r.entry.name.as_str()).collect();
        assert_eq!(names, ["b-x", "a-x"]);
    }

    #[test]
    fn groups_by_project_only_when_several_projects_have_several_hits() {
        let api = |n: &str| SwitcherEntry {
            key: format!("local\u{0}/api/{n}"),
            repo: "api".into(),
            project: "api".into(),
            ..entry(n)
        };
        let one = switcher_groups(&[entry("fix-a"), api("fix-b")], opts("fix", &[], None));
        assert_eq!(
            one.iter().map(|g| g.label.clone()).collect::<Vec<_>>(),
            [None]
        );
        let two = switcher_groups(
            &[entry("fix-a"), entry("fix-c"), api("fix-b"), api("fix-d")],
            opts("fix", &[], None),
        );
        let mut labels: Vec<String> = two.iter().filter_map(|g| g.label.clone()).collect();
        labels.sort();
        assert_eq!(labels, ["api", "civet"]);
        assert!(two.iter().all(|g| g.project));
    }

    #[test]
    fn every_token_must_match_some_field() {
        let gs = switcher_groups(&[entry("fix-a")], opts("fix zzz", &[], None));
        assert!(gs[0].rows.is_empty());
        let gs = switcher_groups(&[entry("fix-a")], opts("FIX civet", &[], None));
        assert_eq!(gs[0].rows.len(), 1);
        assert_eq!(gs[0].rows[0].hits.project, [0, 1, 2, 3, 4]);
    }
}
