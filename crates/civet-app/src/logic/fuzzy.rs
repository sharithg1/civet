//! Quick-open matching for the Files tab (lib/fuzzy.ts): the query's
//! characters must appear in the path in order (case-insensitive). Matches
//! score higher when they are consecutive, start a path segment or word, or
//! fall in the file name.
//!
//! Positions are char indexes into the path (the TS counts UTF-16 units;
//! the same for the ASCII paths it is tested with).

/// A path that matched, its score and the matched char indexes.
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyMatch {
    pub path: String,
    pub score: f64,
    pub positions: Vec<usize>,
}

fn word_start(c: char) -> bool {
    matches!(c, '/' | '.' | '_' | '-') || c.is_whitespace()
}

/// Lowercases one char as JS `toLowerCase` does for one code unit (kept to
/// one char, so indexes line up with the path's).
fn lower(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// The best match of `query` in `path`, or None. Spaces in the query are
/// ignored.
pub fn fuzzy_match(query: &str, path: &str) -> Option<FuzzyMatch> {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(lower)
        .collect();
    if q.is_empty() {
        return Some(FuzzyMatch {
            path: path.to_owned(),
            score: 0.0,
            positions: Vec::new(),
        });
    }
    let chars: Vec<char> = path.chars().collect();
    let p: Vec<char> = chars.iter().copied().map(lower).collect();
    let base = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
    // Greedy from the right end of the path: prefer matches in the file name.
    let mut positions = Vec::with_capacity(q.len());
    let mut qi = q.len();
    for i in (0..p.len()).rev() {
        if qi == 0 {
            break;
        }
        if p[i] == q[qi - 1] {
            positions.push(i);
            qi -= 1;
        }
    }
    if qi > 0 {
        return None;
    }
    positions.reverse();
    let mut score = 0.0;
    for (k, &i) in positions.iter().enumerate() {
        score += 1.0;
        if k > 0 && positions[k - 1] + 1 == i {
            score += 4.0;
        }
        if i == 0 || word_start(chars[i - 1]) {
            score += 3.0;
        }
        if i >= base {
            score += 2.0;
        }
    }
    // Shorter paths win ties.
    score -= chars.len() as f64 / 100.0;
    Some(FuzzyMatch {
        path: path.to_owned(),
        score,
        positions,
    })
}

/// The quick-open list's default cap.
pub const FUZZY_LIMIT: usize = 200;

/// The `limit` best matches, best first (ties by path).
pub fn fuzzy_filter<S: AsRef<str>>(query: &str, paths: &[S], limit: usize) -> Vec<FuzzyMatch> {
    let mut out: Vec<FuzzyMatch> = paths
        .iter()
        .filter_map(|p| fuzzy_match(query, p.as_ref()))
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_every_character_in_order() {
        assert_eq!(
            fuzzy_match("ctl", "src/control.rs").unwrap().positions,
            [4, 7, 10]
        );
        assert_eq!(fuzzy_match("xyz", "src/control.rs"), None);
        assert_eq!(fuzzy_match("lc", "cl"), None);
    }

    #[test]
    fn ignores_case_and_spaces_an_empty_query_matches_everything() {
        assert!(fuzzy_match("READ me", "README.md").is_some());
        assert_eq!(
            fuzzy_match("", "a/b"),
            Some(FuzzyMatch {
                path: "a/b".into(),
                score: 0.0,
                positions: vec![]
            })
        );
    }

    #[test]
    fn ranks_file_name_and_consecutive_matches_first() {
        let paths = [
            "crates/civet-proto/src/frame.rs",
            "docs/frontend/README.md",
            "src/main.rs",
        ];
        let got: Vec<String> = fuzzy_filter("frame", &paths, FUZZY_LIMIT)
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert_eq!(
            got,
            ["crates/civet-proto/src/frame.rs", "docs/frontend/README.md"]
        );
        let mut more = paths.to_vec();
        more.push("crates/domain/x.rs");
        assert_eq!(
            fuzzy_filter("main", &more, FUZZY_LIMIT)[0].path,
            "src/main.rs"
        );
    }

    #[test]
    fn caps_the_result_count() {
        let paths: Vec<String> = (0..50).map(|i| format!("f{i}.ts")).collect();
        assert_eq!(fuzzy_filter("f", &paths, 10).len(), 10);
    }

    #[test]
    fn positions_are_char_indexes() {
        let m = fuzzy_match("é", "dé/é.rs").unwrap();
        assert_eq!(m.positions, [3]);
    }
}
