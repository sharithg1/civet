//! Lines of the protocol through the parser into the log. The lines are
//! written by hand after what claude 2.1.358 sends.

use civet_proto::{ChatOption, MAX_CHAT_TEXT_BYTES};
use serde_json::{Value, json};

use super::*;

struct Rig {
    c: Conversation,
    now: u64,
}

fn input(text: &str) -> ChatInput {
    ChatInput {
        text: text.into(),
        files: vec![],
    }
}

impl Rig {
    fn new() -> Self {
        Self::with(ChatState::default())
    }

    fn with(state: ChatState) -> Self {
        Self {
            c: Conversation::new(1, state, ChatCatalog::default(), false, AgentStatus::Idle),
            now: 1000,
        }
    }

    fn say(&mut self, text: &str) -> Vec<Effect> {
        self.now += 1;
        self.c.prompt(self.now, &format!("u-{text}"), input(text))
    }

    fn line(&mut self, v: Value) -> Vec<Effect> {
        self.raw(&v.to_string())
    }

    fn raw(&mut self, line: &str) -> Vec<Effect> {
        self.now += 10;
        let events = claude::parse(line);
        events
            .into_iter()
            .flat_map(|e| self.c.apply(self.now, e))
            .collect()
    }

    fn init(&mut self) -> Vec<Effect> {
        self.line(
            json!({"type": "system", "subtype": "init", "session_id": "s1",
            "model": "claude-x-1", "permissionMode": "default", "claude_code_version": "9.9"}),
        )
    }

    fn stream(&mut self, parent: Option<&str>, event: Value) {
        self.line(json!({"type": "stream_event", "parent_tool_use_id": parent, "event": event}));
    }

    fn start(&mut self, index: u64, block: Value) {
        self.stream(
            None,
            json!({"type": "content_block_start", "index": index, "content_block": block}),
        );
    }

    fn delta(&mut self, index: u64, delta: Value) {
        self.stream(
            None,
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
        );
    }

    fn block(&mut self, block: Value) {
        self.line(json!({"type": "assistant", "message": {"id": "m1", "content": [block]}}));
    }

    fn call(&mut self, id: &str, name: &str, input: Value) {
        self.block(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
    }

    fn done(&mut self, id: &str, output: &str) -> Vec<Effect> {
        self.line(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": output}]}}))
    }

    fn ask(&mut self, id: &str, call: &str, name: &str, input: Value) -> Vec<Effect> {
        self.line(
            json!({"type": "control_request", "request_id": id, "request": {
            "subtype": "can_use_tool", "tool_name": name, "tool_use_id": call, "input": input,
            "permission_suggestions": [
                {"type": "setMode", "mode": "acceptEdits", "destination": "session"}]}}),
        )
    }

    fn result(&mut self, text: &str) -> Vec<Effect> {
        self.line(
            json!({"type": "result", "subtype": "success", "is_error": false,
            "duration_ms": 700, "total_cost_usd": 0.25, "result": text}),
        )
    }

    /// Items in short.
    fn log(&self) -> Vec<String> {
        self.c
            .log
            .items()
            .map(|i| {
                let s = match &i.body {
                    ChatBody::User { input, state } => format!("user {} {state:?}", input.text),
                    ChatBody::Text { text, streaming } => {
                        format!("text {text}{}", if *streaming { "…" } else { "" })
                    }
                    ChatBody::Thinking {
                        text, streaming, ..
                    } => format!("think {text}{}", if *streaming { "…" } else { "" }),
                    ChatBody::Tool(t) => {
                        let out = t.output.as_ref().map_or("-", |o| &o.text);
                        format!("{} {:?} {out}", t.name, t.state)
                    }
                    ChatBody::Notice(n) => format!("{:?}: {}", n.kind, n.text),
                    ChatBody::TurnEnd { outcome, .. } => format!("end {outcome:?}"),
                };
                match &i.parent {
                    Some(p) => format!("{p}> {s}"),
                    None => s,
                }
            })
            .collect()
    }

    fn state(&self) -> &ChatState {
        self.c.log.state()
    }
}

fn status(effects: &[Effect]) -> Option<(AgentStatus, Option<&str>)> {
    effects.iter().rev().find_map(|e| match e {
        Effect::Status(s, m) => Some((*s, m.as_deref())),
        _ => None,
    })
}

fn sent(effects: &[Effect]) -> Vec<Value> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send(l) => serde_json::from_str(l).ok(),
            _ => None,
        })
        .collect()
}

#[test]
fn a_turn_streams_without_doubling() {
    let mut r = Rig::new();
    assert_eq!(
        status(&r.say("hi\nthere")),
        Some((AgentStatus::Running, Some("hi\nthere")))
    );
    assert!(r.init().is_empty());
    r.start(0, json!({"type": "thinking", "thinking": ""}));
    r.delta(0, json!({"type": "thinking_delta", "thinking": "Hm"}));
    assert_eq!(r.log(), ["user hi\nthere Delivered", "think Hm…"]);
    r.line(
        json!({"type": "assistant", "thinking_duration_ms": 40, "message": {"content": [
        {"type": "thinking", "thinking": "Hmm"}]}}),
    );
    r.stream(None, json!({"type": "content_block_stop", "index": 0}));
    r.start(1, json!({"type": "text", "text": ""}));
    r.delta(1, json!({"type": "text_delta", "text": "Hel"}));
    r.delta(1, json!({"type": "text_delta", "text": "lo"}));
    r.block(json!({"type": "text", "text": "Hello"}));
    r.start(2, json!({"type": "tool_use", "id": "t1", "name": "Bash"}));
    r.delta(
        2,
        json!({"type": "input_json_delta", "partial_json": "{\"com"}),
    );
    assert_eq!(r.log()[3], "Bash Preparing -");
    r.call("t1", "Bash", json!({"command": "ls"}));
    assert_eq!(r.log()[3], "Bash Running -");
    r.done("t1", "a.txt\n<system-reminder>psst</system-reminder>");
    r.start(0, json!({"type": "text", "text": ""}));
    r.block(json!({"type": "text", "text": "All done."}));
    let e = r.result("All done.");
    assert_eq!(status(&e), Some((AgentStatus::Done, Some("All done."))));
    assert_eq!(sent(&e)[0]["request"]["subtype"], "get_context_usage");
    assert_eq!(
        r.log(),
        [
            "user hi\nthere Delivered",
            "think Hmm",
            "text Hello",
            "Bash Done a.txt",
            "text All done.",
            "end Completed",
        ]
    );
    let s = r.state();
    assert_eq!((s.cost_micros, s.turn_started_ms), (250_000, None));
    assert_eq!(s.session.as_deref(), Some("s1"));
}

#[test]
fn junk_changes_nothing() {
    let mut r = Rig::new();
    r.say("x");
    let before = r.c.log.rev();
    for l in [
        "",
        "not json",
        "[1,2]",
        "null",
        "{\"type\":3}",
        "{\"type\":\"brand_new\",\"x\":1}",
        "{\"type\":\"system\",\"subtype\":\"brand_new\"}",
        "{\"type\":\"system\",\"subtype\":\"thinking_tokens\"}",
        "{\"type\":\"system\",\"subtype\":\"status\",\"status\":\"requesting\"}",
        "{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_start\"}}",
        "{\"type\":\"stream_event\",\"event\":7}",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"new\"}, 4]}}",
        "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\"}]}}",
        "{\"type\":\"control_response\",\"response\":{\"request_id\":\"nope\"}}",
        "{\"type\":\"rate_limit_event\"}",
        "{\"type\":\"command_lifecycle\",\"state\":\"started\",\"command_uuid\":\"?\"}",
    ] {
        assert!(r.raw(l).is_empty(), "{l}");
        assert_eq!(r.c.log.rev(), before, "{l}");
    }
    let e = r.line(json!({"type": "control_request", "request_id": "h1",
        "request": {"subtype": "brand_new"}}));
    assert_eq!(sent(&e)[0]["response"]["subtype"], "error");
}

#[test]
fn a_retried_message_starts_over() {
    let mut r = Rig::new();
    r.say("x");
    r.start(0, json!({"type": "text"}));
    r.delta(0, json!({"type": "text_delta", "text": "half"}));
    r.start(0, json!({"type": "text"}));
    r.delta(0, json!({"type": "text_delta", "text": "whole"}));
    r.block(json!({"type": "text", "text": "whole"}));
    assert_eq!(r.log(), ["user x Delivered", "text whole"]);
}

#[test]
fn approvals() {
    let mut r = Rig::new();
    r.say("x");
    r.call("t1", "Write", json!({"file_path": "/a", "content": "1"}));
    let e = r.ask(
        "a1",
        "t1",
        "Write",
        json!({"file_path": "/a", "content": "1"}),
    );
    assert_eq!(
        status(&e),
        Some((AgentStatus::NeedsInput, Some("Write /a")))
    );
    assert_eq!(r.log()[1], "Write Asking -");
    assert_eq!(r.state().pending.len(), 1);
    assert!(matches!(&r.state().pending[0].kind,
        ChatAskKind::Approval { always: Some(a), .. } if a == "file edits in this chat"));
    let allow = |always| ChatAnswer::Allow { always, mode: None };
    assert_eq!(r.c.answer(1, "nope", &allow(false)), Err(AnswerError::Gone));
    assert!(matches!(
        r.c.answer(1, "a1", &ChatAnswer::Answers(vec![])),
        Err(AnswerError::Invalid(_))
    ));
    let e = r.c.answer(1, "a1", &allow(true)).unwrap();
    let a = &sent(&e)[0]["response"]["response"];
    assert_eq!(a["behavior"], "allow");
    assert_eq!(a["updatedInput"]["content"], "1");
    assert_eq!(a["updatedPermissions"][0]["mode"], "acceptEdits");
    assert_eq!(status(&e).unwrap().0, AgentStatus::Running);
    assert!(r.state().pending.is_empty());
    assert_eq!(r.c.answer(1, "a1", &allow(true)), Err(AnswerError::Gone));
    r.done("t1", "ok");

    // Refused, with words.
    r.call("t2", "Bash", json!({"command": "rm x"}));
    r.ask("a2", "t2", "Bash", json!({"command": "rm x"}));
    let deny = ChatAnswer::Deny {
        message: "keep it".into(),
    };
    let e = r.c.answer(1, "a2", &deny).unwrap();
    assert_eq!(
        sent(&e)[0]["response"]["response"]["message"],
        "The user refused this call and gave this instruction to follow instead:\nkeep it"
    );
    r.line(
        json!({"type": "user", "message": {"content": [{"type": "tool_result",
        "tool_use_id": "t2", "is_error": true, "content": "keep it"}]}}),
    );
    assert_eq!(r.log()[2], "Bash Denied keep it");

    // Taken back by the agent.
    r.call("t3", "Bash", json!({"command": "ls"}));
    r.ask("a3", "t3", "Bash", json!({"command": "ls"}));
    let e = r.line(json!({"type": "control_cancel_request", "request_id": "a3"}));
    assert_eq!(status(&e).unwrap().0, AgentStatus::Running);
    assert!(r.state().pending.is_empty());
}

#[test]
fn questions_and_plans() {
    let mut r = Rig::new();
    r.say("x");
    let q = json!({"questions": [{"question": "Colour?", "header": "Colour", "multiSelect": true,
        "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}]}]});
    r.call("q1", "AskUserQuestion", q.clone());
    let e = r.ask("a1", "q1", "AskUserQuestion", q);
    assert_eq!(status(&e).unwrap().1, Some("Colour?"));
    let answers = ChatAnswer::Answers(vec![vec!["Red".into(), "Blue".into()]]);
    let e = r.c.answer(1, "a1", &answers).unwrap();
    assert_eq!(
        sent(&e)[0]["response"]["response"]["updatedInput"]["answers"]["Colour?"],
        "Red, Blue"
    );
    r.done("q1", "answered");

    let plan = json!({"plan": "# Do it"});
    r.call("p1", "ExitPlanMode", plan.clone());
    r.ask("a2", "p1", "ExitPlanMode", plan.clone());
    let to = |mode: &str| ChatAnswer::Allow {
        always: false,
        mode: Some(mode.into()),
    };
    assert!(matches!(
        r.c.answer(1, "a2", &to("yolo")),
        Err(AnswerError::Invalid(_))
    ));
    let e = r.c.answer(1, "a2", &to("acceptEdits")).unwrap();
    assert_eq!(sent(&e).len(), 1);
    // The mode follows once the call is through: Claude sets its own first.
    let e = r.done("p1", "approved");
    assert_eq!(sent(&e)[0]["request"]["mode"], "acceptEdits");
}

#[test]
fn read_only_chats_change_nothing() {
    let mut r = Rig::with(ChatState {
        read_only: true,
        ..ChatState::default()
    });
    assert_eq!(r.c.log.catalog().modes.len(), 1);
    r.say("x");
    // The mode goes back to planning.
    assert_eq!(sent(&r.init())[0]["request"]["mode"], "plan");
    r.call("t1", "Edit", json!({"file_path": "/a"}));
    let e = r.ask("a1", "t1", "Edit", json!({"file_path": "/a"}));
    assert_eq!(sent(&e)[0]["response"]["response"]["behavior"], "deny");
    assert!(r.state().pending.is_empty() && status(&e).is_none());
    r.done("t1", "no");
    assert_eq!(r.log()[1], "Edit Denied no");
    r.ask("a2", "p1", "ExitPlanMode", json!({"plan": "p"}));
    let allow = |always| ChatAnswer::Allow { always, mode: None };
    assert!(matches!(
        r.c.answer(1, "a2", &allow(false)),
        Err(AnswerError::Invalid(_))
    ));
    // A command may be allowed, once.
    r.ask("a3", "t3", "Bash", json!({"command": "ls"}));
    assert!(r.c.answer(1, "a3", &allow(true)).is_err());
    assert!(r.c.answer(1, "a3", &allow(false)).is_ok());
}

#[test]
fn steering() {
    let mut r = Rig::new();
    r.say("one");
    r.init();
    assert!(r.say("two").is_empty());
    r.say("three");
    assert_eq!(r.log()[1], "user two Waiting");
    r.line(json!({"type": "command_lifecycle", "command_uuid": "u-two", "state": "queued"}));
    assert_eq!(r.log()[1], "user two Waiting");
    r.line(json!({"type": "command_lifecycle", "command_uuid": "u-two", "state": "started"}));
    assert_eq!(r.log()[1], "user two Delivered");
    // The turn ends before it took the other: another begins.
    let e = r.result("ok");
    assert_eq!(status(&e), Some((AgentStatus::Running, Some("three"))));
    assert_eq!(r.log()[2], "user three Waiting");
    r.init();
    assert_eq!(r.log()[2], "user three Delivered");
    assert_eq!(
        status(&r.result("fine")).unwrap(),
        (AgentStatus::Done, Some("fine"))
    );
    // Claude goes on by itself when background work ends.
    assert_eq!(status(&r.init()), Some((AgentStatus::Running, None)));
    assert!(r.c.in_turn());
}

#[test]
fn interrupting() {
    let mut r = Rig::new();
    assert!(r.c.interrupt(1).is_none());
    r.say("x");
    r.init();
    r.call("t1", "Bash", json!({"command": "sleep"}));
    r.start(1, json!({"type": "text"}));
    r.delta(1, json!({"type": "text_delta", "text": "par"}));
    assert!(r.c.interrupt(5).is_some());
    assert_eq!(r.c.interrupted_ms(), Some(5));
    let e = r.line(
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
        "terminal_reason": "aborted_streaming", "errors": ["whatever"]}),
    );
    assert_eq!(status(&e).unwrap().0, AgentStatus::Idle);
    assert_eq!(
        r.log()[1..],
        ["Bash Interrupted -", "text par", "end Interrupted"]
    );
}

#[test]
fn failures_are_said_once() {
    let mut r = Rig::new();
    r.say("x");
    r.init();
    r.line(json!({"type": "assistant", "error": "authentication_failed",
        "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "Please log in"}]}}));
    let e = r.line(
        json!({"type": "result", "subtype": "success", "is_error": true,
        "result": "Please log in"}),
    );
    assert_eq!(status(&e).unwrap().0, AgentStatus::Failed);
    let log = r.log();
    assert!(log[1].starts_with("SignedOut: "), "{log:?}");
    assert_eq!(log[2..], ["end Failed"]);

    let mut r = Rig::new();
    r.say("x");
    let e = r.line(
        json!({"type": "result", "subtype": "error_during_execution",
        "is_error": true, "errors": ["No conversation found"],
        "startup_failure_reason": "resume_target_not_found"}),
    );
    assert!(e.contains(&Effect::SessionLost));
    assert_eq!(r.log()[0], "user x Lost");
    assert!(r.log()[1].starts_with("Error: Claude no longer has"));

    // The process dies.
    let mut r = Rig::new();
    r.say("x");
    r.init();
    r.say("y");
    r.ask("a1", "t1", "Bash", json!({"command": "ls"}));
    let e = r.c.exited(9, Some("boom".into()));
    assert_eq!(status(&e), Some((AgentStatus::Failed, Some("boom"))));
    assert_eq!(
        r.log(),
        [
            "user x Delivered",
            "user y Lost",
            "Error: boom",
            "end Failed"
        ]
    );
    assert!(r.state().pending.is_empty());
}

#[test]
fn subagents_keep_their_place() {
    let mut r = Rig::new();
    r.say("x");
    r.call("t1", "Task", json!({"description": "look", "prompt": "p"}));
    r.start(0, json!({"type": "text"}));
    r.delta(0, json!({"type": "text_delta", "text": "main"}));
    // Its blocks don't mix with the main ones.
    r.stream(
        Some("t1"),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}}),
    );
    r.stream(
        Some("t1"),
        json!({"type": "content_block_delta", "index": 0, "delta": {"text": "sub"}}),
    );
    r.line(
        json!({"type": "user", "parent_tool_use_id": "t1", "message": {"content": [
        {"type": "text", "text": "its instructions"}]}}),
    );
    r.line(json!({"type": "assistant", "parent_tool_use_id": "t1",
        "message": {"content": [{"type": "text", "text": "sub!"}]}}));
    r.block(json!({"type": "text", "text": "main!"}));
    r.done("t1", "report");
    assert_eq!(
        r.log()[1..],
        ["Task Done report", "text main!", "t1> text sub!"]
    );
    // What the agent itself said last, not a subagent.
    assert_eq!(status(&r.result("")).unwrap().1, Some("main!"));
}

#[test]
fn todos() {
    let mut r = Rig::new();
    r.say("x");
    for (call, id) in [("c1", 1), ("c2", 2)] {
        r.call(call, "TaskCreate", json!({"subject": call}));
        r.line(
            json!({"type": "user", "tool_use_result": {"task": {"id": id.to_string()}},
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": call, "content": "ok"}]}}),
        );
    }
    r.call(
        "u1",
        "TaskUpdate",
        json!({"taskId": "2", "status": "in_progress"}),
    );
    let states: Vec<_> = r
        .state()
        .todos
        .iter()
        .map(|t| (t.text.as_str(), t.state))
        .collect();
    assert_eq!(
        states,
        [
            ("c1", ChatTodoState::Pending),
            ("c2", ChatTodoState::Active)
        ]
    );
    r.call(
        "u2",
        "TaskUpdate",
        json!({"taskId": 1, "status": "deleted"}),
    );
    assert_eq!(r.state().todos.len(), 1);
    r.call(
        "w",
        "TodoWrite",
        json!({"todos": [{"content": "z", "status": "completed"}]}),
    );
    assert_eq!(r.state().todos[0].text, "z");
}

#[test]
fn settings_limits_and_the_rest() {
    let mut r = Rig::new();
    let model = |value: &str, full: &str, auto: bool| {
        json!({"value": value, "displayName": value, "resolvedModel": full,
            "supportsAutoMode": auto})
    };
    r.line(
        json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "init", "response": {
            "models": [model("default", "claude-x-1", true), model("big", "claude-x-1", true),
                model("small", "claude-s-1", false)],
            "commands": [{"name": "compact", "description": "d", "argumentHint": "[how]"}],
            "account": {"email": "secret", "subscriptionType": "Claude Pro"}}}}),
    );
    let cat = r.c.log.catalog().clone();
    assert_eq!(cat.plan.as_deref(), Some("Claude Pro"));
    assert_eq!(cat.commands[0].hint, "[how]");
    let has_auto = |c: &Conversation| {
        c.log
            .catalog()
            .modes
            .iter()
            .any(|m: &ChatOption| m.value == "auto")
    };
    assert!(has_auto(&r.c));
    assert_eq!(r.state().process, ChatProcess::Ready);
    r.say("x");
    r.init();
    assert_eq!(r.state().model.as_deref(), Some("default"));
    // The choice stays the choice when the agent names what it stands for.
    r.c.choose_model("big".into());
    r.init();
    assert_eq!(r.state().model.as_deref(), Some("big"));
    r.line(
        json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "model", "response": {"model": "claude-s-1"}}}),
    );
    assert_eq!(r.state().model.as_deref(), Some("small"));
    assert!(!has_auto(&r.c));

    let limit = |status: &str| {
        json!({"type": "rate_limit_event", "rate_limit_info": {"status": status,
            "rateLimitType": "five_hour", "unifiedWindows": {
                "five_hour": {"utilization": 0.914, "resetsAt": 100, "status": status}}}})
    };
    r.line(limit("allowed"));
    assert_eq!(r.log().len(), 1);
    r.line(limit("allowed_warning"));
    r.line(limit("allowed_warning"));
    assert_eq!(
        r.log()[1..],
        ["RateLimit: The usage limit for 5 hours is near."]
    );
    let l = &r.state().limits[0];
    assert_eq!(
        (l.used_percent, l.resets_at_ms, l.reached),
        (91, Some(100_000), false)
    );

    r.line(json!({"type": "system", "subtype": "status", "status": "compacting"}));
    assert_eq!(r.state().activity.as_deref(), Some("Compacting"));
    r.line(json!({"type": "system", "subtype": "status", "status": null}));
    assert_eq!(r.state().activity, None);
    r.line(json!({"type": "system", "subtype": "compact_boundary",
        "compact_metadata": {"pre_tokens": 41_200, "post_tokens": 3000}}));
    r.line(json!({"type": "user", "isSynthetic": true, "message": {"content": "Summary: …"}}));
    r.line(json!({"type": "user", "message": {
        "content": "<local-command-stdout>Compacted </local-command-stdout>"}}));
    r.line(json!({"type": "user", "message": {
        "content": "<local-command-stdout>\u{1b}[1mfine\u{1b}[0m</local-command-stdout>"}}));
    assert_eq!(
        r.log()[2..],
        [
            "Compacted: Summarized the conversation so far (42k → 3k tokens)",
            "Info: fine"
        ]
    );
    r.line(
        json!({"type": "system", "subtype": "background_tasks_changed", "tasks": [
        {"task_id": "b1", "description": "server", "start_time": 5}]}),
    );
    assert_eq!(r.state().background[0].title, "server");
    r.line(
        json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "context", "response": {"totalTokens": 10, "maxTokens": 100}}}),
    );
    assert_eq!(r.state().context, Some(ChatContext { used: 10, max: 100 }));
    assert_eq!(status(&r.result("")).unwrap().0, AgentStatus::Done);
}

#[test]
fn a_command_that_answers_in_the_result() {
    let mut r = Rig::new();
    r.say("/cost");
    r.result("$1");
    assert_eq!(r.log()[1..], ["text $1", "end Completed"]);
}

#[test]
fn long_texts_are_clipped() {
    let mut r = Rig::new();
    r.say("x");
    let long = "z".repeat(MAX_CHAT_TEXT_BYTES * 2);
    r.block(json!({"type": "text", "text": long}));
    r.call("t1", "Bash", json!({"command": "ls"}));
    r.done("t1", &long);
    for i in r.c.log.items() {
        match &i.body {
            ChatBody::Text { text, .. } => assert!(text.len() <= MAX_CHAT_TEXT_BYTES),
            ChatBody::Tool(t) => assert!(t.output.as_ref().unwrap().clipped > 0),
            _ => {}
        }
    }
}

#[test]
fn a_transcript_becomes_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.jsonl");
    let at = |s: u32| format!("2026-10-28T03:13:{s:02}.000Z");
    let user = |s: u32, content: Value| json!({"type": "user", "timestamp": at(s), "message": {"content": content}});
    let agent = |s: u32, block: Value| json!({"type": "assistant", "timestamp": at(s), "message": {"content": [block]}});
    let lines = [
        json!({"type": "mode", "mode": "normal"}),
        user(1, json!("first")),
        agent(
            2,
            json!({"type": "tool_use", "id": "t1", "name": "Edit", "input":
            {"file_path": "/a", "old_string": "x", "new_string": "y"}}),
        ),
        json!({"type": "user", "timestamp": at(4),
            "toolUseResult": {"structuredPatch": [{"newStart": 7, "lines": ["-x", "+y"]}]},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}}),
        json!({"type": "attachment", "timestamp": at(4), "attachment": {
            "type": "queued_command", "commandMode": "prompt", "prompt": "also"}}),
        agent(5, json!({"type": "text", "text": "Edited."})),
        user(9, json!("second")),
        user(
            10,
            json!([{"type": "text", "text": "[Request interrupted by user]"}]),
        ),
        json!({"type": "system", "subtype": "compact_boundary", "timestamp": at(12),
            "compactMetadata": {"preTokens": 9000, "postTokens": 1000}}),
        user(11, json!("<command-name>/compact</command-name>")),
        user(13, json!("third")),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(&path, text + "{\"half\": ").unwrap();
    let mut r = Rig::new();
    r.say("replaced");
    r.result("");
    let from = Conversation::imported(claude::transcript::read(&path).unwrap());
    assert_eq!(from.first_prompt().as_deref(), Some("first"));
    r.c.adopt(from);
    assert_eq!(
        r.log(),
        [
            "user first Delivered",
            "Edit Done ok",
            "user also Delivered",
            "text Edited.",
            "end Completed",
            "user second Delivered",
            "end Interrupted",
            "Compacted: Summarized the conversation so far (9k → 1k tokens)",
            "user third Delivered",
            "end Interrupted",
        ]
    );
    let items: Vec<_> = r.c.log.items().collect();
    assert!(matches!(
        items[4].body,
        ChatBody::TurnEnd {
            duration_ms: 4000,
            ..
        }
    ));
    assert!(
        matches!(&items[1].body, ChatBody::Tool(ChatTool { detail: ChatToolDetail::Edit { edits, .. }, duration_ms: Some(2000), .. })
        if edits[0].line == Some(7))
    );
}

#[test]
fn a_clear_keeps_only_what_waits() {
    let mut r = Rig::new();
    r.say("first");
    r.init();
    r.call("t1", "Bash", json!({"command": "ls"}));
    r.say("/clear");
    r.say("next");
    r.done("t1", "ok");
    r.result("done");
    r.line(json!({"type": "command_lifecycle", "command_uuid": "u-/clear", "state": "started"}));
    r.line(json!({"type": "conversation_reset", "trigger": "clear"}));
    r.init();
    assert_eq!(
        r.log(),
        ["Info: Started a new conversation", "user next Waiting"]
    );
    r.result("");
    r.init();
    assert!(r.c.in_turn());
    assert_eq!(r.log()[1], "user next Delivered");
    r.result("yes");
    assert_eq!(r.log()[2..], ["text yes", "end Completed"]);
    assert_eq!(r.c.status(), AgentStatus::Done);
}

#[test]
fn titles() {
    assert_eq!(title_from("\n  Fix it \nplease").as_deref(), Some("Fix it"));
    assert_eq!(title_from(" \n"), None);
    assert_eq!(title_from("[Image #1]"), None);
    let t = title_from("[Image #1]\nMatch [Image #2] this");
    assert_eq!(t.as_deref(), Some("Match this"));
    let t = title_from(&"word ".repeat(40)).unwrap();
    assert!(t.chars().count() <= 80 && t.ends_with("word…"), "{t}");
}

#[test]
fn a_restart_closes_what_was_open() {
    let mut r = Rig::new();
    r.say("x");
    r.init();
    r.say("y");
    r.call("t1", "Bash", json!({"command": "ls"}));
    r.ask("a1", "t1", "Bash", json!({"command": "ls"}));
    let items: Vec<_> = r.c.log.items().cloned().collect();
    let mut c = Conversation::new(
        2,
        r.state().clone(),
        ChatCatalog::default(),
        false,
        r.c.status(),
    );
    c.restore(vec![], vec![], items);
    r.c = c;
    assert_eq!(
        r.log(),
        [
            "user x Delivered",
            "user y Lost",
            "Bash Interrupted -",
            "end Interrupted"
        ]
    );
    let s = r.state();
    assert!(s.pending.is_empty() && s.turn_started_ms.is_none());
    assert_eq!(s.session.as_deref(), Some("s1"));
    assert_eq!(r.c.status(), AgentStatus::Idle);
}

#[test]
fn a_subagent_in_the_background_runs_until_it_ends() {
    for told in [true, false] {
        let mut r = Rig::new();
        r.say("go");
        r.init();
        r.line(
            json!({"type": "assistant", "message": {"id": "m", "content": [
            {"type": "tool_use", "id": "t1", "name": "Agent",
             "input": {"description": "Look", "prompt": "p", "subagent_type": "Explore"}}]}}),
        );
        let tasks = |list: Value| json!({"type": "system", "subtype": "background_tasks_changed", "tasks": list});
        r.line(tasks(json!([{"task_id": "a", "description": "Look"}])));
        r.line(
            json!({"type": "user", "tool_use_result": {"isAsync": true, "agentId": "a"},
            "message": {"role": "user", "content": [{"type": "tool_result",
            "tool_use_id": "t1", "content": "Async agent launched successfully."}]}}),
        );
        r.line(json!({"type": "result", "subtype": "success", "result": "started"}));
        let tool = |r: &Rig| {
            r.c.log
                .items()
                .find_map(|i| match &i.body {
                    ChatBody::Tool(t) => Some((t.state, t.output.clone())),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(tool(&r), (ChatToolState::Running, None));
        if told {
            r.line(json!({"type": "system", "subtype": "task_notification",
                "tool_use_id": "t1", "status": "completed"}));
        } else {
            r.line(tasks(json!([])));
        }
        assert_eq!(tool(&r), (ChatToolState::Done, None));
    }
}

#[test]
fn a_background_subagents_ask_outlasts_the_turn() {
    let rig = || {
        let mut r = Rig::new();
        r.say("go");
        r.init();
        r.line(
            json!({"type": "system", "subtype": "background_tasks_changed", "tasks": [
            {"task_id": "a", "description": "Look"}]}),
        );
        r.line(
            json!({"type": "assistant", "parent_tool_use_id": "t1", "message": {"id": "s",
            "content": [{"type": "tool_use", "id": "w", "name": "Write",
                         "input": {"file_path": "/a", "content": "1"}}]}}),
        );
        let input = json!({"file_path": "/a", "content": "1"});
        r.ask("q", "w", "Write", input);
        r
    };
    let allow = ChatAnswer::Allow {
        always: false,
        mode: None,
    };
    // The turn ends: it still waits for the user, and is done after that.
    let mut r = rig();
    assert_eq!(status(&r.result("started")), None);
    assert_eq!(r.c.status(), AgentStatus::NeedsInput);
    assert_eq!(r.state().pending.len(), 1);
    let out = r.c.answer(5000, "q", &allow).unwrap();
    assert_eq!(status(&out), Some((AgentStatus::Done, Some("started"))));

    // One begins meanwhile: the same, then it runs.
    let mut r = rig();
    r.result("started");
    assert_eq!(status(&r.say("more")), None);
    assert_eq!(r.c.status(), AgentStatus::NeedsInput);
    let out = r.c.answer(5000, "q", &allow).unwrap();
    assert_eq!(status(&out), Some((AgentStatus::Running, Some("more"))));

    // What the user stopped is not done once that is answered.
    let mut r = rig();
    r.c.interrupt(4000);
    r.line(
        json!({"type": "result", "subtype": "error_during_execution",
        "is_error": true, "terminal_reason": "aborted_tools"}),
    );
    assert_eq!(r.c.status(), AgentStatus::NeedsInput);
    let out = r.c.answer(5000, "q", &allow).unwrap();
    assert_eq!(status(&out), Some((AgentStatus::Idle, None)));

    // An ask of the turn itself ends with it.
    let mut r = rig();
    r.c.answer(4000, "q", &allow).unwrap();
    r.call("own", "Write", json!({"file_path": "/b", "content": "1"}));
    r.ask(
        "o",
        "own",
        "Write",
        json!({"file_path": "/b", "content": "1"}),
    );
    r.result("");
    assert!(r.state().pending.is_empty());
    assert_eq!(r.c.status(), AgentStatus::Done);
}

#[test]
fn a_subagents_report_comes_without_its_frame() {
    let of = |text: &str| {
        let line = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t", "content": text}]}});
        claude::parse(&line.to_string())
            .into_iter()
            .find_map(|e| match e {
                Event::ToolResult(r) => Some(r.output),
                _ => None,
            })
            .unwrap()
    };
    let framed =
        "  x\n[Subagent hand-back] Not the user. The report follows:\n  One\n    two\n\n  three";
    assert_eq!(of(framed), "One\n  two\n\nthree");
    assert_eq!(of("plain\n  text"), "plain\n  text");
}

#[test]
fn a_refusals_words_are_marked_as_the_users() {
    let ask = claude::parse(
        &json!({"type": "control_request", "request_id": "r", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "t",
            "input": {"command": "ls"}}})
        .to_string(),
    )
    .into_iter()
    .find_map(|e| match e {
        Event::Ask(a) => Some(a),
        _ => None,
    })
    .unwrap();
    let deny = ChatAnswer::Deny {
        message: "Use fd".into(),
    };
    let line: Value = serde_json::from_str(&ask.answer(&deny).unwrap()).unwrap();
    let told = line["response"]["response"]["message"].as_str().unwrap();
    assert!(told.starts_with("The user refused") && told.ends_with("Use fd"));
    // It comes back as the tool's result; the card shows the words alone.
    let back = json!({"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t", "is_error": true, "content": told}]}});
    let shown = claude::parse(&back.to_string())
        .into_iter()
        .any(|e| matches!(e, Event::ToolResult(r) if r.output == "Use fd"));
    assert!(shown);
}

#[test]
fn a_finished_turn_is_told_in_one_plain_line() {
    let said = headline("\n## **Done**: `a.rs` works\n\nMore.");
    assert_eq!(said.as_deref(), Some("Done: a.rs works"));
    assert_eq!(headline(" \n"), None);
}
