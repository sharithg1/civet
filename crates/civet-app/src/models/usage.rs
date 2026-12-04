//! [`Usage`]: state/usage.ts, agent usage (tokens and estimated spend) of
//! every connected host whose daemon has it, for the stats view's usage
//! panel and the sidebar's per-worktree spend.
//!
//! Polled (`agent_usage`, the last [`USAGE_DAYS`] days) every [`POLL`] per
//! host while the sidebar shows spend (`sidebarSpend`) or the stats view is
//! open, and right away when a host connects or the stats view opens. The
//! daemon keeps what it parsed of the agents' logs, so a poll only reads
//! what they appended since.
//!
//! # For the sidebar (`useWorktreeSpend`)
//!
//! [`Usage::worktree_spend`]`(host, worktree, cx)` is the tooltip line of a
//! worktree row ("Agent spend, last 30 days: $1.23 (estimate) · 45K
//! tokens"), None when there is none, it is under a cent, or Settings hides
//! it. Observe `AppState::global(cx).usage` to re-render when it changes.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::AgentUsage;
use futures::future::LocalBoxFuture;
use gpui::{App, Context, Entity, Task};

use super::floating::version_at_least;
use super::layout::Layout;
use super::prefs::{Prefs, PrefsChanged};
use super::store::{HostView, Store};
use crate::client::Client;
use crate::logic::usage::{format_tokens, format_usd, total_tokens, totals};
use crate::logic::worktree_view::now_ms;

/// Oldest civetd with `AgentUsage`.
pub const AGENT_USAGE_MIN_DAEMON_VERSION: &str = civet_proto::AGENT_USAGE_MIN_DAEMON_VERSION;

/// The window asked for.
pub const USAGE_DAYS: u32 = 30;

/// Between polls of a host.
pub const POLL: Duration = Duration::from_secs(60);

const DAY_MS: u64 = 86_400_000;

/// A host's usage (`AgentUsageView`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentUsageView {
    pub usage: Option<AgentUsage>,
    /// The last poll failed (usage is then the last good one).
    pub error: Option<String>,
}

/// `hasAgentUsage`.
/// [`Usage::worktree_spend`] on the app's model, for the sidebar row's
/// tooltip. Polling runs while `sidebarSpend` is on (or the stats view is
/// open); None without the model (tests).
pub fn worktree_spend(host_id: &str, worktree: &str, cx: &App) -> Option<String> {
    let state = crate::app_state::AppState::try_global(cx)?;
    state.usage.read(cx).worktree_spend(host_id, worktree, cx)
}

pub fn has_agent_usage(h: Option<&HostView>) -> bool {
    h.is_some_and(|h| {
        h.connected()
            && h.daemon_version
                .as_deref()
                .is_some_and(|v| version_at_least(v, AGENT_USAGE_MIN_DAEMON_VERSION))
    })
}

/// The daemon call (a fake in tests).
pub trait UsageApi {
    fn agent_usage(
        &self,
        host: &str,
        since_ms: u64,
    ) -> LocalBoxFuture<'static, Result<AgentUsage, CmdError>>;
}

impl UsageApi for Client {
    fn agent_usage(
        &self,
        host: &str,
        since_ms: u64,
    ) -> LocalBoxFuture<'static, Result<AgentUsage, CmdError>> {
        if let Some(e) = super::prompts::unknown_host(self, host) {
            return e;
        }
        let h = host.to_owned();
        Box::pin(self.call(move |m| async move { m.agent_usage(&h, since_ms).await }))
    }
}

/// Agent usage per host.
pub struct Usage {
    store: Entity<Store>,
    prefs: Entity<Prefs>,
    layout: Entity<Layout>,
    api: Rc<dyn UsageApi>,
    hosts: HashMap<String, AgentUsageView>,
    /// Hosts being polled → their poll loop.
    timers: HashMap<String, Task<()>>,
    /// Hosts with a poll awaiting its answer.
    in_flight: HashSet<String>,
    stats_open: bool,
    _subs: Vec<gpui::Subscription>,
}

impl std::fmt::Debug for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Usage")
            .field("hosts", &self.hosts.keys().collect::<Vec<_>>())
            .field("polling", &self.timers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Usage {
    /// Follows the hosts, the stats view and the `sidebarSpend` pref
    /// (`initUsage`).
    pub fn new(
        store: Entity<Store>,
        prefs: Entity<Prefs>,
        layout: Entity<Layout>,
        client: Client,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.observe(&store, |this, _, cx| this.sync(cx)),
            cx.observe(&layout, |this, _, cx| this.on_layout(cx)),
            cx.subscribe(&prefs, |this, prefs, e: &PrefsChanged, cx| {
                if e.prev.sidebar_spend != prefs.read(cx).get().sidebar_spend {
                    this.sync(cx);
                }
            }),
        ];
        let stats_open = layout.read(cx).stats_open;
        let mut this = Self {
            store,
            prefs,
            layout,
            api: Rc::new(client),
            hosts: HashMap::new(),
            timers: HashMap::new(),
            in_flight: HashSet::new(),
            stats_open,
            _subs: subs,
        };
        this.sync(cx);
        this
    }

    /// Replaces the daemon call (tests); restarts the polls.
    pub fn set_api(&mut self, api: Rc<dyn UsageApi>, cx: &mut Context<Self>) {
        self.api = api;
        self.timers.clear();
        self.in_flight.clear();
        self.sync(cx);
    }

    pub fn view(&self, host_id: &str) -> Option<&AgentUsageView> {
        self.hosts.get(host_id)
    }

    /// Hosts being polled (tests).
    pub fn polling(&self) -> Vec<String> {
        let mut v: Vec<String> = self.timers.keys().cloned().collect();
        v.sort();
        v
    }

    /// `useWorktreeSpend`: a worktree's estimated agent spend over the usage
    /// window, as a line for its sidebar row's tooltip; None when there is
    /// none (under a cent), or Settings hides it.
    pub fn worktree_spend(&self, host_id: &str, worktree: &str, cx: &App) -> Option<String> {
        if !self.prefs.read(cx).get().sidebar_spend {
            return None;
        }
        spend_line(self.hosts.get(host_id)?.usage.as_ref()?, worktree)
    }

    /// Something shows usage: the sidebar's spend, or the stats view.
    fn wanted(&self, cx: &App) -> bool {
        self.prefs.read(cx).get().sidebar_spend || self.layout.read(cx).stats_open
    }

    fn on_layout(&mut self, cx: &mut Context<Self>) {
        let open = self.layout.read(cx).stats_open;
        if open == self.stats_open {
            return;
        }
        self.stats_open = open;
        self.sync(cx);
        // The stats view opened: bring its host's usage up to date.
        if open
            && let Some(id) = self
                .store
                .read(cx)
                .active
                .as_ref()
                .map(|a| a.host_id.clone())
            && self.timers.contains_key(&id)
            && !self.in_flight.contains(&id)
        {
            self.schedule(&id, Duration::ZERO, cx);
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let on = self.wanted(cx);
        let want: Vec<String> = {
            let store = self.store.read(cx);
            self.timers
                .retain(|id, _| on && has_agent_usage(store.host(id)));
            self.in_flight.retain(|id| self.timers.contains_key(id));
            if !on {
                return;
            }
            store
                .hosts
                .iter()
                .filter(|(id, h)| has_agent_usage(Some(h)) && !self.timers.contains_key(*id))
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in want {
            self.schedule(&id, Duration::ZERO, cx);
        }
    }

    /// (Re)starts a host's poll loop, the first poll after `delay`.
    fn schedule(&mut self, host_id: &str, delay: Duration, cx: &mut Context<Self>) {
        let id = host_id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            let mut delay = delay;
            loop {
                if !delay.is_zero() {
                    cx.background_executor().timer(delay).await;
                }
                delay = POLL;
                let Ok(fut) = this.update(cx, |this, _| {
                    this.in_flight.insert(id.clone());
                    let since = now_ms().saturating_sub(u64::from(USAGE_DAYS) * DAY_MS);
                    this.api.agent_usage(&id, since)
                }) else {
                    return;
                };
                let res = fut.await;
                let polling = this
                    .update(cx, |this, cx| {
                        this.in_flight.remove(&id);
                        if !this.timers.contains_key(&id) {
                            return false;
                        }
                        let v = this.hosts.entry(id.clone()).or_default();
                        match res {
                            Ok(usage) => {
                                *v = AgentUsageView {
                                    usage: Some(usage),
                                    error: None,
                                }
                            }
                            Err(err) => v.error = Some(err.message),
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !polling {
                    return;
                }
            }
        });
        self.timers.insert(host_id.to_owned(), task);
    }
}

/// The sidebar line for `worktree`'s spend in `usage`.
pub fn spend_line(usage: &AgentUsage, worktree: &str) -> Option<String> {
    let sessions: Vec<_> = usage
        .sessions
        .iter()
        .filter(|s| s.worktree.as_ref().is_some_and(|w| w.0 == worktree))
        .cloned()
        .collect();
    let t = totals(&sessions, 0);
    if t.cost_micros < 10_000 {
        return None;
    }
    Some(format!(
        "Agent spend, last {USAGE_DAYS} days: {} (estimate) · {} tokens",
        format_usd(t.cost_micros),
        format_tokens(total_tokens(&t.tokens))
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use civet_client::events::HostState;
    use gpui::TestAppContext;

    use super::*;
    use crate::models::store::tests::{app, host_event};

    struct Fake(Rc<Cell<usize>>);

    impl UsageApi for Fake {
        fn agent_usage(
            &self,
            _: &str,
            _: u64,
        ) -> LocalBoxFuture<'static, Result<AgentUsage, CmdError>> {
            self.0.set(self.0.get() + 1);
            Box::pin(async {
                Ok(AgentUsage {
                    since_ms: 0,
                    scanned_at_ms: 0,
                    sessions: Vec::new(),
                    prices: Vec::new(),
                    prices_as_of: "2026-10-27".into(),
                })
            })
        }
    }

    fn connect(state: &crate::app_state::AppState, version: &str, cx: &mut TestAppContext) {
        let v = version.to_owned();
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            s.hosts.get_mut("h").unwrap().daemon_version = Some(v);
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn polls_only_while_the_sidebar_or_the_stats_view_shows_usage(cx: &mut TestAppContext) {
        let state = app(cx);
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.sidebar_spend = false));
        let calls = Rc::new(Cell::new(0));
        let usage = state.usage.clone();
        let fake = Rc::new(Fake(calls.clone()));
        usage.update(cx, |u, cx| u.set_api(fake, cx));
        connect(&state, "0.4.5", cx);
        cx.executor().advance_clock(Duration::from_secs(120));
        cx.run_until_parked();
        assert_eq!(calls.get(), 0);

        state.layout.update(cx, |l, cx| l.set_stats_open(true, cx));
        cx.run_until_parked();
        assert_eq!(calls.get(), 1);
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
        assert_eq!(calls.get(), 2);

        state.layout.update(cx, |l, cx| l.set_stats_open(false, cx));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(120));
        cx.run_until_parked();
        assert_eq!(calls.get(), 2);

        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.sidebar_spend = true));
        cx.run_until_parked();
        assert_eq!(calls.get(), 3);
        usage.read_with(cx, |u, _| {
            assert!(u.view("h").unwrap().usage.is_some());
            assert_eq!(u.polling(), ["h"]);
        });
    }

    #[gpui::test]
    fn leaves_daemons_without_agent_usage_alone(cx: &mut TestAppContext) {
        let state = app(cx);
        let calls = Rc::new(Cell::new(0));
        let fake = Rc::new(Fake(calls.clone()));
        state.usage.update(cx, |u, cx| u.set_api(fake, cx));
        connect(&state, "0.4.4", cx);
        cx.executor().advance_clock(Duration::from_secs(120));
        cx.run_until_parked();
        assert_eq!(calls.get(), 0);
    }

    #[gpui::test]
    fn the_sidebar_line_needs_a_cent_and_the_pref(cx: &mut TestAppContext) {
        use civet_proto::{AgentSessionUsage, TokenCounts, UsageAgent, UsageHour, WorktreeId};
        let session = |wt: &str, cost: u64| AgentSessionUsage {
            agent: UsageAgent::Claude,
            session_id: format!("s-{wt}-{cost}"),
            cwd: wt.into(),
            worktree: Some(WorktreeId(wt.into())),
            repo: None,
            models: vec!["claude-opus-4-1".into()],
            first_ms: 1,
            last_ms: 2,
            tokens: TokenCounts {
                input: 40_000,
                output: 5_000,
                ..TokenCounts::default()
            },
            cost_micros: cost,
            unpriced_tokens: 0,
            hours: vec![UsageHour {
                hour_ms: 1,
                tokens: TokenCounts {
                    input: 40_000,
                    output: 5_000,
                    ..TokenCounts::default()
                },
                cost_micros: cost,
            }],
        };
        let usage = AgentUsage {
            since_ms: 0,
            scanned_at_ms: 0,
            sessions: vec![session("/w/a", 1_230_000), session("/w/b", 9_000)],
            prices: Vec::new(),
            prices_as_of: String::new(),
        };
        assert_eq!(
            spend_line(&usage, "/w/a").as_deref(),
            Some("Agent spend, last 30 days: $1.23 (estimate) · 45.0K tokens")
        );
        assert_eq!(spend_line(&usage, "/w/b"), None);
        let state = app(cx);
        state.usage.update(cx, |u, cx| {
            u.hosts.insert(
                "h".into(),
                AgentUsageView {
                    usage: Some(usage),
                    error: None,
                },
            );
            cx.notify();
        });
        cx.update(|cx| {
            assert!(
                state
                    .usage
                    .read(cx)
                    .worktree_spend("h", "/w/a", cx)
                    .is_some()
            );
        });
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.sidebar_spend = false));
        cx.update(|cx| {
            assert!(
                state
                    .usage
                    .read(cx)
                    .worktree_spend("h", "/w/a", cx)
                    .is_none()
            )
        });
    }
}
