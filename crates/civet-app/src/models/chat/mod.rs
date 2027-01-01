//! [`Chat`]: one agent chat (docs/CHAT.md) as this client has it: its
//! transcript, state and catalog, kept current by a long poll.
//!
//! The poll asks for what changed since the revision held and asks again
//! as soon as it is answered. Text that doesn't continue what is held
//! starts it over from 0. Errors are retried with a growing delay; while
//! the host is away ([`Chat::set_connected`]) nothing is asked, and the
//! poll resumes from the revision it had.

use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_proto::{
    ChatAnswer, ChatCatalog, ChatInput, ChatPage, ChatSetting, ChatState, PaneId, PaneInfo,
    TermSize, WorktreeId,
};
use futures::future::LocalBoxFuture;
use gpui::{Context, EventEmitter, Task};

use super::prompts::unknown_host;
use crate::client::Client;
use crate::logic::attachments::Attachment;
use crate::logic::chat::{Applied, Transcript};

/// How long the daemon may hold a read with nothing new.
const WAIT_MS: u32 = 25_000;
/// Between two answers with nothing in them that came at once.
const IDLE_PAUSE: Duration = Duration::from_millis(250);
/// The first retry after an error; doubles up to [`MAX_RETRY`].
const FIRST_RETRY: Duration = Duration::from_millis(500);
const MAX_RETRY: Duration = Duration::from_secs(15);

type ApiResult<T> = LocalBoxFuture<'static, Result<T, CmdError>>;

/// The daemon calls of a chat (a fake in tests).
pub trait ChatApi {
    fn read(
        &self,
        host: &str,
        pane: PaneId,
        epoch: u64,
        since: u64,
        wait_ms: u32,
    ) -> ApiResult<ChatPage>;
    fn read_before(&self, host: &str, pane: PaneId, before: u64) -> ApiResult<ChatPage>;
    fn send(&self, host: &str, pane: PaneId, input: ChatInput) -> ApiResult<()>;
    fn interrupt(&self, host: &str, pane: PaneId) -> ApiResult<()>;
    fn answer(&self, host: &str, pane: PaneId, ask: String, answer: ChatAnswer) -> ApiResult<()>;
    fn set_option(&self, host: &str, pane: PaneId, setting: ChatSetting) -> ApiResult<()>;
    /// End the process, keeping the chat.
    fn stop(&self, host: &str, pane: PaneId) -> ApiResult<()>;
    /// Hand the session to the agent's own terminal UI; its pane.
    fn open_in_terminal(&self, host: &str, pane: PaneId) -> ApiResult<PaneInfo>;
    /// The files' paths on the host, in order.
    fn upload(&self, host: &str, files: Vec<Attachment>) -> ApiResult<Vec<String>>;
    /// The contents of a file on the host, to draw an image.
    fn read_file(&self, host: &str, path: &str) -> ApiResult<Vec<u8>>;
    /// Every file of a worktree, for `@` mentions.
    fn list_files(&self, host: &str, worktree: WorktreeId) -> ApiResult<Vec<String>>;
}

/// The size a chat's terminal starts at; the pane view fits it.
const TERMINAL_SIZE: TermSize = TermSize::new(80, 24);

impl ChatApi for Client {
    fn read(
        &self,
        host: &str,
        pane: PaneId,
        epoch: u64,
        since: u64,
        wait_ms: u32,
    ) -> ApiResult<ChatPage> {
        if let Some(e) = unknown_host(self, host) {
            return e;
        }
        let host = host.to_owned();
        Box::pin(
            self.call(
                move |h| async move { h.read_chat(&host, pane, epoch, since, wait_ms).await },
            ),
        )
    }

    fn read_before(&self, host: &str, pane: PaneId, before: u64) -> ApiResult<ChatPage> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.read_chat_before(&host, pane, before).await }))
    }

    fn send(&self, host: &str, pane: PaneId, input: ChatInput) -> ApiResult<()> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.send_chat(&host, pane, input).await }))
    }

    fn interrupt(&self, host: &str, pane: PaneId) -> ApiResult<()> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.interrupt_chat(&host, pane).await }))
    }

    fn answer(&self, host: &str, pane: PaneId, ask: String, answer: ChatAnswer) -> ApiResult<()> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.answer_chat(&host, pane, ask, answer).await }))
    }

    fn set_option(&self, host: &str, pane: PaneId, setting: ChatSetting) -> ApiResult<()> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.set_chat_option(&host, pane, setting).await }))
    }

    fn stop(&self, host: &str, pane: PaneId) -> ApiResult<()> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move { h.stop_chat(&host, pane).await }))
    }

    fn open_in_terminal(&self, host: &str, pane: PaneId) -> ApiResult<PaneInfo> {
        let host = host.to_owned();
        Box::pin(self.call(move |h| async move {
            h.open_chat_in_terminal(&host, pane, TERMINAL_SIZE).await
        }))
    }

    fn upload(&self, host: &str, files: Vec<Attachment>) -> ApiResult<Vec<String>> {
        Box::pin(self.upload_attachments(host, files))
    }

    fn read_file(&self, host: &str, path: &str) -> ApiResult<Vec<u8>> {
        let (host, path) = (host.to_owned(), path.to_owned());
        Box::pin(self.call(move |h| async move { h.read_host_file(&host, path).await }))
    }

    fn list_files(&self, host: &str, worktree: WorktreeId) -> ApiResult<Vec<String>> {
        let host = host.to_owned();
        Box::pin(
            self.call(
                move |h| async move { h.list_all_files(&host, worktree).await.map(|l| l.paths) },
            ),
        )
    }
}

/// What changed in a [`Chat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatUpdate {
    /// Items (all of them after a reset).
    Items(Applied),
    /// Older items came before the ones held.
    Older,
    /// The state, the catalog, or the link to the daemon.
    State,
}

/// One chat, mirrored.
pub struct Chat {
    api: Rc<dyn ChatApi>,
    host: String,
    pane: PaneId,
    epoch: u64,
    rev: u64,
    transcript: Transcript,
    state: ChatState,
    catalog: ChatCatalog,
    /// The daemon has answered once.
    loaded: bool,
    connected: bool,
    /// Why the last read failed; None once one works.
    error: Option<CmdError>,
    /// Counts what makes a page of older items on its way useless.
    generation: u64,
    poll: Option<Task<()>>,
    older: Option<Task<()>>,
}

impl EventEmitter<ChatUpdate> for Chat {}

impl std::fmt::Debug for Chat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chat")
            .field("host", &self.host)
            .field("pane", &self.pane)
            .field("rev", &self.rev)
            .field("items", &self.transcript.len())
            .finish_non_exhaustive()
    }
}

impl Chat {
    /// The chat `pane` on `host`, which is connected; reads it right away.
    pub fn new(api: Rc<dyn ChatApi>, host: String, pane: PaneId, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            api,
            host,
            pane,
            epoch: 0,
            rev: 0,
            transcript: Transcript::default(),
            state: ChatState::default(),
            catalog: ChatCatalog::default(),
            loaded: false,
            connected: true,
            error: None,
            generation: 0,
            poll: None,
            older: None,
        };
        this.start(cx);
        this
    }

    pub fn api(&self) -> &Rc<dyn ChatApi> {
        &self.api
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn pane(&self) -> PaneId {
        self.pane
    }

    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    pub fn state(&self) -> &ChatState {
        &self.state
    }

    pub fn catalog(&self) -> &ChatCatalog {
        &self.catalog
    }

    /// Whether the daemon has answered once.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn connected(&self) -> bool {
        self.connected
    }

    /// Why reading fails, while it does.
    pub fn error(&self) -> Option<&CmdError> {
        self.error.as_ref()
    }

    /// Whether a turn runs.
    pub fn working(&self) -> bool {
        self.state.turn_started_ms.is_some()
    }

    pub fn loading_older(&self) -> bool {
        self.older.is_some()
    }

    /// The host connected or dropped.
    pub fn set_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        if connected {
            self.start(cx);
        } else {
            self.poll = None;
            self.older = None;
            self.generation += 1;
        }
        cx.emit(ChatUpdate::State);
        cx.notify();
    }

    /// Reads again now, after an error ended or slowed the poll.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if self.connected {
            self.start(cx);
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.poll = Some(cx.spawn(async move |this, cx| {
            let mut retry = FIRST_RETRY;
            loop {
                let Ok((since, read)) = this.update(cx, |c, _| {
                    // The first answer (and the one after an error) comes at
                    // once, even with nothing in it.
                    let settled = c.loaded && c.error.is_none();
                    let wait = if settled { WAIT_MS } else { 0 };
                    let read = c.api.read(&c.host, c.pane, c.epoch, c.rev, wait);
                    (c.rev, read)
                }) else {
                    return;
                };
                let asked = cx.background_executor().now();
                let answer = read.await;
                let quick = cx.background_executor().now() - asked < IDLE_PAUSE;
                let Ok(next) = this.update(cx, |c, cx| match answer {
                    Ok(page) => c.apply(since, page, cx),
                    Err(e) => c.failed(e, cx),
                }) else {
                    return;
                };
                match next {
                    Next::Read => retry = FIRST_RETRY,
                    Next::Idle if quick => cx.background_executor().timer(IDLE_PAUSE).await,
                    Next::Idle => {}
                    Next::Retry => {
                        cx.background_executor().timer(retry).await;
                        retry = (retry * 2).min(MAX_RETRY);
                    }
                    Next::Stop => return,
                }
            }
        }));
    }

    fn apply(&mut self, since: u64, page: ChatPage, cx: &mut Context<Self>) -> Next {
        let first = !self.loaded;
        let recovered = self.error.take().is_some();
        let applied = match self.transcript.apply(since, &page) {
            Ok(a) => a,
            Err(_) => {
                tracing::warn!(pane = %self.pane, since, "chat text out of step; reading it again");
                self.rev = 0;
                // Twice in a row is a daemon that never adds up: slow down.
                return if since == 0 { Next::Retry } else { Next::Read };
            }
        };
        let idle = page.changes.is_empty()
            && page.state.is_none()
            && page.catalog.is_none()
            && page.rev == since;
        self.epoch = page.epoch;
        self.rev = page.rev;
        self.loaded = true;
        if applied.reset {
            self.generation += 1;
            self.older = None;
        }
        let state = first || recovered || page.state.is_some() || page.catalog.is_some();
        if let Some(s) = page.state {
            self.state = s;
        }
        if let Some(c) = page.catalog {
            self.catalog = c;
        }
        if applied != Applied::default() {
            cx.emit(ChatUpdate::Items(applied));
            cx.notify();
        }
        if state {
            cx.emit(ChatUpdate::State);
            cx.notify();
        }
        if idle { Next::Idle } else { Next::Read }
    }

    fn failed(&mut self, e: CmdError, cx: &mut Context<Self>) -> Next {
        tracing::warn!(pane = %self.pane, error = %e, "read chat");
        // The chat is gone, or the daemon has none: asking again won't help.
        let stop = matches!(e.code.as_str(), "notFound" | "unsupported");
        if self.error.as_ref() != Some(&e) {
            self.error = Some(e);
            cx.emit(ChatUpdate::State);
            cx.notify();
        }
        if stop { Next::Stop } else { Next::Retry }
    }

    /// Fetches the page before the oldest item held, if there is one and
    /// none is on its way.
    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        let Some(before) = self.transcript.oldest() else {
            return;
        };
        if self.older.is_some() || !self.connected || !self.transcript.more_before() {
            return;
        }
        let read = self.api.read_before(&self.host, self.pane, before);
        let generation = self.generation;
        self.older = Some(cx.spawn(async move |this, cx| {
            let page = read.await;
            if page.is_err() {
                // The view asks again while its top shows: not at once.
                cx.background_executor().timer(FIRST_RETRY * 4).await;
            }
            let _ = this.update(cx, |c, cx| {
                if c.generation != generation {
                    return;
                }
                c.older = None;
                match page {
                    Ok(page) => {
                        c.transcript.prepend(&page);
                        cx.emit(ChatUpdate::Older);
                    }
                    Err(e) => tracing::warn!(pane = %c.pane, error = %e, "read older chat items"),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// What the poll does after an answer.
enum Next {
    Read,
    /// Nothing changed.
    Idle,
    Retry,
    Stop,
}

#[cfg(test)]
pub(crate) mod tests;
