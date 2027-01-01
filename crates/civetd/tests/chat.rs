//! Agent chats through the daemon's connections, against the stand-in for
//! `claude` of civet-session's tests: long polls, reconnecting, several
//! clients, clients that don't know chats, and `civetd handoff` from one.

#![cfg(feature = "server")]

use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use civet_proto::{
    AgentStatus, BootstrapInfo, ChatBody, ChatChange, ChatInput, ChatPage, ClientId, CommandSpec,
    ErrorCode, Event, KillSignal, PaneId, PaneInfo, PromptTrigger, Request, Response,
    SpawnPaneRequest, StartChatRequest, TermSize, WorktreeId,
};
use civet_transport::{
    ClientSession, ClientSessionConfig, RequestError, SessionEvent, StreamDialer,
};
use civetd::daemon::{Daemon, DaemonOptions};
use tokio::sync::mpsc::UnboundedReceiver;

const CIVETD: &str = env!("CARGO_BIN_EXE_civetd");
const NOW: &str = env!("CARGO_PKG_VERSION");
/// The last version without chats.
const BEFORE: &str = "0.22.0";
const WAIT: Duration = Duration::from_secs(15);

struct Fixture {
    daemon: Daemon,
    state: tempfile::TempDir,
    work: tempfile::TempDir,
}

type Client = (ClientSession, UnboundedReceiver<SessionEvent>);

impl Fixture {
    async fn new() -> Self {
        let state = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        // Named `claude`, as the handoff looks at the name.
        let claude = work.path().join("claude");
        let script = include_str!("../../civet-session/tests/fixtures/fake-claude.sh");
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut o = DaemonOptions::new(state.path());
        o.bind_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        o.port_range = 0..=0;
        o.shell = Some("/bin/sh".into());
        Self {
            daemon: Daemon::start(o).await.unwrap(),
            state,
            work,
        }
    }

    fn claude(&self) -> String {
        self.work.path().join("claude").display().to_string()
    }

    async fn client(&self, version: &str) -> Client {
        let socket = self.daemon.socket_path();
        let dialer = StreamDialer {
            factory: move || tokio::net::UnixStream::connect(socket.clone()),
        };
        let cfg = ClientSessionConfig::new(
            self.daemon.info().session_key.clone(),
            ClientId::generate().unwrap(),
            "chat test",
            version,
        );
        ClientSession::connect(cfg, Arc::new(dialer)).await.unwrap()
    }

    fn start(&self, first: &str) -> Request {
        Request::StartChat(Box::new(StartChatRequest {
            worktree: None,
            cwd: Some(self.work.path().display().to_string()),
            command: CommandSpec::new(self.claude(), Vec::<String>::new()),
            env: vec![(
                "CLAUDE_CONFIG_DIR".into(),
                self.work.path().join("config").display().to_string(),
            )],
            agent: "claude".into(),
            title: None,
            input: Some(said(first)),
            read_only: false,
            resume: None,
        }))
    }
}

fn said(text: &str) -> ChatInput {
    ChatInput {
        text: text.into(),
        files: vec![],
    }
}

async fn spawned(c: &ClientSession, request: Request) -> PaneInfo {
    match c.request(request).await.unwrap() {
        Response::PaneSpawned(p) => p,
        other => panic!("unexpected {other:?}"),
    }
}

async fn read(c: &ClientSession, pane: PaneId, epoch: u64, since: u64, wait_ms: u32) -> ChatPage {
    let request = Request::ReadChat {
        pane,
        epoch,
        since,
        wait_ms,
    };
    match c.request(request).await.unwrap() {
        Response::Chat(p) => *p,
        other => panic!("unexpected {other:?}"),
    }
}

/// What a reader from the start would show.
async fn texts(c: &ClientSession, pane: PaneId) -> Vec<String> {
    read(c, pane, 0, 0, 0)
        .await
        .changes
        .into_iter()
        .filter_map(|c| match c {
            ChatChange::Item(i) => match i.body {
                ChatBody::User { input, .. } => Some(input.text),
                ChatBody::Text { text, .. } => Some(text),
                ChatBody::TurnEnd { outcome, .. } => Some(format!("{outcome:?}")),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

async fn until_texts(c: &ClientSession, pane: PaneId, want: &[&str]) {
    let start = Instant::now();
    loop {
        let got = texts(c, pane).await;
        if got == want {
            return;
        }
        assert!(start.elapsed() < WAIT, "{got:?} is not {want:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// Events until (and with) the first that fits.
async fn events(
    rx: &mut UnboundedReceiver<SessionEvent>,
    last: impl Fn(&Event) -> bool,
) -> Vec<Event> {
    let mut out = Vec::new();
    let find = async {
        while let Some(e) = rx.recv().await {
            if let SessionEvent::Event(e) = e {
                out.push(e);
                if last(out.last().unwrap()) {
                    return;
                }
            }
        }
        panic!("the session ended");
    };
    let found = tokio::time::timeout(WAIT, find).await;
    assert!(found.is_ok(), "only {out:?}");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clients_follow_a_chat() {
    let f = Fixture::new().await;
    let (a, _ea) = f.client(NOW).await;
    let pane = spawned(&a, f.start("hello")).await.id;
    until_texts(&a, pane, &["hello", "Hello", "Completed"]).await;

    // Quiet: a long poll waits, and other requests are answered meanwhile.
    let mut page = read(&a, pane, 0, 0, 0).await;
    loop {
        let next = read(&a, pane, page.epoch, page.rev, 300).await;
        let quiet = next.rev == page.rev;
        page = next;
        if quiet {
            break;
        }
    }
    let (epoch, rev) = (page.epoch, page.rev);
    let poll = {
        let a = a.clone();
        tokio::spawn(async move { read(&a, pane, epoch, rev, 10_000).await })
    };
    let asked = Instant::now();
    assert!(matches!(
        a.request(Request::Ping { nonce: 1 }).await.unwrap(),
        Response::Pong { nonce: 1, .. }
    ));
    assert!(asked.elapsed() < Duration::from_secs(5) && !poll.is_finished());

    // Another client says something: the first hears of it.
    let (b, _eb) = f.client(NOW).await;
    let input = said("hello again");
    let sent = b.request(Request::SendChat { pane, input }).await.unwrap();
    assert_eq!(sent, Response::Ok);
    let news = poll.await.unwrap();
    assert!(!news.reset && news.rev > rev);
    assert!(!news.changes.is_empty());
    let all = [
        "hello",
        "Hello",
        "Completed",
        "hello again",
        "Hello",
        "Completed",
    ];
    until_texts(&a, pane, &all).await;

    // A client that was away goes on from where it was.
    a.close().await;
    let (a, _ea) = f.client(NOW).await;
    let page = read(&a, pane, epoch, rev, 0).await;
    assert!(!page.reset);
    let items = page
        .changes
        .iter()
        .filter(|c| matches!(c, ChatChange::Item(_)))
        .count();
    assert_eq!(items, 3);
    let Response::Chat(older) = a
        .request(Request::ReadChatBefore { pane, before: 3 })
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(older.changes.len(), 2);

    // Long polls end with their chat, and with their connection.
    let page = read(&a, pane, 0, 0, 0).await;
    let poll = |c: ClientSession| {
        tokio::spawn(async move {
            c.request(Request::ReadChat {
                pane,
                epoch: page.epoch,
                since: page.rev,
                wait_ms: 60_000,
            })
            .await
        })
    };
    let (pa, pb) = (poll(a.clone()), poll(b.clone()));
    b.close().await;
    let cut = tokio::time::timeout(WAIT, pb).await.unwrap().unwrap();
    assert!(cut.is_err(), "{cut:?}");
    let signal = KillSignal::Hangup;
    a.request(Request::KillPane { pane, signal }).await.unwrap();
    let gone = tokio::time::timeout(WAIT, pa).await.unwrap().unwrap();
    assert!(matches!(gone, Err(RequestError::Rpc(e)) if e.code == ErrorCode::NotFound));
    f.daemon.shutdown("test").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_keep_their_order() {
    let f = Fixture::new().await;
    let (a, _ea) = f.client(NOW).await;
    let pane = spawned(&a, f.start("please wait")).await.id;
    let words: Vec<String> = (0..20).map(|i| format!("word {i}")).collect();
    // Without waiting for the answers in between.
    let sends = words.iter().map(|w| {
        let input = said(w);
        a.request(Request::SendChat { pane, input })
    });
    let mut sends: Vec<_> = sends.map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        sends.retain_mut(|s| s.as_mut().poll(cx).is_pending());
        match sends.is_empty() {
            true => std::task::Poll::Ready(()),
            false => std::task::Poll::Pending,
        }
    })
    .await;
    let start = Instant::now();
    loop {
        let mut got = texts(&a, pane).await;
        got.retain(|t| t.starts_with("word"));
        if got.len() == words.len() {
            assert_eq!(got, words);
            break;
        }
        assert!(start.elapsed() < WAIT, "{got:?}");
    }
    f.daemon.shutdown("test").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn older_clients_never_hear_of_chats() {
    let f = Fixture::new().await;
    let (new, mut enew) = f.client(NOW).await;
    let (old, mut eold) = f.client(BEFORE).await;
    let pane = spawned(&new, f.start("please wait")).await.id;
    let queued = new
        .request(Request::QueuePrompt {
            pane,
            text: "later".into(),
            trigger: PromptTrigger::Done,
        })
        .await
        .unwrap();
    assert!(matches!(queued, Response::QueuedPrompt(_)));
    let lists = async |c: &ClientSession| {
        let Response::Panes(p) = c.request(Request::ListPanes).await.unwrap() else {
            panic!()
        };
        let Response::QueuedPrompts(q) = c.request(Request::ListQueuedPrompts).await.unwrap()
        else {
            panic!()
        };
        (p.len(), q.len())
    };
    assert_eq!(lists(&new).await, (1, 1));
    assert_eq!(lists(&old).await, (0, 0));

    let interrupted = new.request(Request::InterruptChat { pane }).await.unwrap();
    assert_eq!(interrupted, Response::Ok);
    let signal = KillSignal::Hangup;
    events(
        &mut enew,
        |e| matches!(e, Event::AgentStatus(s) if s.status == AgentStatus::Idle),
    )
    .await;
    new.request(Request::KillPane { pane, signal })
        .await
        .unwrap();
    // A terminal, which both hear of.
    let term = Request::SpawnPane(SpawnPaneRequest {
        worktree: None,
        cwd: Some(f.work.path().display().to_string()),
        command: Some(CommandSpec::new("sleep", ["30"])),
        env: vec![],
        size: TermSize::new(80, 24),
        title: None,
        agent: None,
    });
    let term = spawned(&new, term).await.id;
    let is_term = |e: &Event| matches!(e, Event::PaneCreated(p) if p.id == term);
    let heard = events(&mut enew, is_term).await;
    assert!(heard.contains(&Event::PaneClosed { pane }));
    let heard = events(&mut eold, is_term).await;
    assert!(heard.iter().all(|e| e.pane() != Some(pane)), "{heard:?}");
    f.daemon.shutdown("test").await;
}

/// A turn that failed is in the worktree's activity, whose reply an older
/// client has to be able to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn older_clients_read_the_activity_of_a_failed_turn() {
    let f = Fixture::new().await;
    let (new, _enew) = f.client(NOW).await;
    let (old, _eold) = f.client(BEFORE).await;
    let worktree = WorktreeId(make_repo(f.work.path()).display().to_string());
    let Request::StartChat(mut start) = f.start("crash") else {
        unreachable!()
    };
    start.worktree = Some(worktree.clone());
    spawned(&new, Request::StartChat(start)).await;
    let status = async |c: &ClientSession| {
        let worktree = worktree.clone();
        match c.request(Request::AgentActivity { worktree }).await {
            Ok(Response::AgentActivity(a)) => a.turns.first().map(|t| t.status),
            other => panic!("unexpected {other:?}"),
        }
    };
    let since = Instant::now();
    while status(&new).await != Some(AgentStatus::Failed) {
        assert!(since.elapsed() < WAIT, "{:?}", status(&new).await);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status(&old).await, Some(AgentStatus::Unknown));
    f.daemon.shutdown("test").await;
}

fn civetd(args: &[&str], pane: PaneId) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(CIVETD);
    cmd.args(args)
        .env_remove("CIVET_STATE_DIR")
        .env("CIVET_PANE_ID", pane.0.to_string());
    cmd
}

fn make_repo(root: &Path) -> PathBuf {
    let repo = root.join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .unwrap();
        assert!(ok.success());
    }
    repo
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_hands_off_to_a_chat() {
    let f = Fixture::new().await;
    let (a, _ea) = f.client(NOW).await;
    let pane = spawned(&a, f.start("hello")).await.id;
    let repo = make_repo(f.work.path()).display().to_string();
    let state = f.state.path().display().to_string();
    let handoff = async |command: &[&str]| {
        let mut args = vec!["handoff", "--state-dir", &state, "--from", &repo];
        args.extend(["--prompt", "Fix it\n\nall of it", "--"]);
        args.extend(command);
        let out = civetd(&args, pane).output().await.unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let id = PaneId(v["pane"].as_u64().unwrap());
        f.daemon.sessions().pane_info(id).unwrap()
    };
    let claude = f.claude();
    let new = handoff(&[&claude, "--model", "small"]).await;
    assert!(new.is_chat());
    assert_eq!(new.title, "Fix it");
    assert_eq!(new.command, [claude.as_str(), "--model", "small"]);
    until_texts(&a, new.id, &["Fix it\n\nall of it", "Hello", "Completed"]).await;
    // Another program gets a terminal, not of the chat's size.
    let new = handoff(&["/bin/sh", "-c", "sleep 30", "fake"]).await;
    assert_eq!((new.size.cols, new.size.rows), (120, 36));

    // A restart costs only what runs: both chats and the terminal; then,
    // with the chats stopped, the terminal.
    let live = async || {
        let args = ["bootstrap", "--state-dir", &state];
        let out = civetd(&args, pane).output().await.unwrap();
        let line = String::from_utf8_lossy(&out.stdout).into_owned();
        BootstrapInfo::find_in_output(&line).unwrap().live_panes
    };
    assert_eq!(live().await, Some(3));
    for p in f.daemon.sessions().list_panes() {
        if p.is_chat() {
            f.daemon.sessions().stop_chat(p.id).unwrap();
        }
    }
    let start = Instant::now();
    while live().await != Some(1) {
        assert!(start.elapsed() < WAIT, "{:?}", live().await);
    }
    f.daemon.shutdown("test").await;
}
