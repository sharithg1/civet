//! [`Ports`]: state/ports.ts. Listening ports and port forwards per host
//! (right panel → Ports).
//!
//! Ports come from the daemon (`civet://ports`), forwards from the core
//! (`civet://forwards`); both are host-wide and kept in the store
//! ([`Store::ports`] / [`Store::forwards`]). This model fetches a host's
//! state when it connects and restores its pinned forwards (kept in the
//! prefs, `pinnedForwards`): the core drops a host's forwards when it
//! disconnects; reconnects and daemon restarts keep them. It also holds the
//! actions: forward, stop, pin, open.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::{ForwardView, ForwardsEvent, HostState, PortsEvent, PortsStatus};
use civet_proto::ListeningPort;
use gpui::{App, AppContext as _, Context, Entity, Subscription, Task};
use kit::toasts::NewToast;

use crate::logic::browser::{ForwardPlan, forward_plan, local_browser_url, parse_web_url};

use super::fileops::is_local_host;
use super::prefs::{PinnedForward, Prefs};
use super::store::{Store, StoreEvent, TabId};
use super::toasts::Toaster;
use crate::client::Client;

/// `localUrl`.
pub fn local_url(port: u16) -> String {
    format!("http://localhost:{port}")
}

/// `reachableFromLoopback`: a forward through the host's loopback
/// interface can reach a socket bound to one of `addrs`.
pub fn reachable_from_loopback(addrs: &[String]) -> bool {
    addrs
        .iter()
        .any(|a| a == "::1" || a == "0.0.0.0" || a == "::" || a.starts_with("127."))
}

/// `isPinned`.
pub fn is_pinned(pins: &BTreeMap<String, Vec<PinnedForward>>, host_id: &str, remote: u16) -> bool {
    pins.get(host_id)
        .is_some_and(|p| p.iter().any(|p| p.remote == remote))
}

/// What the Ports tab lists for a worktree: detected ports not forwarded,
/// split into this worktree's and the rest of the host's (forwards are
/// listed on their own).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortGroups {
    pub here: Vec<ListeningPort>,
    pub elsewhere: Vec<ListeningPort>,
}

/// PortsTab.tsx's `here` / `elsewhere`.
pub fn port_groups(
    report: Option<&PortsEvent>,
    forwards: &[ForwardView],
    worktree: &str,
) -> PortGroups {
    let forwarded: HashSet<u16> = forwards.iter().map(|f| f.remote_port).collect();
    let mut g = PortGroups::default();
    for p in report.map(|r| r.ports.as_slice()).unwrap_or(&[]) {
        if forwarded.contains(&p.port) {
            continue;
        }
        if p.worktree.as_ref().is_some_and(|w| w.0 == worktree) {
            g.here.push(p.clone());
        } else {
            g.elsewhere.push(p.clone());
        }
    }
    g
}

/// The last path component of a worktree id (`worktreeName`).
pub fn worktree_name(id: Option<&str>) -> Option<String> {
    let id = id?;
    let trimmed = id.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or("");
    Some(if last.is_empty() { id } else { last }.to_owned())
}

/// `parsePort`: a TCP port, or None when the text is not one.
pub fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>()
        .ok()
        .filter(|n| (1..=65535).contains(n))
        .map(|n| n as u16)
}

/// Pin edits (`setPins`): `f` gets a host's pins; an empty list drops the
/// host's entry.
pub fn with_pins(
    all: &BTreeMap<String, Vec<PinnedForward>>,
    host_id: &str,
    f: impl FnOnce(Vec<PinnedForward>) -> Vec<PinnedForward>,
) -> BTreeMap<String, Vec<PinnedForward>> {
    let mut all = all.clone();
    let next = f(all.remove(host_id).unwrap_or_default());
    if !next.is_empty() {
        all.insert(host_id.to_owned(), next);
    }
    all
}

/// The daemon calls the Ports tab makes.
pub trait PortSource {
    fn list_ports(&self, host: &str) -> Result<PortsEvent, CmdError>;
    fn list_forwards(&self, host: &str) -> Result<Vec<ForwardView>, CmdError>;
    fn forward_port(
        &self,
        host: &str,
        remote: u16,
        local: Option<u16>,
    ) -> super::files::SourceFuture<ForwardView>;
    fn stop_forward(&self, host: &str, remote: u16) -> Result<(), CmdError>;
    fn open_local_url(&self, url: &str) -> super::files::SourceFuture<()>;
}

impl PortSource for Client {
    fn list_ports(&self, host: &str) -> Result<PortsEvent, CmdError> {
        self.hosts.list_ports(host)
    }

    fn list_forwards(&self, host: &str) -> Result<Vec<ForwardView>, CmdError> {
        self.hosts.list_forwards(host)
    }

    fn forward_port(
        &self,
        host: &str,
        remote: u16,
        local: Option<u16>,
    ) -> super::files::SourceFuture<ForwardView> {
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.forward_port(&h, remote, local).await }))
    }

    fn stop_forward(&self, host: &str, remote: u16) -> Result<(), CmdError> {
        self.hosts.stop_forward(host, remote)
    }

    fn open_local_url(&self, url: &str) -> super::files::SourceFuture<()> {
        let url = url.to_owned();
        Box::pin(self.call(move |_| async move { civet_client::open::open_local_url(&url).await }))
    }
}

/// Ports and forwards: loading on connect, pins, actions.
pub struct Ports {
    source: std::rc::Rc<dyn PortSource>,
    store: Entity<Store>,
    prefs: Entity<Prefs>,
    toaster: Toaster,
    /// Hosts seen connected (their state was loaded).
    connected: HashSet<String>,
    _sub: Subscription,
}

impl std::fmt::Debug for Ports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports")
            .field("connected", &self.connected)
            .finish_non_exhaustive()
    }
}

impl Ports {
    /// `initPorts`: follows the store's hosts from now on.
    pub fn new(
        source: std::rc::Rc<dyn PortSource>,
        store: Entity<Store>,
        prefs: Entity<Prefs>,
        toaster: Toaster,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.subscribe(&store, |this, _, e: &StoreEvent, cx| {
            if let StoreEvent::HostState { host_id, state, .. } = e {
                this.on_host_state(host_id, *state, cx);
            }
        });
        let mut this = Self {
            source,
            store: store.clone(),
            prefs,
            toaster,
            connected: HashSet::new(),
            _sub: sub,
        };
        let hosts: Vec<(String, HostState)> = store
            .read(cx)
            .hosts
            .values()
            .map(|h| (h.host_id.clone(), h.state))
            .collect();
        for (h, s) in hosts {
            this.on_host_state(&h, s, cx);
        }
        this
    }

    pub fn new_entity(
        source: std::rc::Rc<dyn PortSource>,
        store: Entity<Store>,
        prefs: Entity<Prefs>,
        toaster: Toaster,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| Self::new(source, store, prefs, toaster, cx))
    }

    fn on_host_state(&mut self, host_id: &str, state: HostState, cx: &mut Context<Self>) {
        match state {
            HostState::Connected if !self.connected.contains(host_id) => {
                self.connected.insert(host_id.to_owned());
                self.load_host(host_id, cx).detach();
            }
            HostState::Disconnected | HostState::Failed => {
                self.connected.remove(host_id);
            }
            _ => {}
        }
    }

    /// `loadHost`: a host's state (after a connect) and its pins restored.
    pub fn load_host(&mut self, host_id: &str, cx: &mut Context<Self>) -> Task<()> {
        let (ports, forwards) = match (
            self.source.list_ports(host_id),
            self.source.list_forwards(host_id),
        ) {
            (Ok(p), Ok(f)) => (p, f),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(host = host_id, error = %e, "[civet] ports state");
                return Task::ready(());
            }
        };
        let h = host_id.to_owned();
        let existing = forwards.clone();
        self.store.update(cx, |s, cx| {
            s.on_ports(ports, cx);
            let mut forwards = forwards;
            forwards.sort_by_key(|f| f.remote_port);
            s.on_forwards(
                ForwardsEvent {
                    host_id: h.clone(),
                    forwards,
                },
                cx,
            );
        });
        self.restore_pins(host_id, existing, cx)
    }

    fn restore_pins(
        &mut self,
        host_id: &str,
        existing: Vec<ForwardView>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let pins = self
            .prefs
            .read(cx)
            .get()
            .pinned_forwards
            .get(host_id)
            .cloned()
            .unwrap_or_default();
        let todo: Vec<PinnedForward> = pins
            .into_iter()
            .filter(|p| !existing.iter().any(|f| f.remote_port == p.remote))
            .collect();
        if todo.is_empty() {
            return Task::ready(());
        }
        let source = self.source.clone();
        let toaster = self.toaster.clone();
        let host = host_id.to_owned();
        cx.spawn(async move |_, cx| {
            for pin in todo {
                let err = match source
                    .forward_port(&host, pin.remote, Some(pin.local))
                    .await
                {
                    Ok(_) => continue,
                    Err(e) => e,
                };
                let title = format!("Could not restore the forward of port {}", pin.remote);
                // Its local port is taken now: forward anyway on another.
                if err.code != "alreadyExists" {
                    cx.update(|cx| toaster.error(cx, title, &err.message));
                    continue;
                }
                match source.forward_port(&host, pin.remote, None).await {
                    Ok(f) => cx.update(|cx| {
                        toaster.push(
                            cx,
                            NewToast::info(format!("localhost:{} is taken", pin.local)).body(
                                format!(
                                    "Port {} is forwarded to localhost:{} instead.",
                                    pin.remote, f.local_port
                                ),
                            ),
                            Some(Duration::from_millis(6000)),
                        );
                    }),
                    Err(e2) => cx.update(|cx| toaster.error(cx, title, &e2.message)),
                }
            }
        })
    }

    fn set_pins(
        &self,
        host_id: &str,
        f: impl FnOnce(Vec<PinnedForward>) -> Vec<PinnedForward>,
        cx: &mut Context<Self>,
    ) {
        let next = with_pins(&self.prefs.read(cx).get().pinned_forwards, host_id, f);
        self.prefs
            .update(cx, |p, cx| p.update(cx, |v| v.pinned_forwards = next));
    }

    /// `forwardPort`: `local` None = the same number if free. Toasts a
    /// remap; `pin` keeps it in the prefs. The forward, or None (toasted).
    pub fn forward_port(
        &mut self,
        host_id: &str,
        remote: u16,
        local: Option<u16>,
        pin: bool,
        cx: &mut Context<Self>,
    ) -> Task<Option<ForwardView>> {
        let call = self.source.forward_port(host_id, remote, local);
        let host = host_id.to_owned();
        cx.spawn(async move |this, cx| match call.await {
            Ok(f) => {
                let _ = this.update(cx, |p, cx| {
                    if local.is_none() && f.local_port != remote {
                        p.toaster.push(
                            cx,
                            NewToast::info(format!("localhost:{remote} is taken on this Mac"))
                                .body(format!("Forwarded to localhost:{} instead.", f.local_port)),
                            Some(Duration::from_millis(5000)),
                        );
                    }
                    if pin {
                        let local = f.local_port;
                        p.set_pins(
                            &host,
                            |pins| {
                                let mut pins: Vec<_> =
                                    pins.into_iter().filter(|x| x.remote != remote).collect();
                                pins.push(PinnedForward { remote, local });
                                pins
                            },
                            cx,
                        );
                    }
                });
                Some(f)
            }
            Err(e) => {
                let _ = this.update(cx, |p, cx| {
                    p.toaster
                        .error(cx, format!("Could not forward port {remote}"), &e.message)
                });
                None
            }
        })
    }

    /// `stopForward` (and forget the pin).
    pub fn stop_forward(&mut self, host_id: &str, remote: u16, cx: &mut Context<Self>) {
        self.set_pins(
            host_id,
            |p| p.into_iter().filter(|x| x.remote != remote).collect(),
            cx,
        );
        if let Err(e) = self.source.stop_forward(host_id, remote)
            && e.code != "notFound"
        {
            self.toaster.error(
                cx,
                format!("Could not stop forwarding port {remote}"),
                &e.message,
            );
        }
    }

    /// `togglePin`.
    pub fn toggle_pin(&mut self, host_id: &str, f: &ForwardView, cx: &mut Context<Self>) {
        let (remote, local) = (f.remote_port, f.local_port);
        if is_pinned(&self.prefs.read(cx).get().pinned_forwards, host_id, remote) {
            self.set_pins(
                host_id,
                |p| p.into_iter().filter(|x| x.remote != remote).collect(),
                cx,
            );
        } else {
            self.set_pins(
                host_id,
                |mut p| {
                    p.push(PinnedForward { remote, local });
                    p
                },
                cx,
            );
        }
    }

    /// `openLocalPort`: `http://localhost:port` in the browser.
    pub fn open_local_port(&mut self, port: u16, cx: &mut Context<Self>) {
        let url = local_url(port);
        let call = self.source.open_local_url(&url);
        cx.spawn(async move |this, cx| {
            if let Err(e) = call.await {
                let _ = this.update(cx, |p, cx| {
                    p.toaster
                        .error(cx, format!("Could not open {url}"), &e.message)
                });
            }
        })
        .detach();
    }
}

impl Ports {
    /// "Open in Civet": `url` (a loopback `http(s)` URL, e.g. a terminal
    /// link or [`local_url`]) in a browser tab of `worktree`, reusing one
    /// on the same origin, once [`Self::reach`] has made it reachable here.
    /// The tab, or None.
    pub fn open_in_civet(
        &mut self,
        host_id: &str,
        worktree: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<TabId>> {
        let reach = self.reach(host_id, url, cx);
        let store = self.store.clone();
        let (host, wt) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |_, cx| {
            let target = reach.await?;
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.open_or_reuse_browser_tab(&host, &wt, &target, cx)
                })
            })
        })
    }

    /// Makes loopback `url` on `host_id` reachable from this Mac. On a
    /// remote host its port is forwarded first, to the **same** local port
    /// (a page's origin must be the same as on the host: OAuth redirects to
    /// `window.location.origin`); when that port is taken here, or already
    /// forwarded elsewhere, a toast says so. The URL to load here
    /// ([`local_browser_url`]), or None.
    pub fn reach(
        &mut self,
        host_id: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        let Some(web) = parse_web_url(url).filter(|u| u.is_loopback()) else {
            tracing::warn!(url, "open in Civet: not a loopback URL");
            return Task::ready(None);
        };
        let remote = web.port;
        let local_host = is_local_host(host_id);
        let target = local_browser_url(&web, !local_host);
        let existing = self
            .store
            .read(cx)
            .forwards
            .get(host_id)
            .and_then(|f| f.iter().find(|f| f.remote_port == remote))
            .map(|f| f.local_port);
        match forward_plan(local_host, existing, remote) {
            ForwardPlan::Direct | ForwardPlan::Reuse => Task::ready(Some(target)),
            ForwardPlan::Conflict { local } => {
                self.toaster.push(
                    cx,
                    NewToast::info(format!("Port {remote} is forwarded to localhost:{local}"))
                        .body(format!(
                            "A Civet tab needs localhost:{remote} (logins redirect to it). \
                             Stop that forward and try again."
                        )),
                    Some(Duration::from_millis(8000)),
                );
                Task::ready(None)
            }
            ForwardPlan::Forward => {
                let call = self.source.forward_port(host_id, remote, Some(remote));
                cx.spawn(async move |this, cx| match call.await {
                    Ok(_) => Some(target),
                    Err(e) => {
                        let _ = this.update(cx, |p, cx| {
                            if e.code == "alreadyExists" {
                                p.toaster.push(
                                    cx,
                                    NewToast::info(format!(
                                        "localhost:{remote} is taken on this Mac"
                                    ))
                                    .body(format!(
                                        "A Civet tab needs the same port as on the host \
                                         (logins redirect to it). Free localhost:{remote} and \
                                         try again."
                                    )),
                                    Some(Duration::from_millis(8000)),
                                );
                            } else {
                                p.toaster.error(
                                    cx,
                                    format!("Could not forward port {remote}"),
                                    &e.message,
                                );
                            }
                        });
                        None
                    }
                })
            }
        }
    }
}

/// Whether a ports report says detection runs.
pub fn watching(report: Option<&PortsEvent>) -> bool {
    report.is_some_and(|r| r.status == PortsStatus::Watching)
}

#[cfg(test)]
pub(crate) mod tests;
