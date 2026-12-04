//! Dialogs.tsx `ConfirmDialog`: the alert dialog for `layout.confirm`.
//! Return confirms (Radix focuses the action) unless the request asks for
//! the safer default (`focus_cancel`); Escape and Cancel close it. Confirm
//! closes first, then runs `on_confirm`, so a follow-up confirm it sets
//! stays open.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    MouseButton, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};

use super::dialogs::md_button;
use crate::app_state::AppState;
use crate::models::layout::{ConfirmRequest, Layout};
use crate::theme::ActivePalette as _;

/// The confirm dialog.
pub struct ConfirmView {
    layout: Entity<Layout>,
    focus: FocusHandle,
    /// Whether the dialog was open at the last render (focus on open).
    was_open: bool,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ConfirmView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmView")
            .field("was_open", &self.was_open)
            .finish_non_exhaustive()
    }
}

impl ConfirmView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let layout = AppState::global(cx).layout.clone();
        let subs = vec![cx.observe(&layout, |_, _, cx| cx.notify())];
        Self {
            layout,
            focus: cx.focus_handle(),
            was_open: false,
            _subs: subs,
        }
    }

    pub fn is_open(&self, cx: &App) -> bool {
        self.layout.read(cx).confirm.is_some()
    }

    fn close(layout: &Entity<Layout>, cx: &mut App) {
        layout.update(cx, |l, cx| l.set_confirm(None, cx));
    }

    fn confirm(layout: &Entity<Layout>, req: &ConfirmRequest, window: &mut Window, cx: &mut App) {
        let run = req.on_confirm.clone();
        Self::close(layout, cx);
        run(window, cx);
    }

    fn surface(&self, req: &ConfirmRequest, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let layout = self.layout.clone();
        let l2 = layout.clone();
        let r = req.clone();
        let confirm = Button::new("confirm-action")
            .map(md_button)
            .label(req.confirm_label.clone())
            .on_click(move |_, window, cx| Self::confirm(&l2, &r, window, cx));
        let confirm = if req.safe {
            confirm.primary()
        } else {
            confirm.danger()
        };
        div()
            .id("confirm-dialog")
            .track_focus(&self.focus)
            .w_full()
            .max_w(px(512.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(kit::theme::radius::XL)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .px(px(18.))
            .py(px(16.))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(kit::theme::text::BASE)
                            .line_height(kit::theme::text::BASE_LINE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.body)
                            .child(req.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(kit::theme::text::SM)
                            .line_height(kit::theme::text::SM_LINE)
                            .text_color(p.quiet)
                            .child(req.body.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("confirm-cancel")
                            .map(md_button)
                            .outline()
                            .label("Cancel")
                            .on_click(move |_, _, cx| Self::close(&layout, cx)),
                    )
                    .child(confirm),
            )
            .into_any_element()
    }
}

impl Focusable for ConfirmView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConfirmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(req) = self.layout.read(cx).confirm.clone() else {
            self.was_open = false;
            return div().into_any_element();
        };
        if !self.was_open {
            self.was_open = true;
            window.focus(&self.focus, cx);
        }
        let p = cx.palette().clone();
        let surface = self.surface(&req, cx);
        let layout = self.layout.clone();
        div()
            .id("confirm-scrim")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .bg(p.scrim)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => Self::close(&layout, cx),
                    "enter" if !e.keystroke.modifiers.modified() => {
                        if req.focus_cancel {
                            Self::close(&layout, cx);
                        } else {
                            Self::confirm(&layout, &req, window, cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            })
            .child(surface)
            .into_any_element()
    }
}
