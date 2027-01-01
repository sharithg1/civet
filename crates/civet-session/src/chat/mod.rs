//! Agent chats (docs/CHAT.md): conversations with an agent that runs
//! headless, kept as a log clients read.
//!
//! * [`claude`]: the agent's protocol, command line and transcripts.
//! * [`conversation`]: what the protocol means for the log and the state.
//! * [`log`]: items and revisions, and pages of them.
//! * [`store`]: the chat on disk.
//! * [`process`]: the child process and its threads.
//!
//! Here: [`Chat`], which puts them together, and is to the manager what
//! [`crate::pane::Pane`] is for terminals. Its lock is only held for work in
//! memory and small writes to its own files; lines for the agent go through
//! a writer thread, so an agent that does not read blocks nobody.

mod claude;
mod conversation;
mod log;
mod process;
mod store;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use civet_proto::{
    AgentStatus, AgentStatusEvent, AgentStatusSource, ChatAnswer, ChatInput, ChatPage, ChatProcess,
    ChatSession, ChatSetting, ChatState, ClientId, CommandSpec, Event, KillSignal,
    MAX_CHAT_WAIT_MS, MAX_PROMPT_BYTES, PaneId, PaneInfo, TermSize, WorktreeId, now_ms,
    without_image_marks,
};
use tokio::sync::{broadcast, watch};

use crate::hooks::HookFiles;
use crate::pane::lock;
use crate::{SessionError, sys, transcripts};
use claude::{Command, Image, Launch, UserCommand};
use conversation::{AnswerError, Conversation, Effect};
use process::Process;
use store::{Meta, Store};

pub(crate) use claude::{is_session_id, resumed_session};
pub(crate) use conversation::title_from;

/// Changes this close together are one answer to a reader that waits.
const COALESCE: Duration = Duration::from_millis(40);
/// How often what changed is written to disk.
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// A process asked to end that is still there gets SIGKILL.
const KILL_AFTER: Duration = Duration::from_secs(3);
/// Longest wait for a process to end before something else is done.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// Larger images are given as paths: the API takes 5 MB of base64.
const MAX_IMAGE_BYTES: u64 = 3_750_000;
/// Most files with one message.
const MAX_FILES: usize = 50;
/// Most sessions listed.
const MAX_SESSIONS: usize = 200;

type WorktreeEnv = dyn Fn(&WorktreeId) -> Vec<(String, String)> + Send + Sync;

/// What every chat gets from the manager.
pub(crate) struct Host {
    pub(crate) events: broadcast::Sender<Event>,
    pub(crate) shell: String,
    pub(crate) hook_files: HookFiles,
    pub(crate) state_dir: PathBuf,
    /// See [`crate::SessionConfig::chat_idle_stop`].
    pub(crate) idle_stop: Duration,
    /// See [`crate::SessionConfig::chat_interrupt_grace`].
    pub(crate) interrupt_grace: Duration,
    /// See [`crate::SessionConfig::claude_projects`].
    pub(crate) projects: Option<PathBuf>,
    /// The environment a worktree adds. Blocks (files, ports).
    pub(crate) worktree_env: Box<WorktreeEnv>,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host").finish_non_exhaustive()
    }
}

/// What a new chat is.
#[derive(Debug)]
pub(crate) struct NewChat {
    pub(crate) worktree: Option<WorktreeId>,
    pub(crate) cwd: PathBuf,
    pub(crate) command: CommandSpec,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) title: Option<String>,
    pub(crate) read_only: bool,
    pub(crate) resume: Option<String>,
}

/// See the module docs.
#[derive(Debug)]
pub(crate) struct Chat {
    pub(crate) id: PaneId,
    pub(crate) worktree: Option<WorktreeId>,
    created_at_ms: u64,
    cwd: PathBuf,
    spec: CommandSpec,
    command: UserCommand,
    env: Vec<(String, String)>,
    host: Arc<Host>,
    inner: Mutex<Inner>,
    /// Marked at every change.
    news: watch::Sender<()>,
}

#[derive(Debug)]
struct Inner {
    conv: Conversation,
    title: String,
    titled: bool,
    /// See [`Meta::named`].
    named: bool,
    /// The agent is making a name.
    naming: bool,
    established: bool,
    model: Option<String>,
    process: Option<Process>,
    /// Of the next process; what an older one still says is ignored.
    generation: u64,
    changed: Instant,
    saved: Instant,
    /// The last save failed.
    unsaved: bool,
    idle_since: Option<Instant>,
    /// The session is being handed to a terminal, or read back from one.
    handing: bool,
    closed: bool,
    store: Store,
}

fn invalid(msg: impl Into<String>) -> SessionError {
    SessionError::InvalidArgument(msg.into())
}

fn new_epoch() -> u64 {
    // Never 0, which clients send when they have nothing.
    let random = ClientId::generate().map_or_else(
        |_| now_ms(),
        |c| u64::from_le_bytes(c.0[..8].try_into().unwrap_or_default()),
    );
    random.max(1)
}

/// A random (version 4) UUID.
fn new_uuid() -> Result<String, SessionError> {
    let mut b = ClientId::generate()
        .map_err(|e| SessionError::Io(std::io::Error::other(e.to_string())))?
        .0;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h = hex::encode(b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

impl Chat {
    pub(crate) fn create(id: PaneId, new: NewChat, host: Arc<Host>) -> Result<Self, SessionError> {
        let command = UserCommand::new(&new.command, new.read_only).map_err(invalid)?;
        let state = ChatState {
            session: new.resume.clone(),
            read_only: new.read_only,
            mode: new.read_only.then(|| "plan".to_owned()),
            ..ChatState::default()
        };
        let bypass = !new.read_only && command.bypass();
        let conv = Conversation::new(
            new_epoch(),
            state,
            Default::default(),
            bypass,
            AgentStatus::Idle,
        );
        let title = new.title.filter(|t| !t.trim().is_empty());
        let now = Instant::now();
        Ok(Self {
            id,
            worktree: new.worktree,
            created_at_ms: now_ms(),
            cwd: new.cwd,
            spec: new.command,
            command,
            env: new.env,
            inner: Mutex::new(Inner {
                conv,
                titled: title.is_some(),
                named: title.is_some(),
                naming: false,
                title: title.unwrap_or_else(|| "claude".into()),
                established: new.resume.is_some(),
                model: None,
                process: None,
                generation: 0,
                changed: now,
                saved: now,
                unsaved: false,
                idle_since: None,
                handing: false,
                closed: false,
                store: Store::create(&host.state_dir, id)?,
            }),
            host,
            news: watch::Sender::new(()),
        })
    }

    /// Chats an earlier daemon left, and the ids they (also unreadable
    /// ones) use.
    pub(crate) fn restore_all(host: &Arc<Host>) -> (Vec<Arc<Self>>, Vec<PaneId>) {
        let ids = Store::ids(&host.state_dir);
        let chats = ids
            .iter()
            .filter_map(|&id| match Self::restore(id, host.clone()) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(pane = id.0, error = %e, "a chat could not be restored");
                    None
                }
            })
            .collect();
        (chats, ids)
    }

    fn restore(id: PaneId, host: Arc<Host>) -> Result<Arc<Self>, SessionError> {
        let (store, meta, items) = Store::load(&host.state_dir, id)?;
        let command = UserCommand::new(&meta.command, meta.state.read_only).map_err(invalid)?;
        let bypass = !meta.state.read_only && command.bypass();
        let from_terminal = meta.state.terminal.is_some();
        let mut conv =
            Conversation::new(new_epoch(), meta.state, meta.catalog, bypass, meta.status);
        conv.restore(meta.models, meta.todos, items);
        let now = Instant::now();
        let chat = Arc::new(Self {
            id,
            worktree: meta.worktree,
            created_at_ms: meta.created_at_ms,
            cwd: PathBuf::from(meta.cwd),
            spec: meta.command,
            command,
            env: meta.env,
            inner: Mutex::new(Inner {
                conv,
                title: meta.title,
                titled: meta.titled,
                named: meta.named,
                naming: false,
                established: meta.established,
                model: meta.model,
                process: None,
                generation: 0,
                changed: now,
                saved: now,
                unsaved: false,
                idle_since: None,
                handing: false,
                closed: false,
                store,
            }),
            host,
            news: watch::Sender::new(()),
        });
        // The terminal ended with the old daemon.
        if from_terminal {
            chat.take_back();
        }
        Ok(chat)
    }

    // ---- as a pane ---------------------------------------------------------

    pub(crate) fn info(&self) -> PaneInfo {
        let i = lock(&self.inner);
        PaneInfo {
            id: self.id,
            worktree: self.worktree.clone(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            command: self.command.display(),
            title: i.title.clone(),
            size: TermSize {
                cols: 0,
                rows: 0,
                pixel_width: 0,
                pixel_height: 0,
            },
            agent: Some("claude".into()),
            status: i.conv.status(),
            exit_code: None,
            exited: false,
            created_at_ms: self.created_at_ms,
            // Whether it has a process (docs/INTERFACES.md): there is no
            // screen to number.
            state: u64::from(i.process.is_some()),
        }
    }

    pub(crate) fn status(&self) -> AgentStatus {
        lock(&self.inner).conv.status()
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        lock(&self.inner).process.as_ref()?.pid()
    }

    /// The session it has, unless a terminal has it now.
    pub(crate) fn session(&self) -> Option<String> {
        lock(&self.inner).conv.log.state().session.clone()
    }

    pub(crate) fn terminal(&self) -> Option<PaneId> {
        lock(&self.inner).conv.log.state().terminal
    }

    fn emit(&self, e: Event) {
        let _ = self.host.events.send(e);
    }

    /// Mark a change and do what `effects` say.
    fn changed(&self, i: &mut Inner, effects: Vec<Effect>, before: AgentStatus) {
        let mut previous = before;
        for e in effects {
            match e {
                Effect::Send(line) => {
                    if let Some(p) = &i.process {
                        p.send(line);
                    }
                }
                Effect::Status(status, message) => {
                    self.emit(Event::AgentStatus(AgentStatusEvent {
                        pane: self.id,
                        status,
                        previous,
                        source: AgentStatusSource::Hook,
                        message,
                        at_ms: now_ms(),
                    }));
                    previous = status;
                }
                Effect::SessionLost => {
                    i.established = false;
                    i.conv.log.update_state(|s| s.session = None);
                }
            }
        }
        i.changed = Instant::now();
        self.news.send_modify(|()| {});
    }

    /// Run `f` on the conversation.
    fn with<T>(&self, i: &mut Inner, f: impl FnOnce(&mut Conversation) -> (T, Vec<Effect>)) -> T {
        let before = i.conv.status();
        let (out, effects) = f(&mut i.conv);
        self.changed(i, effects, before);
        out
    }

    fn open(&self) -> Result<MutexGuard<'_, Inner>, SessionError> {
        let i = lock(&self.inner);
        if i.closed {
            return Err(SessionError::NotFound(self.id.to_string()));
        }
        Ok(i)
    }

    // ---- reading -----------------------------------------------------------

    /// What changed after `since`; waits up to `wait_ms` for a change.
    pub(crate) async fn read(
        &self,
        epoch: u64,
        since: u64,
        wait_ms: u32,
    ) -> Result<ChatPage, SessionError> {
        let wait = Duration::from_millis(wait_ms.min(MAX_CHAT_WAIT_MS).into());
        let deadline = tokio::time::Instant::now() + wait;
        let mut news = self.news.subscribe();
        loop {
            news.mark_unchanged();
            let young = {
                let mut i = self.open()?;
                let age = i.changed.elapsed();
                if i.conv.log.has_news(epoch, since) {
                    if since == 0 || wait.is_zero() || age >= COALESCE {
                        return Ok(i.conv.log.read(epoch, since));
                    }
                    Some(COALESCE - age)
                } else if tokio::time::Instant::now() >= deadline {
                    return Ok(i.conv.log.read(epoch, since));
                } else {
                    None
                }
            };
            match young {
                Some(rest) => {
                    tokio::time::sleep(rest).await;
                    return Ok(self.open()?.conv.log.read(epoch, since));
                }
                None => {
                    let _ = tokio::time::timeout_at(deadline, news.changed()).await;
                }
            }
        }
    }

    pub(crate) fn read_before(&self, before: u64) -> Result<ChatPage, SessionError> {
        Ok(self.open()?.conv.log.before(before))
    }

    // ---- talking -----------------------------------------------------------

    /// Send a message; starts the process if there is none. `Busy` while one
    /// is ending.
    pub(crate) fn send(self: &Arc<Self>, input: ChatInput) -> Result<(), SessionError> {
        let input = check_input(input)?;
        let images = read_images(&input.files)?;
        let uuid = new_uuid()?;
        let line = claude::user_message(&uuid, input.text.trim_end(), &input.files, &images);
        let mut i = self.open()?;
        if i.conv.log.state().terminal.is_some() || i.handing {
            return Err(invalid(
                "this conversation is open in a terminal; end that to go on here",
            ));
        }
        if i.process.as_ref().is_some_and(Process::is_ending) {
            return Err(SessionError::Busy("the agent is just ending".into()));
        }
        if i.process.is_none() {
            self.start(&mut i)?;
        }
        if !i.titled
            && let Some(title) = title_from(&input.text)
        {
            self.set_title(&mut i, title);
        }
        let naming = self.ask_name(&mut i, &input.text);
        self.with(&mut i, |c| {
            let mut effects = c.prompt(now_ms(), &uuid, input);
            effects.push(Effect::Send(line));
            effects.extend(naming.map(Effect::Send));
            ((), effects)
        });
        Ok(())
    }

    fn set_title(&self, i: &mut Inner, title: String) {
        i.titled = true;
        if i.title != title {
            i.title.clone_from(&title);
            self.emit(Event::PaneTitle {
                pane: self.id,
                title,
            });
        }
    }

    /// The line that asks for a name after this message, if there is none:
    /// until it comes, the message is the title. A command says too little.
    fn ask_name(&self, i: &mut Inner, text: &str) -> Option<String> {
        let text = without_image_marks(text);
        let text = text.trim();
        if i.named || i.naming || text.is_empty() || text.starts_with('/') {
            return None;
        }
        let session = i.conv.log.state().session.as_deref()?;
        let line = claude::generate_title(session, text);
        i.naming = true;
        Some(line)
    }

    /// What `e` says about the chat's name.
    fn on_name(&self, i: &mut Inner, e: &claude::Event) {
        let title = match e {
            claude::Event::Cleared => {
                // The next message names the new conversation.
                (i.titled, i.named, i.naming) = (false, false, false);
                return;
            }
            claude::Event::Named { title, .. } => title,
            claude::Event::TitleMade { session, title } => {
                // Not one for what was cleared, or renamed meanwhile.
                if !i.naming || i.conv.log.state().session.as_ref() != Some(session) {
                    return;
                }
                i.naming = false;
                match title {
                    Some(t) if !i.named => t,
                    // The next message asks again.
                    _ => return,
                }
            }
            _ => return,
        };
        if let Some(title) = title_from(title) {
            i.named = true;
            self.set_title(i, title);
        }
    }

    /// As [`Self::send`], after a process that is ending.
    pub(crate) async fn send_waiting(
        self: &Arc<Self>,
        input: ChatInput,
    ) -> Result<(), SessionError> {
        let ending = lock(&self.inner)
            .process
            .as_ref()
            .is_some_and(Process::is_ending);
        if ending {
            self.stopped().await?;
        }
        let this = self.clone();
        // Reads the images.
        tokio::task::spawn_blocking(move || this.send(input))
            .await
            .map_err(|e| SessionError::Io(std::io::Error::other(e)))?
    }

    /// Resolves once there is no process.
    async fn stopped(&self) -> Result<(), SessionError> {
        let mut news = self.news.subscribe();
        let wait = async {
            loop {
                news.mark_unchanged();
                if lock(&self.inner).process.is_none() {
                    return;
                }
                if news.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::time::timeout(STOP_WAIT, wait)
            .await
            .map_err(|_| SessionError::Busy("the agent does not end".into()))
    }

    fn start(self: &Arc<Self>, i: &mut Inner) -> Result<(), SessionError> {
        if !i.established {
            // A new one each time: one that was used but failed is taken.
            let id = new_uuid()?;
            i.conv.log.update_state(|s| s.session = Some(id));
        }
        let state = i.conv.log.state();
        let command = self.command.headless(&Launch {
            session: state.session.as_deref().unwrap_or_default(),
            resume: i.established,
            read_only: state.read_only,
            mode: state.mode.as_deref(),
            model: i.model.as_deref(),
        });
        i.generation += 1;
        let p = Process::start(self.clone(), i.generation, command)?;
        p.send(claude::initialize());
        i.process = Some(p);
        i.idle_since = None;
        i.naming = false;
        i.conv.set_process(ChatProcess::Starting);
        Ok(())
    }

    pub(crate) fn interrupt(&self) -> Result<(), SessionError> {
        let mut i = self.open()?;
        self.with(&mut i, |c| {
            ((), c.interrupt(now_ms()).into_iter().collect())
        });
        Ok(())
    }

    pub(crate) fn answer(&self, ask: &str, answer: &ChatAnswer) -> Result<(), SessionError> {
        let mut i = self.open()?;
        self.with(&mut i, |c| match c.answer(now_ms(), ask, answer) {
            Ok(effects) => (Ok(()), effects),
            Err(AnswerError::Gone) => (
                Err(SessionError::NotFound(
                    "what was asked no longer waits; it".into(),
                )),
                vec![],
            ),
            Err(AnswerError::Invalid(why)) => (Err(invalid(why)), vec![]),
        })
    }

    pub(crate) fn set_option(&self, setting: ChatSetting) -> Result<(), SessionError> {
        let mut i = self.open()?;
        let running = i.process.as_ref().is_some_and(|p| !p.is_ending());
        match setting {
            ChatSetting::Model(model) => {
                let odd = |c: char| c.is_whitespace() || c.is_control();
                if model.is_empty() || model.starts_with('-') || model.contains(odd) {
                    return Err(invalid(format!("no such model: {model}")));
                }
                i.model = Some(model.clone());
                self.with(&mut i, |c| {
                    let line = claude::set_model(&model);
                    c.choose_model(model);
                    ((), vec![Effect::Send(line)])
                });
            }
            ChatSetting::Mode(mode) => {
                if i.conv.log.state().read_only {
                    return Err(invalid("a read-only chat stays in planning mode"));
                }
                if !i.conv.log.catalog().modes.iter().any(|m| m.value == mode) {
                    return Err(invalid(format!("no such permission mode: {mode}")));
                }
                self.with(&mut i, |c| {
                    // A running agent says itself that it changed.
                    let effect = match running {
                        true => Some(Effect::Send(claude::set_mode(&mode))),
                        false => c.set_mode(&mode),
                    };
                    ((), effect.into_iter().collect())
                });
            }
        }
        Ok(())
    }

    // ---- the process -------------------------------------------------------

    /// End the process; the chat stays.
    pub(crate) fn stop(&self) -> Result<(), SessionError> {
        self.end_process(&mut *self.open()?, libc::SIGHUP);
        Ok(())
    }

    fn end_process(&self, i: &mut Inner, signal: libc::c_int) {
        if let Some(p) = &mut i.process {
            tracing::debug!(pane = self.id.0, "ending a chat's process");
            p.end(signal);
        }
    }

    /// The environment of the process. Blocks.
    fn process_env(&self) -> Vec<(String, String)> {
        let setup = crate::hooks::shell_setup(&self.host.shell, &self.host.hook_files, |k| {
            std::env::var(k).ok()
        });
        let mut env = crate::manager::pane_env(self.id, setup.env);
        if let Some(w) = &self.worktree {
            env.extend((self.host.worktree_env)(w));
        }
        env.extend(self.env.iter().cloned());
        env
    }

    /// A line of process `generation`.
    fn on_line(&self, generation: u64, line: &str) {
        let events = claude::parse(line);
        if events.is_empty() {
            return;
        }
        let mut i = lock(&self.inner);
        if i.generation != generation || i.process.is_none() || i.closed {
            return;
        }
        for e in events {
            self.on_name(&mut i, &e);
            match &e {
                claude::Event::TurnStarted { .. } => i.established = true,
                claude::Event::SettingFailed { model: true, .. } => i.model = None,
                _ => {}
            }
            self.with(&mut i, |c| ((), c.apply(now_ms(), e)));
        }
    }

    /// Process `generation` is gone; `error` says why if nobody asked for
    /// it.
    fn on_exit(&self, generation: u64, error: Option<String>) {
        let mut i = lock(&self.inner);
        if i.generation != generation || i.process.is_none() {
            return;
        }
        let asked = i.process.take().is_some_and(|p| p.is_ending());
        if i.closed {
            self.news.send_modify(|()| {});
            return;
        }
        i.idle_since = None;
        // What it said last explains the exit already.
        let explained = !i.conv.in_turn() && i.conv.status() == AgentStatus::Failed;
        let error = error.filter(|_| !asked && !explained);
        tracing::info!(
            pane = self.id.0,
            crashed = error.is_some(),
            "a chat's process ended"
        );
        self.with(&mut i, |c| ((), c.exited(now_ms(), error)));
        self.save(&mut i, true);
    }

    /// The ticker's round.
    pub(crate) fn tick(&self, now: Instant) {
        let mut i = lock(&self.inner);
        if i.closed {
            return;
        }
        let stuck = i.conv.interrupted_ms().is_some_and(|at| {
            Duration::from_millis(now_ms().saturating_sub(at)) >= self.host.interrupt_grace
        });
        if stuck {
            tracing::info!(
                pane = self.id.0,
                "the agent ignored an interrupt; ending it"
            );
            self.end_process(&mut i, libc::SIGHUP);
        }
        if let Some(p) = &mut i.process {
            p.escalate(now);
        }
        let idle = {
            let s = i.conv.log.state();
            s.process == ChatProcess::Ready
                && s.background.is_empty()
                && s.pending.is_empty()
                && !i.conv.in_turn()
                && !i.conv.loops
        };
        match (idle, i.idle_since) {
            (false, _) => i.idle_since = None,
            (true, None) => i.idle_since = Some(now),
            (true, Some(since)) if now.duration_since(since) >= self.host.idle_stop => {
                self.end_process(&mut i, libc::SIGHUP);
            }
            _ => {}
        }
        if (i.changed > i.saved || i.unsaved) && now.duration_since(i.saved) >= SAVE_EVERY {
            self.save(&mut i, false);
        }
    }

    /// Write what changed to disk; `all`: also what is still being written.
    fn save(&self, i: &mut Inner, all: bool) {
        if i.closed {
            return;
        }
        i.saved = Instant::now();
        let meta = Meta {
            created_at_ms: self.created_at_ms,
            title: i.title.clone(),
            titled: i.titled,
            named: i.named,
            worktree: self.worktree.clone(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            command: self.spec.clone(),
            env: self.env.clone(),
            established: i.established,
            model: i.model.clone(),
            status: i.conv.status(),
            state: i.conv.log.state().clone(),
            catalog: i.conv.log.catalog().clone(),
            models: i.conv.models.clone(),
            todos: i.conv.todos.clone(),
        };
        let changed = i.conv.log.take_dirty(all);
        let saved = i.store.save(&meta, &changed, i.conv.log.items());
        let failed_before = std::mem::replace(&mut i.unsaved, saved.is_err());
        if let Err(e) = saved {
            // The ticker tries again.
            i.conv.log.still_dirty(changed.into_iter().map(|c| c.0));
            if !failed_before {
                tracing::warn!(pane = self.id.0, error = %e, "a chat could not be saved");
            }
        }
    }

    /// Write everything now.
    pub(crate) fn save_now(&self) {
        self.save(&mut lock(&self.inner), true);
    }

    /// End the process and delete the history.
    pub(crate) fn kill(self: &Arc<Self>, signal: KillSignal) {
        let mut i = lock(&self.inner);
        i.closed = true;
        i.store.delete();
        self.end_process(&mut i, sys::signal_number(signal));
        let left = i.process.is_some();
        drop(i);
        self.news.send_modify(|()| {});
        if left {
            // The ticker no longer sees it.
            let chat = self.clone();
            let _ = std::thread::Builder::new()
                .name(format!("chat-reaper-{}", self.id.0))
                .spawn(move || {
                    std::thread::sleep(KILL_AFTER);
                    if let Some(p) = &mut lock(&chat.inner).process {
                        p.escalate(Instant::now());
                    }
                });
        }
    }

    /// The daemon ends: close the turn, save, and end the process. True if
    /// there is one to wait for ([`Self::kill_left`]).
    pub(crate) fn shut_down(&self) -> bool {
        let mut i = lock(&self.inner);
        let running = i.process.is_some();
        self.end_process(&mut i, libc::SIGHUP);
        if running {
            self.with(&mut i, |c| ((), c.exited(now_ms(), None)));
        }
        self.save(&mut i, true);
        // What it says from now on is for nobody.
        i.closed = true;
        self.news.send_modify(|()| {});
        running
    }

    pub(crate) fn kill_left(&self) {
        if let Some(p) = &mut lock(&self.inner).process {
            p.end(libc::SIGKILL);
        }
    }

    pub(crate) fn has_process(&self) -> bool {
        lock(&self.inner).process.is_some()
    }

    // ---- sessions and terminals --------------------------------------------

    fn projects(&self) -> Option<PathBuf> {
        projects_dir(&self.env, self.host.projects.as_deref())
    }

    /// Replace the log by the session's transcript. False if there is none.
    /// Blocks.
    pub(crate) fn import(&self) -> bool {
        let session = self.session();
        let events = session
            .and_then(|s| transcripts::find(&self.projects()?, &s))
            .and_then(|path| {
                claude::transcript::read(&path)
                    .inspect_err(|e| tracing::warn!("reading {}: {e}", path.display()))
                    .ok()
            });
        // Read before taking the lock: it can be long.
        let imported = events.map(Conversation::imported);
        let mut i = lock(&self.inner);
        let found = imported.is_some();
        i.handing = false;
        let name = imported.as_ref().and_then(|c| c.name.clone());
        if let Some((name, by_user)) = name
            && (by_user || !i.named)
            && let Some(title) = title_from(&name)
        {
            i.named = true;
            self.set_title(&mut i, title);
        } else if !i.titled
            && let Some(title) = imported.as_ref().and_then(|c| c.first_prompt())
        {
            self.set_title(&mut i, title);
        }
        self.with(&mut i, |c| {
            if let Some(from) = imported {
                c.adopt(from);
            }
            c.log.update_state(|s| s.terminal = None);
            ((), vec![])
        });
        found
    }

    /// The terminal that had the session is gone: read what happened there.
    pub(crate) fn take_back(self: &Arc<Self>) {
        {
            let mut i = lock(&self.inner);
            if i.handing || i.closed {
                return;
            }
            i.handing = true;
        }
        let chat = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("chat-import-{}", self.id.0))
            .spawn(move || {
                chat.import();
            });
        if spawned.is_err() {
            lock(&self.inner).handing = false;
        }
    }

    /// End the process and give the command that continues the session in a
    /// terminal. Follow with [`Self::handed_to`].
    pub(crate) async fn hand_over(&self) -> Result<(CommandSpec, String), SessionError> {
        {
            let mut i = self.open()?;
            if i.conv.log.state().terminal.is_some() || i.handing {
                return Err(SessionError::AlreadyExists(
                    "this conversation is open in a terminal".into(),
                ));
            }
            if !i.established {
                return Err(invalid("there is no conversation to open yet"));
            }
            i.handing = true;
            self.end_process(&mut i, libc::SIGHUP);
        }
        if let Err(e) = self.stopped().await {
            lock(&self.inner).handing = false;
            return Err(e);
        }
        let i = lock(&self.inner);
        let state = i.conv.log.state();
        let command = self.command.terminal(&Launch {
            session: state.session.as_deref().unwrap_or_default(),
            resume: true,
            read_only: state.read_only,
            mode: state.mode.as_deref(),
            model: i.model.as_deref(),
        });
        Ok((command, i.title.clone()))
    }

    pub(crate) fn handed_to(&self, terminal: Option<PaneId>) {
        let mut i = lock(&self.inner);
        i.handing = false;
        self.with(&mut i, |c| {
            c.log.update_state(|s| s.terminal = terminal);
            ((), vec![])
        });
        self.save(&mut i, false);
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub(crate) fn env(&self) -> &[(String, String)] {
        &self.env
    }
}

/// Where Claude started with `env` keeps its sessions; `default` is where
/// it does without.
pub(crate) fn projects_dir(env: &[(String, String)], default: Option<&Path>) -> Option<PathBuf> {
    env.iter()
        .rev()
        .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
        .filter(|(_, v)| !v.is_empty())
        .map(|(_, v)| Path::new(v).join("projects"))
        .or_else(|| default.map(Path::to_owned))
}

/// The sessions Claude keeps for `cwd`, newest first; `pane` tells which
/// chat has one.
pub(crate) fn sessions(
    projects: &Path,
    cwd: &Path,
    pane: impl Fn(&str) -> Option<PaneId>,
) -> Vec<ChatSession> {
    transcripts::list(projects, cwd, MAX_SESSIONS, claude::transcript::prompt_of)
        .into_iter()
        .map(|s| ChatSession {
            pane: pane(&s.id),
            id: s.id,
            title: s.title,
            updated_ms: s.updated_ms,
        })
        .collect()
}

pub(crate) fn check_input(input: ChatInput) -> Result<ChatInput, SessionError> {
    if input.text.trim().is_empty() && input.files.is_empty() {
        return Err(invalid("empty message"));
    }
    if input.text.len() > MAX_PROMPT_BYTES {
        return Err(invalid(format!(
            "the message is {} bytes; at most {MAX_PROMPT_BYTES}",
            input.text.len()
        )));
    }
    if input.files.len() > MAX_FILES {
        return Err(invalid(format!("at most {MAX_FILES} files with a message")));
    }
    for f in &input.files {
        if !Path::new(f).is_absolute() || f.contains(['\n', '\r']) || !Path::new(f).exists() {
            return Err(invalid(format!("no such file: {f}")));
        }
    }
    Ok(input)
}

/// Each file as an image to show, None for one given by its path.
fn read_images(files: &[String]) -> Result<Vec<Option<Image>>, SessionError> {
    let mut images = Vec::with_capacity(files.len());
    for f in files {
        let ext = Path::new(f)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase());
        let media_type = match ext.as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            _ => "",
        };
        let meta = std::fs::metadata(f)?;
        if media_type.is_empty() || !meta.is_file() || meta.len() > MAX_IMAGE_BYTES {
            images.push(None);
            continue;
        }
        images.push(Some(Image {
            media_type,
            base64: base64::engine::general_purpose::STANDARD.encode(std::fs::read(f)?),
        }));
    }
    Ok(images)
}
