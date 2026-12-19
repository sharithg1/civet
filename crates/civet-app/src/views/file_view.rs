//! FileView.tsx: a file tab's contents (opened from the Files tab of the
//! right panel, quick-open or a terminal `path:line` link). A file loaded
//! whole as text, from a daemon that can save (`SaveFile`), is edited in
//! place: gpui-component's code editor ([`Editor`] over an [`EditorState`])
//! with line numbers and the read-only view's syntax colours
//! ([`EditorHighlighter`]), ⌘S to save, a dot on the tab while edits are
//! unsaved, and a banner when the host's copy changed under them (see
//! [`crate::models::files::editing`]). Anything else is shown read-only as
//! before, with a note saying why: the first 256 KB of the file, with line
//! numbers and syntax highlighting by extension ([`HighlightedText`]; files
//! over 100 KB stay plain). Markdown files are rendered ([`MarkdownView`],
//! from the edited text), with a toggle to their source (soft-wrapped; the
//! editor when editable). Reloaded when the tab is shown, when the window
//! regains focus and on the reload button; a reload never replaces unsaved
//! edits.
//!
//! The data lives in [`Files`] (`previews`, `buffers`, `show_source`,
//! `pending_anchor`); a terminal's `path:line` link leaves a line to reveal
//! in `pending_line` (GPUI addition: the TS has no reveal).

use std::time::{Duration, Instant};

use civet_proto::FilePreview;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, SharedString, Subscription, Window, div, px,
};
use gpui_component::input::{Editor, EditorState, GutterStyle, InputEvent, Position};
use kit::toasts::NewToast;

use super::axis_lock::AxisLock;
use super::chrome::{IconName, icon, icon_button, tooltip};
use super::highlighted_text::HighlightedText;
use super::markdown_view::MarkdownView;
use crate::actions::SaveFile;
use crate::app_state::AppState;
use crate::logic::highlight::{EditorHighlighter, language_for_path};
use crate::logic::markdown::is_markdown_path;
use crate::models::files::editing::{
    SAVE_FILE_MIN_DAEMON_VERSION, indent_style, read_only, save_supported,
};
use crate::models::files::{Conflict, Files, Loadable, PREVIEW_BYTES, ReadOnly, file_key};
use crate::models::store::Store;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// The file tab's key context (⌘S).
pub const FILE_VIEW: &str = "FileView";

/// Window focus reloads at most this often (`FOCUS_REFRESH_MS`).
pub const FOCUS_REFRESH: Duration = Duration::from_millis(2000);

/// `formatBytes`: "812 B", "4.2 KB", "37 KB", "1.3 MB".
pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    if n < 1024 * 1024 {
        let kb = n as f64 / 1024.;
        return if n < 10 * 1024 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        };
    }
    format!("{:.1} MB", n as f64 / (1024. * 1024.))
}

/// Copies `text` and says so (`Copied …`, 3.2 s), as the TS's `copy`.
pub fn copy_with_toast(text: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    if let Some(state) = AppState::try_global(cx).cloned() {
        state
            .toaster
            .info(cx, format!("Copied {text}"), Duration::from_millis(3200));
    }
}

/// `root/path`: a worktree-relative path on the host (the root alone for
/// "").
pub fn abs_path(root: &str, path: &str) -> String {
    if path.is_empty() {
        root.to_owned()
    } else {
        format!("{}/{path}", root.trim_end_matches('/'))
    }
}

/// One file tab's view.
pub struct FileView {
    host: String,
    worktree: String,
    path: String,
    key: String,
    markdown: bool,
    files: Entity<Files>,
    store: Entity<Store>,
    /// The editor, when the file is editable (its buffer lives in
    /// [`Files::buffers`]).
    editor: Option<Entity<EditorState>>,
    _editor_sub: Option<Subscription>,
    /// The numbered (or, for Markdown, wrapped) read-only source.
    code: Option<Entity<HighlightedText>>,
    /// The rendered Markdown.
    preview: Option<Entity<MarkdownView>>,
    /// The text the read-only source shows.
    shown: Option<SharedString>,
    /// The text the Markdown preview shows.
    shown_md: Option<SharedString>,
    connected: bool,
    last_load: Instant,
    /// Keeps each trackpad swipe on one axis.
    axis_lock: AxisLock,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for FileView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileView")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl FileView {
    pub fn new(
        host: &str,
        worktree: &str,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe_in(&state.files, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
            cx.observe_in(&state.store, window, |this, _, window, cx| {
                let connected = this.store.read(cx).is_connected(&this.host);
                if connected && !this.connected {
                    this.reload(cx);
                }
                this.connected = connected;
                // The daemon's version (whether it can save) may have come.
                this.sync(window, cx);
                cx.notify();
            }),
            // A new theme: the editor's highlighter has the old colours
            // baked in (the read-only views follow on their own).
            cx.observe_global::<crate::theme::Palette>(|this, cx| {
                if let Some(editor) = this.editor.clone() {
                    let syntax = crate::theme::current_syntax(cx);
                    editor.update(cx, |e, cx| {
                        let chars = e.value().chars().count();
                        e.set_highlighter_factory(EditorHighlighter::factory(chars, &syntax), cx);
                    });
                }
            }),
            // Back in focus: reload (at most every 2 s).
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active()
                    && this.connected
                    && this.last_load.elapsed() >= FOCUS_REFRESH
                {
                    this.reload(cx);
                }
            }),
        ];
        let connected = state.store.read(cx).is_connected(host);
        let mut this = Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            path: path.to_owned(),
            key: file_key(host, worktree, path),
            markdown: is_markdown_path(path),
            files: state.files.clone(),
            store: state.store.clone(),
            editor: None,
            _editor_sub: None,
            code: None,
            preview: None,
            shown: None,
            shown_md: None,
            connected,
            last_load: Instant::now(),
            axis_lock: AxisLock::default(),
            _subs: subs,
        };
        if connected {
            this.reload(cx);
        }
        this.sync(window, cx);
        this
    }

    /// The file's worktree-relative path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The read-only source view, once the file loaded (not editable).
    pub fn code(&self) -> Option<&Entity<HighlightedText>> {
        self.code.as_ref()
    }

    /// The editor, once an editable file loaded.
    pub fn editor(&self) -> Option<&Entity<EditorState>> {
        self.editor.as_ref()
    }

    /// The rendered Markdown, once the file loaded.
    pub fn preview(&self) -> Option<&Entity<MarkdownView>> {
        self.preview.as_ref()
    }

    /// Whether the source shows (always, unless Markdown in preview).
    pub fn showing_source(&self, cx: &App) -> bool {
        !self.markdown || self.files.read(cx).show_source.contains(&self.key)
    }

    /// `loadPreview(…, true)`.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.last_load = Instant::now();
        let (h, w, p) = (self.host.clone(), self.worktree.clone(), self.path.clone());
        self.files
            .update(cx, |f, cx| f.load_preview(&h, &w, &p, true, cx))
            .detach();
    }

    /// Brings the editor or the read-only views in line with the loaded
    /// file, and applies a pending heading or line.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .store
            .read(cx)
            .is_file_open(&self.host, &self.worktree, &self.path)
        {
            // The tab just closed (this view goes with the next frame): a
            // buffer made now would outlive it.
            return;
        }
        let (preview, buffered) = {
            let f = self.files.read(cx);
            (
                f.previews.get(&self.key).cloned(),
                f.buffer(&self.key).is_some(),
            )
        };
        if buffered {
            self.sync_buffer(preview.as_ref(), window, cx);
        }
        if self.files.read(cx).buffer(&self.key).is_none() {
            self.editor = None;
            self._editor_sub = None;
            match preview {
                Some(Loadable::Ok(p)) if !p.binary => {
                    let can_save = save_supported(self.store.read(cx), &self.host);
                    if read_only(&p, can_save).is_none() {
                        self.start_editing(p.text, window, cx);
                    } else {
                        self.sync_read_only(SharedString::from(p.text), cx);
                    }
                }
                _ => return,
            }
        }
        if self.markdown {
            let text = match &self.editor {
                Some(e) => e.read(cx).value(),
                None => match self.shown.clone() {
                    Some(t) => t,
                    None => return,
                },
            };
            self.sync_markdown(text, window, cx);
        }
        self.apply_pending(window, cx);
    }

    /// Opens the file in an editor holding `text` (just read whole).
    fn start_editing(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let lang = language_for_path(&self.path).unwrap_or("text");
        let (wrap, tab) = (self.markdown, indent_style(&text));
        let chars = text.chars().count();
        let value = text.clone();
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx)
                .language(lang)
                .line_number(true)
                .soft_wrap(wrap)
                .tab_size(tab);
            let syntax = crate::theme::current_syntax(cx);
            e.set_highlighter_factory(EditorHighlighter::factory(chars, &syntax), cx);
            e.set_value(value, window, cx);
            e
        });
        let key = self.key.clone();
        self.files
            .update(cx, |f, cx| f.add_buffer(&key, editor.clone(), text, cx));
        self.attach(editor, cx);
        self.code = None;
        self.shown = None;
    }

    /// Shows `editor` (the file's buffer) and follows its edits.
    fn attach(&mut self, editor: Entity<EditorState>, cx: &mut Context<Self>) {
        if self.editor.as_ref() == Some(&editor) {
            return;
        }
        let key = self.key.clone();
        self._editor_sub = Some(cx.subscribe(&editor, move |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let k = key.clone();
                this.files.update(cx, |f, cx| f.edited(&k, cx));
                cx.notify();
            }
        }));
        self.editor = Some(editor);
    }

    /// Reconciles the file's buffer with a reload: an unedited buffer takes
    /// the host's new text; edits stay, and a change underneath them (or the
    /// file's deletion) becomes a conflict. A file that can no longer be
    /// edited (grew past the preview, turned binary) without edits goes
    /// back to the read-only view.
    fn sync_buffer(
        &mut self,
        preview: Option<&Loadable<FilePreview>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = self.key.clone();
        let (editor, dirty, saving, same) = {
            let f = self.files.read(cx);
            let Some(b) = f.buffer(&key) else { return };
            let same = match preview {
                Some(Loadable::Ok(p)) => p.text == b.base,
                _ => true,
            };
            (b.editor.clone(), b.dirty, b.saving, same)
        };
        self.attach(editor.clone(), cx);
        if saving {
            // The save's reply settles it.
            return;
        }
        match preview {
            Some(Loadable::Ok(p)) if read_only(p, true).is_some() => {
                if dirty {
                    self.files.update(cx, |f, cx| {
                        f.set_conflict(&key, Some(Conflict::Changed), cx)
                    });
                } else {
                    self.files.update(cx, |f, cx| f.drop_buffer(&key, cx));
                }
            }
            Some(Loadable::Ok(p)) if !same => {
                if dirty {
                    self.files.update(cx, |f, cx| {
                        f.set_conflict(&key, Some(Conflict::Changed), cx)
                    });
                } else {
                    let text = p.text.clone();
                    replace_text(&editor, &text, window, cx);
                    self.files.update(cx, |f, cx| f.rebase(&key, text, cx));
                }
            }
            Some(Loadable::Error { code, .. }) if code == "notFound" => {
                if dirty {
                    self.files.update(cx, |f, cx| {
                        f.set_conflict(&key, Some(Conflict::Deleted), cx)
                    });
                } else {
                    self.files.update(cx, |f, cx| f.drop_buffer(&key, cx));
                }
            }
            _ => {}
        }
    }

    /// The read-only source shows `text`.
    fn sync_read_only(&mut self, text: SharedString, cx: &mut Context<Self>) {
        if self.shown.as_ref() == Some(&text) {
            return;
        }
        let lang = language_for_path(&self.path);
        match &self.code {
            Some(code) => {
                let t = text.clone();
                code.update(cx, |c, cx| c.set_text(t, lang, cx));
            }
            None => {
                let (t, wrap) = (text.clone(), self.markdown);
                self.code = Some(cx.new(|cx| {
                    HighlightedText::new(t, lang, cx)
                        .with_line_numbers(!wrap)
                        .with_wrap(wrap)
                }));
            }
        }
        self.shown = Some(text);
    }

    /// The Markdown preview shows `text`.
    fn sync_markdown(&mut self, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown_md.as_ref() == Some(&text) {
            return;
        }
        match &self.preview {
            Some(md) => md.update(cx, |m, cx| m.set_text(&text, cx)),
            None => self.preview = Some(self.new_markdown(&text, window, cx)),
        }
        self.shown_md = Some(text);
    }

    /// Scrolls to a pending heading (Markdown preview) or line.
    fn apply_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (anchor, line) = {
            let f = self.files.read(cx);
            (
                f.pending_anchor.get(&self.key).cloned(),
                f.pending_line.get(&self.key).copied(),
            )
        };
        if let Some(id) = anchor {
            if let Some(md) = &self.preview {
                md.update(cx, |m, cx| m.scroll_to_anchor(&id, cx));
            }
            let key = self.key.clone();
            self.files
                .update(cx, |f, cx| f.set_pending_anchor(&key, None, cx));
        }
        if let Some(line) = line {
            let row = line.saturating_sub(1);
            if let Some(editor) = &self.editor {
                editor.update(cx, |e, cx| {
                    e.set_cursor_position(Position::new(row, 0), window, cx)
                });
            } else if let Some(code) = &self.code {
                code.update(cx, |c, cx| c.reveal_line(row as usize, cx));
            }
            let key = self.key.clone();
            self.files
                .update(cx, |f, cx| f.set_pending_line(&key, None, cx));
        }
    }

    /// ⌘S: saves the edits (if any) to the host.
    fn on_save(&mut self, _: &SaveFile, _: &mut Window, cx: &mut Context<Self>) {
        self.save(false, cx);
    }

    /// Saves the buffer; `overwrite` writes over whatever the host has.
    pub fn save(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let key = self.key.clone();
        let dirty = self
            .files
            .read(cx)
            .buffer(&key)
            .is_some_and(|b| b.dirty || overwrite);
        if dirty {
            self.files
                .update(cx, |f, cx| f.save_buffer(&key, overwrite, cx))
                .detach();
        }
    }

    /// Drops the edits for the host's copy (the conflict banner's Reload):
    /// the editor takes the last text read, or the buffer goes if that
    /// can't be edited, and a reload fetches the latest.
    pub fn discard_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key.clone();
        let (editor, preview) = {
            let f = self.files.read(cx);
            let Some(b) = f.buffer(&key) else { return };
            (b.editor.clone(), f.previews.get(&key).cloned())
        };
        match preview {
            Some(Loadable::Ok(p)) if read_only(&p, true).is_none() => {
                replace_text(&editor, &p.text, window, cx);
                self.files.update(cx, |f, cx| f.rebase(&key, p.text, cx));
            }
            _ => self.files.update(cx, |f, cx| f.drop_buffer(&key, cx)),
        }
        self.reload(cx);
        self.sync(window, cx);
    }

    /// MarkdownView.tsx's `follow`: other files open in tabs (scrolled to
    /// their heading), web links in the browser.
    fn new_markdown(
        &self,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MarkdownView> {
        let (host, wt) = (self.host.clone(), self.worktree.clone());
        let path = self.path.clone();
        cx.new(|cx| {
            MarkdownView::new(path, text, cx)
                .on_open_file(move |path, anchor, _, cx| {
                    let Some(state) = AppState::try_global(cx).cloned() else {
                        return;
                    };
                    if let Some(id) = anchor {
                        let key = file_key(&host, &wt, path);
                        state
                            .files
                            .update(cx, |f, cx| f.set_pending_anchor(&key, Some(id), cx));
                    }
                    state
                        .store
                        .update(cx, |s, cx| s.open_file_tab(&host, &wt, path, false, cx));
                })
                .on_open_web(|url, _, cx| {
                    let Some(state) = AppState::try_global(cx).cloned() else {
                        return;
                    };
                    let url = url.to_owned();
                    let open = state
                        .client
                        .call(move |_| async move { civet_client::open::open_web_url(&url).await });
                    let toaster = state.toaster.clone();
                    cx.spawn(async move |cx| {
                        if let Err(e) = open.await {
                            cx.update(|cx| {
                                toaster.push(
                                    cx,
                                    NewToast::error("Could not open link").body(e.message),
                                    Some(Duration::from_millis(6000)),
                                )
                            });
                        }
                    })
                    .detach();
                })
                .on_unresolved(|href, _, cx| {
                    if let Some(state) = AppState::try_global(cx).cloned() {
                        state.toaster.info(
                            cx,
                            format!("Can't open {href}"),
                            Duration::from_millis(3200),
                        );
                    }
                })
        })
    }

    fn root(&self, cx: &App) -> Option<String> {
        self.store
            .read(cx)
            .worktree_info(&self.host, &self.worktree)
            .map(|(_, info)| info.path.clone())
    }

    /// The header's state of the edits: "Saving…", an "Edited" dot, or
    /// why the file is read-only.
    fn edit_state(&self, file: Option<&FilePreview>, cx: &App) -> Option<AnyElement> {
        let p = cx.palette();
        if let Some(b) = self.files.read(cx).buffer(&self.key) {
            let label = if b.saving {
                "Saving…"
            } else if b.dirty {
                "Edited"
            } else {
                return None;
            };
            return Some(
                div()
                    .id("file-view-edited")
                    .debug_selector(|| "file-view-edited".into())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(div().size(px(6.)).rounded_full().bg(p.status_wait))
                    .child(label)
                    .into_any_element(),
            );
        }
        let file = file?;
        let can_save = save_supported(self.store.read(cx), &self.host);
        let why = match read_only(file, can_save)? {
            ReadOnly::Binary | ReadOnly::Truncated => return None,
            ReadOnly::NotUtf8 => "Read-only: the file is not valid UTF-8.".to_owned(),
            ReadOnly::OldDaemon => format!(
                "Read-only: editing needs civetd {SAVE_FILE_MIN_DAEMON_VERSION} or newer on this host."
            ),
        };
        Some(
            div()
                .id("file-view-read-only")
                .debug_selector(|| "file-view-read-only".into())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(text::XS)
                .text_color(p.faint)
                .tooltip(tooltip(why))
                .child(icon(IconName::Lock, 11., p.faint))
                .child("Read-only")
                .into_any_element(),
        )
    }

    fn header(
        &self,
        file: Option<&FilePreview>,
        source: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let edit_state = self.edit_state(file, cx);
        let (editable, dirty, saving) = match self.files.read(cx).buffer(&self.key) {
            Some(b) => (true, b.dirty, b.saving),
            None => (false, false, false),
        };
        let mut row = div()
            .flex_none()
            .h(px(32.))
            .flex()
            .items_center()
            .gap(px(4.))
            .border_b_1()
            .border_color(p.border)
            .pr(px(6.))
            .pl(px(12.))
            .child(
                div()
                    .id("file-view-path")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.soft)
                    .child(self.path.clone()),
            )
            .children(edit_state)
            .children(file.map(|f| {
                div()
                    .flex_none()
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(format_bytes(f.size))
            }));
        if editable {
            let save = icon_button("file-view-save", IconName::Save, 12., "Save (⌘S)", cx)
                .debug_selector(|| "file-view-save".into());
            row = row.child(if dirty && !saving {
                save.on_click(cx.listener(|this, _, _, cx| this.save(false, cx)))
                    .into_any_element()
            } else {
                save.opacity(0.5).into_any_element()
            });
        }
        if self.markdown {
            let (name, label) = if source {
                (IconName::Eye, "Show preview")
            } else {
                (IconName::Code, "Show source")
            };
            let key = self.key.clone();
            row = row.child(
                icon_button("file-view-source", name, 12., label, cx)
                    .debug_selector(|| "file-view-source".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.files.update(cx, |f, cx| f.toggle_source(&k, cx));
                    })),
            );
        }
        let reload = icon_button("file-view-reload", IconName::RotateCw, 12., "Reload", cx);
        row = row.child(if self.connected {
            reload
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                .into_any_element()
        } else {
            reload.opacity(0.5).into_any_element()
        });
        row.child(
            icon_button("file-view-copy", IconName::Copy, 12., "Copy path", cx).on_click(
                cx.listener(|this, _, _, cx| {
                    let text = match this.root(cx) {
                        Some(root) => abs_path(&root, &this.path),
                        None => this.path.clone(),
                    };
                    copy_with_toast(&text, cx);
                }),
            ),
        )
        .into_any_element()
    }

    /// The banner over an edited file whose host copy changed or went:
    /// take the host's copy (dropping the edits) or write the edits over it.
    fn conflict_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let conflict = self.files.read(cx).buffer(&self.key)?.conflict?;
        let p = cx.palette().clone();
        let (what, drop_label, keep_label) = match conflict {
            Conflict::Changed => (
                "This file changed on the host since you started editing it.",
                "Reload",
                "Overwrite",
            ),
            Conflict::Deleted => (
                "This file was deleted on the host.",
                "Discard",
                "Save anyway",
            ),
        };
        let button = |id: &'static str, label: &'static str, tip: &'static str| {
            let hover = p.hover;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_none()
                .h(px(22.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(p.border)
                .px(px(8.))
                .text_size(text::XS)
                .text_color(p.soft)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(tooltip(tip))
                .child(label)
        };
        Some(
            div()
                .id("file-view-conflict")
                .debug_selector(|| "file-view-conflict".into())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .border_b_1()
                .border_color(p.border)
                .bg(p.card)
                .px(px(12.))
                .py(px(6.))
                .child(icon(IconName::TriangleAlert, 12., p.status_wait))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(text::XS)
                        .text_color(p.soft)
                        .child(what),
                )
                .child(
                    button(
                        "file-view-conflict-reload",
                        drop_label,
                        "Drop your edits and show the host's copy",
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.discard_edits(window, cx))),
                )
                .child(
                    button(
                        "file-view-conflict-overwrite",
                        keep_label,
                        "Write your edits over the host's copy",
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                )
                .into_any_element(),
        )
    }

    /// The editor, filling the body.
    fn editor_body(&self, editor: &Entity<EditorState>, cx: &App) -> AnyElement {
        let p = cx.palette();
        let gutter = GutterStyle::default()
            .with_line_number_color(p.dim)
            .with_active_line_number_color(p.soft)
            .with_line_number_font_family(MONO_FONT)
            .with_line_number_font_size(text::SM);
        div()
            .id("file-view-editor")
            .debug_selector(|| "file-view-editor".into())
            .size_full()
            .bg(p.background)
            .child(
                Editor::new(editor)
                    .appearance(false)
                    .bordered(false)
                    .gutter_style(gutter)
                    .font_family(MONO_FONT)
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .h_full(),
            )
            .into_any_element()
    }
}

/// Puts `text` in `editor` (a reload or dropped edits), keeping the
/// selection and scroll position where they still fit.
fn replace_text(editor: &Entity<EditorState>, text: &str, window: &mut Window, cx: &mut App) {
    editor.update(cx, |e, cx| {
        let sel = e.selected_range();
        let scroll = e.scroll_offset();
        e.set_value(text.to_owned(), window, cx);
        let fit = |mut i: usize| {
            i = i.min(text.len());
            while !text.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        e.set_selected_range(fit(sel.start)..fit(sel.end), cx);
        e.set_scroll_offset(scroll, cx);
    });
}

/// `Message`: centred text-sm, quiet (or the error colour).
fn message(text: impl Into<SharedString>, error: bool, cx: &App) -> AnyElement {
    let p = cx.palette();
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .text_size(text::SM)
        .text_color(if error { p.status_err_text } else { p.quiet })
        .child(text.into())
        .into_any_element()
}

impl Render for FileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let source = self.showing_source(cx);
        if !source && let Some(editor) = self.editor.clone() {
            // The preview shows the edited text.
            let text = editor.read(cx).value();
            self.sync_markdown(text, window, cx);
        }
        let preview = self.files.read(cx).previews.get(&self.key).cloned();
        let file = preview.as_ref().and_then(|l| l.ok()).cloned();
        let header = self.header(file.as_ref(), source, cx);
        let banner = self.conflict_banner(cx);
        let body: AnyElement = if let Some(editor) = self.editor.clone() {
            let content = if source {
                self.editor_body(&editor, cx)
            } else {
                self.preview
                    .clone()
                    .map_or_else(|| div().into_any_element(), |m| m.into_any_element())
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .children(banner)
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element()
        } else {
            match preview {
                None | Some(Loadable::Loading) => message(
                    if self.connected {
                        "Loading…"
                    } else {
                        "Not connected."
                    },
                    false,
                    cx,
                ),
                Some(Loadable::Error { message: m, .. }) => message(m, true, cx),
                Some(Loadable::Ok(f)) if f.binary => message(
                    format!("Binary file ({}); not shown.", format_bytes(f.size)),
                    false,
                    cx,
                ),
                Some(Loadable::Ok(f)) => {
                    let notice = f.truncated.then(|| {
                        div()
                            .flex_none()
                            .border_b_1()
                            .border_color(p.border)
                            .px(px(12.))
                            .py(px(6.))
                            .text_size(text::XS)
                            .text_color(p.faint)
                            .child(format!(
                                "Showing the first {} of {}; read-only.",
                                format_bytes(PREVIEW_BYTES),
                                format_bytes(f.size)
                            ))
                    });
                    let content: Option<AnyElement> = if source {
                        self.code.clone().map(|c| c.into_any_element())
                    } else {
                        self.preview.clone().map(|m| m.into_any_element())
                    };
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .children(notice)
                        .child(div().flex_1().min_h_0().children(content))
                        .into_any_element()
                }
            }
        };
        div()
            .id("file-view")
            .key_context(FILE_VIEW)
            .on_action(cx.listener(Self::on_save))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.background)
            .child(header)
            .child(div().flex_1().min_h_0().child(self.axis_lock.wrap(body)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_like_the_ts() {
        assert_eq!(format_bytes(812), "812 B");
        assert_eq!(format_bytes(4300), "4.2 KB");
        assert_eq!(format_bytes(37 * 1024), "37 KB");
        assert_eq!(format_bytes(PREVIEW_BYTES), "256 KB");
        assert_eq!(format_bytes(1_363_149), "1.3 MB");
        assert_eq!(abs_path("/w/", "a/b"), "/w/a/b");
        assert_eq!(abs_path("/w", ""), "/w");
    }
}
