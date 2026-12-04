//! Branch names made from a task, so "New worktree" needs only the task
//! (lib/branch-name.ts): the same slug `civet handoff` makes from its title
//! (civetd `handoff::slug`). civetd's is behind its `server` feature and
//! returns `handoff` for an empty slug, so it is not reused here.

use std::collections::HashSet;

/// Longest generated branch name (handoff's `MAX_SLUG`).
pub const MAX_SLUG: usize = 48;

/// A task's branch name: lowercase ASCII words joined by `-`, whole words up
/// to [`MAX_SLUG`] characters; empty when the task has no ASCII word.
pub fn branch_slug(task: &str) -> String {
    let mut out = String::new();
    for raw in task
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let word = raw.to_ascii_lowercase();
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + word.len() > MAX_SLUG {
            if out.is_empty() {
                out = word[..MAX_SLUG].to_owned();
            }
            break;
        }
        if sep == 1 {
            out.push('-');
        }
        out.push_str(&word);
    }
    out
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_slug_civet_handoff_makes() {
        assert_eq!(
            branch_slug("Fix the flaky `ports` test!"),
            "fix-the-flaky-ports-test"
        );
        assert_eq!(branch_slug("Bump tokio → 1.54"), "bump-tokio-1-54");
        assert_eq!(branch_slug("日本語"), "");
        assert_eq!(branch_slug("  "), "");
    }

    #[test]
    fn keeps_whole_words_up_to_48_characters() {
        let long = branch_slug(&"word ".repeat(30));
        assert!(long.len() <= MAX_SLUG);
        assert!(long.ends_with("word"));
        assert_eq!(branch_slug(&"x".repeat(80)).len(), MAX_SLUG);
    }

    #[test]
    fn mixes_scripts_and_cases() {
        assert_eq!(branch_slug("Écrire le README"), "crire-le-readme");
        assert_eq!(branch_slug("CamelCase_and-dashes"), "camelcase-and-dashes");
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
