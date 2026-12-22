//! TitleBar.tsx: the main column's header row (40 px). The sidebar toggle
//! (with the traffic-light inset) when the sidebar is closed, the compact
//! worktree selector (opens the switcher), the worktree's tabs as pills
//! (activate, double-click pins, middle-click / × closes, drag reorders),
//! the "+" menu, the host stats indicator, the "…" worktree menu and the
//! right panel toggle when the panel is closed. Empty parts drag the window.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, MouseButton, ScrollHandle, SharedString, Subscription,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

use crate::views::sidebar::menus::menu_row;
use gpui_component::{Disableable as _, Icon, Sizable as _};

use super::chrome::{
    self, DotKind, IconName, TabView, WindowDrag, agent_tab_icon, file_icon, has_agent_logo, icon,
    right_panel_toggle, sidebar_toggle, status_dot, worktree_tabs,
};
use crate::actions::{SplitDown, SplitRight};
use crate::app_state::AppState;
use crate::logic::worktree_view::{
    compact_worktree_name, pane_dot, worktree_branch, worktree_task,
};
use crate::models::layout::WorktreeRef;
use crate::models::prefs::{AgentKind, RightTab};
use crate::models::store::{Store, TabId, is_folder_repo, is_workspace_repo, ws_key};
use crate::theme::ActivePalette as _;

/// A tab being dragged in the strip.
#[derive(Debug, Clone)]
pub struct DraggedTab {
    key: String,
    id: TabId,
    label: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        div()
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(kit::theme::radius::MD)
            .bg(p.hover_strong)
            .text_size(kit::theme::text::BASE)
            .text_color(p.body)
            .child(self.label.clone())
    }
}

/// The title row.
pub struct TitleBar {
    drag: WindowDrag,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for TitleBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitleBar").finish_non_exhaustive()
    }
}

fn store_update(cx: &mut App, f: impl FnOnce(&mut Store, &mut Context<Store>)) {
    if let Some(store) = AppState::try_store(cx) {
        store.update(cx, f);
    }
}

impl TitleBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let s = AppState::global(cx).clone();
        Self {
            drag: WindowDrag::new(),
            scroll: ScrollHandle::new(),
            _subs: vec![
                cx.observe(&s.store, |_, _, cx| cx.notify()),
                cx.observe(&s.layout, |_, _, cx| cx.notify()),
                // The host stats indicator (Phase 6).
                cx.observe(&s.stats, |_, _, cx| cx.notify()),
                cx.observe(&s.prefs, |_, _, cx| cx.notify()),
                cx.observe(&s.servers, |_, _, cx| cx.notify()),
            ],
        }
    }

    /// `WorktreeTitle`: the short branch name; opens the switcher.
    fn worktree_title(store: &Store, a: &WorktreeRef, cx: &App) -> Option<AnyElement> {
        let p = cx.palette();
        let (repo, info) = store.worktree_info(&a.host_id, &a.worktree)?;
        let folder = is_folder_repo(Some(repo));
        let workspace = is_workspace_repo(Some(repo));
        let branch = worktree_branch(info);
        let task = (!info.is_main)
            .then(|| worktree_task(info, store.panes_of_worktree(&a.host_id, &a.worktree)))
            .flatten();
        let where_ = if workspace {
            format!("Workspace {}", repo.repo.name)
        } else if folder {
            "Folder".into()
        } else {
            repo.repo.name.clone()
        };
        let tip = [
            Some(branch.clone()),
            Some(format!("{where_} · {}", store.host_label(&a.host_id))),
            task,
            Some("Switch worktree (⌘K)".into()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
        let glyph = if workspace {
            IconName::Layers
        } else if folder {
            IconName::Folder
        } else {
            IconName::GitBranch
        };
        let (hover, body) = (p.hover, p.body);
        Some(
            div()
                .id("worktree-title")
                .group("worktree-title")
                .ml(px(-6.))
                .h(px(28.))
                .max_w(px(200.))
                .min_w_0()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .rounded(kit::theme::radius::MD)
                .cursor_pointer()
                .text_color(p.quiet)
                .hover(move |s| s.bg(hover).text_color(body))
                .tooltip(chrome::tooltip(tip))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| {
                    if let Some(s) = AppState::try_global(cx).cloned() {
                        s.layout.update(cx, |l, cx| l.set_switcher_open(true, cx));
                    }
                })
                .child(icon(glyph, 14., p.dim))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(kit::theme::MONO_FONT)
                        .text_size(kit::theme::text::SM)
                        .child(compact_worktree_name(&branch, 18)),
                )
                .child(icon(IconName::ChevronDown, 14., p.dim))
                .into_any_element(),
        )
    }

    fn tab_icon(
        t: &TabView,
        store: &Store,
        host: &str,
        connected: bool,
        active: bool,
        cx: &App,
    ) -> AnyElement {
        let p = cx.palette();
        if let Some((host, pane)) = &t.server {
            let ok = store.is_connected(host) && store.pane(host, *pane).is_some_and(|p| !p.exited);
            let dot = if ok { DotKind::Ok } else { DotKind::Err };
            return div()
                .flex_none()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .child(status_dot(dot, 6., cx))
                .into_any_element();
        }
        if let Some(agent) = &t.agent {
            let dot = pane_dot(store.pane(host, agent.id), connected);
            if has_agent_logo(agent.agent.as_deref()) {
                let ring = if active { p.card } else { p.background };
                return agent_tab_icon(agent.agent.as_deref(), dot, ring, cx).into_any_element();
            }
            return div()
                .flex_none()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .child(status_dot(dot, 6., cx))
                .into_any_element();
        }
        let glyph = if t.browser {
            IconName::Globe
        } else if t.diff {
            IconName::Diff
        } else if let Some(f) = &t.file {
            file_icon(f)
        } else {
            IconName::Terminal
        };
        icon(glyph, 14., p.quiet).into_any_element()
    }

    fn tabs(&self, store: &Store, a: &WorktreeRef, stats_open: bool, cx: &App) -> AnyElement {
        let p = cx.palette();
        let key = ws_key(&a.host_id, &a.worktree);
        let active_tab = if stats_open {
            None
        } else {
            store.workspaces.get(&key).and_then(|w| w.active_tab)
        };
        let connected = store.is_connected(&a.host_id);
        let removing = store.removing.contains(&key);
        let tabs = worktree_tabs(store, &a.host_id, &a.worktree);
        let (hover, hover_strong, soft, body) = (p.hover, p.hover_strong, p.soft, p.body);
        let strip = tabs.iter().enumerate().filter_map(|(i, t)| {
            let id = t.id?;
            let is_active = Some(id) == active_tab;
            let dirty = !t.diff
                && t.file
                    .as_deref()
                    .is_some_and(|path| store.is_file_dirty(&key, path));
            let group = SharedString::from(format!("tab-{id}"));
            let label = SharedString::from(t.label.clone());
            let k = key.clone();
            let (k_click, k_close, k_middle, k_drop) = (k.clone(), k.clone(), k.clone(), k.clone());
            let dragged = DraggedTab {
                key: k.clone(),
                id,
                label: label.clone(),
            };
            let mut el = div()
                .id(SharedString::from(format!("title-tab-{id}")))
                .debug_selector(move || format!("title-tab-{id}"))
                .group(group.clone())
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(28.))
                .pl(px(10.))
                .pr(px(4.))
                .rounded(kit::theme::radius::MD)
                .text_size(kit::theme::text::BASE)
                .when(is_active, |d| d.bg(p.card).text_color(p.body))
                .when(!is_active, |d| {
                    d.text_color(p.quiet)
                        .hover(move |s| s.bg(hover).text_color(soft))
                });
            if !removing {
                el = el
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                    .on_click(move |e, window, cx| {
                        // The active tab too: the composer may have the keys.
                        window.dispatch_action(Box::new(crate::actions::FocusPane), cx);
                        let k = k_click.clone();
                        store_update(cx, |s, cx| {
                            if e.click_count() >= 2 {
                                s.pin_tab(&k, id, cx);
                            } else {
                                s.activate_tab(&k, id, cx);
                            }
                        });
                    })
                    .on_mouse_up(MouseButton::Middle, move |_, _, cx| {
                        let k = k_middle.clone();
                        store_update(cx, |s, cx| s.close_tab(&k, id, cx));
                    })
                    .on_drag(dragged, |tab, _, _, cx| cx.new(|_| tab.clone()))
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(hover_strong))
                    .on_drop(move |d: &DraggedTab, _, cx| {
                        if d.key == k_drop {
                            let (k, from) = (k_drop.clone(), d.id);
                            store_update(cx, |s, cx| s.move_tab(&k, from, i, cx));
                        }
                    });
            }
            let close = div()
                .id(SharedString::from(format!("title-tab-close-{id}")))
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(p.quiet)
                .hover(move |s| s.bg(hover_strong).text_color(body))
                .when(!is_active, |d| {
                    d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let k = k_close.clone();
                    store_update(cx, |s, cx| s.close_tab(&k, id, cx));
                })
                .child(Icon::new(IconName::X).size(px(12.)));
            Some(
                el.child(Self::tab_icon(
                    t, store, &a.host_id, connected, is_active, cx,
                ))
                .child(
                    div()
                        .whitespace_nowrap()
                        .when(t.preview, |d| d.italic())
                        .child(label),
                )
                .when(t.pane_count > 1, |d| {
                    d.child(
                        div()
                            .text_size(kit::theme::text::SM)
                            .text_color(p.dim)
                            .child(t.pane_count.to_string()),
                    )
                })
                .when(dirty, |d| {
                    // Unsaved edits (closing asks first).
                    d.child(
                        div()
                            .id(SharedString::from(format!("title-tab-dirty-{id}")))
                            .debug_selector(|| "title-tab-dirty".into())
                            .flex_none()
                            .size(px(7.))
                            .rounded_full()
                            .bg(p.soft)
                            .tooltip(chrome::tooltip("Unsaved changes")),
                    )
                })
                .child(close),
            )
        });
        if let Some(i) = active_tab.and_then(|a| tabs.iter().position(|t| t.id == Some(a))) {
            self.scroll.scroll_to_item(i);
        }
        let (host, wt) = (a.host_id.clone(), a.worktree.clone());
        // `text-quiet`, `hover:text-foreground` (gpui-component's ghost
        // button draws its icon in the body colour).
        let new_tab = Button::new("title-new-tab")
            .ghost()
            .with_size(px(24.))
            .icon(IconName::Plus)
            .text_color(p.quiet)
            .ml(px(2.))
            .disabled(!connected || removing)
            .dropdown_menu(move |menu, _, _| {
                let (h1, w1) = (host.clone(), wt.clone());
                let (h2, w2) = (host.clone(), wt.clone());
                let (h3, w3) = (host.clone(), wt.clone());
                let (h4, w4) = (host.clone(), wt.clone());
                menu.min_w(px(200.))
                    .item(menu_item("Claude Code", "⌥C").on_click(move |_, _, cx| {
                        let (h, w) = (h1.clone(), w1.clone());
                        store_update(cx, |s, cx| {
                            s.new_agent_tab(&h, &w, AgentKind::Claude, cx).detach()
                        });
                    }))
                    .item(menu_item("Codex", "⌥X").on_click(move |_, _, cx| {
                        let (h, w) = (h2.clone(), w2.clone());
                        store_update(cx, |s, cx| {
                            s.new_agent_tab(&h, &w, AgentKind::Codex, cx).detach()
                        });
                    }))
                    .item(menu_item("Terminal", "⌥T").on_click(move |_, _, cx| {
                        let (h, w) = (h3.clone(), w3.clone());
                        store_update(cx, |s, cx| s.new_terminal_tab(&h, &w, None, cx).detach());
                    }))
                    .item(menu_item("Browser", "⇧⌘O").on_click(move |_, _, cx| {
                        let (h, w) = (h4.clone(), w4.clone());
                        let url = super::browser::default_url();
                        store_update(cx, |s, cx| {
                            s.open_browser_tab(&h, &w, &url, cx);
                        });
                    }))
                    .separator()
                    .item(menu_item("Split right", "⌘D").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(SplitRight), cx);
                    }))
                    .item(menu_item("Split down", "⇧⌘D").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(SplitDown), cx);
                    }))
            });
        div()
            .flex()
            .items_center()
            .min_w_0()
            .child(
                div()
                    .id("title-tabs")
                    .ml(px(8.))
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .when(removing, |d| d.opacity(0.5))
                    .children(strip),
            )
            // `title="New tab"`: the native tooltip, at the pointer.
            .child(
                div()
                    .id("title-new-tab-tip")
                    .flex_none()
                    .tooltip(chrome::tooltip("New tab"))
                    .child(new_tab),
            )
            .into_any_element()
    }

    /// `WorktreeActions`: the "…" menu.
    fn worktree_actions(store: &Store, a: &WorktreeRef, cx: &App) -> Option<AnyElement> {
        let quiet = cx.palette().quiet;
        let (repo, info) = store.worktree_info(&a.host_id, &a.worktree)?;
        let folder = is_folder_repo(Some(repo));
        let remote = format!("{}:{}", store.host_label(&a.host_id), info.path);
        let path = info.path.clone();
        let pr = store.worktree_pull_request(&a.host_id, info).cloned();
        let is_main = info.is_main;
        let connected = store.is_connected(&a.host_id);
        let target = a.clone();
        Some(
            Button::new("title-worktree-actions")
                .ghost()
                .with_size(px(24.))
                .icon(IconName::Ellipsis)
                // `text-muted-foreground`.
                .text_color(quiet)
                // `align="end"`: the menu's right edge under the button.
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    let (path, remote) = (path.clone(), remote.clone());
                    let mut menu = menu.min_w(px(224.)).item(
                        menu_row("Copy remote path", Some(IconName::Copy), false, false).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                if let Some(s) = AppState::try_global(cx).cloned() {
                                    s.toaster.info(
                                        cx,
                                        format!("Copied {remote}"),
                                        Duration::from_millis(3200),
                                    );
                                }
                            },
                        ),
                    );
                    if !folder {
                        menu = menu.item(
                            menu_row("Branch details", Some(IconName::GitBranch), false, false)
                                .on_click(|_, _, cx| {
                                    if let Some(s) = AppState::try_global(cx).cloned() {
                                        s.layout.update(cx, |l, cx| {
                                            l.show_right_tab(RightTab::Branch, cx)
                                        });
                                    }
                                }),
                        );
                    }
                    if let Some(pr) = pr.clone() {
                        menu = menu.item(
                            menu_row(
                                format!("Open PR #{} on GitHub", pr.number),
                                Some(IconName::ExternalLink),
                                false,
                                false,
                            )
                            .on_click(move |_, _, cx| {
                                let pr = pr.clone();
                                store_update(cx, |s, cx| s.open_pull_request(&pr, cx));
                            }),
                        );
                    }
                    if !is_main {
                        let t = target.clone();
                        menu = menu.separator().item(
                            menu_row("Remove worktree…", Some(IconName::Trash), true, !connected)
                                .disabled(!connected)
                                .on_click(move |_, _, cx| {
                                    if let Some(s) = AppState::try_global(cx).cloned() {
                                        let t = t.clone();
                                        s.layout
                                            .update(cx, |l, cx| l.set_remove_worktree(Some(t), cx));
                                    }
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }
}

/// A "+" menu row: label and shortcut (no icon, as the TS).
fn menu_item(label: &'static str, shortcut: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        div()
            .flex_1()
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(kit::theme::text::SM)
            .child(div().flex_1().whitespace_nowrap().child(label))
            .child(
                div()
                    .flex_none()
                    .text_size(kit::theme::text::XS)
                    .text_color(p.quiet)
                    .child(shortcut),
            )
    })
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = AppState::global(cx).clone();
        let layout = state.layout.read(cx);
        let (sidebar_open, right_open, stats_open) = (
            layout.sidebar_open,
            layout.right_panel_open,
            layout.stats_open,
        );
        let store = state.store.read(cx);
        let p = cx.palette();
        let active = store.active.clone();
        let inset = kit::chrome::traffic_lights_inset(window);
        let row = div()
            .id("title-bar")
            .flex_none()
            .h(px(40.))
            .flex()
            .items_center()
            .gap(px(4.))
            .bg(p.background)
            .pr(px(8.))
            .pl(if sidebar_open { px(12.) } else { inset });
        self.drag
            .apply(row)
            .when(!sidebar_open, |d| {
                d.child(
                    div()
                        .mr(px(4.))
                        .flex_none()
                        .child(sidebar_toggle(false, cx)),
                )
            })
            .children(
                active
                    .as_ref()
                    .and_then(|a| Self::worktree_title(store, a, cx)),
            )
            .children(active.as_ref().map(|a| self.tabs(store, a, stats_open, cx)))
            .child(div().min_w(px(16.)).flex_1().h_full())
            .children(
                active
                    .as_ref()
                    .and_then(|a| super::servers::servers_pill(a, cx)),
            )
            .children(super::stats::stats_indicator(window, cx))
            .children(
                active
                    .as_ref()
                    .and_then(|a| Self::worktree_actions(store, a, cx)),
            )
            .when(!right_open, |d| d.child(right_panel_toggle(false, cx)))
    }
}

/// For callers that only want the row's height.
pub const TITLE_BAR_HEIGHT: f32 = 40.;
