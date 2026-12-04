//! FileView.tsx: a file tab's contents (opened from the Files tab of the
//! right panel). The first 256 KB of the file, read-only, with line numbers
//! and syntax highlighting by extension ([`HighlightedText`]; files over
//! 100 KB stay plain); Markdown files are rendered ([`MarkdownView`]), with
//! a toggle to their source (soft-wrapped, no line numbers). Reloaded when
//! the tab is shown, when the window regains focus and on the reload
//! button.
//!
//! The data lives in [`Files`] (`previews`, `show_source`,
//! `pending_anchor`); a terminal's `path:line` link leaves a line to reveal
//! in `pending_line` (GPUI addition: the TS has no reveal).

use std::time::{Duration, Instant};

use civet_proto::FilePreview;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, SharedString, Subscription, Window, div, px,
};
use kit::toasts::NewToast;

use super::chrome::{IconName, icon_button, tooltip};
use super::highlighted_text::HighlightedText;
use super::markdown_view::MarkdownView;
use crate::app_state::AppState;
use crate::logic::highlight::language_for_path;
use crate::logic::markdown::is_markdown_path;
use crate::models::files::{Files, Loadable, PREVIEW_BYTES, file_key};
use crate::models::store::Store;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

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
    /// The numbered (or, for Markdown, wrapped) source.
    code: Option<Entity<HighlightedText>>,
    /// The rendered Markdown.
    preview: Option<Entity<MarkdownView>>,
    /// The text the two show.
    shown: Option<SharedString>,
    connected: bool,
    last_load: Instant,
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
            cx.observe(&state.store, |this, _, cx| {
                let connected = this.store.read(cx).is_connected(&this.host);
                if connected && !this.connected {
                    this.reload(cx);
                }
                this.connected = connected;
                cx.notify();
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
            code: None,
            preview: None,
            shown: None,
            connected,
            last_load: Instant::now(),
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

    /// The source view, once the file loaded.
    pub fn code(&self) -> Option<&Entity<HighlightedText>> {
        self.code.as_ref()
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

    /// Brings the child views in line with the loaded text, and applies a
    /// pending heading or line.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.files.read(cx).previews.get(&self.key) {
            Some(Loadable::Ok(p)) if !p.binary => SharedString::from(p.text.clone()),
            _ => return,
        };
        if self.shown.as_ref() != Some(&text) {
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
            if self.markdown {
                match &self.preview {
                    Some(md) => md.update(cx, |m, cx| m.set_text(&text, cx)),
                    None => self.preview = Some(self.new_markdown(&text, window, cx)),
                }
            }
            self.shown = Some(text);
        }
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
            if let Some(code) = &self.code {
                code.update(cx, |c, cx| {
                    c.reveal_line(line.saturating_sub(1) as usize, cx)
                });
            }
            let key = self.key.clone();
            self.files
                .update(cx, |f, cx| f.set_pending_line(&key, None, cx));
        }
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

    fn header(
        &self,
        file: Option<&FilePreview>,
        source: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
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
                    .tooltip(tooltip(self.path.clone()))
                    .child(self.path.clone()),
            )
            .children(file.map(|f| {
                div()
                    .flex_none()
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(format_bytes(f.size))
            }));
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let source = self.showing_source(cx);
        let preview = self.files.read(cx).previews.get(&self.key).cloned();
        let file = preview.as_ref().and_then(|l| l.ok()).cloned();
        let header = self.header(file.as_ref(), source, cx);
        let body: AnyElement = match preview {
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
                            "Showing the first {} of {}.",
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
        };
        div()
            .id("file-view")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.background)
            .child(header)
            .child(body)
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
