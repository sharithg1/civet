//! Sidebar.tsx: the worktree sidebar, laid out like Cursor's. It runs the
//! full window height: the traffic lights, the sidebar toggle and the
//! previous / next worktree arrows on top, then the nav (Search ⌘K), then one
//! section per host holding its floating workspaces, its projects and their
//! worktree rows (status dot, task / branch label, age of the newest
//! session; the selected one lists its tabs). Settings (and an Update pill
//! when a daemon upgrade waits) at the bottom.
//!
//! A host's projects are grouped by its working set (`logic::working_set`):
//! PINNED, RECENT (touched in the last 48 h, or an agent working), then a
//! collapsible "Other projects" row. A project row shows its aggregate
//! activity even when collapsed: a spinner while agents work, else the age
//! of its last interaction, a pin, or muted text when inactive.
//!
//! Hosts and projects collapse on a click of their header and reorder by
//! dragging it within their section (`logic::reorder`); the order is saved
//! in the prefs. Right click: a project's pin / expand all / hide / stop
//! tracking, a workspace's roots / removal, a worktree's menu (`menus`).
//! ⌘-click picks worktrees for "Send prompt".
//! What other phases own (prompts, lifecycle, spend…) goes through `stubs`.
//!
//! With the experimental `threadsSidebar` pref on, the body between the top
//! bar and the footer is the threads view instead (`threads`).

pub mod menus;
pub mod project_picker;
mod rows;
pub mod stubs;
#[cfg(test)]
mod tests;
pub mod threads;
#[cfg(test)]
mod threads_tests;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use civet_client::events::HostState;
use civet_transport::TransportKind;
use gpui::prelude::*;
use gpui::{
    Anchor, AnyElement, App, Context, DragMoveEvent, MouseButton, ScrollHandle, SharedString,
    Stateful, Subscription, Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenu};

use super::chrome::{
    IconName, host_meta, host_state_dot, icon, icon_button, kbd, sidebar_toggle, tooltip,
};
use crate::app_state::AppState;
use crate::logic::reorder::{DropLine, drop_line, move_to};
use crate::logic::working_set::{Section, merge_section_order};
use crate::models::layout::{AddProjectRequest, SettingsPage};
use crate::models::prefs::apply_order;
use crate::models::store::{HostView, is_folder_repo, is_workspace_repo};
use crate::theme::ActivePalette as _;

/// What a host header carries while dragged.
#[derive(Debug, Clone)]
pub struct HostDrag(pub String);

/// What a project header carries while dragged (it drops within its
/// section only).
#[derive(Debug, Clone)]
pub struct RepoDrag {
    pub host_id: String,
    pub repo: String,
    pub section: Section,
}

/// Where a project row sits: its section, its index there and the
/// section's projects (the drag targets).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Slot<'a> {
    pub section: Section,
    pub i: usize,
    pub ids: &'a [String],
}

/// The drag preview: nothing (the dragged item dims in place, as the TS).
struct Ghost;

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// An item being dragged and the insertion index it is held over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DragAt {
    pub id: String,
    pub to: usize,
}

/// The sidebar column under the root's resizable `aside`.
pub struct Sidebar {
    state: AppState,
    scroll: ScrollHandle,
    host_drag: Option<DragAt>,
    /// (host, section, drag) of a project.
    repo_drag: Option<(String, Section, DragAt)>,
    /// Projects (wtKey) whose "Archived" group is open.
    show_archived: HashSet<String>,
    /// The `seen` stamp that last opened a project's archived group (a
    /// selected archived worktree opens it, again on each re-selection).
    archived_opened_at: HashMap<String, u64>,
    /// The `seen` stamp of the selection last scrolled into view.
    scrolled_at: Rc<Cell<Option<u64>>>,
    /// The host whose "…" menu is open (its buttons stay visible).
    host_menu_open: Option<String>,
    /// The threads view's project picker, while open (and what it emits).
    picker: Option<(gpui::Entity<project_picker::ProjectPicker>, Subscription)>,
    /// The threads view's sections that show their threads (the rest
    /// show only their heading).
    open_sections: HashSet<crate::logic::threads::Group>,
    /// The thread in focus (`thread_key`) when the user collapsed each
    /// section: it folds away with the rest instead of staying shown.
    folded_focus: HashMap<crate::logic::threads::Group, String>,
    /// The thread being renamed (its title is a field).
    renaming: Option<threads::Renaming>,
    /// A pinned thread being dragged among the pins.
    pin_drag: Option<DragAt>,
    /// The redraw for when the next snoozed thread wakes (its time, ms).
    snooze_wake: Option<(u64, gpui::Task<()>)>,
    /// The thread last focused in each worktree (wsKey): its card stays
    /// selected while another tab there has the focus.
    last_thread: std::cell::RefCell<HashMap<String, civet_proto::PaneId>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for Sidebar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sidebar").finish_non_exhaustive()
    }
}

/// `ROW_ACTION`'s look: a 24 px icon button.
fn row_action(
    id: impl Into<gpui::ElementId>,
    name: IconName,
    label: SharedString,
    cx: &App,
) -> Stateful<Div> {
    icon_button(id, name, 14., label, cx)
}

use gpui::Div;

/// The 2 px drop line above or below a dragged-over item (`dropLineClass`).
fn drop_line_el(line: Option<DropLine>, cx: &App) -> Option<Div> {
    let line = line?;
    let d = div()
        .absolute()
        .left(px(8.))
        .right(px(8.))
        .h(px(2.))
        .rounded_full()
        .bg(cx.palette().ring);
    Some(match line {
        DropLine::Top => d.top(px(-1.)),
        DropLine::Bottom => d.bottom(px(-1.)),
    })
}

/// The insertion index for a drag at `y` over item `i` of `n` (its top /
/// bottom half), or None when the pointer isn't over it (the first and last
/// items also take the space above / below the list).
pub(crate) fn insertion_index(
    y: gpui::Pixels,
    bounds: gpui::Bounds<gpui::Pixels>,
    i: usize,
    n: usize,
) -> Option<usize> {
    if y < bounds.top() {
        (i == 0).then_some(0)
    } else if y >= bounds.bottom() {
        (i + 1 == n).then_some(n)
    } else if y < bounds.center().y {
        Some(i)
    } else {
        Some(i + 1)
    }
}

/// The upgrade tooltip (`civetd vX running, vY available…`).
fn upgrade_title(h: &HostView) -> Option<String> {
    let u = h.upgrade.as_ref()?;
    Some(format!(
        "civetd v{} running, v{} available: restart the daemon to upgrade",
        u.running_version, u.available_version
    ))
}

impl Sidebar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
            cx.observe(&state.layout, |_, _, cx| cx.notify()),
            cx.observe(&state.servers, |_, _, cx| cx.notify()),
        ];
        Self {
            state,
            scroll: ScrollHandle::new(),
            host_drag: None,
            repo_drag: None,
            show_archived: HashSet::new(),
            archived_opened_at: HashMap::new(),
            scrolled_at: Rc::new(Cell::new(None)),
            host_menu_open: None,
            picker: None,
            open_sections: crate::logic::threads::Group::ALL
                .into_iter()
                .filter(|g| g.starts_open())
                .collect(),
            folded_focus: HashMap::new(),
            renaming: None,
            pin_drag: None,
            snooze_wake: None,
            last_thread: Default::default(),
            _subs: subs,
        }
    }

    /// The hosts in sidebar order (`applyOrder(hostOrder, prefs.hostOrder)`).
    pub fn host_ids(&self, cx: &App) -> Vec<String> {
        let store = self.state.store.read(cx);
        let ids: Vec<String> = store
            .host_order
            .iter()
            .filter(|h| store.hosts.contains_key(*h))
            .cloned()
            .collect();
        apply_order(&ids, Some(&self.state.prefs.read(cx).get().host_order))
    }

    /// A host's projects (not workspaces) in sidebar order.
    pub fn repo_ids(&self, host_id: &str, cx: &App) -> Vec<String> {
        let store = self.state.store.read(cx);
        let ids: Vec<String> = store
            .repos
            .get(host_id)
            .into_iter()
            .flatten()
            .filter(|r| !is_workspace_repo(Some(r)))
            .map(|r| r.repo.id.0.clone())
            .collect();
        let prefs = self.state.prefs.read(cx).get();
        apply_order(&ids, prefs.repo_order.get(host_id).map(Vec::as_slice))
    }

    /// Whether a project's "Archived" group is open.
    pub fn archived_open(&self, wt_key: &str) -> bool {
        self.show_archived.contains(wt_key)
    }

    pub fn toggle_archived(&mut self, wt_key: &str, cx: &mut Context<Self>) {
        if !self.show_archived.remove(wt_key) {
            self.show_archived.insert(wt_key.to_owned());
        }
        cx.notify();
    }

    /// A row's right-click menu builder.
    fn row_menu(
        &self,
        entries: Vec<menus::MenuEntry>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |m, w, cx| menus::build(&entries, 224., m, w, cx)
    }

    // ── Drag to reorder ─────────────────────────────────────────────────

    fn host_drag_move(
        &mut self,
        i: usize,
        n: usize,
        e: &DragMoveEvent<HostDrag>,
        cx: &mut Context<Self>,
    ) {
        let Some(to) = insertion_index(e.event.position.y, e.bounds, i, n) else {
            return;
        };
        let at = DragAt {
            id: e.drag(cx).0.clone(),
            to,
        };
        if self.host_drag.as_ref() != Some(&at) {
            self.host_drag = Some(at);
            cx.notify();
        }
    }

    fn repo_drag_move(
        &mut self,
        host_id: &str,
        section: Section,
        i: usize,
        n: usize,
        e: &DragMoveEvent<RepoDrag>,
        cx: &mut Context<Self>,
    ) {
        let d = e.drag(cx);
        let y = e.event.position.y;
        // Over this row only: unlike the hosts, a section's first / last
        // row doesn't take the space beyond it (another section is there).
        let over = y >= e.bounds.top() && y < e.bounds.bottom();
        if d.host_id != host_id || d.section != section || !over {
            return;
        }
        let Some(to) = insertion_index(y, e.bounds, i, n) else {
            return;
        };
        let at = (
            host_id.to_owned(),
            section,
            DragAt {
                id: d.repo.clone(),
                to,
            },
        );
        if self.repo_drag.as_ref() != Some(&at) {
            self.repo_drag = Some(at);
            cx.notify();
        }
    }

    /// Drops a host where the drag last was; saves the order.
    pub(crate) fn drop_host(&mut self, d: &HostDrag, cx: &mut Context<Self>) {
        let Some(at) = self.host_drag.take().filter(|a| a.id == d.0) else {
            return;
        };
        let next = move_to(&self.host_ids(cx), &at.id, at.to);
        self.state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.host_order = next));
        cx.notify();
    }

    /// Drops a project where the drag last was within its section; saves
    /// its host's order (the other sections' projects keep their slots).
    pub(crate) fn drop_repo(&mut self, d: &RepoDrag, cx: &mut Context<Self>) {
        let Some((host, section, at)) = self
            .repo_drag
            .take()
            .filter(|(h, s, a)| *h == d.host_id && *s == d.section && a.id == d.repo)
        else {
            return;
        };
        let ids = self
            .state
            .store
            .read(cx)
            .project_sections(&host, cx)
            .get(section)
            .to_vec();
        let moved = move_to(&ids, &at.id, at.to);
        let next = merge_section_order(&self.repo_ids(&host, cx), &moved);
        self.state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.repo_order.insert(host, next);
            })
        });
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_drag_for_test(
        &mut self,
        host: Option<DragAt>,
        repo: Option<(String, Section, DragAt)>,
    ) {
        self.host_drag = host;
        self.repo_drag = repo;
    }

    // ── Pieces ──────────────────────────────────────────────────────────

    /// `SidebarTop`: the traffic-light inset, the toggle, the history arrows.
    fn top(&self, window: &Window, cx: &App) -> AnyElement {
        let has_active = self.state.store.read(cx).active.is_some();
        let inset = kit::chrome::traffic_lights_inset(window);
        let arrow = |id: &'static str, name, label: &'static str, step: i32| {
            let b = icon_button(id, name, 16., label, cx);
            if has_active {
                b.on_click(move |_, _, cx| {
                    if let Some(s) = AppState::try_store(cx) {
                        s.update(cx, |s, cx| s.cycle_worktree(step, cx));
                    }
                })
            } else {
                b.opacity(0.5)
            }
        };
        let row = div()
            .id("sidebar-top")
            .flex_none()
            .h(px(40.))
            .flex()
            .items_center()
            .gap(px(2.))
            .pr(px(8.))
            .pl(inset.max(px(8.)))
            .child(sidebar_toggle(true, cx))
            .child(div().flex_1().h_full())
            .child(arrow(
                "sidebar-prev",
                IconName::ArrowLeft,
                "Previous worktree (⌥↑)",
                -1,
            ))
            .child(arrow(
                "sidebar-next",
                IconName::ArrowRight,
                "Next worktree (⌥↓)",
                1,
            ));
        kit::chrome::WindowDrag::new().apply(row).into_any_element()
    }

    /// `SidebarNav`: Search (⌘K). New worktree (⌥N, a project's +), Add
    /// project (⌘O, a host's +), New workspace (a host's "…") and Send
    /// prompt (⇧⌘B, a worktree's menu) live elsewhere.
    fn nav(&self, cx: &App) -> Div {
        let layout = self.state.layout.clone();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(1.))
            .px(px(8.))
            .pt(px(4.))
            .child(nav_item(
                "nav-search",
                IconName::Search,
                "Search",
                Some("⌘K"),
                false,
                move |cx| layout.update(cx, |l, cx| l.set_switcher_open(true, cx)),
                cx,
            ))
    }

    /// `SelectionBar`: the worktrees ⌘-clicked for "Send prompt".
    fn selection_bar(&self, cx: &App) -> Option<Stateful<Div>> {
        let count = stubs::prompt_pick_count(cx);
        if count == 0 {
            return None;
        }
        let p = cx.palette().clone();
        let s = if count == 1 { "" } else { "s" };
        let hover = p.hover_strong;
        Some(
            div()
                .id("selection-bar")
                .mx(px(8.))
                .mb(px(4.))
                .h(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(kit::theme::radius::MD)
                .bg(p.muted)
                .pr(px(4.))
                .pl(px(8.))
                .text_size(kit::theme::text::SM)
                .tooltip(tooltip(format!(
                    "{count} worktree{s} selected (⌘-click to add or remove)"
                )))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_color(p.soft)
                        .child(format!("{count} selected")),
                )
                .child(
                    div()
                        .id("selection-send")
                        .h(px(24.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(4.))
                        .px(px(6.))
                        .text_color(p.body)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(icon(IconName::Send, 14., p.body))
                        .child("Send prompt…")
                        .on_click(|_, _, cx| stubs::open_send_prompt(Vec::new(), cx)),
                )
                .child(
                    icon_button("selection-clear", IconName::X, 14., "Clear selection", cx)
                        .on_click(|_, _, cx| stubs::clear_prompt_picks(cx)),
                ),
        )
    }

    /// `SidebarFooter`: Settings, and Update when a daemon upgrade waits.
    fn footer(&self, cx: &App) -> Div {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let upgrade = store.host_order.iter().find_map(|h| {
            let host = store.hosts.get(h)?;
            Some((h.clone(), upgrade_title(host)?))
        });
        let (hover, body) = (p.hover, p.body);
        let layout = self.state.layout.clone();
        div()
            .h(px(48.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .child(
                div()
                    .id("sidebar-settings")
                    .h(px(30.))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(kit::theme::radius::MD)
                    .px(px(8.))
                    .text_size(kit::theme::text::BASE)
                    .text_color(p.soft)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover).text_color(body))
                    .on_click(move |_, _, cx| {
                        layout.update(cx, |l, cx| l.set_settings(Some(SettingsPage::General), cx))
                    })
                    .child(icon(IconName::Settings, 16., p.quiet))
                    .child(div().truncate().child("Settings")),
            )
            .children(upgrade.map(|(host, title)| {
                let s = self.state.store.clone();
                div()
                    .id("sidebar-update")
                    .h(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(p.status_run)
                    .px(px(10.))
                    .text_size(kit::theme::text::SM)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::white())
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .tooltip(tooltip(title))
                    .on_click(move |_, _, cx| {
                        s.update(cx, |s, cx| s.request_restart_daemon(&host, cx))
                    })
                    .child("Update")
            }))
    }

    /// `HostSection`.
    fn host_section(
        &mut self,
        host: &HostView,
        i: usize,
        n: usize,
        ids: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let host_id = host.host_id.clone();
        let (collapsed, repo_ids) = {
            let prefs = self.state.prefs.read(cx).get();
            (
                prefs.collapsed_hosts.contains_key(&host_id),
                self.repo_ids(&host_id, cx),
            )
        };
        let line = self
            .host_drag
            .as_ref()
            .and_then(|d| drop_line(ids, &d.id, d.to, i));
        let dragging = self.host_drag.as_ref().is_some_and(|d| d.id == host_id);
        let group: SharedString = format!("host-head:{host_id}").into();
        let menu_open = self.host_menu_open.as_deref() == Some(host_id.as_str());

        let header = {
            let (h_click, h_add, h_menu) = (host_id.clone(), host_id.clone(), host_id.clone());
            let layout = self.state.layout.clone();
            let entries = menus::host_menu(host);
            let state_label = match host.state {
                HostState::Connected => format!("connected · {}", host_meta(host)),
                HostState::Connecting => "connecting".into(),
                HostState::Reconnecting => "reconnecting".into(),
                HostState::Failed => "failed".into(),
                HostState::Disconnected => "disconnected".into(),
            };
            let this = cx.entity().downgrade();
            div()
                .id(SharedString::from(format!("host-head:{host_id}")))
                .debug_selector(|| format!("host-head:{host_id}"))
                .group(group.clone())
                .mx(px(8.))
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                // Not over its open "…" menu.
                .on_click(move |_, _, cx| {
                    if let Some(s) = AppState::try_store(cx) {
                        s.update(cx, |s, cx| s.toggle_host_collapsed(&h_click, cx));
                    }
                })
                .on_drag(HostDrag(host_id.clone()), |_, _, _, cx| cx.new(|_| Ghost))
                .child(
                    div()
                        .id(SharedString::from(format!("host-label:{host_id}")))
                        .min_w_0()
                        .truncate()
                        .text_size(kit::theme::text::SM)
                        .text_color(p.quiet)
                        .child(host.label.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("host-dot:{host_id}")))
                        .debug_selector({
                            let s = format!("host-dot:{host_id}");
                            move || s
                        })
                        .flex_none()
                        .tooltip(tooltip(state_label))
                        .child(host_state_dot(host, cx)),
                )
                .when(collapsed, |d| {
                    d.child(icon(IconName::ChevronRight, 12., p.dim))
                })
                .children(host.upgrade.as_ref().map(|u| {
                    div()
                        .id(SharedString::from(format!("host-upgrade:{host_id}")))
                        .flex_none()
                        .font_family(kit::theme::MONO_FONT)
                        .text_size(kit::theme::text::XXS)
                        .text_color(p.status_wait)
                        .tooltip(tooltip(upgrade_title(host).unwrap_or_default()))
                        .child(format!("↑ v{}", u.available_version))
                }))
                .child(div().flex_1())
                // The meta gives way to the row actions on hover (by
                // opacity: a hover style must not change the layout).
                .child(
                    div()
                        .flex_none()
                        .relative()
                        .h_full()
                        .flex()
                        .items_center()
                        .when(host.state != HostState::Connected, |d| {
                            d.child(
                                div()
                                    .font_family(kit::theme::MONO_FONT)
                                    .text_size(kit::theme::text::XXS)
                                    .text_color(p.dim)
                                    .when(menu_open, |d| d.opacity(0.))
                                    .group_hover(group.clone(), |s| s.opacity(0.))
                                    .child(host_meta(host)),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("host-actions-wrap:{host_id}")))
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .right(px(-6.))
                                .flex()
                                .items_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(
                                    row_action(
                                        SharedString::from(format!("host-add:{host_id}")),
                                        IconName::FolderPlus,
                                        "Add project…".into(),
                                        cx,
                                    )
                                    .debug_selector({
                                        let s = format!("host-add:{host_id}");
                                        move || s
                                    })
                                    // Only on hover: not kept by the open
                                    // menu, as the TS's `hidden group-hover:grid`.
                                    .opacity(0.)
                                    .group_hover(group.clone(), |s| s.opacity(1.))
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            let host_id = Some(h_add.clone());
                                            layout.update(cx, |l, cx| {
                                                l.set_add_project(
                                                    Some(AddProjectRequest { host_id }),
                                                    cx,
                                                )
                                            });
                                        },
                                    ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "host-actions:{host_id}"
                                    )))
                                    .ghost()
                                    .with_size(px(24.))
                                    .icon(IconName::Ellipsis)
                                    .tooltip(format!("{} actions", host.label))
                                    .when(!menu_open, |b| {
                                        b.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                                    })
                                    .dropdown_menu_with_anchor(Anchor::TopRight, move |m, w, cx| {
                                        menus::build(&entries, 208., m, w, cx)
                                    })
                                    .on_open_change(
                                        move |open, _, cx| {
                                            let (open, id) = (*open, h_menu.clone());
                                            let _ = this.update(cx, |s, cx| {
                                                s.host_menu_open = open.then_some(id);
                                                cx.notify();
                                            });
                                        },
                                    ),
                                ),
                        ),
                )
        };

        let mut section = div()
            .id(SharedString::from(format!("host:{host_id}")))
            .relative()
            .mb(px(12.))
            .when(dragging, |d| d.opacity(0.5))
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<HostDrag>, _, cx| {
                    this.host_drag_move(i, n, e, cx)
                }),
            )
            .children(drop_line_el(line, cx))
            .child(header);
        if collapsed {
            return section.into_any_element();
        }
        if host.transport == Some(TransportKind::Stream) {
            section = section.child(
                div()
                    .mx(px(8.))
                    .px(px(8.))
                    .pb(px(4.))
                    .text_size(kit::theme::text::XXS)
                    .line_height(kit::theme::text::XXS_LINE)
                    .text_color(p.dim)
                    .child("via SSH tunnel (UDP unavailable)"),
            );
        }
        let (workspaces, folders, loaded) = {
            let store = self.state.store.read(cx);
            let repos = store.repos.get(&host_id);
            let ws: Vec<_> = repos
                .into_iter()
                .flatten()
                .filter(|r| is_workspace_repo(Some(r)))
                .cloned()
                .collect();
            let folders: HashMap<String, (bool, String)> = repos
                .into_iter()
                .flatten()
                .map(|r| {
                    (
                        r.repo.id.0.clone(),
                        (is_folder_repo(Some(r)), r.repo.name.clone()),
                    )
                })
                .collect();
            (ws, folders, repos.is_some())
        };
        for w in &workspaces {
            section = section.child(self.workspace_row(host, w, cx));
        }
        let (sections, other_open) = {
            let store = self.state.store.read(cx);
            (
                store.project_sections(&host_id, cx),
                store.other_projects_open(&host_id, cx),
            )
        };
        let host_for_drop = host_id.clone();
        let mut list = div()
            .id(SharedString::from(format!("repos:{host_id}")))
            .on_drop(cx.listener(move |this, d: &RepoDrag, _, cx| {
                if d.host_id == host_for_drop {
                    this.drop_repo(d, cx)
                }
            }));
        for (section, label) in [(Section::Pinned, "Pinned"), (Section::Recent, "Recent")] {
            let ids = sections.get(section);
            if ids.is_empty() {
                continue;
            }
            list = list.child(section_header(&host_id, label, cx));
            list = self.project_rows(list, host, section, ids, &folders, cx);
        }
        if !sections.other.is_empty() {
            list = list.child(other_projects_row(
                &host_id,
                sections.other.len(),
                other_open,
                cx,
            ));
            if other_open {
                list = self.project_rows(list, host, Section::Other, &sections.other, &folders, cx);
            }
        }
        section = section.child(list);
        if loaded && repo_ids.is_empty() {
            let (hover, body) = (p.hover, p.body);
            let layout = self.state.layout.clone();
            let h = host_id.clone();
            section = section.child(
                div()
                    .id(SharedString::from(format!("host-add-row:{host_id}")))
                    .debug_selector({
                        let s = format!("host-add-row:{host_id}");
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
                    .on_click(move |_, _, cx| {
                        let host_id = Some(h.clone());
                        layout.update(cx, |l, cx| {
                            l.set_add_project(Some(AddProjectRequest { host_id }), cx)
                        })
                    })
                    .child(icon(IconName::Plus, 16., p.quiet))
                    .child("Add a project…"),
            );
        }
        section.into_any_element()
    }

    /// One section's project rows (folder rows and project groups). A
    /// drag of this section's project that leaves them drops nothing.
    fn project_rows(
        &mut self,
        list: Stateful<Div>,
        host: &HostView,
        section: Section,
        ids: &[String],
        folders: &HashMap<String, (bool, String)>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let h = host.host_id.clone();
        let mut rows = div()
            .id(SharedString::from(format!("section-rows:{h}:{section:?}")))
            .on_drag_move(
                cx.listener(move |this, e: &DragMoveEvent<RepoDrag>, _, cx| {
                    let y = e.event.position.y;
                    let outside = y < e.bounds.top() || y >= e.bounds.bottom();
                    let ours = this
                        .repo_drag
                        .as_ref()
                        .is_some_and(|(dh, ds, _)| *dh == h && *ds == section);
                    if outside && ours {
                        this.repo_drag = None;
                        cx.notify();
                    }
                }),
            );
        for (i, id) in ids.iter().enumerate() {
            let Some((folder, name)) = folders.get(id).cloned() else {
                continue;
            };
            let slot = Slot { section, i, ids };
            rows = rows.child(if folder {
                self.folder_row(host, id, &name, slot, cx)
            } else {
                self.project_group(host, id, &name, slot, cx)
            });
        }
        list.child(rows)
    }
}

/// A section's label ("PINNED", "RECENT") over its projects.
fn section_header(host_id: &str, label: &str, cx: &App) -> Div {
    let p = cx.palette();
    let sel = format!("section:{host_id}:{}", label.to_lowercase());
    div()
        .debug_selector(move || sel)
        .mx(px(8.))
        .px(px(8.))
        .pt(px(8.))
        .h(px(26.))
        .flex()
        .items_center()
        .text_size(kit::theme::text::XXS)
        .line_height(kit::theme::text::XXS_LINE)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(p.dim)
        .child(label.to_uppercase())
}

/// The collapsible "Other projects" row: everything outside Pinned /
/// Recent, with its count.
fn other_projects_row(host_id: &str, count: usize, open: bool, cx: &App) -> Stateful<Div> {
    let p = cx.palette();
    let (hover, body) = (p.hover, p.body);
    let h = host_id.to_owned();
    let sel = format!("other-projects:{host_id}");
    let group: SharedString = sel.clone().into();
    let quiet = p.quiet;
    div()
        .id(SharedString::from(sel.clone()))
        .debug_selector(move || sel)
        .group(group.clone())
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
        .on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_store(cx) {
                s.update(cx, |s, cx| s.toggle_other_projects(&h, cx));
            }
        })
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    16.,
                    p.dim,
                )),
        )
        .child(div().min_w_0().flex_1().truncate().child("Other projects"))
        .child(
            div()
                .flex_none()
                .text_size(kit::theme::text::SM)
                .text_color(p.dim)
                .group_hover(group, move |s| s.text_color(quiet))
                .child(count.to_string()),
        )
}

/// `NavItem`: icon, label, the shortcut on hover.
#[allow(clippy::too_many_arguments)]
fn nav_item(
    id: &'static str,
    name: IconName,
    label: &'static str,
    hint: Option<&'static str>,
    disabled: bool,
    on_click: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let p = cx.palette().clone();
    let (hover, body) = (p.hover, p.body);
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .group(id)
        .h(px(30.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(kit::theme::radius::MD)
        .px(px(8.))
        .text_size(kit::theme::text::BASE)
        .text_color(p.soft)
        .when(disabled, |d| d.opacity(0.5))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(body))
                .on_click(move |_, _, cx| on_click(cx))
        })
        .child(icon(name, 16., p.quiet))
        .child(div().min_w_0().flex_1().truncate().child(label))
        .children(hint.map(|h| {
            kbd(h, cx)
                .opacity(0.)
                .when(!disabled, |d| d.group_hover(id, |s| s.opacity(1.)))
        }))
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.host_drag = None;
            self.repo_drag = None;
            self.pin_drag = None;
        }
        // A card's "Rename…" (from its menu, which can't reach the view).
        if let Some(key) = self.state.layout.read(cx).rename_thread.clone() {
            self.state.layout.update(cx, |l, _| l.rename_thread = None);
            if self.state.prefs.read(cx).get().threads_sidebar {
                self.start_rename(key, window, cx);
            }
        }
        let body = div()
            .id("sidebar-body")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.top(window, cx));
        // Experimental: the threads view in place of the hosts' tree.
        let body = if self.state.prefs.read(cx).get().threads_sidebar {
            self.schedule_snooze_wake(cx);
            body.children(self.threads_body(cx))
        } else {
            let ids = self.host_ids(cx);
            let n = ids.len();
            let mut sections = Vec::with_capacity(n);
            for (i, id) in ids.iter().enumerate() {
                let host = self.state.store.read(cx).hosts.get(id).cloned();
                if let Some(host) = host {
                    sections.push(self.host_section(&host, i, n, &ids, cx));
                }
            }
            body.child(self.nav(cx)).child(
                div()
                    .id("sidebar-scroll")
                    .debug_selector(|| "sidebar-scroll".into())
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .pt(px(12.))
                    .pb(px(12.))
                    .on_drop(cx.listener(|this, d: &HostDrag, _, cx| this.drop_host(d, cx)))
                    .children(sections),
            )
        };
        body.children(self.selection_bar(cx))
            .children(crate::views::servers::live_row(cx))
            .child(self.footer(cx))
    }
}
