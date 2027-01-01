//! Agent chats: conversations with an agent run headless by the daemon and
//! drawn by the client (docs/CHAT.md). A chat is a pane without a terminal
//! ([`crate::PaneInfo::is_chat`]); these are its contents. Nothing here is
//! specific to one agent.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::{CommandSpec, PaneId, WorktreeId};

/// Most bytes of one text in a [`ChatItem`] (a tool's output, a written
/// file); the daemon clips longer ones.
pub const MAX_CHAT_TEXT_BYTES: usize = 64 * 1024;

/// Most items a chat keeps; the oldest go first.
pub const MAX_CHAT_ITEMS: usize = 5000;

/// Longest [`crate::Request::ReadChat`] wait; longer ones are cut to it.
pub const MAX_CHAT_WAIT_MS: u32 = 60_000;

/// Start (or resume) a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartChatRequest {
    /// Worktree the chat belongs to.
    pub worktree: Option<WorktreeId>,
    /// Working directory; None: the worktree's.
    pub cwd: Option<String>,
    /// The agent's command as the user configured it ("claude --model x"),
    /// without a prompt. The daemon adds what headless use needs.
    pub command: CommandSpec,
    /// Extra environment.
    pub env: Vec<(String, String)>,
    /// Which agent it is ("claude"); others are `Unsupported`.
    pub agent: String,
    /// Title; None: from the first message.
    pub title: Option<String>,
    /// First message.
    pub input: Option<ChatInput>,
    /// The agent may only look (an Ask): planning mode, locked.
    pub read_only: bool,
    /// Session to resume, with its history ([`ChatSession::id`]).
    /// `AlreadyExists` when a chat or terminal already runs it.
    pub resume: Option<String>,
}

/// A message to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatInput {
    /// The text; a leading `/command` runs one. [`image_mark`] `n` in it is
    /// where the `n`th of `files` belongs.
    pub text: String,
    /// Absolute paths on the daemon's host. Images are shown to the agent;
    /// of other files it gets the path.
    pub files: Vec<String>,
}

const MARK: &str = "[Image #";

/// What stands for file `n` (from 1) of a [`ChatInput`] in its text, where
/// it was pasted: `[Image #1]`.
pub fn image_mark(n: usize) -> String {
    format!("{MARK}{n}]")
}

/// Every [`image_mark`] in `text`, in order, with its number. A number can
/// come twice, or name no file (the user may type one).
pub fn image_marks(text: &str) -> Vec<(Range<usize>, usize)> {
    text.match_indices(MARK)
        .filter_map(|(start, _)| {
            let rest = &text[start + MARK.len()..];
            let digits = &rest[..rest.find(']')?];
            if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let end = start + MARK.len() + digits.len() + 1;
            Some((start..end, digits.parse().ok()?))
        })
        .collect()
}

/// `text` without its [`image_marks`], where only words count (a title).
pub fn without_image_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, _) in image_marks(text) {
        out.push_str(&text[at..range.start]);
        at = range.end;
        // One of the two spaces around it goes too.
        if (out.is_empty() || out.ends_with(char::is_whitespace)) && text[at..].starts_with(' ') {
            at += 1;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// Reply to [`crate::Request::ReadChat`] and [`crate::Request::ReadChatBefore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatPage {
    /// This daemon run's log; revisions of another epoch mean nothing.
    pub epoch: u64,
    /// Read from here next (`since`). Not advanced by `ReadChatBefore`.
    pub rev: u64,
    /// Drop everything held for this chat before applying `changes`.
    pub reset: bool,
    /// Whether items older than the oldest sent exist (meaningful with
    /// `reset` and for `ReadChatBefore`).
    pub more_before: bool,
    /// Changes in order: an item is inserted by its id or replaces the one
    /// with it.
    pub changes: Vec<ChatChange>,
    /// The state, if it changed since `since`.
    pub state: Option<ChatState>,
    /// The catalog, if it changed since `since`.
    pub catalog: Option<ChatCatalog>,
}

/// One change to the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatChange {
    /// A new item, or an item's new contents.
    Item(ChatItem),
    /// [`ChatBody::Text`] or [`ChatBody::Thinking`] grew.
    Append {
        /// The item.
        id: u64,
        /// Byte length of its text before this; if the client's differs, it
        /// reads again from `since: 0`.
        at: u64,
        /// What to add.
        text: String,
    },
    /// The item is gone (trimmed, or replaced by an import).
    Removed {
        /// The item.
        id: u64,
    },
}

/// One entry of the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatItem {
    /// Order in the conversation, increasing, never reused.
    pub id: u64,
    /// The tool call ([`ChatTool::call`]) whose subagent said or did this.
    pub parent: Option<String>,
    /// When it began, ms since epoch.
    pub at_ms: u64,
    /// What it is.
    pub body: ChatBody,
}

/// An item's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatBody {
    /// The user's message.
    User {
        /// What was sent.
        input: ChatInput,
        /// Whether the agent has it.
        state: ChatDelivery,
    },
    /// The agent's words, Markdown.
    Text {
        /// So far.
        text: String,
        /// Still being written.
        streaming: bool,
    },
    /// The agent's reasoning, as far as it is shown (may be empty).
    Thinking {
        /// So far.
        text: String,
        /// Still being written.
        streaming: bool,
        /// How long it took, once done.
        duration_ms: Option<u64>,
    },
    /// A tool call.
    Tool(ChatTool),
    /// Something the user should know.
    Notice(ChatNotice),
    /// A turn ended.
    TurnEnd {
        /// How.
        outcome: ChatOutcome,
        /// How long it took.
        duration_ms: u64,
    },
}

/// Where a message to the agent is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatDelivery {
    /// Sent while the agent worked: it takes it at its next step.
    Waiting,
    /// The agent has it.
    Delivered,
    /// It never got there (the agent ended first).
    Lost,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatOutcome {
    /// The agent finished.
    Completed,
    /// The user stopped it, or the daemon ended.
    Interrupted,
    /// An error ended it (a [`ChatNotice`] says which).
    Failed,
}

/// A tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTool {
    /// The agent's id for the call.
    pub call: String,
    /// The tool's name as the agent has it ("Bash", "mcp__x__y").
    pub name: String,
    /// What it does.
    pub detail: ChatToolDetail,
    /// Where it is.
    pub state: ChatToolState,
    /// Its result as text; None while there is none.
    pub output: Option<ChatText>,
    /// How long it ran, once done.
    pub duration_ms: Option<u64>,
}

/// A text that may have been clipped.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatText {
    /// At most [`MAX_CHAT_TEXT_BYTES`].
    pub text: String,
    /// Bytes left out (0: none), from the middle for output, else the end.
    pub clipped: u64,
}

/// Where a tool call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatToolState {
    /// Its input is still being written.
    Preparing,
    /// Waits for the user ([`ChatState::pending`]).
    Asking,
    /// Running.
    Running,
    /// Done.
    Done,
    /// Failed.
    Failed,
    /// The user refused it.
    Denied,
    /// The turn ended before it did.
    Interrupted,
}

/// What a tool call does, by kind of tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatToolDetail {
    /// A shell command.
    Command {
        /// The command line.
        command: String,
        /// What the agent says it does.
        description: Option<String>,
        /// Runs on while the agent does other things.
        background: bool,
    },
    /// Reads a file.
    Read {
        /// File.
        path: String,
        /// First line, 1-based.
        offset: Option<u64>,
        /// Lines.
        limit: Option<u64>,
    },
    /// Searches files by name or contents.
    Search {
        /// Pattern.
        query: String,
        /// Where; None: the working directory.
        path: Option<String>,
    },
    /// Changes a file.
    Edit {
        /// File.
        path: String,
        /// Replacements, in order.
        edits: Vec<ChatEdit>,
    },
    /// Writes a whole file.
    Write {
        /// File.
        path: String,
        /// Its new contents.
        content: ChatText,
    },
    /// Fetches a page or searches the web.
    Web {
        /// URL or query.
        target: String,
    },
    /// Sets the agent's to-do list.
    Todos(Vec<ChatTodo>),
    /// Runs a subagent; its items have this call as [`ChatItem::parent`].
    Agent {
        /// What for, short.
        description: String,
        /// Kind of agent.
        kind: Option<String>,
        /// Its instructions.
        prompt: ChatText,
    },
    /// Asks the user questions.
    Question(Vec<ChatQuestion>),
    /// Proposes a plan, Markdown.
    Plan {
        /// The plan.
        plan: String,
    },
    /// Anything else (MCP and unknown tools).
    Other {
        /// The MCP server, if it is one's tool.
        server: Option<String>,
        /// The tool's name for people.
        label: String,
        /// Its input as indented JSON.
        input: ChatText,
    },
}

/// One replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEdit {
    /// Text replaced.
    pub old: ChatText,
    /// Text put there.
    pub new: ChatText,
    /// Every occurrence.
    pub all: bool,
    /// Line of the change in the file, 1-based, once known.
    pub line: Option<u64>,
}

/// An entry of the agent's to-do list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTodo {
    /// What.
    pub text: String,
    /// Where it is.
    pub state: ChatTodoState,
}

/// Where a to-do is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatTodoState {
    /// Not begun.
    Pending,
    /// Being done.
    Active,
    /// Done.
    Done,
}

/// Something the user should know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatNotice {
    /// What about.
    pub kind: ChatNoticeKind,
    /// In words.
    pub text: String,
}

/// What a notice is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatNoticeKind {
    /// Information (a command's output, a mode change).
    Info,
    /// Earlier conversation was summarized to free context.
    Compacted,
    /// A usage limit is near or reached.
    RateLimit,
    /// The agent is not signed in: it needs its own login, in a terminal.
    SignedOut,
    /// An error.
    Error,
}

/// A chat's state, apart from its items.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatState {
    /// The agent's process.
    pub process: ChatProcess,
    /// The agent's id for the conversation, once it has one.
    pub session: Option<String>,
    /// Set while a turn runs: when it began, ms since epoch.
    pub turn_started_ms: Option<u64>,
    /// What it is doing, when not plainly working ("Compacting").
    pub activity: Option<String>,
    /// Model in use ([`ChatOption::value`], or one not listed).
    pub model: Option<String>,
    /// Permission mode in use ([`ChatOption::value`]).
    pub mode: Option<String>,
    /// An Ask: the mode is locked and plans can't be approved.
    pub read_only: bool,
    /// What waits for the user, oldest first.
    pub pending: Vec<ChatAsk>,
    /// Commands and agents running in the background.
    pub background: Vec<ChatTask>,
    /// The agent's to-do list now.
    pub todos: Vec<ChatTodo>,
    /// Tokens in the context now, and what fits.
    pub context: Option<ChatContext>,
    /// Estimated cost so far, millionths of a dollar.
    pub cost_micros: u64,
    /// Usage limits as last reported.
    pub limits: Vec<ChatLimit>,
    /// The terminal pane that has the session now
    /// ([`crate::Request::OpenChatInTerminal`]); no messages until it ends.
    pub terminal: Option<PaneId>,
}

/// The agent's process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatProcess {
    /// None; the next message starts it.
    #[default]
    Stopped,
    /// Starting.
    Starting,
    /// Up.
    Ready,
}

/// What a chat offers; changes rarely.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatCatalog {
    /// Models.
    pub models: Vec<ChatOption>,
    /// Permission modes.
    pub modes: Vec<ChatOption>,
    /// Slash commands, without the slash.
    pub commands: Vec<ChatCommand>,
    /// The plan the agent is signed in with ("Claude Pro"), if it says.
    pub plan: Option<String>,
    /// The agent's version.
    pub version: Option<String>,
}

/// A choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatOption {
    /// What [`crate::Request::SetChatOption`] takes.
    pub value: String,
    /// For people.
    pub label: String,
    /// More about it (may be empty).
    pub description: String,
}

/// A slash command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatCommand {
    /// Name without the slash.
    pub name: String,
    /// What it does.
    pub description: String,
    /// Its arguments ("<file>"; may be empty).
    pub hint: String,
}

/// Work in the background.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTask {
    /// The agent's id for it.
    pub id: String,
    /// What it is.
    pub title: String,
    /// When it began, ms since epoch.
    pub started_ms: u64,
}

/// Context use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatContext {
    /// Tokens.
    pub used: u64,
    /// Tokens that fit.
    pub max: u64,
}

/// A usage limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatLimit {
    /// Which ("5 hours", "7 days").
    pub label: String,
    /// Used, percent.
    pub used_percent: u32,
    /// When it resets, ms since epoch.
    pub resets_at_ms: Option<u64>,
    /// Reached: the agent refuses work until then.
    pub reached: bool,
}

/// Something that waits for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAsk {
    /// For [`crate::Request::AnswerChat`].
    pub id: String,
    /// The tool call it is about ([`ChatTool::call`]).
    pub call: Option<String>,
    /// What.
    pub kind: ChatAskKind,
}

/// What an ask is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatAskKind {
    /// May it use this tool? Answers: `Allow`, `Deny`.
    Approval {
        /// The tool's name for people.
        tool: String,
        /// What it would do.
        detail: ChatToolDetail,
        /// Why it asks, if the agent says.
        reason: Option<String>,
        /// What `Allow { always: true }` allows from now on, in words;
        /// None: not offered.
        always: Option<String>,
    },
    /// Questions. Answers: `Answers`, `Deny`.
    Question(Vec<ChatQuestion>),
    /// Is this plan right? Answers: `Allow` (start; not in a read-only
    /// chat), `Deny` (keep planning, with what to change).
    Plan {
        /// Markdown.
        plan: String,
    },
}

/// A question to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatQuestion {
    /// The question.
    pub question: String,
    /// A word or two for it.
    pub header: String,
    /// More than one option may be picked.
    pub multi: bool,
    /// Options; the user may always type something else.
    pub options: Vec<ChatOption>,
}

/// Answer to a [`ChatAsk`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatAnswer {
    /// Yes.
    Allow {
        /// And don't ask again ([`ChatAskKind::Approval::always`]).
        always: bool,
        /// Permission mode to go on in, for a plan; None: as it was.
        mode: Option<String>,
    },
    /// No.
    Deny {
        /// What to do instead (may be empty).
        message: String,
    },
    /// One per question, in order: the labels picked (or the user's own
    /// words).
    Answers(Vec<Vec<String>>),
}

/// A setting of a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChatSetting {
    /// Model.
    Model(String),
    /// Permission mode.
    Mode(String),
}

/// A past conversation of a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSession {
    /// For [`StartChatRequest::resume`].
    pub id: String,
    /// Its first message or summary.
    pub title: String,
    /// Last change, ms since epoch.
    pub updated_ms: u64,
    /// The chat that has it already.
    pub pane: Option<PaneId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_marks_are_found_where_they_are() {
        let text = format!("é {} and {}", image_mark(1), image_mark(12));
        let marks = image_marks(&text);
        assert_eq!(marks.iter().map(|m| m.1).collect::<Vec<_>>(), [1, 12]);
        assert_eq!(&text[marks[1].0.clone()], "[Image #12]");
        for not in [
            "[Image #]",
            "[Image #0]",
            "[Image #x]",
            "[Image #1",
            "[Image]",
        ] {
            assert!(image_marks(not).is_empty(), "{not}");
        }
    }

    #[test]
    fn text_without_marks_reads_on() {
        assert_eq!(without_image_marks("see [Image #1] here"), "see here");
        assert_eq!(without_image_marks("[Image #1] fix it"), "fix it");
        assert_eq!(without_image_marks("a [Image #1]\nb"), "a \nb");
        assert_eq!(without_image_marks("plain"), "plain");
    }
}
