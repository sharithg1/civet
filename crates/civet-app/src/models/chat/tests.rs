//! The long poll over a scripted daemon.

use std::cell::RefCell;
use std::collections::VecDeque;

use civet_proto::{ChatBody, ChatChange, ChatItem};
use futures::channel::oneshot;
use gpui::{AppContext as _, Entity, TestAppContext};

use super::*;

type Answer = Result<ChatPage, CmdError>;

/// A daemon that answers reads from a script and waits when it runs out;
/// everything asked of it is recorded.
#[derive(Default)]
pub(crate) struct FakeChat {
    /// `(epoch, since, wait_ms)` of each read.
    pub reads: RefCell<Vec<(u64, u64, u32)>>,
    answers: RefCell<VecDeque<Answer>>,
    waiting: RefCell<Option<oneshot::Sender<Answer>>>,
    pub older: RefCell<VecDeque<Answer>>,
    pub befores: RefCell<Vec<u64>>,
    pub sent: RefCell<Vec<ChatInput>>,
    pub answered: RefCell<Vec<(String, ChatAnswer)>>,
    pub options: RefCell<Vec<ChatSetting>>,
    pub interrupts: RefCell<usize>,
    pub stops: RefCell<usize>,
    pub uploads: RefCell<Vec<String>>,
    pub files: RefCell<Vec<String>>,
    /// What each file read holds, and the paths asked for.
    pub contents: RefCell<std::collections::HashMap<String, Vec<u8>>>,
    pub file_reads: RefCell<Vec<String>>,
    /// The next upload waits for this.
    pub hold_upload: RefCell<Option<oneshot::Receiver<()>>>,
    /// Fails the next calls that change something.
    pub fail: RefCell<Option<CmdError>>,
}

impl FakeChat {
    /// Answers the read that waits, or the next one.
    pub fn push(&self, answer: Answer) {
        match self.waiting.borrow_mut().take() {
            Some(tx) => {
                let _ = tx.send(answer);
            }
            None => self.answers.borrow_mut().push_back(answer),
        }
    }

    fn done(&self) -> ApiResult<()> {
        let r = match self.fail.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        };
        Box::pin(async move { r })
    }
}

impl ChatApi for FakeChat {
    fn read(
        &self,
        _: &str,
        _: PaneId,
        epoch: u64,
        since: u64,
        wait_ms: u32,
    ) -> ApiResult<ChatPage> {
        self.reads.borrow_mut().push((epoch, since, wait_ms));
        if let Some(a) = self.answers.borrow_mut().pop_front() {
            return Box::pin(async move { a });
        }
        let (tx, rx) = oneshot::channel();
        *self.waiting.borrow_mut() = Some(tx);
        Box::pin(async move { rx.await.unwrap_or_else(|_| Err(CmdError::new("gone", ""))) })
    }

    fn read_before(&self, _: &str, _: PaneId, before: u64) -> ApiResult<ChatPage> {
        self.befores.borrow_mut().push(before);
        let a = self.older.borrow_mut().pop_front();
        Box::pin(async move { a.unwrap_or_else(|| Ok(page(0, Vec::new()))) })
    }

    fn send(&self, _: &str, _: PaneId, input: ChatInput) -> ApiResult<()> {
        self.sent.borrow_mut().push(input);
        self.done()
    }

    fn interrupt(&self, _: &str, _: PaneId) -> ApiResult<()> {
        *self.interrupts.borrow_mut() += 1;
        self.done()
    }

    fn answer(&self, _: &str, _: PaneId, ask: String, answer: ChatAnswer) -> ApiResult<()> {
        self.answered.borrow_mut().push((ask, answer));
        self.done()
    }

    fn set_option(&self, _: &str, _: PaneId, setting: ChatSetting) -> ApiResult<()> {
        self.options.borrow_mut().push(setting);
        self.done()
    }

    fn stop(&self, _: &str, _: PaneId) -> ApiResult<()> {
        *self.stops.borrow_mut() += 1;
        self.done()
    }

    fn open_in_terminal(&self, _: &str, _: PaneId) -> ApiResult<PaneInfo> {
        let info = crate::logic::worktree_view::tests::pane(99).info;
        Box::pin(async move { Ok(info) })
    }

    fn upload(&self, _: &str, files: Vec<Attachment>) -> ApiResult<Vec<String>> {
        let paths: Vec<String> = files.iter().map(|f| format!("/up/{}", f.name)).collect();
        self.uploads.borrow_mut().extend(paths.clone());
        let done = self.done();
        let held = self.hold_upload.borrow_mut().take();
        Box::pin(async move {
            if let Some(held) = held {
                let _ = held.await;
            }
            done.await.map(|()| paths)
        })
    }

    fn read_file(&self, _: &str, path: &str) -> ApiResult<Vec<u8>> {
        self.file_reads.borrow_mut().push(path.to_owned());
        let data = self.contents.borrow().get(path).cloned();
        Box::pin(async move { data.ok_or_else(|| CmdError::new("notFound", "")) })
    }

    fn list_files(&self, _: &str, _: WorktreeId) -> ApiResult<Vec<String>> {
        let files = self.files.borrow().clone();
        Box::pin(async move { Ok(files) })
    }
}

/// A page that ends at `rev`, of epoch 1.
pub(crate) fn page(rev: u64, changes: Vec<ChatChange>) -> ChatPage {
    ChatPage {
        epoch: 1,
        rev,
        reset: false,
        more_before: false,
        changes,
        state: None,
        catalog: None,
    }
}

pub(crate) fn item(id: u64, body: ChatBody) -> ChatItem {
    ChatItem {
        id,
        parent: None,
        at_ms: 1_700_000_000_000 + id,
        body,
    }
}

pub(crate) fn text(id: u64, text: &str) -> ChatChange {
    ChatChange::Item(item(
        id,
        ChatBody::Text {
            text: text.into(),
            streaming: true,
        },
    ))
}

fn append(id: u64, at: usize, text: &str) -> ChatChange {
    ChatChange::Append {
        id,
        at: at as u64,
        text: text.into(),
    }
}

fn open(cx: &mut TestAppContext) -> (Rc<FakeChat>, Entity<Chat>) {
    let api = Rc::new(FakeChat::default());
    let chat = cx.new(|cx| Chat::new(api.clone(), "h".into(), PaneId(1), cx));
    cx.run_until_parked();
    (api, chat)
}

fn texts(chat: &Entity<Chat>, cx: &TestAppContext) -> Vec<String> {
    chat.read_with(cx, |c, _| {
        c.transcript()
            .items()
            .map(|i| match &i.body {
                ChatBody::Text { text, .. } => text.clone(),
                b => format!("{b:?}"),
            })
            .collect()
    })
}

#[gpui::test]
fn it_reads_on_from_what_it_has(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    chat.read_with(cx, |c, _| assert!(!c.loaded()));
    let mut p = page(5, vec![text(1, "Hel")]);
    p.state = Some(ChatState {
        turn_started_ms: Some(1),
        ..ChatState::default()
    });
    api.push(Ok(p));
    cx.run_until_parked();
    chat.read_with(cx, |c, _| assert!(c.loaded() && c.working()));
    api.push(Ok(page(6, vec![append(1, 3, "lo")])));
    cx.run_until_parked();
    api.push(Ok(page(7, vec![append(1, 5, "!"), text(2, "b")])));
    cx.run_until_parked();
    assert_eq!(texts(&chat, cx), ["Hello!", "b"]);
    assert_eq!(
        *api.reads.borrow(),
        [(0, 0, 0), (1, 5, WAIT_MS), (1, 6, WAIT_MS), (1, 7, WAIT_MS)],
        "the first read doesn't wait; the rest do, each from the last revision"
    );
}

#[gpui::test]
fn text_out_of_step_is_read_again_from_the_start(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    api.push(Ok(page(5, vec![text(1, "Hel")])));
    cx.run_until_parked();
    api.push(Ok(page(9, vec![append(1, 7, "?")])));
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().last(), Some(&(1, 0, WAIT_MS)));
    let mut p = page(9, vec![text(1, "Hello, w?")]);
    p.reset = true;
    api.push(Ok(p));
    cx.run_until_parked();
    assert_eq!(texts(&chat, cx), ["Hello, w?"]);
    assert_eq!(api.reads.borrow().last(), Some(&(1, 9, WAIT_MS)));
}

#[gpui::test]
fn another_epoch_starts_over(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    api.push(Ok(page(5, vec![text(1, "a"), text(2, "b")])));
    cx.run_until_parked();
    let mut p = page(3, vec![text(2, "b2")]);
    (p.epoch, p.reset, p.more_before) = (2, true, true);
    api.push(Ok(p));
    cx.run_until_parked();
    assert_eq!(texts(&chat, cx), ["b2"]);
    assert_eq!(api.reads.borrow().last(), Some(&(2, 3, WAIT_MS)));
}

#[gpui::test]
fn it_stops_while_the_host_is_away_and_resumes_where_it_was(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    api.push(Ok(page(5, vec![text(1, "a")])));
    cx.run_until_parked();
    chat.update(cx, |c, cx| c.set_connected(false, cx));
    let asked = api.reads.borrow().len();
    // The read that waited is let go; its answer changes nothing.
    api.push(Ok(page(6, vec![text(2, "late")])));
    cx.executor().advance_clock(MAX_RETRY * 2);
    cx.run_until_parked();
    assert_eq!(texts(&chat, cx), ["a"]);
    assert_eq!(api.reads.borrow().len(), asked);
    chat.update(cx, |c, cx| c.set_connected(true, cx));
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().last(), Some(&(1, 5, WAIT_MS)));
}

#[gpui::test]
fn errors_are_retried_with_a_growing_delay(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    for _ in 0..2 {
        api.push(Err(CmdError::transport("lost")));
    }
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().len(), 1);
    chat.read_with(cx, |c, _| assert_eq!(c.error().unwrap().message, "lost"));
    cx.executor().advance_clock(FIRST_RETRY);
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().len(), 2);
    cx.executor().advance_clock(FIRST_RETRY);
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().len(), 2, "twice as long now");
    cx.executor().advance_clock(FIRST_RETRY);
    cx.run_until_parked();
    api.push(Ok(page(1, vec![text(1, "a")])));
    cx.run_until_parked();
    chat.read_with(cx, |c, _| assert!(c.error().is_none() && c.loaded()));
    // A chat that is gone isn't asked for again.
    api.push(Err(CmdError::new("notFound", "no pane")));
    cx.run_until_parked();
    let asked = api.reads.borrow().len();
    cx.executor().advance_clock(MAX_RETRY * 4);
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().len(), asked);
}

#[gpui::test]
fn dropping_it_ends_the_poll(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    drop(chat);
    cx.update(|_| ());
    api.push(Ok(page(5, vec![text(1, "a")])));
    cx.run_until_parked();
    assert_eq!(api.reads.borrow().len(), 1);
}

#[gpui::test]
fn older_items_are_paged_in_once(cx: &mut TestAppContext) {
    let (api, chat) = open(cx);
    let mut p = page(5, vec![text(10, "ten")]);
    p.more_before = true;
    api.push(Ok(p));
    cx.run_until_parked();
    api.older
        .borrow_mut()
        .push_back(Ok(page(0, vec![text(8, "eight"), text(9, "nine")])));
    chat.update(cx, |c, cx| {
        c.load_older(cx);
        c.load_older(cx);
    });
    cx.run_until_parked();
    assert_eq!(*api.befores.borrow(), [10]);
    assert_eq!(texts(&chat, cx), ["eight", "nine", "ten"]);
    chat.update(cx, |c, cx| c.load_older(cx));
    assert_eq!(api.befores.borrow().len(), 1, "that was the first page");
}
