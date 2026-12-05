//! state/fileops.ts: file management in the Files tab, as methods of
//! [`Files`]: create, rename / move, duplicate, copy and cut / paste,
//! delete (to the daemon's trash, with Undo), uploads from Finder and
//! downloads (`file_op`, `upload_to_worktree`, `download_file`; civetd >=
//! [`FILE_OPS_MIN_DAEMON_VERSION`], the tab hides them before that).
//!
//! Every op reloads the directories it touched right away, open file tabs
//! follow a renamed or moved file and close with a deleted one, and
//! failures become toasts. Ops on several entries run one at a time and
//! report all failures in one toast. Each returns a `Task` with what it
//! made (the new paths), for the tab to select.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::{FileKind, FileOp};
use gpui::{App, AsyncApp, Context, Task, WeakEntity};
use kit::toasts::NewToast;

use super::files::{Files, base_name, is_under, join_path, parent_dir};
use super::store::{Store, ws_key};
use super::toasts::ERROR_TTL;

/// Oldest civetd with `ReadHostFile` (file links in panes).
pub const HOST_FILE_MIN_DAEMON_VERSION: &str = civet_proto::HOST_FILE_MIN_DAEMON_VERSION;

/// Oldest civetd with `FileOp` / `ReadFileChunk`.
pub const FILE_OPS_MIN_DAEMON_VERSION: &str = civet_proto::FILE_OPS_MIN_DAEMON_VERSION;

/// How long a delete's Undo toast stays (the trash keeps entries for days).
pub const UNDO_TTL: Duration = Duration::from_millis(10_000);

/// `versionAtLeast`: numeric `a.b.c` comparison; anything unparsable
/// counts as 0.
pub fn version_at_least(version: &str, min: &str) -> bool {
    let parts = |v: &str| -> Vec<i64> {
        v.split(['.', '-'])
            .map(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    };
    let (a, b) = (parts(version), parts(min));
    for i in 0..a.len().max(b.len()) {
        let d = a.get(i).copied().unwrap_or(0) - b.get(i).copied().unwrap_or(0);
        if d != 0 {
            return d > 0;
        }
    }
    true
}

fn daemon_at_least(store: &Store, host_id: &str, min: &str) -> bool {
    store
        .host(host_id)
        .and_then(|h| h.daemon_version.as_deref())
        .is_some_and(|v| version_at_least(v, min))
}

/// `fileOpsSupported`: the host's daemon can change files (else the Files
/// tab stays read-only).
pub fn file_ops_supported(store: &Store, host_id: &str) -> bool {
    daemon_at_least(store, host_id, FILE_OPS_MIN_DAEMON_VERSION)
}

/// `hostFilesSupported`: the host's daemon can read files by host path.
pub fn host_files_supported(store: &Store, host_id: &str) -> bool {
    daemon_at_least(store, host_id, HOST_FILE_MIN_DAEMON_VERSION)
}

/// This Mac: its files open where they are.
pub fn is_local_host(host_id: &str) -> bool {
    host_id == "local"
}

/// Cut moves on paste (once), copy copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipMode {
    Cut,
    Copy,
}

/// Entries cut or copied in the Files tab, waiting for a paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileClip {
    pub host_id: String,
    pub worktree: String,
    pub paths: Vec<String>,
    pub mode: ClipMode,
}

/// A trashed entry and how to restore it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trashed {
    pub path: String,
    pub trash_id: String,
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// "name" for one path, "N items" for several.
pub fn label(paths: &[String]) -> String {
    match paths {
        [one] => base_name(one).to_owned(),
        _ => plural(paths.len(), "item"),
    }
}

/// `nameError`: why `name` can't be a file name, or None.
pub fn name_error(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("A name is required.");
    }
    if name.contains('/') {
        return Some("Names can’t contain “/”.");
    }
    if name == "." || name == ".." {
        return Some("That name is reserved.");
    }
    if name.eq_ignore_ascii_case(".git") {
        return Some(".git is managed by git.");
    }
    None
}

/// `copyName`: "a.txt" → "a copy.txt", then "a copy 2.txt"… — the first
/// not in `taken`. Directories and dotfiles keep their whole name before
/// " copy".
pub fn copy_name(name: &str, taken: &HashSet<String>, is_dir: bool) -> String {
    let dot = if is_dir { None } else { name.rfind('.') };
    let (stem, ext) = match dot {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| {
            let num = if n > 1 {
                format!(" {n}")
            } else {
                String::new()
            };
            format!("{stem} copy{num}{ext}")
        })
        .find(|c| !taken.contains(c))
        .unwrap_or_default()
}

/// `topLevel`: only the top-most of nested paths (moving a folder moves its
/// contents), first occurrences in order.
pub fn top_level(paths: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let unique: Vec<&String> = paths.iter().filter(|p| seen.insert(p.as_str())).collect();
    unique
        .iter()
        .filter(|p| !unique.iter().any(|q| q != *p && is_under(p, q)))
        .map(|p| (*p).clone())
        .collect()
}

/// A failed entry of a batch.
struct Failure {
    path: String,
    err: CmdError,
}

/// `reportFailures`: one failure is a plain error toast; several list
/// `path: message` lines.
fn report_failures(
    files: &WeakEntity<Files>,
    title: String,
    failures: Vec<Failure>,
    cx: &mut AsyncApp,
) {
    if failures.is_empty() {
        return;
    }
    let _ = files.update(cx, |f, cx| {
        let toaster = f.toaster.clone();
        if let [one] = failures.as_slice() {
            toaster.error(cx, title, &one.err.message);
        } else {
            let body = failures
                .iter()
                .map(|f| format!("{}: {}", f.path, f.err.message))
                .collect::<Vec<_>>()
                .join("\n");
            toaster.push(cx, NewToast::error(title).body(body), Some(ERROR_TTL));
        }
    });
}

fn failure_label(failures: &[Failure]) -> String {
    let paths: Vec<String> = failures.iter().map(|f| f.path.clone()).collect();
    label(&paths)
}

impl Files {
    fn op(
        this: &WeakEntity<Self>,
        host: &str,
        wt: &str,
        op: FileOp,
        cx: &mut AsyncApp,
    ) -> super::files::SourceFuture<civet_proto::FileOpResult> {
        match this.update(cx, |f, _| f.source.file_op(host, wt, op)) {
            Ok(fut) => fut,
            Err(_) => Box::pin(async { Err(CmdError::new("internal", "the window is closing")) }),
        }
    }

    fn refresh_after(
        this: &WeakEntity<Self>,
        host: &str,
        wt: &str,
        dirs: Vec<String>,
        gone: Vec<String>,
        cx: &mut AsyncApp,
    ) -> Task<()> {
        this.update(cx, |f, cx| f.refresh_dirs(host, wt, &dirs, &gone, cx))
            .unwrap_or_else(|_| Task::ready(()))
    }

    /// Names in `dir` per the cached listing (loaded first if needed).
    fn names_in(
        this: &WeakEntity<Self>,
        host: &str,
        wt: &str,
        dir: &str,
        cx: &mut AsyncApp,
    ) -> Task<HashSet<String>> {
        let load = this.update(cx, |f, cx| {
            let ok = f.dir(host, wt, dir).is_some_and(|l| l.is_ok());
            (!ok).then(|| f.load_dir(host, wt, dir, false, cx))
        });
        let (this, host, wt, dir) = (this.clone(), host.to_owned(), wt.to_owned(), dir.to_owned());
        cx.spawn(async move |cx| {
            if let Ok(Some(t)) = load {
                t.await;
            }
            this.update(cx, |f, _| {
                f.dir(&host, &wt, &dir)
                    .and_then(|l| l.ok())
                    .map(|l| l.entries.iter().map(|e| e.name.clone()).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
        })
    }

    fn is_dir_entry(&self, host: &str, wt: &str, path: &str) -> bool {
        self.dir(host, wt, parent_dir(path))
            .and_then(|l| l.ok())
            .is_some_and(|l| {
                l.entries
                    .iter()
                    .any(|e| e.name == base_name(path) && e.kind == FileKind::Dir)
            })
    }

    /// Tabs, edits and expanded folders follow `from` → `to`.
    fn moved(&mut self, host: &str, wt: &str, from: &str, to: &str, cx: &mut Context<Self>) {
        self.move_buffers(host, wt, from, to, cx);
        self.store
            .update(cx, |s, cx| s.retarget_file_tabs(host, wt, from, to, cx));
        self.move_expanded(host, wt, from, Some(to), cx);
    }

    /// `setFileClip`.
    pub fn set_clip(&mut self, clip: Option<FileClip>, cx: &mut Context<Self>) {
        self.clip = clip;
        cx.notify();
    }

    /// `createEntry`: an empty file or folder `name` in `dir`; a new file
    /// opens in a tab. The new path, or None.
    pub fn create_entry(
        &mut self,
        host: &str,
        wt: &str,
        dir: &str,
        name: &str,
        kind: FileKind,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        let path = join_path(dir, name);
        let op = if kind == FileKind::Dir {
            FileOp::CreateDir { path: path.clone() }
        } else {
            FileOp::CreateFile { path: path.clone() }
        };
        let call = self.source.file_op(host, wt, op);
        let (host, wt, dir, name) = (
            host.to_owned(),
            wt.to_owned(),
            dir.to_owned(),
            name.to_owned(),
        );
        cx.spawn(async move |this, cx| {
            if let Err(e) = call.await {
                let _ = this.update(cx, |f, cx| {
                    f.toaster
                        .clone()
                        .error(cx, format!("Could not create {name}"), &e.message)
                });
                return None;
            }
            let _ = this.update(cx, |f, cx| f.expand_dir(&host, &wt, &dir, cx));
            Self::refresh_after(&this, &host, &wt, vec![dir], Vec::new(), cx).await;
            if kind != FileKind::Dir {
                let _ = this.update(cx, |f, cx| {
                    f.store
                        .update(cx, |s, cx| s.open_file_tab(&host, &wt, &path, false, cx))
                });
            }
            Some(path)
        })
    }

    /// `renameEntry`: `path` to `name` in the same folder. The new path, or
    /// None.
    pub fn rename_entry(
        &mut self,
        host: &str,
        wt: &str,
        path: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        let to = join_path(parent_dir(path), name);
        if to == path {
            return Task::ready(Some(to));
        }
        let call = self.source.file_op(
            host,
            wt,
            FileOp::Move {
                from: path.to_owned(),
                to: to.clone(),
            },
        );
        let (host, wt, path) = (host.to_owned(), wt.to_owned(), path.to_owned());
        cx.spawn(async move |this, cx| {
            if let Err(e) = call.await {
                let _ = this.update(cx, |f, cx| {
                    f.toaster.clone().error(
                        cx,
                        format!("Could not rename {}", base_name(&path)),
                        &e.message,
                    )
                });
                return None;
            }
            let parent = parent_dir(&path).to_owned();
            let _ = this.update(cx, |f, cx| {
                f.moved(&host, &wt, &path, &to, cx);
                // Loads the renamed folder's remembered open subfolders.
                f.expand_dir(&host, &wt, &parent, cx);
            });
            Self::refresh_after(&this, &host, &wt, vec![parent], vec![path], cx).await;
            Some(to)
        })
    }

    /// `moveEntries`: into `dest` (already there: skipped). The new paths.
    pub fn move_entries(
        &mut self,
        host: &str,
        wt: &str,
        paths: &[String],
        dest: &str,
        cx: &mut Context<Self>,
    ) -> Task<Vec<String>> {
        let todo: Vec<String> = top_level(paths)
            .into_iter()
            .filter(|p| parent_dir(p) != dest)
            .collect();
        let (host, wt, dest) = (host.to_owned(), wt.to_owned(), dest.to_owned());
        cx.spawn(async move |this, cx| {
            let mut done = Vec::new();
            let mut failures = Vec::new();
            for from in &todo {
                let to = join_path(&dest, base_name(from));
                let r = if is_under(&dest, from) {
                    Err(CmdError::new(
                        "invalidArgument",
                        "a folder cannot go inside itself",
                    ))
                } else {
                    let op = FileOp::Move {
                        from: from.clone(),
                        to: to.clone(),
                    };
                    Self::op(&this, &host, &wt, op, cx).await.map(|_| ())
                };
                match r {
                    Ok(()) => {
                        let _ = this.update(cx, |f, cx| f.moved(&host, &wt, from, &to, cx));
                        done.push(to);
                    }
                    Err(err) => failures.push(Failure {
                        path: from.clone(),
                        err,
                    }),
                }
            }
            if !done.is_empty() {
                let _ = this.update(cx, |f, cx| f.expand_dir(&host, &wt, &dest, cx));
            }
            let dirs = std::iter::once(dest.clone())
                .chain(todo.iter().map(|p| parent_dir(p).to_owned()))
                .collect();
            Self::refresh_after(&this, &host, &wt, dirs, todo.clone(), cx).await;
            let title = format!("Could not move {}", failure_label(&failures));
            report_failures(&this, title, failures, cx);
            done
        })
    }

    /// `copyEntries`: into `dest` under their own names, or "name copy…"
    /// when taken (so copying into the same folder duplicates). The new
    /// paths.
    pub fn copy_entries(
        &mut self,
        host: &str,
        wt: &str,
        paths: &[String],
        dest: &str,
        cx: &mut Context<Self>,
    ) -> Task<Vec<String>> {
        let todo = top_level(paths);
        let (host, wt, dest) = (host.to_owned(), wt.to_owned(), dest.to_owned());
        cx.spawn(async move |this, cx| {
            let mut taken = Self::names_in(&this, &host, &wt, &dest, cx).await;
            let mut done = Vec::new();
            let mut failures = Vec::new();
            for from in &todo {
                let name = base_name(from).to_owned();
                let is_dir = this
                    .update(cx, |f, _| f.is_dir_entry(&host, &wt, from))
                    .unwrap_or(false);
                let mut target = if taken.contains(&name) {
                    copy_name(&name, &taken, is_dir)
                } else {
                    name.clone()
                };
                // Someone else may have taken the name since the listing:
                // try the next.
                let mut attempt = 0;
                let r = loop {
                    let op = FileOp::Copy {
                        from: from.clone(),
                        to: join_path(&dest, &target),
                    };
                    match Self::op(&this, &host, &wt, op, cx).await {
                        Ok(_) => break Ok(()),
                        Err(e) if e.code == "alreadyExists" && attempt < 5 => {
                            attempt += 1;
                            taken.insert(target.clone());
                            target = copy_name(&name, &taken, is_dir);
                        }
                        Err(e) => break Err(e),
                    }
                };
                match r {
                    Ok(()) => {
                        taken.insert(target.clone());
                        done.push(join_path(&dest, &target));
                    }
                    Err(err) => failures.push(Failure {
                        path: from.clone(),
                        err,
                    }),
                }
            }
            if !done.is_empty() {
                let _ = this.update(cx, |f, cx| f.expand_dir(&host, &wt, &dest, cx));
            }
            Self::refresh_after(&this, &host, &wt, vec![dest.clone()], Vec::new(), cx).await;
            let title = format!("Could not copy {}", failure_label(&failures));
            report_failures(&this, title, failures, cx);
            done
        })
    }

    /// `duplicateEntry`: next to itself ("name copy"). The new path, or
    /// None.
    pub fn duplicate_entry(
        &mut self,
        host: &str,
        wt: &str,
        path: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        let t = self.copy_entries(host, wt, &[path.to_owned()], parent_dir(path), cx);
        cx.spawn(async move |_, _| t.await.into_iter().next())
    }

    /// `trashEntries`: to the daemon's trash. Their tabs close; a toast
    /// offers Undo, which puts them back.
    pub fn trash_entries(
        &mut self,
        host: &str,
        wt: &str,
        paths: &[String],
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let todo = top_level(paths);
        let (host, wt) = (host.to_owned(), wt.to_owned());
        cx.spawn(async move |this, cx| {
            let mut trashed = Vec::new();
            let mut failures = Vec::new();
            for path in &todo {
                let op = FileOp::Trash { path: path.clone() };
                match Self::op(&this, &host, &wt, op, cx).await {
                    Ok(r) => {
                        if let Some(trash_id) = r.trash_id {
                            trashed.push(Trashed {
                                path: path.clone(),
                                trash_id,
                            });
                        }
                    }
                    Err(err) => failures.push(Failure {
                        path: path.clone(),
                        err,
                    }),
                }
            }
            let gone: Vec<String> = trashed.iter().map(|t| t.path.clone()).collect();
            let _ = this.update(cx, |f, cx| {
                f.store
                    .update(cx, |s, cx| s.close_file_tabs(&host, &wt, &gone, cx));
                for p in &gone {
                    f.move_expanded(&host, &wt, p, None, cx);
                }
                // Cut entries that are now gone can't be pasted.
                if let Some(clip) = f.clip.clone()
                    && clip.host_id == host
                    && clip.worktree == wt
                {
                    let left: Vec<String> = clip
                        .paths
                        .iter()
                        .filter(|p| !gone.iter().any(|g| is_under(p, g)))
                        .cloned()
                        .collect();
                    let next = (!left.is_empty()).then_some(FileClip {
                        paths: left,
                        ..clip
                    });
                    f.set_clip(next, cx);
                }
            });
            let dirs = gone.iter().map(|p| parent_dir(p).to_owned()).collect();
            Self::refresh_after(&this, &host, &wt, dirs, gone.clone(), cx).await;
            if !trashed.is_empty() {
                let weak = this.clone();
                let (h, w) = (host.clone(), wt.clone());
                let toast = NewToast::info(format!("Deleted {}", label(&gone))).action(
                    "Undo",
                    move |_, cx| {
                        let _ = weak.update(cx, |f, cx| {
                            f.restore_entries(&h, &w, trashed.clone(), cx).detach()
                        });
                    },
                );
                let _ = this.update(cx, |f, cx| {
                    f.toaster.clone().push(cx, toast, Some(UNDO_TTL))
                });
            }
            let title = format!("Could not delete {}", failure_label(&failures));
            report_failures(&this, title, failures, cx);
        })
    }

    /// `restoreEntries`: puts trashed entries back (newest first).
    pub fn restore_entries(
        &mut self,
        host: &str,
        wt: &str,
        trashed: Vec<Trashed>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let (host, wt) = (host.to_owned(), wt.to_owned());
        cx.spawn(async move |this, cx| {
            let mut failures = Vec::new();
            for t in trashed.iter().rev() {
                let op = FileOp::Restore {
                    trash_id: t.trash_id.clone(),
                };
                if let Err(err) = Self::op(&this, &host, &wt, op, cx).await {
                    failures.push(Failure {
                        path: t.path.clone(),
                        err,
                    });
                }
            }
            let dirs = trashed
                .iter()
                .map(|t| parent_dir(&t.path).to_owned())
                .collect();
            Self::refresh_after(&this, &host, &wt, dirs, Vec::new(), cx).await;
            let title = format!("Could not restore {}", failure_label(&failures));
            report_failures(&this, title, failures, cx);
        })
    }

    /// `pasteEntries`: the clipboard into `dest`: a cut moves (once), a copy
    /// copies. The new paths.
    pub fn paste_entries(
        &mut self,
        host: &str,
        wt: &str,
        dest: &str,
        cx: &mut Context<Self>,
    ) -> Task<Vec<String>> {
        let Some(clip) = self.clip.clone() else {
            return Task::ready(Vec::new());
        };
        if clip.host_id != host || clip.worktree != wt {
            self.toaster.info(
                cx,
                "Paste works within one worktree",
                Duration::from_millis(4000),
            );
            return Task::ready(Vec::new());
        }
        match clip.mode {
            ClipMode::Copy => self.copy_entries(host, wt, &clip.paths, dest, cx),
            ClipMode::Cut => {
                self.set_clip(None, cx);
                self.move_entries(host, wt, &clip.paths, dest, cx)
            }
        }
    }

    /// `uploadInto`: copies files / folders dropped from Finder into `dir`.
    pub fn upload_into(
        &mut self,
        host: &str,
        wt: &str,
        dir: &str,
        local_paths: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let call = self.source.upload_to_worktree(host, wt, dir, local_paths);
        let (host, wt, dir) = (host.to_owned(), wt.to_owned(), dir.to_owned());
        cx.spawn(async move |this, cx| {
            let results = match call.await {
                Ok(r) => r,
                Err(e) => {
                    let _ = this.update(cx, |f, cx| {
                        f.toaster.clone().error(cx, "Could not upload", &e.message)
                    });
                    return;
                }
            };
            let ok: Vec<String> = results.iter().filter_map(|r| r.path.clone()).collect();
            let failed: Vec<_> = results.iter().filter(|r| r.path.is_none()).collect();
            if !ok.is_empty() {
                let _ = this.update(cx, |f, cx| f.expand_dir(&host, &wt, &dir, cx));
            }
            Self::refresh_after(&this, &host, &wt, vec![dir.clone()], Vec::new(), cx).await;
            let _ = this.update(cx, |f, cx| {
                let toaster = f.toaster.clone();
                if !ok.is_empty() {
                    let to = if dir.is_empty() { "the root" } else { &dir };
                    toaster.info(
                        cx,
                        format!("Uploaded {} to {to}", label(&ok)),
                        Duration::from_millis(4000),
                    );
                }
                if !failed.is_empty() {
                    let sources: Vec<String> = failed.iter().map(|f| f.source.clone()).collect();
                    let body = failed
                        .iter()
                        .map(|f| f.error.clone().unwrap_or_else(|| f.source.clone()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    toaster.push(
                        cx,
                        NewToast::error(format!("Could not upload {}", label(&sources))).body(body),
                        Some(ERROR_TTL),
                    );
                }
            });
        })
    }

    /// `downloadEntry` once a save dialog picked `dest`: saves the file on
    /// this Mac.
    pub fn download_entry_to(
        &mut self,
        host: &str,
        wt: &str,
        path: &str,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let dest_s = dest.to_string_lossy().into_owned();
        let call = self.source.download_file(host, wt, path, dest_s.clone());
        let name = base_name(path).to_owned();
        cx.spawn(async move |this, cx| {
            let r = call.await;
            let _ = this.update(cx, |f, cx| {
                let toaster = f.toaster.clone();
                match r {
                    Ok(_) => toaster.info(
                        cx,
                        format!("Downloaded {name} to {dest_s}"),
                        Duration::from_millis(4000),
                    ),
                    Err(e) => toaster.error(cx, format!("Could not download {name}"), &e.message),
                }
            });
        })
    }
}

/// `downloadEntry`: asks where (a save dialog named after the file, in
/// Downloads), then saves it there.
pub fn download_entry(host: &str, wt: &str, path: &str, cx: &mut App) {
    let Some(state) = crate::app_state::AppState::try_global(cx).cloned() else {
        return;
    };
    let dir = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("/"));
    let pick = cx.prompt_for_new_path(&dir, Some(base_name(path)));
    let (host, wt, path) = (host.to_owned(), wt.to_owned(), path.to_owned());
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(dest))) = pick.await else {
            return;
        };
        let t = cx.update(|cx| {
            state
                .files
                .update(cx, |f, cx| f.download_entry_to(&host, &wt, &path, dest, cx))
        });
        t.await;
    })
    .detach();
}

/// The wsKey a clip belongs to.
pub fn clip_key(clip: &FileClip) -> String {
    ws_key(&clip.host_id, &clip.worktree)
}
