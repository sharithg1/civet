//! Small pieces the chat's views share.

use gpui::prelude::*;
use gpui::{App, ClipboardItem, Div, ElementId, Hsla, SharedString, Stateful, div, px};
use gpui_component::button::{Button, ButtonVariants as _};

use crate::theme::{ActivePalette as _, text};
use crate::views::chrome::{IconName, icon, icon_button};

/// The width the conversation and the composer keep to.
pub const COLUMN: f32 = 780.;

/// A 28 px button with 13 px text.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .h(px(28.))
        .px(px(11.))
        .text_size(text::SM)
        .label(label)
}

/// [`button`] without a border until hovered.
pub fn quiet_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button(id, label).ghost()
}

/// Copies what `text` makes when clicked.
pub fn copy_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
    text: impl Fn(&App) -> String + 'static,
) -> Stateful<Div> {
    icon_button(id, IconName::Copy, 13., label, cx).on_click(move |_, _, cx| {
        cx.stop_propagation();
        let text = text(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    })
}

/// A text button in the small size, for "Show all 48 lines".
pub fn small_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let p = cx.palette();
    let body = p.body;
    div()
        .id(id)
        .flex_none()
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .text_color(p.quiet)
        .cursor_pointer()
        .hover(move |s| s.text_color(body))
        .child(label.into())
}

/// A line of the strips above the composer: an icon and what follows it.
pub fn strip_line(name: IconName, color: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_w_0()
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .child(icon(name, 13., color).flex_none())
}
