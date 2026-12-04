//! [`Stats`]: state/stats.ts, host stats of the active worktree's host
//! (the title bar indicator, the stats view).
//!
//! Polled from the daemon (`host_stats`) every sample interval while the
//! host is connected, its daemon has stats and Settings shows them
//! (`showHostStats`); with processes while the stats view is open. Each
//! host keeps its history here when another one becomes active, and the
//! daemon fills in what was missed on the way back. Turning the pref off
//! also closes the stats view.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::HostStats;
use futures::future::LocalBoxFuture;
use gpui::{App, Context, Entity, Task};

use super::floating::version_at_least;
use super::layout::Layout;
use super::prefs::{Prefs, PrefsChanged};
use super::store::{HostView, Store};
use crate::client::Client;
use crate::logic::stats::{merge_stats, newest_seq};

/// Oldest civetd with `HostStats`.
pub const HOST_STATS_MIN_DAEMON_VERSION: &str = civet_proto::HOST_STATS_MIN_DAEMON_VERSION;

/// Between polls when the daemon has not said its interval yet, or after a
/// failure.
pub const FALLBACK_INTERVAL: Duration = Duration::from_millis(2000);

/// A host's stats (`HostStatsView`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostStatsView {
    pub stats: Option<HostStats>,
    /// The last poll failed (stats are then the last good ones).
    pub error: Option<String>,
}

/// `hasHostStats`.
pub fn has_host_stats(h: Option<&HostView>) -> bool {
    h.is_some_and(|h| {
        h.connected()
            && h.daemon_version
                .as_deref()
                .is_some_and(|v| version_at_least(v, HOST_STATS_MIN_DAEMON_VERSION))
    })
}

/// The daemon call (a fake in tests).
pub trait StatsApi {
    fn host_stats(
        &self,
        host: &str,
        since: Option<u64>,
        processes: bool,
    ) -> LocalBoxFuture<'static, Result<HostStats, CmdError>>;
}

impl StatsApi for Client {
    fn host_stats(
        &self,
        host: &str,
        since: Option<u64>,
        processes: bool,
    ) -> LocalBoxFuture<'static, Result<HostStats, CmdError>> {
        if let Some(e) = super::prompts::unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.host_stats(&h, since, processes).await }))
    }
}

/// Host stats per host; one host polled at a time.
pub struct Stats {
    store: Entity<Store>,
    prefs: Entity<Prefs>,
    layout: Entity<Layout>,
    api: Rc<dyn StatsApi>,
    hosts: HashMap<String, HostStatsView>,
    /// The host being polled.
    current: Option<String>,
    /// Its poll loop.
    task: Option<Task<()>>,
    in_flight: bool,
    /// The stats view opened during a poll without processes: poll again
    /// right after it.
    process_poll_pending: bool,
    stats_open: bool,
    _subs: Vec<gpui::Subscription>,
}

impl std::fmt::Debug for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stats")
            .field("current", &self.current)
            .field("hosts", &self.hosts.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Stats {
    /// Follows the active host and the `showHostStats` pref (`initStats`).
    pub fn new(
        store: Entity<Store>,
        prefs: Entity<Prefs>,
        layout: Entity<Layout>,
        client: Client,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.observe(&store, |this, _, cx| this.sync(cx)),
            cx.observe(&layout, |this, layout, cx| {
                let open = layout.read(cx).stats_open;
                if open != this.stats_open {
                    this.stats_open = open;
                    if open {
                        this.poll_now(cx);
                    }
                }
            }),
            cx.subscribe(&prefs, |this, prefs, e: &PrefsChanged, cx| {
                let on = prefs.read(cx).get().show_host_stats;
                if e.prev.show_host_stats == on {
                    return;
                }
                if !on {
                    this.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
                }
                this.sync(cx);
            }),
        ];
        let stats_open = layout.read(cx).stats_open;
        let mut this = Self {
            store,
            prefs,
            layout,
            api: Rc::new(client),
            hosts: HashMap::new(),
            current: None,
            task: None,
            in_flight: false,
            process_poll_pending: false,
            stats_open,
            _subs: subs,
        };
        this.sync(cx);
        this
    }

    /// Replaces the daemon call (tests); restarts polling.
    pub fn set_api(&mut self, api: Rc<dyn StatsApi>, cx: &mut Context<Self>) {
        self.api = api;
        self.stop();
        self.sync(cx);
    }

    pub fn view(&self, host_id: &str) -> Option<&HostStatsView> {
        self.hosts.get(host_id)
    }

    /// The host being polled.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// Sets a host's stats (dev fixtures, tests).
    pub fn set_view(&mut self, host_id: &str, view: HostStatsView, cx: &mut Context<Self>) {
        self.hosts.insert(host_id.to_owned(), view);
        cx.notify();
    }

    fn wanted(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let host = store.active.as_ref()?.host_id.clone();
        (self.prefs.read(cx).get().show_host_stats && has_host_stats(store.host(&host)))
            .then_some(host)
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let want = self.wanted(cx);
        if want == self.current {
            return;
        }
        self.stop();
        if let Some(h) = want {
            self.current = Some(h);
            self.start_loop(Duration::ZERO, cx);
        }
    }

    fn stop(&mut self) {
        self.current = None;
        self.task = None;
        self.in_flight = false;
        self.process_poll_pending = false;
    }

    /// Polls the active host now (the stats view just opened and wants
    /// processes).
    fn poll_now(&mut self, cx: &mut Context<Self>) {
        if self.current.is_none() {
            return;
        }
        if self.in_flight {
            self.process_poll_pending = true;
            return;
        }
        self.start_loop(Duration::ZERO, cx);
    }

    fn start_loop(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(host) = self.current.clone() else {
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut delay = delay;
            loop {
                if !delay.is_zero() {
                    cx.background_executor().timer(delay).await;
                }
                let Ok(fut) = this.update(cx, |this, cx| {
                    this.in_flight = true;
                    let since = newest_seq(this.hosts.get(&host).and_then(|v| v.stats.as_ref()));
                    let processes = this.layout.read(cx).stats_open;
                    this.api.host_stats(&host, since, processes)
                }) else {
                    return;
                };
                let res = fut.await;
                let Ok(next) = this.update(cx, |this, cx| {
                    this.in_flight = false;
                    let v = this.hosts.entry(host.clone()).or_default();
                    let mut interval = FALLBACK_INTERVAL;
                    match res {
                        Ok(next) => {
                            if next.interval_ms > 0 {
                                interval = Duration::from_millis(u64::from(next.interval_ms));
                            }
                            v.stats = Some(merge_stats(v.stats.as_ref(), next));
                            v.error = None;
                        }
                        Err(err) => v.error = Some(err.message),
                    }
                    cx.notify();
                    let now = this.process_poll_pending && this.layout.read(cx).stats_open;
                    this.process_poll_pending = false;
                    if now { Duration::ZERO } else { interval }
                }) else {
                    return;
                };
                delay = next;
            }
        }));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use civet_client::events::HostState;
    use civet_proto::StatsSample;
    use gpui::TestAppContext;

    use super::*;
    use crate::models::layout::WorktreeRef;
    use crate::models::store::tests::{app, host_event};

    /// Records (since, processes) per call; answers one sample per call.
    type Calls = Rc<RefCell<Vec<(Option<u64>, bool)>>>;

    struct Fake(Calls);

    impl StatsApi for Fake {
        fn host_stats(
            &self,
            _: &str,
            since: Option<u64>,
            processes: bool,
        ) -> LocalBoxFuture<'static, Result<HostStats, CmdError>> {
            self.0.borrow_mut().push((since, processes));
            let seq = since.map_or(1, |s| s + 1);
            Box::pin(async move { Ok(sample_stats(seq, 1)) })
        }
    }

    pub(crate) fn sample_stats(first_seq: u64, n: u64) -> HostStats {
        HostStats {
            interval_ms: 2000,
            samples: (first_seq..first_seq + n)
                .map(|seq| StatsSample {
                    seq,
                    at_ms: seq * 2000,
                    cpu: 300,
                    mem_used: 1 << 30,
                    swap_used: 0,
                    net_rx: 1000,
                    net_tx: 100,
                    disk_read: 0,
                    disk_write: 0,
                    gpus: Vec::new(),
                })
                .collect(),
            cores: vec![300, 400],
            mem_total: 4 << 30,
            swap_total: 0,
            load: [100, 50, 25],
            uptime_secs: 3600,
            disks: Vec::new(),
            gpus: Vec::new(),
            processes: Vec::new(),
        }
    }

    #[gpui::test]
    fn polls_the_active_host_and_with_processes_while_the_view_is_open(cx: &mut TestAppContext) {
        let state = app(cx);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let fake = Rc::new(Fake(calls.clone()));
        state.stats.update(cx, |s, cx| s.set_api(fake, cx));
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            s.hosts.get_mut("h").unwrap().daemon_version = Some("0.4.5".into());
            s.active = Some(WorktreeRef {
                host_id: "h".into(),
                worktree: "/w".into(),
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(*calls.borrow(), [(None, false)]);
        cx.executor().advance_clock(FALLBACK_INTERVAL);
        cx.run_until_parked();
        assert_eq!(calls.borrow().last(), Some(&(Some(1), false)));
        // The view opens: polled right away, with processes.
        state.layout.update(cx, |l, cx| l.set_stats_open(true, cx));
        cx.run_until_parked();
        assert_eq!(calls.borrow().last(), Some(&(Some(2), true)));
        state.stats.read_with(cx, |s, _| {
            let st = s.view("h").unwrap().stats.as_ref().unwrap();
            assert_eq!(st.samples.len(), 3, "merged into one history");
        });
        // The pref off: no more polls, and the view closes.
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.show_host_stats = false));
        cx.run_until_parked();
        let n = calls.borrow().len();
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(calls.borrow().len(), n);
        state.layout.read_with(cx, |l, _| assert!(!l.stats_open));
        state
            .stats
            .read_with(cx, |s, _| assert_eq!(s.current(), None));
    }

    #[gpui::test]
    fn an_old_daemon_is_not_asked(cx: &mut TestAppContext) {
        let state = app(cx);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let fake = Rc::new(Fake(calls.clone()));
        state.stats.update(cx, |s, cx| s.set_api(fake, cx));
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            s.hosts.get_mut("h").unwrap().daemon_version = Some("0.2.0".into());
            s.active = Some(WorktreeRef {
                host_id: "h".into(),
                worktree: "/w".into(),
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(calls.borrow().is_empty());
    }
}
