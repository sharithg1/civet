//! files.test.ts and fileops.test.ts over [`FakeFs`], an in-memory worktree
//! (backend.mock.ts's `MockFs`, with its `MOCK_FILES`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::rc::Rc;

use civet_client::error::CmdError;
use civet_client::hosts::DroppedFile;
use civet_proto::{
    DirListing, FileEntry, FileKind, FileList, FileOp, FileOpResult, FilePreview, FileSaveResult,
    content_hash,
};
use futures::channel::oneshot;
use gpui::{Entity, TestAppContext};

use super::*;
use crate::app_state::AppState;
use crate::models::fileops::{
    ClipMode, FileClip, copy_name, name_error, top_level, version_at_least,
};
use crate::models::store::Tab;
use crate::models::store::tests::app;

/// backend.mock.ts `MOCK_FILES` (`target/` and `*.log` are gitignored).
pub(crate) const MOCK_FILES: &[(&str, &str)] = &[
    (".gitignore", "target/\n*.log\n"),
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
    ),
    (
        "README.md",
        "# Civet\n\nTerminals and agents on remote hosts, from your Mac. See [the interfaces](docs/INTERFACES.md#crates) and [Usage](#usage).\n\n![Civet logo](docs/logo.png)\n\n## Usage\n\n- Add a project, then open a worktree\n- Run `civet handoff` from a pane\n  - nested item with **bold** and ~~strike~~\n\n- [x] Markdown preview\n- [ ] Editing\n\n> Agents run on the host; the app only draws them.\n\n| Crate | Role |\n| --- | --- |\n| civetd | daemon |\n| civet-proto | wire protocol |\n\n```sh\ncargo build --release\n```\n\nMore at https://github.com.\n",
    ),
    (
        "crates/civet-proto/Cargo.toml",
        "[package]\nname = \"civet-proto\"\n",
    ),
    (
        "crates/civet-proto/src/lib.rs",
        "//! Wire protocol.\n\npub mod control;\npub mod frame;\n",
    ),
    (
        "crates/civetd/src/main.rs",
        "fn main() {\n    println!(\"civetd\");\n}\n",
    ),
    (
        "docs/INTERFACES.md",
        "# Civet crate interfaces\n\n## Crates\n\nBack to the [README](../README.md).\n",
    ),
    ("docs/logo.png", "\u{0089}PNG\u{0000}\u{0000}"),
    (
        "scripts/release.sh",
        "#!/usr/bin/env bash\nset -euo pipefail\n",
    ),
    ("debug.log", "connected\n"),
    ("target/debug/civetd", "\u{0000}ELF"),
];

fn ignored(path: &str) -> bool {
    path == "target" || path.starts_with("target/") || path.ends_with(".log")
}

/// A trashed subtree: its files (with bodies) and its folders.
type Subtree = (Vec<(String, String)>, Vec<String>);

#[derive(Debug, Default)]
pub(crate) struct FakeState {
    pub files: BTreeMap<String, String>,
    pub dirs: BTreeSet<String>,
    trash: HashMap<String, Subtree>,
    trash_seq: u64,
    /// Directories listed, in order.
    pub listed: Vec<String>,
    /// Replies held back: the next `list_files` waits for the front one.
    holds: VecDeque<oneshot::Receiver<DirListing>>,
    pub uploads: Vec<(String, Vec<String>)>,
    /// Files saved, in order.
    pub saves: Vec<String>,
    /// Files read as truncated (too big to preview whole).
    pub truncated: BTreeSet<String>,
}

/// An in-memory worktree for every host and worktree.
#[derive(Debug, Clone, Default)]
pub(crate) struct FakeFs(pub Rc<RefCell<FakeState>>);

fn err(code: &str, msg: impl Into<String>) -> CmdError {
    CmdError::new(code, msg)
}

impl FakeFs {
    pub(crate) fn with(files: &[(&str, &str)]) -> Self {
        let fs = Self::default();
        for (p, body) in files {
            fs.add_file(p, body);
        }
        fs
    }

    pub(crate) fn mock() -> Self {
        Self::with(MOCK_FILES)
    }

    pub(crate) fn add_file(&self, path: &str, body: &str) {
        let mut s = self.0.borrow_mut();
        let mut d = parent_dir(path);
        while !d.is_empty() {
            s.dirs.insert(d.to_owned());
            d = parent_dir(d);
        }
        s.files.insert(path.to_owned(), body.to_owned());
    }

    pub(crate) fn has(&self, path: &str) -> bool {
        let s = self.0.borrow();
        s.files.contains_key(path) || s.dirs.contains(path)
    }

    /// The next `list_files` reply waits for the returned sender.
    pub(crate) fn hold(&self) -> oneshot::Sender<DirListing> {
        let (tx, rx) = oneshot::channel();
        self.0.borrow_mut().holds.push_back(rx);
        tx
    }

    fn exists(s: &FakeState, p: &str) -> bool {
        s.files.contains_key(p) || s.dirs.contains(p)
    }

    fn listing(s: &FakeState, dir: &str, show_ignored: bool) -> Result<DirListing, CmdError> {
        if !dir.is_empty() && !s.dirs.contains(dir) {
            return Err(err("notFound", format!("\"{dir}\" not found")));
        }
        let child = |p: &String| parent_dir(p) == dir;
        let mut entries: Vec<FileEntry> = s
            .dirs
            .iter()
            .filter(|p| child(p))
            .map(|p| (p, FileKind::Dir, 0))
            .chain(
                s.files
                    .iter()
                    .filter(|(p, _)| child(p))
                    .map(|(p, b)| (p, FileKind::File, b.len() as u64)),
            )
            .filter(|(p, ..)| show_ignored || !ignored(p))
            .map(|(p, kind, size)| FileEntry {
                name: base_name(p).to_owned(),
                kind,
                size,
                ignored: ignored(p),
            })
            .collect();
        entries.sort_by(|a, b| {
            (a.kind != FileKind::Dir, a.name.to_lowercase())
                .cmp(&(b.kind != FileKind::Dir, b.name.to_lowercase()))
        });
        Ok(DirListing {
            entries,
            truncated: false,
        })
    }

    fn apply(&self, op: FileOp) -> Result<FileOpResult, CmdError> {
        let mut s = self.0.borrow_mut();
        let need_parent = |s: &FakeState, p: &str| {
            let d = parent_dir(p);
            if d.is_empty() || s.dirs.contains(d) {
                Ok(())
            } else {
                Err(err("notFound", format!("\"{d}\" not found")))
            }
        };
        let free = |s: &FakeState, p: &str| {
            if Self::exists(s, p) {
                Err(err("alreadyExists", format!("\"{p}\" already exists")))
            } else {
                Ok(())
            }
        };
        let subtree = |s: &FakeState, from: &str| -> Subtree {
            let files = s
                .files
                .iter()
                .filter(|(p, _)| is_under(p, from))
                .map(|(p, b)| (p.clone(), b.clone()))
                .collect();
            let dirs = s
                .dirs
                .iter()
                .filter(|p| is_under(p, from))
                .cloned()
                .collect();
            (files, dirs)
        };
        match op {
            FileOp::CreateFile { path } => {
                need_parent(&s, &path)?;
                free(&s, &path)?;
                s.files.insert(path.clone(), String::new());
                Ok(FileOpResult {
                    path,
                    trash_id: None,
                })
            }
            FileOp::CreateDir { path } => {
                need_parent(&s, &path)?;
                free(&s, &path)?;
                s.dirs.insert(path.clone());
                Ok(FileOpResult {
                    path,
                    trash_id: None,
                })
            }
            FileOp::Move { from, to } | FileOp::Copy { from, to } if !Self::exists(&s, &from) => {
                let _ = to;
                Err(err("notFound", format!("\"{from}\" not found")))
            }
            FileOp::Move { from, to } => {
                free(&s, &to)?;
                need_parent(&s, &to)?;
                if is_under(&to, &from) {
                    return Err(err("invalidArgument", "a folder cannot go inside itself"));
                }
                let (files, dirs) = subtree(&s, &from);
                for (p, b) in files {
                    s.files.remove(&p);
                    s.files.insert(format!("{to}{}", &p[from.len()..]), b);
                }
                for d in dirs {
                    s.dirs.remove(&d);
                    s.dirs.insert(format!("{to}{}", &d[from.len()..]));
                }
                Ok(FileOpResult {
                    path: to,
                    trash_id: None,
                })
            }
            FileOp::Copy { from, to } => {
                free(&s, &to)?;
                need_parent(&s, &to)?;
                let (files, dirs) = subtree(&s, &from);
                for (p, b) in files {
                    s.files.insert(format!("{to}{}", &p[from.len()..]), b);
                }
                for d in dirs {
                    s.dirs.insert(format!("{to}{}", &d[from.len()..]));
                }
                Ok(FileOpResult {
                    path: to,
                    trash_id: None,
                })
            }
            FileOp::Trash { path } => {
                if !Self::exists(&s, &path) {
                    return Err(err("notFound", format!("\"{path}\" not found")));
                }
                let (files, dirs) = subtree(&s, &path);
                for (p, _) in &files {
                    s.files.remove(p);
                }
                for d in &dirs {
                    s.dirs.remove(d);
                }
                s.trash_seq += 1;
                let id = format!("t{}", s.trash_seq);
                s.trash.insert(id.clone(), (files, dirs));
                Ok(FileOpResult {
                    path,
                    trash_id: Some(id),
                })
            }
            FileOp::Restore { trash_id } => {
                let (files, dirs) = s
                    .trash
                    .remove(&trash_id)
                    .ok_or_else(|| err("notFound", "nothing to restore"))?;
                let path = dirs
                    .first()
                    .cloned()
                    .or_else(|| files.first().map(|f| f.0.clone()))
                    .unwrap_or_default();
                s.dirs.extend(dirs);
                s.files.extend(files);
                Ok(FileOpResult {
                    path,
                    trash_id: None,
                })
            }
            FileOp::Write { path, data } => {
                need_parent(&s, &path)?;
                free(&s, &path)?;
                s.files
                    .insert(path.clone(), String::from_utf8_lossy(&data).into_owned());
                Ok(FileOpResult {
                    path,
                    trash_id: None,
                })
            }
        }
    }
}

impl FileSource for FakeFs {
    fn list_files(&self, _: &str, _: &str, dir: &str, ign: bool) -> SourceFuture<DirListing> {
        let this = self.clone();
        let dir = dir.to_owned();
        this.0.borrow_mut().listed.push(dir.clone());
        let hold = this.0.borrow_mut().holds.pop_front();
        Box::pin(async move {
            if let Some(rx) = hold {
                return rx.await.map_err(|_| err("internal", "dropped"));
            }
            Self::listing(&this.0.borrow(), &dir, ign)
        })
    }

    fn list_all_files(&self, _: &str, _: &str) -> SourceFuture<FileList> {
        let paths = self.0.borrow().files.keys().cloned().collect();
        Box::pin(async move {
            Ok(FileList {
                paths,
                truncated: false,
            })
        })
    }

    fn read_file(&self, _: &str, _: &str, path: &str, _: u64) -> SourceFuture<FilePreview> {
        let s = self.0.borrow();
        let r = s
            .files
            .get(path)
            .map(|b| FilePreview {
                size: b.len() as u64,
                binary: b.contains('\0'),
                truncated: s.truncated.contains(path),
                text: if b.contains('\0') {
                    String::new()
                } else {
                    b.clone()
                },
            })
            .ok_or_else(|| err("notFound", format!("\"{path}\" not found")));
        Box::pin(async move { r })
    }

    fn file_op(&self, _: &str, _: &str, op: FileOp) -> SourceFuture<FileOpResult> {
        let r = self.apply(op);
        Box::pin(async move { r })
    }

    fn upload_to_worktree(
        &self,
        _: &str,
        _: &str,
        dir: &str,
        paths: Vec<String>,
    ) -> SourceFuture<Vec<DroppedFile>> {
        self.0
            .borrow_mut()
            .uploads
            .push((dir.to_owned(), paths.clone()));
        let out = paths
            .into_iter()
            .map(|source| {
                let rel = join_path(dir, base_name(&source));
                match self.apply(FileOp::Write {
                    path: rel.clone(),
                    data: b"x".to_vec(),
                }) {
                    Ok(_) => DroppedFile {
                        source,
                        path: Some(rel),
                        error: None,
                    },
                    Err(e) => DroppedFile {
                        source,
                        path: None,
                        error: Some(e.message),
                    },
                }
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }

    fn download_file(&self, _: &str, _: &str, path: &str, _: String) -> SourceFuture<u64> {
        let n = self.0.borrow().files.get(path).map(|b| b.len() as u64);
        Box::pin(async move { n.ok_or_else(|| err("notFound", "gone")) })
    }

    fn save_file(
        &self,
        _: &str,
        _: &str,
        path: &str,
        data: Vec<u8>,
        expected: Option<String>,
    ) -> SourceFuture<FileSaveResult> {
        let mut s = self.0.borrow_mut();
        let now = s.files.get(path).map(|b| content_hash(b.as_bytes()));
        let r = if expected.is_some() && expected != now {
            FileSaveResult::Changed { hash: now }
        } else {
            let hash = content_hash(&data);
            let size = data.len() as u64;
            s.files
                .insert(path.to_owned(), String::from_utf8(data).expect("UTF-8"));
            s.saves.push(path.to_owned());
            FileSaveResult::Saved { hash, size }
        };
        Box::pin(async move { Ok(r) })
    }
}

const H: &str = "h";
const W: &str = "/w";

fn key() -> String {
    ws_key(H, W)
}

/// The app state plus a [`Files`] over `fs`.
pub(crate) fn files_over(cx: &mut TestAppContext, fs: &FakeFs) -> (AppState, Entity<Files>) {
    let state = app(cx);
    let files = cx.update(|cx| {
        Files::new_entity(
            Rc::new(fs.clone()),
            state.prefs.clone(),
            state.store.clone(),
            state.toaster.clone(),
            cx,
        )
    });
    (state, files)
}

fn listing(names: &[&str]) -> DirListing {
    DirListing {
        entries: names
            .iter()
            .map(|n| FileEntry {
                name: n.trim_end_matches('/').to_owned(),
                kind: if n.ends_with('/') {
                    FileKind::Dir
                } else {
                    FileKind::File
                },
                size: 1,
                ignored: false,
            })
            .collect(),
        truncated: false,
    }
}

fn expanded(state: &AppState, cx: &TestAppContext) -> Option<Vec<String>> {
    cx.read(|cx| {
        state
            .prefs
            .read(cx)
            .get()
            .expanded_dirs
            .get(&key())
            .cloned()
    })
}

fn status(files: &Entity<Files>, dir: &str, cx: &TestAppContext) -> Option<&'static str> {
    cx.read(|cx| {
        files.read(cx).dir(H, W, dir).map(|l| match l {
            Loadable::Loading => "loading",
            Loadable::Ok(_) => "ok",
            Loadable::Error { .. } => "error",
        })
    })
}

fn names(files: &Entity<Files>, dir: &str, cx: &TestAppContext) -> Option<Vec<String>> {
    cx.read(|cx| {
        files
            .read(cx)
            .dir(H, W, dir)
            .and_then(|l| l.ok())
            .map(|l| l.entries.iter().map(|e| e.name.clone()).collect())
    })
}

// ── files.test.ts ────────────────────────────────────────────────────────

#[gpui::test]
async fn loads_a_level_once_and_remembers_expanded_dirs_per_worktree(cx: &mut TestAppContext) {
    let fs = FakeFs::with(&[("a", ""), ("src/main.rs", "")]);
    let (state, files) = files_over(cx, &fs);
    files
        .update(cx, |f, cx| f.load_dir(H, W, "", false, cx))
        .await;
    files
        .update(cx, |f, cx| f.load_dir(H, W, "", false, cx))
        .await;
    assert_eq!(fs.0.borrow().listed, [""]);

    files.update(cx, |f, cx| f.toggle_dir(H, W, "src", cx));
    cx.run_until_parked();
    assert_eq!(status(&files, "src", cx), Some("ok"));
    assert_eq!(expanded(&state, cx), Some(vec!["src".to_owned()]));
    files.update(cx, |f, cx| f.toggle_dir(H, W, "src", cx));
    assert_eq!(expanded(&state, cx), None);
}

#[gpui::test]
async fn refresh_reloads_visible_dirs_and_forgets_deleted_ones(cx: &mut TestAppContext) {
    let fs = FakeFs::with(&[("src/old/x", "")]);
    let (state, files) = files_over(cx, &fs);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.expanded_dirs.insert(
                key(),
                vec!["src".into(), "src/old".into(), "hidden/below".into()],
            );
        })
    });
    {
        let mut s = fs.0.borrow_mut();
        s.dirs.remove("src/old");
        s.files.remove("src/old/x");
    }
    files.update(cx, |f, cx| f.refresh_files(H, W, cx)).await;
    cx.run_until_parked();
    let mut listed = fs.0.borrow().listed.clone();
    listed.sort();
    // `hidden/below` is under a collapsed parent: not fetched.
    assert_eq!(listed, ["", "src", "src/old"]);
    assert_eq!(
        expanded(&state, cx),
        Some(vec!["src".to_owned(), "hidden/below".to_owned()])
    );
}

#[gpui::test]
async fn reopening_a_folder_after_a_refresh_loads_its_remembered_subfolders(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::with(&[("src/nested/x", "")]);
    let (_state, files) = files_over(cx, &fs);
    files.update(cx, |f, cx| {
        f.toggle_dir(H, W, "src", cx);
        f.toggle_dir(H, W, "src/nested", cx);
    });
    cx.run_until_parked();
    assert_eq!(status(&files, "src/nested", cx), Some("ok"));
    files.update(cx, |f, cx| f.toggle_dir(H, W, "src", cx));
    files.update(cx, |f, cx| f.refresh_files(H, W, cx)).await;
    assert_eq!(status(&files, "src/nested", cx), None);

    fs.0.borrow_mut().listed.clear();
    files.update(cx, |f, cx| f.toggle_dir(H, W, "src", cx));
    cx.run_until_parked();
    assert_eq!(status(&files, "src/nested", cx), Some("ok"));
    let mut listed = fs.0.borrow().listed.clone();
    listed.sort();
    assert_eq!(listed, ["src", "src/nested"]);
}

#[gpui::test]
fn reveals_every_ancestor_of_a_picked_file(cx: &mut TestAppContext) {
    let fs = FakeFs::default();
    let (state, files) = files_over(cx, &fs);
    files.update(cx, |f, cx| f.reveal_path(H, W, "a/b/c.txt", cx));
    let mut e = expanded(&state, cx).unwrap();
    e.sort();
    assert_eq!(e, ["a", "a/b"]);
}

#[gpui::test]
async fn drops_a_stale_reply(cx: &mut TestAppContext) {
    let fs = FakeFs::default();
    let (_state, files) = files_over(cx, &fs);
    let first_reply = fs.hold();
    let second_reply = fs.hold();
    let first = files.update(cx, |f, cx| f.load_dir(H, W, "", false, cx));
    let second = files.update(cx, |f, cx| f.load_dir(H, W, "", true, cx));
    second_reply.send(listing(&["new"])).unwrap();
    second.await;
    first_reply.send(listing(&["old"])).unwrap();
    first.await;
    assert_eq!(names(&files, "", cx), Some(vec!["new".to_owned()]));
}

#[test]
fn joins_and_splits_worktree_relative_paths() {
    assert_eq!(join_path("", "a"), "a");
    assert_eq!(join_path("a/b", "c"), "a/b/c");
    assert_eq!(parent_dir("a/b/c"), "a/b");
    assert_eq!(parent_dir("a"), "");
    assert!(is_under("a/b", "a") && is_under("a", "a") && is_under("x", ""));
    assert!(!is_under("ab", "a"));
}

#[test]
fn lists_visible_rows_in_tree_order_for_range_selection() {
    let ok = |names: &[&str]| Loadable::Ok(listing(names));
    let dirs: DirListings = [
        ("", ok(&["src/", "docs/", "a"])),
        ("src", ok(&["bin/", "main.rs"])),
        ("src/bin", ok(&["x.rs"])),
        ("docs", ok(&["b.md"])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let rows = visible_rows(Some(&dirs), &["src".into(), "src/bin".into()]);
    let got: Vec<String> = rows
        .iter()
        .map(|r| format!("{}:{}", r.depth, r.path))
        .collect();
    assert_eq!(
        got,
        [
            "0:src",
            "1:src/bin",
            "2:src/bin/x.rs",
            "1:src/main.rs",
            "0:docs",
            "0:a"
        ]
    );
}

#[gpui::test]
fn expanded_folders_follow_a_move_or_are_forgotten(cx: &mut TestAppContext) {
    let fs = FakeFs::default();
    let (state, files) = files_over(cx, &fs);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.expanded_dirs.insert(
                key(),
                ["src", "src/bin", "srcx", "docs"]
                    .map(String::from)
                    .to_vec(),
            );
        })
    });
    files.update(cx, |f, cx| {
        f.move_expanded(H, W, "src", Some("lib/src"), cx)
    });
    assert_eq!(
        expanded(&state, cx).unwrap(),
        ["lib/src", "lib/src/bin", "srcx", "docs"]
    );
    files.update(cx, |f, cx| f.move_expanded(H, W, "lib/src", None, cx));
    assert_eq!(expanded(&state, cx).unwrap(), ["srcx", "docs"]);
}

#[gpui::test]
async fn ignored_files_show_only_when_asked(cx: &mut TestAppContext) {
    let fs = FakeFs::mock();
    let (_state, files) = files_over(cx, &fs);
    files
        .update(cx, |f, cx| f.load_dir(H, W, "", false, cx))
        .await;
    assert!(
        !names(&files, "", cx)
            .unwrap()
            .contains(&"debug.log".to_owned())
    );
    files.update(cx, |f, cx| f.set_show_ignored(true, Some((H, W)), cx));
    cx.run_until_parked();
    let shown = names(&files, "", cx).unwrap();
    assert!(shown.contains(&"debug.log".to_owned()) && shown.contains(&"target".to_owned()));
}

// ── fileops.test.ts ──────────────────────────────────────────────────────

#[test]
fn names_copies_like_finder() {
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    assert_eq!(copy_name("a.txt", &set(&[]), false), "a copy.txt");
    assert_eq!(
        copy_name("a.txt", &set(&["a copy.txt", "a copy 2.txt"]), false),
        "a copy 3.txt"
    );
    assert_eq!(copy_name(".env", &set(&[]), false), ".env copy");
    assert_eq!(copy_name("lib.v2", &set(&[]), true), "lib.v2 copy");
}

#[test]
fn rejects_names_the_daemon_would() {
    for bad in ["", "  ", "a/b", ".", "..", ".git", ".GIT"] {
        assert!(name_error(bad).is_some(), "{bad:?}");
    }
    assert!(name_error(".gitignore").is_none());
}

#[test]
fn keeps_only_top_level_paths() {
    let paths: Vec<String> = ["a", "a/b", "ab", "c/d", "c/d/e", "a"]
        .map(String::from)
        .to_vec();
    assert_eq!(top_level(&paths), ["a", "ab", "c/d"]);
}

#[gpui::test]
fn gates_on_the_daemon_version(cx: &mut TestAppContext) {
    assert!(version_at_least("0.1.15", "0.1.15"));
    assert!(version_at_least("0.2.0", "0.1.15"));
    assert!(!version_at_least("0.1.14", "0.1.15"));
    assert!(!version_at_least("0.1.9", "0.1.15"));
    let state = app(cx);
    state.store.update(cx, |s, _| {
        for (id, v) in [("h", "0.1.14"), ("n", "0.1.15")] {
            let view = crate::models::store::HostView {
                host_id: id.into(),
                label: id.into(),
                state: civet_client::events::HostState::Connected,
                transport: None,
                daemon_version: Some(v.into()),
                instance_id: None,
                upgrade: None,
                rtt_ms: None,
                message: None,
                bootstrap: None,
                error_code: None,
            };
            s.hosts.insert(id.into(), view);
        }
    });
    cx.read(|cx| {
        let s = state.store.read(cx);
        assert!(!crate::models::fileops::file_ops_supported(s, "h"));
        assert!(crate::models::fileops::file_ops_supported(s, "n"));
        assert!(!crate::models::fileops::file_ops_supported(s, "missing"));
    });
}

fn tab_paths(state: &AppState, cx: &TestAppContext) -> Vec<String> {
    cx.read(|cx| {
        state
            .store
            .read(cx)
            .workspaces
            .get(&key())
            .map(|w| {
                w.tabs
                    .iter()
                    .map(|t| match t {
                        Tab::File(f) => f.path.clone(),
                        Tab::Panes(_) | Tab::Browser(_) | Tab::Server(_) => "?".into(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

async fn setup(cx: &mut TestAppContext) -> (FakeFs, AppState, Entity<Files>) {
    let fs = FakeFs::mock();
    let (state, files) = files_over(cx, &fs);
    files
        .update(cx, |f, cx| f.load_dir(H, W, "", false, cx))
        .await;
    (fs, state, files)
}

fn last_toast(state: &AppState, cx: &TestAppContext) -> kit::toasts::Toast {
    cx.read(|cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .last()
            .cloned()
            .unwrap()
    })
}

#[gpui::test]
async fn creates_opens_and_lists_a_new_file_right_away(cx: &mut TestAppContext) {
    let (_fs, state, files) = setup(cx).await;
    let made = files
        .update(cx, |f, cx| {
            f.create_entry(H, W, "docs", "new.md", FileKind::File, cx)
        })
        .await;
    assert_eq!(made.as_deref(), Some("docs/new.md"));
    assert!(expanded(&state, cx).unwrap().contains(&"docs".to_owned()));
    cx.run_until_parked();
    assert!(
        names(&files, "docs", cx)
            .unwrap()
            .contains(&"new.md".to_owned())
    );
    assert_eq!(tab_paths(&state, cx), ["docs/new.md"]);
}

#[gpui::test]
async fn renames_and_moves_tabs_and_expanded_folders_follow(cx: &mut TestAppContext) {
    let (_fs, state, files) = setup(cx).await;
    state.store.update(cx, |s, cx| {
        s.open_file_tab(H, W, "crates/civetd/src/main.rs", false, cx)
    });
    files.update(cx, |f, cx| f.expand_dir(H, W, "crates/civetd/src", cx));
    cx.run_until_parked();
    files
        .update(cx, |f, cx| {
            f.rename_entry(H, W, "crates/civetd", "daemon", cx)
        })
        .await;
    assert_eq!(tab_paths(&state, cx), ["crates/daemon/src/main.rs"]);
    let e = expanded(&state, cx).unwrap();
    for d in ["crates", "crates/daemon", "crates/daemon/src"] {
        assert!(e.contains(&d.to_owned()), "{e:?}");
    }
    let paths = ["crates/daemon", "crates/daemon/src"].map(String::from);
    files
        .update(cx, |f, cx| f.move_entries(H, W, &paths, "", cx))
        .await;
    assert_eq!(tab_paths(&state, cx), ["daemon/src/main.rs"]);
    cx.run_until_parked();
    assert!(
        names(&files, "", cx)
            .unwrap()
            .contains(&"daemon".to_owned())
    );
    assert!(
        !names(&files, "crates", cx)
            .unwrap()
            .contains(&"daemon".to_owned())
    );
}

#[gpui::test]
async fn duplicates_next_to_itself_and_pastes_a_copy_or_a_cut(cx: &mut TestAppContext) {
    let (fs, _state, files) = setup(cx).await;
    let d = files
        .update(cx, |f, cx| f.duplicate_entry(H, W, "README.md", cx))
        .await;
    assert_eq!(d.as_deref(), Some("README copy.md"));
    let d = files
        .update(cx, |f, cx| f.duplicate_entry(H, W, "README.md", cx))
        .await;
    assert_eq!(d.as_deref(), Some("README copy 2.md"));
    let clip = |paths: &[&str], mode| FileClip {
        host_id: H.into(),
        worktree: W.into(),
        paths: paths.iter().map(|s| s.to_string()).collect(),
        mode,
    };
    files.update(cx, |f, cx| {
        f.set_clip(Some(clip(&["Cargo.toml"], ClipMode::Copy)), cx)
    });
    files
        .update(cx, |f, cx| f.paste_entries(H, W, "docs", cx))
        .await;
    files
        .update(cx, |f, cx| f.paste_entries(H, W, "docs", cx))
        .await;
    assert!(fs.has("docs/Cargo.toml"));
    assert!(fs.has("docs/Cargo copy.toml"));
    files.update(cx, |f, cx| {
        f.set_clip(Some(clip(&["README.md"], ClipMode::Cut)), cx)
    });
    files
        .update(cx, |f, cx| f.paste_entries(H, W, "scripts", cx))
        .await;
    assert!(cx.read(|cx| files.read(cx).clip.is_none()));
    assert!(fs.has("scripts/README.md"));
    assert!(!fs.has("README.md"));
}

#[gpui::test]
async fn deletes_to_the_trash_closes_tabs_and_undo_restores(cx: &mut TestAppContext) {
    let (fs, state, files) = setup(cx).await;
    state.store.update(cx, |s, cx| {
        s.open_file_tab(H, W, "docs/INTERFACES.md", false, cx)
    });
    let paths = ["docs", "docs/logo.png", "Cargo.toml"].map(String::from);
    files
        .update(cx, |f, cx| f.trash_entries(H, W, &paths, cx))
        .await;
    assert!(tab_paths(&state, cx).is_empty());
    cx.run_until_parked();
    assert!(!names(&files, "", cx).unwrap().contains(&"docs".to_owned()));
    let toast = last_toast(&state, cx);
    assert_eq!(toast.title.as_ref(), "Deleted 2 items");
    let action = toast.action.unwrap();
    let vcx = cx.add_empty_window();
    vcx.update(|window, cx| (action.run)(window, cx));
    vcx.run_until_parked();
    let shown = names(&files, "", vcx).unwrap();
    assert!(shown.contains(&"docs".to_owned()) && shown.contains(&"Cargo.toml".to_owned()));
    assert!(fs.has("docs/logo.png"));
}

#[gpui::test]
async fn reports_a_refused_op_as_a_readable_toast(cx: &mut TestAppContext) {
    let (_fs, state, files) = setup(cx).await;
    let r = files
        .update(cx, |f, cx| {
            f.rename_entry(H, W, "Cargo.toml", "README.md", cx)
        })
        .await;
    assert!(r.is_none());
    let toast = last_toast(&state, cx);
    assert_eq!(toast.kind, kit::toasts::ToastKind::Error);
    assert_eq!(toast.title.as_ref(), "Could not rename Cargo.toml");
    assert!(toast.body.unwrap().contains("already exists"));
    let moved = files
        .update(cx, |f, cx| {
            f.move_entries(H, W, &["docs".into()], "docs/x", cx)
        })
        .await;
    assert!(moved.is_empty());
    assert_eq!(last_toast(&state, cx).title.as_ref(), "Could not move docs");
}

#[gpui::test]
async fn uploads_dropped_files_into_a_folder(cx: &mut TestAppContext) {
    let (fs, state, files) = setup(cx).await;
    files
        .update(cx, |f, cx| {
            f.upload_into(
                H,
                W,
                "docs",
                vec!["/tmp/a.png".into(), "/tmp/b.txt".into()],
                cx,
            )
        })
        .await;
    assert!(fs.has("docs/a.png") && fs.has("docs/b.txt"));
    assert_eq!(
        last_toast(&state, cx).title.as_ref(),
        "Uploaded 2 items to docs"
    );
    files
        .update(cx, |f, cx| {
            f.upload_into(H, W, "", vec!["/x/README.md".into()], cx)
        })
        .await;
    assert_eq!(
        last_toast(&state, cx).title.as_ref(),
        "Could not upload README.md"
    );
}

#[gpui::test]
async fn paste_works_within_one_worktree(cx: &mut TestAppContext) {
    let (_fs, state, files) = setup(cx).await;
    files.update(cx, |f, cx| {
        f.set_clip(
            Some(FileClip {
                host_id: H.into(),
                worktree: "/other".into(),
                paths: vec!["a".into()],
                mode: ClipMode::Copy,
            }),
            cx,
        )
    });
    let r = files
        .update(cx, |f, cx| f.paste_entries(H, W, "", cx))
        .await;
    assert!(r.is_empty());
    assert_eq!(
        last_toast(&state, cx).title.as_ref(),
        "Paste works within one worktree"
    );
}

#[gpui::test]
async fn previews_load_and_the_source_toggle_flips(cx: &mut TestAppContext) {
    let (_fs, _state, files) = setup(cx).await;
    files
        .update(cx, |f, cx| f.load_preview(H, W, "Cargo.toml", false, cx))
        .await;
    let k = file_key(H, W, "Cargo.toml");
    cx.read(|cx| {
        let p = files.read(cx).previews.get(&k).cloned().unwrap();
        assert!(p.ok().unwrap().text.starts_with("[workspace]"));
    });
    files.update(cx, |f, cx| f.toggle_source(&k, cx));
    assert!(cx.read(|cx| files.read(cx).show_source.contains(&k)));
    files.update(cx, |f, cx| f.toggle_source(&k, cx));
    assert!(cx.read(|cx| !files.read(cx).show_source.contains(&k)));
}
