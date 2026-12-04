//! Toasts.tsx: Civet's toast cards over `kit::toasts` (kit's `ToastsView`
//! has no attention dot or click target). Bottom right above the status
//! bar, newest last, at most five. An attention toast shows the agent's
//! dot (finished: ok, waiting: wait); a toast with a target reveals its
//! pane on click and goes away.

use gpui::prelude::*;
use gpui::{Context, FontWeight, SharedString, Subscription, Window, div, px};

use super::chrome::{DotKind, IconName, status_dot};
use crate::app_state::AppState;
use crate::models::toasts::{ToastKind, Toaster};
use crate::theme::ActivePalette as _;
use civet_proto::AgentStatus;

/// The toast stack.
pub struct ToastsView {
    toaster: Toaster,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ToastsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastsView").finish_non_exhaustive()
    }
}

impl ToastsView {
    pub fn new(toaster: Toaster, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(&toaster.toasts, |this, toasts, cx| {
                // Drop the extras of toasts gone.
                let live: Vec<_> = toasts.read(cx).toasts().iter().map(|t| t.id).collect();
                this.toaster.extras.update(cx, |e, _| {
                    e.map.retain(|id, _| live.contains(id));
                });
                cx.notify();
            }),
            cx.observe(&toaster.extras, |_, _, cx| cx.notify()),
        ];
        Self {
            toaster,
            _subs: subs,
        }
    }
}

impl Render for ToastsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let toasts = self.toaster.toasts.read(cx).toasts().to_vec();
        let extras = self.toaster.extras.read(cx);
        let cards: Vec<_> = toasts
            .into_iter()
            .map(|t| {
                let id = t.id;
                let extra = extras.map.get(&id).cloned().unwrap_or_default();
                let dot = match (t.kind, extra.attention) {
                    (ToastKind::Error, _) => Some(DotKind::Err),
                    (_, Some(AgentStatus::NeedsInput)) => Some(DotKind::Wait),
                    (_, Some(_)) | (ToastKind::Success, None) => Some(DotKind::Ok),
                    (ToastKind::Info, None) => None,
                };
                let plain = dot.is_none();
                let group: SharedString = format!("toast-{id}").into();
                let toaster = self.toaster.clone();
                let action = t.action.clone().map(|action| {
                    let toaster = toaster.clone();
                    let hover = p.hover_strong;
                    div()
                        .id(("toast-action", id))
                        .flex_none()
                        .my(px(-2.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.body)
                        .hover(move |s| s.bg(hover))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            (action.run)(window, cx);
                            toaster.dismiss(cx, id);
                        })
                        .child(action.label.clone())
                });
                let dismiss = (!plain).then(|| {
                    let toaster = toaster.clone();
                    let body = p.body;
                    div()
                        .id(("toast-dismiss", id))
                        .flex_none()
                        .mr(px(-4.))
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.))
                        .cursor_pointer()
                        .text_color(p.dim)
                        .opacity(0.)
                        .group_hover(group.clone(), |s| s.opacity(1.))
                        .hover(move |s| s.text_color(body))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            toaster.dismiss(cx, id);
                        })
                        .child(gpui_component::Icon::new(IconName::X).size(px(14.)))
                });
                let target = extra.target.clone();
                let clickable = target.is_some();
                let hover_bg = p.muted.blend(gpui::white().opacity(0.04));
                div()
                    .id(("toast", id))
                    .group(group.clone())
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .max_w(px(400.))
                    .rounded(kit::theme::radius::LG)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.muted)
                    .px(px(13.))
                    .py(px(9.))
                    .text_size(kit::theme::text::SM)
                    .text_color(p.body)
                    .shadow_lg()
                    .when(clickable, |d| {
                        d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(t) = &target {
                            if let Some(store) = AppState::try_store(cx) {
                                let t = t.clone();
                                store.update(cx, |s, cx| {
                                    s.reveal_pane(&t.host_id, t.worktree.as_deref(), t.pane, cx)
                                });
                            }
                            toaster.dismiss(cx, id);
                        }
                    })
                    .children(dot.map(|k| div().mt(px(6.)).child(status_dot(k, 7., cx))))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .when(!plain, |d| d.font_weight(FontWeight::MEDIUM))
                                    .child(t.title.clone()),
                            )
                            .children(t.body.clone().map(|body| {
                                div()
                                    .mt(px(2.))
                                    .text_size(kit::theme::text::XS)
                                    .line_height(kit::theme::text::XS_LINE)
                                    .text_color(p.quiet)
                                    .line_clamp(3)
                                    .child(body)
                            })),
                    )
                    .children(action)
                    .children(dismiss)
            })
            .collect();
        div()
            .absolute()
            .right(px(16.))
            .bottom(px(34.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .children(cards)
    }
}
