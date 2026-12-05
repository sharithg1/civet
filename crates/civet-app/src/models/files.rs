//! [`Files`]: state/files.ts, the Files tab's data. A worktree's directory
//! tree loaded one level at a time (`list_files`), the flat file list for
//! quick-open (`list_all_files`) and the contents of files open in tabs
//! (`read_file`, see `views::file_view`). File management (fileops.ts) is
//! in [`super::fileops`], editing file tabs in [`editing`], on the same
//! entity.
//!
//! - Expanded directories persist per worktree in the prefs
//!   (`expandedDirs`, by wsKey); listings are a cache that
//!   [`Files::refresh_files`] reloads (refresh button, window focus). A
//!   refresh keeps showing the old listing until the new one arrives, and
//!   forgets expanded directories that no longer exist.
//! - Every request has a slot; a reply older than the slot's latest request
//!   is dropped.
//! - The daemon is reached through a [`FileSource`] (the client in the app,
//!   an in-memory tree in tests).
//!
//! Loads return a `Task` the caller may await or detach; the entity
//! notifies on every change (observe it).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use civet_client::error::CmdError;
use civet_client::hosts::DroppedFile;
use civet_proto::{
    DirListing, FileEntry, FileKind, FileList, FileOp, FileOpResult, FilePreview, FileSaveResult,
    WorktreeId,
};
use gpui::{App, AppContext as _, Context, Entity, Task};

use super::fileops::FileClip;

pub mod editing;
use super::prefs::Prefs;
use super::store::{Store, ws_key};
use super::toasts::Toaster;
use crate::client::Client;
pub use editing::{Conflict, FileBuffer, ReadOnly};

/// Preview size cap (the daemon allows up to 1 MiB).
pub const PREVIEW_BYTES: u64 = 256 * 1024;

/// A value being fetched (`Loadable<T>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loadable<T> {
    Loading,
    Ok(T),
    Error { code: String, message: String },
}

impl<T> Loadable<T> {
    fn failed(e: &CmdError) -> Self {
        Self::Error {
            code: e.code.clone(),
            message: e.message.clone(),
        }
    }

    pub fn ok(&self) -> Option<&T> {
        match self {
            Self::Ok(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error { .. })
    }
}

/// A daemon call's result, as a future the GPUI executor can await.
pub type SourceFuture<T> = Pin<Box<dyn Future<Output = Result<T, CmdError>>>>;

/// The daemon calls the Files tab makes (`CivetBackend`'s file methods).
pub trait FileSource {
    fn list_files(
        &self,
        host: &str,
        wt: &str,
        dir: &str,
        ignored: bool,
    ) -> SourceFuture<DirListing>;
    fn list_all_files(&self, host: &str, wt: &str) -> SourceFuture<FileList>;
    fn read_file(&self, host: &str, wt: &str, path: &str, max: u64) -> SourceFuture<FilePreview>;
    fn file_op(&self, host: &str, wt: &str, op: FileOp) -> SourceFuture<FileOpResult>;
    fn upload_to_worktree(
        &self,
        host: &str,
        wt: &str,
        dir: &str,
        paths: Vec<String>,
    ) -> SourceFuture<Vec<DroppedFile>>;
    /// Saves a worktree file to `dest` on this Mac; the bytes written.
    fn download_file(&self, host: &str, wt: &str, path: &str, dest: String) -> SourceFuture<u64>;
    /// Replaces a worktree file's contents unless it no longer hashes to
    /// `expected` (the file editor's save).
    fn save_file(
        &self,
        host: &str,
        wt: &str,
        path: &str,
        data: Vec<u8>,
        expected: Option<String>,
    ) -> SourceFuture<FileSaveResult>;
}

impl FileSource for Client {
    fn list_files(
        &self,
        host: &str,
        wt: &str,
        dir: &str,
        ignored: bool,
    ) -> SourceFuture<DirListing> {
        let (h, w, d) = (host.to_owned(), WorktreeId::from(wt), dir.to_owned());
        Box::pin(self.call(move |m| async move { m.list_files(&h, w, d, ignored).await }))
    }

    fn list_all_files(&self, host: &str, wt: &str) -> SourceFuture<FileList> {
        let (h, w) = (host.to_owned(), WorktreeId::from(wt));
        Box::pin(self.call(move |m| async move { m.list_all_files(&h, w).await }))
    }

    fn read_file(&self, host: &str, wt: &str, path: &str, max: u64) -> SourceFuture<FilePreview> {
        let (h, w, p) = (host.to_owned(), WorktreeId::from(wt), path.to_owned());
        Box::pin(self.call(move |m| async move { m.read_file(&h, w, p, max).await }))
    }

    fn file_op(&self, host: &str, wt: &str, op: FileOp) -> SourceFuture<FileOpResult> {
        let (h, w) = (host.to_owned(), WorktreeId::from(wt));
        Box::pin(self.call(move |m| async move { m.file_op(&h, w, op).await }))
    }

    fn upload_to_worktree(
        &self,
        host: &str,
        wt: &str,
        dir: &str,
        paths: Vec<String>,
    ) -> SourceFuture<Vec<DroppedFile>> {
        let (h, w, d) = (host.to_owned(), WorktreeId::from(wt), dir.to_owned());
        Box::pin(self.call(move |m| async move { m.upload_to_worktree(&h, w, d, paths).await }))
    }

    fn download_file(&self, host: &str, wt: &str, path: &str, dest: String) -> SourceFuture<u64> {
        let (h, w, p) = (host.to_owned(), WorktreeId::from(wt), path.to_owned());
        Box::pin(self.call(move |m| async move { m.download_file(&h, w, p, dest).await }))
    }

    fn save_file(
        &self,
        host: &str,
        wt: &str,
        path: &str,
        data: Vec<u8>,
        expected: Option<String>,
    ) -> SourceFuture<FileSaveResult> {
        let (h, w, p) = (host.to_owned(), WorktreeId::from(wt), path.to_owned());
        Box::pin(self.call(move |m| async move { m.save_file(&h, w, p, data, expected).await }))
    }
}

/// `dir` joined with `name` (`""` is the root).
pub fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The directory part of a worktree-relative path (`""` at the root).
pub fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// The last component of a path.
pub fn base_name(path: &str) -> &str {
    path.rfind('/').map_or(path, |i| &path[i + 1..])
}

/// `path` is `root` or inside it (`""` contains everything).
pub fn is_under(path: &str, root: &str) -> bool {
    root.is_empty()
        || path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// `fileKey`: a file of a worktree (previews, source toggles).
pub fn file_key(host_id: &str, worktree: &str, path: &str) -> String {
    format!("{}\0{path}", ws_key(host_id, worktree))
}

/// One row of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub path: String,
    pub entry: FileEntry,
    pub depth: usize,
}

/// A worktree's cached listings, by directory (`""` = root).
pub type DirListings = HashMap<String, Loadable<DirListing>>;

/// The tree's rows in display order: entries of loaded, expanded
/// directories (`visibleRows`).
pub fn visible_rows(dirs: Option<&DirListings>, expanded: &[String]) -> Vec<TreeRow> {
    fn walk(
        dirs: &DirListings,
        open: &HashSet<&str>,
        dir: &str,
        depth: usize,
        out: &mut Vec<TreeRow>,
    ) {
        let Some(Loadable::Ok(l)) = dirs.get(dir) else {
            return;
        };
        for entry in &l.entries {
            let path = join_path(dir, &entry.name);
            let recurse = entry.kind == FileKind::Dir && open.contains(path.as_str());
            out.push(TreeRow {
                path: path.clone(),
                entry: entry.clone(),
                depth,
            });
            if recurse {
                walk(dirs, open, &path, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(dirs) = dirs {
        let open: HashSet<&str> = expanded.iter().map(String::as_str).collect();
        walk(dirs, &open, "", 0, &mut out);
    }
    out
}

/// Expanded directories whose ancestors are all expanded too (shown).
fn visible_expanded(open: &[String]) -> Vec<String> {
    let set: HashSet<&str> = open.iter().map(String::as_str).collect();
    open.iter()
        .filter(|d| {
            let mut p = parent_dir(d);
            while !p.is_empty() {
                if !set.contains(p) {
                    return false;
                }
                p = parent_dir(p);
            }
            true
        })
        .cloned()
        .collect()
}

/// The Files tab's data, for every worktree.
pub struct Files {
    pub(super) source: Rc<dyn FileSource>,
    pub(super) prefs: Entity<Prefs>,
    pub(super) store: Entity<Store>,
    pub(super) toaster: Toaster,
    /// wsKey → directory → listing.
    pub dirs: HashMap<String, DirListings>,
    /// wsKey → every file, for quick-open.
    pub all: HashMap<String, Loadable<FileList>>,
    /// [`file_key`] → contents of a file open in a tab.
    pub previews: HashMap<String, Loadable<FilePreview>>,
    /// `fileKey`s of Markdown tabs showing their source.
    pub show_source: HashSet<String>,
    /// `fileKey` → heading to scroll to once that Markdown tab renders.
    pub pending_anchor: HashMap<String, String>,
    /// `fileKey` → line (1-based) to reveal once that tab shows (a file
    /// link `src/a.rs:12` opened from a terminal).
    pub pending_line: HashMap<String, u32>,
    /// Entries cut or copied, waiting for a paste (`useFileClipboard`).
    pub clip: Option<FileClip>,
    /// [`file_key`] → a file being edited (see [`editing`]).
    pub buffers: HashMap<String, FileBuffer>,
    latest: HashMap<String, u64>,
    seq: u64,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files")
            .field("dirs", &self.dirs.len())
            .field("previews", &self.previews.len())
            .finish_non_exhaustive()
    }
}

impl Files {
    pub fn new(
        source: Rc<dyn FileSource>,
        prefs: Entity<Prefs>,
        store: Entity<Store>,
        toaster: Toaster,
    ) -> Self {
        Self {
            source,
            prefs,
            store,
            toaster,
            dirs: HashMap::new(),
            all: HashMap::new(),
            previews: HashMap::new(),
            show_source: HashSet::new(),
            pending_anchor: HashMap::new(),
            pending_line: HashMap::new(),
            clip: None,
            buffers: HashMap::new(),
            latest: HashMap::new(),
            seq: 0,
        }
    }

    pub fn new_entity(
        source: Rc<dyn FileSource>,
        prefs: Entity<Prefs>,
        store: Entity<Store>,
        toaster: Toaster,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            // Edits go with their tab.
            cx.observe(&store, |f: &mut Self, store, cx| {
                f.prune_buffers(&store, cx)
            })
            .detach();
            Self::new(source, prefs, store, toaster)
        })
    }

    /// The daemon calls go here.
    pub fn source(&self) -> Rc<dyn FileSource> {
        self.source.clone()
    }

    /// Starts a request in `slot`; the returned number is current while no
    /// newer one started there.
    fn begin(&mut self, slot: String) -> u64 {
        self.seq += 1;
        self.latest.insert(slot, self.seq);
        self.seq
    }

    fn current(&self, slot: &str, n: u64) -> bool {
        self.latest.get(slot) == Some(&n)
    }

    // ── Expanded directories (prefs) ─────────────────────────────────────

    /// The expanded directories of a worktree.
    pub fn expanded_dirs(&self, host_id: &str, worktree: &str, cx: &App) -> Vec<String> {
        self.prefs
            .read(cx)
            .get()
            .expanded_dirs
            .get(&ws_key(host_id, worktree))
            .cloned()
            .unwrap_or_default()
    }

    fn set_expanded(&self, key: &str, dirs: Vec<String>, cx: &mut Context<Self>) {
        let key = key.to_owned();
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if dirs.is_empty() {
                    v.expanded_dirs.remove(&key);
                } else {
                    v.expanded_dirs.insert(key, dirs);
                }
            })
        });
    }

    /// Loads every shown directory not cached yet (e.g. a remembered
    /// subfolder of one just expanded).
    fn load_shown(&mut self, host_id: &str, worktree: &str, cx: &mut Context<Self>) {
        for d in visible_expanded(&self.expanded_dirs(host_id, worktree, cx)) {
            self.load_dir(host_id, worktree, &d, false, cx).detach();
        }
    }

    /// `toggleDir`.
    pub fn toggle_dir(&mut self, host_id: &str, worktree: &str, dir: &str, cx: &mut Context<Self>) {
        let key = ws_key(host_id, worktree);
        let mut open = self.expanded_dirs(host_id, worktree, cx);
        if let Some(i) = open.iter().position(|d| d == dir) {
            open.remove(i);
            self.set_expanded(&key, open, cx);
        } else {
            open.push(dir.to_owned());
            self.set_expanded(&key, open, cx);
            self.load_shown(host_id, worktree, cx);
        }
        cx.notify();
    }

    /// `collapseAll`.
    pub fn collapse_all(&mut self, host_id: &str, worktree: &str, cx: &mut Context<Self>) {
        self.set_expanded(&ws_key(host_id, worktree), Vec::new(), cx);
        cx.notify();
    }

    /// `revealPath`: expands every ancestor of `path`.
    pub fn reveal_path(
        &mut self,
        host_id: &str,
        worktree: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        self.expand_dir(host_id, worktree, parent_dir(path), cx);
    }

    /// `expandDir`: expands `dir` and its ancestors, loading what is needed.
    pub fn expand_dir(&mut self, host_id: &str, worktree: &str, dir: &str, cx: &mut Context<Self>) {
        let mut open = self.expanded_dirs(host_id, worktree, cx);
        let mut d = dir;
        while !d.is_empty() {
            if !open.iter().any(|o| o == d) {
                open.push(d.to_owned());
            }
            d = parent_dir(d);
        }
        self.set_expanded(&ws_key(host_id, worktree), open, cx);
        self.load_shown(host_id, worktree, cx);
        cx.notify();
    }

    /// `moveExpanded`: expanded directories follow a rename / move of
    /// `from` to `to`, or are forgotten (`to` None).
    pub fn move_expanded(
        &mut self,
        host_id: &str,
        worktree: &str,
        from: &str,
        to: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let open = self.expanded_dirs(host_id, worktree, cx);
        if !open.iter().any(|d| is_under(d, from)) {
            return;
        }
        let next = open
            .into_iter()
            .filter_map(|d| {
                if !is_under(&d, from) {
                    Some(d)
                } else {
                    to.map(|to| format!("{to}{}", &d[from.len()..]))
                }
            })
            .collect();
        self.set_expanded(&ws_key(host_id, worktree), next, cx);
    }

    // ── Listings ─────────────────────────────────────────────────────────

    fn set_dir(
        &mut self,
        key: &str,
        dir: &str,
        state: Loadable<DirListing>,
        cx: &mut Context<Self>,
    ) {
        self.dirs
            .entry(key.to_owned())
            .or_default()
            .insert(dir.to_owned(), state);
        cx.notify();
    }

    /// The listing of `dir`, if cached.
    pub fn dir(&self, host_id: &str, worktree: &str, dir: &str) -> Option<&Loadable<DirListing>> {
        self.dirs.get(&ws_key(host_id, worktree))?.get(dir)
    }

    /// `loadDir`: one directory level unless cached (`force`: reload,
    /// keeping the old listing meanwhile).
    pub fn load_dir(
        &mut self,
        host_id: &str,
        worktree: &str,
        dir: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = ws_key(host_id, worktree);
        let cur = self.dirs.get(&key).and_then(|d| d.get(dir));
        if cur.is_some_and(|c| !force && !c.is_error()) {
            return Task::ready(());
        }
        if !cur.is_some_and(Loadable::is_ok) {
            self.set_dir(&key, dir, Loadable::Loading, cx);
        }
        let slot = format!("dir\0{key}\0{dir}");
        let n = self.begin(slot.clone());
        let ignored = self.prefs.read(cx).get().show_ignored_files;
        let call = self.source.list_files(host_id, worktree, dir, ignored);
        let (host_id, worktree, dir) = (host_id.to_owned(), worktree.to_owned(), dir.to_owned());
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |f, cx| {
                if !f.current(&slot, n) {
                    return;
                }
                match result {
                    Ok(l) => f.set_dir(&key, &dir, Loadable::Ok(l), cx),
                    Err(e) => {
                        f.set_dir(&key, &dir, Loadable::failed(&e), cx);
                        // Deleted (or now outside the worktree): stop
                        // expanding it.
                        if !dir.is_empty() && (e.code == "notFound" || e.code == "invalidArgument")
                        {
                            let open: Vec<String> = f
                                .expanded_dirs(&host_id, &worktree, cx)
                                .into_iter()
                                .filter(|d| !is_under(d, &dir))
                                .collect();
                            f.set_expanded(&key, open, cx);
                        }
                    }
                }
            });
        })
    }

    /// `refreshFiles`: reloads the root and every shown expanded directory,
    /// and the quick-open list if it was loaded. Hidden listings (under a
    /// collapsed parent) are dropped and refetched when shown.
    pub fn refresh_files(
        &mut self,
        host_id: &str,
        worktree: &str,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = ws_key(host_id, worktree);
        let visible = visible_expanded(&self.expanded_dirs(host_id, worktree, cx));
        if let Some(dirs) = self.dirs.get_mut(&key) {
            dirs.retain(|d, _| d.is_empty() || visible.contains(d));
        }
        let mut jobs: Vec<Task<()>> = std::iter::once(String::new())
            .chain(visible)
            .map(|d| self.load_dir(host_id, worktree, &d, true, cx))
            .collect();
        if self.all.contains_key(&key) {
            jobs.push(self.load_all_files(host_id, worktree, true, cx));
        }
        cx.notify();
        cx.spawn(async move |_, _| {
            futures::future::join_all(jobs).await;
        })
    }

    /// `refreshDirs`: reloads these directories now if they are cached
    /// (after a file op), and the quick-open list if it was loaded.
    /// Listings of `gone` directories and everything under them are
    /// dropped.
    pub fn refresh_dirs(
        &mut self,
        host_id: &str,
        worktree: &str,
        dirs: &[String],
        gone: &[String],
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = ws_key(host_id, worktree);
        if !gone.is_empty()
            && let Some(cached) = self.dirs.get_mut(&key)
        {
            cached.retain(|d, _| !gone.iter().any(|g| is_under(d, g)));
        }
        let mut seen = HashSet::new();
        let todo: Vec<String> = dirs
            .iter()
            .filter(|d| seen.insert(d.as_str()))
            .filter(|d| self.dirs.get(&key).is_some_and(|c| c.contains_key(*d)))
            .cloned()
            .collect();
        let mut jobs: Vec<Task<()>> = todo
            .iter()
            .map(|d| self.load_dir(host_id, worktree, d, true, cx))
            .collect();
        if self.all.contains_key(&key) {
            jobs.push(self.load_all_files(host_id, worktree, true, cx));
        }
        cx.notify();
        cx.spawn(async move |_, _| {
            futures::future::join_all(jobs).await;
        })
    }

    /// `setShowIgnored`: shows or hides gitignored files; cached listings
    /// are dropped and the active worktree's reloaded.
    pub fn set_show_ignored(
        &mut self,
        show: bool,
        active: Option<(&str, &str)>,
        cx: &mut Context<Self>,
    ) {
        self.prefs
            .update(cx, |p, cx| p.update(cx, |v| v.show_ignored_files = show));
        self.dirs.clear();
        if let Some((h, w)) = active {
            self.refresh_files(h, w, cx).detach();
        }
        cx.notify();
    }

    /// `loadAllFiles`: the flat file list for quick-open, unless cached.
    pub fn load_all_files(
        &mut self,
        host_id: &str,
        worktree: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = ws_key(host_id, worktree);
        let cur = self.all.get(&key);
        if cur.is_some_and(|c| !force && !c.is_error()) {
            return Task::ready(());
        }
        if !cur.is_some_and(Loadable::is_ok) {
            self.all.insert(key.clone(), Loadable::Loading);
            cx.notify();
        }
        let slot = format!("all\0{key}");
        let n = self.begin(slot.clone());
        let call = self.source.list_all_files(host_id, worktree);
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |f, cx| {
                if f.current(&slot, n) {
                    let v = match result {
                        Ok(l) => Loadable::Ok(l),
                        Err(e) => Loadable::failed(&e),
                    };
                    f.all.insert(key, v);
                    cx.notify();
                }
            });
        })
    }

    // ── File tabs ────────────────────────────────────────────────────────

    /// `loadPreview`: reads a file for its tab (`force`: reload, keeping
    /// the old contents meanwhile).
    pub fn load_preview(
        &mut self,
        host_id: &str,
        worktree: &str,
        path: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let key = file_key(host_id, worktree, path);
        let cur = self.previews.get(&key);
        if cur.is_some_and(|c| !force && !c.is_error()) {
            return Task::ready(());
        }
        if !cur.is_some_and(Loadable::is_ok) {
            self.previews.insert(key.clone(), Loadable::Loading);
            cx.notify();
        }
        let slot = format!("file\0{key}");
        let n = self.begin(slot.clone());
        let call = self
            .source
            .read_file(host_id, worktree, path, PREVIEW_BYTES);
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |f, cx| {
                if f.current(&slot, n) {
                    let v = match result {
                        Ok(p) => Loadable::Ok(p),
                        Err(e) => Loadable::failed(&e),
                    };
                    f.previews.insert(key, v);
                    cx.notify();
                }
            });
        })
    }

    /// `toggleSource`: a Markdown tab between its preview and its source.
    pub fn toggle_source(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.show_source.remove(key) {
            self.show_source.insert(key.to_owned());
        }
        cx.notify();
    }

    /// `setPendingAnchor`: scroll the Markdown tab of `key` to heading `id`
    /// when it next renders (None: done).
    pub fn set_pending_anchor(&mut self, key: &str, id: Option<&str>, cx: &mut Context<Self>) {
        match id {
            Some(id) => self.pending_anchor.insert(key.to_owned(), id.to_owned()),
            None => self.pending_anchor.remove(key),
        };
        cx.notify();
    }

    /// Reveal `line` (1-based) of the tab of `key` when it next shows; a
    /// Markdown file shows its source for it.
    pub fn set_pending_line(&mut self, key: &str, line: Option<u32>, cx: &mut Context<Self>) {
        match line {
            Some(l) => {
                self.pending_line.insert(key.to_owned(), l);
                self.show_source.insert(key.to_owned());
            }
            None => {
                self.pending_line.remove(key);
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) mod tests;
