//! Phase 0 spike (docs/GPUI-PORT.md): the main window shows one live pane.
//! It connects a host (`CIVET_DEV_HOST`: `local`, the default, or an ssh
//! destination), attaches its first running pane or spawns a shell, and
//! draws it with [`TerminalView`] under a title row with the host state.
//! Phase 1 replaces this with the real shell (title bar, sidebar, …).

use std::sync::atomic::Ordering;
use std::time::Duration;

use civet_client::events::{HostState, HostTarget, TransportChoice};
use civet_proto::{SpawnPaneRequest, TermSize};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Window, WindowHandle, div,
    px,
};
use gpui_component::Root;
use kit::chrome::WindowDrag;

use crate::client::{Client, UiEvent};
use crate::terminal::TerminalView;
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// The spike's root view.
pub struct SpikeView {
    client: Client,
    host_id: String,
    status: SharedString,
    terminal: Entity<TerminalView>,
    drag: WindowDrag,
}

impl SpikeView {
    pub fn new(client: Client, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let terminal = cx.new(|cx| TerminalView::new(TermSize::new(80, 24), cx));
        let focus = terminal.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let target = match std::env::var("CIVET_DEV_HOST") {
            Ok(dest) if !dest.is_empty() && dest != "local" => HostTarget::Ssh {
                destination: dest,
                port: None,
                extra_args: Vec::new(),
            },
            _ => HostTarget::Local,
        };
        let host_id = target.host_id();
        // Native notifications only while no window is focused.
        let focused = client.focused.clone();
        focused.store(window.is_window_active(), Ordering::Relaxed);
        cx.observe_window_activation(window, move |_, window, _| {
            focused.store(window.is_window_active(), Ordering::Relaxed);
        })
        .detach();
        let this = Self {
            client,
            host_id,
            status: "Connecting…".into(),
            terminal,
            drag: WindowDrag::new(),
        };
        // CIVET_DEV_BENCH: the renderer benchmark feeds the view instead.
        if std::env::var_os("CIVET_DEV_BENCH").is_none() {
            this.connect(target, cx);
        }
        if std::env::var_os("CIVET_DEV_STATS").is_some() {
            this.log_stats(cx);
        }
        this
    }

    /// The terminal view.
    pub fn terminal(&self) -> &Entity<TerminalView> {
        &self.terminal
    }

    fn connect(&self, target: HostTarget, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let host = self.host_id.clone();
        cx.spawn(async move |this, cx| {
            let c = client.clone();
            let h = host.clone();
            let attached = client
                .rt
                .spawn(async move {
                    c.hosts.connect_host(target, TransportChoice::Auto).await?;
                    let panes = c.hosts.list_panes(&h).await?;
                    let pane = match panes.iter().find(|p| !p.exited) {
                        Some(p) => p.id,
                        None => {
                            let req = SpawnPaneRequest {
                                worktree: None,
                                cwd: None,
                                command: None,
                                env: Vec::new(),
                                size: TermSize::new(120, 40),
                                title: None,
                                agent: None,
                            };
                            c.hosts.spawn_pane(&h, req).await?.id
                        }
                    };
                    let rx = c.attach(&h, pane).await?;
                    Ok::<_, civet_client::error::CmdError>((pane, rx))
                })
                .await;
            let _ = this.update(cx, |view, cx| match attached {
                Ok(Ok((pane, rx))) => {
                    let io = view.client.pane_io(&view.host_id, pane);
                    view.terminal.update(cx, |t, cx| t.attach(io, rx, cx));
                    tracing::info!(pane = %pane, "attached");
                }
                Ok(Err(e)) => {
                    view.status = format!("Connect failed: {e}").into();
                    cx.notify();
                }
                Err(e) => {
                    view.status = format!("Connect failed: {e}").into();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `CIVET_DEV_STATS=1`: log the terminal's frame / latency numbers every
    /// 5 s (and reset them).
    fn log_stats(&self, cx: &mut Context<Self>) {
        let terminal = self.terminal.clone();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                cx.update(|cx| {
                    let t = terminal.read(cx);
                    let [prepaint, input, record, applied] = t.stats.summary();
                    tracing::info!(
                        "stats: prepaint p50 {} µs p95 {} µs max {} µs (n {}); \
                         input→frame p50 {} µs p95 {} µs max {} µs (n {}); \
                         record→frame p50 {} µs p95 {} µs max {} µs (n {}); \
                         input→echo applied p50 {} µs p95 {} µs max {} µs (n {})",
                        prepaint.0,
                        prepaint.1,
                        prepaint.2,
                        prepaint.3,
                        input.0,
                        input.1,
                        input.2,
                        input.3,
                        record.0,
                        record.1,
                        record.2,
                        record.3,
                        applied.0,
                        applied.1,
                        applied.2,
                        applied.3,
                    );
                    t.stats.reset();
                });
            }
        })
        .detach();
    }

    fn on_host_state(&mut self, state: HostState, detail: String, cx: &mut Context<Self>) {
        let label = match state {
            HostState::Connecting => "Connecting…",
            HostState::Connected => "Connected",
            HostState::Reconnecting => "Reconnecting…",
            HostState::Disconnected => "Disconnected",
            HostState::Failed => "Failed",
        };
        self.status = if detail.is_empty() {
            label.into()
        } else {
            format!("{label} · {detail}").into()
        };
        cx.notify();
    }
}

impl std::fmt::Debug for SpikeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpikeView").finish_non_exhaustive()
    }
}

impl Render for SpikeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette();
        let title = div()
            .id("title-row")
            .h(px(38.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .pl(kit::chrome::traffic_lights_inset(window))
            .pr(px(12.))
            .gap(px(8.))
            .bg(p.chrome)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .text_size(text::SM)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.body)
                    .child(format!("Civet · {}", self.host_id)),
            )
            .child(
                div()
                    .text_size(text::XS)
                    .font_family(MONO_FONT)
                    .text_color(p.quiet)
                    .child(self.status.clone()),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.background)
            .text_color(p.body)
            .child(self.drag.apply(title))
            .child(div().flex_1().min_h_0().child(self.terminal.clone()))
    }
}

/// A client-core event, for the spike's window.
pub fn on_ui_event(window: WindowHandle<Root>, event: UiEvent, cx: &mut gpui::App) {
    match event {
        UiEvent::HostState(e) => {
            let detail = [
                e.transport.map(|t| format!("{t:?}").to_lowercase()),
                e.rtt_ms.map(|ms| format!("{ms} ms")),
                e.message.clone(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let _ = window.update(cx, |root, _, cx| {
                if let Ok(view) = root.view().clone().downcast::<SpikeView>() {
                    view.update(cx, |v, cx| v.on_host_state(e.state, detail, cx));
                }
            });
        }
        UiEvent::Clipboard(w) => {
            // OSC 52 from a pane.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(w.text));
        }
        other => tracing::debug!(?other, "ui event"),
    }
}
