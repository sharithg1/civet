//! AboutWindow.tsx: its own window (Civet → About Civet / Check for
//! Updates…), 400×330, not resizable: the icon, version, release date, the
//! update button and "Copy version info" (Return copies, as the ↵ says).

use crate::theme::ButtonDisabledExt as _;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Global, KeyDownEvent,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions,
    div, img, point, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::spinner::Spinner;
use gpui_component::{Disableable as _, Root, Sizable as _};

use super::chrome::{IconName, icon};
use super::dialogs::md_button;
use crate::logic::worktree_view::now_ms;
use crate::models::updates::{Updates, is_ready};
use crate::theme::ActivePalette as _;
use crate::updater::{self, AppInfo};

/// The window's size (updater.rs `open_about`).
pub const ABOUT_SIZE: (f32, f32) = (400., 330.);

/// The open About window, to focus instead of opening another.
struct AboutWindow(WindowHandle<Root>);
impl Global for AboutWindow {}

/// Opens the About window, or brings the open one forward.
pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<AboutWindow>().map(|w| w.0)
        && handle
            .update(cx, |_, window, _| crate::app::activate_window(window))
            .is_ok()
    {
        return;
    }
    let background = crate::app::background();
    let (w, h) = ABOUT_SIZE;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(w), px(h)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("About Civet".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(16.))),
        }),
        app_owns_titlebar_drag: true,
        is_resizable: false,
        is_minimizable: false,
        kind: WindowKind::Normal,
        focus: !background,
        show: !background,
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| AboutView::new(window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    }) {
        Ok(handle) => cx.set_global(AboutWindow(handle)),
        Err(err) => tracing::warn!("could not open the About window: {err:#}"),
    }
}

/// The About window's handle, if open (tests, screenshots).
pub fn window(cx: &App) -> Option<WindowHandle<Root>> {
    cx.try_global::<AboutWindow>().map(|w| w.0)
}

/// The About view.
pub struct AboutView {
    info: AppInfo,
    updates: Option<Entity<Updates>>,
    copied: bool,
    focus: FocusHandle,
    drag: kit::chrome::WindowDrag,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for AboutView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AboutView")
            .field("info", &self.info)
            .field("copied", &self.copied)
            .finish_non_exhaustive()
    }
}

impl AboutView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_info(updater::app_info(), window, cx)
    }

    pub fn with_info(info: AppInfo, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let updates = updater::updates(cx);
        let mut subs = Vec::new();
        if let Some(u) = &updates {
            subs.push(cx.observe(u, |_, _, cx| cx.notify()));
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            info,
            updates,
            copied: false,
            focus,
            drag: kit::chrome::WindowDrag::new(),
            _subs: subs,
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(updater::version_info_text(
            &self.info,
        )));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Focusable for AboutView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AboutView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let (status, install_error, busy, installing) = match &self.updates {
            Some(u) => {
                let u = u.read(cx);
                (
                    u.status().cloned(),
                    u.install_error().map(str::to_owned),
                    u.is_busy(),
                    u.installing(),
                )
            }
            None => (None, None, false, false),
        };
        let ready = is_ready(status.as_ref());
        let line = updater::about_status_line(status.as_ref(), install_error.as_deref());
        let spinner = |on: bool, color| on.then(|| Spinner::new().xsmall().color(color));
        let updates = self.updates.clone();
        let update_button = if ready {
            Button::new("about-update")
                .map(md_button)
                .primary_disabled(installing, cx)
                .children(spinner(installing, p.background))
                .child(updater::about_button_label(status.as_ref()))
                .on_click(move |_, _, cx| {
                    if let Some(u) = &updates {
                        u.update(cx, |u, cx| u.restart_to_update(cx));
                    }
                })
        } else {
            Button::new("about-check")
                .map(md_button)
                .outline()
                .disabled(busy)
                .children(spinner(busy, p.quiet))
                .child(updater::about_button_label(status.as_ref()))
                .on_click(move |_, _, cx| {
                    if let Some(u) = &updates {
                        u.update(cx, |u, cx| u.check(true, cx));
                    }
                })
        };
        let copy_label = if self.copied {
            "Copied"
        } else {
            "Copy version info"
        };
        let copy_icon = if self.copied {
            IconName::Check
        } else {
            IconName::CornerDownLeft
        };
        let copy = Button::new("about-copy")
            .map(md_button)
            .gap(px(6.))
            .child(copy_label)
            .child(icon(
                copy_icon,
                14.,
                if ready { p.body } else { p.background },
            ))
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        let copy = if ready {
            copy.outline()
        } else {
            copy.primary()
        };
        let date = updater::about_date_line(&self.info, now_ms() as i64);
        div()
            .id("about")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "enter" && !e.is_held {
                    this.copy(cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .bg(p.card)
            .px(px(24.))
            .pt(px(36.))
            .pb(px(20.))
            .font_family(kit::theme::UI_FONT)
            .child(
                self.drag.apply(
                    div()
                        .id("about-drag")
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(32.)),
                ),
            )
            .child(img("civet-icon.png").size(px(64.)))
            .child(
                div()
                    .mt(px(12.))
                    .text_size(kit::theme::text::XL)
                    .line_height(kit::theme::text::XL_LINE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.body)
                    .child("Civet"),
            )
            .child(
                div()
                    .mt(px(4.))
                    .text_size(kit::theme::text::BASE)
                    .line_height(kit::theme::text::BASE_LINE)
                    .text_color(p.soft)
                    .child(updater::about_version_line(&self.info)),
            )
            .child(
                div()
                    .mt(px(4.))
                    .min_h(kit::theme::text::XS_LINE)
                    .text_size(kit::theme::text::XS)
                    .line_height(kit::theme::text::XS_LINE)
                    .text_color(p.dim)
                    .child(date),
            )
            .child(
                div()
                    .mt(px(20.))
                    .flex()
                    .gap(px(8.))
                    .child(update_button)
                    .child(copy),
            )
            .child(
                div()
                    .mt(px(12.))
                    .min_h(px(36.))
                    .max_w_full()
                    .text_center()
                    .text_size(kit::theme::text::XS)
                    .line_height(px(18.))
                    .text_color(p.quiet)
                    .children(line),
            )
    }
}
