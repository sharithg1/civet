//! The view over a scripted daemon.

use std::cell::RefCell;

use civet_proto::*;
use gpui::{ClipboardItem, Modifiers, TestAppContext, VisualTestContext, point, size};
use gpui_component::Root;

use super::*;
use crate::logic::chat::RowKind;
use crate::models::chat::tests::{FakeChat, item, page, text as says};

struct Seen {
    api: Rc<FakeChat>,
    view: Entity<ChatView>,
    events: Rc<RefCell<Vec<ChatEvent>>>,
}

fn info() -> PaneInfo {
    PaneInfo {
        cwd: "/w".into(),
        worktree: Some(WorktreeId("/w".into())),
        ..crate::logic::worktree_view::tests::pane(1).info
    }
}

fn catalog() -> ChatCatalog {
    let option = |v: &str| ChatOption {
        value: v.into(),
        label: v.into(),
        description: "What it is for".into(),
    };
    ChatCatalog {
        models: vec![option("opus"), option("haiku")],
        modes: vec![option("default"), option("acceptEdits")],
        commands: vec![ChatCommand {
            name: "compact".into(),
            description: String::new(),
            hint: String::new(),
        }],
        ..ChatCatalog::default()
    }
}

fn working() -> ChatState {
    ChatState {
        process: ChatProcess::Ready,
        turn_started_ms: Some(1),
        ..ChatState::default()
    }
}

/// A chat in a window, with what the daemon answers first.
fn open(
    items: Vec<ChatChange>,
    state: ChatState,
    more_before: bool,
    cx: &mut TestAppContext,
) -> (Seen, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
    });
    let api = Rc::new(FakeChat::default());
    api.push(Ok(ChatPage {
        reset: true,
        more_before,
        state: Some(state),
        catalog: Some(catalog()),
        ..page(10, items)
    }));
    let made = Rc::new(RefCell::new(None));
    let (a, m) = (api.clone(), made.clone());
    let (_, vcx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| ChatView::new(a, "h".into(), info(), window, cx));
        *m.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    vcx.simulate_resize(size(px(900.), px(700.)));
    let view = made.borrow_mut().take().unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let e = events.clone();
    vcx.update(|window, cx| {
        cx.subscribe(&view, move |_, ev: &ChatEvent, _| {
            e.borrow_mut().push(ev.clone())
        })
        .detach();
        let focus = view.focus_handle(cx);
        window.focus(&focus, cx);
    });
    // Past the moment in which keys don't answer an ask.
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    (Seen { api, view, events }, vcx)
}

impl Seen {
    fn push(&self, rev: u64, items: Vec<ChatChange>, cx: &mut VisualTestContext) {
        self.api.push(Ok(page(rev, items)));
        cx.run_until_parked();
    }

    fn state(&self, rev: u64, state: ChatState, cx: &mut VisualTestContext) {
        self.api.push(Ok(ChatPage {
            state: Some(state),
            ..page(rev, Vec::new())
        }));
        cx.run_until_parked();
    }

    fn draft(&self, cx: &mut VisualTestContext) -> String {
        self.view.read_with(cx, |v, cx| v.draft(cx))
    }

    fn answered(&self) -> Vec<ChatAnswer> {
        let answered = self.api.answered.borrow();
        answered.iter().map(|(_, a)| a.clone()).collect()
    }

    fn sent(&self) -> Vec<String> {
        self.api
            .sent
            .borrow()
            .iter()
            .map(|i| i.text.clone())
            .collect()
    }

    fn has(&self, f: impl Fn(&ChatEvent) -> bool) -> bool {
        self.events.borrow().iter().any(f)
    }
}

fn shows(sel: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(sel).is_some()
}

fn click(sel: &'static str, cx: &mut VisualTestContext) {
    let at = cx
        .debug_bounds(sel)
        .unwrap_or_else(|| panic!("no {sel}"))
        .center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

fn put(id: u64, body: ChatBody) -> ChatChange {
    ChatChange::Item(item(id, body))
}

fn user(id: u64, text: &str) -> ChatChange {
    put(
        id,
        ChatBody::User {
            input: ChatInput {
                text: text.into(),
                files: vec!["/up/a.png".into()],
            },
            state: ChatDelivery::Delivered,
        },
    )
}

fn clip(text: &str) -> ChatText {
    ChatText {
        text: text.into(),
        clipped: 3,
    }
}

fn tool(id: u64, detail: ChatToolDetail) -> ChatChange {
    put(
        id,
        ChatBody::Tool(ChatTool {
            call: format!("c{id}"),
            name: "T".into(),
            detail,
            state: ChatToolState::Done,
            output: Some(clip("out")),
            duration_ms: Some(2000),
        }),
    )
}

fn command(text: &str) -> ChatToolDetail {
    ChatToolDetail::Command {
        command: text.into(),
        description: None,
        background: false,
    }
}

fn read(path: &str) -> ChatToolDetail {
    ChatToolDetail::Read {
        path: path.into(),
        offset: Some(7),
        limit: None,
    }
}

fn question(multi: bool) -> ChatQuestion {
    ChatQuestion {
        question: "Which?".into(),
        header: "W".into(),
        multi,
        options: ["One", "Two"]
            .map(|l| ChatOption {
                value: l.into(),
                label: l.into(),
                description: String::new(),
            })
            .to_vec(),
    }
}

fn asking(kinds: Vec<ChatAskKind>) -> ChatState {
    ChatState {
        pending: kinds
            .into_iter()
            .enumerate()
            .map(|(i, kind)| ChatAsk {
                id: format!("a{i}"),
                call: None,
                kind,
            })
            .collect(),
        ..working()
    }
}

fn approval() -> ChatAskKind {
    ChatAskKind::Approval {
        tool: "Bash".into(),
        detail: command("ls"),
        reason: Some("Because".into()),
        always: Some("ls".into()),
    }
}

fn allow(always: bool, mode: Option<&str>) -> ChatAnswer {
    ChatAnswer::Allow {
        always,
        mode: mode.map(Into::into),
    }
}

fn deny(message: &str) -> ChatAnswer {
    ChatAnswer::Deny {
        message: message.into(),
    }
}

#[gpui::test]
fn every_kind_of_item_is_drawn_closed_and_open(cx: &mut TestAppContext) {
    let edit = ChatEdit {
        old: clip("a\nb"),
        new: clip("a\nc"),
        all: true,
        line: Some(3),
    };
    let details = vec![
        command("ls\nls"),
        read("/w/a.rs"),
        ChatToolDetail::Search {
            query: "x".into(),
            path: None,
        },
        ChatToolDetail::Edit {
            path: "/w/a.rs".into(),
            edits: vec![edit],
        },
        ChatToolDetail::Write {
            path: "/w/b.rs".into(),
            content: clip("fn b() {}\n"),
        },
        ChatToolDetail::Web {
            target: "https://a.b".into(),
        },
        ChatToolDetail::Todos(vec![ChatTodo {
            text: "t".into(),
            state: ChatTodoState::Active,
        }]),
        ChatToolDetail::Agent {
            description: "look".into(),
            kind: None,
            prompt: clip(""),
        },
        ChatToolDetail::Question(vec![question(false)]),
        ChatToolDetail::Plan {
            plan: "# Plan".into(),
        },
        ChatToolDetail::Other {
            server: Some("s".into()),
            label: "Do".into(),
            input: clip("{}"),
        },
    ];
    let mut items = vec![
        user(1, "hi"),
        put(
            2,
            ChatBody::Thinking {
                text: "hm".into(),
                streaming: false,
                duration_ms: Some(4000),
            },
        ),
        says(3, "# Words\n\n```rust\nfn a() {}\n```"),
    ];
    items.extend(details.into_iter().zip(10..).map(|(d, id)| tool(id, d)));
    let kinds = [
        ChatNoticeKind::Info,
        ChatNoticeKind::Compacted,
        ChatNoticeKind::RateLimit,
        ChatNoticeKind::SignedOut,
        ChatNoticeKind::Error,
    ];
    items.extend(kinds.into_iter().zip(30..).map(|(kind, id)| {
        put(
            id,
            ChatBody::Notice(ChatNotice {
                kind,
                text: "n".into(),
            }),
        )
    }));
    let outcomes = [
        ChatOutcome::Completed,
        ChatOutcome::Interrupted,
        ChatOutcome::Failed,
    ];
    items.extend(outcomes.into_iter().zip(40..).map(|(outcome, id)| {
        put(
            id,
            ChatBody::TurnEnd {
                outcome,
                duration_ms: 5,
            },
        )
    }));
    let (s, cx) = open(items, working(), false, cx);
    cx.simulate_resize(size(px(900.), px(4000.)));
    cx.run_until_parked();
    for sel in [
        "chat-thinking:2",
        "chat-group:10",
        "chat-tool:17",
        "chat-notice:34",
        "chat-files:40",
        "chat-working",
    ] {
        assert!(shows(sel, cx), "{sel}");
    }
    // The calls that went well are one line, up to the subagent's.
    assert!(!shows("chat-tool:10", cx) && !shows("chat-tool:16", cx));
    click("chat-group:10", cx);
    assert!(shows("chat-tool:10", cx) && shows("chat-tool:16", cx));
    assert!(!shows("chat-code:13:0", cx), "each closed");
    s.view.update(cx, |v, cx| {
        for id in 2..21 {
            v.toggle(id, cx);
        }
    });
    cx.run_until_parked();
    for sel in ["chat-code:11:0", "chat-code:13:0", "chat-code:20:0"] {
        assert!(shows(sel, cx), "{sel}");
    }
    // Its themes and a narrow pane too.
    cx.update(|_, cx| crate::theme::set("default-light", cx));
    cx.simulate_resize(size(px(320.), px(4000.)));
    cx.run_until_parked();
    assert!(s.view.read_with(cx, |v, _| v.narrow()));

    click("chat-file:13", cx);
    assert!(s.has(|e| *e
        == ChatEvent::OpenFile {
            path: "a.rs".into(),
            line: Some(3)
        }));
    click("chat-sign-in", cx);
    assert!(s.has(|e| *e == ChatEvent::SignIn));
    let copied = s.view.read_with(cx, |v, cx| v.conversation_text(cx));
    assert!(copied.contains("> Edited `a.rs`"), "{copied}");
}

/// A command in `state`, with 30 lines of output.
fn ran(id: u64, state: ChatToolState) -> ChatChange {
    let out: String = (0..30).map(|i| format!("line {i}\n")).collect();
    put(
        id,
        ChatBody::Tool(ChatTool {
            call: format!("c{id}"),
            name: "Bash".into(),
            detail: ChatToolDetail::Command {
                command: "make".into(),
                description: Some("Build it".into()),
                background: false,
            },
            state,
            output: Some(ChatText {
                text: out,
                clipped: 0,
            }),
            duration_ms: Some(2000),
        }),
    )
}

#[gpui::test]
fn a_call_closes_once_it_went_well_unless_the_user_opened_it(cx: &mut TestAppContext) {
    use ChatToolState as S;
    let items = vec![ran(1, S::Running), says(2, "and"), ran(3, S::Running)];
    let (s, cx) = open(items, working(), false, cx);
    cx.simulate_resize(size(px(900.), px(2000.)));
    cx.run_until_parked();
    assert!(shows("chat-code:1:0", cx) && shows("chat-code:3:0", cx));
    click("chat-more:3", cx);
    s.push(11, vec![ran(1, S::Done), ran(3, S::Done)], cx);
    assert!(!shows("chat-code:1:0", cx), "nothing to see");
    assert!(shows("chat-code:3:0", cx), "the user opened it");
    // Another comes after it: they are a group, open for its sake.
    s.push(12, vec![ran(4, S::Done), says(5, "more")], cx);
    assert!(shows("chat-group:3", cx) && shows("chat-code:3:0", cx));
    assert!(shows("chat-tool:4", cx) && !shows("chat-code:4:0", cx));
    click("chat-group:3", cx);
    assert!(!shows("chat-tool:3", cx));
    click("chat-group:3", cx);
    assert!(shows("chat-code:3:0", cx), "as it was left");
    // Closed and opened by its line.
    click("chat-tool:3", cx);
    assert!(!shows("chat-code:3:0", cx));
    click("chat-tool:1", cx);
    assert!(shows("chat-code:1:0", cx));
}

#[gpui::test]
fn what_failed_shows_until_the_user_closes_it(cx: &mut TestAppContext) {
    use ChatToolState as S;
    let items = vec![ran(1, S::Done), ran(2, S::Failed), ran(3, S::Done)];
    let (s, cx) = open(items, ChatState::default(), false, cx);
    cx.simulate_resize(size(px(900.), px(2000.)));
    cx.run_until_parked();
    assert!(!shows("chat-group:1", cx), "it stands alone");
    assert!(shows("chat-code:2:0", cx));
    let lines = |s: &Seen, cx: &mut VisualTestContext| {
        let fold = |v: &ChatView, cx: &App| {
            let t = v.chat.read(cx).transcript().get(2).cloned().unwrap();
            let ChatBody::Tool(t) = t.body else { panic!() };
            v.fold(2, &t)
        };
        s.view.read_with(cx, fold)
    };
    use crate::logic::chat::Fold;
    assert_eq!(lines(&s, cx), Fold::Part);
    click("chat-more:2", cx);
    assert_eq!(lines(&s, cx), Fold::All);
    click("chat-more:2", cx);
    assert_eq!(lines(&s, cx), Fold::Part, "less, not nothing");
    click("chat-tool:2", cx);
    assert_eq!(lines(&s, cx), Fold::Nothing);
    s.push(11, vec![ran(2, S::Failed), says(4, "hm")], cx);
    assert!(!shows("chat-code:2:0", cx));
}

#[gpui::test]
fn a_turns_changed_files_open_their_diffs(cx: &mut TestAppContext) {
    let write = |id: u64, path: String| {
        tool(
            id,
            ChatToolDetail::Write {
                path,
                content: ChatText {
                    text: "a\nb\n".into(),
                    clipped: 0,
                },
            },
        )
    };
    let mut items: Vec<ChatChange> = (1..11)
        .map(|i| write(i, format!("/w/src/f{i}.rs")))
        .collect();
    items.push(put(
        20,
        ChatBody::TurnEnd {
            outcome: ChatOutcome::Completed,
            duration_ms: 5,
        },
    ));
    let (s, cx) = open(items, ChatState::default(), false, cx);
    assert!(shows("chat-files:20", cx) && !shows("chat-changed:20:6", cx));
    click("chat-changed:20:1", cx);
    assert!(s.has(|e| *e == ChatEvent::OpenDiff("src/f2.rs".into())));
    click("chat-review:20", cx);
    assert!(s.has(|e| *e == ChatEvent::ReviewChanges));
    click("chat-files-more:20", cx);
    assert!(shows("chat-changed:20:9", cx));
}

#[gpui::test]
fn the_context_opens_its_tokens(cx: &mut TestAppContext) {
    let state = ChatState {
        context: Some(ChatContext {
            used: 1000,
            max: 4000,
        }),
        ..ChatState::default()
    };
    let (s, cx) = open(vec![says(1, "hi")], state, false, cx);
    assert!(!shows("chat-usage", cx));
    click("chat-meter", cx);
    assert!(shows("chat-usage", cx));
    let says_what =
        |s: &Seen, cx: &mut VisualTestContext| s.view.read_with(cx, |v, _| v.placeholder.clone());
    let named = says_what(&s, cx);
    assert!(named.starts_with("Message "), "{named}");
    s.state(11, working(), cx);
    assert!(says_what(&s, cx).starts_with("Add instructions"));
}

#[gpui::test]
fn it_follows_the_end_only_while_it_shows_it(cx: &mut TestAppContext) {
    let items = (1..200).map(|i| says(i, "some words")).collect();
    let (s, cx) = open(items, ChatState::default(), false, cx);
    assert!(!shows("chat-jump", cx));
    let last = |s: &Seen, cx: &mut VisualTestContext| {
        s.view.read_with(cx, |v, _| {
            let n = v.rows.len();
            (
                v.list.bounds_for_item(n - 1).is_some(),
                v.list.logical_scroll_top(),
            )
        })
    };
    assert!(last(&s, cx).0);
    s.push(11, vec![says(200, "more")], cx);
    assert!(last(&s, cx).0, "follows");

    // Scrolled up, what is read stays and a button leads back.
    cx.simulate_event(gpui::ScrollEvent {
        position: point(px(300.), px(200.)),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(2000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let (_, top) = last(&s, cx);
    s.push(12, vec![says(201, "even more")], cx);
    assert_eq!(last(&s, cx).1, top);
    assert!(shows("chat-jump", cx));
    click("chat-jump", cx);
    assert!(last(&s, cx).0);
    assert!(!shows("chat-jump", cx));
}

#[gpui::test]
fn older_items_come_in_above_what_is_read(cx: &mut TestAppContext) {
    let items = (100..160).map(|i| says(i, "some words")).collect();
    let (s, cx) = open(items, ChatState::default(), true, cx);
    assert!(s.api.befores.borrow().is_empty(), "the top isn't near");
    let older = (50..100).map(|i| says(i, "older words")).collect();
    s.api.older.borrow_mut().push_back(Ok(ChatPage {
        more_before: true,
        ..page(0, older)
    }));
    let reading = s.view.update(cx, |v, cx| {
        v.list.scroll_to(gpui::ListOffset {
            item_ix: 2,
            offset_in_item: px(4.),
        });
        cx.notify();
        v.rows[2].kind.clone()
    });
    cx.run_until_parked();
    assert_eq!(s.api.befores.borrow()[0], 100);
    let (kind, offset) = s.view.read_with(cx, |v, _| {
        let top = v.list.logical_scroll_top();
        (v.rows[top.item_ix].kind.clone(), top.offset_in_item)
    });
    assert_eq!((kind, offset), (reading, px(4.)));
}

#[gpui::test]
fn streamed_text_keeps_its_rows_and_views(cx: &mut TestAppContext) {
    let (s, cx) = open(vec![says(1, "Hello")], working(), false, cx);
    let view_of = |s: &Seen, cx: &mut VisualTestContext| {
        s.view.read_with(cx, |v, _| {
            let texts = v.texts.len();
            (
                texts,
                v.rows
                    .iter()
                    .filter(|r| matches!(r.kind, RowKind::Text { .. }))
                    .count(),
            )
        })
    };
    assert_eq!(view_of(&s, cx), (1, 1));
    s.push(
        11,
        vec![ChatChange::Append {
            id: 1,
            at: 5,
            text: " there".into(),
        }],
        cx,
    );
    assert_eq!(view_of(&s, cx), (1, 1));
    // Long text becomes several rows as it grows.
    let long = format!("\n\n{}\n\n{}\n\n", "word ".repeat(400), "word ".repeat(400));
    s.push(
        12,
        vec![ChatChange::Append {
            id: 1,
            at: 11,
            text: format!("{long}end"),
        }],
        cx,
    );
    assert!(view_of(&s, cx).1 >= 2);
}

#[gpui::test]
fn enter_sends_and_what_fails_comes_back(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    assert!(shows("chat-empty", cx));
    cx.simulate_input("fix it");
    assert!(s.has(|e| *e == ChatEvent::DraftChanged));
    cx.simulate_keystrokes("enter");
    assert_eq!(
        (s.sent(), s.draft(cx)),
        (vec!["fix it".to_owned()], String::new())
    );
    assert!(s.has(|e| *e == ChatEvent::Submitted));
    // It shows at once, and as the daemon's item once that is there.
    let rows = |cx: &mut VisualTestContext| {
        s.view.read_with(cx, |v, _| {
            v.rows.iter().map(|r| r.kind.clone()).collect::<Vec<_>>()
        })
    };
    assert_eq!(rows(cx), [RowKind::Sending(0)]);
    s.push(11, vec![user(1, "fix it")], cx);
    assert_eq!(rows(cx), [RowKind::User(1)]);

    *s.api.fail.borrow_mut() = Some(CmdError::new("io", "gone"));
    s.view
        .update(cx, |v, cx| v.attach_files(&["/a/b.txt".into()], cx));
    cx.simulate_input("again");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(s.draft(cx), "again");
    assert!(shows("chat-attachment:b.txt", cx), "its files too");
    assert!(s.has(|e| matches!(e, ChatEvent::Error(t, _) if t == "Could not send")));

    *s.api.fail.borrow_mut() = None;
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(s.api.sent.borrow().last().unwrap().files, ["/up/b.txt"]);
    assert_eq!(rows(cx).last(), Some(&RowKind::Sending(0)));
}

#[gpui::test]
fn messages_go_in_the_order_they_were_sent(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    let (up, held) = futures::channel::oneshot::channel();
    *s.api.hold_upload.borrow_mut() = Some(held);
    s.view
        .update(cx, |v, cx| v.attach_files(&["/a/design.png".into()], cx));
    cx.simulate_input("the design");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("implement it");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(s.sent().is_empty(), "its file is still going up");
    assert!(s.view.read_with(cx, |v, cx| v.holds_unsent(cx)));
    up.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(s.sent(), ["the design", "implement it"]);

    // One that fails holds nothing up.
    let (up, held) = futures::channel::oneshot::channel();
    *s.api.hold_upload.borrow_mut() = Some(held);
    *s.api.fail.borrow_mut() = Some(CmdError::new("io", "gone"));
    s.view
        .update(cx, |v, cx| v.attach_files(&["/a/b.txt".into()], cx));
    cx.simulate_keystrokes("enter");
    *s.api.fail.borrow_mut() = None;
    cx.simulate_input("go on");
    cx.simulate_keystrokes("enter");
    up.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(s.sent().last().unwrap(), "go on");
    assert!(shows("chat-attachment:b.txt", cx), "back again");
}

#[gpui::test]
fn sending_again_keeps_the_files(cx: &mut TestAppContext) {
    let input = ChatInput {
        text: "like [Image #1]".into(),
        files: vec!["/up/a.png".into()],
    };
    let lost = put(
        1,
        ChatBody::User {
            input: input.clone(),
            state: ChatDelivery::Lost,
        },
    );
    let (s, cx) = open(vec![lost], ChatState::default(), false, cx);
    let again = |cx: &mut VisualTestContext| {
        s.view
            .update_in(cx, |v, w, cx| v.send_again(input.clone(), w, cx));
        cx.run_until_parked();
    };
    *s.api.fail.borrow_mut() = Some(CmdError::new("io", "gone"));
    again(cx);
    assert!(s.has(|e| matches!(e, ChatEvent::Error(t, _) if t == "Could not send")));
    // No words without their image: the message is still in the conversation.
    assert_eq!(typed(&s, cx), "");
    s.view.read_with(cx, |v, _| {
        assert_eq!(v.rows.last().unwrap().kind, RowKind::User(1));
    });
    *s.api.fail.borrow_mut() = None;
    again(cx);
    assert_eq!(s.api.sent.borrow().last(), Some(&input));
}

#[gpui::test]
fn up_in_an_empty_composer_recalls_the_last_message(cx: &mut TestAppContext) {
    let (s, cx) = open(
        vec![user(1, "before"), says(2, "ok")],
        ChatState::default(),
        false,
        cx,
    );
    cx.simulate_keystrokes("up");
    assert_eq!(s.draft(cx), "before");
}

#[gpui::test]
fn while_it_works_a_message_goes_now_or_when_done(cx: &mut TestAppContext) {
    let (s, cx) = open(vec![user(1, "go")], working(), false, cx);
    assert!(shows("chat-stop", cx) && !shows("chat-send", cx));
    cx.simulate_input("steer");
    cx.simulate_keystrokes("enter");
    assert_eq!(s.sent(), ["steer"]);
    cx.simulate_input("later");
    cx.run_until_parked();
    assert!(shows("chat-queue", cx));
    cx.simulate_keystrokes("cmd-enter");
    assert!(s.has(|e| *e == ChatEvent::Queue("later".into())));
    assert_eq!((s.sent().len(), s.draft(cx)), (1, String::new()));

    // Queued ones show above the composer.
    let queued = QueuedPrompt {
        id: 7,
        pane: PaneId(1),
        text: "later".into(),
        trigger: PromptTrigger::Done,
        created_at_ms: 0,
    };
    s.view.update(cx, |v, cx| v.set_queued(vec![queued], cx));
    cx.run_until_parked();
    assert!(shows("chat-queued:7", cx));
    cx.simulate_keystrokes("escape");
    assert_eq!(*s.api.interrupts.borrow(), 1);
}

#[gpui::test]
fn only_deliberate_keys_answer_an_approval(cx: &mut TestAppContext) {
    let (s, cx) = open(
        vec![user(1, "go")],
        asking(vec![approval(), approval()]),
        false,
        cx,
    );
    assert!(shows("chat-ask", cx) && !shows("chat-working", cx));
    // ↩ is the composer's, with text or without.
    cx.simulate_keystrokes("enter");
    cx.simulate_input("and then");
    cx.simulate_keystrokes("enter");
    assert_eq!(
        (s.answered(), s.sent()),
        (vec![], vec!["and then".to_owned()])
    );
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
    assert_eq!(s.answered(), [allow(false, None)]);
    // The second one just appeared: keys meant for the first don't count.
    assert!(shows("chat-ask", cx));
    cx.simulate_keystrokes("cmd-enter escape");
    assert_eq!(s.answered().len(), 1);
    assert_eq!(*s.api.interrupts.borrow(), 0);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(s.answered()[1], deny(""));
    let ids: Vec<String> = s
        .api
        .answered
        .borrow()
        .iter()
        .map(|(i, _)| i.clone())
        .collect();
    assert_eq!(ids, ["a0", "a1"]);
    assert!(
        !shows("chat-ask", cx),
        "both are answered before the state says so"
    );
}

#[gpui::test]
fn an_approval_is_allowed_for_good_or_denied_with_words(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), asking(vec![approval(), approval()]), false, cx);
    click("chat-always", cx);
    assert_eq!(s.answered(), [allow(true, None)]);
    click("chat-deny-note", cx);
    cx.simulate_input("use fd");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(s.answered()[1], deny("use fd"));
    assert!(s.sent().is_empty());
    // The keyboard is back in the composer.
    cx.simulate_input("x");
    assert_eq!(s.draft(cx), "x");
}

#[gpui::test]
fn a_long_change_is_asked_about_in_part_and_shown_whole(cx: &mut TestAppContext) {
    let ask = ChatAskKind::Approval {
        tool: "Write".into(),
        detail: ChatToolDetail::Write {
            path: "/w/a.txt".into(),
            content: ChatText {
                text: "x\n".repeat(1000),
                clipped: 0,
            },
        },
        reason: None,
        always: None,
    };
    let (s, cx) = open(Vec::new(), asking(vec![ask]), false, cx);
    assert!(!shows("chat-always", cx));
    s.view.update(cx, |v, cx| {
        assert!(v.ask.as_ref().unwrap().hidden_lines() > 0);
        v.show_whole_ask(cx);
        assert_eq!(v.ask.as_ref().unwrap().hidden_lines(), 0);
    });
    cx.run_until_parked();
    assert!(!shows("chat-ask-all", cx));
}

#[gpui::test]
fn an_answer_that_fails_can_be_given_again(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), asking(vec![approval()]), false, cx);
    *s.api.fail.borrow_mut() = Some(CmdError::new("io", "gone"));
    click("chat-allow", cx);
    assert!(s.has(|e| matches!(e, ChatEvent::Error(..))));
    *s.api.fail.borrow_mut() = None;
    click("chat-allow", cx);
    assert_eq!(s.answered().len(), 2);
    assert!(!shows("chat-ask", cx));
}

#[gpui::test]
fn questions_take_options_and_own_words(cx: &mut TestAppContext) {
    let ask = ChatAskKind::Question(vec![question(false), question(true)]);
    let (s, cx) = open(Vec::new(), asking(vec![ask]), false, cx);
    click("chat-option:0:0", cx);
    click("chat-option:0:1", cx);
    // Not while a question has no answer.
    click("chat-answer", cx);
    cx.simulate_keystrokes("cmd-enter");
    assert!(s.answered().is_empty());
    click("chat-option:1:0", cx);
    click("chat-own:1", cx);
    cx.simulate_input("Three");
    cx.run_until_parked();
    click("chat-answer", cx);
    assert_eq!(
        s.answered(),
        [ChatAnswer::Answers(vec![
            vec!["Two".into()],
            vec!["One".into(), "Three".into()]
        ])]
    );
}

#[gpui::test]
fn own_words_replace_a_single_choice(cx: &mut TestAppContext) {
    let ask = ChatAskKind::Question(vec![question(false)]);
    let (s, cx) = open(Vec::new(), asking(vec![ask]), false, cx);
    click("chat-option:0:0", cx);
    click("chat-own:0", cx);
    cx.simulate_input("Neither");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        s.answered(),
        [ChatAnswer::Answers(vec![vec!["Neither".into()]])]
    );
}

#[gpui::test]
fn a_plan_is_approved_with_how_to_go_on(cx: &mut TestAppContext) {
    let plan = || ChatAskKind::Plan { plan: "# P".into() };
    let (s, cx) = open(Vec::new(), asking(vec![plan(), plan(), plan()]), false, cx);
    click("chat-plan-edits", cx);
    click("chat-plan-ask", cx);
    click("chat-deny", cx);
    assert_eq!(
        s.answered(),
        [
            allow(false, Some("acceptEdits")),
            allow(false, Some("default")),
            deny("")
        ]
    );
}

#[gpui::test]
fn a_read_only_chat_has_no_modes_and_approves_no_plan(cx: &mut TestAppContext) {
    let state = ChatState {
        read_only: true,
        ..asking(vec![ChatAskKind::Plan { plan: "P".into() }])
    };
    let (s, cx) = open(Vec::new(), state, false, cx);
    assert!(shows("chat-read-only", cx) && !shows("chat-mode", cx));
    assert!(!shows("chat-plan-ask", cx) && !shows("chat-plan-edits", cx));
    cx.simulate_keystrokes("cmd-enter");
    assert!(s.answered().is_empty());
    click("chat-deny", cx);
    assert_eq!(s.answered(), [deny("")]);
}

#[gpui::test]
fn the_model_and_the_mode_are_picked_from_the_catalog(cx: &mut TestAppContext) {
    let (s, cx) = open(vec![says(1, "hi")], ChatState::default(), false, cx);
    click("chat-model", cx);
    click("chat-model:1", cx);
    click("chat-mode", cx);
    click("chat-mode:1", cx);
    assert_eq!(
        *s.api.options.borrow(),
        [
            ChatSetting::Model("haiku".into()),
            ChatSetting::Mode("acceptEdits".into())
        ]
    );
    assert!(s.has(|e| *e == ChatEvent::ModePicked("acceptEdits".into())));
}

#[gpui::test]
fn a_chat_open_in_a_terminal_takes_no_messages(cx: &mut TestAppContext) {
    let state = ChatState {
        terminal: Some(PaneId(9)),
        ..ChatState::default()
    };
    let (s, cx) = open(vec![says(1, "hi")], state, false, cx);
    assert!(shows("chat-in-terminal", cx) && !shows("chat-composer", cx));
    click("chat-go-terminal", cx);
    assert!(s.has(|e| *e == ChatEvent::OpenTerminalPane(PaneId(9))));
    // It comes back when the terminal ends.
    s.state(11, ChatState::default(), cx);
    assert!(shows("chat-composer", cx));
}

#[gpui::test]
fn files_and_commands_complete(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    *s.api.files.borrow_mut() = vec!["src/main.rs".into(), "docs/a.md".into()];
    cx.simulate_input("see @main");
    cx.run_until_parked();
    assert!(shows("chat-completion:0", cx));
    cx.simulate_keystrokes("enter");
    assert_eq!(
        (s.draft(cx), s.sent()),
        ("see @src/main.rs ".into(), vec![])
    );
    s.view.update_in(cx, |v, w, cx| v.set_draft("", w, cx));
    cx.simulate_input("/com");
    cx.simulate_keystrokes("tab");
    assert_eq!(s.draft(cx), "/compact ");
    // A click does it too.
    s.view.update_in(cx, |v, w, cx| v.set_draft("", w, cx));
    cx.simulate_input("@a.md");
    cx.run_until_parked();
    click("chat-completion:0", cx);
    assert_eq!(s.draft(cx), "@docs/a.md ");
    // Closed with esc: ↩ sends.
    s.view.update_in(cx, |v, w, cx| v.set_draft("", w, cx));
    cx.simulate_input("/com");
    cx.simulate_keystrokes("escape enter");
    assert_eq!(s.sent(), ["/com"]);
}

#[gpui::test]
fn drafts_are_the_owners_to_keep(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    s.view.update_in(cx, |v, w, cx| v.set_draft("kept", w, cx));
    cx.run_until_parked();
    assert!(!s.has(|e| *e == ChatEvent::DraftChanged));
    cx.simulate_input("!");
    assert_eq!(s.draft(cx), "kept!");
}

#[gpui::test]
fn offline_it_shows_what_it_has_and_sends_nothing(cx: &mut TestAppContext) {
    let (s, cx) = open(vec![says(1, "hi")], asking(vec![approval()]), false, cx);
    s.view.update(cx, |v, cx| v.set_host_connected(false, cx));
    cx.run_until_parked();
    assert!(shows("chat-offline", cx));
    cx.simulate_input("x");
    cx.simulate_keystrokes("enter cmd-enter");
    click("chat-allow", cx);
    assert_eq!(
        (s.sent(), s.answered(), s.draft(cx)),
        (vec![], vec![], "x".into())
    );
}

#[gpui::test]
fn a_chat_that_cannot_be_read_says_so(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
    });
    let api = Rc::new(FakeChat::default());
    let a = api.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| ChatView::new(a, "h".into(), info(), window, cx));
        Root::new(view, window, cx)
    });
    cx.run_until_parked();
    assert!(shows("chat-loading", cx));
    api.push(Err(CmdError::new("notFound", "no such chat")));
    cx.run_until_parked();
    assert!(shows("chat-failed", cx));
}

#[gpui::test]
fn after_a_click_beside_the_fields_the_keyboard_still_works(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), asking(vec![approval()]), false, cx);
    let ground = |cx: &mut VisualTestContext| {
        s.view
            .update_in(cx, |v, w, cx| w.focus(&v.ground.clone(), cx));
        cx.run_until_parked();
    };
    ground(cx);
    cx.simulate_keystrokes("h i");
    assert_eq!(s.draft(cx), "hi");
    ground(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
    assert_eq!(s.answered(), [allow(false, None)]);
}

#[gpui::test]
fn a_long_always_is_written_out(cx: &mut TestAppContext) {
    let ask = |always: &str| {
        let mut a = approval();
        if let ChatAskKind::Approval { always: w, .. } = &mut a {
            *w = Some(always.into());
        }
        asking(vec![a])
    };
    let long = "`touch a.txt` in this checkout; access to /some/where/deep/down in this chat";
    let (_, cx) = open(Vec::new(), ask(long), false, cx);
    assert!(shows("chat-always", cx) && shows("chat-always-what", cx));
    let (_, cx) = open(Vec::new(), ask("`ls` in this checkout"), false, cx);
    assert!(shows("chat-always", cx) && !shows("chat-always-what", cx));
}

/// ⌘V of a screenshot.
fn paste_image(s: &Seen, cx: &mut VisualTestContext) {
    let png = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        crate::views::pictures::png(800, 400),
    );
    cx.write_to_clipboard(ClipboardItem::new_image(&png));
    let input = s.view.read_with(cx, |v, _| v.input.clone());
    cx.update(|window, cx| {
        let focus = input.focus_handle(cx);
        window.focus(&focus, cx);
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    cx.run_until_parked();
}

fn typed(s: &Seen, cx: &mut VisualTestContext) -> String {
    s.view
        .read_with(cx, |v, cx| v.input.read(cx).value().to_string())
}

#[gpui::test]
fn a_pasted_image_is_where_it_was_pasted(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    s.view
        .update(cx, |v, cx| v.attach_files(&["/a/b.txt".into()], cx));
    cx.simulate_input("make");
    paste_image(&s, cx);
    cx.simulate_input("look like");
    paste_image(&s, cx);
    assert_eq!(typed(&s, cx), "make [Image #1] look like [Image #2] ");
    assert!(shows("pasted-image:1", cx) && shows("pasted-image:2", cx));
    assert_eq!(s.draft(cx), "make look like ", "kept without them");

    // One key takes an image out, and undo brings it back.
    cx.simulate_keystrokes("backspace backspace");
    assert_eq!(typed(&s, cx), "make [Image #1] look like ");
    assert!(!shows("pasted-image:2", cx));
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(gpui_component::input::Undo), cx);
    });
    cx.run_until_parked();
    assert!(shows("pasted-image:2", cx));

    // What fails comes back with its images, before what came since.
    *s.api.fail.borrow_mut() = Some(CmdError::new("io", "gone"));
    cx.simulate_keystrokes("enter");
    paste_image(&s, cx);
    cx.run_until_parked();
    let back = typed(&s, cx);
    assert!(
        back.starts_with("make [Image #1] look like [Image #2]"),
        "{back}"
    );
    assert!(shows("pasted-image:1", cx) && shows("pasted-image:2", cx));

    *s.api.fail.borrow_mut() = None;
    s.view.update_in(cx, |v, window, cx| {
        v.set_draft("[Image #2] not [Image #1]", window, cx)
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let sent = s.api.sent.borrow().last().unwrap().clone();
    assert_eq!(sent.text, "[Image #1] not [Image #2]", "as they come");
    assert_eq!(sent.files.len(), 3);
    assert!(sent.files[0].starts_with("/up/clipboard-"));
    assert_eq!(sent.files[2], "/up/b.txt");
}

#[gpui::test]
fn a_message_shows_its_images_in_its_text(cx: &mut TestAppContext) {
    let (s, cx) = open(Vec::new(), ChatState::default(), false, cx);
    let png = crate::views::pictures::png(800, 400);
    s.api.contents.borrow_mut().insert("/up/a.png".into(), png);
    let message = |id, text: &str, file: &str| {
        ChatChange::Item(item(
            id,
            ChatBody::User {
                input: ChatInput {
                    text: text.into(),
                    files: vec![file.into()],
                },
                state: ChatDelivery::Delivered,
            },
        ))
    };
    s.push(
        11,
        vec![
            message(1, "above [Image #1] below", "/up/a.png"),
            message(2, "[Image #1]", "/up/gone.png"),
        ],
        cx,
    );
    let image = cx.debug_bounds("chat-image:a.png").unwrap();
    assert_eq!(image.size, size(px(360.), px(180.)));
    let gone = cx.debug_bounds("chat-image:gone.png").unwrap();
    assert!(gone.size.height < px(30.), "its name");
    assert!(gone.origin.y > image.bottom(), "the row is as high as it");
    assert_eq!(s.api.file_reads.borrow().len(), 2, "asked for once");
    let link = |up: bool, cx: &mut VisualTestContext| {
        s.view.update(cx, |v, cx| {
            v.set_host_connected(up, cx);
            cx.notify();
        });
        cx.run_until_parked();
    };
    link(true, cx);
    assert_eq!(s.api.file_reads.borrow().len(), 2, "nothing came back");
    link(false, cx);
    link(true, cx);
    assert_eq!(s.api.file_reads.borrow().len(), 3, "the one that failed");
    cx.simulate_click(image.center(), Modifiers::default());
    assert!(s.has(|e| matches!(e, ChatEvent::OpenFile { path, .. } if path == "/up/a.png")));
}

#[gpui::test]
fn the_working_line_moves_without_drawing_the_conversation(cx: &mut TestAppContext) {
    let (s, cx) = open(vec![says(1, "On it")], working(), false, cx);
    assert!(shows("chat-working", cx));
    // What opening the window left for the next frame.
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let drawn = |cx: &mut VisualTestContext| s.view.read_with(cx, |v, _| v.frame);
    let before = drawn(cx);
    // Less than the second after which the time is drawn again.
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(100));
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
        cx.run_until_parked();
    }
    assert_eq!(drawn(cx), before);
}
