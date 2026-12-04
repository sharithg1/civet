//! Placeholders for the views later phases port (sidebar, right panel,
//! settings), at their real sizes and with their real header rows, so the
//! shell's layout, toggles, resizing and shortcuts work around them.
//! Each is replaced wholesale by its phase's view.

use gpui::prelude::*;
use gpui::{AnyElement, App, Window, div, px};

use super::chrome::{IconName, icon, icon_button, right_panel_toggle, sidebar_toggle};
use crate::app_state::AppState;
use crate::models::prefs::RightTab;
use crate::theme::ActivePalette as _;

/// RightPanel.tsx `TABS`.
pub const RIGHT_TABS: [(RightTab, &str, IconName); 4] = [
    (RightTab::Files, "Files", IconName::FileText),
    (RightTab::Changes, "Changes", IconName::Diff),
    (RightTab::Branch, "Branch", IconName::GitBranch),
    (RightTab::Ports, "Ports", IconName::ArrowRightLeft),
];

/// `FOLDER_TABS`: a folder project's (no git).
pub const FOLDER_TABS: [RightTab; 2] = [RightTab::Files, RightTab::Ports];

/// The tab the right panel shows: a folder falls back to Files.
pub fn shown_right_tab(picked: RightTab, folder: bool) -> RightTab {
    if folder && !FOLDER_TABS.contains(&picked) {
        RightTab::Files
    } else {
        picked
    }
}

/// `SidebarTop`: the traffic-light inset, the toggle, the history arrows.
pub fn sidebar_top(window: &Window, cx: &App) -> AnyElement {
    let has_active = AppState::global(cx).store.read(cx).active.is_some();
    let inset = kit::chrome::traffic_lights_inset(window);
    let row = div()
        .id("sidebar-top")
        .flex_none()
        .h(px(40.))
        .flex()
        .items_center()
        .gap(px(2.))
        .pr_2()
        .pl(inset.max(px(8.)))
        .child(sidebar_toggle(true, cx))
        .child(div().flex_1().h_full())
        .child(arrow(
            "sidebar-prev",
            IconName::ArrowLeft,
            "Previous worktree (⌥↑)",
            has_active,
            -1,
            cx,
        ))
        .child(arrow(
            "sidebar-next",
            IconName::ArrowRight,
            "Next worktree (⌥↓)",
            has_active,
            1,
            cx,
        ));
    kit::chrome::WindowDrag::new().apply(row).into_any_element()
}

fn arrow(
    id: &'static str,
    name: IconName,
    label: &'static str,
    enabled: bool,
    step: i32,
    cx: &App,
) -> AnyElement {
    let b = icon_button(id, name, 16., label, cx);
    if enabled {
        b.on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_store(cx) {
                s.update(cx, |s, cx| s.cycle_worktree(step, cx));
            }
        })
        .into_any_element()
    } else {
        b.opacity(0.5).into_any_element()
    }
}

/// The sidebar's body until Phase 3: the host list goes here.
// TODO(merge): views::sidebar (Phase 3) replaces this whole column.
pub fn sidebar_body(cx: &App) -> AnyElement {
    let _ = cx;
    div().flex_1().min_h_0().into_any_element()
}

/// The right panel's header row: the tabs (Changes with its count:
/// `changes_tab::ChangesCount`), the toggle.
pub fn right_panel_top(folder: bool, changes_count: Option<AnyElement>, cx: &App) -> AnyElement {
    let mut changes_count = changes_count;
    let state = AppState::global(cx);
    let tab = shown_right_tab(state.layout.read(cx).right_tab, folder);
    let p = cx.palette().clone();
    let tabs = RIGHT_TABS
        .iter()
        .filter(|(id, ..)| !folder || FOLDER_TABS.contains(id))
        .map(|&(id, label, name)| {
            let selected = id == tab;
            let (hover_bg, soft) = (p.hover, p.soft);
            div()
                .id(label)
                .h(px(28.))
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .rounded(kit::theme::radius::MD)
                .px(px(6.))
                .text_size(kit::theme::text::BASE)
                .cursor_pointer()
                .when(selected, |d| d.bg(p.card).text_color(p.body))
                .when(!selected, |d| {
                    d.text_color(p.quiet)
                        .hover(move |s| s.bg(hover_bg).text_color(soft))
                })
                .child(icon(name, 14., if selected { p.body } else { p.quiet }))
                .child(div().min_w_0().truncate().child(label))
                .when(id == RightTab::Changes, |d| {
                    d.children(changes_count.take())
                })
                .on_click(move |_, _, cx| {
                    if let Some(s) = AppState::try_global(cx).cloned() {
                        s.layout.update(cx, |l, cx| l.set_right_tab(id, cx));
                    }
                })
        });
    let row = div()
        .id("right-panel-top")
        .flex_none()
        .h(px(40.))
        .flex()
        .items_center()
        .gap(px(2.))
        .px_2()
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

/// The right panel's body until Phase 5: `Empty` without a worktree.
// TODO(merge): views::right_panel (Phase 5) replaces this whole column.
pub fn right_panel_body(cx: &App) -> AnyElement {
    let p = cx.palette();
    let active = AppState::global(cx).store.read(cx).active.is_some();
    if active {
        return div().flex_1().min_h_0().into_any_element();
    }
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .px(px(32.))
        .pb(px(64.))
        .text_size(kit::theme::text::SM)
        .text_color(p.quiet)
        .child(icon(IconName::GitBranch, 20., p.dim))
        .child("Select a worktree.")
        .into_any_element()
}

/// SettingsView.tsx's frame until Phase 6: the nav column (260 px) with
/// Back, over the whole window.
// TODO(merge): views::settings (Phase 6).
pub fn settings(cx: &App) -> AnyElement {
    let p = cx.palette().clone();
    let hover = p.hover;
    div()
        .id("settings")
        .absolute()
        .inset_0()
        .flex()
        .bg(p.background)
        .child(
            div()
                .w(px(260.))
                .flex_none()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(p.border)
                .bg(p.sidebar)
                .child(
                    kit::chrome::WindowDrag::new()
                        .apply(div().id("settings-drag").h(px(40.)).flex_none()),
                )
                .child(
                    div().px_2().child(
                        div()
                            .id("settings-back")
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded(kit::theme::radius::MD)
                            .px_2()
                            .text_size(kit::theme::text::BASE)
                            .text_color(p.quiet)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(icon(IconName::ArrowLeft, 16., p.quiet))
                            .child("Back")
                            .tooltip(super::chrome::tooltip("Back (esc)"))
                            .on_click(|_, _, cx| {
                                if let Some(s) = AppState::try_global(cx).cloned() {
                                    s.layout.update(cx, |l, cx| l.set_settings(None, cx));
                                }
                            }),
                    ),
                ),
        )
        .child(div().flex_1())
        .into_any_element()
}
