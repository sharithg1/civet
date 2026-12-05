//! Editing file tabs, as methods of [`Files`]: a [`FileBuffer`] per file
//! being edited (its editor, and the host's contents it started from),
//! saving it with `save_file` (civetd >= [`SAVE_FILE_MIN_DAEMON_VERSION`];
//! older daemons keep tabs read-only), and what decides whether a file may
//! be edited at all ([`read_only`]).
//!
//! - A buffer outlives its [`crate::views::file_view::FileView`] (only the
//!   active tab's view is mounted), so switching tabs keeps edits, undo
//!   history and the cursor. It goes when its tab closes (the store asks
//!   before closing a tab with unsaved edits) or the file is renamed away.
//! - `base` is the file as last read or saved: what the host has, as far as
//!   the app knows. A save sends its [`content_hash`]; when the host's copy
//!   no longer matches (an agent edited it), nothing is written and the
//!   buffer gets a [`Conflict`] for the user to settle (overwrite, or reload
//!   and lose the edits). A reload that finds the file changed does the
//!   same while there are unsaved edits; without any, the view takes the
//!   new text.
//! - Dirty files are mirrored into [`Store::dirty_files`] (tab dot, close
//!   guard); a preview tab is pinned once edited so the next preview does
//!   not replace it.

use std::borrow::Cow;

use civet_proto::{FilePreview, FileSaveResult, content_hash};
use gpui::{App, Context, Entity, Task};
use gpui_component::input::{EditorState, TabSize};

use super::{Files, file_key, is_under};
use crate::models::fileops::version_at_least;
use crate::models::store::{Store, Tab, split_key};

/// Oldest civetd with `SaveFile` (editable file tabs).
pub const SAVE_FILE_MIN_DAEMON_VERSION: &str = civet_proto::SAVE_FILE_MIN_DAEMON_VERSION;

/// The host's daemon can save files (else file tabs stay read-only).
pub fn save_supported(store: &Store, host_id: &str) -> bool {
    store
        .host(host_id)
        .and_then(|h| h.daemon_version.as_deref())
        .is_some_and(|v| version_at_least(v, SAVE_FILE_MIN_DAEMON_VERSION))
}

/// Why a loaded file stays read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnly {
    /// Binary (not shown at all).
    Binary,
    /// Only its start was loaded.
    Truncated,
    /// Not valid UTF-8: saving the text shown would change bytes the user
    /// never saw.
    NotUtf8,
    /// The host's daemon predates `SaveFile`.
    OldDaemon,
}

/// Why `file` can't be edited (None: it can). A file is edited only when
/// it was loaded whole as text, and the daemon can save it.
pub fn read_only(file: &FilePreview, save_supported: bool) -> Option<ReadOnly> {
    if file.binary {
        Some(ReadOnly::Binary)
    } else if file.truncated {
        Some(ReadOnly::Truncated)
    } else if file.text.contains('\u{FFFD}') {
        // The daemon replaced invalid sequences (or the file really holds
        // U+FFFD, which can't be told apart): read-only either way.
        Some(ReadOnly::NotUtf8)
    } else if !save_supported {
        Some(ReadOnly::OldDaemon)
    } else {
        None
    }
}

/// The host's copy no longer is what the edits started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// It changed.
    Changed,
    /// It was deleted.
    Deleted,
}

/// A file being edited.
pub struct FileBuffer {
    /// The editor (shown by the file's tab).
    pub editor: Entity<EditorState>,
    /// The file as last read or saved.
    pub base: String,
    /// [`content_hash`] of `base`: what a save expects on the host.
    pub base_hash: String,
    /// The editor's text differs from `base`.
    pub dirty: bool,
    /// The host's copy changed under the edits.
    pub conflict: Option<Conflict>,
    /// A save is in flight.
    pub saving: bool,
}

impl std::fmt::Debug for FileBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileBuffer")
            .field("dirty", &self.dirty)
            .field("conflict", &self.conflict)
            .field("saving", &self.saving)
            .finish_non_exhaustive()
    }
}

impl FileBuffer {
    /// Whether saving the editor's text would write `base`: the same text,
    /// or (in a CRLF file) the same once [`with_line_endings`] gives the
    /// lines typed since a save their CRLF.
    fn matches_base(&self, cx: &App) -> bool {
        let editor = self.editor.read(cx);
        if *editor.text() == *self.base.as_str() {
            return true;
        }
        self.base.contains('\r') && with_line_endings(&self.base, &editor.value()) == self.base
    }
}

/// `text` with `base`'s line endings: if `base` breaks every line with
/// CRLF, the lines typed with a bare LF (Enter inserts `\n`) get CRLF too.
/// Anything else is left as typed.
pub fn with_line_endings<'a>(base: &str, text: &'a str) -> Cow<'a, str> {
    let crlf = base.matches("\r\n").count();
    if crlf == 0 || crlf != base.matches('\n').count() {
        return Cow::Borrowed(text);
    }
    let bare = text
        .match_indices('\n')
        .any(|(i, _)| !text[..i].ends_with('\r'));
    if !bare {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    Cow::Owned(out)
}

/// The indentation Tab inserts in `text`'s editor: hard tabs when more
/// lines start with a tab than with spaces (Makefiles, Go), else the
/// smallest space indent of 2 to 8 seen (4 when none).
pub fn indent_style(text: &str) -> TabSize {
    let (mut tabs, mut spaces, mut min) = (0usize, 0usize, usize::MAX);
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else if line.starts_with(' ') {
            let n = line.len() - line.trim_start_matches(' ').len();
            if n < line.len() {
                spaces += 1;
                if (2..=8).contains(&n) {
                    min = min.min(n);
                }
            }
        }
    }
    TabSize {
        tab_size: if min == usize::MAX { 4 } else { min },
        hard_tabs: tabs > spaces,
    }
}

/// (host, worktree, path) of a [`file_key`].
pub fn split_file_key(key: &str) -> (&str, &str, &str) {
    let (host, rest) = split_key(key);
    let (wt, path) = rest.split_once('\0').unwrap_or((rest, ""));
    (host, wt, path)
}

impl Files {
    /// The buffer of a file being edited.
    pub fn buffer(&self, key: &str) -> Option<&FileBuffer> {
        self.buffers.get(key)
    }

    /// Starts editing a file: `editor` holds `base`, the text just read.
    pub fn add_buffer(
        &mut self,
        key: &str,
        editor: Entity<EditorState>,
        base: String,
        cx: &mut Context<Self>,
    ) {
        let buffer = FileBuffer {
            editor,
            base_hash: content_hash(base.as_bytes()),
            base,
            dirty: false,
            conflict: None,
            saving: false,
        };
        self.buffers.insert(key.to_owned(), buffer);
        cx.notify();
    }

    /// The host's copy is now `base` and the editor shows it (a reload of
    /// a file without edits, or the user dropped theirs).
    pub fn rebase(&mut self, key: &str, base: String, cx: &mut Context<Self>) {
        let Some(b) = self.buffers.get_mut(key) else {
            return;
        };
        b.base_hash = content_hash(base.as_bytes());
        b.base = base;
        b.conflict = None;
        self.edited(key, cx);
        cx.notify();
    }

    /// Records (or clears) a conflict with the host's copy.
    pub fn set_conflict(&mut self, key: &str, conflict: Option<Conflict>, cx: &mut Context<Self>) {
        if let Some(b) = self.buffers.get_mut(key)
            && b.conflict != conflict
        {
            b.conflict = conflict;
            cx.notify();
        }
    }

    /// The editor of `key` changed: updates its dirty state (the store's
    /// too) and pins its tab once it has edits.
    pub fn edited(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(b) = self.buffers.get(key) else {
            return;
        };
        let dirty = !b.matches_base(cx);
        if dirty == b.dirty {
            return;
        }
        if let Some(b) = self.buffers.get_mut(key) {
            b.dirty = dirty;
        }
        let k = key.to_owned();
        self.store.update(cx, |s, cx| {
            s.set_file_dirty(&k, dirty, cx);
            if dirty {
                let (host, wt, path) = split_file_key(&k);
                s.pin_file_tab(host, wt, path, cx);
            }
        });
        cx.notify();
    }

    /// Stops editing a file (its edits are gone).
    pub fn drop_buffer(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.buffers.remove(key).is_some() {
            let k = key.to_owned();
            self.store
                .update(cx, |s, cx| s.set_file_dirty(&k, false, cx));
            cx.notify();
        }
    }

    /// Saves the editor's text to the host. Unless `overwrite`, the host's
    /// copy must still be `base` (else the buffer gets a [`Conflict`] and
    /// nothing is written). On success the saved text becomes `base` and
    /// the tab's preview, and an older read still in flight is dropped.
    pub fn save_buffer(&mut self, key: &str, overwrite: bool, cx: &mut Context<Self>) -> Task<()> {
        let Some(b) = self.buffers.get_mut(key) else {
            return Task::ready(());
        };
        if b.saving {
            return Task::ready(());
        }
        b.saving = true;
        let typed = b.editor.read(cx).value().to_string();
        let text = with_line_endings(&b.base, &typed).into_owned();
        let expected = (!overwrite).then(|| b.base_hash.clone());
        // The buffer, by its editor: a rename while the save is in flight
        // moves it to another key.
        let id = b.editor.entity_id();
        let (host, wt, path) = split_file_key(key);
        let call = self
            .source
            .save_file(host, wt, path, text.clone().into_bytes(), expected);
        let name = super::base_name(path).to_owned();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |f, cx| {
                let Some(key) = f
                    .buffers
                    .iter()
                    .find(|(_, b)| b.editor.entity_id() == id)
                    .map(|(k, _)| k.clone())
                else {
                    return;
                };
                // A read that started before the save is stale now.
                f.begin(format!("file\0{key}"));
                let Some(b) = f.buffers.get_mut(&key) else {
                    return;
                };
                b.saving = false;
                match result {
                    Ok(FileSaveResult::Saved { hash, size }) => {
                        b.base = text.clone();
                        b.base_hash = hash;
                        b.conflict = None;
                        f.previews.insert(
                            key.clone(),
                            super::Loadable::Ok(FilePreview {
                                size,
                                binary: false,
                                truncated: false,
                                text,
                            }),
                        );
                        f.edited(&key, cx);
                    }
                    Ok(FileSaveResult::Changed { hash }) => {
                        b.conflict = Some(match hash {
                            Some(_) => Conflict::Changed,
                            None => Conflict::Deleted,
                        });
                    }
                    Err(e) => f.toaster.error(cx, format!("Could not save {name}"), &e),
                }
                cx.notify();
            });
        })
    }

    /// Drops the buffers whose file tab is gone (closed, or closed with
    /// its deleted file).
    pub(super) fn prune_buffers(&mut self, store: &Entity<Store>, cx: &mut Context<Self>) {
        if self.buffers.is_empty() {
            return;
        }
        let open: std::collections::HashSet<String> = {
            let s = store.read(cx);
            s.workspaces
                .iter()
                .flat_map(|(ws, w)| {
                    w.tabs.iter().filter_map(move |t| match t {
                        Tab::File(f) if f.diff.is_none() => Some(format!("{ws}\0{}", f.path)),
                        _ => None,
                    })
                })
                .collect()
        };
        let gone: Vec<String> = self
            .buffers
            .keys()
            .filter(|k| !open.contains(*k))
            .cloned()
            .collect();
        for k in gone {
            self.drop_buffer(&k, cx);
        }
    }

    /// Buffers of `from` and anything under it follow a rename / move to
    /// `to` (before the store retargets their tabs).
    pub(crate) fn move_buffers(
        &mut self,
        host_id: &str,
        worktree: &str,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        let moved: Vec<(String, String)> = self
            .buffers
            .keys()
            .filter_map(|k| {
                let (h, w, p) = split_file_key(k);
                (h == host_id && w == worktree && is_under(p, from)).then(|| {
                    let np = format!("{to}{}", &p[from.len()..]);
                    (k.clone(), file_key(host_id, worktree, &np))
                })
            })
            .collect();
        for (old, new) in moved {
            if let Some(b) = self.buffers.remove(&old) {
                let dirty = b.dirty;
                self.buffers.insert(new.clone(), b);
                self.store.update(cx, |s, cx| {
                    s.set_file_dirty(&old, false, cx);
                    s.set_file_dirty(&new, dirty, cx);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(text: &str) -> FilePreview {
        FilePreview {
            size: text.len() as u64,
            binary: false,
            truncated: false,
            text: text.into(),
        }
    }

    #[test]
    fn only_whole_utf8_text_on_a_new_daemon_is_editable() {
        assert_eq!(read_only(&preview("fn main() {}\n"), true), None);
        assert_eq!(read_only(&preview("x"), false), Some(ReadOnly::OldDaemon));
        let mut p = preview("a");
        p.truncated = true;
        assert_eq!(read_only(&p, true), Some(ReadOnly::Truncated));
        let mut p = preview("");
        p.binary = true;
        assert_eq!(read_only(&p, true), Some(ReadOnly::Binary));
        assert_eq!(
            read_only(&preview("caf\u{FFFD}"), true),
            Some(ReadOnly::NotUtf8)
        );
    }

    #[test]
    fn crlf_files_keep_crlf() {
        assert_eq!(
            with_line_endings("a\r\nb\r\n", "a\r\nx\nb\r\n"),
            "a\r\nx\r\nb\r\n"
        );
        // Already CRLF throughout: untouched (borrowed).
        assert!(matches!(
            with_line_endings("a\r\n", "a\r\nb\r\n"),
            Cow::Borrowed(_)
        ));
        // LF or mixed files keep what was typed.
        assert_eq!(with_line_endings("a\nb\n", "a\nx\n"), "a\nx\n");
        assert_eq!(with_line_endings("a\r\nb\n", "a\nx\n"), "a\nx\n");
        assert_eq!(with_line_endings("", "a\n"), "a\n");
    }

    #[test]
    fn indentation_follows_the_file() {
        let t = indent_style("all:\n\tcargo build\n\tcargo test\n");
        assert!(t.hard_tabs);
        let t = indent_style("fn a() {\n  b();\n    c();\n}\n");
        assert_eq!((t.tab_size, t.hard_tabs), (2, false));
        let t = indent_style("/**\n * doc\n */\nfn a() {\n    b();\n}\n");
        assert_eq!((t.tab_size, t.hard_tabs), (4, false));
        assert_eq!(indent_style("plain\n").tab_size, 4);
    }

    #[test]
    fn file_keys_split() {
        let k = file_key("h", "/w/t", "src/a.rs");
        assert_eq!(split_file_key(&k), ("h", "/w/t", "src/a.rs"));
    }
}
