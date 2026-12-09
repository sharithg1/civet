//! state/ports.ts and PortsTab.tsx's grouping over [`FakePorts`].

use std::cell::RefCell;
use std::rc::Rc;

use civet_client::events::HostState;
use civet_proto::{PaneId, WorktreeId};
use gpui::TestAppContext;

use super::*;
use crate::app_state::AppState;
use crate::models::store::tests::{app, host_event};

pub(crate) fn port(n: u16, worktree: Option<&str>) -> ListeningPort {
    ListeningPort {
        port: n,
        addrs: vec!["127.0.0.1".into()],
        pid: Some(4000 + u32::from(n % 1000)),
        process: Some("node".into()),
        command: Some(format!("node server.js --port {n}")),
        pane: worktree.map(|_| PaneId(1)),
        worktree: worktree.map(|w| WorktreeId(w.into())),
    }
}

pub(crate) fn fwd(remote: u16, local: u16) -> ForwardView {
    ForwardView {
        remote_port: remote,
        local_port: local,
        connections: 0,
        last_error: None,
    }
}

#[derive(Debug, Default)]
pub(crate) struct FakePortsState {
    pub ports: Vec<ListeningPort>,
    pub forwards: Vec<ForwardView>,
    /// Local ports taken on this Mac.
    pub taken: Vec<u16>,
    pub stopped: Vec<u16>,
    pub opened: Vec<String>,
    /// Every `forward_port` call: (remote, local).
    pub forward_calls: Vec<(u16, Option<u16>)>,
}

/// The core's forwards, in memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct FakePorts(pub Rc<RefCell<FakePortsState>>);

impl PortSource for FakePorts {
    fn list_ports(&self, host: &str) -> Result<PortsEvent, CmdError> {
        Ok(PortsEvent {
            host_id: host.into(),
            status: PortsStatus::Watching,
            message: None,
            ports: self.0.borrow().ports.clone(),
        })
    }

    fn list_forwards(&self, _: &str) -> Result<Vec<ForwardView>, CmdError> {
        Ok(self.0.borrow().forwards.clone())
    }

    fn forward_port(
        &self,
        _: &str,
        remote: u16,
        local: Option<u16>,
    ) -> crate::models::files::SourceFuture<ForwardView> {
        let mut s = self.0.borrow_mut();
        s.forward_calls.push((remote, local));
        let busy = |s: &FakePortsState, p: u16| {
            s.taken.contains(&p) || s.forwards.iter().any(|f| f.local_port == p)
        };
        let r = match local {
            Some(l) if busy(&s, l) => Err(CmdError::new(
                "alreadyExists",
                format!("localhost:{l} is in use"),
            )),
            _ => {
                let mut l = local.unwrap_or(remote);
                while busy(&s, l) {
                    l += 1;
                }
                let f = fwd(remote, l);
                s.forwards.push(f.clone());
                Ok(f)
            }
        };
        Box::pin(async move { r })
    }

    fn stop_forward(&self, _: &str, remote: u16) -> Result<(), CmdError> {
        let mut s = self.0.borrow_mut();
        let before = s.forwards.len();
        s.forwards.retain(|f| f.remote_port != remote);
        s.stopped.push(remote);
        if s.forwards.len() == before {
            return Err(CmdError::new("notFound", "no such forward"));
        }
        Ok(())
    }

    fn open_local_url(&self, url: &str) -> crate::models::files::SourceFuture<()> {
        self.0.borrow_mut().opened.push(url.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn ports_over(cx: &mut TestAppContext, fake: &FakePorts) -> (AppState, Entity<Ports>) {
    let state = app(cx);
    let ports = cx.update(|cx| {
        Ports::new_entity(
            Rc::new(fake.clone()),
            state.store.clone(),
            state.prefs.clone(),
            state.toaster.clone(),
            cx,
        )
    });
    (state, ports)
}

fn pins(state: &AppState, cx: &TestAppContext) -> Vec<(u16, u16)> {
    cx.read(|cx| {
        state
            .prefs
            .read(cx)
            .get()
            .pinned_forwards
            .get("h")
            .map(|p| p.iter().map(|p| (p.remote, p.local)).collect())
            .unwrap_or_default()
    })
}

fn toast_titles(state: &AppState, cx: &TestAppContext) -> Vec<String> {
    cx.read(|cx| {
        state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .iter()
            .map(|t| t.title.to_string())
            .collect()
    })
}

#[test]
fn groups_detected_ports_by_worktree_and_hides_forwarded_ones() {
    let report = PortsEvent {
        host_id: "h".into(),
        status: PortsStatus::Watching,
        message: None,
        ports: vec![
            port(3000, Some("/w/a")),
            port(5173, Some("/w/a")),
            port(8080, Some("/w/b")),
            port(9000, None),
        ],
    };
    let g = port_groups(Some(&report), &[fwd(5173, 5173)], "/w/a");
    let nums = |v: &[ListeningPort]| v.iter().map(|p| p.port).collect::<Vec<_>>();
    assert_eq!(nums(&g.here), [3000]);
    assert_eq!(nums(&g.elsewhere), [8080, 9000]);
    assert_eq!(port_groups(None, &[], "/w/a"), PortGroups::default());
    assert!(watching(Some(&report)) && !watching(None));
}

#[test]
fn loopback_reachability_parsing_and_names() {
    assert!(reachable_from_loopback(&["127.0.0.1".into()]));
    assert!(reachable_from_loopback(&["::".into()]));
    assert!(reachable_from_loopback(&["0.0.0.0".into()]));
    assert!(!reachable_from_loopback(&["192.168.1.4".into()]));
    assert_eq!(parse_port("8080"), Some(8080));
    for bad in ["", "0", "65536", "80a", "-1", " 80"] {
        assert_eq!(parse_port(bad), None, "{bad:?}");
    }
    assert_eq!(
        worktree_name(Some("/w/repo/feat/")).as_deref(),
        Some("feat")
    );
    assert_eq!(worktree_name(None), None);
    assert_eq!(local_url(3000), "http://localhost:3000");
}

#[test]
fn pin_edits_drop_an_emptied_host() {
    let all = with_pins(&BTreeMap::new(), "h", |mut p| {
        p.push(PinnedForward {
            remote: 3000,
            local: 3001,
        });
        p
    });
    assert!(is_pinned(&all, "h", 3000) && !is_pinned(&all, "h", 3001));
    let none = with_pins(&all, "h", |_| Vec::new());
    assert!(none.is_empty());
}

#[gpui::test]
async fn forwards_pins_and_stops(cx: &mut TestAppContext) {
    let fake = FakePorts::default();
    fake.0.borrow_mut().taken.push(3000);
    let (state, ports) = ports_over(cx, &fake);
    let f = ports
        .update(cx, |p, cx| p.forward_port("h", 3000, None, true, cx))
        .await;
    assert_eq!(f.map(|f| f.local_port), Some(3001));
    assert_eq!(pins(&state, cx), [(3000, 3001)]);
    assert_eq!(
        toast_titles(&state, cx).last().map(String::as_str),
        Some("localhost:3000 is taken on this Mac")
    );
    ports.update(cx, |p, cx| p.toggle_pin("h", &fwd(3000, 3001), cx));
    assert!(pins(&state, cx).is_empty());
    ports.update(cx, |p, cx| p.toggle_pin("h", &fwd(3000, 3001), cx));
    ports.update(cx, |p, cx| p.stop_forward("h", 3000, cx));
    assert!(pins(&state, cx).is_empty());
    assert!(fake.0.borrow().forwards.is_empty());
    // A forward already gone stops quietly.
    let before = toast_titles(&state, cx).len();
    ports.update(cx, |p, cx| p.stop_forward("h", 3000, cx));
    assert_eq!(toast_titles(&state, cx).len(), before);
    ports.update(cx, |p, cx| p.open_local_port(5173, cx));
    cx.run_until_parked();
    assert_eq!(fake.0.borrow().opened, ["http://localhost:5173"]);
}

#[gpui::test]
fn a_connect_loads_the_state_and_restores_pins(cx: &mut TestAppContext) {
    let fake = FakePorts::default();
    {
        let mut s = fake.0.borrow_mut();
        s.ports = vec![port(3000, Some("/w/a"))];
        s.forwards = vec![fwd(8080, 8080)];
        // 5173's old local port is taken now.
        s.taken = vec![5173];
    }
    let (state, ports) = ports_over(cx, &fake);
    state.prefs.update(cx, |p, cx| {
        p.update(cx, |v| {
            v.pinned_forwards.insert(
                "h".into(),
                vec![
                    PinnedForward {
                        remote: 8080,
                        local: 8080,
                    },
                    PinnedForward {
                        remote: 5173,
                        local: 5173,
                    },
                    PinnedForward {
                        remote: 4000,
                        local: 4000,
                    },
                ],
            );
        })
    });
    let _keep = ports;
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx)
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let s = state.store.read(cx);
        assert_eq!(s.ports.get("h").map(|r| r.ports.len()), Some(1));
        assert_eq!(s.forwards.get("h").map(Vec::len), Some(1));
    });
    let mut restored: Vec<(u16, u16)> = fake
        .0
        .borrow()
        .forwards
        .iter()
        .map(|f| (f.remote_port, f.local_port))
        .collect();
    restored.sort();
    assert_eq!(restored, [(4000, 4000), (5173, 5174), (8080, 8080)]);
    assert!(toast_titles(&state, cx).contains(&"localhost:5173 is taken".to_owned()));
}

/// The browser tabs of worktree `w` on host `h`: (id, url, load_seq).
fn browser_tabs(
    state: &AppState,
    host: &str,
    w: &str,
    cx: &TestAppContext,
) -> Vec<(crate::models::store::TabId, String, u64)> {
    cx.read(|cx| {
        state
            .store
            .read(cx)
            .workspaces
            .get(&crate::models::store::ws_key(host, w))
            .map(|ws| {
                ws.tabs
                    .iter()
                    .filter_map(|t| t.as_browser())
                    .map(|b| (b.id, b.url.clone(), b.load_seq))
                    .collect()
            })
            .unwrap_or_default()
    })
}

#[gpui::test]
async fn open_in_civet_forwards_to_the_same_local_port(cx: &mut TestAppContext) {
    let fake = FakePorts::default();
    let (state, ports) = ports_over(cx, &fake);
    let tab = ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://localhost:3000", cx)
        })
        .await;
    assert!(tab.is_some());
    assert_eq!(fake.0.borrow().forward_calls, [(3000, Some(3000))]);
    let tabs = browser_tabs(&state, "h", "/w/a", cx);
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].1, "http://localhost:3000/");
    // The forward shows in the store now: opening again reuses the forward
    // and the tab (same page: not even reloaded).
    state.store.update(cx, |s, cx| {
        s.on_forwards(
            ForwardsEvent {
                host_id: "h".into(),
                forwards: vec![fwd(3000, 3000)],
            },
            cx,
        )
    });
    let again = ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://0.0.0.0:3000/", cx)
        })
        .await;
    assert_eq!(again, tab);
    assert_eq!(fake.0.borrow().forward_calls.len(), 1);
    assert_eq!(browser_tabs(&state, "h", "/w/a", cx), tabs);
    // Another path on the same origin: the tab is sent there.
    ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://localhost:3000/login", cx)
        })
        .await;
    let now = browser_tabs(&state, "h", "/w/a", cx);
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].1, "http://localhost:3000/login");
    assert_eq!(now[0].2, 1, "load_seq bumped");
    // Another fragment (a hash route) is another page.
    ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://localhost:3000/login#/sso", cx)
        })
        .await;
    let now = browser_tabs(&state, "h", "/w/a", cx);
    assert_eq!(now[0].1, "http://localhost:3000/login#/sso");
    assert_eq!(now[0].2, 2);
    assert!(toast_titles(&state, cx).is_empty());
}

#[gpui::test]
async fn open_in_civet_never_picks_another_local_port(cx: &mut TestAppContext) {
    let fake = FakePorts::default();
    fake.0.borrow_mut().taken.push(3000);
    let (state, ports) = ports_over(cx, &fake);
    // Taken on this Mac: a toast, no forward, no tab.
    let tab = ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://localhost:3000", cx)
        })
        .await;
    assert_eq!(tab, None);
    assert!(fake.0.borrow().forwards.is_empty());
    assert!(browser_tabs(&state, "h", "/w/a", cx).is_empty());
    assert_eq!(
        toast_titles(&state, cx).last().map(String::as_str),
        Some("localhost:3000 is taken on this Mac")
    );
    // Forwarded already, to another local port: a toast, nothing else.
    state.store.update(cx, |s, cx| {
        s.on_forwards(
            ForwardsEvent {
                host_id: "h".into(),
                forwards: vec![fwd(5173, 5174)],
            },
            cx,
        )
    });
    let calls = fake.0.borrow().forward_calls.len();
    let tab = ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "http://localhost:5173", cx)
        })
        .await;
    assert_eq!(tab, None);
    assert_eq!(fake.0.borrow().forward_calls.len(), calls);
    assert_eq!(
        toast_titles(&state, cx).last().map(String::as_str),
        Some("Port 5173 is forwarded to localhost:5174")
    );
    assert!(browser_tabs(&state, "h", "/w/a", cx).is_empty());
}

#[gpui::test]
async fn open_in_civet_on_this_mac_needs_no_forward(cx: &mut TestAppContext) {
    let fake = FakePorts::default();
    fake.0.borrow_mut().taken.push(3000);
    let (state, ports) = ports_over(cx, &fake);
    let tab = ports
        .update(cx, |p, cx| {
            p.open_in_civet("local", "/w/a", "http://127.0.0.1:3000/x", cx)
        })
        .await;
    assert!(tab.is_some());
    assert!(fake.0.borrow().forward_calls.is_empty());
    let tabs = browser_tabs(&state, "local", "/w/a", cx);
    assert_eq!(tabs[0].1, "http://127.0.0.1:3000/x");
    // On this Mac the server is reached as written, IPv6 too.
    ports
        .update(cx, |p, cx| {
            p.open_in_civet("local", "/w/a", "http://[::1]:5173/", cx)
        })
        .await;
    let tabs = browser_tabs(&state, "local", "/w/a", cx);
    assert_eq!(tabs[1].1, "http://[::1]:5173/");
    // Not a loopback URL: nothing.
    let none = ports
        .update(cx, |p, cx| {
            p.open_in_civet("h", "/w/a", "https://example.com", cx)
        })
        .await;
    assert_eq!(none, None);
}
