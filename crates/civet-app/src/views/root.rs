//! App.tsx: the main window's root. Cursor-style columns: the sidebar and
//! the right panel run the full height with their own header rows; the main
//! column stacks the title bar (tabs), the workspace and the status bar.
//! Over them: settings, the connect dialog, the confirm dialog, the toasts.
//! With no host yet, the connect screen fills the window instead.
//!
//! The global shortcuts (`useShortcuts`) are actions bound in the
//! `Workspace` key context (this view's; see `keymap`). A handler that
//! doesn't apply calls `cx.propagate()`, so the key reaches the focused
//! terminal as it would in the Tauri app.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, MouseButton, MouseDownEvent,
    MouseMoveEvent, Subscription, Window, div, px,
};
use kit::panel_resize::{self, Edge, ResizeDrag};
use kit::theme::picker::{ThemePicker, ThemePickerEvent};

use super::cleanup_worktrees_dialog::CleanupWorktreesDialog;
use super::confirm::ConfirmView;
use super::connect_screen::ConnectScreen;
use super::dialogs::DialogLayer;
use super::new_thread::NewThreadView;
use super::prompt_dialog::PromptDialogView;
use super::right_panel::RightPanel;
use super::settings::SettingsView;
use super::sidebar::Sidebar;
use super::status_bar::StatusBar;
use super::title_bar::TitleBar;
use super::toasts::ToastsView;
use super::workspace::WorkspaceView;
use crate::actions::*;
use crate::app_state::AppState;
use crate::keymap::{WORKSPACE, option_shortcut_applies};
use crate::logic::pane_tree::SplitDirection;
use crate::models::layout::{AddProjectRequest, NewWorktreeRequest, SettingsPage};
use crate::models::prefs::{AgentKind, PrefValues, clamp_right_panel_width, clamp_sidebar_width};
use crate::theme::ActivePalette as _;

/// A panel edge being dragged, and the width it has reached.
#[derive(Debug, Clone, Copy)]
struct PanelDrag {
    drag: ResizeDrag,
    width: f32,
}

/// The main window's root view.
pub struct RootView {
    state: AppState,
    title_bar: Entity<TitleBar>,
    sidebar: Entity<Sidebar>,
    workspace: Entity<WorkspaceView>,
    status_bar: Entity<StatusBar>,
    toasts: Entity<ToastsView>,
    confirm: Entity<ConfirmView>,
    right_panel: Entity<RightPanel>,
    dialogs: Entity<DialogLayer>,
    cleanup: Entity<CleanupWorktreesDialog>,
    /// Settings (shown while `layout.settings` is set).
    settings: Entity<SettingsView>,
    /// The prompt dialog (shown while `prompts.dialog()` is set).
    prompt_dialog: Entity<PromptDialogView>,
    /// Whether settings / the prompt dialog were open at the last render
    /// (focus moves on open and back on close).
    settings_was_open: bool,
    dialog_was_open: bool,
    /// While the connect screen shows (dropped when it closes: the form
    /// starts empty each time, as the React component remounts).
    connect: Option<Entity<ConnectScreen>>,
    resize: Option<PanelDrag>,
    /// The colour theme picker, while open (⇧⌘T), and its events.
    theme_picker: Option<(Entity<ThemePicker>, Subscription)>,
    /// The threads view's new-thread composer: made on first use and
    /// kept (with its draft) while it is away.
    composer: Option<Entity<NewThreadView>>,
    /// The request the composer shows (`Layout::new_thread_seq`), while it
    /// is docked under the workspace.
    composer_shown: Option<u64>,
    /// The project it was last asked for.
    composer_req: Option<NewWorktreeRequest>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for RootView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootView").finish_non_exhaustive()
    }
}

impl RootView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        crate::app::guard_window_close(window, cx);
        let toaster = state.toaster.clone();
        let subs = vec![
            cx.observe(&state.layout, |_, _, cx| cx.notify()),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
            cx.observe(&state.floating, |_, _, cx| cx.notify()),
            cx.observe(&state.prompts, |_, _, cx| cx.notify()),
            // Native notifications only while no window is focused; back in
            // focus, catch up on what changed (store.ts's focus listener).
            cx.observe_window_activation(window, |_, window, cx| {
                let focused = window.is_window_active();
                AppState::global(cx).clone().set_window_focused(focused, cx);
            }),
            // A menu or popover that closes can leave the focus on an
            // element no longer drawn; keys then reach no binding (the TS's
            // window keydown always does). Give it back to the pane, as the
            // TS's `onCloseAutoFocus={restoreTerminalFocus}` does.
            // Dialogs and settings keep their own focus.
            cx.on_focus_lost(window, |this, window, cx| {
                if !this.overlay(cx) && this.state.layout.read(cx).settings.is_none() {
                    this.restore_focus(window, cx);
                }
            }),
        ];
        state.client.focused.store(
            window.is_window_active(),
            std::sync::atomic::Ordering::Relaxed,
        );
        Self {
            title_bar: cx.new(TitleBar::new),
            sidebar: cx.new(Sidebar::new),
            workspace: cx.new(|cx| WorkspaceView::new(window, cx)),
            status_bar: cx.new(StatusBar::new),
            toasts: cx.new(|cx| ToastsView::new(toaster, cx)),
            confirm: cx.new(ConfirmView::new),
            right_panel: cx.new(|cx| RightPanel::new(window, cx)),
            dialogs: cx.new(DialogLayer::new),
            cleanup: cx.new(|cx| CleanupWorktreesDialog::new(window, cx)),
            settings: cx.new(|cx| SettingsView::new(window, cx)),
            prompt_dialog: cx.new(PromptDialogView::new),
            settings_was_open: false,
            dialog_was_open: false,
            connect: None,
            resize: None,
            theme_picker: None,
            composer: None,
            composer_shown: None,
            composer_req: None,
            focus: cx.focus_handle(),
            state,
            _subs: subs,
        }
    }

    pub fn workspace(&self) -> &Entity<WorkspaceView> {
        &self.workspace
    }

    pub fn right_panel(&self) -> &Entity<RightPanel> {
        &self.right_panel
    }

    pub fn sidebar_view(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }

    pub fn dialogs(&self) -> &Entity<DialogLayer> {
        &self.dialogs
    }

    pub fn settings(&self) -> &Entity<SettingsView> {
        &self.settings
    }

    pub fn prompt_dialog(&self) -> &Entity<PromptDialogView> {
        &self.prompt_dialog
    }

    pub fn connect_screen(&self) -> Option<&Entity<ConnectScreen>> {
        self.connect.as_ref()
    }

    /// The new-thread composer (once opened; shown while
    /// `layout.new_thread` is set in the threads view).
    pub fn composer(&self) -> Option<&Entity<NewThreadView>> {
        self.composer.as_ref()
    }

    /// The colour theme picker, while open.
    pub fn theme_picker(&self) -> Option<&Entity<ThemePicker>> {
        self.theme_picker.as_ref().map(|(p, _)| p)
    }

    /// App.tsx's `overlay`: an open dialog (`[role=dialog]`).
    fn overlay(&self, cx: &App) -> bool {
        let l = self.state.layout.read(cx);
        l.show_connect
            || l.switcher_open
            || l.confirm.is_some()
            || l.new_worktree.is_some()
            || l.add_project.is_some()
            || l.remove_worktree.is_some()
            || l.resume_chat.is_some()
            || self.state.floating.read(cx).request.is_some()
            || self.cleanup.read(cx).is_open()
            || self.state.prompts.read(cx).dialog().is_some()
            || self.theme_picker.is_some()
    }

    fn has_hosts(&self, cx: &App) -> bool {
        !self.state.store.read(cx).host_order.is_empty()
    }

    /// The active worktree, when the ⌘ tab actions apply (not while it is
    /// being removed).
    fn tab_target(&self, cx: &App) -> Option<(String, String)> {
        let s = self.state.store.read(cx);
        let a = s.active.as_ref()?;
        (!s.is_removing(&a.host_id, &a.worktree)).then(|| (a.host_id.clone(), a.worktree.clone()))
    }

    /// The active worktree, on a connected host.
    fn connected_target(&self, cx: &App) -> Option<(String, String)> {
        let s = self.state.store.read(cx);
        let a = s.active.as_ref()?;
        s.is_connected(&a.host_id)
            .then(|| (a.host_id.clone(), a.worktree.clone()))
    }

    /// ⌘ actions after ⌘, : nothing while a dialog or settings is open.
    fn blocked(&self, cx: &App) -> bool {
        self.overlay(cx) || self.state.layout.read(cx).settings.is_some()
    }

    // ── Actions ─────────────────────────────────────────────────────────

    fn on_send_prompt(&mut self, _: &SendPrompt, _: &mut Window, cx: &mut Context<Self>) {
        if !self.has_hosts(cx) {
            return cx.propagate();
        }
        self.state.layout.update(cx, |l, cx| {
            l.set_switcher_open(false, cx);
            l.set_settings(None, cx);
        });
        self.state
            .prompts
            .update(cx, |p, cx| p.open_send_prompt(None, cx));
    }

    fn on_toggle_switcher(&mut self, _: &ToggleSwitcher, _: &mut Window, cx: &mut Context<Self>) {
        if !self.has_hosts(cx) {
            return cx.propagate();
        }
        self.state.layout.update(cx, |l, cx| {
            let open = !l.switcher_open;
            l.set_switcher_open(open, cx);
            l.set_settings(None, cx);
        });
    }

    fn on_add_project(&mut self, _: &AddProject, _: &mut Window, cx: &mut Context<Self>) {
        if self.overlay(cx) {
            return cx.propagate();
        }
        self.state.layout.update(cx, |l, cx| {
            l.set_add_project(Some(AddProjectRequest { host_id: None }), cx);
            l.set_settings(None, cx);
        });
    }

    fn on_open_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.state.layout.update(cx, |l, cx| {
            let page = if l.settings.is_some() {
                None
            } else {
                Some(SettingsPage::General)
            };
            l.set_settings(page, cx);
        });
    }

    /// ⇧⌘T / "Color Theme…": opens the theme picker over everything
    /// (settings too). Moving through it shows each theme; ⏎ saves the
    /// `theme` pref, Esc puts the saved one back.
    fn on_open_color_theme(
        &mut self,
        _: &OpenColorTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.theme_picker.is_some() {
            return;
        }
        let picker = cx.new(|cx| ThemePicker::new(window, cx));
        let sub = cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
            match *event {
                ThemePickerEvent::Preview(theme) => crate::theme::set(theme.id, cx),
                ThemePickerEvent::Confirm(theme) => {
                    // The pref's change applies it (already shown).
                    this.state
                        .prefs
                        .update(cx, |p, cx| p.update(cx, |v| v.theme = theme.id.to_owned()));
                    this.close_theme_picker(window, cx);
                }
                ThemePickerEvent::Cancel(theme) => {
                    crate::theme::set(theme.id, cx);
                    this.close_theme_picker(window, cx);
                }
            }
        });
        let h = picker.focus_handle(cx);
        window.focus(&h, cx);
        self.theme_picker = Some((picker, sub));
        cx.notify();
    }

    fn close_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_picker = None;
        if self.state.layout.read(cx).settings.is_some() {
            let h = self.settings.focus_handle(cx);
            window.focus(&h, cx);
        } else {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    fn on_new_terminal(&mut self, _: &NewTerminal, _: &mut Window, cx: &mut Context<Self>) {
        let Some((h, w)) = self.tab_target(cx).filter(|_| !self.blocked(cx)) else {
            return cx.propagate();
        };
        self.state
            .store
            .update(cx, |s, cx| s.new_terminal_tab(&h, &w, None, cx))
            .detach();
    }

    fn on_new_browser_tab(&mut self, _: &NewBrowserTab, _: &mut Window, cx: &mut Context<Self>) {
        let Some((h, w)) = self.tab_target(cx).filter(|_| !self.blocked(cx)) else {
            return cx.propagate();
        };
        let url = super::browser::default_url();
        self.state
            .store
            .update(cx, |s, cx| s.open_browser_tab(&h, &w, &url, cx));
    }

    /// The keys go to the composer, not to the workspace above it.
    fn composing(&self, window: &Window, cx: &App) -> bool {
        self.composer_shown.is_some()
            && self
                .composer
                .as_ref()
                .is_some_and(|c| c.read(cx).has_focus(window, cx))
    }

    fn split(&mut self, dir: SplitDirection, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked(cx) || self.composing(window, cx) || self.tab_target(cx).is_none() {
            return cx.propagate();
        }
        self.state
            .store
            .update(cx, |s, cx| s.split_focused(dir, cx))
            .detach();
    }

    fn on_close_focused(&mut self, _: &CloseFocused, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked(cx) {
            return cx.propagate();
        }
        // ⌘W in the composer closes it (its draft stays), never a pane of
        // the workspace above it.
        if self.composing(window, cx) {
            self.state
                .layout
                .update(cx, |l, cx| l.set_new_thread(None, cx));
            return;
        }
        if self.tab_target(cx).is_none() {
            return cx.propagate();
        }
        let has_tab = {
            let s = self.state.store.read(cx);
            s.active_workspace().and_then(|w| w.active()).is_some()
        };
        if !has_tab {
            return cx.propagate();
        }
        self.state.store.update(cx, |s, cx| s.close_focused(cx));
    }

    /// The ⌥ shortcuts: only when the keystroke doesn't compose a character
    /// and nothing modal is open; `run` returns false when it doesn't apply.
    fn option(
        &mut self,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Context<Self>) -> bool,
    ) {
        if self.blocked(cx) || !option_shortcut_applies(cx) || !run(self, cx) {
            cx.propagate();
        }
    }

    fn on_dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        let layout = self.state.layout.clone();
        let (switcher, settings) = {
            let l = layout.read(cx);
            (l.switcher_open, l.settings.is_some())
        };
        if switcher {
            layout.update(cx, |l, cx| l.set_switcher_open(false, cx));
        } else if settings && !self.overlay(cx) {
            layout.update(cx, |l, cx| l.set_settings(None, cx));
        } else if self.state.servers.read(cx).panel_open && !self.overlay(cx) {
            self.state
                .servers
                .update(cx, |s, cx| s.set_panel_open(false, cx));
        } else {
            cx.propagate();
        }
    }

    fn on_paste_as_file(&mut self, _: &PasteAsFile, _: &mut Window, cx: &mut Context<Self>) {
        // A focused terminal pane handles it first (terminal::view); here
        // nothing that can took it.
        self.state.toaster.info(
            cx,
            "Paste as File works in a terminal pane",
            std::time::Duration::from_millis(3200),
        );
    }

    // ── Panel resizing ──────────────────────────────────────────────────

    fn begin_resize(&mut self, edge: Edge, e: &MouseDownEvent, cx: &mut Context<Self>) {
        let prefs = self.state.prefs.read(cx).get();
        if e.click_count >= 2 {
            // Double click: back to the default width.
            let d = PrefValues::default();
            self.state.prefs.update(cx, |p, cx| {
                p.update(cx, |v| match edge {
                    Edge::Right => v.sidebar_width = d.sidebar_width,
                    _ => v.right_panel_width = d.right_panel_width,
                })
            });
            return;
        }
        let width = match edge {
            Edge::Right => prefs.sidebar_width_px(),
            _ => prefs.right_panel_width_px(),
        } as f32;
        self.resize = Some(PanelDrag {
            drag: ResizeDrag::begin(edge, e.position, width),
            width,
        });
        cx.notify();
    }

    fn move_resize(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(r) = &mut self.resize else { return };
        let w = f64::from(r.drag.size_at(e.position));
        r.width = match r.drag.edge() {
            Edge::Right => clamp_sidebar_width(w),
            _ => clamp_right_panel_width(w),
        } as f32;
        cx.notify();
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.resize.take() else { return };
        let w = f64::from(r.width);
        self.state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| match r.drag.edge() {
                Edge::Right => v.sidebar_width = w,
                _ => v.right_panel_width = w,
            })
        });
        cx.notify();
    }

    fn panel_width(&self, edge: Edge, cx: &App) -> f32 {
        if let Some(r) = self.resize.filter(|r| r.drag.edge() == edge) {
            return r.width;
        }
        let prefs = self.state.prefs.read(cx).get();
        (match edge {
            Edge::Right => prefs.sidebar_width_px(),
            _ => prefs.right_panel_width_px(),
        }) as f32
    }

    fn resize_handle(&self, edge: Edge, cx: &mut Context<Self>) -> AnyElement {
        let active = self.resize.is_some_and(|r| r.drag.edge() == edge);
        let this = cx.entity().downgrade();
        let id = if edge == Edge::Right {
            "sidebar-resize"
        } else {
            "right-panel-resize"
        };
        let h = panel_resize::handle(
            id,
            edge,
            active,
            cx.palette().border_strong,
            move |e, _, cx| {
                let _ = this.update(cx, |v, cx| v.begin_resize(edge, e, cx));
            },
        )
        .top_0()
        .bottom_0()
        // PanelResizeHandle.tsx: `aria-label={label}`, `title="Drag to
        // resize, double-click to reset"`.
        .tooltip(super::chrome::tooltip(
            "Drag to resize, double-click to reset",
        ));
        let half = panel_resize::HANDLE / 2.;
        if edge == Edge::Right {
            h.right(-half).into_any_element()
        } else {
            h.left(-half).into_any_element()
        }
    }

    // ── Rendering ───────────────────────────────────────────────────────

    /// Shows the composer while `layout.new_thread` is set (threads view
    /// only), making it on first use; another request while it shows moves
    /// it to that project, or just focuses it. Picking a thread leaves it
    /// open: it sits under whatever is in front.
    fn sync_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let threads = self.state.prefs.read(cx).get().threads_sidebar;
        let want = {
            let l = self.state.layout.read(cx);
            l.new_thread
                .clone()
                .filter(|_| threads)
                .map(|r| (r, l.new_thread_ask, l.new_thread_seq))
        };
        let Some((req, ask, seq)) = want else {
            let had_keys = self.composing(window, cx);
            self.composer_shown = None;
            if had_keys {
                self.restore_focus(window, cx);
            }
            return;
        };
        if self.composer_shown == Some(seq) {
            return;
        }
        let same = self.composer_shown.is_some() && self.composer_req.as_ref() == Some(&req);
        match &self.composer {
            // Shown for this already: the project picked since stays.
            Some(c) if same => c.update(cx, |c, cx| {
                if ask && c.provision().is_none() {
                    c.set_ask(true, window, cx);
                }
                c.focus(window, cx);
            }),
            Some(c) => c.update(cx, |c, cx| c.open(&req, ask, window, cx)),
            None => self.composer = Some(cx.new(|cx| NewThreadView::new(&req, ask, window, cx))),
        }
        self.composer_shown = Some(seq);
        self.composer_req = Some(req);
    }

    fn sync_connect(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        match (show, &self.connect) {
            (true, None) => {
                let view = cx.new(|cx| ConnectScreen::new(window, cx));
                view.update(cx, |v, cx| v.focus_input(window, cx));
                self.connect = Some(view);
            }
            (false, Some(_)) => self.connect = None,
            _ => {}
        }
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let width = self.panel_width(Edge::Right, cx);
        div()
            .id("sidebar")
            .relative()
            .flex_none()
            .h_full()
            .w(px(width))
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(p.border)
            .bg(p.sidebar)
            .child(self.resize_handle(Edge::Right, cx))
            .child(self.sidebar.clone())
            .into_any_element()
    }

    fn right_panel_column(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let width = self.panel_width(Edge::Left, cx);
        div()
            .id("right-panel")
            .debug_selector(|| "right-panel".into())
            .relative()
            .flex_none()
            .min_h_0()
            .w(px(width))
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(p.border)
            .bg(p.background)
            .child(self.resize_handle(Edge::Left, cx))
            .child(self.right_panel.clone())
            .into_any_element()
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let (show_connect, sidebar_open, right_open, settings) = {
            let l = self.state.layout.read(cx);
            (
                l.show_connect,
                l.sidebar_open,
                l.right_panel_open,
                l.settings.is_some(),
            )
        };
        let hosts = self.has_hosts(cx);
        self.sync_composer(window, cx);
        let composing = self.composer_shown.is_some();
        self.sync_connect(show_connect, window, cx);
        self.sync_focus(settings, window, cx);
        // A web page never keeps the keys under a dialog (one that doesn't
        // focus anything itself would otherwise type into the page).
        if self.overlay(cx) {
            self.workspace
                .update(cx, |w, cx| w.release_browser_focus(window, cx));
        }
        // Keys need a focused element on the root's path to reach the
        // Workspace bindings (no pane yet, a dialog just closed).
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        let root = div()
            .id("root")
            .key_context(WORKSPACE)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(kit::theme::UI_FONT)
            .text_size(kit::theme::text::SM)
            .line_height(kit::theme::text::SM_LINE)
            .text_color(p.body)
            .bg(p.background)
            .on_action(cx.listener(Self::on_send_prompt))
            .on_action(cx.listener(Self::on_toggle_switcher))
            .on_action(cx.listener(Self::on_add_project))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_open_color_theme))
            .on_action(cx.listener(Self::on_new_terminal))
            .on_action(cx.listener(Self::on_new_browser_tab))
            .on_action(
                cx.listener(|this, _: &SplitRight, w, cx| this.split(SplitDirection::Row, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SplitDown, w, cx| this.split(SplitDirection::Column, w, cx)),
            )
            .on_action(cx.listener(Self::on_close_focused))
            .on_action(cx.listener(|this, _: &PreviousWorktree, _, cx| {
                this.option(cx, |this, cx| {
                    this.state
                        .store
                        .update(cx, |s, cx| s.select_previous_worktree(cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &NextWorktreeInList, _, cx| {
                this.option(cx, |this, cx| {
                    this.state.store.update(cx, |s, cx| s.cycle_worktree(1, cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &PrevWorktreeInList, _, cx| {
                this.option(cx, |this, cx| {
                    this.state
                        .store
                        .update(cx, |s, cx| s.cycle_worktree(-1, cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.option(cx, |this, cx| {
                    this.state.layout.update(cx, |l, cx| l.toggle_sidebar(cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.option(cx, |this, cx| {
                    this.state
                        .layout
                        .update(cx, |l, cx| l.toggle_right_panel(cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, a: &ActivateTab, _, cx| {
                let i = a.0;
                this.option(cx, |this, cx| {
                    if this.state.store.read(cx).active.is_none() {
                        return false;
                    }
                    this.state
                        .store
                        .update(cx, |s, cx| s.activate_tab_index(i, cx));
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &NewWorktree, _, cx| {
                this.option(cx, |this, cx| {
                    // The threads view's "New thread" (its project filter):
                    // one target for the button and the shortcut.
                    if this.state.prefs.read(cx).get().threads_sidebar {
                        let target = this.sidebar_view().read(cx).new_thread_target(cx);
                        let Some(target) = target else {
                            return false;
                        };
                        this.state
                            .layout
                            .update(cx, |l, cx| l.set_new_thread(Some(target), cx));
                        return true;
                    }
                    let Some((host_id, wt)) = this.connected_target(cx) else {
                        return false;
                    };
                    let repo = this
                        .state
                        .store
                        .read(cx)
                        .worktree(&host_id, &wt)
                        .map(|w| w.repo.0.clone());
                    this.state.layout.update(cx, |l, cx| {
                        l.set_new_worktree(Some(NewWorktreeRequest { host_id, repo }), cx)
                    });
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &FocusPane, window, cx| {
                // One not mounted yet takes the focus as it mounts.
                if let Some(h) = this.workspace.read(cx).focused_pane_handle(cx) {
                    window.focus(&h, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuickAsk, _, cx| {
                // The threads view's only: the classic sidebar has no Asks.
                if this.blocked(cx) || !this.state.prefs.read(cx).get().threads_sidebar {
                    cx.propagate();
                    return;
                }
                let Some(target) = this.sidebar_view().read(cx).new_thread_target(cx) else {
                    cx.propagate();
                    return;
                };
                this.state
                    .layout
                    .update(cx, |l, cx| l.ask_new_thread(target, cx));
            }))
            .on_action(cx.listener(|this, _: &RunServers, _, cx| {
                this.option(cx, |this, cx| {
                    // The composer hides the thread and its pill.
                    this.composer_shown.is_none()
                        && this.state.servers.update(cx, |s, cx| s.shortcut(cx))
                })
            }))
            .on_action(cx.listener(|this, _: &OptionTerminal, _, cx| {
                this.option(cx, |this, cx| {
                    let Some((h, w)) = this.connected_target(cx) else {
                        return false;
                    };
                    this.state
                        .store
                        .update(cx, |s, cx| s.new_terminal_tab(&h, &w, None, cx))
                        .detach();
                    true
                })
            }))
            .on_action(cx.listener(|this, _: &NewClaudeTab, _, cx| {
                this.option(cx, |this, cx| this.agent_tab(AgentKind::Claude, cx))
            }))
            .on_action(cx.listener(|this, _: &NewCodexTab, _, cx| {
                this.option(cx, |this, cx| this.agent_tab(AgentKind::Codex, cx))
            }))
            .on_action(cx.listener(Self::on_dismiss))
            .on_action(cx.listener(Self::on_paste_as_file))
            // The Edit menu's Copy / Paste / Select All reach a terminal
            // pane as its own actions.
            .on_action(|_: &gpui_component::input::Copy, window, cx| {
                window.dispatch_action(Box::new(crate::terminal::view::Copy), cx)
            })
            .on_action(|_: &gpui_component::input::Paste, window, cx| {
                window.dispatch_action(Box::new(crate::terminal::view::Paste), cx)
            })
            .on_action(|_: &gpui_component::input::SelectAll, window, cx| {
                window.dispatch_action(Box::new(crate::terminal::view::SelectAll), cx)
            })
            .when(self.resize.is_some(), |d| {
                d.cursor_col_resize()
                    .on_mouse_move(
                        cx.listener(|this, e: &MouseMoveEvent, _, cx| this.move_resize(e, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_resize(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_resize(cx)),
                    )
            });

        if show_connect && !hosts {
            // First run: the connect screen, with the title row still
            // draggable above the card.
            let drag = kit::chrome::WindowDrag::new().apply(
                div()
                    .id("connect-drag")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(40.)),
            );
            return root
                .children(self.connect.clone())
                .child(drag)
                .children(self.theme_picker.as_ref().map(|(p, _)| p.clone()))
                .child(self.toasts.clone())
                .into_any_element();
        }

        root.flex()
            .when(sidebar_open, |d| d.child(self.sidebar(cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.title_bar.clone())
                    .child(self.workspace.clone())
                    .children(self.composer.clone().filter(|_| composing))
                    .child(self.status_bar.clone()),
            )
            .when(right_open, |d| d.child(self.right_panel_column(cx)))
            .when(settings, |d| d.child(self.settings.clone()))
            .child(self.dialogs.clone())
            .child(self.prompt_dialog.clone())
            .children(self.connect.clone())
            .child(self.cleanup.clone())
            .child(self.confirm.clone())
            .children(self.theme_picker.as_ref().map(|(p, _)| p.clone()))
            .child(self.toasts.clone())
            .into_any_element()
    }
}

impl RootView {
    /// Settings and the prompt dialog take the focus when they open and
    /// give it back to the focused pane when they close
    /// (`focusActiveTerminal` / `restoreTerminalFocus`).
    fn sync_focus(&mut self, settings: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = self.state.prompts.read(cx).dialog().is_some();
        if settings && !self.settings_was_open && !dialog {
            let h = self.settings.focus_handle(cx);
            window.focus(&h, cx);
        }
        let closed = (self.settings_was_open && !settings) || (self.dialog_was_open && !dialog);
        self.settings_was_open = settings;
        self.dialog_was_open = dialog;
        if closed && !settings && !dialog {
            self.restore_focus(window, cx);
        }
    }

    /// `restoreTerminalFocus`: the focused pane, else the root (whose
    /// key context holds the global shortcuts). The composer's task field
    /// while it shows.
    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_shown.is_some()
            && let Some(c) = &self.composer
        {
            c.update(cx, |c, cx| c.focus(window, cx));
            return;
        }
        match self.workspace.read(cx).focused_pane_handle(cx) {
            Some(h) => window.focus(&h, cx),
            None => window.focus(&self.focus, cx),
        }
    }

    fn agent_tab(&mut self, kind: AgentKind, cx: &mut Context<Self>) -> bool {
        let Some((h, w)) = self.connected_target(cx) else {
            return false;
        };
        self.state
            .store
            .update(cx, |s, cx| s.new_agent_tab(&h, &w, kind, cx))
            .detach();
        true
    }
}
