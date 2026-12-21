//! A dev build sharing the installed app's daemons
//! ([`crate::client::SharedDaemons`]) follows the installed app's thread
//! metadata, so its threads view matches: pins (and their order), archive,
//! snoozes, Task / Ask kinds, names and the activity that orders the list,
//! plus the archived worktrees and hidden projects that settle threads.
//!
//! It reads the installed app's `desktop/prefs.json` (never writes it) at
//! start and whenever the file changes ([`POLL`]), and copies those fields
//! into its own prefs (`~/.civet-dev/desktop`). The installed app is the
//! source of truth: a pin or archive made in the dev build lasts until the
//! installed app next saves its prefs. Everything else (theme, layout,
//! commands, saved hosts) stays the dev build's own.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{App, Entity};

use super::prefs::{PREFS_FILE, PrefValues, Prefs};

/// How often the installed app's prefs file is checked for a change.
pub const POLL: Duration = Duration::from_secs(2);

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

/// The file's modification time and length, None when it is missing.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Reads (only reads) a prefs file; None when it is missing or unreadable.
pub fn read_prefs(path: &Path) -> Option<PrefValues> {
    std::fs::read_to_string(path)
        .ok()
        .map(|raw| PrefValues::from_json(&raw))
}

/// Follows `<desktop_dir>/prefs.json` into `prefs` for as long as the
/// prefs entity lives.
pub fn follow(prefs: &Entity<Prefs>, desktop_dir: &Path, cx: &mut App) {
    let path: PathBuf = desktop_dir.join(PREFS_FILE);
    let prefs = prefs.downgrade();
    tracing::info!(file = %path.display(), "following the installed app's thread metadata");
    cx.spawn(async move |cx| {
        let mut seen = None;
        loop {
            let now = stamp(&path);
            if now.is_some() && now != seen {
                seen = now;
                if let Some(src) = read_prefs(&path) {
                    let applied = prefs.update(cx, |p, cx| {
                        p.update(cx, |v| mirror_thread_meta(v, &src));
                    });
                    if applied.is_err() {
                        return;
                    }
                }
            }
            cx.background_executor().timer(POLL).await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logic::threads::ThreadKind;
    use gpui::{AppContext as _, TestAppContext};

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

    /// Follows the installed prefs file (a temp one here) as it changes, and
    /// never writes it.
    #[gpui::test]
    fn follows_the_installed_prefs_without_writing_them(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PREFS_FILE);
        std::fs::write(&file, installed().to_json()).unwrap();

        let prefs = cx.new(|_| Prefs::in_memory(PrefValues::default()));
        cx.update(|cx| follow(&prefs, dir.path(), cx));
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.get().pinned_threads, installed().pinned_threads);
            assert_eq!(p.get().theme, PrefValues::default().theme);
        });

        // The installed app unpins one and archives another.
        let mut next = installed();
        next.pinned_threads = vec!["thread:b".into()];
        next.archived_threads.insert("thread:a".into(), 11);
        let json = next.to_json();
        std::fs::write(&file, &json).unwrap();
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.get().pinned_threads, vec!["thread:b".to_string()]);
            assert!(p.get().archived_threads.contains_key("thread:a"));
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), json, "only read");
    }
}
