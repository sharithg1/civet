//! Placeholders for the views later phases port (sidebar, settings), at
//! their real sizes and with their real header rows, so the shell's layout,
//! toggles, resizing and shortcuts work around them. Each is replaced
//! wholesale by its phase's view (the right panel's: `views::right_panel`).

use gpui::prelude::*;
use gpui::{AnyElement, App, Window, div, px};

use super::chrome::{IconName, icon, icon_button, sidebar_toggle};
use crate::app_state::AppState;
use crate::theme::ActivePalette as _;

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
