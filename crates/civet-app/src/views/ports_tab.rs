//! PortsTab.tsx: the right panel's Ports tab. The host's listening TCP
//! ports (from the daemon) and port forwards to this Mac (one QUIC stream
//! per forwarded connection, so they survive sleep and network changes like
//! the panes).
//!
//! Forwards are host-wide and always listed; detected ports are split into
//! this worktree's (opened by one of its panes, or running in its
//! directory) and the rest of the host's. On This Mac ports are already
//! local, so the tab only lists them with an Open button. Every port also
//! has "Open in a Civet tab" (the globe): a browser tab of this worktree on
//! `localhost:<port>`, forwarded to the same local port first on a remote
//! host (`Ports::open_in_civet`). The data and the actions are
//! [`crate::models::ports`]'s.

use std::time::Duration;

use civet_client::events::{ForwardView, PortsEvent, PortsStatus};
use civet_proto::{ListeningPort, PaneId};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, Focusable as _, Hsla, SharedString,
    Subscription, Window, div, px,
};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};

use super::chrome::{IconName, icon, icon_button, tooltip};
use crate::app_state::AppState;
use crate::models::fileops::is_local_host;
use crate::models::ports::{
    is_pinned, local_url, parse_port, port_groups, reachable_from_loopback, worktree_name,
};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, text};

/// The Add-forward form (`AddForward`), while open.
struct AddForm {
    remote: Entity<InputState>,
    local: Entity<InputState>,
    pinned: bool,
    busy: bool,
    _subs: Vec<Subscription>,
}

/// The Ports tab of one worktree.
pub struct PortsTab {
    host: String,
    worktree: String,
    connected: bool,
    show_elsewhere: bool,
    form: Option<AddForm>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for PortsTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortsTab")
            .field("host", &self.host)
            .field("worktree", &self.worktree)
            .finish_non_exhaustive()
    }
}

/// `Note`: a dashed box of faint text.
fn note(text_: impl Into<SharedString>, p: &Palette) -> AnyElement {
    div()
        .rounded(px(5.))
        .border_1()
        .border_dashed()
        .border_color(p.border)
        .px(px(8.))
        .py(px(6.))
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .text_color(p.faint)
        .child(text_.into())
        .into_any_element()
}

/// `Group`: a ruled section, "Title · N".
fn group(title: &str, count: usize, p: &Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .border_t_1()
        .border_color(p.border)
        .pt(px(10.))
        .child(
            div()
                .flex()
                .gap(px(4.))
                .text_size(text::XS)
                .text_color(p.faint)
                .child(title.to_owned())
                .child(div().text_color(p.dim).child(format!("· {count}"))),
        )
}

/// A forward's pin, filled while pinned (Lucide's pin with its body filled).
pub const PIN_FILLED: &str = "icons/pin-filled.svg";

/// `SmallButton`.
fn small_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    p: &Palette,
) -> gpui::Stateful<gpui::Div> {
    let hover = p.hover;
    div()
        .id(id)
        .flex_none()
        .h(px(22.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .border_1()
        .border_color(p.border)
        .px(px(8.))
        .text_size(text::XS)
        .text_color(p.soft)
        .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
        .when(!enabled, |d| d.opacity(0.5))
        .child(label)
}

fn copy_url(port: u16, cx: &mut App) {
    let url = local_url(port);
    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
    if let Some(state) = AppState::try_global(cx).cloned() {
        state
            .toaster
            .info(cx, format!("Copied {url}"), Duration::from_millis(3200));
    }
}

/// `AddressButton`: "→ localhost:N", copies the URL.
fn address_button(id: impl Into<gpui::ElementId>, port: u16, p: &Palette) -> AnyElement {
    let fg = p.body;
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .font_family(MONO_FONT)
        .text_color(p.soft)
        .hover(move |s| s.text_color(fg))
        .tooltip(tooltip("Copy URL"))
        .child(format!("→ localhost:{port}"))
        .on_click(move |_, _, cx| copy_url(port, cx))
        .into_any_element()
}

/// One port row (`PortRow`): its children are the buttons on the right.
struct Row {
    port: u16,
    info: Option<ListeningPort>,
    live: bool,
    pane: Option<(PaneId, Option<String>)>,
    worktree_label: Option<String>,
    sub: Vec<AnyElement>,
    error: Option<String>,
    buttons: Vec<AnyElement>,
}

impl PortsTab {
    pub fn new(host: &str, worktree: &str, connected: bool, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
        ];
        Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            connected,
            show_elsewhere: false,
            form: None,
            _subs: subs,
        }
    }

    /// Follows the right panel's worktree.
    pub fn set_target(
        &mut self,
        host: &str,
        worktree: &str,
        connected: bool,
        cx: &mut Context<Self>,
    ) {
        if self.host != host || self.worktree != worktree || self.connected != connected {
            if self.host != host {
                self.form = None;
            }
            self.host = host.to_owned();
            self.worktree = worktree.to_owned();
            self.connected = connected;
            cx.notify();
        }
    }

    /// Whether the elsewhere group is open.
    pub fn showing_elsewhere(&self) -> bool {
        self.show_elsewhere
    }

    /// Opens the add-forward form (focusing Remote).
    pub fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        let remote = cx.new(|cx| InputState::new(window, cx).placeholder("8080"));
        let local = cx.new(|cx| InputState::new(window, cx).placeholder("auto"));
        let digits = |this: &mut Self,
                      input: &Entity<InputState>,
                      ev: &InputEvent,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
            match ev {
                InputEvent::Change => {
                    let v = input.read(cx).value().to_string();
                    let clean: String = v.chars().filter(char::is_ascii_digit).take(5).collect();
                    if clean != v {
                        input.update(cx, |s, cx| s.set_value(clean, window, cx));
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.submit(cx),
                _ => {}
            }
        };
        let subs = vec![
            cx.subscribe_in(&remote, window, digits),
            cx.subscribe_in(&local, window, digits),
        ];
        remote.update(cx, |s, cx| s.focus(window, cx));
        self.form = Some(AddForm {
            remote,
            local,
            pinned: false,
            busy: false,
            _subs: subs,
        });
        cx.notify();
    }

    /// The form's values: remote, local (Some(None): auto; None: invalid).
    fn form_values(&self, cx: &App) -> Option<(Option<u16>, Option<Option<u16>>)> {
        let f = self.form.as_ref()?;
        let remote = parse_port(&f.remote.read(cx).value());
        let local = f.local.read(cx).value();
        let local = if local.trim().is_empty() {
            Some(None)
        } else {
            parse_port(&local).map(Some)
        };
        Some((remote, local))
    }

    fn existing(&self, cx: &App) -> Vec<u16> {
        AppState::global(cx)
            .store
            .read(cx)
            .forwards
            .get(&self.host)
            .map(|f| f.iter().map(|f| f.remote_port).collect())
            .unwrap_or_default()
    }

    /// `submit`: forwards, then closes the form (kept open on failure).
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let Some((Some(remote), Some(local))) = self.form_values(cx) else {
            return;
        };
        let existing = self.existing(cx);
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if existing.contains(&remote) || form.busy || !self.connected {
            return;
        }
        form.busy = true;
        let pin = form.pinned;
        let ports = AppState::global(cx).ports.clone();
        let host = self.host.clone();
        let task = ports.update(cx, |p, cx| p.forward_port(&host, remote, local, pin, cx));
        cx.spawn(async move |this, cx| {
            let ok = task.await.is_some();
            let _ = this.update(cx, |this, cx| {
                if let Some(f) = this.form.as_mut() {
                    f.busy = false;
                }
                if ok {
                    this.form = None;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn row(&self, id: SharedString, r: Row, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let unreachable = r
            .info
            .as_ref()
            .filter(|i| !reachable_from_loopback(&i.addrs))
            .map(|i| i.addrs.join(", "));
        let dot = div()
            .flex_none()
            .size(px(7.))
            .rounded_full()
            .when(r.live, |d| d.bg(p.status_ok))
            .when(!r.live, |d| {
                d.border(px(1.5)).border_dashed().border_color(p.dim)
            });
        let command = r.info.as_ref().and_then(|i| i.command.clone());
        let process = r
            .info
            .as_ref()
            .and_then(|i| i.process.clone())
            .unwrap_or_else(|| "—".into());
        let top = div()
            .id(SharedString::from(format!("{id}-top")))
            .flex()
            .items_center()
            .gap(px(8.))
            .when_some(command, |d, c| d.tooltip(tooltip(c)))
            .child(dot)
            .child(
                div()
                    .flex_none()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.body)
                    .child(r.port.to_string()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(p.quiet)
                    .child(process),
            )
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .children(r.buttons),
            );
        let pane_btn = match (&r.pane, &r.worktree_label) {
            (Some((pane, agent)), _) => {
                let (pane, host) = (*pane, self.host.clone());
                let wt = r.info.as_ref().and_then(|i| i.worktree.clone());
                let fg = p.body;
                Some(
                    div()
                        .id(SharedString::from(format!("{id}-pane")))
                        .ml_auto()
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .text_color(p.faint)
                        .hover(move |s| s.text_color(fg))
                        .tooltip(tooltip("Show the pane that opened this port"))
                        .child(format!(
                            "{} · pane {}",
                            agent.as_deref().unwrap_or("shell"),
                            pane.0
                        ))
                        .on_click(move |_, _, cx| {
                            let w = wt.as_ref().map(|w| w.0.clone());
                            if let Some(s) = AppState::try_store(cx) {
                                s.update(cx, |s, cx| s.reveal_pane(&host, w.as_deref(), pane, cx));
                            }
                        })
                        .into_any_element(),
                )
            }
            (None, Some(label)) => Some(
                div()
                    .ml_auto()
                    .min_w_0()
                    .truncate()
                    .text_color(p.faint)
                    .child(label.clone())
                    .into_any_element(),
            ),
            (None, None) => None,
        };
        let _ = cx;
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(top)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(15.))
                    .text_size(text::XXS)
                    .line_height(text::XXS_LINE)
                    .children(r.sub)
                    .children(pane_btn),
            )
            .children(unreachable.map(|addrs| {
                div()
                    .pl(px(15.))
                    .text_size(text::XXS)
                    .text_color(p.faint)
                    .child(format!(
                        "Listens on {addrs} only; forwarding reaches loopback."
                    ))
            }))
            .children(r.error.map(|e| {
                div()
                    .pl(px(15.))
                    .text_size(text::XXS)
                    .text_color(p.status_err_text)
                    .child(e)
            }))
            .into_any_element()
    }

    /// "Open in Civet": the port in a browser tab of this worktree (on a
    /// remote host, forwarded to the same local port first).
    fn civet_button(&self, id: String, n: u16, cx: &mut Context<Self>) -> AnyElement {
        let (host, worktree) = (self.host.clone(), self.worktree.clone());
        let selector = id.clone();
        icon_button(
            SharedString::from(id),
            IconName::Globe,
            12.,
            format!("Open {} in a Civet tab", local_url(n)),
            cx,
        )
        .debug_selector(move || selector.clone())
        .on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_global(cx).cloned() {
                s.ports
                    .update(cx, |ports, cx| {
                        ports.open_in_civet(&host, &worktree, &local_url(n), cx)
                    })
                    .detach();
            }
        })
        .into_any_element()
    }

    fn pane_of(&self, id: Option<PaneId>, cx: &App) -> Option<(PaneId, Option<String>)> {
        let id = id?;
        let pane = AppState::global(cx).store.read(cx).pane(&self.host, id)?;
        Some((id, pane.info.agent.clone()))
    }

    fn detected_row(
        &self,
        port: &ListeningPort,
        show_worktree: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let local = is_local_host(&self.host);
        let n = port.port;
        let id = SharedString::from(format!("port-{n}"));
        let sub = if local {
            address_button(SharedString::from(format!("port-{n}-addr")), n, p)
        } else {
            div()
                .flex_none()
                .text_color(p.faint)
                .child("not forwarded")
                .into_any_element()
        };
        let button = if local {
            icon_button(
                SharedString::from(format!("port-{n}-open")),
                IconName::ExternalLink,
                12.,
                format!("Open {}", local_url(n)),
                cx,
            )
            .on_click(move |_, _, cx| {
                if let Some(s) = AppState::try_global(cx).cloned() {
                    s.ports.update(cx, |ports, cx| ports.open_local_port(n, cx));
                }
            })
            .into_any_element()
        } else {
            let host = self.host.clone();
            let b = small_button(
                SharedString::from(format!("port-{n}-forward")),
                "Forward",
                self.connected,
                p,
            );
            if self.connected {
                b.debug_selector(move || format!("port-{n}-forward"))
                    .on_click(move |_, _, cx| {
                        if let Some(s) = AppState::try_global(cx).cloned() {
                            s.ports
                                .update(cx, |ports, cx| {
                                    ports.forward_port(&host, n, None, false, cx)
                                })
                                .detach();
                        }
                    })
                    .into_any_element()
            } else {
                b.into_any_element()
            }
        };
        let row = Row {
            port: n,
            info: Some(port.clone()),
            live: false,
            pane: self.pane_of(port.pane, cx),
            worktree_label: if show_worktree {
                worktree_name(port.worktree.as_ref().map(|w| w.0.as_str()))
            } else {
                None
            },
            sub: vec![sub],
            error: None,
            buttons: if local || self.connected {
                vec![self.civet_button(format!("port-{n}-civet"), n, cx), button]
            } else {
                vec![button]
            },
        };
        self.row(id, row, p, cx)
    }

    fn forward_row(
        &self,
        f: &ForwardView,
        report: Option<&PortsEvent>,
        pinned: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let n = f.remote_port;
        let info = report.and_then(|r| r.ports.iter().find(|x| x.port == n).cloned());
        let listening = info.is_some() || report.is_none_or(|r| r.status != PortsStatus::Watching);
        let mut sub = vec![address_button(
            SharedString::from(format!("fwd-{n}-addr")),
            f.local_port,
            p,
        )];
        if f.local_port != f.remote_port {
            sub.push(
                div()
                    .id(SharedString::from(format!("fwd-{n}-taken")))
                    .flex_none()
                    .text_color(p.faint)
                    .tooltip(tooltip(format!(
                        "localhost:{} was in use on this Mac",
                        f.remote_port
                    )))
                    .child(format!("({} taken)", f.remote_port))
                    .into_any_element(),
            );
        }
        if f.connections > 0 {
            sub.push(
                div()
                    .flex_none()
                    .text_color(p.faint)
                    .child(format!(
                        "· {} conn{}",
                        f.connections,
                        if f.connections == 1 { "" } else { "s" }
                    ))
                    .into_any_element(),
            );
        }
        if !listening {
            sub.push(
                div()
                    .flex_none()
                    .text_color(p.faint)
                    .child("· not listening")
                    .into_any_element(),
            );
        }
        let (host, local, fv) = (self.host.clone(), f.local_port, f.clone());
        let open = icon_button(
            SharedString::from(format!("fwd-{n}-open")),
            IconName::ExternalLink,
            12.,
            format!("Open {}", local_url(local)),
            cx,
        )
        .on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_global(cx).cloned() {
                s.ports
                    .update(cx, |ports, cx| ports.open_local_port(local, cx));
            }
        });
        let h2 = host.clone();
        let pin = icon_button(
            SharedString::from(format!("fwd-{n}-pin")),
            IconName::Pin,
            12.,
            if pinned {
                "Unpin (stop restoring on connect)"
            } else {
                "Pin (restore on connect)"
            },
            cx,
        )
        .debug_selector(move || format!("fwd-{n}-pin"))
        // `<Pin className={pinned ? 'fill-current' : undefined} />`: the
        // outline icon is drawn over by the filled one.
        .when(pinned, |d| {
            d.text_color(p.body).relative().child(
                div()
                    .debug_selector(move || format!("fwd-{n}-pinned"))
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui::svg()
                            .path(PIN_FILLED)
                            .size(px(12.))
                            .text_color(p.body),
                    ),
            )
        })
        .on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_global(cx).cloned() {
                s.ports
                    .update(cx, |ports, cx| ports.toggle_pin(&h2, &fv, cx));
            }
        });
        let stop = icon_button(
            SharedString::from(format!("fwd-{n}-stop")),
            IconName::X,
            12.,
            "Stop forwarding",
            cx,
        )
        .debug_selector(move || format!("fwd-{n}-stop"))
        .on_click(move |_, _, cx| {
            if let Some(s) = AppState::try_global(cx).cloned() {
                s.ports
                    .update(cx, |ports, cx| ports.stop_forward(&host, n, cx));
            }
        });
        let row = Row {
            port: n,
            live: info.is_some(),
            pane: self.pane_of(info.as_ref().and_then(|i| i.pane), cx),
            worktree_label: info
                .as_ref()
                .filter(|i| i.worktree.as_ref().map(|w| w.0.as_str()) != Some(&self.worktree))
                .and_then(|i| worktree_name(i.worktree.as_ref().map(|w| w.0.as_str()))),
            info,
            sub,
            error: f.last_error.clone(),
            buttons: vec![
                self.civet_button(format!("fwd-{n}-civet"), n, cx),
                open.into_any_element(),
                pin.into_any_element(),
                stop.into_any_element(),
            ],
        };
        self.row(SharedString::from(format!("fwd-{n}")), row, p, cx)
    }

    fn port_field(
        label: &'static str,
        input: &Entity<InputState>,
        window: &Window,
        p: &Palette,
        cx: &App,
    ) -> AnyElement {
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        div()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_size(text::XXS)
            .text_color(p.faint)
            .child(label)
            .child(
                div()
                    .h(px(24.))
                    .w_full()
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if focused { p.ring } else { p.border })
                    .px(px(8.))
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.body)
                    .child(Input::new(input).appearance(false)),
            )
            .into_any_element()
    }

    fn add_forward(&self, window: &Window, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let hover = p.hover;
        let Some(form) = &self.form else {
            let b = div()
                .id("forward-a-port")
                .flex_none()
                .h(px(26.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(px(5.))
                .border_1()
                .border_color(p.border)
                .px(px(10.))
                .text_size(text::XS)
                .text_color(p.soft)
                .child(icon(IconName::Plus, 12., p.soft))
                .child("Forward a port…");
            let b = if self.connected {
                b.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx)))
            } else {
                b.opacity(0.5)
            };
            return div().flex().child(b).into_any_element();
        };
        let existing = self.existing(cx);
        let values = self.form_values(cx);
        let remote = values.and_then(|v| v.0);
        let valid = matches!(values, Some((Some(r), Some(_))) if !existing.contains(&r));
        let can = valid && !form.busy && self.connected;
        let pinned = form.pinned;
        let check = Checkbox::new("forward-pin")
            .checked(pinned)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                if let Some(f) = this.form.as_mut() {
                    f.pinned = *checked;
                }
                cx.notify();
            }));
        let submit = div()
            .id("forward-submit")
            .h(px(24.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(p.border)
            .bg(p.hover)
            .px(px(10.))
            .text_size(text::XS)
            .text_color(p.body)
            .child("Forward");
        let submit = if can {
            submit
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
        } else {
            submit.opacity(0.5)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .border_t_1()
            .border_color(p.border)
            .pt(px(10.))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(8.))
                    .child(Self::port_field("Remote", &form.remote, window, p, cx))
                    .child(div().pb(px(4.)).text_color(p.faint).child("→"))
                    .child(Self::port_field("Local", &form.local, window, p, cx)),
            )
            .child(
                div()
                    .id("forward-pin-row")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(kit::checkbox::WithRem::new(px(14.), check))
                    .child("Restore on connect")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(f) = this.form.as_mut() {
                            f.pinned = !f.pinned;
                        }
                        cx.notify();
                    })),
            )
            .children(remote.filter(|r| existing.contains(r)).map(|r| {
                div()
                    .text_size(text::XS)
                    .text_color(p.faint)
                    .child(format!("{r} is already forwarded."))
            }))
            .child(
                div().flex().gap(px(6.)).child(submit).child(
                    div()
                        .id("forward-cancel")
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .px(px(10.))
                        .cursor_pointer()
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .hover(move |s| s.bg(hover))
                        .child("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.form = None;
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }
}

/// `text-muted-foreground` lines ("Nothing forwarded…").
fn muted(text_: &'static str, color: Hsla) -> AnyElement {
    div()
        .text_size(text::XS)
        .text_color(color)
        .child(text_)
        .into_any_element()
}

impl Render for PortsTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        let (report, forwards) = {
            let s = state.store.read(cx);
            (
                s.ports.get(&self.host).cloned(),
                s.forwards.get(&self.host).cloned().unwrap_or_default(),
            )
        };
        let pins = state.prefs.read(cx).get().pinned_forwards.clone();
        let local = is_local_host(&self.host);
        let root = div()
            .id("ports-tab")
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(8.))
            .py(px(2.))
            .text_size(text::SM)
            .line_height(text::SM_LINE);
        if let Some(r) = report
            .as_ref()
            .filter(|r| r.status == PortsStatus::Unsupported)
        {
            let msg = r
                .message
                .clone()
                .unwrap_or_else(|| "Ports aren’t available on this host.".into());
            return root.child(note(msg, &p)).into_any_element();
        }
        let watching = report
            .as_ref()
            .is_some_and(|r| r.status == PortsStatus::Watching);
        let groups = port_groups(report.as_ref(), &forwards, &self.worktree);
        let mut root = root;
        if local {
            root = root.child(note(
                "Ports on This Mac are already reachable at localhost.",
                &p,
            ));
        }
        if report
            .as_ref()
            .is_none_or(|r| r.status == PortsStatus::Pending)
        {
            root = root.child(div().text_size(text::XS).text_color(p.faint).child(
                if self.connected {
                    "Looking for listening ports…"
                } else {
                    "Not connected."
                },
            ));
        }
        if !local {
            let mut g = group("Forwarded", forwards.len(), &p);
            if forwards.is_empty() {
                g = g.child(muted(
                    "Nothing forwarded. Forward a detected port below, or add one by number.",
                    p.quiet,
                ));
            }
            for f in &forwards {
                let pinned = is_pinned(&pins, &self.host, f.remote_port);
                g = g.child(self.forward_row(f, report.as_ref(), pinned, &p, cx));
            }
            root = root.child(g);
        }
        if watching {
            let mut g = group("This worktree", groups.here.len(), &p);
            if groups.here.is_empty() {
                g = g.child(muted("Nothing in this worktree is listening.", p.quiet));
            }
            for port in &groups.here {
                g = g.child(self.detected_row(port, false, &p, cx));
            }
            root = root.child(g);
        }
        if watching && !groups.elsewhere.is_empty() {
            let open = self.show_elsewhere;
            let fg = p.body;
            let mut g = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .border_t_1()
                .border_color(p.border)
                .pt(px(10.))
                .child(
                    div()
                        .id("ports-elsewhere")
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .cursor_pointer()
                        .text_size(text::XS)
                        .text_color(p.faint)
                        .hover(move |s| s.text_color(fg))
                        .child(icon(
                            if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            12.,
                            p.faint,
                        ))
                        .child("Elsewhere on host")
                        .child(
                            div()
                                .text_color(p.dim)
                                .child(format!("· {}", groups.elsewhere.len())),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_elsewhere = !this.show_elsewhere;
                            cx.notify();
                        })),
                );
            if open {
                for port in &groups.elsewhere {
                    g = g.child(self.detected_row(port, true, &p, cx));
                }
            }
            root = root.child(g);
        }
        if !local {
            root = root.child(self.add_forward(window, &p, cx));
        }
        root.into_any_element()
    }
}
