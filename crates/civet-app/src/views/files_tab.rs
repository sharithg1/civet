//! FilesTab.tsx: the right panel's Files tab. The worktree's tree, read from
//! the daemon a directory level at a time (gitignored files hidden unless
//! the eye toggle is on) and a quick-open filter over every file. Clicking
//! a file opens it read-only in a tab of its own ([`super::file_view`]); the
//! active one is selected in the tree.
//!
//! With a new enough daemon ([`crate::models::fileops`]) the tree also
//! manages files: new file / folder and rename with an inline name field,
//! duplicate, delete (to the daemon's trash, Undo in the toast), cut / copy
//! / paste, drag to move (⌥ to copy), Finder drops onto a folder
//! (lib/file-drop.ts; GPUI's `ExternalPaths`) and download. ⌘/⇧ click
//! selects several entries; keys: ↑↓ ←→, Enter / F2 rename, ⌘⌫ delete,
//! ⌘X ⌘C ⌘V, Esc.
//!
//! Right-click a row (or empty space, for the root) for these and to copy
//! its path or open a Terminal tab there. The tree refreshes when the tab
//! is shown, when the window regains focus, on the refresh button and right
//! after each change made here; there is no file watching.

use std::time::{Duration, Instant};

use civet_proto::{FileEntry, FileKind};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, Entity, ExternalPaths, FocusHandle,
    Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle,
    SharedString, Subscription, WeakEntity, Window, div, px,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};

use super::chrome::{IconName, icon, icon_button, tooltip};
use super::file_view::{abs_path, copy_with_toast, format_bytes};
use crate::app_state::AppState;
use crate::logic::fuzzy::{FUZZY_LIMIT, FuzzyMatch, fuzzy_filter};
use crate::models::fileops::{
    ClipMode, FILE_OPS_MIN_DAEMON_VERSION, FileClip, download_entry, label, name_error,
    version_at_least,
};
use crate::models::files::{DirListings, Files, Loadable, is_under, join_path, parent_dir};
use crate::models::layout::ConfirmRequest;
use crate::models::store::{Tab, ws_key};
use crate::theme::{ActivePalette as _, Palette, text};

/// Window focus refreshes at most this often (`FOCUS_REFRESH_MS`).
const FOCUS_REFRESH: Duration = Duration::from_millis(2000);

/// A file-type icon for a path, by name / extension (`FileIcon`, the
/// `ICONS` table).
pub fn file_icon(path: &str) -> IconName {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let has = |list: &[&str]| list.contains(&ext);
    if ext == "lock" || name == "package-lock.json" || name == "pnpm-lock.yaml" {
        IconName::FileLock
    } else if has(&["json", "jsonc", "json5"]) {
        IconName::FileBraces
    } else if has(&["md", "mdx", "txt", "rst", "adoc"])
        || ["readme", "license", "changelog", "notice"].contains(&name.as_str())
    {
        IconName::FileText
    } else if has(&[
        "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "bmp", "tif", "tiff", "avif",
    ]) {
        IconName::FileImage
    } else if has(&[
        "zip", "tar", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar", "jar",
    ]) {
        IconName::FileArchive
    } else if has(&["sh", "bash", "zsh", "fish", "ps1", "bat", "cmd"]) {
        IconName::FileTerminal
    } else if has(&[
        "toml",
        "yaml",
        "yml",
        "ini",
        "cfg",
        "conf",
        "env",
        "editorconfig",
        "properties",
        "plist",
    ]) || [".gitignore", ".gitattributes", "dockerfile", "makefile"]
        .contains(&name.as_str())
        || name.starts_with(".env")
    {
        IconName::FileCog
    } else if has(&[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rb", "java", "kt", "swift", "c",
        "h", "cc", "cpp", "hpp", "m", "mm", "cs", "php", "lua", "zig", "ex", "exs", "erl", "hs",
        "scala", "sql", "html", "css", "scss", "vue", "svelte",
    ]) {
        IconName::FileCode
    } else {
        IconName::File
    }
}

/// `EntryIcon`.
pub fn entry_icon(entry: &FileEntry, open: bool) -> IconName {
    match entry.kind {
        FileKind::Dir if open => IconName::FolderOpen,
        FileKind::Dir => IconName::Folder,
        FileKind::Symlink => IconName::FileSymlink,
        FileKind::File => file_icon(&entry.name),
    }
}

/// The inline name field's job (`Editing`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Editing {
    Create { dir: String, kind: FileKind },
    Rename { path: String },
}

/// Right-clicked entries (none: the root).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuTarget {
    pub paths: Vec<String>,
    pub dir: bool,
}

/// Rows dragged in the tree (to move, ⌥ to copy).
#[derive(Debug, Clone)]
pub struct TreeDrag {
    pub paths: Vec<String>,
}

/// The ghost under the pointer while dragging rows.
struct DragGhost {
    label: String,
    offset: Point<Pixels>,
}

impl Render for DragGhost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        let copy = window.modifiers().alt;
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(10.))
            .child(
                div()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.muted)
                    .px(px(6.))
                    .py(px(2.))
                    .text_size(text::XS)
                    .text_color(p.body)
                    .shadow_md()
                    .child(format!(
                        "{}{}",
                        self.label,
                        if copy { " (copy)" } else { "" }
                    )),
            )
    }
}

/// The inline name field.
struct NameField {
    input: Entity<InputState>,
    initial: String,
    /// The text last seen (Enter also sends a Change, with none).
    last: String,
    error: Option<&'static str>,
    done: bool,
    _sub: Subscription,
}

/// One line of the tree as drawn.
#[derive(Debug, Clone)]
enum Item {
    Row {
        path: String,
        entry: FileEntry,
        depth: usize,
        open: bool,
    },
    Rename {
        entry: FileEntry,
        depth: usize,
        open: bool,
    },
    New {
        depth: usize,
        kind: FileKind,
    },
    Status {
        text: String,
        error: bool,
        /// `textPad`: lined up with the names; None: `px-3`.
        pad: Option<f32>,
    },
}

/// `6 + depth * 12`.
fn row_pad(depth: usize) -> f32 {
    6. + depth as f32 * 12.
}

/// The Files tab of the right panel's worktree.
pub struct FilesTab {
    host: String,
    worktree: String,
    /// The worktree's absolute path on the host.
    root: String,
    connected: bool,
    /// A folder project's root: nothing is gitignored, no terminals.
    folder: bool,
    files: Entity<Files>,
    query: Entity<InputState>,
    query_text: String,
    matches: Vec<FuzzyMatch>,
    sel: usize,
    /// Selected rows; `anchor` is the last one clicked (⇧ ranges, keys).
    selection: Vec<String>,
    anchor: Option<String>,
    editing: Option<Editing>,
    name: Option<NameField>,
    menu: MenuTarget,
    /// A row took this right-click (else the root did).
    menu_from_row: bool,
    /// No row tooltips until the pointer enters a row again: the menu
    /// opens at the pointer, so the right-clicked row stays hovered and
    /// its tooltip would cover the menu's first item.
    tips_off: bool,
    focus: FocusHandle,
    /// The folder a drag would drop into ("" the root).
    drop_target: Option<String>,
    /// The pointer is over the tree (this drag move).
    in_tree: bool,
    /// The active file tab's path (the selection follows it).
    active_file: Option<String>,
    last_refresh: Instant,
    scroll: ScrollHandle,
    /// Paths of the drawn items, by child index (to scroll to a row).
    drawn: Vec<Option<String>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for FilesTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesTab")
            .field("host", &self.host)
            .field("worktree", &self.worktree)
            .field("selection", &self.selection)
            .field("query", &self.query_text)
            .finish_non_exhaustive()
    }
}

impl Focusable for FilesTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FilesTab {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Go to file…"));
        let subs = vec![
            cx.subscribe_in(
                &query,
                window,
                |this, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        this.query_text = input.read(cx).value().to_string();
                        this.sel = 0;
                        this.load_all(cx);
                        this.rematch(cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(m) = this.matches.get(this.sel) {
                            let path = m.path.clone();
                            this.pick(&path, window, cx);
                        }
                    }
                    _ => {}
                },
            ),
            cx.observe(&state.files, |this, _, cx| {
                this.rematch(cx);
                cx.notify();
            }),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
            cx.observe(&state.store, |this, _, cx| {
                this.follow_active(cx);
                cx.notify();
            }),
            // Back in focus: refresh (at most every 2 s).
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active()
                    && this.connected
                    && !this.host.is_empty()
                    && this.last_refresh.elapsed() >= FOCUS_REFRESH
                {
                    this.refresh(cx);
                }
            }),
        ];
        Self {
            host: String::new(),
            worktree: String::new(),
            root: String::new(),
            connected: false,
            folder: false,
            files: state.files.clone(),
            query,
            query_text: String::new(),
            matches: Vec::new(),
            sel: 0,
            selection: Vec::new(),
            anchor: None,
            editing: None,
            name: None,
            menu: MenuTarget::default(),
            menu_from_row: false,
            tips_off: false,
            focus: cx.focus_handle(),
            drop_target: None,
            in_tree: false,
            active_file: None,
            last_refresh: Instant::now(),
            scroll: ScrollHandle::new(),
            drawn: Vec::new(),
            _subs: subs,
        }
    }

    /// Shows `worktree` (`root` its path on the host). Another worktree
    /// starts over; a (re)connect refreshes.
    pub fn set_target(
        &mut self,
        host: &str,
        worktree: &str,
        root: &str,
        connected: bool,
        folder: bool,
        cx: &mut Context<Self>,
    ) {
        let moved = self.host != host || self.worktree != worktree;
        let reconnected = connected && !self.connected;
        if !moved
            && !reconnected
            && self.root == root
            && self.folder == folder
            && self.connected == connected
        {
            return;
        }
        if moved {
            self.selection.clear();
            self.anchor = None;
            self.editing = None;
            self.name = None;
            self.active_file = None;
        }
        self.host = host.to_owned();
        self.worktree = worktree.to_owned();
        self.root = root.to_owned();
        self.connected = connected;
        self.folder = folder;
        if connected && (moved || reconnected) {
            self.refresh(cx);
            self.load_all(cx);
        }
        self.follow_active(cx);
        self.rematch(cx);
        cx.notify();
    }

    // ── Accessors (tests, the right panel) ───────────────────────────────

    pub fn selection(&self) -> &[String] {
        &self.selection
    }

    pub fn editing(&self) -> Option<&Editing> {
        self.editing.as_ref()
    }

    pub fn matches(&self) -> &[FuzzyMatch] {
        &self.matches
    }

    pub fn selected_match(&self) -> usize {
        self.sel
    }

    pub fn query_input(&self) -> &Entity<InputState> {
        &self.query
    }

    pub fn name_input(&self) -> Option<&Entity<InputState>> {
        self.name.as_ref().map(|n| &n.input)
    }

    pub fn name_error(&self) -> Option<&'static str> {
        self.name.as_ref().and_then(|n| n.error)
    }

    /// The entries the context menu is (or was last) for.
    pub fn menu_target(&self) -> &MenuTarget {
        &self.menu
    }

    pub fn drop_target(&self) -> Option<&str> {
        self.drop_target.as_deref()
    }

    /// The labels of the context menu for `target`, in order ("-" for a
    /// separator, a trailing " (disabled)" when greyed out).
    pub fn menu_labels(&self, target: &MenuTarget, cx: &App) -> Vec<String> {
        self.menu_entries(target, cx)
            .into_iter()
            .map(|e| match e {
                MenuEntry::Sep => "-".to_owned(),
                MenuEntry::Item { label, enabled, .. } if !enabled => format!("{label} (disabled)"),
                MenuEntry::Item { label, .. } => label.to_string(),
            })
            .collect()
    }

    // ── State ────────────────────────────────────────────────────────────

    fn key(&self) -> String {
        ws_key(&self.host, &self.worktree)
    }

    /// Older daemons: browse only.
    fn editable(&self, cx: &App) -> bool {
        self.connected
            && AppState::global(cx)
                .store
                .read(cx)
                .hosts
                .get(&self.host)
                .and_then(|h| h.daemon_version.as_deref())
                .is_some_and(|v| version_at_least(v, FILE_OPS_MIN_DAEMON_VERSION))
    }

    fn expanded(&self, cx: &App) -> Vec<String> {
        self.files
            .read(cx)
            .expanded_dirs(&self.host, &self.worktree, cx)
    }

    fn rows(&self, cx: &App) -> Vec<crate::models::files::TreeRow> {
        let f = self.files.read(cx);
        crate::models::files::visible_rows(f.dirs.get(&self.key()), &self.expanded(cx))
    }

    fn is_dir(&self, path: &str, cx: &App) -> bool {
        self.rows(cx)
            .iter()
            .any(|r| r.path == path && r.entry.kind == FileKind::Dir)
    }

    /// Where new entries and pastes go for a target: the folder itself,
    /// else its parent.
    fn dir_of(&self, path: Option<&str>, cx: &App) -> String {
        match path {
            None | Some("") => String::new(),
            Some(p) if self.is_dir(p, cx) => p.to_owned(),
            Some(p) => parent_dir(p).to_owned(),
        }
    }

    fn cut_paths(&self, cx: &App) -> Vec<String> {
        match &self.files.read(cx).clip {
            Some(c)
                if c.mode == ClipMode::Cut
                    && c.host_id == self.host
                    && c.worktree == self.worktree =>
            {
                c.paths.clone()
            }
            _ => Vec::new(),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.host.is_empty() {
            return;
        }
        self.last_refresh = Instant::now();
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files
            .update(cx, |f, cx| f.refresh_files(&h, &w, cx))
            .detach();
    }

    /// Whenever there is a query: also after switching worktrees or
    /// reconnecting.
    fn load_all(&mut self, cx: &mut Context<Self>) {
        if self.query_text.is_empty() || !self.connected || self.host.is_empty() {
            return;
        }
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files
            .update(cx, |f, cx| f.load_all_files(&h, &w, false, cx))
            .detach();
    }

    fn rematch(&mut self, cx: &App) {
        self.matches = match self.files.read(cx).all.get(&self.key()) {
            Some(Loadable::Ok(l)) if !self.query_text.is_empty() => {
                fuzzy_filter(&self.query_text, &l.paths, FUZZY_LIMIT)
            }
            _ => Vec::new(),
        };
        self.sel = self.sel.min(self.matches.len().saturating_sub(1));
    }

    /// The selection follows the active file tab.
    fn follow_active(&mut self, cx: &App) {
        let store = AppState::global(cx).store.read(cx);
        let active = store
            .workspaces
            .get(&self.key())
            .and_then(|w| w.active())
            .and_then(|t| match t {
                Tab::File(f) if f.diff.is_none() => Some(f.path.clone()),
                _ => None,
            });
        if active == self.active_file {
            return;
        }
        self.active_file = active.clone();
        if let Some(a) = active {
            if !self.selection.contains(&a) {
                self.selection = vec![a.clone()];
            }
            self.anchor = Some(a);
        }
    }

    fn select(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        self.anchor = paths.last().cloned();
        self.selection = paths;
        cx.notify();
    }

    fn open(&mut self, path: &str, preview: bool, cx: &mut Context<Self>) {
        let (h, w) = (self.host.clone(), self.worktree.clone());
        AppState::global(cx)
            .store
            .clone()
            .update(cx, |s, cx| s.open_file_tab(&h, &w, path, preview, cx));
    }

    /// A quick-open pick: reveal it in the tree, clear the query, open it.
    pub fn pick(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files
            .update(cx, |f, cx| f.reveal_path(&h, &w, path, cx));
        self.query_text.clear();
        self.matches.clear();
        self.sel = 0;
        // Quietly (`set_value` emits no Change); Enter's own Change, still
        // to come, then reads the empty field.
        self.query.update(cx, |s, cx| s.set_value("", window, cx));
        self.open(path, true, cx);
        cx.notify();
    }

    fn toggle_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files
            .update(cx, |f, cx| f.toggle_dir(&h, &w, path, cx));
    }

    /// A click on a row (`onRowClick`).
    pub fn click_row(
        &mut self,
        path: &str,
        dir: bool,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        if modifiers.platform || modifiers.control {
            let mut s = self.selection.clone();
            if let Some(i) = s.iter().position(|p| p == path) {
                s.remove(i);
            } else {
                s.push(path.to_owned());
            }
            self.selection = s;
            self.anchor = Some(path.to_owned());
            cx.notify();
            return;
        }
        if modifiers.shift
            && let Some(anchor) = self.anchor.clone()
        {
            let order: Vec<String> = self.rows(cx).into_iter().map(|r| r.path).collect();
            let a = order.iter().position(|p| *p == anchor);
            let b = order.iter().position(|p| p == path);
            if let (Some(a), Some(b)) = (a, b) {
                let (a, b) = (a.min(b), a.max(b));
                self.selection = order[a..=b].to_vec();
                cx.notify();
                return;
            }
        }
        self.select(vec![path.to_owned()], cx);
        if dir {
            self.toggle_dir(path, cx);
        } else {
            self.open(path, true, cx);
        }
    }

    /// Right-click on a row (`onMenu`).
    fn menu_row(&mut self, path: &str, dir: bool, cx: &mut Context<Self>) {
        let paths = if self.selection.iter().any(|p| p == path) {
            self.selection.clone()
        } else {
            self.select(vec![path.to_owned()], cx);
            vec![path.to_owned()]
        };
        self.menu = MenuTarget {
            dir: paths.len() == 1 && dir,
            paths,
        };
        self.menu_from_row = true;
        self.tips_off = true;
        cx.notify();
    }

    // ── File ops ─────────────────────────────────────────────────────────

    /// `startCreate`: the name field for a new entry in `dir`.
    pub fn start_create(
        &mut self,
        dir: &str,
        kind: FileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable(cx) {
            return;
        }
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files.update(cx, |f, cx| f.expand_dir(&h, &w, dir, cx));
        self.begin_edit(
            Editing::Create {
                dir: dir.to_owned(),
                kind,
            },
            "",
            window,
            cx,
        );
    }

    /// `startRename`.
    pub fn start_rename(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable(cx) || path.is_empty() {
            return;
        }
        self.select(vec![path.to_owned()], cx);
        let name = crate::models::files::base_name(path).to_owned();
        self.begin_edit(
            Editing::Rename {
                path: path.to_owned(),
            },
            &name,
            window,
            cx,
        );
    }

    fn begin_edit(
        &mut self,
        e: Editing,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.to_owned()));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::Change => {
                        let v = input.read(cx).value().to_string();
                        if let Some(n) = this.name.as_mut()
                            && n.last != v
                        {
                            n.last = v;
                            n.error = None;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.finish_name(true, window, cx),
                    InputEvent::Blur => {
                        // An invalid name can't stay half-edited once the field
                        // is left.
                        let v = input.read(cx).value().trim().to_owned();
                        if !v.is_empty() && name_error(&v).is_some() {
                            if let Some(n) = this.name.as_mut() {
                                n.done = true;
                            }
                            this.cancel_name(window, cx);
                        } else {
                            this.finish_name(true, window, cx);
                        }
                    }
                    _ => {}
                }
            },
        );
        // The name without its extension, like Finder.
        let end = match initial.rfind('.') {
            Some(dot) if dot > 0 => dot,
            _ => initial.len(),
        };
        let field = input.clone();
        // After the menu that opened it has let go of the focus.
        window.defer(cx, move |window, cx| {
            field.update(cx, |s, cx| {
                s.focus(window, cx);
                s.set_selected_range(0..end, cx);
            });
        });
        self.editing = Some(e);
        self.name = Some(NameField {
            input,
            initial: initial.to_owned(),
            last: initial.to_owned(),
            error: None,
            done: false,
            _sub: sub,
        });
        cx.notify();
    }

    fn cancel_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.name = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Enter or leaving the field commits (an unchanged or empty name
    /// cancels), Esc cancels; an invalid name shows why and keeps the
    /// field open.
    pub fn finish_name(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = self.name.as_mut() else {
            return;
        };
        if n.done {
            return;
        }
        let value = n.input.read(cx).value().trim().to_owned();
        if !commit || value.is_empty() || value == n.initial {
            n.done = true;
            return self.cancel_name(window, cx);
        }
        if let Some(why) = name_error(&value) {
            n.error = Some(why);
            cx.notify();
            return;
        }
        n.done = true;
        let Some(e) = self.editing.take() else {
            return;
        };
        self.name = None;
        window.focus(&self.focus, cx);
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let task = self.files.update(cx, |f, cx| match &e {
            Editing::Create { dir, kind } => f.create_entry(&h, &w, dir, &value, *kind, cx),
            Editing::Rename { path } => f.rename_entry(&h, &w, path, &value, cx),
        });
        cx.spawn(async move |this, cx| {
            if let Some(done) = task.await {
                let _ = this.update(cx, |this, cx| this.select(vec![done], cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn remove(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if !self.editable(cx) || paths.is_empty() {
            return;
        }
        self.select(Vec::new(), cx);
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let state = AppState::global(cx).clone();
        let dirty = state.store.read(cx).dirty_under(&h, &w, &paths);
        if dirty == 0 {
            self.files
                .update(cx, |f, cx| f.trash_entries(&h, &w, &paths, cx))
                .detach();
            return;
        }
        // Undo brings the files back from the trash, not the edits.
        let what = if dirty == 1 {
            "A file has".to_owned()
        } else {
            format!("{dirty} files have")
        };
        let files = self.files.clone();
        let req = ConfirmRequest {
            title: format!("Delete {}?", label(&paths)),
            body: format!(
                "{what} changes that are not saved. Deleting discards them; Undo restores only the files."
            ),
            confirm_label: "Delete".into(),
            on_confirm: std::rc::Rc::new(move |_, cx| {
                files
                    .update(cx, |f, cx| f.trash_entries(&h, &w, &paths, cx))
                    .detach();
            }),
            focus_cancel: true,
            safe: false,
        };
        state
            .layout
            .update(cx, |l, cx| l.set_confirm(Some(req), cx));
    }

    fn clip_to(&mut self, paths: Vec<String>, mode: ClipMode, cx: &mut Context<Self>) {
        if !self.editable(cx) || paths.is_empty() {
            return;
        }
        let clip = FileClip {
            host_id: self.host.clone(),
            worktree: self.worktree.clone(),
            paths,
            mode,
        };
        self.files.update(cx, |f, cx| f.set_clip(Some(clip), cx));
    }

    fn paste(&mut self, dir: String, cx: &mut Context<Self>) {
        if !self.editable(cx) {
            return;
        }
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let task = self
            .files
            .update(cx, |f, cx| f.paste_entries(&h, &w, &dir, cx));
        cx.spawn(async move |this, cx| {
            let done = task.await;
            if !done.is_empty() {
                let _ = this.update(cx, |this, cx| this.select(done, cx));
            }
        })
        .detach();
    }

    fn duplicate(&mut self, path: String, cx: &mut Context<Self>) {
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let task = self
            .files
            .update(cx, |f, cx| f.duplicate_entry(&h, &w, &path, cx));
        cx.spawn(async move |this, cx| {
            if let Some(done) = task.await {
                let _ = this.update(cx, |this, cx| this.select(vec![done], cx));
            }
        })
        .detach();
    }

    /// A drop of rows onto folder `dest`: move, or copy with ⌥.
    pub fn drop_rows(
        &mut self,
        paths: Vec<String>,
        dest: String,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        let (h, w) = (self.host.clone(), self.worktree.clone());
        let task = self.files.update(cx, |f, cx| {
            if copy {
                f.copy_entries(&h, &w, &paths, &dest, cx)
            } else {
                f.move_entries(&h, &w, &paths, &dest, cx)
            }
        });
        cx.spawn(async move |this, cx| {
            let done = task.await;
            if !done.is_empty() {
                let _ = this.update(cx, |this, cx| this.select(done, cx));
            }
        })
        .detach();
    }

    /// Finder files dropped onto folder `dest`: uploaded there.
    pub fn drop_external(&mut self, paths: Vec<String>, dest: String, cx: &mut Context<Self>) {
        if paths.is_empty() || !self.editable(cx) {
            return;
        }
        let (h, w) = (self.host.clone(), self.worktree.clone());
        self.files
            .update(cx, |f, cx| f.upload_into(&h, &w, &dest, paths, cx))
            .detach();
    }

    /// The folder a drop at a row (or "" the root) would go into, or None:
    /// not into itself, nor where everything already is.
    fn valid_target(dir: &str, dragged: Option<&[String]>) -> Option<String> {
        if let Some(paths) = dragged {
            if paths.iter().any(|p| is_under(dir, p)) {
                return None;
            }
            if paths.iter().all(|p| parent_dir(p) == dir) {
                return None;
            }
        }
        Some(dir.to_owned())
    }

    // ── Keys ─────────────────────────────────────────────────────────────

    fn on_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let k = &e.keystroke;
        let key = k.key.as_str();
        let m = k.modifiers;
        let cmd = m.platform || m.control;
        let rows = self.rows(cx);
        let i = self
            .anchor
            .as_ref()
            .and_then(|a| rows.iter().position(|r| &r.path == a));
        let step = |this: &mut Self, to: isize, cx: &mut Context<Self>| {
            if rows.is_empty() {
                return;
            }
            let to = to.clamp(0, rows.len() as isize - 1) as usize;
            let path = rows[to].path.clone();
            this.select(vec![path.clone()], cx);
            this.scroll_to(&path);
        };
        let row = i.map(|i| &rows[i]);
        let editable = self.editable(cx);
        match key {
            "down" if !cmd => step(self, i.map_or(0, |i| i as isize + 1), cx),
            "up" if !cmd => step(self, i.map_or(0, |i| i as isize - 1), cx),
            "right" if row.is_some_and(|r| r.entry.kind == FileKind::Dir) => {
                let r = row.unwrap_or_else(|| unreachable!());
                if !self.expanded(cx).contains(&r.path) {
                    let p = r.path.clone();
                    self.toggle_dir(&p, cx);
                } else if let Some(i) = i
                    && rows.get(i + 1).is_some_and(|n| n.depth == r.depth + 1)
                {
                    step(self, i as isize + 1, cx);
                }
            }
            "left" if row.is_some() => {
                let r = row.unwrap_or_else(|| unreachable!());
                if r.entry.kind == FileKind::Dir && self.expanded(cx).contains(&r.path) {
                    let p = r.path.clone();
                    self.toggle_dir(&p, cx);
                } else {
                    let parent = parent_dir(&r.path);
                    if let Some(pi) = (!parent.is_empty())
                        .then(|| rows.iter().position(|x| x.path == parent))
                        .flatten()
                    {
                        step(self, pi as isize, cx);
                    }
                }
            }
            "enter" | "f2" if row.is_some() && editable && !cmd => {
                let p = row.map(|r| r.path.clone()).unwrap_or_default();
                self.start_rename(&p, window, cx);
            }
            "delete" if !self.selection.is_empty() => self.remove(self.selection.clone(), cx),
            "backspace" if cmd && !self.selection.is_empty() => {
                self.remove(self.selection.clone(), cx)
            }
            "x" | "c" if cmd && !self.selection.is_empty() => {
                let mode = if key == "x" {
                    ClipMode::Cut
                } else {
                    ClipMode::Copy
                };
                self.clip_to(self.selection.clone(), mode, cx);
            }
            "v" if cmd => {
                let dir = self.dir_of(self.anchor.as_deref(), cx);
                self.paste(dir, cx);
            }
            "escape" => {
                if !self.cut_paths(cx).is_empty() {
                    self.files.update(cx, |f, cx| f.set_clip(None, cx));
                } else {
                    self.select(Vec::new(), cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn scroll_to(&self, path: &str) {
        if let Some(ix) = self.drawn.iter().position(|p| p.as_deref() == Some(path)) {
            self.scroll.scroll_to_item(ix);
        }
    }

    // ── Context menu ─────────────────────────────────────────────────────

    fn menu_entries(&self, target: &MenuTarget, cx: &App) -> Vec<MenuEntry> {
        let editable = self.editable(cx);
        let single = (target.paths.len() == 1).then(|| target.paths[0].clone());
        let many = target.paths.len() > 1;
        let menu_dir = match &single {
            Some(s) if target.dir => s.clone(),
            Some(s) => parent_dir(s).to_owned(),
            None => String::new(),
        };
        let clip_here = self
            .files
            .read(cx)
            .clip
            .as_ref()
            .is_some_and(|c| c.host_id == self.host && c.worktree == self.worktree);
        let mut out = Vec::new();
        let item = |icon, label: &str, shortcut, enabled, act| MenuEntry::Item {
            icon,
            label: SharedString::from(label.to_owned()),
            shortcut,
            enabled,
            act,
        };
        if let Some(s) = single.clone().filter(|_| !target.dir) {
            out.push(item(IconName::FileText, "Open", "", true, Act::Open(s)));
            out.push(MenuEntry::Sep);
        }
        if editable && !many {
            out.push(item(
                IconName::FilePlus,
                "New File…",
                "",
                true,
                Act::Create(menu_dir.clone(), FileKind::File),
            ));
            out.push(item(
                IconName::FolderPlus,
                "New Folder…",
                "",
                true,
                Act::Create(menu_dir.clone(), FileKind::Dir),
            ));
            out.push(MenuEntry::Sep);
        }
        if editable {
            if !target.paths.is_empty() {
                out.push(item(
                    IconName::Scissors,
                    "Cut",
                    "⌘X",
                    true,
                    Act::Clip(target.paths.clone(), ClipMode::Cut),
                ));
                out.push(item(
                    IconName::Copy,
                    "Copy",
                    "⌘C",
                    true,
                    Act::Clip(target.paths.clone(), ClipMode::Copy),
                ));
            }
            if !many {
                out.push(item(
                    IconName::ClipboardPaste,
                    "Paste",
                    "⌘V",
                    clip_here,
                    Act::Paste(menu_dir.clone()),
                ));
            }
            if let Some(s) = single.clone() {
                out.push(item(
                    IconName::CopyPlus,
                    "Duplicate",
                    "",
                    true,
                    Act::Duplicate(s),
                ));
            }
            if !target.paths.is_empty() {
                out.push(MenuEntry::Sep);
                if let Some(s) = single.clone() {
                    out.push(item(IconName::Pencil, "Rename…", "↩", true, Act::Rename(s)));
                }
                let label = if many {
                    format!("Delete {} Items", target.paths.len())
                } else {
                    "Delete".to_owned()
                };
                out.push(item(
                    IconName::Trash,
                    &label,
                    "⌘⌫",
                    true,
                    Act::Delete(target.paths.clone()),
                ));
            }
            if let Some(s) = single.clone().filter(|_| !target.dir) {
                out.push(item(
                    IconName::Download,
                    "Download…",
                    "",
                    true,
                    Act::Download(s),
                ));
            }
            out.push(MenuEntry::Sep);
        }
        if !many {
            out.push(item(
                IconName::Copy,
                "Copy Path",
                "",
                true,
                Act::Copy(abs_path(&self.root, single.as_deref().unwrap_or(""))),
            ));
            out.push(item(
                IconName::Copy,
                "Copy Relative Path",
                "",
                single.is_some(),
                Act::Copy(single.clone().unwrap_or_default()),
            ));
            if !self.folder {
                out.push(MenuEntry::Sep);
                out.push(item(
                    IconName::FileTerminal,
                    "Open in Terminal Tab",
                    "",
                    self.connected,
                    Act::Terminal(abs_path(&self.root, &menu_dir)),
                ));
            }
        }
        out
    }

    fn run(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::Open(p) => self.open(&p, false, cx),
            Act::Create(dir, kind) => self.start_create(&dir, kind, window, cx),
            Act::Clip(paths, mode) => self.clip_to(paths, mode, cx),
            Act::Paste(dir) => self.paste(dir, cx),
            Act::Duplicate(p) => self.duplicate(p, cx),
            Act::Rename(p) => self.start_rename(&p, window, cx),
            Act::Delete(paths) => self.remove(paths, cx),
            Act::Download(p) => {
                let (h, w) = (self.host.clone(), self.worktree.clone());
                download_entry(&h, &w, &p, cx);
            }
            Act::Copy(text_) => copy_with_toast(&text_, cx),
            Act::Terminal(cwd) => {
                let (h, w) = (self.host.clone(), self.worktree.clone());
                AppState::global(cx)
                    .store
                    .clone()
                    .update(cx, |s, cx| s.new_terminal_tab(&h, &w, Some(cwd), cx))
                    .detach();
            }
        }
    }

    /// Runs the menu item `label` for `target` (tests: the menu builds a
    /// frame later, off screen).
    pub fn run_menu_item(
        &mut self,
        target: &MenuTarget,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let act = self
            .menu_entries(target, cx)
            .into_iter()
            .find_map(|e| match e {
                MenuEntry::Item {
                    label: l,
                    act,
                    enabled: true,
                    ..
                } if l.as_ref() == label => Some(act),
                _ => None,
            });
        match act {
            Some(a) => {
                self.run(a, window, cx);
                true
            }
            None => false,
        }
    }

    fn build_menu(
        this: &WeakEntity<Self>,
        menu: PopupMenu,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(view) = this.upgrade() else {
            return menu;
        };
        let entries = {
            let v = view.read(cx);
            v.menu_entries(&v.menu.clone(), cx)
        };
        let mut menu = menu.min_w(px(224.));
        for e in entries {
            menu = match e {
                MenuEntry::Sep => menu.separator(),
                MenuEntry::Item {
                    icon: name,
                    label,
                    shortcut,
                    enabled,
                    act,
                } => {
                    let weak = this.clone();
                    menu.item(
                        menu_item(name, label, shortcut)
                            .disabled(!enabled)
                            .on_click(move |_, window, cx| {
                                let act = act.clone();
                                let _ = weak.update(cx, |v, cx| v.run(act, window, cx));
                            }),
                    )
                }
            };
        }
        menu
    }

    // ── Drawing ──────────────────────────────────────────────────────────

    fn items(&self, dirs: Option<&DirListings>, expanded: &[String]) -> Vec<Item> {
        let mut out = Vec::new();
        self.walk(dirs, expanded, "", 0, &mut out);
        out
    }

    fn walk(
        &self,
        dirs: Option<&DirListings>,
        expanded: &[String],
        dir: &str,
        depth: usize,
        out: &mut Vec<Item>,
    ) {
        let text_pad = Some(row_pad(depth) + 34.);
        let creating = match &self.editing {
            Some(Editing::Create { dir: d, kind }) if d == dir => Some(*kind),
            _ => None,
        };
        let new_row = creating.map(|kind| Item::New { depth, kind });
        match dirs.and_then(|d| d.get(dir)) {
            None | Some(Loadable::Loading) => out.push(new_row.unwrap_or(Item::Status {
                text: "Loading…".into(),
                error: false,
                pad: text_pad,
            })),
            Some(Loadable::Error { message, .. }) => out.push(Item::Status {
                text: message.clone(),
                error: true,
                pad: text_pad,
            }),
            Some(Loadable::Ok(l)) => {
                let has_new = new_row.is_some();
                out.extend(new_row);
                if l.entries.is_empty() && !has_new {
                    out.push(Item::Status {
                        text: if depth == 0 { "No files." } else { "Empty" }.into(),
                        error: false,
                        pad: if depth == 0 { None } else { text_pad },
                    });
                }
                for e in &l.entries {
                    let path = join_path(dir, &e.name);
                    let open = e.kind == FileKind::Dir && expanded.contains(&path);
                    let renaming =
                        matches!(&self.editing, Some(Editing::Rename { path: p }) if *p == path);
                    if renaming {
                        out.push(Item::Rename {
                            entry: e.clone(),
                            depth,
                            open,
                        });
                    } else {
                        out.push(Item::Row {
                            path: path.clone(),
                            entry: e.clone(),
                            depth,
                            open,
                        });
                    }
                    if open {
                        self.walk(dirs, expanded, &path, depth + 1, out);
                    }
                }
                if l.truncated {
                    out.push(Item::Status {
                        text: "Too many entries; the rest aren't shown.".into(),
                        error: false,
                        pad: text_pad,
                    });
                }
            }
        }
    }

    fn status(
        text_: impl Into<SharedString>,
        error: bool,
        pad: Option<f32>,
        p: &Palette,
    ) -> AnyElement {
        div()
            .when_some(pad, |d, pad| d.pl(px(pad)))
            .when(pad.is_none(), |d| d.px(px(12.)))
            .py(px(4.))
            .text_size(text::XS)
            .text_color(if error { p.status_err_text } else { p.faint })
            .child(text_.into())
            .into_any_element()
    }

    fn chevron(dir: bool, open: bool, p: &Palette) -> AnyElement {
        let c = icon(
            if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            12.,
            p.dim,
        );
        if dir {
            c.into_any_element()
        } else {
            div().flex_none().size(px(12.)).into_any_element()
        }
    }

    fn name_row(
        &self,
        depth: usize,
        dir: bool,
        open: bool,
        icon_name: IconName,
        p: &Palette,
    ) -> AnyElement {
        let Some(n) = &self.name else {
            return div().into_any_element();
        };
        let ring = if n.error.is_some() {
            p.status_err_text
        } else {
            p.ring
        };
        div()
            .id("files-name-field")
            .relative()
            .pl(px(row_pad(depth)))
            .pr(px(4.))
            // Presses in the field stay there (not a click on the tree).
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(Self::chevron(dir, open, p))
                    .child(icon(icon_name, 14., p.quiet))
                    .child(
                        div()
                            .h(px(20.))
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .rounded(px(3.))
                            .border_1()
                            .border_color(ring)
                            .bg(p.background)
                            .px(px(4.))
                            .text_size(text::SM)
                            .text_color(p.body)
                            .child(Input::new(&n.input).appearance(false)),
                    ),
            )
            .children(n.error.map(|e| {
                div()
                    .ml(px(34.))
                    .px(px(4.))
                    .pb(px(2.))
                    .text_size(text::XS)
                    .text_color(p.status_err_text)
                    .child(e)
            }))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        &self,
        path: &str,
        entry: &FileEntry,
        depth: usize,
        open: bool,
        selected: bool,
        cut: bool,
        drop_here: bool,
        editable: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dir = entry.kind == FileKind::Dir;
        let hover = p.hover;
        let title = if dir {
            path.to_owned()
        } else {
            format!("{path} · {}", format_bytes(entry.size))
        };
        let fg = if selected {
            p.body
        } else if entry.ignored {
            p.faint
        } else {
            p.soft
        };
        let (p0, p1, p2, p3) = (
            path.to_owned(),
            path.to_owned(),
            path.to_owned(),
            path.to_owned(),
        );
        let drag_paths = if self.selection.iter().any(|s| s == path) {
            self.selection.clone()
        } else {
            vec![path.to_owned()]
        };
        let target_dir = if dir {
            path.to_owned()
        } else {
            parent_dir(path).to_owned()
        };
        let t2 = target_dir.clone();
        let mut el = div()
            .id(SharedString::from(format!("tree-row:{path}")))
            .debug_selector(|| format!("tree-row:{p0}"))
            .relative()
            .h(px(22.))
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(4.))
            .pl(px(row_pad(depth)))
            .pr(px(8.))
            .text_size(text::SM)
            .text_color(fg)
            .cursor_pointer()
            .when(selected, |d| d.bg(p.card))
            .hover(move |s| s.bg(hover))
            .when(cut, |d| d.opacity(0.5))
            .when(!self.tips_off, |d| d.tooltip(tooltip(title)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered && this.tips_off {
                    this.tips_off = false;
                    cx.notify();
                }
            }))
            .child(Self::chevron(dir, open, p))
            .child(icon(entry_icon(entry, open), 14., p.quiet))
            .child(div().min_w_0().truncate().child(entry.name.clone()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                }),
            )
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                cx.stop_propagation();
                let m = e.modifiers();
                if e.click_count() >= 2 {
                    if !dir && !m.platform && !m.control && !m.shift {
                        this.open(&p1, false, cx);
                    }
                    return;
                }
                this.click_row(&p1, dir, m, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| this.menu_row(&p2, dir, cx)),
            )
            .on_drag_move::<TreeDrag>(cx.listener(
                move |this, e: &DragMoveEvent<TreeDrag>, _, cx| {
                    if this.in_tree && e.bounds.contains(&e.event.position) {
                        let dragged = e.drag(cx).paths.clone();
                        let t = Self::valid_target(&target_dir, Some(&dragged));
                        if this.drop_target != t {
                            this.drop_target = t;
                            cx.notify();
                        }
                    }
                },
            ))
            .on_drag_move::<ExternalPaths>(cx.listener(
                move |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                    if this.in_tree && e.bounds.contains(&e.event.position) {
                        let t = this.editable(cx).then(|| t2.clone());
                        if this.drop_target != t {
                            this.drop_target = t;
                            cx.notify();
                        }
                    }
                },
            ));
        if editable {
            let weak = cx.entity().downgrade();
            el = el.on_drag(
                TreeDrag { paths: drag_paths },
                move |drag, offset, _, cx| {
                    // The drag takes the row when it wasn't selected.
                    let p = p3.clone();
                    let _ = weak.update(cx, |this, cx| {
                        if !this.selection.contains(&p) {
                            this.select(vec![p], cx);
                        }
                    });
                    let label = if drag.paths.len() == 1 {
                        crate::models::files::base_name(&drag.paths[0]).to_owned()
                    } else {
                        format!("{} items", drag.paths.len())
                    };
                    cx.new(|_| DragGhost { label, offset })
                },
            );
        }
        if drop_here {
            el = el.child(drop_outline(p));
        }
        el.into_any_element()
    }

    fn quick_open_input(&self, window: &Window, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.query.read(cx).focus_handle(cx).is_focused(window);
        let fg = p.body;
        div()
            .id("files-quick-open")
            .h(px(26.))
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(5.))
            .border_1()
            .border_color(if focused { p.ring } else { p.border })
            .px(px(8.))
            .text_size(text::XS)
            .text_color(p.body)
            // Up / Down / Esc drive the result list, not the field.
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if !this.matches.is_empty() {
                    this.sel = (this.sel + 1).min(this.matches.len() - 1);
                    cx.notify();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.sel = this.sel.saturating_sub(1);
                cx.notify();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.query_text.is_empty() {
                    cx.propagate();
                } else {
                    this.set_query("", window, cx);
                }
            }))
            .child(icon(IconName::Search, 12., p.dim))
            .child(
                div().min_w_0().flex_1().child(
                    Input::new(&self.query)
                        .appearance(false)
                        .px_0()
                        .py_0()
                        .h(px(16.))
                        .text_size(text::XS),
                ),
            )
            .when(!self.query_text.is_empty(), |d| {
                d.child(
                    div()
                        .id("files-quick-open-clear")
                        .flex_none()
                        .cursor_pointer()
                        .text_color(p.dim)
                        .hover(move |s| s.text_color(fg))
                        .child(gpui_component::Icon::new(IconName::X).size(px(12.)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.set_query("", window, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    /// Sets the quick-open query (as typing would).
    pub fn set_query(&mut self, q: &str, window: &mut Window, cx: &mut Context<Self>) {
        let q = q.to_owned();
        // `set_value` emits no Change: follow it here.
        self.query
            .update(cx, |s, cx| s.set_value(q.clone(), window, cx));
        self.query_text = q;
        self.sel = 0;
        self.load_all(cx);
        self.rematch(cx);
        cx.notify();
    }

    fn toolbar(
        &self,
        window: &Window,
        editable: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_ignored = AppState::global(cx).prefs.read(cx).get().show_ignored_files;
        let mut row = div()
            .flex_none()
            .h(px(32.))
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .pb(px(4.))
            .child(self.quick_open_input(window, p, cx));
        if editable {
            row = row
                .child(
                    icon_button("files-new-file", IconName::FilePlus, 12., "New file", cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let dir = this.dir_of(this.anchor.clone().as_deref(), cx);
                            this.start_create(&dir, FileKind::File, window, cx);
                        })),
                )
                .child(
                    icon_button(
                        "files-new-folder",
                        IconName::FolderPlus,
                        12.,
                        "New folder",
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let dir = this.dir_of(this.anchor.clone().as_deref(), cx);
                        this.start_create(&dir, FileKind::Dir, window, cx);
                    })),
                );
        }
        if !self.folder {
            let (name, label) = if show_ignored {
                (IconName::Eye, "Hide ignored files")
            } else {
                (IconName::EyeOff, "Show ignored files")
            };
            row = row.child(
                icon_button("files-ignored", name, 12., label, cx)
                    .when(show_ignored, |d| d.text_color(p.body))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let target = this
                            .connected
                            .then(|| (this.host.clone(), this.worktree.clone()));
                        this.files.update(cx, |f, cx| {
                            f.set_show_ignored(
                                !show_ignored,
                                target.as_ref().map(|(h, w)| (h.as_str(), w.as_str())),
                                cx,
                            )
                        });
                    })),
            );
        }
        row = row.child(
            icon_button(
                "files-collapse",
                IconName::ChevronsDownUp,
                12.,
                "Collapse all",
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let (h, w) = (this.host.clone(), this.worktree.clone());
                this.files.update(cx, |f, cx| f.collapse_all(&h, &w, cx));
            })),
        );
        let refresh = icon_button("files-refresh", IconName::RotateCw, 12., "Refresh", cx);
        row.child(if self.connected {
            refresh
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                .into_any_element()
        } else {
            refresh.opacity(0.5).into_any_element()
        })
        .into_any_element()
    }

    fn quick_open(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let all = self.files.read(cx).all.get(&self.key()).cloned();
        let body = div()
            .id("files-quick-open-list")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .px(px(6.))
            .pb(px(12.));
        let list = match all {
            None | Some(Loadable::Loading) => {
                return Self::status("Loading files…", false, None, p);
            }
            Some(Loadable::Error { message, .. }) => return Self::status(message, true, None, p),
            Some(Loadable::Ok(l)) => l,
        };
        let mut body = body;
        if self.matches.is_empty() {
            body = body.child(Self::status("No matching files.", false, None, p));
        }
        let hover = p.hover;
        for (i, m) in self.matches.iter().enumerate() {
            let selected = i == self.sel;
            let path = m.path.clone();
            body = body.child(
                div()
                    .id(SharedString::from(format!("quick-open:{}", m.path)))
                    .debug_selector({
                        let p = m.path.clone();
                        move || format!("quick-open:{p}")
                    })
                    .h(px(22.))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .px(px(6.))
                    .cursor_pointer()
                    .text_size(text::SM)
                    .text_color(if selected { p.body } else { p.soft })
                    .when(selected, |d| d.bg(hover))
                    .child(icon(file_icon(&m.path), 14., p.quiet))
                    .child(highlighted(m, p))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.sel != i {
                            this.sel = i;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(&path, window, cx))),
            );
        }
        if list.truncated {
            body = body.child(Self::status(
                format!(
                    "Only the first {} files are searched.",
                    group_thousands(list.paths.len())
                ),
                false,
                None,
                p,
            ));
        }
        body.into_any_element()
    }
}

/// `toLocaleString()` for a count: "50,000".
fn group_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// main.css `[data-drop-target]::after`: a 2 px ring-coloured outline over
/// a faint wash.
fn drop_outline(p: &Palette) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .border_2()
        .border_color(p.ring)
        .bg(p.ring.opacity(0.08))
        .into_any_element()
}

/// `Highlighted`: the file name first, then its directory (text-xs,
/// quiet), the matched characters semibold in the foreground colour.
fn highlighted(m: &FuzzyMatch, p: &Palette) -> AnyElement {
    let chars: Vec<char> = m.path.chars().collect();
    let base = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
    let hit = |i: usize| m.positions.contains(&i);
    let part = |from: usize, to: usize| -> gpui::StyledText {
        let mut s = String::new();
        let mut runs = Vec::new();
        for (i, c) in chars.iter().enumerate().take(to).skip(from) {
            let start = s.len();
            s.push(*c);
            if hit(i) {
                runs.push((
                    start..s.len(),
                    gpui::HighlightStyle {
                        font_weight: Some(gpui::FontWeight::SEMIBOLD),
                        color: Some(p.body),
                        ..Default::default()
                    },
                ));
            }
        }
        gpui::StyledText::new(s).with_highlights(runs)
    };
    div()
        .min_w_0()
        .flex()
        .items_baseline()
        .gap(px(6.))
        .child(div().flex_none().child(part(base, chars.len())))
        .when(base > 0, |d| {
            d.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(part(0, base - 1)),
            )
        })
        .into_any_element()
}

/// What a menu item does.
#[derive(Debug, Clone)]
enum Act {
    Open(String),
    Create(String, FileKind),
    Clip(Vec<String>, ClipMode),
    Paste(String),
    Duplicate(String),
    Rename(String),
    Delete(Vec<String>),
    Download(String),
    Copy(String),
    Terminal(String),
}

/// One line of the context menu.
#[derive(Debug, Clone)]
enum MenuEntry {
    Sep,
    Item {
        icon: IconName,
        label: SharedString,
        shortcut: &'static str,
        enabled: bool,
        act: Act,
    },
}

/// context-menu.tsx's `h-[26px]` items, less the 1.5 px PopupMenu puts
/// around an element item.
const MENU_ROW_H: f32 = 24.5;

/// kit's `menu_row` with a label made at run time ("Delete 3 Items"), at
/// context-menu.tsx's size: 26 px rows, `gap-2`, a dim shortcut.
fn menu_item(name: IconName, label: SharedString, shortcut: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        div()
            .flex_1()
            .h(px(MENU_ROW_H))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .child(icon(name, 16., p.quiet))
            .child(div().flex_1().whitespace_nowrap().child(label.clone()))
            .child(
                div()
                    .flex_none()
                    .pl(px(16.))
                    .text_size(text::XS)
                    .text_color(p.dim)
                    .child(shortcut),
            )
    })
}

impl Render for FilesTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let key = self.key();
        let editable = self.editable(cx);
        let (dirs, expanded) = {
            let f = self.files.read(cx);
            (f.dirs.get(&key).cloned(), self.expanded(cx))
        };
        let root_listing = dirs.as_ref().and_then(|d| d.get("")).cloned();
        if let Some(Loadable::Error { code, message }) = &root_listing
            && code == "unsupported"
        {
            return div()
                .px(px(12.))
                .pt(px(4.))
                .child(
                    div()
                        .rounded(px(5.))
                        .border_1()
                        .border_dashed()
                        .border_color(p.border)
                        .px(px(8.))
                        .py(px(6.))
                        .text_size(text::XS)
                        .line_height(text::XS_LINE)
                        .text_color(p.faint)
                        .child(message.clone()),
                )
                .into_any_element();
        }
        let toolbar = self.toolbar(window, editable, &p, cx);
        if !self.query_text.is_empty() {
            return div()
                .flex()
                .flex_col()
                .min_h_0()
                .flex_1()
                .child(toolbar)
                .child(self.quick_open(&p, cx))
                .into_any_element();
        }
        let cut = self.cut_paths(cx);
        let dragging = cx.has_active_drag();
        let target = self.drop_target.clone().filter(|_| dragging);
        let items = if root_listing.is_none() {
            vec![Item::Status {
                text: if self.connected {
                    "Loading…"
                } else {
                    "Not connected."
                }
                .into(),
                error: false,
                pad: None,
            }]
        } else {
            self.items(dirs.as_ref(), &expanded)
        };
        self.drawn = items
            .iter()
            .map(|i| match i {
                Item::Row { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        let mut children: Vec<AnyElement> = Vec::with_capacity(items.len());
        for it in &items {
            children.push(match it {
                Item::Row {
                    path,
                    entry,
                    depth,
                    open,
                } => {
                    let selected = self.selection.contains(path);
                    let is_cut = cut.iter().any(|c| is_under(path, c));
                    let drop_here =
                        entry.kind == FileKind::Dir && target.as_deref() == Some(path.as_str());
                    self.row(
                        path, entry, *depth, *open, selected, is_cut, drop_here, editable, &p, cx,
                    )
                }
                Item::Rename { entry, depth, open } => self.name_row(
                    *depth,
                    entry.kind == FileKind::Dir,
                    *open,
                    entry_icon(entry, *open),
                    &p,
                ),
                Item::New { depth, kind } => self.name_row(
                    *depth,
                    false,
                    false,
                    if *kind == FileKind::Dir {
                        IconName::Folder
                    } else {
                        IconName::File
                    },
                    &p,
                ),
                Item::Status {
                    text: t,
                    error,
                    pad,
                } => Self::status(t.clone(), *error, *pad, &p),
            });
        }
        let weak = cx.entity().downgrade();
        let tree = div()
            .id("files-tree")
            .debug_selector(|| "files-tree".into())
            .key_context("FilesTree")
            .track_focus(&self.focus)
            .track_scroll(&self.scroll)
            .relative()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .px(px(6.))
            .pb(px(12.))
            .on_key_down(cx.listener(Self::on_key_down))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.name.is_some() {
                    if let Some(n) = this.name.as_mut() {
                        n.done = true;
                    }
                    this.cancel_name(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.select(Vec::new(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if !this.menu_from_row {
                        this.select(Vec::new(), cx);
                        this.menu = MenuTarget {
                            paths: Vec::new(),
                            dir: true,
                        };
                    }
                    this.menu_from_row = false;
                }),
            )
            .on_drag_move::<TreeDrag>(cx.listener(|this, e: &DragMoveEvent<TreeDrag>, _, cx| {
                this.in_tree = e.bounds.contains(&e.event.position);
                let dragged = e.drag(cx).paths.clone();
                let t = this
                    .in_tree
                    .then(|| Self::valid_target("", Some(&dragged)))
                    .flatten();
                if this.drop_target != t {
                    this.drop_target = t;
                    cx.notify();
                }
            }))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                    this.in_tree = e.bounds.contains(&e.event.position);
                    let t = (this.in_tree && this.editable(cx)).then(String::new);
                    if this.drop_target != t {
                        this.drop_target = t;
                        cx.notify();
                    }
                },
            ))
            .on_drop(cx.listener(|this, drag: &TreeDrag, window, cx| {
                if let Some(dest) = this.drop_target.take() {
                    let copy = window.modifiers().alt;
                    this.drop_rows(drag.paths.clone(), dest, copy, cx);
                }
                cx.notify();
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(dest) = this.drop_target.take() {
                    let paths = paths
                        .paths()
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    this.drop_external(paths, dest, cx);
                }
                cx.notify();
            }))
            .children(children)
            .when(target.as_deref() == Some(""), |d| d.child(drop_outline(&p)))
            .context_menu(move |menu, _, cx| Self::build_menu(&weak, menu, cx));
        div()
            .id("files-tab")
            .flex()
            .flex_col()
            .min_h_0()
            .flex_1()
            .child(toolbar)
            .child(tree)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_icons_like_the_ts_table() {
        assert_eq!(file_icon("Cargo.lock"), IconName::FileLock);
        assert_eq!(file_icon("a/package-lock.json"), IconName::FileLock);
        assert_eq!(file_icon("x.json"), IconName::FileBraces);
        assert_eq!(file_icon("README.md"), IconName::FileText);
        assert_eq!(file_icon("LICENSE"), IconName::FileText);
        assert_eq!(file_icon("docs/logo.png"), IconName::FileImage);
        assert_eq!(file_icon("a.tar"), IconName::FileArchive);
        assert_eq!(file_icon("scripts/release.sh"), IconName::FileTerminal);
        assert_eq!(file_icon("Cargo.toml"), IconName::FileCog);
        assert_eq!(file_icon(".gitignore"), IconName::FileCog);
        assert_eq!(file_icon(".env.local"), IconName::FileCog);
        assert_eq!(file_icon("Makefile"), IconName::FileCog);
        assert_eq!(file_icon("src/main.rs"), IconName::FileCode);
        assert_eq!(file_icon("debug.log"), IconName::File);
        assert_eq!(group_thousands(50_000), "50,000");
        assert_eq!(group_thousands(999), "999");
    }

    #[test]
    fn drops_go_nowhere_useless() {
        let d = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(FilesTab::valid_target("docs", Some(&d(&["docs"]))), None);
        assert_eq!(FilesTab::valid_target("docs/x", Some(&d(&["docs"]))), None);
        assert_eq!(FilesTab::valid_target("", Some(&d(&["a", "b"]))), None);
        assert_eq!(
            FilesTab::valid_target("docs", Some(&d(&["a"]))).as_deref(),
            Some("docs")
        );
        assert_eq!(FilesTab::valid_target("", None).as_deref(), Some(""));
    }
}
