//! The threads view's project picker (the selector under Search): which
//! projects it lists, in what order and under which headers. The view
//! (`views::sidebar::project_picker`) only renders it.
//!
//! Empty query: "All projects", then, once there are more projects than
//! [`FEW_PROJECTS`], up to `recent` "Recent" ones (by their newest
//! thread), then the rest as "Projects" in sidebar order; "Add project…"
//! last. A query: fuzzy matches on the name and the host, best first,
//! recency breaking ties, then "Add project…".

use super::worktree_view::match_fields;

/// What kind of project a choice is (its tile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    Git,
    Folder,
    /// A floating workspace.
    Workspace,
}

/// A project the picker can offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChoice {
    pub host_id: String,
    pub repo: String,
    pub name: String,
    /// The host's label ("This Mac", an ssh destination).
    pub host: String,
    pub kind: ChoiceKind,
    /// Its newest thread's activity (ms since the epoch), 0 for none.
    pub last: u64,
}

/// A selectable row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRow {
    /// Clears the filter.
    All,
    /// A project, with the matched char indexes of its name.
    Project(ProjectChoice, Vec<usize>),
    AddProject,
}

/// A run of rows under an optional header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerSection {
    pub label: Option<&'static str>,
    pub rows: Vec<PickerRow>,
}

/// Up to this many projects, the empty-query list has no "Recent" section.
pub const FEW_PROJECTS: usize = 6;

/// The sections for `query` over `choices` (in sidebar order).
pub fn picker_sections(
    choices: &[ProjectChoice],
    query: &str,
    recent: usize,
) -> Vec<PickerSection> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    let add = PickerSection {
        label: None,
        rows: vec![PickerRow::AddProject],
    };
    if !tokens.is_empty() {
        let mut hits: Vec<(f64, &ProjectChoice, Vec<usize>)> = choices
            .iter()
            .filter_map(|c| {
                let m = match_fields(&tokens, &[&c.name, &c.host])?;
                Some((m.score, c, m.hits.into_iter().next().unwrap_or_default()))
            })
            .collect();
        // Stable: equal scores and stamps keep the sidebar order.
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.last.cmp(&a.1.last)));
        let rows: Vec<PickerRow> = hits
            .into_iter()
            .map(|(_, c, idxs)| PickerRow::Project(c.clone(), idxs))
            .collect();
        let mut out = Vec::new();
        if !rows.is_empty() {
            out.push(PickerSection { label: None, rows });
        }
        out.push(add);
        return out;
    }
    let mut out = vec![PickerSection {
        label: None,
        rows: vec![PickerRow::All],
    }];
    let mut rest: Vec<&ProjectChoice> = choices.iter().collect();
    if choices.len() > FEW_PROJECTS && recent > 0 {
        let mut by_last: Vec<&ProjectChoice> = choices.iter().filter(|c| c.last > 0).collect();
        by_last.sort_by_key(|c| std::cmp::Reverse(c.last));
        by_last.truncate(recent);
        if !by_last.is_empty() {
            rest.retain(|c| !by_last.contains(c));
            out.push(PickerSection {
                label: Some("Recent"),
                rows: by_last
                    .into_iter()
                    .map(|c| PickerRow::Project(c.clone(), Vec::new()))
                    .collect(),
            });
        }
    }
    if !rest.is_empty() {
        out.push(PickerSection {
            label: Some("Projects"),
            rows: rest
                .into_iter()
                .map(|c| PickerRow::Project(c.clone(), Vec::new()))
                .collect(),
        });
    }
    out.push(add);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(repo: &str, host: &str, last: u64) -> ProjectChoice {
        ProjectChoice {
            host_id: host.to_lowercase(),
            repo: repo.into(),
            name: repo.into(),
            host: host.into(),
            kind: ChoiceKind::Git,
            last,
        }
    }

    fn names(sections: &[PickerSection]) -> Vec<(Option<&'static str>, Vec<String>)> {
        sections
            .iter()
            .map(|s| {
                let rows = s
                    .rows
                    .iter()
                    .map(|r| match r {
                        PickerRow::All => "*all".to_owned(),
                        PickerRow::AddProject => "*add".to_owned(),
                        PickerRow::Project(c, _) => format!("{}@{}", c.name, c.host_id),
                    })
                    .collect();
                (s.label, rows)
            })
            .collect()
    }

    #[test]
    fn a_few_projects_are_one_list_in_sidebar_order() {
        let cs = [choice("b", "Mac", 0), choice("a", "Mac", 9)];
        assert_eq!(
            names(&picker_sections(&cs, "", 5)),
            [
                (None, vec!["*all".to_owned()]),
                (Some("Projects"), vec!["b@mac".into(), "a@mac".into()]),
                (None, vec!["*add".into()]),
            ]
        );
    }

    #[test]
    fn many_projects_lead_with_the_recent_ones() {
        let mut cs: Vec<ProjectChoice> =
            (0..8).map(|i| choice(&format!("p{i}"), "Mac", 0)).collect();
        cs[5].last = 30;
        cs[2].last = 50;
        cs[7].last = 10;
        let s = picker_sections(&cs, "", 2);
        assert_eq!(s[1].label, Some("Recent"));
        assert_eq!(names(&s)[1].1, ["p2@mac", "p5@mac"], "newest first, capped");
        assert_eq!(s[2].label, Some("Projects"));
        assert_eq!(names(&s)[2].1.len(), 6, "the rest, without the recent ones");
        assert!(names(&s)[2].1.contains(&"p7@mac".to_owned()));
        // Nothing has threads yet: no Recent header.
        for c in &mut cs {
            c.last = 0;
        }
        let s = picker_sections(&cs, "", 2);
        assert_eq!(s[1].label, Some("Projects"));
    }

    #[test]
    fn a_query_matches_name_and_host() {
        let cs = [
            choice("videa-ai-ui", "dev-arm", 1),
            choice("civet", "Mac", 0),
            choice("videa-ai-ui", "Mac", 5),
        ];
        let s = picker_sections(&cs, "videa", 5);
        assert_eq!(
            names(&s)[0].1,
            ["videa-ai-ui@mac", "videa-ai-ui@dev-arm"],
            "same score: the newer first"
        );
        assert!(!names(&s)[0].1.contains(&"*all".to_owned()));
        let PickerRow::Project(_, idxs) = &s[0].rows[0] else {
            panic!("a project row")
        };
        assert_eq!(idxs, &[0, 1, 2, 3, 4]);
        // The host narrows it.
        assert_eq!(
            names(&picker_sections(&cs, "videa dev", 5))[0].1,
            ["videa-ai-ui@dev-arm"]
        );
        // No match: only Add project.
        assert_eq!(
            names(&picker_sections(&cs, "zzz", 5)),
            [(None, vec!["*add".to_owned()])]
        );
    }
}
