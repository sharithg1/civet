//! ConnectionBanner.tsx: the connection line above the terminal, driven
//! only by the host's state. Upgrade available (live panes kept the old
//! daemon): "Restart daemon" / "Later"; reconnecting: one quiet line;
//! failed / disconnected: Reconnect (and "Restart daemon…" for a busy,
//! incompatible daemon).

use civet_client::events::HostState;
use gpui::prelude::*;
use gpui::{AnyElement, App, Div, SharedString, Stateful, div, px};

use crate::app_state::AppState;
use crate::models::store::Store;
use crate::theme::ActivePalette as _;
use crate::views::chrome::tooltip;

/// `actionBtn`: 22 px, bordered, xs sans.
fn action_button(id: &'static str, label: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let p = cx.palette();
    let hover = p.hover_strong;
    div()
        .id(id)
        .flex_none()
        .h(px(22.))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(5.))
        .border_1()
        .border_color(p.border)
        .font_family(kit::theme::UI_FONT)
        .text_size(kit::theme::text::XS)
        .text_color(p.soft)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.into())
}

fn line(cx: &App) -> Div {
    let p = cx.palette();
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(p.border)
        .px(px(18.))
        .font_family(kit::theme::MONO_FONT)
        .text_size(kit::theme::text::XS)
        .line_height(kit::theme::text::XS_LINE)
}

fn with_store(cx: &mut App, f: impl FnOnce(&mut Store, &mut gpui::Context<Store>)) {
    if let Some(store) = AppState::try_store(cx) {
        store.update(cx, f);
    }
}

/// The banner for `host_id`, if any.
pub fn connection_banner(store: &Store, host_id: &str, cx: &App) -> Option<AnyElement> {
    let p = cx.palette();
    let host = store.host(host_id)?;
    let id = host_id.to_owned();
    match host.state {
        HostState::Connecting => None,
        HostState::Connected => {
            store.upgrade_banner(host_id)?;
            let n = store.live_pane_count(host_id);
            let s = if n == 1 { "" } else { "s" };
            let (restart, later) = (id.clone(), id);
            Some(
                line(cx)
                    .py_1()
                    .text_color(p.status_wait)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(store.upgrade_summary(host_id).unwrap_or_default())
                            .child(div().text_color(p.faint).child(" · restart to upgrade")),
                    )
                    .child(div().flex_1())
                    .child(
                        action_button(
                            "banner-restart",
                            format!("Restart daemon (closes {n} pane{s})"),
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            let h = restart.clone();
                            with_store(cx, |st, cx| st.request_restart_daemon(&h, cx));
                        }),
                    )
                    .child({
                        let body = p.body;
                        div()
                            .id("banner-later")
                            .flex_none()
                            .h(px(22.))
                            .px(px(6.))
                            .flex()
                            .items_center()
                            .font_family(kit::theme::UI_FONT)
                            .text_color(p.faint)
                            .cursor_pointer()
                            .hover(move |s| s.text_color(body))
                            .child("Later")
                            .on_click(move |_, _, cx| {
                                let h = later.clone();
                                with_store(cx, |st, cx| st.dismiss_upgrade(&h, cx));
                            })
                    })
                    .into_any_element(),
            )
        }
        HostState::Reconnecting => Some(
            line(cx)
                .py(px(6.))
                .text_color(p.quiet)
                .child(format!(
                    "reconnecting to {}… sessions keep running on the host",
                    host.label
                ))
                .into_any_element(),
        ),
        HostState::Failed | HostState::Disconnected => {
            let text = if host.state == HostState::Failed {
                format!("connection to {} failed", host.label)
            } else {
                format!("disconnected from {}", host.label)
            };
            let mut msg = div().id("banner-message").min_w_0().truncate().child(text);
            if let Some(m) = &host.message {
                msg = msg
                    .tooltip(tooltip(m.clone()))
                    .child(div().text_color(p.faint).child(format!(" · {m}")));
            }
            let busy = host.error_code.as_deref() == Some("daemonBusy");
            let (restart, reconnect) = (id.clone(), id);
            Some(
                line(cx)
                    .py_1()
                    .text_color(p.status_err_text)
                    .child(msg.flex())
                    .child(div().flex_1())
                    .when(busy, |d| {
                        d.child(
                            action_button("banner-busy-restart", "Restart daemon…", cx).on_click(
                                move |_, _, cx| {
                                    let h = restart.clone();
                                    with_store(cx, |st, cx| st.request_restart_daemon(&h, cx));
                                },
                            ),
                        )
                    })
                    .child(action_button("banner-reconnect", "Reconnect", cx).on_click(
                        move |_, _, cx| {
                            let h = reconnect.clone();
                            with_store(cx, |st, cx| st.reconnect_host(&h, cx).detach());
                        },
                    ))
                    .into_any_element(),
            )
        }
    }
}
