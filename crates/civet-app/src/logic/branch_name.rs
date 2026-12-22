//! Branch names for new worktrees: past the taken ones, and valid to git.
//! The names nobody typed come from `civet_proto::worktree_name`.

use std::collections::HashSet;

/// `stem`, else `stem-2`, `stem-3`… : the first that `taken` lacks.
pub fn free_branch(stem: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(stem) {
        return stem.to_owned();
    }
    (2..)
        .map(|n| format!("{stem}-{n}"))
        .find(|name| !taken.contains(name))
        .unwrap_or_default()
}

/// NewWorktreeDialog.tsx `branchNameError`: a git-ish branch name check (a
/// subset of `git check-ref-format`).
pub fn branch_name_error(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("Name is required");
    }
    if name.chars().any(char::is_whitespace) {
        return Some("No spaces");
    }
    let bad = name.starts_with(['/', '.', '-'])
        || name.ends_with(['/', '.'])
        || name.contains("..")
        || name.contains(['~', '^', ':', '?', '*', '[', '\\'])
        || name.contains("@{")
        || name.ends_with(".lock");
    bad.then_some("Not a valid branch name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_branch_names_like_git() {
        assert_eq!(branch_name_error(""), Some("Name is required"));
        assert_eq!(branch_name_error("  "), Some("Name is required"));
        assert_eq!(branch_name_error("a b"), Some("No spaces"));
        for bad in [
            "/a", ".a", "-a", "a/", "a.", "a..b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\\b",
            "a@{1}", "a.lock",
        ] {
            assert_eq!(
                branch_name_error(bad),
                Some("Not a valid branch name"),
                "{bad}"
            );
        }
        for good in ["main", "NO-TICKET/sidebar-polish", "feat/a.b", "a-2", "a@b"] {
            assert_eq!(branch_name_error(good), None, "{good}");
        }
    }

    #[test]
    fn suffixes_a_taken_name() {
        let set = |names: &[&str]| names.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(free_branch("a", &set(&[])), "a");
        assert_eq!(free_branch("a", &set(&["a"])), "a-2");
        assert_eq!(free_branch("a", &set(&["a", "a-2"])), "a-3");
        assert_eq!(free_branch("a", &set(&["a", "a-3"])), "a-2");
    }
}
