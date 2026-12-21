//! [`TerminalPane`]: one daemon pane as a view (TerminalPane.tsx). The
//! contract between the workspace (split layout, tabs: `views/`) and the
//! terminal (`terminal/`): the workspace creates a pane view for (host,
//! pane), places it, tells it about its layout and the daemon's pane info,
//! and handles its [`TerminalEvent`]s; everything inside (attach, records,
//! input, header, find, history, file links, drops) is the terminal's.
//!
//! The workspace calls:
//! - [`TerminalPane::new`] (attaches right away; detaches when dropped);
//! - [`TerminalPane::set_multi_pane`] (a split: the 22 px title strip and
//!   the smaller padding) and [`TerminalPane::set_focused`] (the focused
//!   pane of its tab; unfocused split panes dim);
//! - [`TerminalPane::set_info`] whenever the daemon's `PaneInfo` changes
//!   (title, agent status, exit, worktree, cwd);
//! - [`TerminalPane::set_host_connected`] when its host connects or drops;
//! - [`TerminalPane::drop_files`] for files dropped elsewhere in the window
//!   when this is the focused pane, and [`TerminalPane::paste_as_file`]
//!   (the Edit menu) — ⇧⌘V in the pane works on its own;
//! - `cx.subscribe(&pane, …)` for [`TerminalEvent`].

use crate::views::chrome::status_dot;
use crate::views::chrome::{TipSide, TooltipExt as _};
use civet_client::hosts::HostFile;
use civet_proto::{AgentStatus, PaneId, PaneInfo, TermSize};
use gpui::prelude::*;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    MouseButton, Pixels, Point, SharedString, Subscription, Window, anchored, deferred, div, px,
    relative,
};
use gpui_component::menu::PopupMenu;
use kit::chrome::{DotKind, IconName, icon, menu_row};

use super::element::Padding;
use super::events::{OpenFileIn, TerminalEvent, Toast, pane_error_title};
use super::find_bar::{FindBar, FindBarEvent};
use super::history::{HistoryEvent, HistoryView};
use super::options::UNFOCUSED_PANE_OPACITY;
use super::search::FindAction;
use super::view::{FindNext, FindOpen, FindPrevious, ViewEvent};
use crate::client::Client;
use crate::logic::terminal_paths::{format_file_size, relative_to};
use crate::terminal::TerminalView;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// worktree-view.ts `paneDot`: the status dot of an agent pane.
pub fn pane_dot(info: &PaneInfo, connected: bool) -> DotKind {
    if !connected {
        return DotKind::Disc;
    }
    if info.agent.is_none() {
        return DotKind::Idle;
    }
    if info.exited && info.exit_code.is_some_and(|c| c != 0) {
        return DotKind::Err;
    }
    if info.exited {
        return DotKind::Idle;
    }
    match info.status {
        AgentStatus::NeedsInput => DotKind::Wait,
        AgentStatus::Running => DotKind::Run,
        _ => DotKind::Idle,
    }
}

/// TerminalPane.tsx's title: the daemon's title, else the command, else
/// `pane N`.
pub fn pane_title(info: Option<&PaneInfo>, pane: PaneId) -> String {
    match info {
        Some(i) if !i.title.is_empty() => i.title.clone(),
        Some(i) if !i.command.is_empty() && !i.command.join(" ").is_empty() => i.command.join(" "),
        _ => format!("pane {}", pane.0),
    }
}

/// The exited badge's text.
pub fn exited_label(exit_code: Option<i32>) -> String {
    match exit_code {
        Some(c) => format!("[process exited with code {c}]"),
        None => "[process exited]".to_owned(),
    }
}

/// A clicked file link's menu.
struct FileMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _sub: Subscription,
}

/// One attached daemon pane.
pub struct TerminalPane {
    client: Client,
    host: String,
    pane: PaneId,
    terminal: Entity<TerminalView>,
    find: Entity<FindBar>,
    history: Option<Entity<HistoryView>>,
    info: Option<PaneInfo>,
    multi_pane: bool,
    focused: bool,
    host_connected: bool,
    closed: bool,
    file_menu: Option<FileMenu>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<TerminalEvent> for TerminalPane {}

impl std::fmt::Debug for TerminalPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPane")
            .field("host", &self.host)
            .field("pane", &self.pane)
            .finish_non_exhaustive()
    }
}

impl TerminalPane {
    /// A view of `pane` on `host`, attaching to it right away (the host must
    /// be connected). Detaches when dropped.
    pub fn new(
        client: Client,
        host: String,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self::detached(client, host, pane, window, cx);
        this.attach(cx);
        this.load_info(cx);
        this
    }

    /// The pane without attaching (tests attach a [`super::io::RecordingIo`]
    /// to [`Self::terminal`] themselves).
    pub fn detached(
        client: Client,
        host: String,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let terminal = cx.new(|cx| TerminalView::new(TermSize::new(80, 24), cx));
        let find = cx.new(|cx| FindBar::new(terminal.clone(), window, cx));
        let subs = vec![
            cx.subscribe_in(&terminal, window, Self::on_view_event),
            cx.subscribe_in(
                &find,
                window,
                |this, _, ev: &FindBarEvent, window, cx| match ev {
                    FindBarEvent::Closed => {
                        this.terminal.read(cx).focus_handle(cx).focus(window, cx);
                        cx.notify();
                    }
                },
            ),
        ];
        Self {
            client,
            host,
            pane,
            terminal,
            find,
            history: None,
            info: None,
            multi_pane: false,
            focused: true,
            host_connected: true,
            closed: false,
            file_menu: None,
            _subs: subs,
        }
    }

    fn attach(&self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let (host, pane) = (self.host.clone(), self.pane);
        cx.spawn(async move |this, cx| {
            let c = client.clone();
            let h = host.clone();
            let rx = client
                .rt
                .spawn(async move { c.attach(&h, pane).await })
                .await;
            let _ = this.update(cx, |view, cx| {
                let err = match rx {
                    Ok(Ok(rx)) => {
                        let io = view.client.pane_io(&view.host, view.pane);
                        view.terminal.update(cx, |t, cx| {
                            t.attach(io, rx, cx);
                            t.refit(cx);
                        });
                        return;
                    }
                    Ok(Err(e)) => e.message,
                    Err(e) => e.to_string(),
                };
                tracing::warn!(pane = %pane, error = %err, "attach failed");
                view.toast_error(format!("attach failed: {err}"), cx);
            });
        })
        .detach();
    }

    /// The daemon's info about this pane, until the workspace pushes it.
    fn load_info(&self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let (host, pane) = (self.host.clone(), self.pane);
        cx.spawn(async move |this, cx| {
            let c = client.clone();
            let panes = client
                .rt
                .spawn(async move { c.hosts.list_panes(&host).await })
                .await;
            if let Ok(Ok(panes)) = panes
                && let Some(info) = panes.into_iter().find(|p| p.id == pane)
            {
                let _ = this.update(cx, |view, cx| {
                    if view.info.is_none() {
                        view.set_info(info, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn pane(&self) -> PaneId {
        self.pane
    }

    /// The terminal grid (focus target, selection, scrollback).
    pub fn terminal(&self) -> &Entity<TerminalView> {
        &self.terminal
    }

    /// The find bar.
    pub fn find_bar(&self) -> &Entity<FindBar> {
        &self.find
    }

    /// The history view, while open.
    pub fn history(&self) -> Option<&Entity<HistoryView>> {
        self.history.as_ref()
    }

    /// The daemon's info, once known.
    pub fn info(&self) -> Option<&PaneInfo> {
        self.info.as_ref()
    }

    /// The title the strip shows.
    pub fn title(&self) -> String {
        pane_title(self.info.as_ref(), self.pane)
    }

    /// Whether the process exited or the pane closed.
    pub fn exited(&self) -> bool {
        self.closed || self.info.as_ref().is_some_and(|i| i.exited)
    }

    /// One of several panes in its tab (title strip, smaller padding).
    pub fn set_multi_pane(&mut self, multi: bool, cx: &mut Context<Self>) {
        if self.multi_pane == multi {
            return;
        }
        self.multi_pane = multi;
        let pad = if multi {
            Padding::MULTI
        } else {
            Padding::SINGLE
        };
        self.terminal.update(cx, |t, cx| t.set_padding(pad, cx));
        if let Some(h) = &self.history {
            h.update(cx, |h, cx| h.set_multi_pane(multi, cx));
        }
        cx.notify();
    }

    /// The focused pane of its tab (unfocused split panes dim). Focusing
    /// the terminal is the workspace's: `window.focus(&pane.focus_handle(cx))`.
    pub fn set_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.focused != focused {
            self.focused = focused;
            cx.notify();
        }
    }

    /// The daemon's `PaneInfo` for this pane (title, status, exit, cwd).
    pub fn set_info(&mut self, info: PaneInfo, cx: &mut Context<Self>) {
        let cwd = (!info.cwd.is_empty()).then(|| info.cwd.clone());
        self.terminal.update(cx, |t, _| t.set_cwd(cwd));
        self.info = Some(info);
        cx.notify();
    }

    /// The host connected (re-check the size; file links and input error
    /// toasts on) or dropped.
    pub fn set_host_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.host_connected = connected;
        self.terminal
            .update(cx, |t, cx| t.set_host_connected(connected, cx));
        cx.notify();
    }

    /// Files dropped from the Finder for this pane (uploaded to a remote
    /// host first).
    pub fn drop_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        self.terminal.update(cx, |t, cx| t.drop_files(paths, cx));
    }

    /// Paste as File (⇧⌘V; the Edit menu's item).
    pub fn paste_as_file(&mut self, cx: &mut Context<Self>) {
        self.terminal.update(cx, |t, cx| t.paste_as_file(cx));
    }

    /// Open or close the history view ("Show older history").
    pub fn toggle_history(&mut self, cx: &mut Context<Self>) {
        if self.history.take().is_none() {
            self.open_history(cx);
        }
        cx.notify();
    }

    fn open_history(&mut self, cx: &mut Context<Self>) {
        if self.history.is_some() {
            return;
        }
        let live = self.terminal.clone();
        let multi = self.multi_pane;
        let h = cx.new(|cx| {
            let mut h = HistoryView::new(live, cx);
            h.set_multi_pane(multi, cx);
            h
        });
        self._subs
            .push(cx.subscribe(&h, |this, _, ev: &HistoryEvent, cx| match ev {
                HistoryEvent::Close => {
                    this.history = None;
                    cx.notify();
                }
            }));
        self.history = Some(h);
        cx.notify();
    }

    /// A find shortcut (⌘F / ⌘G / ⇧⌘G).
    pub fn find_shortcut(
        &mut self,
        action: FindAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find.update(cx, |f, cx| f.shortcut(action, window, cx));
        cx.notify();
    }

    fn toast_error(&mut self, message: String, cx: &mut Context<Self>) {
        cx.emit(TerminalEvent::Toast(Toast::error(
            pane_error_title(self.pane),
            message,
        )));
    }

    fn on_view_event(
        &mut self,
        _: &Entity<TerminalView>,
        ev: &ViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            ViewEvent::FindResults | ViewEvent::Gap(_) => cx.notify(),
            ViewEvent::OpenUrl(url) => cx.emit(TerminalEvent::OpenUrl(url.clone())),
            ViewEvent::FileLink {
                file,
                line,
                position,
            } => self.open_file_menu(file.clone(), *line, *position, window, cx),
            ViewEvent::Error(m) => self.toast_error(m.clone(), cx),
            ViewEvent::Toast(t) => cx.emit(TerminalEvent::Toast(t.clone())),
            ViewEvent::LargePaste => cx.emit(TerminalEvent::LargePaste),
            ViewEvent::Closed => {
                self.closed = true;
                cx.emit(TerminalEvent::Closed);
                cx.notify();
            }
            ViewEvent::ScrollTop => {
                // Nothing older than the live scrollback: an empty history
                // view would only take half the pane.
                if self.terminal.read(cx).has_older_history() {
                    self.open_history(cx);
                    self.terminal.update(cx, |t, cx| t.load_older_history(cx));
                }
            }
            ViewEvent::TitleChanged(t) => cx.emit(TerminalEvent::TitleChanged(t.clone())),
            ViewEvent::Focused => cx.emit(TerminalEvent::Focused),
            ViewEvent::Input => cx.emit(TerminalEvent::Input),
            ViewEvent::Sent { submit } => cx.emit(TerminalEvent::Sent { submit: *submit }),
        }
    }

    /// FileLinkMenu.tsx, at the click.
    fn open_file_menu(
        &mut self,
        file: HostFile,
        line: Option<u32>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = file
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&file.path)
            .to_owned();
        let worktree = self
            .info
            .as_ref()
            .and_then(|i| i.worktree.as_ref())
            .map(|w| w.0.clone());
        let relative = worktree
            .as_deref()
            .and_then(|w| relative_to(w, &file.path).map(str::to_owned));
        let local = self.client.hosts.is_local(&self.host).unwrap_or(true);
        let this = cx.weak_entity();
        let host = self.host.clone();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let open = |open_in: OpenFileIn| {
                let this = this.clone();
                let (host, path) = (host.clone(), file.path.clone());
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    let ev = TerminalEvent::OpenFile {
                        host: host.clone(),
                        path: path.clone(),
                        line,
                        open_in: open_in.clone(),
                    };
                    let _ = this.update(cx, |_, cx| cx.emit(ev));
                }
            };
            let mut menu = menu
                .min_w(px(220.))
                .max_w(px(420.))
                .label(format!("{name}  {}", format_file_size(file.size)))
                .separator();
            if let (Some(worktree), Some(relative)) = (worktree.clone(), relative.clone()) {
                menu = menu.item(
                    menu_row(IconName::FileText, "Open in Civet", "")
                        .on_click(open(OpenFileIn::Civet { worktree, relative })),
                );
            }
            let (icon_name, label) = if local {
                (IconName::ExternalLink, "Open in Default App")
            } else {
                (IconName::Download, "Download and Open")
            };
            menu = menu.item(menu_row(icon_name, label, "").on_click(open(OpenFileIn::DefaultApp)));
            let path = file.path.clone();
            menu.item(
                menu_row(IconName::Copy, "Copy Path", "").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
                }),
            )
        });
        menu.read(cx).focus_handle(cx).focus(window, cx);
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.file_menu = None;
            // Focus goes back to the terminal (`onClosed`).
            this.terminal.read(cx).focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        self.file_menu = Some(FileMenu {
            menu,
            position,
            _sub: sub,
        });
        cx.notify();
    }

    /// Whether the file link menu is open (tests).
    pub fn file_menu_open(&self) -> bool {
        self.file_menu.is_some()
    }

    fn pane_button(
        id: &'static str,
        name: IconName,
        label: &'static str,
        cx: &mut Context<Self>,
        f: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> impl IntoElement {
        let p = cx.palette();
        let (hover_bg, hover_fg) = (p.hover_strong, p.body);
        div()
            .id(id)
            .size(px(20.))
            .flex_none()
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(p.quiet)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .tip_side(label, TipSide::Bottom)
            // Keep the click from refocusing the pane (and its terminal).
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
            .child(icon(name, 12., p.quiet))
    }

    fn actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .opacity(0.)
            .group_hover("pane", |s| s.opacity(1.))
            .child(Self::pane_button(
                "pane-history",
                IconName::RotateCcwClock,
                "Show older history",
                cx,
                |this, _, cx| this.toggle_history(cx),
            ))
            .child(Self::pane_button(
                "pane-split-right",
                IconName::Columns2,
                "Split right",
                cx,
                |_, _, cx| cx.emit(TerminalEvent::SplitRight),
            ))
            .child(Self::pane_button(
                "pane-split-down",
                IconName::Rows2,
                "Split down",
                cx,
                |_, _, cx| cx.emit(TerminalEvent::SplitDown),
            ))
            .child(Self::pane_button(
                "pane-close",
                IconName::X,
                "Close pane",
                cx,
                |_, _, cx| cx.emit(TerminalEvent::ClosePane),
            ))
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        // The daemon keeps the pane; only this client stops receiving it.
        let _ = self.client.hosts.detach_pane(&self.host, self.pane);
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.terminal.read(cx).focus_handle(cx)
    }
}

impl Render for TerminalPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        let find_open = self.find.read(cx).open;
        let multi = self.multi_pane;
        let title: SharedString = self.title().into();
        let exited = self.exited();
        let exit_code = self.info.as_ref().and_then(|i| i.exit_code);
        let dot = self
            .info
            .as_ref()
            .filter(|i| i.agent.is_some())
            .map(|i| pane_dot(i, self.host_connected));
        let (ring, background, chrome) = (p.ring, p.background, p.chrome);
        let (border, faint, quiet) = (p.border, p.faint, p.quiet);

        let mut root = div()
            .id("terminal-pane")
            .key_context("TerminalPane")
            .group("pane")
            .relative()
            .size_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(background)
            .on_action(cx.listener(|this, _: &FindOpen, window, cx| {
                this.find_shortcut(FindAction::Open, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindNext, window, cx| {
                this.find_shortcut(FindAction::Next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
                this.find_shortcut(FindAction::Previous, window, cx)
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths = paths
                    .paths()
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                this.drop_files(paths, cx);
            }));

        if multi {
            root = root.child(
                div()
                    .h(px(22.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .font_family(MONO_FONT)
                    .text_size(text::XXS)
                    .text_color(faint)
                    .when_some(dot, |d, kind| d.child(status_dot(kind, 6., cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(self.focused, |d| d.text_color(quiet))
                            .child(title),
                    )
                    .child(self.actions(cx)),
            );
        }
        if let Some(h) = &self.history {
            root = root.child(
                div()
                    .h(relative(0.45))
                    .min_h(px(96.))
                    .flex_none()
                    .child(h.clone()),
            );
        }

        // The terminal, with what floats over its top right: the lone
        // pane's actions (beside the find bar), or a split's find bar.
        let mut host = div().relative().flex_1().min_h(px(0.)).child(
            div()
                .size_full()
                .when(multi && !self.focused, |d| {
                    d.opacity(UNFOCUSED_PANE_OPACITY)
                })
                .child(self.terminal.clone()),
        );
        if multi {
            if find_open {
                host = host.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .right(px(12.))
                        .child(self.find.clone()),
                );
            }
        } else {
            host = host.child(
                div()
                    .absolute()
                    .top(px(6.))
                    .right(px(12.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(background.opacity(0.8))
                    .when(find_open, |d| {
                        d.child(div().mr(px(4.)).child(self.find.clone()))
                    })
                    .child(self.actions(cx)),
            );
        }
        root = root.child(host);

        if exited {
            root = root.child(
                div()
                    .absolute()
                    .right(px(12.))
                    .bottom(px(8.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(border)
                    .bg(chrome)
                    .px(px(8.))
                    .py(px(2.))
                    .font_family(MONO_FONT)
                    .text_size(text::XXS)
                    .text_color(quiet)
                    .child(exited_label(exit_code)),
            );
        }
        // An OS file drag over the pane (main.css `[data-drop-target]`).
        root = root.child(
            div()
                .absolute()
                .inset_0()
                .border_2()
                .border_color(gpui::transparent_black())
                .group_drag_over::<ExternalPaths>("pane", move |s| {
                    s.border_color(ring).bg(ring.opacity(0.08))
                }),
        );
        if let Some(m) = &self.file_menu {
            root = root.child(
                deferred(
                    anchored()
                        .position(m.position)
                        .snap_to_window_with_margin(px(8.))
                        .child(m.menu.clone()),
                )
                .with_priority(1),
            );
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use civet_proto::WorktreeId;

    use super::*;

    fn info() -> PaneInfo {
        PaneInfo {
            id: PaneId(7),
            worktree: Some(WorktreeId("/w".into())),
            cwd: "/w".into(),
            command: vec!["bash".into(), "-l".into()],
            title: String::new(),
            size: TermSize::new(80, 24),
            agent: None,
            status: AgentStatus::Unknown,
            exit_code: None,
            exited: false,
            created_at_ms: 0,
            state: 0,
        }
    }

    #[test]
    fn titles_fall_back_to_the_command_then_the_pane() {
        let mut i = info();
        assert_eq!(pane_title(Some(&i), PaneId(7)), "bash -l");
        i.title = "vim".into();
        assert_eq!(pane_title(Some(&i), PaneId(7)), "vim");
        assert_eq!(pane_title(None, PaneId(7)), "pane 7");
    }

    #[test]
    fn agent_dots_follow_pane_dot() {
        let mut i = info();
        assert_eq!(pane_dot(&i, false), DotKind::Disc);
        assert_eq!(pane_dot(&i, true), DotKind::Idle);
        i.agent = Some("claude".into());
        i.status = AgentStatus::Running;
        assert_eq!(pane_dot(&i, true), DotKind::Run);
        i.status = AgentStatus::NeedsInput;
        assert_eq!(pane_dot(&i, true), DotKind::Wait);
        i.exited = true;
        i.exit_code = Some(2);
        assert_eq!(pane_dot(&i, true), DotKind::Err);
        i.exit_code = Some(0);
        assert_eq!(pane_dot(&i, true), DotKind::Idle);
    }

    #[test]
    fn the_exited_badge() {
        assert_eq!(exited_label(Some(1)), "[process exited with code 1]");
        assert_eq!(exited_label(None), "[process exited]");
    }
}
