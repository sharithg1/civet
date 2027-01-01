//! Agent chats against a stand-in for `claude`
//! (`tests/fixtures/fake-claude.sh`): real processes, no network.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use civet_proto::{
    AgentStatus, ChatAnswer, ChatAskKind, ChatBody, ChatChange, ChatInput, ChatItem, ChatPage,
    ChatProcess, ChatSetting, ChatState, CommandSpec, Event, KillSignal, PaneId, PaneInfo,
    PromptTrigger, StartChatRequest, TermSize, WorktreeId,
};
use civet_session::{SessionConfig, SessionError, SessionManager};
use tokio::sync::broadcast;

const T: Duration = Duration::from_secs(15);

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    mgr: SessionManager,
}

fn config(root: &std::path::Path) -> SessionConfig {
    let mut cfg = SessionConfig::new(root.join("state"));
    cfg.shell = Some("/bin/sh".into());
    cfg.claude_projects = Some(root.join("claude/projects"));
    cfg
}

fn fixture() -> Fixture {
    fixture_with(|_| {})
}

fn fixture_with(change: impl FnOnce(&mut SessionConfig)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let claude = root.join("claude-bin");
    std::fs::write(&claude, include_str!("fixtures/fake-claude.sh")).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(root.join("work")).unwrap();
    let mut cfg = config(&root);
    change(&mut cfg);
    let mgr = SessionManager::new(cfg).unwrap();
    Fixture { dir, root, mgr }
}

fn said(text: &str) -> ChatInput {
    ChatInput {
        text: text.into(),
        files: vec![],
    }
}

fn allow() -> ChatAnswer {
    ChatAnswer::Allow {
        always: false,
        mode: None,
    }
}

impl Fixture {
    fn req(&self, first: Option<&str>) -> StartChatRequest {
        StartChatRequest {
            worktree: Some(WorktreeId(
                self.root.join("work").to_string_lossy().into_owned(),
            )),
            cwd: None,
            command: CommandSpec::new(self.root.join("claude-bin").to_str().unwrap(), [""; 0]),
            env: vec![
                (
                    "FAKE_LOG".into(),
                    self.root.join("log").to_string_lossy().into_owned(),
                ),
                (
                    "CLAUDE_CONFIG_DIR".into(),
                    self.root.join("claude").to_string_lossy().into_owned(),
                ),
            ],
            agent: "claude".into(),
            title: None,
            input: first.map(said),
            read_only: false,
            resume: None,
        }
    }

    async fn start(&self, first: &str) -> PaneId {
        self.mgr.start_chat(self.req(Some(first))).await.unwrap().id
    }

    /// What the stand-in was started with and told.
    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("log")).unwrap_or_default()
    }

    fn transcript(&self, id: &str, texts: &[&str]) {
        let dir = self.root.join("claude/projects/any");
        std::fs::create_dir_all(&dir).unwrap();
        let lines: String = texts
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let who = ["user", "assistant"][i % 2];
                format!(
                    "{{\"type\":\"{who}\",\"timestamp\":\"2026-10-28T03:13:0{i}Z\",\
                     \"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{t}\"}}]}}}}\n"
                )
            })
            .collect();
        std::fs::write(dir.join(format!("{id}.jsonl")), lines).unwrap();
    }
}

/// A client's copy of a chat, kept with long polls.
#[derive(Default)]
struct Reader {
    epoch: u64,
    rev: u64,
    items: Vec<ChatItem>,
    state: ChatState,
    page: Option<ChatPage>,
}

impl Reader {
    fn apply(&mut self, page: ChatPage) {
        (self.epoch, self.rev) = (page.epoch, page.rev);
        if page.reset {
            self.items.clear();
        }
        for c in page.changes.clone() {
            match c {
                ChatChange::Item(i) => match self.items.binary_search_by_key(&i.id, |x| x.id) {
                    Ok(at) => self.items[at] = i,
                    Err(at) => self.items.insert(at, i),
                },
                ChatChange::Append { id, at, text } => {
                    let item = self.items.iter_mut().find(|i| i.id == id).unwrap();
                    let (ChatBody::Text { text: t, .. } | ChatBody::Thinking { text: t, .. }) =
                        &mut item.body
                    else {
                        panic!("append to {item:?}")
                    };
                    assert_eq!(t.len() as u64, at);
                    t.push_str(&text);
                }
                ChatChange::Removed { id } => self.items.retain(|i| i.id != id),
            }
        }
        if let Some(s) = &page.state {
            self.state = s.clone();
        }
        self.page = Some(page);
    }

    async fn until(&mut self, mgr: &SessionManager, pane: PaneId, what: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        loop {
            let page = mgr
                .read_chat(pane, self.epoch, self.rev, 500)
                .await
                .unwrap();
            self.apply(page);
            if what(self) {
                return;
            }
            assert!(
                start.elapsed() < T,
                "timed out; {:?}\n{:#?}",
                self.state,
                self.short()
            );
        }
    }

    fn ended(&self) -> bool {
        self.state.turn_started_ms.is_none()
            && matches!(
                self.items.last().map(|i| &i.body),
                Some(ChatBody::TurnEnd { .. })
            )
    }

    fn short(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|i| match &i.body {
                ChatBody::User { input, state } => format!("user {} {state:?}", input.text),
                ChatBody::Text { text, .. } => text.clone(),
                ChatBody::Thinking { .. } => "thinking".into(),
                ChatBody::Tool(t) => format!("{} {:?}", t.name, t.state),
                ChatBody::Notice(n) => format!("{:?} {}", n.kind, n.text),
                ChatBody::TurnEnd { outcome, .. } => format!("{outcome:?}"),
            })
            .collect()
    }
}

async fn event(rx: &mut broadcast::Receiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    let find = async {
        loop {
            match rx.recv().await {
                Ok(e) if pred(&e) => return e,
                Ok(_) => {}
                Err(e) => panic!("events: {e}"),
            }
        }
    };
    tokio::time::timeout(T, find).await.expect("no such event")
}

async fn status(rx: &mut broadcast::Receiver<Event>, want: AgentStatus) -> Option<String> {
    match event(
        rx,
        |e| matches!(e, Event::AgentStatus(s) if s.status == want),
    )
    .await
    {
        Event::AgentStatus(s) => s.message,
        _ => unreachable!(),
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < T, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn info(mgr: &SessionManager, pane: PaneId) -> PaneInfo {
    mgr.pane_info(pane).unwrap()
}

#[tokio::test]
async fn a_chat_from_first_message_to_stop_and_resume() {
    let f = fixture();
    let mut rx = f.mgr.subscribe_events();
    let created = f
        .mgr
        .start_chat(f.req(Some("Say hello\nplease")))
        .await
        .unwrap();
    let pane = created.id;
    assert!(created.is_chat() && !created.exited);
    assert!(
        matches!(event(&mut rx, |_| true).await, Event::PaneCreated(p) if p.id == pane && p.is_chat())
    );
    assert!(matches!(
        event(&mut rx, |e| matches!(e, Event::PaneTitle { .. })).await,
        Event::PaneTitle { title, .. } if title == "Say hello"
    ));
    assert_eq!(
        status(&mut rx, AgentStatus::Running).await.as_deref(),
        Some("Say hello\nplease")
    );
    assert_eq!(
        status(&mut rx, AgentStatus::Done).await.as_deref(),
        Some("Hello")
    );
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| r.state.context.is_some()).await;
    assert_eq!(
        r.short(),
        ["user Say hello\nplease Delivered", "Hello", "Completed"]
    );
    assert_eq!(r.state.process, ChatProcess::Ready);
    assert_eq!(r.state.model.as_deref(), Some("default"));
    let session = r.state.session.clone().unwrap();
    let catalog = r.page.as_ref().unwrap();
    assert!(!catalog.changes.is_empty() || catalog.state.is_some());

    // As a pane.
    assert_eq!(info(&f.mgr, pane).state, 1);
    assert_eq!(f.mgr.pane_processes().len(), 1);
    f.mgr.resize_pane(pane, TermSize::new(80, 24)).unwrap();
    assert!(info(&f.mgr, pane).is_chat());
    for e in [
        f.mgr.set_agent_status(pane, AgentStatus::Idle).unwrap_err(),
        f.mgr.screen_text(pane).unwrap_err(),
    ] {
        assert!(matches!(e, SessionError::Unsupported(_)), "{e}");
    }
    assert!(f.mgr.is_chat(pane) && !f.mgr.is_chat(PaneId(99)));

    // Its environment and command line.
    let log = f.log();
    let line = |p: &str| log.lines().find(|l| l.starts_with(p)).unwrap().to_owned();
    let work = f.root.join("work");
    assert_eq!(
        line("env"),
        format!(
            "env pane={} status= worktree={} port=set",
            pane.0,
            work.display()
        )
    );
    assert!(line("args").contains(&format!("--session-id {session}")));

    // Stopped, it is still there; a message goes on in the same session.
    f.mgr.stop_chat(pane).unwrap();
    r.until(&f.mgr, pane, |r| r.state.process == ChatProcess::Stopped)
        .await;
    assert_eq!(info(&f.mgr, pane).state, 0);
    assert_eq!(info(&f.mgr, pane).status, AgentStatus::Done);
    f.mgr.send_chat(pane, said("again")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.items.len() == 6 && r.ended())
        .await;
    assert!(f.log().contains(&format!("--resume {session}")));

    f.mgr.kill_pane(pane, KillSignal::Hangup).unwrap();
    event(&mut rx, |e| *e == Event::PaneClosed { pane }).await;
    assert!(!f.root.join(format!("state/chats/{}", pane.0)).exists());
    assert!(matches!(
        f.mgr.read_chat(pane, 0, 0, 0).await,
        Err(SessionError::NotFound(_))
    ));
    assert!(f.mgr.is_chat(pane));
}

#[tokio::test]
async fn approvals_questions_and_plans() {
    let f = fixture();
    let mut rx = f.mgr.subscribe_events();
    let pane = f.start("write it").await;
    assert_eq!(
        status(&mut rx, AgentStatus::NeedsInput).await.as_deref(),
        Some("Write /x")
    );
    // Two clients see the same.
    let (mut a, mut b) = (Reader::default(), Reader::default());
    a.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    b.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    let ask = a.state.pending[0].id.clone();
    let always = ChatAnswer::Allow {
        always: true,
        mode: None,
    };
    f.mgr.answer_chat(pane, &ask, &always).unwrap();
    // The second answer comes too late.
    assert!(matches!(
        f.mgr.answer_chat(pane, &ask, &allow()),
        Err(SessionError::NotFound(_))
    ));
    a.until(&f.mgr, pane, Reader::ended).await;
    b.until(&f.mgr, pane, Reader::ended).await;
    assert_eq!(a.short(), b.short());
    assert_eq!(a.short()[1..3], ["Write Done", "went ahead"]);
    assert!(f.log().contains("\"updatedPermissions\":["));

    let mut r = a;
    f.mgr.send_chat(pane, said("write it")).await.unwrap();
    r.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    let no = ChatAnswer::Deny {
        message: "not there".into(),
    };
    f.mgr
        .answer_chat(pane, &r.state.pending[0].id, &no)
        .unwrap();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert!(r.short().contains(&"Write Denied".to_owned()));
    assert!(f.log().contains("not there"));

    f.mgr.send_chat(pane, said("a question")).await.unwrap();
    r.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    assert!(matches!(&r.state.pending[0].kind, ChatAskKind::Question(q) if q.len() == 1));
    let answer = ChatAnswer::Answers(vec![vec!["Blue".into()]]);
    f.mgr
        .answer_chat(pane, &r.state.pending[0].id, &answer)
        .unwrap();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert!(f.log().contains("\"answers\":{\"Colour?\":\"Blue\"}"));

    f.mgr
        .set_chat_option(pane, ChatSetting::Mode("plan".into()))
        .unwrap();
    r.until(&f.mgr, pane, |r| r.state.mode.as_deref() == Some("plan"))
        .await;
    f.mgr.send_chat(pane, said("make a plan")).await.unwrap();
    r.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    let go = ChatAnswer::Allow {
        always: false,
        mode: Some("acceptEdits".into()),
    };
    f.mgr
        .answer_chat(pane, &r.state.pending[0].id, &go)
        .unwrap();
    r.until(&f.mgr, pane, |r| {
        r.state.mode.as_deref() == Some("acceptEdits")
    })
    .await;

    // Another model has other modes.
    f.mgr
        .set_chat_option(pane, ChatSetting::Model("small".into()))
        .unwrap();
    r.until(&f.mgr, pane, |r| r.state.model.as_deref() == Some("small"))
        .await;
    for bad in [
        ChatSetting::Mode("auto".into()),
        ChatSetting::Mode("bypassPermissions".into()),
        ChatSetting::Model("--x".into()),
    ] {
        assert!(f.mgr.set_chat_option(pane, bad).is_err());
    }
}

#[tokio::test]
async fn a_read_only_chat() {
    let f = fixture();
    let mut req = f.req(Some("write it"));
    req.read_only = true;
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert_eq!(r.short()[1..3], ["Write Denied", "left it"]);
    assert!(r.state.read_only && r.state.mode.as_deref() == Some("plan"));
    assert!(f.log().contains("--permission-mode plan"));
    assert!(
        f.mgr
            .set_chat_option(pane, ChatSetting::Mode("default".into()))
            .is_err()
    );
    f.mgr.send_chat(pane, said("make a plan")).await.unwrap();
    r.until(&f.mgr, pane, |r| !r.state.pending.is_empty()).await;
    let ask = r.state.pending[0].id.clone();
    assert!(f.mgr.answer_chat(pane, &ask, &allow()).is_err());
    let no = ChatAnswer::Deny {
        message: String::new(),
    };
    f.mgr.answer_chat(pane, &ask, &no).unwrap();
    r.until(&f.mgr, pane, Reader::ended).await;
}

#[tokio::test]
async fn steering_interrupting_and_background() {
    let f = fixture_with(|c| c.chat_interrupt_grace = Duration::from_millis(300));
    let pane = f.start("please wait").await;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| r.state.session.is_some()).await;
    f.mgr.send_chat(pane, said("this way")).await.unwrap();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert_eq!(
        r.short(),
        [
            "user please wait Delivered",
            "user this way Delivered",
            "steered",
            "Completed"
        ]
    );

    f.mgr.send_chat(pane, said("please wait")).await.unwrap();
    f.mgr.interrupt_chat(pane).unwrap();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert_eq!(r.short().last().unwrap(), "Interrupted");
    assert_eq!(info(&f.mgr, pane).status, AgentStatus::Idle);
    assert_eq!(r.state.process, ChatProcess::Ready);

    // One that does not listen is ended; the chat goes on.
    f.mgr.send_chat(pane, said("be stuck")).await.unwrap();
    f.mgr.interrupt_chat(pane).unwrap();
    r.until(&f.mgr, pane, |r| r.state.process == ChatProcess::Stopped)
        .await;
    assert_eq!(r.short().last().unwrap(), "Interrupted");
    f.mgr.send_chat(pane, said("in background")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 11)
        .await;
    assert_eq!(r.state.background.len(), 1);
    assert_eq!(info(&f.mgr, pane).status, AgentStatus::Done);
}

#[tokio::test]
async fn an_idle_process_is_stopped_unless_it_has_work() {
    let f = fixture_with(|c| c.chat_idle_stop = Duration::from_millis(300));
    let pane = f.start("in background").await;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(info(&f.mgr, pane).state, 1);
    f.mgr.send_chat(pane, said("end background")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.state.process == ChatProcess::Stopped)
        .await;
    // No turn was cut off.
    assert_eq!(r.short().last().unwrap(), "Completed");
    assert_eq!(info(&f.mgr, pane).status, AgentStatus::Done);
}

#[tokio::test]
async fn failures_say_why() {
    let f = fixture();
    let mut rx = f.mgr.subscribe_events();
    let pane = f.start("crash now").await;
    assert!(
        status(&mut rx, AgentStatus::Failed)
            .await
            .unwrap()
            .contains("something broke")
    );
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| r.state.process == ChatProcess::Stopped)
        .await;
    let short = r.short();
    assert!(
        short[1].contains("exit code 3") && short[1].contains("something broke"),
        "{short:?}"
    );
    assert_eq!(short[2], "Failed");
    // It can go on.
    f.mgr.send_chat(pane, said("junk")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.items.len() == 6 && r.ended())
        .await;
    assert_eq!(r.short()[4], "fine");

    // Not installed.
    let mut req = f.req(Some("hi"));
    req.command = CommandSpec::new("/no/such/claude", [""; 0]);
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| r.state.process == ChatProcess::Stopped)
        .await;
    assert!(r.short()[1].contains("was not found"), "{:?}", r.short());
    assert_eq!(r.short()[0], "user hi Lost");

    // A session Claude no longer has: said once, then a new one.
    f.transcript("gone-1", &["old", "words"]);
    let mut req = f.req(Some("hi"));
    req.resume = Some("gone-1".into());
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| {
        r.ended() && r.state.process == ChatProcess::Stopped
    })
    .await;
    let short = r.short();
    assert_eq!(short[..3], ["user old Delivered", "words", "Completed"]);
    assert!(short[4].contains("no longer has this conversation"));
    assert_eq!(short.len(), 6, "{short:?}");
    f.mgr.send_chat(pane, said("hi")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 9)
        .await;
    assert_ne!(r.state.session.as_deref(), Some("gone-1"));

    // What can't be started at all.
    let bad = |change: &dyn Fn(&mut StartChatRequest)| {
        let mut req = f.req(None);
        change(&mut req);
        f.mgr.start_chat(req)
    };
    assert!(matches!(
        bad(&|r| r.agent = "codex".into()).await,
        Err(SessionError::Unsupported(_))
    ));
    assert!(matches!(
        bad(&|r| r.resume = Some("not-there".into())).await,
        Err(SessionError::NotFound(_))
    ));
    assert!(bad(&|r| r.resume = Some("../x".into())).await.is_err());
    assert!(bad(&|r| r.cwd = Some("/no/such".into())).await.is_err());
    assert!(bad(&|r| r.input = Some(said("  "))).await.is_err());
}

#[tokio::test]
async fn files_go_with_a_message() {
    let f = fixture();
    let png = f.root.join("a.png");
    let txt = f.root.join("b.txt");
    std::fs::write(&png, b"\x89PNG").unwrap();
    std::fs::write(&txt, b"x").unwrap();
    let mut input = said("look");
    input.files = [&png, &txt]
        .map(|p| p.to_string_lossy().into_owned())
        .to_vec();
    let mut req = f.req(None);
    req.title = Some("Mine".into());
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    // Nothing runs before there is something to do.
    assert_eq!(info(&f.mgr, pane).state, 0);
    f.mgr.send_chat(pane, input).await.unwrap();
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    assert_eq!(info(&f.mgr, pane).title, "Mine");
    let log = f.log();
    assert!(log.contains("\"data\":\"iVBORw==\"") && log.contains("image/png"));
    assert!(log.contains(&format!("look\\n\\nAttached files:\\n- {}", txt.display())));

    // Where the text marks them: the image between its words, the path in
    // place of one that can't be shown.
    let mut input = said("make [Image #1] like [Image #2] please");
    input.files = [&txt, &png]
        .map(|p| p.to_string_lossy().into_owned())
        .to_vec();
    f.mgr.send_chat(pane, input).await.unwrap();
    let before = format!("make [Image #1]({}) like [Image #2]", txt.display());
    for _ in 0..200 {
        if f.log().contains(&before) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let log = f.log();
    let line = log.lines().find(|l| l.contains(&before)).expect("sent");
    let sent: serde_json::Value = serde_json::from_str(&line[line.find('{').unwrap()..]).unwrap();
    let blocks = sent["message"]["content"].as_array().unwrap();
    let kinds: Vec<_> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["text", "image", "text"]);
    assert_eq!(blocks[0]["text"], before);
    assert_eq!(blocks[2]["text"], " please");

    let mut missing = said("x");
    missing.files = vec!["/no/such/file".into()];
    assert!(f.mgr.send_chat(pane, missing).await.is_err());
}

#[tokio::test]
async fn queued_prompts_follow_a_turn() {
    let f = fixture();
    let mut rx = f.mgr.subscribe_events();
    let pane = f.start("please wait").await;
    status(&mut rx, AgentStatus::Running).await;
    let q = f
        .mgr
        .queue_prompt(pane, "then this", PromptTrigger::Done)
        .unwrap();
    // Sent now, it steers.
    f.mgr.send_prompt(pane, "go").unwrap();
    status(&mut rx, AgentStatus::Done).await;
    assert_eq!(
        status(&mut rx, AgentStatus::Running).await.as_deref(),
        Some("then this")
    );
    event(
        &mut rx,
        |e| matches!(e, Event::PromptQueue { sent: Some(id), .. } if *id == q.id),
    )
    .await;
    assert!(f.mgr.queued_prompts_of(pane).is_empty());
    status(&mut rx, AgentStatus::Done).await;
}

#[tokio::test]
async fn a_daemon_restart_keeps_chats() {
    let mut f = fixture();
    let pane = f.start("hello").await;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    let asking = f.start("write it").await;
    let mut a = Reader::default();
    a.until(&f.mgr, asking, |r| !r.state.pending.is_empty())
        .await;
    let ask = a.state.pending[0].id.clone();
    let created = info(&f.mgr, pane).created_at_ms;
    let pids: Vec<u32> = f.mgr.pane_processes().iter().map(|p| p.1).collect();
    assert_eq!(pids.len(), 2);
    f.mgr.shutdown().await;
    for pid in pids {
        until("the process to end", || {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status();
            !alive.unwrap().success()
        })
        .await;
    }
    drop(std::mem::replace(
        &mut f.mgr,
        SessionManager::new(config(&f.root)).unwrap(),
    ));

    let list = f.mgr.list_panes();
    assert_eq!(
        list.iter().map(|p| p.id).collect::<Vec<_>>(),
        [pane, asking]
    );
    assert!(f.mgr.is_chat(pane));
    let back = info(&f.mgr, pane);
    assert_eq!(
        (back.created_at_ms, back.title.as_str(), back.status),
        (created, "hello", AgentStatus::Done)
    );
    // A reader of the old daemon starts over.
    let before = r.short();
    r.until(&f.mgr, pane, |_| true).await;
    assert!(r.page.as_ref().unwrap().reset);
    assert_eq!(r.short(), before);
    assert!(r.page.as_ref().unwrap().catalog.is_some());

    a.until(&f.mgr, asking, |r| r.state.pending.is_empty())
        .await;
    assert_eq!(
        a.short(),
        [
            "user write it Delivered",
            "Write Interrupted",
            "Interrupted"
        ]
    );
    assert_eq!(info(&f.mgr, asking).status, AgentStatus::Idle);
    assert!(f.mgr.answer_chat(asking, &ask, &allow()).is_err());

    // Both go on, and new panes get new ids.
    f.mgr.send_chat(pane, said("more")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 6)
        .await;
    assert!(f.start("hi").await > asking);
    drop(f.dir);
}

#[tokio::test]
async fn a_chat_has_the_name_of_its_session() {
    let mut f = fixture();
    let mut rx = f.mgr.subscribe_events();
    let titled = |want: &'static str| move |e: &Event| matches!(e, Event::PaneTitle { title, .. } if title == want);
    let pane = f.start("[Image #1] name me please").await;
    event(&mut rx, titled("name me please")).await;
    event(&mut rx, titled("A good name")).await;
    let asked = |f: &Fixture| f.log().matches("generate_session_title").count();
    f.mgr.send_chat(pane, said("name me again")).await.unwrap();
    f.mgr.send_chat(pane, said("/rename My own")).await.unwrap();
    event(&mut rx, titled("My own")).await;
    assert_eq!(asked(&f), 1);

    // Kept over a restart; one that got no name asks with the next message.
    let other = f.start("hello").await;
    let mut r = Reader::default();
    r.until(&f.mgr, other, Reader::ended).await;
    f.mgr.shutdown().await;
    drop(std::mem::replace(
        &mut f.mgr,
        SessionManager::new(config(&f.root)).unwrap(),
    ));
    let mut rx = f.mgr.subscribe_events();
    assert_eq!(info(&f.mgr, pane).title, "My own");
    assert_eq!(info(&f.mgr, other).title, "hello");
    f.mgr.send_chat(other, said("now name me")).await.unwrap();
    event(&mut rx, titled("A good name")).await;

    // A title that was given stays.
    let mut req = f.req(Some("name me"));
    req.title = Some("Given".into());
    let given = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    r.until(&f.mgr, given, Reader::ended).await;
    assert_eq!(info(&f.mgr, given).title, "Given");
    assert_eq!(asked(&f), 3);
}

#[tokio::test]
async fn clearing_starts_over() {
    let mut f = fixture();
    let pane = f.start("hello").await;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    f.mgr.send_chat(pane, said("/clear")).await.unwrap();
    let cleared = ["Info Started a new conversation"];
    r.until(&f.mgr, pane, |r| {
        r.state.turn_started_ms.is_none() && r.short() == cleared
    })
    .await;
    assert_eq!(r.state.session.as_deref(), Some("cleared-1"));

    // Also on disk, and the next message goes to the new session.
    f.mgr.shutdown().await;
    drop(std::mem::replace(
        &mut f.mgr,
        SessionManager::new(config(&f.root)).unwrap(),
    ));
    r.until(&f.mgr, pane, |_| true).await;
    assert_eq!(r.short(), cleared);
    f.mgr.send_chat(pane, said("other work")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 4)
        .await;
    assert!(f.log().contains("--resume cleared-1"));
    assert_eq!(info(&f.mgr, pane).title, "other work");
}

#[tokio::test]
async fn resuming_and_listing_sessions() {
    let f = fixture();
    f.transcript("abc-1", &["First thing", "Done that"]);
    let mut req = f.req(None);
    req.resume = Some("abc-1".into());
    let pane = f.mgr.start_chat(req.clone()).await.unwrap().id;
    assert_eq!(info(&f.mgr, pane).title, "First thing");
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |_| true).await;
    assert_eq!(
        r.short(),
        ["user First thing Delivered", "Done that", "Completed"]
    );
    assert!(matches!(
        f.mgr.start_chat(req).await,
        Err(SessionError::AlreadyExists(_))
    ));
    f.mgr.send_chat(pane, said("go on")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 6)
        .await;
    assert!(f.log().contains("--resume abc-1"));

    // Listed for their checkout only.
    let work = f.root.join("work");
    let slug: String = work
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let projects = f.root.join("claude/projects");
    std::fs::rename(projects.join("any"), projects.join(slug)).unwrap();
    let list = async |dir: &std::path::Path| {
        let w = WorktreeId(dir.to_string_lossy().into_owned());
        f.mgr.list_chat_sessions(&w, &[]).await.unwrap()
    };
    let got = list(&work).await;
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].id.as_str(), got[0].title.as_str(), got[0].pane),
        ("abc-1", "First thing", Some(pane))
    );
    assert!(list(&f.root).await.is_empty());

    // The command's own directory, as when it is resumed.
    let other = f.root.join("other");
    std::fs::rename(f.root.join("claude"), &other).unwrap();
    assert!(list(&work).await.is_empty());
    let env = |dir: &str| [("CLAUDE_CONFIG_DIR".to_owned(), dir.to_owned())];
    let w = WorktreeId(work.to_string_lossy().into_owned());
    let own = env(&other.to_string_lossy());
    assert_eq!(f.mgr.list_chat_sessions(&w, &own).await.unwrap().len(), 1);
    let unset = f.mgr.list_chat_sessions(&w, &env("")).await.unwrap();
    assert!(unset.is_empty());
}

#[tokio::test]
async fn what_could_not_be_saved_is_saved_later() {
    let mut f = fixture();
    let pane = f.mgr.start_chat(f.req(None)).await.unwrap().id;
    let dir = f.root.join(format!("state/chats/{}", pane.0));
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    f.mgr.send_chat(pane, said("hello")).await.unwrap();
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    let want = r.short();
    // Past a save, which fails.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    mode(0o700);
    // Nothing changes any more: it is tried again by itself.
    let log = dir.join("log.jsonl");
    until("the log", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("hello"))
    })
    .await;
    f.mgr.shutdown().await;
    f.mgr = SessionManager::new(config(&f.root)).unwrap();
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |_| true).await;
    assert_eq!(r.short(), want);
}

#[tokio::test]
async fn a_session_goes_to_a_terminal_and_back() {
    let mut f = fixture();
    let pane = f.start("hello").await;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, Reader::ended).await;
    let session = r.state.session.clone().unwrap();
    let size = TermSize::new(80, 24);
    let term = f.mgr.open_chat_in_terminal(pane, size).await.unwrap();
    assert!(!term.is_chat());
    assert_eq!(term.agent.as_deref(), Some("claude"));
    assert!(
        term.command
            .join(" ")
            .contains(&format!("--resume {session}"))
    );
    assert!(!term.command.iter().any(|a| a == "-p"));
    r.until(&f.mgr, pane, |r| r.state.terminal == Some(term.id))
        .await;
    assert_eq!(r.state.process, ChatProcess::Stopped);
    // One place at a time.
    let e = f.mgr.send_chat(pane, said("x")).await.unwrap_err();
    assert!(e.to_string().contains("terminal"), "{e}");
    assert!(f.mgr.open_chat_in_terminal(pane, size).await.is_err());
    let mut req = f.req(None);
    req.resume = Some(session.clone());
    assert!(matches!(
        f.mgr.start_chat(req).await,
        Err(SessionError::AlreadyExists(_))
    ));
    until("the terminal", || {
        f.mgr
            .screen_text(term.id)
            .is_ok_and(|t| t.iter().any(|l| l.contains("terminal ui")))
    })
    .await;

    f.mgr.kill_pane(term.id, KillSignal::Hangup).unwrap();
    r.until(&f.mgr, pane, |r| r.state.terminal.is_none()).await;
    assert!(r.items[0].id > 1, "ids are not used again");
    assert_eq!(
        r.short(),
        [
            "user from the terminal Delivered",
            "seen there",
            "Completed"
        ]
    );
    f.mgr.send_chat(pane, said("back")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 6)
        .await;

    // The daemon ends while a terminal has it.
    let term = f.mgr.open_chat_in_terminal(pane, size).await.unwrap();
    until("the terminal", || {
        f.mgr
            .screen_text(term.id)
            .is_ok_and(|t| t.iter().any(|l| l.contains("terminal ui")))
    })
    .await;
    f.mgr.shutdown().await;
    f.mgr = SessionManager::new(config(&f.root)).unwrap();
    let mut r = Reader::default();
    // What was stored, then what the terminal left.
    r.until(&f.mgr, pane, |r| {
        r.short()
            .get(3)
            .is_some_and(|s| s == "user from the terminal Delivered")
    })
    .await;
    assert_eq!(r.items.len(), 6);
    assert_eq!(r.state.terminal, None);
    f.mgr.send_chat(pane, said("back")).await.unwrap();
    r.until(&f.mgr, pane, |r| r.ended() && r.items.len() == 9)
        .await;
}

/// The real `claude`, with the user's login: spends a little of their limits
/// (haiku, small prompts). By hand, after a new `claude` release:
/// `CIVET_LIVE_CLAUDE=<path of claude> cargo test -p civet-session --test chat live -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs the real claude"]
async fn live_claude() {
    let claude = std::env::var("CIVET_LIVE_CLAUDE").expect("CIVET_LIVE_CLAUDE");
    let f =
        fixture_with(|c| c.claude_projects = SessionConfig::new(PathBuf::new()).claude_projects);
    // Inside the checkout: `claude` in a terminal asks whether to trust a
    // folder it does not know, and this must not answer that.
    let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
    let work = tempfile::tempdir_in(std::fs::canonicalize(target).unwrap()).unwrap();
    let mut req = f.req(Some(
        "Do exactly this, nothing else: 1) Write a.txt containing hi with the Write tool. \
         2) Start one Explore subagent (foreground) whose whole task is: run no more than one \
         tool, list the files here, answer in five words. 3) Keep a to-do list with one entry, \
         'Paint it', if you have a tool for that. Then say done.",
    ));
    req.command = CommandSpec::new(claude, ["--model", "haiku"]);
    req.env.clear();
    req.worktree = Some(WorktreeId(work.path().to_string_lossy().into_owned()));
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    let mut answered = 0;
    let turns = |r: &Reader| {
        r.items
            .iter()
            .filter(|i| matches!(i.body, ChatBody::TurnEnd { .. }))
            .count()
    };
    let end = Instant::now() + Duration::from_secs(120);
    while turns(&r) < 1 {
        assert!(Instant::now() < end, "{:#?}", r.items);
        let page = f.mgr.read_chat(pane, r.epoch, r.rev, 1000).await.unwrap();
        r.apply(page);
        if let Some(a) = r.state.pending.first() {
            println!("ASK {a:?}");
            answered += usize::from(f.mgr.answer_chat(pane, &a.id, &allow()).is_ok());
        }
    }
    println!("{:#?}\n{:#?}", r.items, r.state);
    assert!(answered > 0, "it asked");
    assert!(work.path().join("a.txt").exists());
    let first = r.items.iter().find_map(|i| match &i.body {
        ChatBody::User { input, .. } => Some(input.text.clone()),
        _ => None,
    });
    until("a name", || {
        first.as_ref() != Some(&info(&f.mgr, pane).title)
    })
    .await;
    println!("NAME {}", info(&f.mgr, pane).title);
}

/// As [`live_claude`]: on in the agent's own terminal, and back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs the real claude"]
async fn live_claude_in_a_terminal_and_back() {
    let claude = std::env::var("CIVET_LIVE_CLAUDE").expect("CIVET_LIVE_CLAUDE");
    let f =
        fixture_with(|c| c.claude_projects = SessionConfig::new(PathBuf::new()).claude_projects);
    let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target");
    let work = tempfile::tempdir_in(std::fs::canonicalize(target).unwrap()).unwrap();
    let mut req = f.req(Some("Reply with just: ok"));
    req.command = CommandSpec::new(claude, ["--model", "haiku"]);
    req.env.clear();
    req.worktree = Some(WorktreeId(work.path().to_string_lossy().into_owned()));
    let pane = f.mgr.start_chat(req).await.unwrap().id;
    let mut r = Reader::default();
    r.until(&f.mgr, pane, |r| r.ended()).await;
    let turns = |r: &Reader| {
        r.items
            .iter()
            .filter(|i| matches!(i.body, ChatBody::TurnEnd { .. }))
            .count()
    };
    // On in the agent's own terminal, and back.
    let term = f
        .mgr
        .open_chat_in_terminal(
            pane,
            TermSize {
                cols: 100,
                rows: 30,
                pixel_width: 0,
                pixel_height: 0,
            },
        )
        .await
        .unwrap();
    assert!(f.mgr.send_chat(pane, said("no")).await.is_err());
    tokio::time::sleep(Duration::from_secs(5)).await;
    println!("{:#?}", f.mgr.screen_text(term.id));
    f.mgr
        .send_prompt(term.id, "Reply with just: ZEBRA")
        .unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    println!("{:#?}", f.mgr.screen_text(term.id));
    f.mgr.kill_pane(term.id, KillSignal::Hangup).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < end, "not taken back: {:#?}", r.items);
        let page = f.mgr.read_chat(pane, r.epoch, r.rev, 500).await.unwrap();
        r.apply(page);
        let zebra =
            |i: &ChatItem| matches!(&i.body, ChatBody::Text { text, .. } if text.contains("ZEBRA"));
        if r.state.terminal.is_none() && r.items.iter().any(zebra) {
            break;
        }
    }
    let before = turns(&r);
    f.mgr
        .send_chat(
            pane,
            said("Which animal did you name just now? One lower-case word."),
        )
        .await
        .unwrap();
    let end = Instant::now() + Duration::from_secs(40);
    while turns(&r) == before {
        assert!(Instant::now() < end);
        let page = f.mgr.read_chat(pane, r.epoch, r.rev, 1000).await.unwrap();
        r.apply(page);
    }
    println!("{:#?}", r.items);
    let last = r.items.iter().rev().find_map(|i| match &i.body {
        ChatBody::Text { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert!(last.unwrap().contains("zebra"));
}
