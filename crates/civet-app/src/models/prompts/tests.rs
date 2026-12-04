//! state/prompts.test.ts ports, over a fake daemon API.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use civet_client::events::HostState;
use civet_proto::{AgentStatus, PaneInfo, WorktreeId};
use futures::channel::oneshot;
use gpui::TestAppContext;

use super::*;
use crate::app_state::AppState;
use crate::logic::worktree_view::tests::pane as bare_pane;
use crate::models::layout::WorktreeRef;
use crate::models::store::tests::{app, host_event};

pub(crate) fn agent_pane(id: u64, worktree: &str) -> PaneInfo {
    let mut p = bare_pane(id).info;
    p.worktree = Some(WorktreeId(worktree.into()));
    p.cwd = worktree.into();
    p.command = vec!["claude".into()];
    p.title = format!("agent {id}");
    p.agent = Some("claude".into());
    p.status = AgentStatus::Running;
    p
}

pub(crate) fn queued(id: u64, pane: u64, text: &str) -> QueuedPrompt {
    QueuedPrompt {
        id,
        pane: PaneId(pane),
        text: text.into(),
        trigger: PromptTrigger::Done,
        created_at_ms: 0,
    }
}

/// Lists answer from `lists` in order (a ready list or a pending one).
#[derive(Default)]
pub(crate) struct Fake {
    pub send: RefCell<Vec<(String, u64, String)>>,
    pub queue: RefCell<Vec<(String, u64, String, PromptTrigger)>>,
    pub cancel: RefCell<Vec<u64>>,
    pub lists: RefCell<VecDeque<oneshot::Receiver<Vec<QueuedPrompt>>>>,
    pub list_calls: Cell<usize>,
    next: Cell<u64>,
}

impl Fake {
    pub fn with_list(list: Vec<QueuedPrompt>) -> Self {
        let f = Self::default();
        f.push_list(list);
        f
    }

    pub fn push_list(&self, list: Vec<QueuedPrompt>) {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(list);
        self.lists.borrow_mut().push_back(rx);
    }

    /// A list answered later through the sender.
    pub fn pending_list(&self) -> oneshot::Sender<Vec<QueuedPrompt>> {
        let (tx, rx) = oneshot::channel();
        self.lists.borrow_mut().push_back(rx);
        tx
    }
}

impl PromptsApi for Fake {
    fn send(&self, host: &str, pane: PaneId, text: String) -> ApiResult<()> {
        if pane.0 == 9 {
            return Box::pin(async { Err(CmdError::new("invalidArgument", "pane 9 has exited")) });
        }
        self.send.borrow_mut().push((host.into(), pane.0, text));
        Box::pin(async { Ok(()) })
    }

    fn queue(
        &self,
        host: &str,
        pane: PaneId,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt> {
        self.queue
            .borrow_mut()
            .push((host.into(), pane.0, text.clone(), trigger));
        let id = 100 + self.next.get();
        self.next.set(self.next.get() + 1);
        let p = QueuedPrompt {
            trigger,
            ..queued(id, pane.0, &text)
        };
        Box::pin(async move { Ok(p) })
    }

    fn edit(
        &self,
        _: &str,
        id: u64,
        text: String,
        trigger: PromptTrigger,
    ) -> ApiResult<QueuedPrompt> {
        let p = QueuedPrompt {
            trigger,
            ..queued(id, 1, &text)
        };
        Box::pin(async move { Ok(p) })
    }

    fn cancel(&self, _: &str, id: u64) -> ApiResult<()> {
        self.cancel.borrow_mut().push(id);
        Box::pin(async { Ok(()) })
    }

    fn list(&self, _: &str) -> ApiResult<Vec<QueuedPrompt>> {
        self.list_calls.set(self.list_calls.get() + 1);
        let rx = self.lists.borrow_mut().pop_front();
        Box::pin(async move {
            match rx {
                Some(rx) => Ok(rx.await.unwrap_or_default()),
                None => Ok(Vec::new()),
            }
        })
    }
}

/// The app state with `fake` as the prompts' API.
pub(crate) fn with_fake(cx: &mut TestAppContext, fake: Rc<Fake>) -> AppState {
    let state = app(cx);
    state.prompts.update(cx, |p, _| p.set_api(fake));
    state
}

/// Host `h` connected (civetd `version`) with `panes`.
pub(crate) fn connect(
    state: &AppState,
    version: &str,
    panes: Vec<PaneInfo>,
    cx: &mut TestAppContext,
) {
    let v = version.to_owned();
    state.store.update(cx, |s, cx| {
        s.on_host_state(host_event(HostState::Connected), cx);
        s.hosts.get_mut("h").unwrap().daemon_version = Some(v);
        for p in panes {
            s.add_pane_snapshot("h", p, cx);
        }
        cx.notify();
    });
    cx.run_until_parked();
}

fn toast_titles(state: &AppState, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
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

fn queues(state: &AppState, cx: &mut TestAppContext) -> BTreeMap<PaneId, Vec<QueuedPrompt>> {
    state
        .prompts
        .read_with(cx, |p, _| p.host_queues("h").cloned().unwrap_or_default())
}

fn event(state: &AppState, e: Event, cx: &mut TestAppContext) {
    state.prompts.update(cx, |p, cx| p.on_event("h", &e, cx));
}

#[gpui::test]
fn queues_load_when_a_host_connects_and_follow_prompt_queue_events(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::with_list(vec![
        queued(1, 1, "p1"),
        queued(2, 1, "p2"),
        queued(3, 2, "p3"),
    ]));
    let state = with_fake(cx, fake);
    connect(
        &state,
        "0.4.4",
        vec![agent_pane(1, "/w/a"), agent_pane(2, "/w/a")],
        cx,
    );
    let q = queues(&state, cx);
    assert_eq!(q[&PaneId(1)], [queued(1, 1, "p1"), queued(2, 1, "p2")]);
    assert_eq!(q[&PaneId(2)], [queued(3, 2, "p3")]);

    // Sent by the daemon: the queue shrinks and a toast names the prompt.
    event(
        &state,
        Event::PromptQueue {
            pane: PaneId(1),
            prompts: vec![queued(2, 1, "p2")],
            sent: Some(1),
        },
        cx,
    );
    assert_eq!(queues(&state, cx)[&PaneId(1)], [queued(2, 1, "p2")]);
    assert_eq!(toast_titles(&state, cx), ["Queued prompt sent to agent 1"]);
    cx.update(|cx| {
        let t = &state.toaster.toasts.read(cx).toasts()[0];
        assert_eq!(
            t.body.as_ref().map(|b| b.to_string()).as_deref(),
            Some("p1")
        );
        let extra = state
            .toaster
            .extras
            .read(cx)
            .map
            .get(&t.id)
            .cloned()
            .unwrap();
        assert_eq!(
            extra.target,
            Some(ToastTarget {
                host_id: "h".into(),
                worktree: Some("/w/a".into()),
                pane: PaneId(1),
            })
        );
    });
    // Emptied (cancelled elsewhere) and closed panes drop out.
    event(
        &state,
        Event::PromptQueue {
            pane: PaneId(1),
            prompts: Vec::new(),
            sent: None,
        },
        cx,
    );
    event(&state, Event::PaneClosed { pane: PaneId(2) }, cx);
    assert!(queues(&state, cx).is_empty());
    assert_eq!(toast_titles(&state, cx).len(), 1);
}

#[gpui::test]
fn a_list_that_a_queue_event_overtook_is_fetched_again(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::default());
    let first = fake.pending_list();
    fake.push_list(vec![queued(5, 1, "new"), queued(6, 2, "p6")]);
    let state = with_fake(cx, fake.clone());
    connect(&state, "0.4.4", Vec::new(), cx);
    // The first list was taken before pane 1's queue changed.
    event(
        &state,
        Event::PromptQueue {
            pane: PaneId(1),
            prompts: vec![queued(5, 1, "new")],
            sent: None,
        },
        cx,
    );
    let _ = first.send(vec![queued(1, 1, "old")]);
    cx.run_until_parked();
    assert_eq!(fake.list_calls.get(), 2);
    let q = queues(&state, cx);
    assert_eq!(q[&PaneId(1)], [queued(5, 1, "new")]);
    assert_eq!(q[&PaneId(2)], [queued(6, 2, "p6")]);
}

#[gpui::test]
fn a_stable_list_replaces_what_was_known_before(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::with_list(Vec::new()));
    let state = with_fake(cx, fake.clone());
    // Sent by the daemon while this host was away.
    event(
        &state,
        Event::PromptQueue {
            pane: PaneId(9),
            prompts: vec![queued(9, 9, "p9")],
            sent: None,
        },
        cx,
    );
    connect(&state, "0.4.4", Vec::new(), cx);
    assert_eq!(fake.list_calls.get(), 1);
    assert!(queues(&state, cx).is_empty());
}

#[gpui::test]
fn an_old_daemon_is_not_asked(cx: &mut TestAppContext) {
    let host = |v: Option<&str>, state: HostState| {
        let mut h =
            crate::models::store::HostView::from_summary(&civet_client::events::HostSummary {
                host_id: "h".into(),
                label: "h".into(),
                state,
                transport: None,
                daemon_version: v.map(Into::into),
                instance_id: None,
                upgrade: None,
            });
        h.rtt_ms = None;
        h
    };
    assert!(has_prompts(Some(&host(
        Some("0.4.4"),
        HostState::Connected
    ))));
    assert!(has_prompts(Some(&host(None, HostState::Connected))));
    assert!(!has_prompts(Some(&host(
        Some("0.4.3"),
        HostState::Connected
    ))));
    assert!(!has_prompts(Some(&host(
        Some("0.5.0"),
        HostState::Reconnecting
    ))));
    let fake = Rc::new(Fake::default());
    let state = with_fake(cx, fake.clone());
    connect(&state, "0.4.3", Vec::new(), cx);
    assert_eq!(fake.list_calls.get(), 0);
}

fn r(host: &str, pane: u64) -> PaneRef {
    PaneRef {
        host_id: host.into(),
        pane: PaneId(pane),
    }
}

#[gpui::test]
fn broadcast_sends_to_every_target_once_and_sums_up_failures(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::default());
    let state = with_fake(cx, fake.clone());
    let task = state.prompts.update(cx, |p, cx| {
        p.broadcast(
            &[r("h", 1), r("g", 1), r("h", 1), r("h", 9)],
            "run the tests".into(),
            PromptWhen::Now,
            cx,
        )
    });
    cx.run_until_parked();
    let out = futures::executor::block_on(task);
    assert_eq!(
        *fake.send.borrow(),
        [
            ("h".to_owned(), 1, "run the tests".to_owned()),
            ("g".to_owned(), 1, "run the tests".to_owned())
        ]
    );
    assert_eq!(out.ok, 2);
    assert_eq!(out.failed, [(r("h", 9), "pane 9 has exited".to_owned())]);
    cx.update(|cx| {
        let toasts = state.toaster.toasts.read(cx).toasts().to_vec();
        let t = toasts.last().unwrap();
        assert_eq!(t.kind, kit::toasts::ToastKind::Error);
        assert_eq!(t.title.as_ref(), "Sent to 2 of 3 agents");
        assert_eq!(
            t.body.as_ref().map(|b| b.to_string()).as_deref(),
            Some("pane 9 has exited")
        );
    });
}

#[gpui::test]
fn broadcast_queues_on_each_target_and_shows_the_queues_at_once(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::default());
    let state = with_fake(cx, fake.clone());
    state.prompts.update(cx, |p, cx| {
        p.broadcast(
            &[r("h", 1), r("h", 2)],
            "then commit".into(),
            PromptWhen::Queued(PromptTrigger::DoneOrNeedsInput),
            cx,
        )
        .detach()
    });
    cx.run_until_parked();
    let triggers: Vec<PromptTrigger> = fake.queue.borrow().iter().map(|c| c.3).collect();
    assert_eq!(
        triggers,
        [
            PromptTrigger::DoneOrNeedsInput,
            PromptTrigger::DoneOrNeedsInput
        ]
    );
    let q = queues(&state, cx);
    assert_eq!(q[&PaneId(1)][0].text, "then commit");
    assert_eq!(q[&PaneId(2)][0].text, "then commit");
    assert_eq!(
        toast_titles(&state, cx).last().unwrap(),
        "Queued for 2 agents"
    );
}

#[gpui::test]
fn send_prompt_targets_the_selection_else_the_given_or_active_worktree(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::default());
    let state = with_fake(cx, fake);
    let mut terminal = agent_pane(3, "/w/a");
    terminal.agent = None;
    let mut exited = agent_pane(4, "/w/b");
    exited.exited = true;
    connect(
        &state,
        "0.4.4",
        vec![
            agent_pane(1, "/w/a"),
            agent_pane(2, "/w/b"),
            terminal,
            exited,
        ],
        cx,
    );
    state.store.update(cx, |s, cx| {
        s.active = Some(WorktreeRef {
            host_id: "h".into(),
            worktree: "/w/a".into(),
        });
        cx.notify();
    });
    let targets = |cx: &mut TestAppContext| {
        state.prompts.read_with(cx, |p, _| match p.dialog() {
            Some(PromptDialogRequest::Send { targets, .. }) => targets.clone(),
            _ => panic!("no send dialog"),
        })
    };
    state
        .prompts
        .update(cx, |p, cx| p.open_send_prompt(None, cx));
    assert_eq!(targets(cx), [r("h", 1)]);
    let b = vec!["h\0/w/b".to_owned()];
    state
        .prompts
        .update(cx, |p, cx| p.open_send_prompt(Some(&b), cx));
    assert_eq!(targets(cx), [r("h", 2)]);
    state.prompts.update(cx, |p, cx| {
        p.toggle_selected("h\0/w/a", cx);
        p.toggle_selected("h\0/w/b", cx);
        p.open_send_prompt(Some(&b), cx);
    });
    assert_eq!(targets(cx), [r("h", 1), r("h", 2)]);
    state
        .prompts
        .update(cx, |p, cx| p.toggle_selected("h\0/w/a", cx));
    state
        .prompts
        .read_with(cx, |p, _| assert_eq!(p.selected(), ["h\0/w/b"]));
    state.prompts.update(cx, |p, cx| p.clear_selected(cx));
    state
        .prompts
        .read_with(cx, |p, _| assert!(p.selected().is_empty()));
}

#[gpui::test]
fn cancel_drops_the_prompt_from_its_queue(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::with_list(vec![queued(1, 1, "a"), queued(2, 1, "b")]));
    let state = with_fake(cx, fake.clone());
    connect(&state, "0.4.4", vec![agent_pane(1, "/w/a")], cx);
    state.prompts.update(cx, |p, cx| {
        p.cancel_queued("h", &queued(1, 1, "a"), cx).detach()
    });
    cx.run_until_parked();
    assert_eq!(*fake.cancel.borrow(), [1]);
    assert_eq!(queues(&state, cx)[&PaneId(1)], [queued(2, 1, "b")]);
}

#[gpui::test]
fn the_sidebar_reads_queues_and_edits_or_cancels_by_id(cx: &mut TestAppContext) {
    let fake = Rc::new(Fake::with_list(vec![
        queued(1, 1, "a"),
        queued(2, 1, "b"),
        queued(3, 2, "c"),
    ]));
    let state = with_fake(cx, fake.clone());
    connect(
        &state,
        "0.4.4",
        vec![agent_pane(1, "/w/a"), agent_pane(2, "/w/a")],
        cx,
    );
    let rows = state
        .prompts
        .read_with(cx, |p, _| p.queued_on("h", &[PaneId(2), PaneId(1)]));
    let ids: Vec<u64> = rows.iter().map(|q| q.id).collect();
    assert_eq!(ids, [3, 1, 2]);

    cx.update(|cx| super::open_edit("h", 2, cx));
    let edit = state.prompts.read_with(cx, |p, _| p.dialog().cloned());
    assert!(
        matches!(edit, Some(PromptDialogRequest::Edit { ref prompt, .. }) if prompt.id == 2),
        "{edit:?}"
    );

    state
        .prompts
        .update(cx, |p, cx| p.cancel("h", 99, cx).detach());
    cx.run_until_parked();
    assert!(fake.cancel.borrow().is_empty(), "an unknown id is not sent");
    state
        .prompts
        .update(cx, |p, cx| p.cancel("h", 1, cx).detach());
    cx.run_until_parked();
    assert_eq!(*fake.cancel.borrow(), [1]);
    assert_eq!(queues(&state, cx)[&PaneId(1)], [queued(2, 1, "b")]);

    state
        .prompts
        .update(cx, |p, cx| p.toggle_selected("h\u{0}/w/a", cx));
    assert!(
        state
            .prompts
            .read_with(cx, |p, _| p.is_selected("h\u{0}/w/a"))
    );
    cx.update(|cx| super::open_send_prompt(Vec::new(), cx));
    let send = state.prompts.read_with(cx, |p, _| p.dialog().cloned());
    assert!(
        matches!(send, Some(PromptDialogRequest::Send { ref targets, .. }) if targets.len() == 2),
        "{send:?}"
    );
}
