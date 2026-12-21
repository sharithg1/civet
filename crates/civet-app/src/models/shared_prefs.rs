//! A dev build sharing the installed app's daemons
//! ([`crate::client::SharedDaemons`]) starts out with the installed app's
//! thread metadata, so its threads view matches on first launch: pins (and
//! their order), archive, snoozes, Task / Ask kinds, names and the activity
//! that orders the list, plus the archived worktrees and hidden projects
//! that settle threads.
//!
//! The copy happens once ([`import_once`]): at the first start that shares
//! daemons, the installed app's `desktop/prefs.json` is read (never written)
//! and those fields are copied into the dev build's own prefs
//! (`~/.civet-dev/desktop`), which then record
//! [`PrefValues::imported_shared_thread_meta`]. From then on the two apps
//! keep separate thread metadata: a pin or archive made in either stays in
//! that app. Everything else (theme, layout, commands, saved hosts) was
//! always the dev build's own.

use std::path::Path;

use gpui::{App, Entity};
use serde_json::Value;

use super::prefs::{PREFS_FILE, PrefValues, Prefs};

/// Copies the thread-view fields of `src` (the installed app's prefs) into
/// `dst`.
pub fn mirror_thread_meta(dst: &mut PrefValues, src: &PrefValues) {
    dst.pinned_threads.clone_from(&src.pinned_threads);
    dst.archived_threads.clone_from(&src.archived_threads);
    dst.snoozed_threads.clone_from(&src.snoozed_threads);
    dst.thread_kinds.clone_from(&src.thread_kinds);
    dst.thread_titles.clone_from(&src.thread_titles);
    dst.thread_activity.clone_from(&src.thread_activity);
    dst.archived_worktrees.clone_from(&src.archived_worktrees);
    dst.hidden_repos.clone_from(&src.hidden_repos);
}

/// Reads (only reads) a prefs file; None when it is missing, unreadable or
/// not a JSON object (which [`PrefValues::from_json`] would turn into the
/// defaults, and so empty every copied field).
pub fn read_prefs(path: &Path) -> Option<PrefValues> {
    let raw = std::fs::read_to_string(path).ok()?;
    matches!(serde_json::from_str::<Value>(&raw), Ok(Value::Object(_)))
        .then(|| PrefValues::from_json(&raw))
}

/// The import itself: unless `dst` has already imported, copies the thread
/// metadata of `installed` (if any) and marks the import done.
///
/// It is marked done even when the installed app's prefs are missing or
/// unreadable: there is nothing to copy then, and a later attempt would
/// overwrite whatever the dev build did in the meantime, the loss this
/// one-time copy exists to prevent. Returns whether it ran.
pub fn import_into(dst: &mut PrefValues, installed: Option<&PrefValues>) -> bool {
    if dst.imported_shared_thread_meta {
        return false;
    }
    if let Some(src) = installed {
        mirror_thread_meta(dst, src);
    }
    dst.imported_shared_thread_meta = true;
    true
}

/// Copies the thread metadata of `<desktop_dir>/prefs.json` (the installed
/// app's) into `prefs` once, the first time a dev build shares its daemons
/// ([`import_into`]); later starts do nothing.
pub fn import_once(prefs: &Entity<Prefs>, desktop_dir: &Path, cx: &mut App) {
    if prefs.read(cx).get().imported_shared_thread_meta {
        return;
    }
    let path = desktop_dir.join(PREFS_FILE);
    let installed = read_prefs(&path);
    tracing::info!(
        file = %path.display(),
        found = installed.is_some(),
        "copying the installed app's thread metadata (once)"
    );
    prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            import_into(v, installed.as_ref());
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::threads::ThreadKind;
    use gpui::TestAppContext;

    fn installed() -> PrefValues {
        PrefValues {
            pinned_threads: vec!["thread:a".into(), "thread:b".into()],
            archived_threads: [("thread:c".into(), 5)].into(),
            snoozed_threads: [("thread:d".into(), 9)].into(),
            thread_kinds: [("thread:e".into(), ThreadKind::Ask)].into(),
            thread_titles: [("thread:a".into(), "Renamed".into())].into(),
            thread_activity: [("thread:b".into(), 7)].into(),
            archived_worktrees: [("local\0/wt".into(), true)].into(),
            hidden_repos: [("local\0r".into(), true)].into(),
            theme: "installed-theme".into(),
            sidebar_width: 333.,
            ..PrefValues::default()
        }
    }

    #[test]
    fn mirrors_only_the_thread_metadata() {
        let src = installed();
        let mut dst = PrefValues {
            theme: "dev-theme".into(),
            pinned_threads: vec!["thread:dev-only".into()],
            ..PrefValues::default()
        };
        mirror_thread_meta(&mut dst, &src);
        assert_eq!(dst.pinned_threads, src.pinned_threads, "order kept");
        assert_eq!(dst.archived_threads, src.archived_threads);
        assert_eq!(dst.snoozed_threads, src.snoozed_threads);
        assert_eq!(dst.thread_kinds, src.thread_kinds);
        assert_eq!(dst.thread_titles, src.thread_titles);
        assert_eq!(dst.thread_activity, src.thread_activity);
        assert_eq!(dst.archived_worktrees, src.archived_worktrees);
        assert_eq!(dst.hidden_repos, src.hidden_repos);
        assert_eq!(dst.theme, "dev-theme", "the rest stays the dev build's");
        assert_eq!(dst.sidebar_width, PrefValues::default().sidebar_width);
    }

    #[test]
    fn imports_at_most_once_even_without_installed_prefs() {
        let mut dst = PrefValues {
            pinned_threads: vec!["thread:dev-only".into()],
            ..PrefValues::default()
        };
        assert!(import_into(&mut dst, None), "nothing to copy");
        assert!(dst.imported_shared_thread_meta, "but marked done");
        assert_eq!(dst.pinned_threads, vec!["thread:dev-only".to_string()]);
        assert!(!import_into(&mut dst, Some(&installed())), "never again");
        assert_eq!(dst.pinned_threads, vec!["thread:dev-only".to_string()]);
    }

    #[test]
    fn old_prefs_files_have_not_imported_and_reset_keeps_the_mark() {
        let old = PrefValues::from_json(r#"{"theme":"x","pinnedThreads":["t"]}"#);
        assert!(!old.imported_shared_thread_meta);
        let done = PrefValues {
            imported_shared_thread_meta: true,
            ..PrefValues::default()
        };
        let back = PrefValues::from_json(&done.to_json());
        assert!(back.imported_shared_thread_meta, "saved");
        assert!(done.reset().imported_shared_thread_meta, "kept by reset");
    }

    #[test]
    fn ignores_a_broken_installed_prefs_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PREFS_FILE);
        assert!(read_prefs(&file).is_none(), "missing");
        std::fs::write(&file, "{ not json").unwrap();
        assert!(read_prefs(&file).is_none(), "broken");
        std::fs::write(&file, installed().to_json()).unwrap();
        assert_eq!(read_prefs(&file), Some(installed()));
    }

    /// The first start copies the installed prefs (a temp file here) without
    /// writing them; a later change to them is not picked up, and a second
    /// start (prefs reloaded from the dev build's own temp dir) does not
    /// copy them over what the dev build changed since.
    #[gpui::test]
    fn copies_the_installed_thread_metadata_once(cx: &mut TestAppContext) {
        let installed_dir = tempfile::tempdir().unwrap();
        let installed_file = installed_dir.path().join(PREFS_FILE);
        let first = installed().to_json();
        std::fs::write(&installed_file, &first).unwrap();
        let dev_dir = tempfile::tempdir().unwrap();

        // First start: imports.
        let prefs = cx.update(|cx| Prefs::new_entity(dev_dir.path(), cx));
        cx.update(|cx| import_once(&prefs, installed_dir.path(), cx));
        prefs.read_with(cx, |p, _| {
            assert!(p.get().imported_shared_thread_meta);
            assert_eq!(p.get().pinned_threads, installed().pinned_threads);
            assert_eq!(p.get().archived_threads, installed().archived_threads);
            assert_eq!(p.get().theme, PrefValues::default().theme);
        });
        assert_eq!(
            std::fs::read_to_string(&installed_file).unwrap(),
            first,
            "only read"
        );

        // The installed app unpins one and archives another: not followed.
        let mut next = installed();
        next.pinned_threads = vec!["thread:b".into()];
        next.archived_threads.insert("thread:a".into(), 11);
        std::fs::write(&installed_file, next.to_json()).unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.get().pinned_threads, installed().pinned_threads);
            assert!(!p.get().archived_threads.contains_key("thread:a"));
        });

        // The dev build archives a thread of its own, saves, and quits.
        prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.archived_threads.insert("thread:dev".into(), 42);
            });
            p.flush();
        });

        // Second start: nothing is copied over the dev build's change.
        let again = cx.update(|cx| Prefs::new_entity(dev_dir.path(), cx));
        again.read_with(cx, |p, _| assert!(p.get().imported_shared_thread_meta));
        cx.update(|cx| import_once(&again, installed_dir.path(), cx));
        again.read_with(cx, |p, _| {
            assert!(p.get().archived_threads.contains_key("thread:dev"));
            assert!(!p.get().archived_threads.contains_key("thread:a"));
            assert_eq!(p.get().pinned_threads, installed().pinned_threads);
        });
    }
}
