//! RightPanel.tsx: the right panel (Files / Changes / Branch / Ports),
//! styled after Cursor's review pane: its own header row of icon pills with
//! the panel toggle at the far right, then the selected tab's body. A
//! folder project (not a git repository) has no Changes or Branch: they are
//! hidden and Files shows instead. The column itself (width, resize handle,
//! border) is [`super::root`]'s.
//!
//! Files ([`FilesTab`]) and Ports ([`PortsTab`]) are Phase 5a's; Changes
//! and Branch ([`GitPanels`]) Phase 5b's.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, Subscription, Window, div, px};

use super::changes_tab::GitPanels;
use super::chrome::{IconName, icon, right_panel_toggle, tooltip};
use super::files_tab::FilesTab;
use super::ports_tab::PortsTab;
use crate::app_state::AppState;
use crate::models::changes::WindowShown;
use crate::models::prefs::RightTab;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// RightPanel.tsx `TABS`.
pub const RIGHT_TABS: [(RightTab, &str, IconName); 4] = [
    (RightTab::Files, "Files", IconName::FileText),
    (RightTab::Changes, "Changes", IconName::Diff),
    (RightTab::Branch, "Branch", IconName::GitBranch),
    (RightTab::Ports, "Ports", IconName::ArrowRightLeft),
];

/// `FOLDER_TABS`: a folder project's (no git).
pub const FOLDER_TABS: [RightTab; 2] = [RightTab::Files, RightTab::Ports];

/// Below this width only the selected tab keeps its label
/// (`@max-[21rem]`, the browser's 16 px rem).
pub const NARROW_WIDTH: f64 = 21. * 16.;

/// The tab the right panel shows: a folder falls back to Files. Why not
/// reset the pref: back in a repository the panel shows what the user last
/// picked there.
pub fn shown_right_tab(picked: RightTab, folder: bool) -> RightTab {
    if folder && !FOLDER_TABS.contains(&picked) {
        RightTab::Files
    } else {
        picked
    }
}

/// The right panel's contents (header and body).
pub struct RightPanel {
    files: Entity<FilesTab>,
    ports: Entity<PortsTab>,
    /// The Changes / Branch tabs and the Changes count of the active
    /// worktree, while the panel is open (they poll it).
    git: GitPanels,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for RightPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RightPanel").finish_non_exhaustive()
    }
}

/// Whether `window` counts as on screen for polling: always in background
/// mode ([`crate::app::background`]), whose hidden window is driven and
/// shot as if shown.
fn shown(window: &Window) -> bool {
    window.is_visible() || crate::app::background()
}

impl RightPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        // Why sync from the observers too: a hidden window draws no frames,
        // and the git panels must follow the active worktree regardless.
        let subs = vec![
            cx.observe_in(&state.layout, window, |this, _, window, cx| {
                this.sync_git(window, cx);
                this.sync_files(cx);
                cx.notify();
            }),
            cx.observe_in(&state.store, window, |this, _, window, cx| {
                this.sync_git(window, cx);
                this.sync_files(cx);
                cx.notify();
            }),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
            // `document.visibilityState` for the git pollers.
            cx.observe_window_visibility(window, |_, _, window, cx| {
                cx.set_global(WindowShown(shown(window)));
            }),
        ];
        cx.set_global(WindowShown(shown(window)));
        Self {
            files: cx.new(|cx| FilesTab::new(window, cx)),
            ports: cx.new(|cx| PortsTab::new("", "", false, cx)),
            git: GitPanels::default(),
            _subs: subs,
        }
    }

    /// The git panels (Changes, Branch, the count).
    pub fn git(&self) -> &GitPanels {
        &self.git
    }

    /// Follows the active worktree while the panel is open; drops the git
    /// views (and their polling) while it is closed.
    pub fn sync_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if AppState::global(cx).layout.read(cx).right_panel_open {
            self.git.sync(window, cx);
        } else {
            self.git = GitPanels::default();
        }
    }

    /// Points the Files tab at the active worktree while it is the tab
    /// shown (FilesTab mounting, which loads the listing). Why from the
    /// observers and not only while drawing: a hidden or occluded window
    /// draws no frames, so the first listing would not even be asked for
    /// until the window is next drawn.
    pub fn sync_files(&mut self, cx: &mut Context<Self>) {
        let state = AppState::global(cx).clone();
        if !state.layout.read(cx).right_panel_open {
            return;
        }
        let target = {
            let s = state.store.read(cx);
            s.active.as_ref().and_then(|a| {
                let folder = s.is_folder_worktree(&a.host_id, &a.worktree);
                let (repo, info) = s.worktree_info(&a.host_id, &a.worktree)?;
                // A workspace's roots may be repositories: it keeps the
                // ignored toggle.
                let kind_folder = repo.kind == civet_client::events::RepoKind::Folder;
                Some((
                    a.host_id.clone(),
                    a.worktree.clone(),
                    info.path.clone(),
                    s.is_connected(&a.host_id),
                    folder,
                    kind_folder,
                ))
            })
        };
        let Some((host, wt, root, connected, folder, kind_folder)) = target else {
            return;
        };
        if shown_right_tab(state.layout.read(cx).right_tab, folder) != RightTab::Files {
            return;
        }
        self.files.update(cx, |f, cx| {
            f.set_target(&host, &wt, &root, connected, kind_folder, cx)
        });
    }

    /// The Files tab's view.
    pub fn files_tab(&self) -> &Entity<FilesTab> {
        &self.files
    }

    /// The Ports tab's view.
    pub fn ports_tab(&self) -> &Entity<PortsTab> {
        &self.ports
    }

    /// The Changes tab's count in its pill (`ChangesCount`; it keeps
    /// polling while the panel is open). `showing`: the Changes tab is the
    /// one shown.
    fn changes_count(
        &mut self,
        host: &str,
        worktree: &str,
        showing: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let _ = showing;
        Some(self.git.count_for(host, worktree, cx).into_any_element())
    }

    /// The Changes tab's body (`<ChangesTab key={worktree} …/>`).
    fn changes_body(
        &mut self,
        host: &str,
        worktree: &str,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = connected;
        self.git
            .changes_for(host, worktree, window, cx)
            .into_any_element()
    }

    /// The Branch tab's body (RightPanel.tsx's `PanelBody` branch view).
    fn branch_body(
        &mut self,
        host: &str,
        worktree: &str,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = (connected, window);
        self.git.branch_for(host, worktree, cx).into_any_element()
    }

    /// The header row: the tabs (with counts), the toggle.
    fn top(&mut self, folder: bool, width: f64, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx).clone();
        let tab = shown_right_tab(state.layout.read(cx).right_tab, folder);
        let p = cx.palette().clone();
        let active = state.store.read(cx).active.clone();
        let forwards = active
            .as_ref()
            .and_then(|a| state.store.read(cx).forwards.get(&a.host_id))
            .map_or(0, Vec::len);
        let narrow = width < NARROW_WIDTH;
        let mut tabs = Vec::new();
        for &(id, label, name) in RIGHT_TABS
            .iter()
            .filter(|(id, ..)| !folder || FOLDER_TABS.contains(id))
        {
            let selected = id == tab;
            let (hover_bg, soft) = (p.hover, p.soft);
            let count = match id {
                RightTab::Changes => active.as_ref().and_then(|a| {
                    let (h, w) = (a.host_id.clone(), a.worktree.clone());
                    self.changes_count(&h, &w, selected, cx)
                }),
                RightTab::Ports if forwards > 0 => Some(
                    div()
                        .flex_none()
                        .font_family(MONO_FONT)
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .child(forwards.to_string())
                        .into_any_element(),
                ),
                _ => None,
            };
            tabs.push(
                div()
                    .id(label)
                    .h(px(28.))
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .rounded(kit::theme::radius::MD)
                    .px(px(6.))
                    .text_size(text::BASE)
                    .cursor_pointer()
                    .tooltip(tooltip(label))
                    .when(selected, |d| d.bg(p.card).text_color(p.body))
                    .when(!selected, |d| {
                        d.text_color(p.quiet)
                            .hover(move |s| s.bg(hover_bg).text_color(soft))
                    })
                    .child(icon(name, 14., if selected { p.body } else { p.quiet }))
                    .when(selected || !narrow, |d| {
                        d.child(div().min_w_0().truncate().child(label))
                    })
                    .children(count)
                    .on_click(move |_, _, cx| {
                        if let Some(s) = AppState::try_global(cx).cloned() {
                            s.layout.update(cx, |l, cx| l.set_right_tab(id, cx));
                        }
                    }),
            );
        }
        let row = div()
            .id("right-panel-top")
            .flex_none()
            .h(px(40.))
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(2.))
                    .children(tabs),
            )
            .child(div().flex_1().h_full())
            .child(right_panel_toggle(true, cx));
        kit::chrome::WindowDrag::new().apply(row).into_any_element()
    }

    /// `Empty`: without a worktree.
    fn empty(cx: &App) -> AnyElement {
        let p = cx.palette();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .px(px(32.))
            .pb(px(64.))
            .text_size(text::SM)
            .text_color(p.quiet)
            .child(icon(IconName::GitBranch, 20., p.dim))
            .child("Select a worktree.")
            .into_any_element()
    }

    /// `PanelBody`.
    fn body(&mut self, tab: RightTab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = AppState::global(cx).clone();
        let Some(active) = state.store.read(cx).active.clone() else {
            return Self::empty(cx);
        };
        let (host, wt) = (active.host_id, active.worktree);
        let (known, connected) = {
            let s = state.store.read(cx);
            (s.worktree_info(&host, &wt).is_some(), s.is_connected(&host))
        };
        if !known {
            return div().flex_1().into_any_element();
        }
        match tab {
            RightTab::Files => {
                self.sync_files(cx);
                self.files.clone().into_any_element()
            }
            RightTab::Changes => self.changes_body(&host, &wt, connected, window, cx),
            RightTab::Ports => {
                self.ports
                    .update(cx, |t, cx| t.set_target(&host, &wt, connected, cx));
                div()
                    .id("ports-scroll")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(6.))
                    .pt(px(4.))
                    .pb(px(12.))
                    .child(self.ports.clone())
                    .into_any_element()
            }
            RightTab::Branch => self.branch_body(&host, &wt, connected, window, cx),
        }
    }
}

impl Render for RightPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = AppState::global(cx).clone();
        let folder = {
            let s = state.store.read(cx);
            s.active
                .as_ref()
                .is_some_and(|a| s.is_folder_worktree(&a.host_id, &a.worktree))
        };
        let width = state.prefs.read(cx).get().right_panel_width_px();
        let tab = shown_right_tab(state.layout.read(cx).right_tab, folder);
        let top = self.top(folder, width, cx);
        let body = self.body(tab, window, cx);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(top)
            .child(body)
    }
}
