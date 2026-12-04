//! Placeholders for the views later phases port (settings), at their real
//! sizes and with their real header rows, so the shell's layout, toggles,
//! resizing and shortcuts work around them. Each is replaced wholesale by
//! its phase's view.

use gpui::prelude::*;
use gpui::{AnyElement, App, div, px};

use super::chrome::{IconName, icon};
use crate::app_state::AppState;
use crate::theme::ActivePalette as _;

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
