//! Offscreen screenshots of the agent chat in its states (docs/CHAT.md),
//! each light and dark, narrow and wide, from scripted pages. The windows
//! are never shown and the app never activates; frames are drawn with
//! `kit::dev::save_frame`.
//!
//! ```sh
//! CIVET_DEV_BACKGROUND=1 CIVET_STATE_DIR=$(mktemp -d) \
//!   cargo run -p civet-app --features screenshot --example chat_shots -- <out dir> [state…]
//! ```

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use civet_app::assets::Assets;
use civet_app::logic::attachments::Attachment;
use civet_app::models::chat::ChatApi;
use civet_app::views::chat::ChatView;
use civet_client::error::CmdError;
use civet_proto::*;
use futures::future::LocalBoxFuture;
use gpui::{
    ActivationPolicy, App, AppContext as _, Bounds, ClipboardItem, Image, ImageFormat, MouseButton,
    MouseDownEvent, MouseUpEvent, PlatformInput, WindowBounds, WindowOptions, point, px, size,
};
use gpui_component::Root;

type ApiResult<T> = LocalBoxFuture<'static, Result<T, CmdError>>;

/// A daemon with one page to say.
struct Script {
    page: Result<ChatPage, CmdError>,
    read: Cell<bool>,
}

impl ChatApi for Script {
    fn read(&self, _: &str, _: PaneId, _: u64, _: u64, _: u32) -> ApiResult<ChatPage> {
        let page = self.page.clone();
        if self.read.replace(true) {
            return Box::pin(futures::future::pending());
        }
        Box::pin(async move { page })
    }
    fn read_before(&self, _: &str, _: PaneId, _: u64) -> ApiResult<ChatPage> {
        Box::pin(futures::future::pending())
    }
    fn send(&self, _: &str, _: PaneId, _: ChatInput) -> ApiResult<()> {
        Box::pin(async { Ok(()) })
    }
    fn interrupt(&self, _: &str, _: PaneId) -> ApiResult<()> {
        Box::pin(async { Ok(()) })
    }
    fn answer(&self, _: &str, _: PaneId, _: String, _: ChatAnswer) -> ApiResult<()> {
        Box::pin(async { Ok(()) })
    }
    fn set_option(&self, _: &str, _: PaneId, _: ChatSetting) -> ApiResult<()> {
        Box::pin(async { Ok(()) })
    }
    fn stop(&self, _: &str, _: PaneId) -> ApiResult<()> {
        Box::pin(async { Ok(()) })
    }
    fn open_in_terminal(&self, _: &str, _: PaneId) -> ApiResult<PaneInfo> {
        Box::pin(async { Ok(pane()) })
    }
    fn upload(&self, _: &str, _: Vec<Attachment>) -> ApiResult<Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn read_file(&self, _: &str, path: &str) -> ApiResult<Vec<u8>> {
        let data = std::fs::read(path).map_err(|e| CmdError::new("io", e.to_string()));
        Box::pin(async move { data })
    }
    fn list_files(&self, _: &str, _: WorktreeId) -> ApiResult<Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn pane() -> PaneInfo {
    PaneInfo {
        id: PaneId(1),
        worktree: None,
        cwd: "/srv/shop".into(),
        command: Vec::new(),
        title: "Retry failed uploads".into(),
        size: TermSize::new(80, 24),
        agent: Some("claude".into()),
        status: AgentStatus::Running,
        exit_code: None,
        exited: false,
        created_at_ms: 0,
        state: 0,
    }
}

fn s(text: &str) -> ChatText {
    ChatText {
        text: text.into(),
        clipped: 0,
    }
}

fn now() -> u64 {
    civet_app::logic::worktree_view::now_ms()
}

/// Items numbered as they are added.
#[derive(Default)]
struct Items(Vec<ChatItem>);

impl Items {
    fn add(&mut self, body: ChatBody) -> &mut Self {
        self.under(None, body)
    }
    fn under(&mut self, parent: Option<&str>, body: ChatBody) -> &mut Self {
        self.0.push(ChatItem {
            id: self.0.len() as u64 + 1,
            parent: parent.map(Into::into),
            at_ms: 0,
            body,
        });
        self
    }
    fn user(&mut self, text: &str) -> &mut Self {
        self.add(user(text, &[], ChatDelivery::Delivered))
    }
    fn say(&mut self, text: &str) -> &mut Self {
        self.add(ChatBody::Text {
            text: text.into(),
            streaming: false,
        })
    }
    fn think(&mut self, text: &str, ms: u64) -> &mut Self {
        self.add(ChatBody::Thinking {
            text: text.into(),
            streaming: false,
            duration_ms: Some(ms),
        })
    }
    fn end(&mut self, outcome: ChatOutcome, duration_ms: u64) -> &mut Self {
        self.add(ChatBody::TurnEnd {
            outcome,
            duration_ms,
        })
    }
    fn notice(&mut self, kind: ChatNoticeKind, text: &str) -> &mut Self {
        self.add(ChatBody::Notice(ChatNotice {
            kind,
            text: text.into(),
        }))
    }
}

fn user(text: &str, files: &[&str], state: ChatDelivery) -> ChatBody {
    ChatBody::User {
        input: ChatInput {
            text: text.into(),
            files: files.iter().map(|f| (*f).into()).collect(),
        },
        state,
    }
}

fn tool(
    call: &str,
    detail: ChatToolDetail,
    state: ChatToolState,
    out: Option<&str>,
    ms: u64,
) -> ChatBody {
    ChatBody::Tool(ChatTool {
        call: call.into(),
        name: "Tool".into(),
        detail,
        state,
        output: out.map(s),
        duration_ms: (ms > 0).then_some(ms),
    })
}

fn read(path: &str) -> ChatToolDetail {
    ChatToolDetail::Read {
        path: format!("/srv/shop/{path}"),
        offset: None,
        limit: None,
    }
}

fn search(query: &str) -> ChatToolDetail {
    ChatToolDetail::Search {
        query: query.into(),
        path: Some("/srv/shop/src".into()),
    }
}

fn command(command: &str, description: &str) -> ChatToolDetail {
    ChatToolDetail::Command {
        command: command.into(),
        description: (!description.is_empty()).then(|| description.into()),
        background: false,
    }
}

const OLD: &str = "pub async fn upload(&self, part: Part) -> Result<Receipt> {
    let url = self.sign(&part).await?;
    let body = part.read().await?;
    self.http.put(url).body(body).send().await?.receipt()
}";
const NEW: &str = "pub async fn upload(&self, part: Part) -> Result<Receipt> {
    let url = self.sign(&part).await?;
    let mut delay = Duration::from_millis(200);
    for attempt in 1.. {
        // A body can only be sent once.
        let body = part.read().await?;
        match self.http.put(url.clone()).body(body).send().await {
            Ok(r) => return r.receipt(),
            Err(e) if attempt == MAX_ATTEMPTS || !e.is_transient() => return Err(e.into()),
            Err(_) => sleep(delay).await,
        }
        delay *= 2;
    }
    unreachable!()
}";

fn edit() -> ChatToolDetail {
    ChatToolDetail::Edit {
        path: "/srv/shop/src/storage/upload.rs".into(),
        edits: vec![ChatEdit {
            old: s(OLD),
            new: s(NEW),
            all: false,
            line: Some(48),
        }],
    }
}

fn option(value: &str, label: &str, description: &str) -> ChatOption {
    ChatOption {
        value: value.into(),
        label: label.into(),
        description: description.into(),
    }
}

fn questions() -> Vec<ChatQuestion> {
    vec![
        ChatQuestion {
            question: "What should happen when every retry fails?".into(),
            header: "Failure".into(),
            multi: false,
            options: vec![
                option(
                    "a",
                    "Keep the part and tell the user",
                    "It stays in the queue, marked as failed, with a button to try again.",
                ),
                option(
                    "b",
                    "Drop the whole upload",
                    "Simple, and what happens today.",
                ),
            ],
        },
        ChatQuestion {
            question: "Which errors are worth a retry?".into(),
            header: "Errors".into(),
            multi: true,
            options: vec![
                option("a", "Timeouts", ""),
                option("b", "5xx answers", ""),
                option("c", "429, after the delay it asks for", ""),
            ],
        },
    ]
}

const PLAN: &str = "## Retry failed uploads

Uploads fail for good on the first network error. Retry each part on its own.

1. **`storage/upload.rs`**: retry transient errors up to 4 times, from 200 ms, doubling.
2. **`storage/queue.rs`**: a part that still fails stays queued as `Failed`.
3. **Tests**: a server that fails twice and then works; one that never does.

Signed URLs last 15 minutes, so they are not signed again.";

fn todos() -> Vec<ChatTodo> {
    [
        ("Find where uploads fail", ChatTodoState::Done),
        ("Retry transient errors", ChatTodoState::Active),
        ("Test a server that fails twice", ChatTodoState::Pending),
    ]
    .map(|(text, state)| ChatTodo {
        text: text.into(),
        state,
    })
    .to_vec()
}

fn state() -> ChatState {
    ChatState {
        process: ChatProcess::Ready,
        model: Some("opus".into()),
        mode: Some("default".into()),
        context: Some(ChatContext {
            used: 68_400,
            max: 200_000,
        }),
        cost_micros: 420_000,
        limits: vec![ChatLimit {
            label: "5 hours".into(),
            used_percent: 34,
            resets_at_ms: Some(now() + 7_200_000),
            reached: false,
        }],
        ..ChatState::default()
    }
}

fn working() -> ChatState {
    ChatState {
        turn_started_ms: Some(now() - 12_000),
        ..state()
    }
}

fn asking(kind: ChatAskKind, more: usize) -> ChatState {
    let ask = |i: usize| ChatAsk {
        id: format!("ask{i}"),
        call: None,
        kind: kind.clone(),
    };
    ChatState {
        pending: (0..=more).map(ask).collect(),
        ..working()
    }
}

fn catalog() -> ChatCatalog {
    ChatCatalog {
        models: vec![option("opus", "Opus 5.6", "For complex work")],
        modes: vec![
            option("default", "Ask before edits", ""),
            option("acceptEdits", "Accept edits", ""),
        ],
        commands: vec![
            ChatCommand {
                name: "compact".into(),
                description: "Summarize the conversation to free context".into(),
                hint: "<what to keep>".into(),
            },
            ChatCommand {
                name: "review".into(),
                description: "Review the changes of this branch".into(),
                hint: String::new(),
            },
        ],
        plan: Some("Claude Max".into()),
        version: None,
    }
}

const PICTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/civet-icon.png");

const NAMES: &[&str] = &[
    "empty",
    "loading",
    "failed",
    "streaming",
    "tools",
    "diff",
    "approval",
    "approval-edit",
    "question",
    "plan",
    "plan-read-only",
    "signed-out",
    "ended",
    "terminal",
    "composer",
    "images",
    "commands",
    "opened",
    "session",
];

fn story() -> Items {
    let mut i = Items::default();
    i.user("Uploads fail for good on the first network hiccup. Make them retry.")
        .think(
            "The upload path is in storage. I should look at how parts are sent.",
            4200,
        )
        .add(tool(
            "r1",
            read("src/storage/upload.rs"),
            ChatToolState::Done,
            Some("1 use std"),
            0,
        ))
        .add(tool(
            "r2",
            read("src/storage/queue.rs"),
            ChatToolState::Done,
            Some("1 use std"),
            0,
        ))
        .add(tool(
            "r3",
            search("fn upload"),
            ChatToolState::Done,
            Some("src/storage/upload.rs:48"),
            0,
        ));
    i
}

fn fixture(name: &str) -> Result<(Items, ChatState), CmdError> {
    let mut i = Items::default();
    let state = match name {
        "empty" => state(),
        "images" => {
            i.add(user(
                "The icon looks like this:\n[Image #1]\nbut it should be as light as [Image #2] is. The numbers are in the table.",
                &[PICTURE, "/tmp/civet-uploads/gone.png", "/tmp/civet-uploads/sizes.csv"],
                ChatDelivery::Delivered,
            ))
            .say("I see it: the first one is darker.");
            state()
        }
        "failed" => {
            return Err(CmdError::new(
                "notFound",
                "The daemon has no chat with this id.",
            ));
        }
        "streaming" => {
            i = story();
            i.say("`upload` sends each part once, and any error ends the whole upload. Two things follow:\n\n- A **transient** error (a timeout, a 5xx) should be retried a few times, with a growing delay\n- The body has to be read again for each attempt, since a stream can only be sent once\n\nThis is what a part goes through now:\n\n```rust\nlet url = self.sign(&part).await?;\nlet body = part.read().await?;\nself.http.put(url).body(body).send().await?.receipt()\n```\n\n| Error | Retry |\n| --- | --- |\n| Timeout | yes |\n| 403 | no |\n")
                .add(user("Also log each attempt, please", &[], ChatDelivery::Waiting))
                .add(ChatBody::Text { text: "The signed URL lasts 15 minutes, so all attempts can use the same one. I'll put the loop in [`upload.rs`](/srv/shop/src/storage/upload.rs:48) and".into(), streaming: true });
            ChatState {
                todos: todos(),
                ..working()
            }
        }
        "tools" => {
            i.user("Check that everything still passes")
                .add(tool("c1", command("cargo test -p storage", "Run the storage tests"), ChatToolState::Done, Some("   Compiling storage v0.3.1\n    Finished `test` profile in 4.12s\n     Running unittests src/lib.rs\n\nrunning 5 tests\ntest queue::keeps_failed ... ok\ntest upload::gives_up ... ok\ntest upload::retries_twice ... ok\ntest sign::expires ... ok\ntest sign::renews ... ok\n\ntest result: ok. 5 passed; 0 failed\n"), 9400))
                .add(tool("c2", command("cargo clippy --all-targets -- -D warnings", ""), ChatToolState::Failed, Some("error: unused variable: `delay`\n  --> src/storage/upload.rs:51:13"), 2100))
                .add(tool("r9", read("src/storage/missing.rs"), ChatToolState::Failed, Some("File does not exist."), 0))
                .add(tool("a1", ChatToolDetail::Agent { description: "Find other callers of upload".into(), kind: Some("Explore".into()), prompt: s("") }, ChatToolState::Running, None, 0))
                .under(Some("a1"), tool("a1r", read("src/api/avatar.rs"), ChatToolState::Done, Some("1"), 0))
                .under(Some("a1"), tool("a1s", search("upload("), ChatToolState::Running, None, 0))
                .add(tool("w1", ChatToolDetail::Web { target: "https://docs.aws.amazon.com/AmazonS3/latest/userguide/ErrorBestPractices.html".into() }, ChatToolState::Done, Some("Best practices"), 1300))
                .add(tool("m1", ChatToolDetail::Other { server: Some("linear".into()), label: "Get issue".into(), input: s("{\n  \"id\": \"SHOP-214\"\n}") }, ChatToolState::Done, Some("Uploads retry"), 0))
                .add(tool("t1", ChatToolDetail::Todos(todos()), ChatToolState::Done, None, 0))
                .add(tool("q1", ChatToolDetail::Question(questions()), ChatToolState::Done, Some("User has answered your questions: \"What should happen when every retry fails?\"=\"Keep the part and tell the user\", \"Which errors are worth a retry?\"=\"Timeouts, 5xx answers\". You can now continue."), 0))
                .add(tool("c3", command("cargo run --bin server", "Start the server"), ChatToolState::Running, None, 0));
            ChatState {
                background: vec![ChatTask {
                    id: "b".into(),
                    title: "cargo run --bin server".into(),
                    started_ms: now() - 65_000,
                }],
                todos: todos(),
                ..working()
            }
        }
        // A whole turn: what matters is what is said.
        "session" => {
            i = story();
            i.say("`upload` sends each part once. I'll retry it there and test it against a server that fails twice.")
                .add(tool("e1", edit(), ChatToolState::Done, Some("ok"), 0))
                .add(tool("w1", ChatToolDetail::Write { path: "/srv/shop/tests/retry.rs".into(), content: s("use storage::Uploader;\n\n#[tokio::test]\nasync fn retries_twice() {}\n") }, ChatToolState::Done, None, 0))
                .think("Now the tests.", 2100)
                .add(tool("c1", command("cargo test -p storage", "Run the storage tests"), ChatToolState::Done, Some("test result: ok. 5 passed; 0 failed"), 9400))
                .say("They pass. Clippy next.")
                .add(tool("c2", command("cargo clippy --all-targets -- -D warnings", "Lint the workspace"), ChatToolState::Failed, Some("error: unused variable: `delay`\n  --> src/storage/upload.rs:51:13"), 2100))
                .say("One unused variable, which I removed.")
                .add(tool("c3", command("cargo clippy --all-targets -- -D warnings", "Lint the workspace again"), ChatToolState::Done, Some("Finished"), 3000))
                .say("Failed uploads are retried up to 4 times now. Tests and lints pass.")
                .end(ChatOutcome::Completed, 48_000);
            state()
        }
        "opened" => {
            i.add(tool(
                "a1",
                ChatToolDetail::Agent {
                    description: "Find other callers of upload".into(),
                    kind: Some("Explore".into()),
                    prompt: s(""),
                },
                ChatToolState::Done,
                Some("Two."),
                31_000,
            ))
            .under(
                Some("a1"),
                ChatBody::Text {
                    text: "I'll look for callers first.".into(),
                    streaming: false,
                },
            )
            .under(
                Some("a1"),
                tool(
                    "a1s",
                    search("upload("),
                    ChatToolState::Done,
                    Some("src/api/avatar.rs:12"),
                    0,
                ),
            )
            .under(
                Some("a1"),
                tool(
                    "a1c",
                    command("git log --oneline -3", ""),
                    ChatToolState::Done,
                    Some("3a90581 Retry\n447de6d Queue"),
                    0,
                ),
            )
            .under(
                Some("a1"),
                ChatBody::Text {
                    text: "Two callers: `avatar.rs` and `export.rs`.".into(),
                    streaming: false,
                },
            )
            .add(tool(
                "r1",
                read("src/api/avatar.rs"),
                ChatToolState::Done,
                Some("1 use std;"),
                0,
            ))
            .add(tool(
                "r2",
                read("src/api/export.rs"),
                ChatToolState::Done,
                Some("1 use std;"),
                0,
            ))
            .add(tool(
                "m1",
                ChatToolDetail::Other {
                    server: Some("linear".into()),
                    label: "Get issue".into(),
                    input: s("{\n  \"id\": \"SHOP-214\"\n}"),
                },
                ChatToolState::Done,
                Some("Uploads retry"),
                0,
            ));
            state()
        }
        "diff" => {
            i.user("Go ahead")
                .add(tool("e1", edit(), ChatToolState::Done, Some("ok"), 0))
                .add(tool("w1", ChatToolDetail::Write { path: "/srv/shop/tests/retry.rs".into(), content: s("use storage::Uploader;\n\n#[tokio::test]\nasync fn retries_twice() {\n    let server = Flaky::new(2);\n    let up = Uploader::new(server.url());\n    assert!(up.upload(part()).await.is_ok());\n}\n") }, ChatToolState::Done, None, 0))
                .say("Parts are retried now, and a test covers a server that fails twice.")
                .end(ChatOutcome::Completed, 48_000);
            state()
        }
        "approval" => {
            i = story();
            i.say("I'll run the tests first.");
            asking(
                ChatAskKind::Approval {
                    tool: "Bash".into(),
                    detail: command(
                        "cargo test -p storage --features flaky -- --nocapture 2>&1 | tail -40",
                        "Run the storage tests",
                    ),
                    reason: None,
                    always: Some("cargo test in this project".into()),
                },
                1,
            )
        }
        "approval-edit" => {
            i = story();
            asking(
                ChatAskKind::Approval {
                    tool: "Edit".into(),
                    detail: edit(),
                    reason: Some("This file is outside the folders it may edit.".into()),
                    always: Some("edits in this session".into()),
                },
                0,
            )
        }
        "question" => {
            i = story();
            asking(ChatAskKind::Question(questions()), 0)
        }
        "plan" | "plan-read-only" => {
            i = story();
            ChatState {
                read_only: name == "plan-read-only",
                ..asking(ChatAskKind::Plan { plan: PLAN.into() }, 0)
            }
        }
        "signed-out" => {
            i.user("Fix the flaky test")
                .notice(ChatNoticeKind::SignedOut, "Claude is not signed in on this host. Sign in once and send the message again.")
                .end(ChatOutcome::Failed, 900);
            ChatState {
                process: ChatProcess::Stopped,
                ..state()
            }
        }
        "ended" => {
            i.notice(
                ChatNoticeKind::Compacted,
                "Earlier messages were summarized",
            )
            .user("Fix the flaky test")
            .say("Looking at it.")
            .end(ChatOutcome::Interrupted, 3000)
            .add(user(
                "Look at this instead",
                &["/tmp/up/screenshot.png", "/tmp/up/trace.log"],
                ChatDelivery::Lost,
            ))
            .notice(ChatNoticeKind::Info, "Permissions: accept edits")
            .notice(
                ChatNoticeKind::RateLimit,
                "5 hours limit: 92% used, resets 16:00.",
            )
            .notice(
                ChatNoticeKind::Error,
                "API error 529: overloaded. It was tried 10 times.",
            )
            .end(ChatOutcome::Failed, 61_000);
            state()
        }
        "terminal" => {
            i = story();
            ChatState {
                terminal: Some(PaneId(4)),
                ..state()
            }
        }
        _ => {
            i.user("Retry failed uploads")
                .say("Done. Parts are retried up to 4 times.")
                .end(ChatOutcome::Completed, 48_000);
            state()
        }
    };
    Ok((i, state))
}

fn script(name: &str) -> Script {
    let page = fixture(name).map(|(items, state)| ChatPage {
        epoch: 1,
        rev: 1,
        reset: true,
        more_before: false,
        changes: items.0.into_iter().map(ChatChange::Item).collect(),
        state: Some(state),
        catalog: Some(catalog()),
    });
    Script {
        page,
        read: Cell::new(name == "loading"),
    }
}

async fn shot(name: &'static str, width: f32, path: PathBuf, cx: &mut gpui::AsyncApp) {
    let handle = cx.update(|cx| {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(width), px(860.)),
                cx,
            ))),
            focus: false,
            show: false,
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| {
                let info = PaneInfo {
                    worktree: (name == "session").then(|| WorktreeId("/srv/shop".into())),
                    ..pane()
                };
                let mut v = ChatView::new(Rc::new(script(name)), "h".into(), info, window, cx);
                match name {
                    "composer" => {
                        v.attach_files(&["/Users/me/Desktop/upload error.png".into()], cx);
                        v.set_draft("Now do the same for downloads.\nThey fail in the same way, see the picture.", window, cx);
                    }
                    "images" => {
                        v.type_text("Now make", window, cx);
                        let picture = std::fs::read(PICTURE).expect("the picture");
                        let picture = Image::from_bytes(ImageFormat::Png, picture);
                        let item = ClipboardItem::new_image(&picture);
                        v.paste(&item, window, cx);
                        v.type_text("look like", window, cx);
                        v.paste(&item, window, cx);
                        v.type_text("in the sidebar and everywhere else it is drawn", window, cx);
                    }
                    "commands" => v.type_text("/", window, cx),
                    "streaming" => {
                        v.set_multi_pane(true, cx);
                        v.set_draft("And update the docs", window, cx);
                        v.set_queued(vec![QueuedPrompt { id: 1, pane: PaneId(1), text: "Then open a pull request".into(), trigger: PromptTrigger::Done, created_at_ms: 0 }], cx);
                    }
                    _ => {}
                }
                v
            });
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open window")
    });
    // The page, then what it is highlighted and measured to. A window that
    // isn't shown draws only when it is told to.
    for _ in 0..4 {
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        let _ = cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    if name == "opened" {
        // Its three lines, last first: what is above stays where it is.
        for y in [86., 58., 30.] {
            let _ = cx.update_window(handle.into(), |_, window, cx| {
                let position = point(px(width / 2. - 100.), px(y));
                let button = MouseButton::Left;
                for event in [
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button,
                        click_count: 1,
                        ..Default::default()
                    }),
                    PlatformInput::MouseUp(MouseUpEvent {
                        position,
                        button,
                        click_count: 1,
                        ..Default::default()
                    }),
                ] {
                    window.dispatch_event(event, cx);
                }
            });
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let _ = cx.update_window(handle.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
    }
    let saved = cx.update_window(handle.into(), |_, window, cx| {
        let saved = kit::dev::save_frame(window, cx, &path);
        window.remove_window();
        saved
    });
    match saved {
        Ok(Ok(())) => eprintln!("wrote {}", path.display()),
        Ok(Err(err)) => eprintln!("{name}: {err:#}"),
        Err(err) => eprintln!("{name}: window gone: {err:#}"),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let only: Vec<String> = args.collect();
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            cx.set_activation_policy(ActivationPolicy::Accessory);
            gpui_component::init(cx);
            kit::assets::load_fonts(cx).ok();
            civet_app::theme::init(cx);
            cx.spawn(async move |cx| {
                for (theme, id) in [("dark", "default-dark"), ("light", "default-light")] {
                    cx.update(|cx| civet_app::theme::set(id, cx));
                    for name in NAMES {
                        if !only.is_empty() && !only.iter().any(|o| o == name) {
                            continue;
                        }
                        for (w, width) in [("wide", 1000.), ("narrow", 420.)] {
                            let file = out.join(format!("{name}-{theme}-{w}.png"));
                            shot(name, width, file, cx).await;
                        }
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
