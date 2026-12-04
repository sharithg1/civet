//! Folder path completion for the Add project dialog
//! (lib/folder-complete.ts): which host directory to list for what the user
//! typed, and which of its subdirectories match.

use civet_proto::HostDir;

/// Oldest civetd with `ListDirs`.
pub use civet_proto::LIST_DIRS_MIN_DAEMON_VERSION;

/// What to list for a typed path: `dir` on the host, filtered by `prefix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderQuery {
    /// Directory to list, as typed (`~/src/`, `/`, `~`).
    pub dir: String,
    /// The partial last segment.
    pub prefix: String,
}

/// Splits a typed path at its last `/`: `~/src/ci` lists `~/src/` for `ci`.
/// `~` alone lists the home directory. None for an empty or relative path
/// (the daemon would resolve a relative one against its own cwd on submit).
pub fn folder_query(input: &str) -> Option<FolderQuery> {
    if input == "~" {
        return Some(FolderQuery {
            dir: "~".into(),
            prefix: String::new(),
        });
    }
    if !input.starts_with('/') && !input.starts_with("~/") {
        return None;
    }
    let slash = input.rfind('/').map_or(0, |i| i + 1);
    Some(FolderQuery {
        dir: input[..slash].to_owned(),
        prefix: input[slash..].to_owned(),
    })
}

/// Subdirectories starting with `prefix` (case-insensitive), exact-case
/// matches first; hidden ones only once the prefix starts with a dot.
pub fn match_folders<'a>(dirs: &'a [HostDir], prefix: &str) -> Vec<&'a HostDir> {
    let lower = prefix.to_lowercase();
    let hidden = prefix.starts_with('.');
    let mut out: Vec<&HostDir> = dirs
        .iter()
        .filter(|d| {
            (hidden || !d.name.starts_with('.')) && d.name.to_lowercase().starts_with(&lower)
        })
        .collect();
    // Stable, as Array.prototype.sort.
    out.sort_by_key(|d| !d.name.starts_with(prefix));
    out
}

/// The path a picked folder completes to; the trailing `/` lists its
/// children next.
pub fn complete_folder(q: &FolderQuery, name: &str) -> String {
    let dir = if q.dir == "~" { "~/" } else { &q.dir };
    format!("{dir}{name}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> Vec<HostDir> {
        [
            (".config", false),
            ("Civet", false),
            ("civet", true),
            ("civet-worktrees", false),
            ("orca", true),
        ]
        .into_iter()
        .map(|(name, git_repo)| HostDir {
            name: name.into(),
            git_repo,
        })
        .collect()
    }

    fn q(dir: &str, prefix: &str) -> Option<FolderQuery> {
        Some(FolderQuery {
            dir: dir.into(),
            prefix: prefix.into(),
        })
    }

    #[test]
    fn lists_the_directory_before_the_last_slash() {
        assert_eq!(folder_query("~/src/ci"), q("~/src/", "ci"));
        assert_eq!(folder_query("~/src/"), q("~/src/", ""));
        assert_eq!(folder_query("/"), q("/", ""));
        assert_eq!(folder_query("/ho"), q("/", "ho"));
        assert_eq!(folder_query("~/"), q("~/", ""));
        assert_eq!(folder_query("~"), q("~", ""));
    }

    #[test]
    fn skips_empty_and_relative_paths() {
        assert_eq!(folder_query(""), None);
        assert_eq!(folder_query("src/civet"), None);
        assert_eq!(folder_query("~user/x"), None);
    }

    #[test]
    fn matches_by_prefix_ignoring_case_exact_case_first_hidden_only_for_a_dot() {
        let dirs = dirs();
        let names = |p: &str| -> Vec<String> {
            match_folders(&dirs, p)
                .iter()
                .map(|d| d.name.clone())
                .collect()
        };
        assert_eq!(names("ci"), ["civet", "civet-worktrees", "Civet"]);
        assert_eq!(names(""), ["Civet", "civet", "civet-worktrees", "orca"]);
        assert_eq!(names("."), [".config"]);
        assert!(names("x").is_empty());
    }

    #[test]
    fn appends_the_name_and_a_slash_so_its_subfolders_list_next() {
        let q = |d: &str, p: &str| FolderQuery {
            dir: d.into(),
            prefix: p.into(),
        };
        assert_eq!(complete_folder(&q("~/src/", "ci"), "civet"), "~/src/civet/");
        assert_eq!(complete_folder(&q("~", ""), "src"), "~/src/");
        assert_eq!(complete_folder(&q("/", "h"), "home"), "/home/");
    }
}
