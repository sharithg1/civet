//! Starting an agent: Claude's threads are chats (docs/CHAT.md) while the
//! threads view is on and the host's daemon runs them; everything else is a
//! terminal running the agent's command.

use civet_client::error::CmdError;
use civet_client::hosts::HostManager;
use civet_proto::{
    CHAT_MIN_DAEMON_VERSION, ChatInput, ChatSession, CommandSpec, PaneId, PaneInfo,
    SpawnPaneRequest, StartChatRequest, WorktreeId, WorktreeInfo,
};
use gpui::{App, Context, Task};

use super::{DEFAULT_SPAWN_SIZE, Store, gone};
use crate::logic::attachments::prompt_with;
use crate::logic::shell_words::{ParsedCommand, agent_of, parse_command};
use crate::logic::threads::ask_args;
use crate::models::floating::version_at_least;
use crate::models::prefs::AgentKind;

/// What to start an agent with.
#[derive(Debug, Clone)]
pub(super) struct AgentStart {
    pub worktree: WorktreeId,
    pub cwd: Option<String>,
    pub agent: Option<AgentKind>,
    pub command: ParsedCommand,
    /// Its first message (may be empty), and files that go with it.
    pub prompt: String,
    pub files: Vec<String>,
    /// An Ask.
    pub read_only: bool,
    pub title: Option<String>,
    /// The permission mode a chat starts in ([`Store::chat_mode`]).
    pub mode: Option<String>,
}

impl AgentStart {
    /// Starts it as a chat or in a terminal.
    pub async fn run(
        self,
        hosts: HostManager,
        host_id: String,
        chat: bool,
    ) -> Result<PaneInfo, CmdError> {
        if chat {
            hosts.start_chat(&host_id, self.into_chat()).await
        } else {
            hosts.spawn_pane(&host_id, self.into_pane()).await
        }
    }

    fn into_chat(self) -> StartChatRequest {
        let input = ChatInput {
            text: self.prompt,
            files: self.files,
        };
        let mode = self.mode.filter(|_| !self.read_only);
        StartChatRequest {
            worktree: Some(self.worktree),
            cwd: self.cwd,
            command: in_mode(self.command.command, mode),
            env: self.command.env,
            agent: self.agent.map_or("claude", AgentKind::as_str).to_owned(),
            // From its first message, until the agent names the session.
            title: self.title.filter(|_| input.text.trim().is_empty()),
            input: (input != ChatInput::default()).then_some(input),
            read_only: self.read_only,
            resume: None,
        }
    }

    fn into_pane(self) -> SpawnPaneRequest {
        let ParsedCommand { mut command, env } = self.command;
        if self.read_only {
            command.args = ask_args(&command.program, &command.args);
        }
        let prompt = prompt_with(&self.prompt, &self.files);
        if !prompt.is_empty() {
            command.push_prompt(prompt);
        }
        SpawnPaneRequest {
            worktree: Some(self.worktree),
            cwd: self.cwd,
            agent: agent_of(&command, self.agent.map(AgentKind::as_str)),
            command: Some(command),
            env,
            size: DEFAULT_SPAWN_SIZE,
            title: self.title,
        }
    }
}

impl Store {
    /// Whether `kind` started on `host_id` now is a chat.
    pub fn starts_chat(&self, host_id: &str, kind: Option<AgentKind>, cx: &App) -> bool {
        kind == Some(AgentKind::Claude)
            && self.prefs.read(cx).get().threads_sidebar
            && self.has_chats(host_id)
    }

    /// Whether the host's daemon runs chats.
    pub fn has_chats(&self, host_id: &str) -> bool {
        self.hosts
            .get(host_id)
            .and_then(|h| h.daemon_version.as_deref())
            .is_some_and(|v| version_at_least(v, CHAT_MIN_DAEMON_VERSION))
    }

    /// Whether (host, pane) is a chat.
    pub fn is_chat(&self, host_id: &str, pane: PaneId) -> bool {
        self.pane(host_id, pane).is_some_and(|p| p.is_chat())
    }

    /// The permission mode a chat running `command` starts in: the last one
    /// picked, unless this command is not the configured one (an on-create
    /// step's) and names its own.
    pub(super) fn chat_mode(&self, command: &ParsedCommand, cx: &App) -> Option<String> {
        let prefs = self.prefs.read(cx).get();
        let mode = prefs.chat_mode.clone()?;
        let names_one = command
            .command
            .args
            .iter()
            .any(|a| a.starts_with(MODE_FLAG) || a.ends_with("dangerously-skip-permissions"));
        let own = names_one
            && parse_command(prefs.agent_command_for(AgentKind::Claude)).as_ref() != Some(command);
        (!own).then_some(mode)
    }

    fn claude_command(&self, cx: &App) -> Result<ParsedCommand, CmdError> {
        let line = self
            .prefs
            .read(cx)
            .get()
            .agent_command_for(AgentKind::Claude)
            .to_owned();
        parse_command(&line)
            .ok_or_else(|| CmdError::new("invalid", "No agent command configured".to_owned()))
    }

    /// Claude's past conversations in a worktree, newest first.
    pub fn chat_sessions(
        &self,
        host_id: &str,
        worktree: &str,
        cx: &App,
    ) -> impl Future<Output = Result<Vec<ChatSession>, CmdError>> + 'static + use<> {
        let (h, w) = (host_id.to_owned(), WorktreeId::from(worktree));
        // As `resume_chat` starts it: it can say where they are kept.
        let env = self
            .claude_command(cx)
            .map_or_else(|_| Vec::new(), |c| c.env);
        self.client
            .call(move |m| async move { m.list_chat_sessions(&h, w, env).await })
    }

    /// Goes on with a past conversation: the thread that has it, else a new
    /// one with its history.
    pub fn resume_chat(
        &mut self,
        host_id: &str,
        worktree: &str,
        session: ChatSession,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        if let Some(pane) = session.pane
            && self.pane(host_id, pane).is_some()
        {
            self.show_agent_pane(host_id, worktree, pane, cx);
            return Task::ready(Ok(()));
        }
        let command = match self.claude_command(cx) {
            Ok(c) => c,
            Err(e) => return Task::ready(Err(e)),
        };
        let mode = self.chat_mode(&command, cx);
        let req = StartChatRequest {
            worktree: Some(WorktreeId::from(worktree)),
            cwd: self.worktree(host_id, worktree).map(|w| w.path.clone()),
            command: in_mode(command.command, mode),
            env: command.env,
            agent: AgentKind::Claude.as_str().to_owned(),
            title: Some(session.title).filter(|t| !t.is_empty()),
            input: None,
            read_only: false,
            resume: Some(session.id),
        };
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.start_chat(&h, req).await });
        self.adopt_agent_pane(host_id, worktree, call, cx)
    }

    /// A terminal running Claude's own login: Civet has none, and never
    /// sees the credentials.
    pub fn sign_in_to_claude(
        &mut self,
        host_id: &str,
        worktree: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let command = match self.claude_command(cx) {
            Ok(c) => c,
            Err(e) => return Task::ready(Err(e)),
        };
        let req = login_pane(
            WorktreeId::from(worktree),
            self.worktree(host_id, worktree),
            command,
        );
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.spawn_pane(&h, req).await });
        self.adopt_agent_pane(host_id, worktree, call, cx)
    }

    /// Shows the pane `call` starts, in a tab of `worktree`.
    fn adopt_agent_pane(
        &self,
        host_id: &str,
        worktree: &str,
        call: impl Future<Output = Result<PaneInfo, CmdError>> + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let (host_id, worktree) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let pane = call.await?;
            this.update(cx, |s, cx| {
                let id = pane.id;
                s.add_pane_snapshot(&host_id, pane, cx);
                s.show_agent_pane(&host_id, &worktree, id, cx);
            })
            .map_err(gone)
        })
    }

    /// Selects a pane's tab, opening one if it has none.
    pub fn show_agent_pane(
        &mut self,
        host_id: &str,
        worktree: &str,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) {
        let active = self
            .active
            .as_ref()
            .is_some_and(|a| a.host_id == host_id && a.worktree == worktree);
        if !active {
            self.select_worktree(host_id, worktree, cx);
        }
        self.open_pane_in_tab(host_id, worktree, pane, true, cx);
    }
}

const MODE_FLAG: &str = "--permission-mode";

/// `command`, starting in `mode`: of a flag given twice, the last counts.
/// Once the chat's mode changes, the daemon puts that one in its place.
fn in_mode(mut command: CommandSpec, mode: Option<String>) -> CommandSpec {
    if let Some(mode) = mode {
        let args = &mut command.args;
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(end..end, [MODE_FLAG.to_owned(), mode]);
    }
    command
}

/// `claude auth login` in a terminal.
fn login_pane(
    id: WorktreeId,
    worktree: Option<&WorktreeInfo>,
    command: ParsedCommand,
) -> SpawnPaneRequest {
    SpawnPaneRequest {
        worktree: Some(id),
        cwd: worktree.map(|w| w.path.clone()),
        command: Some(CommandSpec {
            program: command.command.program,
            args: vec!["auth".into(), "login".into()],
        }),
        env: command.env,
        size: DEFAULT_SPAWN_SIZE,
        title: Some("Sign in to Claude".into()),
        agent: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(read_only: bool) -> AgentStart {
        AgentStart {
            worktree: WorktreeId::from("/w"),
            cwd: Some("/w".into()),
            agent: Some(AgentKind::Claude),
            command: parse_command("A=1 claude --model haiku").unwrap(),
            prompt: "Fix it".into(),
            files: vec!["/tmp/a.png".into()],
            read_only,
            title: None,
            mode: None,
        }
    }

    #[test]
    fn a_chat_gets_the_command_and_the_message_apart() {
        let r = start(true).into_chat();
        assert_eq!(r.command.args, ["--model", "haiku"]);
        assert_eq!(r.env, [("A".to_owned(), "1".to_owned())]);
        let input = r.input.unwrap();
        assert_eq!((input.text.as_str(), input.files.len()), ("Fix it", 1));
        assert!(r.read_only && r.resume.is_none());
        let mut empty = start(false);
        empty.prompt.clear();
        empty.files.clear();
        assert_eq!(empty.into_chat().input, None);
    }

    #[test]
    fn a_chat_starts_in_the_mode_last_picked() {
        let auto = |read_only| AgentStart {
            mode: Some("auto".into()),
            ..start(read_only)
        };
        assert_eq!(
            auto(false).into_chat().command.args,
            ["--model", "haiku", "--permission-mode", "auto"]
        );
        // An Ask only plans.
        assert_eq!(auto(true).into_chat().command.args, ["--model", "haiku"]);
        let line = parse_command("claude --chrome -- x").unwrap().command;
        assert_eq!(
            in_mode(line, Some("auto".into())).args,
            ["--chrome", "--permission-mode", "auto", "--", "x"]
        );
    }

    #[test]
    fn a_terminal_gets_the_message_as_its_last_argument() {
        let args = start(true).into_pane().command.unwrap().args;
        assert!(args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert_eq!(
            args.last().unwrap(),
            "Fix it\n\nAttached file (read it):\n- /tmp/a.png"
        );
    }

    #[test]
    fn signing_in_is_claudes_own_login() {
        let r = login_pane(
            WorktreeId::from("/w"),
            None,
            parse_command("claude --model opus").unwrap(),
        );
        assert_eq!(r.command.unwrap().args, ["auth", "login"]);
        assert_eq!(r.agent, None);
    }
}
