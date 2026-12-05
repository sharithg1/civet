//! StatusBar.tsx: the main column's footer (32 px). The worktree's branch,
//! the active host with its state and latency (click: the host popover),
//! the focused session on the right, once a newer Civet is downloaded, the
//! "Restart to update" pill and, at the right end, the Keep Mac Awake cup.

use civet_client::events::HostState;
use civet_transport::TransportKind;
use gpui::Anchor;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, SharedString, Subscription, Window, div, px,
    relative,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::{Popover, PopoverState};

use super::chrome::{IconName, host_meta, host_state_dot, icon, icon_toggle_button, tooltip};
use crate::app_state::AppState;
use crate::awake;
use crate::logic::worktree_view::{
    agent_name, dot_label, duration, now_ms, pane_dot, worktree_branch,
};
use crate::models::layout::AddProjectRequest;
use crate::models::store::{Store, is_folder_repo};
use crate::models::updates::{Updates, UpdatesEvent};
use crate::theme::ActivePalette as _;
use crate::updater;

/// The footer.
pub struct StatusBar {
    updates: Option<Entity<Updates>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for StatusBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusBar").finish_non_exhaustive()
    }
}

impl StatusBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let s = AppState::global(cx).clone();
        let mut subs = vec![cx.observe(&s.store, |_, _, cx| cx.notify())];
        let updates = updater::updates(cx);
        if let Some(u) = &updates {
            subs.push(cx.observe(u, |_, _, cx| cx.notify()));
            let toaster = s.toaster.clone();
            subs.push(cx.subscribe(u, move |_, _, e: &UpdatesEvent, cx| {
                let UpdatesEvent::InstallFailed(msg) = e;
                toaster.error(cx, updater::INSTALL_FAILED_TITLE, msg);
            }));
        }
        // The session duration ticks.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        Self {
            updates,
            _subs: subs,
        }
    }

    /// The right-hand text: hosts connected, or the focused session.
    pub fn right_text(store: &Store) -> String {
        let connected = store
            .host_order
            .iter()
            .filter(|h| store.is_connected(h))
            .count();
        let mut right = format!(
            "{connected} host{} connected",
            if connected == 1 { "" } else { "s" }
        );
        if let Some((host, id)) = store.focused_pane()
            && let Some(pane) = store.pane(&host, id)
        {
            let d = duration(pane.created_at_ms, now_ms());
            right = if pane.agent.is_some() {
                format!(
                    "{} · {} · {d}",
                    agent_name(pane),
                    dot_label(pane_dot(Some(pane), store.is_connected(&host))).to_lowercase()
                )
            } else {
                format!("{} · {d}", pane.command.join(" "))
            };
        }
        right
    }

    fn branch_chip(store: &Store, cx: &App) -> Option<AnyElement> {
        let a = store.active.as_ref()?;
        let (repo, info) = store.worktree_info(&a.host_id, &a.worktree)?;
        let p = cx.palette();
        let glyph = if is_folder_repo(Some(repo)) {
            IconName::Folder
        } else {
            IconName::GitBranch
        };
        Some(
            div()
                .id("branch-chip")
                .h(px(24.))
                // The browser shrinks flex items by their width, so a long
                // command line gives way before a short branch name; GPUI's
                // text measuring doesn't, so the chip keeps its width (a
                // very long branch still truncates past 40%).
                .flex_shrink_0()
                .max_w(relative(0.4))
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .tooltip(tooltip(info.path.clone()))
                .child(icon(glyph, 14., p.quiet))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(kit::theme::MONO_FONT)
                        .text_size(kit::theme::text::XS)
                        .text_color(p.soft)
                        .child(worktree_branch(info)),
                )
                .into_any_element(),
        )
    }

    fn host_popover(store: &Store, host_id: &str, cx: &App) -> Option<AnyElement> {
        let host = store.host(host_id)?.clone();
        let p = cx.palette();
        let trigger = Button::new("status-host")
            .ghost()
            .compact()
            .h(px(24.))
            .px(px(6.))
            .text_size(kit::theme::text::SM)
            .text_color(p.quiet)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(IconName::Server, 14., p.quiet))
                    .child(host.label.clone())
                    .child(
                        host_state_dot(&host, cx)
                            .when(host.state == HostState::Disconnected, |d| d.border_dashed()),
                    )
                    .child(
                        div()
                            .text_size(kit::theme::text::XS)
                            .text_color(p.dim)
                            .child(host_meta(&host)),
                    )
                    .when_some(host.upgrade.as_ref(), |d, u| {
                        d.child(
                            div()
                                .text_color(p.status_wait)
                                .child(format!("· civetd v{} available", u.available_version)),
                        )
                    })
                    .child(icon(IconName::ChevronDown, 12., p.quiet)),
            );
        let id = host_id.to_owned();
        Some(
            Popover::new("host-popover")
                .anchor(Anchor::BottomLeft)
                // `sideOffset={6}`.
                .offset(px(6.))
                // `w-[280px] px-3.5 py-3` live on the body; the panel adds no padding.
                .w(px(280.))
                .p_0()
                .trigger(trigger)
                .content(move |_, _, cx| host_popover_content(&id, cx.entity(), cx))
                .into_any_element(),
        )
    }

    fn update_pill(&self, cx: &App) -> Option<AnyElement> {
        let updates = self.updates.clone()?;
        let u = updates.read(cx);
        let version = u.ready_version()?.to_owned();
        let installing = u.installing();
        let p = cx.palette();
        let primary = p.body;
        Some(
            div()
                .id("update-pill")
                .flex_none()
                .h(px(24.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .rounded(kit::theme::radius::MD)
                .bg(primary)
                .text_color(p.background)
                .text_size(kit::theme::text::XS)
                .font_weight(gpui::FontWeight::MEDIUM)
                .tooltip(tooltip(updater::update_pill_title(&version)))
                .when(installing, |d| d.opacity(0.6))
                .when(!installing, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(primary.opacity(0.9)))
                        .on_click(move |_, _, cx| {
                            updates.update(cx, |u, cx| u.restart_to_update(cx));
                        })
                })
                .child(icon(IconName::ArrowDownToLine, 14., p.background))
                .child(updater::update_pill_label(&version, installing))
                .into_any_element(),
        )
    }

    /// Keep Mac Awake (like `caffeinate -i`, [`awake`]): a cup, dim while
    /// off, blue on a highlighted background while on. Off at every launch.
    fn keep_awake_toggle(cx: &mut Context<Self>) -> AnyElement {
        let on = awake::is_on();
        let run = cx.palette().status_run;
        icon_toggle_button(
            "keep-awake",
            IconName::Coffee,
            14.,
            awake::label(on),
            on,
            run,
            cx,
        )
        .debug_selector(|| "keep-awake".into())
        .on_click(cx.listener(|_, _, _, cx| {
            awake::toggle();
            cx.notify();
        }))
        .into_any_element()
    }
}

/// The host popover's body.
fn host_popover_content(host_id: &str, popover: Entity<PopoverState>, cx: &App) -> AnyElement {
    let p = cx.palette();
    let Some(state) = AppState::try_global(cx) else {
        return div().into_any_element();
    };
    let store = state.store.read(cx);
    let Some(host) = store.host(host_id) else {
        return div().into_any_element();
    };
    let panes: Vec<_> = store
        .panes
        .get(host_id)
        .map(|m| m.values().collect())
        .unwrap_or_default();
    let live: Vec<_> = panes.iter().filter(|p| !p.exited).collect();
    let pane_count = store.live_pane_count(host_id);
    let agents = live.iter().filter(|p| p.agent.is_some()).count();
    let shells = live.len() - agents;
    let transport = match host.transport {
        Some(TransportKind::Quic) => "QUIC",
        Some(TransportKind::Stream) => "SSH tunnel",
        None => "no transport",
    };
    let mut details = format!("{} · {transport}", host.host_id);
    if let Some(ms) = host.rtt_ms {
        details.push_str(&format!(" · {ms} ms"));
    }
    if let Some(v) = &host.daemon_version {
        details.push_str(&format!(" · civetd {v}"));
    }
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let running = format!(
        "{agents} agent{} and {shells} shell{} running under civetd. Closing Civet detaches; nothing stops.",
        s(agents),
        s(shells)
    );
    let close = move |cx: &mut App| popover.update(cx, |_, cx| cx.emit(DismissEvent));
    // `btn`: h-7 rounded-md border-input bg-card text-sm text-soft,
    // hover:bg-hover-strong hover:text-foreground.
    let (hover, body) = (p.hover_strong, p.body);
    let btn = |id: &'static str, label: SharedString| {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(28.))
            .cursor_pointer()
            .rounded(kit::theme::radius::MD)
            .border_1()
            .border_color(p.input)
            .bg(p.card)
            .text_size(kit::theme::text::SM)
            .text_color(p.soft)
            .hover(move |s| s.bg(hover).text_color(body))
            .child(label)
    };
    let id = host_id.to_owned();
    let (c1, c2, c3, c4) = (close.clone(), close.clone(), close.clone(), close);
    let (h1, h2, h3) = (id.clone(), id.clone(), id);
    let failed = matches!(host.state, HostState::Failed | HostState::Disconnected);
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w(px(280.))
        // The bar is `whitespace-nowrap`; the popover renders inside it.
        .whitespace_normal()
        .px(px(14.))
        .py(px(12.))
        .text_size(kit::theme::text::XS)
        .child(
            div()
                .font_family(kit::theme::MONO_FONT)
                .text_color(p.body)
                .child(format!("{} · {}", host.label, state_word(host.state))),
        )
        .child(
            div()
                // `leading-normal`.
                .line_height(px(18.))
                .text_color(p.quiet)
                .child(details)
                .child(div().child(running)),
        )
        .when(host.upgrade.is_some(), |d| {
            d.child(
                div()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(p.border)
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .font_family(kit::theme::MONO_FONT)
                            .text_color(p.status_wait)
                            .child(store.upgrade_summary(host_id).unwrap_or_default()),
                    )
                    .child(div().mt(px(4.)).text_color(p.quiet).child(
                        "The older daemon keeps running so your sessions survive. Restarting upgrades it and closes them.",
                    ))
                    .child(
                        btn(
                            "host-restart",
                            format!(
                                "Restart daemon (closes {pane_count} pane{})",
                                s(pane_count)
                            )
                            .into(),
                        )
                        .mt(px(8.))
                        .w_full()
                        .on_click(move |_, _, cx| {
                            c1(cx);
                            let h = h1.clone();
                            if let Some(st) = AppState::try_store(cx) {
                                st.update(cx, |s, cx| s.request_restart_daemon(&h, cx));
                            }
                        }),
                    ),
            )
        })
        .when(failed, |d| {
            d.child(btn("host-reconnect", "Reconnect".into()).on_click(move |_, _, cx| {
                c2(cx);
                let h = h2.clone();
                if let Some(st) = AppState::try_store(cx) {
                    st.update(cx, |s, cx| s.reconnect_host(&h, cx).detach());
                }
            }))
        })
        .child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    btn("host-add-project", "Add project…".into())
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            c3(cx);
                            let h = h3.clone();
                            if let Some(s) = AppState::try_global(cx).cloned() {
                                s.layout.update(cx, |l, cx| {
                                    l.set_add_project(Some(AddProjectRequest { host_id: Some(h) }), cx)
                                });
                            }
                        }),
                )
                .child(
                    btn("host-connect", "Connect host…".into())
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            c4(cx);
                            if let Some(s) = AppState::try_global(cx).cloned() {
                                s.layout.update(cx, |l, cx| l.set_show_connect(true, cx));
                            }
                        }),
                ),
        )
        .into_any_element()
}

fn state_word(s: HostState) -> &'static str {
    match s {
        HostState::Connecting => "connecting",
        HostState::Connected => "connected",
        HostState::Reconnecting => "reconnecting",
        HostState::Disconnected => "disconnected",
        HostState::Failed => "failed",
    }
}

impl Render for StatusBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = AppState::global(cx).clone();
        let store = state.store.read(cx);
        let p = cx.palette();
        let host_id = store
            .active
            .as_ref()
            .map(|a| a.host_id.clone())
            .or_else(|| store.host_order.first().cloned());
        let host = host_id
            .as_deref()
            .and_then(|h| Self::host_popover(store, h, cx));
        let no_host = host.is_none();
        div()
            .id("status-bar")
            .flex_none()
            .h(px(32.))
            .flex()
            .items_center()
            .gap(px(4.))
            .overflow_hidden()
            .bg(p.background)
            .px(px(8.))
            .text_size(kit::theme::text::SM)
            .whitespace_nowrap()
            .text_color(p.quiet)
            .children(Self::branch_chip(store, cx))
            .children(host)
            .when(no_host, |d| d.child(div().px(px(6.)).child("no host")))
            .child(div().flex_1())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .px(px(6.))
                    .text_color(p.dim)
                    .child(Self::right_text(store)),
            )
            .children(self.update_pill(cx))
            .child(Self::keep_awake_toggle(cx))
    }
}
