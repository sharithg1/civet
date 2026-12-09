//! The sidebar's rows: a floating workspace, a folder project, a project
//! group (header with its aggregate activity, worktrees, Archived), a
//! worktree row with its tabs and queued prompts.

use civet_client::events::RepoView;
use civet_proto::WorktreeInfo;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, MouseButton, SharedString, Window, canvas,
    div, point, px,
};
use gpui_component::Sizable as _;
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::spinner::Spinner;

use super::menus::{self, ProjectMenuCtx, WorktreeMenuCtx};
use super::stubs;
use super::{Ghost, RepoDrag, Sidebar, Slot, drop_line_el, row_action};
use crate::app_state::AppState;
use crate::logic::prompts::{prompt_preview, trigger_label};
use crate::logic::reorder::drop_line;
use crate::logic::working_set::{self, Trailing};
use crate::logic::worktree_view::{
    ClearedLabel, agent_name, ago, basename, cleared_parts, now_ms, worktree_branch, worktree_dot,
    worktree_task,
};
use crate::models::layout::NewWorktreeRequest;
use crate::models::prefs::{SidebarTabs, WorktreeLabel};
use crate::models::store::{HostView, shows_worktree_tabs, ws_key, wt_key};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{
    DotKind, IconName, agent_logo, has_agent_logo, icon, status_dot, tooltip, worktree_tabs,
};

/// Selects a worktree (a row click).
fn select(host_id: &str, worktree: &str, cx: &mut App) {
    if let Some(s) = AppState::try_store(cx) {
        s.update(cx, |s, cx| s.select_worktree(host_id, worktree, cx));
    }
}

/// The plain single-line row of a workspace / folder project.
fn plain_row(id: SharedString, selected: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
    let p = cx.palette();
    let hover = p.hover;
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .mx(px(8.))
        .mb(px(4.))
        .h(px(30.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(kit::theme::radius::MD)
        .px(px(8.))
        .when(selected, |d| d.bg(p.muted))
        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
}

/// What a project row shows and its menu needs, from the store and prefs.
struct ProjectState {
    trailing: Trailing,
    /// Worked on recently (or now): normal text, else muted.
    active: bool,
    /// The selected worktree is one of its worktrees.
    holds_selection: bool,
    menu: ProjectMenuCtx,
}

/// A project row's end (`working_set::trailing`): a spinner while agents
/// work, the last interaction's age, a pin, or the hidden mark.
fn trailing_el(id: &str, t: &Trailing, now: u64, cx: &App) -> Option<AnyElement> {
    let p = cx.palette();
    let (el, tip) = match t {
        Trailing::None => return None,
        Trailing::Working(n) => (
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(Spinner::new().xsmall().color(p.quiet))
                .when(*n > 1, |d| {
                    d.child(
                        div()
                            .text_size(kit::theme::text::SM)
                            .text_color(p.quiet)
                            .child(n.to_string()),
                    )
                }),
            if *n == 1 {
                "An agent is working".to_owned()
            } else {
                format!("{n} agents are working")
            },
        ),
        Trailing::Ago(ms) => (
            div()
                .text_size(kit::theme::text::SM)
                .text_color(p.quiet)
                .child(ago(*ms, now)),
            format!("Last active {} ago", ago(*ms, now)),
        ),
        Trailing::Pinned => (
            div().child(icon(IconName::Pin, 12., p.dim)),
            "Pinned".to_owned(),
        ),
        Trailing::Hidden => (
            div().child(icon(IconName::EyeOff, 12., p.dim)),
            "Hidden from Pinned and Recent".to_owned(),
        ),
    };
    Some(
        el.id(SharedString::from(format!("project-meta:{id}")))
            .debug_selector({
                let s = format!("project-meta:{id}");
                move || s
            })
            .flex_none()
            .tooltip(tooltip(tip))
            .into_any_element(),
    )
}

impl Sidebar {
    /// A project's activity, its row's end and its menu's state.
    fn project_state(
        &self,
        host_id: &str,
        repo: &str,
        connected: bool,
        folder: bool,
        now: u64,
        cx: &App,
    ) -> ProjectState {
        let store = self.state.store.read(cx);
        let prefs = self.state.prefs.read(cx).get();
        let k = wt_key(host_id, repo);
        let (pinned, hidden) = (
            prefs.pinned_repos.contains_key(&k),
            prefs.hidden_repos.contains_key(&k),
        );
        let activity = store.project_activity(host_id, repo, prefs);
        let holds_selection = store.active.as_ref().is_some_and(|a| {
            a.host_id == host_id
                && store
                    .worktree(host_id, &a.worktree)
                    .is_some_and(|w| w.repo.0 == repo)
        });
        let tabs = prefs
            .repo_worktree_tabs
            .get(&k)
            .copied()
            .or(match prefs.sidebar_tabs {
                SidebarTabs::All => Some(true),
                SidebarTabs::None => Some(false),
                SidebarTabs::Selected => None,
            });
        ProjectState {
            trailing: working_set::trailing(pinned, hidden, &activity, now),
            active: activity.is_recent(now),
            holds_selection,
            menu: ProjectMenuCtx {
                connected,
                pinned,
                hidden,
                folder,
                tabs,
            },
        }
    }

    /// The root of a single-worktree project and whether it is selected.
    fn root_of(&self, host_id: &str, repo: &str, cx: &App) -> (Option<WorktreeInfo>, bool) {
        let store = self.state.store.read(cx);
        let wt = store
            .worktrees
            .get(&wt_key(host_id, repo))
            .and_then(|l| l.first())
            .cloned();
        let selected = wt.as_ref().is_some_and(|w| {
            store
                .active
                .as_ref()
                .is_some_and(|a| a.host_id == host_id && a.worktree == w.id.0)
        });
        (wt, selected)
    }

    /// `WorkspaceRow`: a floating workspace; its roots in the tooltip.
    pub(super) fn workspace_row(
        &mut self,
        host: &HostView,
        ws: &RepoView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let host_id = host.host_id.clone();
        let repo = ws.repo.id.0.clone();
        let (wt, selected) = self.root_of(&host_id, &repo, cx);
        let roots = ws.roots.clone().unwrap_or_default();
        let mut title = vec![
            format!("{} · workspace", ws.repo.name),
            format!("{}:{}", host.label, ws.repo.path),
        ];
        title.extend(
            roots
                .iter()
                .map(|r| format!("→ {}{}", r.path, if r.missing { " (missing)" } else { "" })),
        );
        let missing = roots.iter().any(|r| r.missing);
        let count = if roots.len() == 1 {
            "1 root".to_owned()
        } else {
            format!("{} roots", roots.len())
        };
        let entries = menus::workspace_menu(&host_id, &repo, host.connected());
        let wid = wt.map(|w| w.id.0);
        let id: SharedString = format!("ws:{host_id}:{repo}").into();
        let menu = self.row_menu(id.clone(), entries, cx);
        let menu_open = self.row_menu_is_open(&id);
        plain_row(id, selected, cx)
            .when(!menu_open, |d| d.tooltip(tooltip(title.join("\n"))))
            .on_click(move |_, _, cx| {
                if let Some(w) = &wid {
                    select(&host_id, w, cx);
                }
            })
            .child(icon(IconName::Layers, 16., p.quiet))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(kit::theme::text::BASE)
                    .text_color(if selected { p.body } else { p.soft })
                    .child(ws.repo.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(kit::theme::MONO_FONT)
                    .text_size(kit::theme::text::XXS)
                    .text_color(if missing { p.status_wait } else { p.dim })
                    .child(count),
            )
            .context_menu(menu)
            .into_any_element()
    }

    /// The wrapper of a reorderable project: drop line, dimmed while
    /// dragged, the drag-move tracking (within its section).
    fn repo_wrapper(
        &self,
        host_id: &str,
        repo: &str,
        slot: Slot,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let drag = self
            .repo_drag
            .as_ref()
            .filter(|(h, s, _)| h == host_id && *s == slot.section);
        let line = drag.and_then(|(_, _, d)| drop_line(slot.ids, &d.id, d.to, slot.i));
        let dragging = drag.is_some_and(|(_, _, d)| d.id == repo);
        let h = host_id.to_owned();
        let (section, i, n) = (slot.section, slot.i, slot.ids.len());
        div()
            .id(SharedString::from(format!("repo:{host_id}:{repo}")))
            .relative()
            .when(dragging, |d| d.opacity(0.5))
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<RepoDrag>, _, cx| {
                    this.repo_drag_move(&h, section, i, n, e, cx)
                }),
            )
            .children(drop_line_el(line, cx))
    }

    /// `FolderProjectRow`: a folder project is one row (its root).
    pub(super) fn folder_row(
        &mut self,
        host: &HostView,
        repo: &str,
        name: &str,
        slot: Slot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let host_id = host.host_id.clone();
        let (wt, selected) = self.root_of(&host_id, repo, cx);
        let now = now_ms();
        let ps = self.project_state(&host_id, repo, host.connected(), true, now, cx);
        let title = format!(
            "{name} · folder (no git)\n{}:{}",
            host.label,
            wt.as_ref().map_or("", |w| w.path.as_str())
        );
        let entries = menus::project_menu(&host_id, repo, &ps.menu);
        let wid = wt.map(|w| w.id.0);
        let h = host_id.clone();
        let id: SharedString = format!("folder:{host_id}:{repo}").into();
        let menu = self.row_menu(id.clone(), entries, cx);
        let menu_open = self.row_menu_is_open(&id);
        let row = plain_row(id, selected, cx)
            .when(!menu_open, |d| d.tooltip(tooltip(title)))
            .on_click(move |_, _, cx| {
                if let Some(w) = &wid {
                    select(&h, w, cx);
                }
            })
            .on_drag(
                RepoDrag {
                    host_id: host_id.clone(),
                    repo: repo.to_owned(),
                    section: slot.section,
                },
                |_, _, _, cx| cx.new(|_| Ghost),
            )
            .child(icon(IconName::Folder, 16., p.quiet))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(kit::theme::text::BASE)
                    .text_color(if selected || ps.active {
                        p.body
                    } else {
                        p.quiet
                    })
                    .child(name.to_owned()),
            )
            .children(trailing_el(repo, &ps.trailing, now, cx))
            .context_menu(menu);
        self.repo_wrapper(&host_id, repo, slot, cx)
            .child(row)
            .into_any_element()
    }

    /// `ProjectGroup`: the header (collapse, activity, Clean up, +) and its
    /// worktrees.
    pub(super) fn project_group(
        &mut self,
        host: &HostView,
        repo: &str,
        name: &str,
        slot: Slot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let host_id = host.host_id.clone();
        let key = wt_key(&host_id, repo);
        let connected = host.connected();
        let now = now_ms();
        let ps = self.project_state(&host_id, repo, connected, false, now, cx);
        stubs::watch_repo_lifecycle(&host_id, repo, connected, cx);
        let stale = stubs::stale_count(&host_id, repo, cx);
        let (collapsed, live, archived, archived_selected_at) = {
            let store = self.state.store.read(cx);
            let prefs = self.state.prefs.read(cx).get();
            let list = store.worktrees.get(&key).cloned().unwrap_or_default();
            let (archived, live): (Vec<_>, Vec<_>) = list.into_iter().partition(|w| {
                prefs
                    .archived_worktrees
                    .contains_key(&ws_key(&host_id, &w.id.0))
            });
            let at = store
                .active
                .as_ref()
                .filter(|a| a.host_id == host_id && archived.iter().any(|w| w.id.0 == a.worktree))
                .and_then(|a| store.seen.get(&ws_key(&host_id, &a.worktree)).copied());
            (prefs.collapsed_repos.contains_key(&key), live, archived, at)
        };
        // Selecting an archived worktree (from the switcher, say) opens the
        // group, again on every re-selection.
        if let Some(at) = archived_selected_at
            && self.archived_opened_at.get(&key) != Some(&at)
        {
            self.archived_opened_at.insert(key.clone(), at);
            self.show_archived.insert(key.clone());
        }

        let group: SharedString = format!("project-head:{host_id}:{repo}").into();
        let hover = p.hover;
        let (h_click, r_click) = (host_id.clone(), repo.to_owned());
        // Cursor's disclosure: a folder when collapsed, a chevron when open
        // (and on hover, so the click target reads as a toggle). Swapped by
        // opacity: a hover style must not change the layout.
        let glyph = div()
            .flex_none()
            .relative()
            .size(px(16.))
            .when(collapsed, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .group_hover(group.clone(), |s| s.opacity(0.))
                        .child(icon(IconName::Folder, 16., p.quiet)),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(0.)
                        .group_hover(group.clone(), |s| s.opacity(1.))
                        .child(icon(IconName::ChevronRight, 16., p.quiet)),
                )
            })
            .when(!collapsed, |d| {
                d.child(icon(IconName::ChevronDown, 16., p.quiet))
            });
        let head_id: SharedString = format!("project-head:{host_id}:{repo}").into();
        let menu = self.row_menu(
            head_id.clone(),
            menus::project_menu(&host_id, repo, &ps.menu),
            cx,
        );
        let menu_open = self.row_menu_is_open(&head_id);
        let (h_new, r_new) = (host_id.clone(), repo.to_owned());
        let plus = row_action(
            SharedString::from(format!("project-new:{host_id}:{repo}")),
            IconName::Plus,
            format!("New worktree in {name} (⌥N)").into(),
            cx,
        )
        .debug_selector({
            let s = format!("project-new:{repo}");
            move || s
        })
        .opacity(0.)
        .when(connected, |d| {
            d.group_hover(group.clone(), |s| s.opacity(1.))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    if let Some(s) = AppState::try_global(cx).cloned() {
                        let req = NewWorktreeRequest {
                            host_id: h_new.clone(),
                            repo: Some(r_new.clone()),
                        };
                        s.layout
                            .update(cx, |l, cx| l.set_new_worktree(Some(req), cx));
                    }
                })
        });
        let cleanup = (stale > 0).then(|| {
            let (h, r) = (host_id.clone(), repo.to_owned());
            let s = if stale == 1 { "" } else { "s" };
            let (hs, body) = (p.hover_strong, p.body);
            div()
                .id(SharedString::from(format!(
                    "project-cleanup:{host_id}:{repo}"
                )))
                .h(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(kit::theme::radius::MD)
                .px(px(6.))
                .text_size(kit::theme::text::SM)
                .text_color(p.quiet)
                .tooltip(tooltip(format!(
                    "Clean up {stale} stale worktree{s} in {name}"
                )))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(!connected, |d| d.opacity(0.5))
                .when(connected, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(hs).text_color(body))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            stubs::open_cleanup(&h, &r, cx);
                        })
                })
                .child(icon(IconName::Brush, 12., p.quiet))
                .child(stale.to_string())
        });
        let header = div()
            .id(head_id)
            .debug_selector({
                let s = format!("project-head:{repo}");
                move || s
            })
            .group(group.clone())
            .mx(px(8.))
            .h(px(30.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(kit::theme::radius::MD)
            .px(px(8.))
            // A collapsed project holding the selection keeps its highlight.
            .when(collapsed && ps.holds_selection, |d| d.bg(p.muted))
            .when(!(collapsed && ps.holds_selection), |d| {
                d.hover(move |s| s.bg(hover))
            })
            .when(!menu_open, |d| {
                d.tooltip(tooltip("Click to collapse, drag to reorder"))
            })
            .on_click(move |_, _, cx| {
                if let Some(s) = AppState::try_store(cx) {
                    s.update(cx, |s, cx| s.toggle_repo_collapsed(&h_click, &r_click, cx));
                }
            })
            .on_drag(
                RepoDrag {
                    host_id: host_id.clone(),
                    repo: repo.to_owned(),
                    section: slot.section,
                },
                |_, _, _, cx| cx.new(|_| Ghost),
            )
            .child(glyph)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(kit::theme::text::BASE)
                    .text_color(if ps.active || ps.holds_selection {
                        p.body
                    } else {
                        p.quiet
                    })
                    .child(name.to_owned()),
            )
            .children(cleanup)
            // The activity gives way to the + on hover (by opacity: a
            // hover style must not change the layout).
            .child(
                div()
                    .flex_none()
                    .relative()
                    .h_full()
                    .min_w(px(16.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .children(trailing_el(repo, &ps.trailing, now, cx).map(|t| {
                        div()
                            .when(connected, |d| {
                                d.group_hover(group.clone(), |s| s.opacity(0.))
                            })
                            .child(t)
                    }))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right(px(-4.))
                            .flex()
                            .items_center()
                            .child(plus),
                    ),
            )
            .context_menu(menu);

        let mut wrapper = self.repo_wrapper(&host_id, repo, slot, cx).child(header);
        if !collapsed {
            let mut list = div().mb(px(4.)).flex().flex_col().gap(px(1.));
            for wt in &live {
                list = list.child(self.worktree_row(host, wt, false, cx));
            }
            if !archived.is_empty() {
                let open = self.archived_open(&key);
                let (hover, body) = (p.hover, p.body);
                let k = key.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("archived:{host_id}:{repo}")))
                        .debug_selector({
                            let s = format!("archived:{repo}");
                            move || s
                        })
                        .mx(px(8.))
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(kit::theme::radius::MD)
                        .px(px(8.))
                        .text_size(kit::theme::text::BASE)
                        .text_color(p.quiet)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover).text_color(body))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_archived(&k, cx)))
                        .child(
                            div()
                                .flex_none()
                                .size(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(IconName::Archive, 14., p.quiet)),
                        )
                        .child(div().flex_1().child("Archived"))
                        .child(
                            div()
                                .text_size(kit::theme::text::SM)
                                .text_color(p.dim)
                                .child(archived.len().to_string()),
                        )
                        .child(icon(
                            if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            14.,
                            p.dim,
                        )),
                );
                if open {
                    for wt in &archived {
                        list = list.child(self.worktree_row(host, wt, true, cx));
                    }
                }
            }
            wrapper = wrapper.child(list);
        }
        wrapper.into_any_element()
    }

    /// `WorktreeRow`.
    pub(super) fn worktree_row(
        &mut self,
        host: &HostView,
        wt: &WorktreeInfo,
        archived: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let host_id = host.host_id.clone();
        let key = ws_key(&host_id, &wt.id.0);
        let connected = host.connected();
        let picked = stubs::prompt_picked(&key, cx);
        let life = stubs::worktree_lifecycle(&host_id, &wt.repo.0, &wt.id.0, cx);
        let spend = stubs::worktree_spend(&host_id, &wt.id.0, cx);
        let busy = stubs::changes_busy(&key, cx);
        let lifecycle_supported = stubs::lifecycle_supported(&host_id, cx);
        let prefs = self.state.prefs.read(cx).get().clone();
        let store = self.state.store.read(cx);
        let selected = store
            .active
            .as_ref()
            .is_some_and(|a| a.host_id == host_id && a.worktree == wt.id.0);
        let unread = store.unread.get(&key).copied();
        let removing = store.removing.contains(&key);
        let pr = store.worktree_pull_request(&host_id, wt).cloned();
        let default_branch = store
            .repo(&host_id, &wt.repo.0)
            .and_then(|r| r.repo.default_branch.clone());
        let active_tab = store.workspaces.get(&key).and_then(|w| w.active_tab);
        let seen = store.seen.get(&key).copied();
        // File tabs stay in the title bar only: the sidebar lists sessions.
        let tabs: Vec<_> = worktree_tabs(store, &host_id, &wt.id.0)
            .into_iter()
            .filter(|t| t.file.is_none())
            .collect();
        let panes = store.panes_of_worktree(&host_id, &wt.id.0);
        let dot = worktree_dot(panes.iter().copied(), connected, unread);
        let task = if wt.is_main {
            None
        } else {
            worktree_task(wt, panes.iter().copied())
        };
        let newest = panes.iter().map(|p| p.created_at_ms).max();
        let queued = if removing {
            Vec::new()
        } else {
            let ids: Vec<_> = panes.iter().map(|p| p.id).collect();
            stubs::queued_prompts(&host_id, &ids, cx)
        };
        // Named like the tabs: "Claude 1", "Codex 1"… in pane order.
        let mut agents: Vec<_> = panes.iter().filter(|p| p.agent.is_some()).collect();
        agents.sort_by_key(|p| p.id);
        let mut counts: std::collections::HashMap<String, usize> = Default::default();
        let names: std::collections::HashMap<_, _> = agents
            .iter()
            .map(|p| {
                let kind = agent_name(p);
                let n = counts.entry(kind.clone()).or_default();
                *n += 1;
                (p.id, format!("{kind} {n}"))
            })
            .collect();
        let pane_titles: std::collections::HashMap<_, _> =
            panes.iter().map(|p| (p.id, p.title.clone())).collect();

        let current = ClearedLabel {
            branch: wt.branch.clone(),
            task: task.clone(),
        };
        let cleared = prefs.cleared_labels.get(&key);
        let hidden = cleared_parts(cleared, &current);
        if hidden.stale {
            let (h, w) = (host_id.clone(), wt.id.0.clone());
            let s = self.state.store.clone();
            cx.defer(move |cx| {
                s.update(cx, |s, cx| s.set_worktree_label_cleared(&h, &w, None, cx))
            });
        }
        // A cleared branch falls back to the worktree's folder name.
        let branch = if hidden.branch {
            basename(&wt.path).to_owned()
        } else {
            worktree_branch(wt)
        };
        let use_task =
            prefs.worktree_label == WorktreeLabel::Task && task.is_some() && !hidden.task;
        let title = if use_task {
            task.clone().unwrap_or_default()
        } else {
            branch.clone()
        };
        let clearable =
            (current.branch.is_some() && !hidden.branch) || (task.is_some() && !hidden.task);
        let show_tabs =
            !tabs.is_empty() && shows_worktree_tabs(&prefs, &host_id, &wt.repo.0, selected);
        let tooltip_text = if removing {
            format!("Removing {}:{}…", host.label, wt.path)
        } else {
            let ahead_behind = life.as_ref().and_then(|l| {
                let base = l.base.as_deref()?;
                (l.ahead > 0 || l.behind > 0)
                    .then(|| stubs::ahead_behind_title(l.ahead, l.behind, base))
            });
            [
                use_task.then(|| branch.clone()),
                Some(format!("{}:{}", host.label, wt.path)),
                wt.is_main.then(|| "Default worktree".to_owned()),
                ahead_behind,
                spend,
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
        };
        let row_id: SharedString = format!("wt:{key}").into();
        let menu_open = self.row_menu_is_open(&row_id);
        let menu = menus::worktree_menu(
            &host_id,
            wt,
            &WorktreeMenuCtx {
                pr,
                archived,
                label: clearable.then(|| current.clone()),
                life,
                lifecycle_supported,
                busy,
                default_branch,
            },
        );

        // Scroll into view on every selection, re-selecting this row too.
        let scroll_mark =
            (selected && seen.is_some() && self.scrolled_at.get() != seen).then(|| {
                let (mark, handle, seen) = (self.scrolled_at.clone(), self.scroll.clone(), seen);
                canvas(
                    move |bounds, window, _| {
                        mark.set(seen);
                        let view = handle.bounds();
                        let mut off = handle.offset();
                        if bounds.top() < view.top() {
                            off.y += view.top() - bounds.top();
                        } else if bounds.bottom() > view.bottom() {
                            off.y -=
                                (bounds.bottom() - view.bottom()).min(bounds.top() - view.top());
                        } else {
                            return;
                        }
                        handle.set_offset(point(off.x, off.y));
                        window.refresh();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            });

        let p_dot = if removing {
            Spinner::new().xsmall().color(p.faint).into_any_element()
        } else if dot == DotKind::Idle {
            div()
                .flex_none()
                .size(px(6.))
                .rounded_full()
                .bg(p.ghost)
                .into_any_element()
        } else {
            status_dot(dot, 6., cx).into_any_element()
        };
        let line = div()
            .h(px(30.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(p_dot),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .when(use_task || wt.is_main, |d| {
                        d.text_size(kit::theme::text::BASE)
                            .line_height(kit::theme::text::BASE_LINE)
                    })
                    .when(!(use_task || wt.is_main), |d| {
                        d.font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::SM)
                    })
                    .text_color(if selected || unread.is_some() {
                        p.body
                    } else {
                        p.soft
                    })
                    .child(title),
            )
            .when(wt.locked, |d| d.child(icon(IconName::Lock, 14., p.dim)))
            .children(if removing {
                Some(
                    div()
                        .flex_none()
                        .text_size(kit::theme::text::SM)
                        .text_color(p.quiet)
                        .child("Removing…"),
                )
            } else {
                newest.map(|ms| {
                    div()
                        .flex_none()
                        .text_size(kit::theme::text::SM)
                        .text_color(p.quiet)
                        .child(ago(ms, now_ms()))
                })
            });

        let tab_rows = show_tabs.then(|| {
            let mut col = div().mt(px(-2.)).mb(px(4.)).flex().flex_col();
            for (ti, t) in tabs.iter().enumerate() {
                let is_active = selected && t.id.map_or(ti == 0, |id| Some(id) == active_tab);
                let g: SharedString = format!("tab:{key}:{ti}").into();
                let agent = t.agent.as_ref().and_then(|a| a.agent.clone());
                let glyph = if t.agent.is_some() && has_agent_logo(agent.as_deref()) {
                    agent_logo(agent.as_deref(), 12., cx)
                } else if t.agent.is_some() {
                    None
                } else {
                    Some(icon(IconName::Terminal, 12., p.dim).into_any_element())
                };
                let (h, w, k, tid) = (host_id.clone(), wt.id.0.clone(), key.clone(), t.id);
                col = col.child(
                    div()
                        .id(SharedString::from(format!("tab:{key}:{ti}")))
                        .group(g.clone())
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pl(px(26.))
                        .text_size(kit::theme::text::SM)
                        .when(!menu_open, |d| {
                            d.tooltip(tooltip(format!("{} · {}", t.label, t.what.text)))
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let Some(s) = AppState::try_store(cx) else {
                                return;
                            };
                            if s.read(cx).is_removing(&h, &w) {
                                return;
                            }
                            s.update(cx, |s, cx| {
                                s.select_worktree(&h, &w, cx);
                                match tid {
                                    Some(id) => s.activate_tab(&k, id, cx),
                                    None => s.activate_tab_index(ti, cx),
                                }
                            });
                        })
                        .children(glyph)
                        .child(
                            div()
                                .flex_none()
                                .when(is_active, |d| d.text_color(p.body))
                                .when(!is_active, |d| {
                                    let soft = p.soft;
                                    d.text_color(p.quiet)
                                        .group_hover(g.clone(), move |s| s.text_color(soft))
                                })
                                .child(t.label.clone()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(p.dim)
                                .when(t.what.mono, |d| {
                                    d.font_family(kit::theme::MONO_FONT)
                                        .text_size(kit::theme::text::XS)
                                })
                                .child(t.what.text.clone()),
                        ),
                );
            }
            col
        });

        let queued_rows = (!queued.is_empty()).then(|| {
            let several = {
                let mut ps: Vec<_> = queued.iter().map(|q| q.pane).collect();
                ps.dedup();
                ps.len() > 1
            };
            let mut col = div().mt(px(-2.)).mb(px(4.)).flex().flex_col();
            for (qi, q) in queued.iter().enumerate() {
                let next = qi == 0 || queued[qi - 1].pane != q.pane;
                let pane_title = pane_titles
                    .get(&q.pane)
                    .filter(|t| !t.is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("pane {}", q.pane.0));
                let g: SharedString = format!("qp:{key}:{}", q.id).into();
                let (h1, h2, id) = (host_id.clone(), host_id.clone(), q.id);
                let (soft, hs, body) = (p.soft, p.hover_strong, p.body);
                col = col.child(
                    div()
                        .id(SharedString::from(format!("qp:{key}:{}", q.id)))
                        .group(g.clone())
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pl(px(26.))
                        .text_size(kit::theme::text::SM)
                        .when(!menu_open, |d| {
                            d.tooltip(tooltip(format!(
                                "Queued for {pane_title}, sent {}{}\n\n{}",
                                trigger_label(q.trigger),
                                if next { "" } else { " (after the one above)" },
                                q.text
                            )))
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            stubs::edit_queued_prompt(&h1, id, cx);
                        })
                        .child(icon(IconName::ListEnd, 12., p.dim))
                        .when(several && next, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_color(p.quiet)
                                    .child(names.get(&q.pane).cloned().unwrap_or_default()),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(p.quiet)
                                .group_hover(g.clone(), move |s| s.text_color(soft))
                                .child(prompt_preview(&q.text, 60)),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("qp-x:{key}:{}", q.id)))
                                .flex_none()
                                .size(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .opacity(0.)
                                .group_hover(g.clone(), |s| s.opacity(1.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hs).text_color(body))
                                .tooltip(tooltip("Cancel queued prompt"))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    stubs::cancel_queued_prompt(&h2, id, cx);
                                })
                                .child(icon(IconName::X, 12., p.dim)),
                        ),
                );
            }
            col
        });

        let (h, w, k) = (host_id.clone(), wt.id.0.clone(), key.clone());
        let hover = p.hover;
        let ring = p.status_run.opacity(0.7);
        let row = div()
            .id(row_id.clone())
            .debug_selector({
                let s = format!("wt:{}", wt.id.0);
                move || s
            })
            .relative()
            .mx(px(8.))
            .flex()
            .flex_col()
            .rounded(kit::theme::radius::MD)
            .px(px(8.))
            .when(selected, |d| d.bg(p.muted))
            .when(!selected && !removing, |d| d.hover(move |s| s.bg(hover)))
            .when(archived && !selected, |d| d.opacity(0.6))
            .when(removing, |d| d.opacity(0.5))
            .when(!menu_open, |d| d.tooltip(tooltip(tooltip_text)))
            .on_click(move |e: &ClickEvent, _: &mut Window, cx: &mut App| {
                if removing {
                    return;
                }
                // ⌘-click: pick for "Send prompt"; a plain click drops the picks.
                let m = e.modifiers();
                if m.platform || m.control {
                    return stubs::toggle_prompt_picked(&k, cx);
                }
                stubs::clear_prompt_picks(cx);
                select(&h, &w, cx);
            })
            .when(picked, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(kit::theme::radius::MD)
                        .border_1()
                        .border_color(ring),
                )
            })
            .children(scroll_mark)
            .child(line)
            .children(tab_rows)
            .children(queued_rows);
        if removing {
            row.into_any_element()
        } else {
            row.context_menu(self.row_menu(row_id, menu, cx))
                .into_any_element()
        }
    }
}
