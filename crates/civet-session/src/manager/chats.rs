//! [`SessionManager`]'s agent chats (docs/CHAT.md): they share the ids, the
//! list, the events and the prompt queue of panes; what is in them is
//! [`crate::chat`]'s.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use civet_proto::{
    ChatAnswer, ChatInput, ChatPage, ChatSession, ChatSetting, Event, PaneId, PaneInfo,
    SpawnPaneRequest, StartChatRequest, TermSize, WorktreeId,
};
use tokio::sync::broadcast;

use super::{Inner, SessionManager, Target, expand_home, worktree_env};
use crate::chat::{self, Chat, Host, NewChat};
use crate::hooks::HookFiles;
use crate::pane::{Pane, lock};
use crate::{SessionConfig, SessionError};

/// How long a daemon that ends waits for the chats' processes.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(700);

pub(super) fn host(
    config: &SessionConfig,
    shell: &str,
    hook_files: &HookFiles,
    events: &broadcast::Sender<Event>,
    weak: Weak<Inner>,
) -> Arc<Host> {
    Arc::new(Host {
        events: events.clone(),
        shell: shell.to_owned(),
        hook_files: hook_files.clone(),
        state_dir: config.state_dir.clone(),
        idle_stop: config.chat_idle_stop,
        interrupt_grace: config.chat_interrupt_grace,
        projects: config.claude_projects.clone(),
        worktree_env: Box::new(move |w| match weak.upgrade() {
            Some(inner) => worktree_env(&SessionManager { inner }, w),
            None => Vec::new(),
        }),
    })
}

/// The chats of the last run, before any pane is made.
pub(super) fn restore(inner: &Inner) {
    let (chats, ids) = Chat::restore_all(&inner.chat_host);
    if let Some(max) = ids.iter().map(|id| id.0).max() {
        inner.next_pane.fetch_max(max + 1, Ordering::SeqCst);
    }
    lock(&inner.chat_ids).extend(chats.iter().map(|c| c.id));
    lock(&inner.chats).extend(chats.into_iter().map(|c| (c.id, c)));
}

/// The ticker's round for chats; returns them.
pub(super) fn tick(inner: &Inner, panes: &[Arc<Pane>], now: Instant) -> Vec<Arc<Chat>> {
    let chats: Vec<_> = lock(&inner.chats).values().cloned().collect();
    for c in &chats {
        c.tick(now);
        // `panes` may be from before the terminal was made: ask again.
        if let Some(t) = c.terminal()
            && !panes.iter().any(|p| p.id == t && !p.is_exited())
            && lock(&inner.panes).get(&t).is_none_or(|p| p.is_exited())
        {
            c.take_back();
        }
    }
    chats
}

impl SessionManager {
    pub(super) fn chats(&self) -> Vec<Arc<Chat>> {
        lock(&self.inner.chats).values().cloned().collect()
    }

    pub(super) fn chat(&self, pane: PaneId) -> Result<Arc<Chat>, SessionError> {
        lock(&self.inner.chats)
            .get(&pane)
            .cloned()
            .ok_or_else(|| SessionError::NotFound(pane.to_string()))
    }

    /// The chat `pane`; Unsupported if it is a terminal.
    fn only_chat(&self, pane: PaneId) -> Result<Arc<Chat>, SessionError> {
        self.chat(pane)
            .map_err(|e| match lock(&self.inner.panes).contains_key(&pane) {
                true => SessionError::Unsupported(format!("{pane} is a terminal, not a chat")),
                false => e,
            })
    }

    pub(super) fn prompt_target(&self, pane: PaneId) -> Result<Target, SessionError> {
        if let Ok(c) = self.chat(pane) {
            return Ok(Target::Chat(c));
        }
        let p = self.pane(pane)?;
        if p.is_exited() {
            return Err(SessionError::InvalidArgument(format!("{pane} has exited")));
        }
        Ok(Target::Pane(p))
    }

    /// Whether `pane` is a chat, or was one before it was closed (for
    /// events about it that are still on their way).
    pub fn is_chat(&self, pane: PaneId) -> bool {
        lock(&self.inner.chat_ids).contains(&pane)
    }

    /// Start a chat, or resume a session as one with its history. Emits
    /// PaneCreated. The process starts with the first message.
    ///
    /// * Unsupported: an agent other than claude.
    /// * NotFound: no such session to resume.
    /// * AlreadyExists: a chat or terminal runs that session.
    pub async fn start_chat(&self, req: StartChatRequest) -> Result<PaneInfo, SessionError> {
        if self.inner.shutdown.load(Ordering::SeqCst) {
            return Err(SessionError::Spawn(
                "session manager is shutting down".into(),
            ));
        }
        if req.agent != "claude" {
            return Err(SessionError::Unsupported(format!(
                "no chat with {}: only claude",
                req.agent
            )));
        }
        let cwd = self.chat_cwd(req.cwd.as_deref(), req.worktree.as_ref())?;
        let input = req.input.map(chat::check_input).transpose()?;
        // The command may name the session, as in a terminal.
        let argv: Vec<String> = std::iter::once(req.command.program.clone())
            .chain(req.command.args.iter().cloned())
            .collect();
        let resume = req.resume.or_else(|| chat::resumed_session(&argv));
        if let Some(id) = &resume
            && !chat::is_session_id(id)
        {
            return Err(SessionError::InvalidArgument(format!(
                "not a session id: {id}"
            )));
        }
        let new = NewChat {
            worktree: req.worktree,
            cwd,
            command: req.command,
            env: req.env,
            title: req.title,
            read_only: req.read_only,
            resume: resume.clone(),
        };
        let id = PaneId(self.inner.next_pane.fetch_add(1, Ordering::SeqCst));
        let host = self.inner.chat_host.clone();
        let chat = blocking(move || Chat::create(id, new, host)).await??;
        let chat = Arc::new(chat);
        {
            // Checked and taken in one step.
            let mut chats = lock(&self.inner.chats);
            let taken = resume.as_deref().and_then(|s| {
                chats
                    .values()
                    .find(|c| c.session().as_deref() == Some(s))
                    .map(|c| c.id)
                    .or_else(|| self.terminal_with(s))
            });
            if let Some(by) = taken {
                drop(chats);
                chat.kill(civet_proto::KillSignal::Hangup);
                return Err(SessionError::AlreadyExists(format!(
                    "{by} has this conversation"
                )));
            }
            lock(&self.inner.chat_ids).insert(id);
            chats.insert(id, chat.clone());
        }
        let give_up = |e| {
            lock(&self.inner.chats).remove(&id);
            chat.kill(civet_proto::KillSignal::Hangup);
            Err(e)
        };
        if let Some(session) = resume {
            let c = chat.clone();
            if !blocking(move || c.import()).await? {
                return give_up(SessionError::NotFound(format!("conversation {session}")));
            }
        }
        chat.save_now();
        self.emit(Event::PaneCreated(chat.info()));
        if let Some(input) = input
            && let Err(e) = chat.send_waiting(input).await
        {
            let gone = give_up(e);
            self.emit(Event::PaneClosed { pane: id });
            return gone;
        }
        tracing::info!(pane = id.0, "chat started");
        Ok(chat.info())
    }

    fn chat_cwd(
        &self,
        cwd: Option<&str>,
        worktree: Option<&WorktreeId>,
    ) -> Result<PathBuf, SessionError> {
        let cwd = match (cwd, worktree) {
            (Some(c), _) => expand_home(c),
            (None, Some(w)) => PathBuf::from(&w.0),
            (None, None) => dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
        };
        if !cwd.is_dir() {
            return Err(SessionError::InvalidArgument(format!(
                "working directory {} does not exist",
                cwd.display()
            )));
        }
        Ok(cwd)
    }

    /// The live terminal whose command resumes `session`.
    fn terminal_with(&self, session: &str) -> Option<PaneId> {
        lock(&self.inner.panes)
            .values()
            .filter(|p| !p.is_exited())
            .map(|p| p.info())
            .find(|p| chat::resumed_session(&p.command).as_deref() == Some(session))
            .map(|p| p.id)
    }

    /// What changed in a chat after `since`; waits up to `wait_ms` for a
    /// change (docs/CHAT.md, "Log"). NotFound once it is closed.
    pub async fn read_chat(
        &self,
        pane: PaneId,
        epoch: u64,
        since: u64,
        wait_ms: u32,
    ) -> Result<ChatPage, SessionError> {
        self.only_chat(pane)?.read(epoch, since, wait_ms).await
    }

    /// The items before item `before`.
    pub fn read_chat_before(&self, pane: PaneId, before: u64) -> Result<ChatPage, SessionError> {
        self.only_chat(pane)?.read_before(before)
    }

    /// Send a message; during a turn the agent takes it at its next step.
    /// Starts the process if there is none. InvalidArgument while a
    /// terminal has the conversation.
    pub async fn send_chat(&self, pane: PaneId, input: ChatInput) -> Result<(), SessionError> {
        self.only_chat(pane)?.send_waiting(input).await
    }

    /// Stop the turn (nothing happens without one).
    pub fn interrupt_chat(&self, pane: PaneId) -> Result<(), SessionError> {
        self.only_chat(pane)?.interrupt()
    }

    /// Answer what a chat asks. NotFound if it no longer waits for that.
    pub fn answer_chat(
        &self,
        pane: PaneId,
        ask: &str,
        answer: &ChatAnswer,
    ) -> Result<(), SessionError> {
        self.only_chat(pane)?.answer(ask, answer)
    }

    /// Set a chat's model or permission mode.
    pub fn set_chat_option(&self, pane: PaneId, setting: ChatSetting) -> Result<(), SessionError> {
        self.only_chat(pane)?.set_option(setting)
    }

    /// End a chat's process; the next message resumes it.
    pub fn stop_chat(&self, pane: PaneId) -> Result<(), SessionError> {
        self.only_chat(pane)?.stop()
    }

    /// The conversations Claude keeps for a checkout, newest first, when
    /// started with `env` (as [`StartChatRequest::env`]).
    pub async fn list_chat_sessions(
        &self,
        worktree: &WorktreeId,
        env: &[(String, String)],
    ) -> Result<Vec<ChatSession>, SessionError> {
        let default = self.inner.config.claude_projects.as_deref();
        let Some(projects) = chat::projects_dir(env, default) else {
            return Ok(Vec::new());
        };
        let (this, cwd) = (self.clone(), worktree.0.clone());
        blocking(move || {
            let have: Vec<_> = this
                .chats()
                .iter()
                .filter_map(|c| Some((c.session()?, c.id)))
                .collect();
            chat::sessions(&projects, Path::new(&cwd), |id| {
                have.iter().find(|(s, _)| s == id).map(|(_, pane)| *pane)
            })
        })
        .await
    }

    /// End a chat's process and continue its session in Claude's own
    /// terminal UI. The chat takes no messages until that pane exits, then
    /// it reads what happened there.
    pub async fn open_chat_in_terminal(
        &self,
        pane: PaneId,
        size: TermSize,
    ) -> Result<PaneInfo, SessionError> {
        let chat = self.only_chat(pane)?;
        let (command, title) = chat.hand_over().await?;
        let spawned = self
            .spawn_pane(SpawnPaneRequest {
                worktree: chat.worktree.clone(),
                cwd: Some(chat.cwd().to_string_lossy().into_owned()),
                command: Some(command),
                env: chat.env().to_vec(),
                size,
                title: Some(title),
                agent: Some("claude".into()),
            })
            .await;
        chat.handed_to(spawned.as_ref().ok().map(|p| p.id));
        spawned
    }

    pub(super) async fn shut_down_chats(&self) {
        let chats: Vec<_> = std::mem::take(&mut *lock(&self.inner.chats))
            .into_values()
            .collect();
        let _ = blocking(move || {
            let running: Vec<_> = chats.into_iter().filter(|c| c.shut_down()).collect();
            let until = Instant::now() + SHUTDOWN_WAIT;
            while running.iter().any(|c| c.has_process()) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            for c in &running {
                c.kill_left();
            }
        })
        .await;
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, SessionError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| SessionError::Io(std::io::Error::other(e)))
}
