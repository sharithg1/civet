//! A chat's conversation: turns the agent's [`Event`]s and the user's
//! messages into the [`Log`]. Holds no process and no clock; what has to
//! happen outside comes back as [`Effect`]s.

use std::collections::{HashMap, HashSet};

use civet_proto::{
    AgentStatus, ChatAnswer, ChatAsk, ChatAskKind, ChatBody, ChatCatalog, ChatContext,
    ChatDelivery, ChatInput, ChatItem, ChatNotice, ChatNoticeKind, ChatOutcome, ChatProcess,
    ChatState, ChatTodo, ChatTodoState, ChatTool, ChatToolDetail, ChatToolState,
    without_image_marks,
};
use serde::{Deserialize, Serialize};

use super::claude::{
    self, Ask, Block, Event, Message, MessageError, Model, StartedBlock, TodoChange, ToolCall,
    ToolResult, TurnEnd,
};
use super::log::{Log, clip_middle};

/// Something to do outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Write this line to the agent.
    Send(String),
    /// The status changed, or a turn began (with its prompt as message).
    Status(AgentStatus, Option<String>),
    /// The agent doesn't have the session: the next start is a new one.
    SessionLost,
}

/// Why an answer was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnswerError {
    /// Nothing waits under that id.
    Gone,
    /// It doesn't fit.
    Invalid(&'static str),
}

/// A turn that runs.
#[derive(Debug, Default)]
struct Turn {
    started_ms: u64,
    /// The message that began it.
    prompt: Option<u64>,
    /// The agent said it began.
    confirmed: bool,
    /// It began because messages were left when the last one ended.
    leftover: bool,
    /// The last text of the agent.
    said: Option<String>,
    /// An error is in the log already.
    noticed: bool,
    /// The user stopped it, at.
    interrupted_ms: Option<u64>,
    /// It was a `/clear`: nothing of it is left to end.
    cleared: bool,
}

/// A block still being written.
#[derive(Debug)]
struct OpenBlock {
    parent: Option<String>,
    index: u64,
    kind: StartedBlock,
    item: Option<u64>,
}

/// A tool call without a result yet.
#[derive(Debug, Clone, Copy)]
struct OpenTool {
    item: u64,
    since_ms: u64,
}

/// An entry of the to-do list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Todo {
    /// The agent's id for it, once known.
    id: Option<String>,
    /// The call that made it, until then.
    call: Option<String>,
    todo: ChatTodo,
}

/// See the module docs.
#[derive(Debug)]
pub(crate) struct Conversation {
    pub(crate) log: Log,
    pub(crate) models: Vec<Model>,
    pub(crate) todos: Vec<Todo>,
    /// The name a transcript gives the session, and whether the user chose it.
    pub(crate) name: Option<(String, bool)>,
    /// The session wakes up by itself; its process must stay.
    pub(crate) loops: bool,
    status: AgentStatus,
    /// What the status is, and why, once nothing is asked any more (a
    /// background subagent can ask across turns); None: as the turn has it.
    under_asks: Option<(AgentStatus, Option<String>)>,
    /// The user's command lets the agent skip permissions.
    bypass: bool,
    /// Full name of the model in use.
    full_model: Option<String>,
    turn: Option<Turn>,
    /// Parts of [`ChatState::pending`] the user doesn't see, same order.
    asks: Vec<Ask>,
    blocks: Vec<OpenBlock>,
    tools: HashMap<String, OpenTool>,
    /// Calls whose subagent runs in the background.
    launched: HashMap<String, OpenTool>,
    /// Calls the user (or a read-only chat) refused.
    refused: HashSet<String>,
    /// Messages the agent has not taken yet: (uuid, item).
    waiting: Vec<(String, u64)>,
    /// The mode to go on in once this plan's call is done.
    mode_after: Option<(String, String)>,
    /// The limit warning shown last.
    warned: Option<String>,
    tokens: Option<u64>,
}

/// The first line of an answer (Markdown) as a status message.
fn headline(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches(['#', '>', '-', '*', ' ']);
    brief(&line.replace("**", "").replace('`', ""))
}

/// `s` as a status message.
fn brief(s: &str) -> Option<String> {
    let s = s.trim();
    let mut out: String = s
        .chars()
        .take(civet_proto::MAX_STATUS_MESSAGE_CHARS)
        .collect();
    out.truncate(out.trim_end().len());
    (!out.is_empty()).then_some(out)
}

impl Conversation {
    pub(crate) fn new(
        epoch: u64,
        state: ChatState,
        catalog: ChatCatalog,
        bypass: bool,
        status: AgentStatus,
    ) -> Self {
        let mut c = Self {
            log: Log::new(epoch, state, catalog),
            models: Vec::new(),
            todos: Vec::new(),
            name: None,
            loops: false,
            status,
            under_asks: None,
            bypass,
            full_model: None,
            turn: None,
            asks: Vec::new(),
            blocks: Vec::new(),
            tools: HashMap::new(),
            launched: HashMap::new(),
            refused: HashSet::new(),
            waiting: Vec::new(),
            mode_after: None,
            warned: None,
            tokens: None,
        };
        c.refresh_modes();
        c
    }

    pub(crate) fn status(&self) -> AgentStatus {
        self.status
    }

    pub(crate) fn in_turn(&self) -> bool {
        self.turn.is_some()
    }

    /// When the running turn was told to stop.
    pub(crate) fn interrupted_ms(&self) -> Option<u64> {
        self.turn.as_ref()?.interrupted_ms
    }

    fn read_only(&self) -> bool {
        self.log.state().read_only
    }

    /// Set the status; None if it is that already.
    fn set_status(&mut self, status: AgentStatus, message: Option<String>) -> Option<Effect> {
        (self.status != status).then(|| {
            self.status = status;
            Effect::Status(status, message)
        })
    }

    pub(crate) fn notice(&mut self, now: u64, kind: ChatNoticeKind, text: impl Into<String>) {
        let text = text.into();
        self.log
            .push(None, now, ChatBody::Notice(ChatNotice { kind, text }));
    }

    pub(crate) fn set_process(&mut self, process: ChatProcess) {
        self.log.update_state(|s| s.process = process);
    }

    // ---- the user ----------------------------------------------------------

    /// The user's message, about to be sent as `uuid`.
    pub(crate) fn prompt(&mut self, now: u64, uuid: &str, input: ChatInput) -> Vec<Effect> {
        let message = brief(&input.text);
        let waits = self.in_turn();
        let item = self.log.push(
            None,
            now,
            ChatBody::User {
                input,
                state: match waits {
                    true => ChatDelivery::Waiting,
                    false => ChatDelivery::Delivered,
                },
            },
        );
        if waits {
            self.waiting.push((uuid.to_owned(), item));
            return Vec::new();
        }
        self.begin_turn(
            now,
            Turn {
                prompt: Some(item),
                ..Turn::default()
            },
            message,
        )
    }

    fn begin_turn(&mut self, now: u64, turn: Turn, message: Option<String>) -> Vec<Effect> {
        self.turn = Some(Turn {
            started_ms: now,
            ..turn
        });
        self.log.update_state(|s| s.turn_started_ms = Some(now));
        if !self.asks.is_empty() {
            return self
                .rest_on(AgentStatus::Running, message)
                .into_iter()
                .collect();
        }
        self.under_asks = None;
        // Also when a self-started turn follows one: activity counts turns.
        self.status = AgentStatus::Running;
        vec![Effect::Status(AgentStatus::Running, message)]
    }

    /// Set the status a turn leaves; while something is asked, that comes
    /// first.
    fn rest_on(&mut self, status: AgentStatus, message: Option<String>) -> Option<Effect> {
        if self.asks.is_empty() {
            self.under_asks = None;
            return self.set_status(status, message);
        }
        self.under_asks = Some((status, message));
        let first = brief(&ask_words(&self.asks[0].kind));
        self.set_status(AgentStatus::NeedsInput, first)
    }

    /// Stop the turn; None if none runs.
    pub(crate) fn interrupt(&mut self, now: u64) -> Option<Effect> {
        let turn = self.turn.as_mut()?;
        turn.interrupted_ms.get_or_insert(now);
        Some(Effect::Send(claude::interrupt()))
    }

    pub(crate) fn answer(
        &mut self,
        now: u64,
        id: &str,
        answer: &ChatAnswer,
    ) -> Result<Vec<Effect>, AnswerError> {
        let i = self
            .asks
            .iter()
            .position(|a| a.id == id)
            .ok_or(AnswerError::Gone)?;
        let ask = &self.asks[i];
        let mut mode_after = None;
        if let ChatAnswer::Allow { mode, .. } = answer {
            if self.read_only() && matches!(ask.kind, ChatAskKind::Plan { .. }) {
                return Err(AnswerError::Invalid("a read-only chat only plans"));
            }
            if let Some(mode) = mode {
                if !self.log.catalog().modes.iter().any(|m| m.value == *mode) {
                    return Err(AnswerError::Invalid("no such permission mode"));
                }
                mode_after = ask.call.clone().map(|c| (c, mode.clone()));
            }
        }
        let line = ask.answer(answer).map_err(AnswerError::Invalid)?;
        let ask = self.asks.remove(i);
        if matches!(ask.kind, ChatAskKind::Plan { .. }) {
            self.mode_after = mode_after;
        }
        let refused = matches!(answer, ChatAnswer::Deny { .. });
        if let Some(call) = &ask.call {
            if refused {
                self.refused.insert(call.clone());
            }
            self.tool_state(
                now,
                call,
                match refused {
                    true => ChatToolState::Denied,
                    false => ChatToolState::Running,
                },
            );
        }
        self.log.update_state(|s| s.pending.retain(|p| p.id != id));
        let mut out = vec![Effect::Send(line)];
        out.extend(self.settle_status());
        Ok(out)
    }

    /// The status once an ask is gone.
    fn settle_status(&mut self) -> Option<Effect> {
        if self.asks.is_empty() && self.status == AgentStatus::NeedsInput {
            let turn = match self.in_turn() {
                true => AgentStatus::Running,
                false => AgentStatus::Done,
            };
            let (status, message) = self.under_asks.take().unwrap_or((turn, None));
            return self.set_status(status, message);
        }
        None
    }

    fn tool_state(&mut self, now: u64, call: &str, state: ChatToolState) {
        if let Some(open) = self.tools.get_mut(call) {
            open.since_ms = now;
            self.log.update(open.item, |b| {
                if let ChatBody::Tool(t) = b {
                    t.state = state;
                }
            });
        }
    }

    // ---- the agent ---------------------------------------------------------

    pub(crate) fn apply(&mut self, now: u64, event: Event) -> Vec<Effect> {
        match event {
            Event::Ready(c) => self.ready(c),
            Event::TurnStarted {
                session,
                model,
                mode,
                version,
            } => return self.turn_started(now, session, model, mode, version),
            Event::Mode(mode) => return self.set_mode(&mode).into_iter().collect(),
            Event::Model(model) => self.set_full_model(model),
            Event::Activity(a) => self.log.update_state(|s| s.activity = a),
            Event::BlockStarted {
                parent,
                index,
                block,
            } => self.block_started(now, parent, index, block),
            Event::BlockGrew {
                parent,
                index,
                text,
            } => self.block_grew(now, &parent, index, &text),
            Event::Message(m) => self.message(now, m),
            Event::ToolResult(r) => return self.tool_result(now, r),
            Event::Notice(kind, text) => {
                self.notice(now, kind, text.clone());
                if let Some(t) = &mut self.turn {
                    t.said.get_or_insert(text);
                }
            }
            Event::PromptTaken(uuid) => {
                if let Some(i) = self.waiting.iter().position(|(u, _)| *u == uuid) {
                    let (_, item) = self.waiting.remove(i);
                    self.delivery(item, ChatDelivery::Delivered);
                }
            }
            Event::Ask(ask) => return self.ask(now, *ask),
            Event::AskGone(id) => {
                if let Some(i) = self.asks.iter().position(|a| a.id == id) {
                    let ask = self.asks.remove(i);
                    if let Some(call) = &ask.call {
                        self.tool_state(now, call, ChatToolState::Running);
                    }
                    self.log.update_state(|s| s.pending.retain(|p| p.id != id));
                    return self.settle_status().into_iter().collect();
                }
            }
            Event::UnknownRequest(id) => return vec![Effect::Send(claude::refuse_request(&id))],
            Event::TaskEnded { call, failed } => {
                if let Some(open) = self.launched.remove(&call) {
                    let state = if failed {
                        ChatToolState::Failed
                    } else {
                        ChatToolState::Done
                    };
                    self.launch_ended(now, open, state);
                }
            }
            Event::Background(tasks) => {
                if tasks.is_empty() {
                    // Any whose end was not told.
                    for (_, open) in std::mem::take(&mut self.launched) {
                        self.launch_ended(now, open, ChatToolState::Done);
                    }
                }
                self.log.update_state(|s| s.background = tasks);
            }
            Event::Limits { limits, warning } => {
                self.log.update_state(|s| s.limits = limits);
                if self.warned != warning {
                    if let Some(w) = &warning {
                        self.notice(now, ChatNoticeKind::RateLimit, w.clone());
                    }
                    self.warned = warning;
                }
            }
            Event::Context(c) => self.log.update_state(|s| s.context = Some(c)),
            Event::TurnEnded(t) => return self.turn_ended(now, t),
            Event::Cleared => self.cleared(now),
            Event::Named { title, by_user } => {
                if by_user || self.name.as_ref().is_none_or(|n| !n.1) {
                    self.name = Some((title, by_user));
                }
            }
            // The chat's title is not part of the conversation.
            Event::TitleMade { .. } => {}
            Event::SettingFailed { model, error } => {
                if model {
                    // Back to what is in use.
                    self.log.update_state(|s| s.model = None);
                    match self.full_model.clone() {
                        Some(full) => self.set_full_model(full),
                        None => self.refresh_modes(),
                    }
                }
                self.notice(now, ChatNoticeKind::Error, error);
            }
            Event::Prompt { input, steer } => self.imported_prompt(now, input, steer),
        }
        Vec::new()
    }

    fn ready(&mut self, c: claude::Catalog) {
        self.set_process(ChatProcess::Ready);
        if !c.models.is_empty() {
            self.models = c.models;
        }
        let models = self.models.iter().map(|m| m.option.clone()).collect();
        self.log.update_catalog(|cat| {
            cat.models = models;
            if !c.commands.is_empty() {
                cat.commands = c.commands;
            }
            cat.plan = c.plan.or(cat.plan.take());
            cat.version = c.version.or(cat.version.take());
        });
        if let Some(mode) = c.mode {
            self.log.update_state(|s| s.mode = Some(mode));
        }
        if let Some(full) = self.full_model.clone() {
            self.set_full_model(full);
        }
        self.refresh_modes();
    }

    fn model_entry(&self) -> Option<&Model> {
        let current = self.log.state().model.as_deref();
        match current {
            Some(c) => self
                .models
                .iter()
                .find(|m| m.option.value == c || m.resolved.as_deref() == Some(c)),
            None => self.models.first(),
        }
    }

    fn refresh_modes(&mut self) {
        let auto = self.model_entry().is_some_and(|m| m.auto);
        let modes = claude::modes(self.read_only(), auto, self.bypass);
        self.log.update_catalog(|c| c.modes = modes);
    }

    /// The agent uses the model with this full name: show it as the choice
    /// that stands for it, the one made if it does.
    fn set_full_model(&mut self, full: String) {
        let stands = |m: &&Model| m.option.value == full || m.resolved.as_deref() == Some(&*full);
        let current = self.log.state().model.as_deref();
        let value = self
            .models
            .iter()
            .filter(stands)
            .find(|m| Some(&*m.option.value) == current)
            .or_else(|| self.models.iter().find(stands))
            .map_or_else(|| full.clone(), |m| m.option.value.clone());
        self.full_model = Some(full);
        self.choose_model(value);
    }

    /// The user's choice of model.
    pub(crate) fn choose_model(&mut self, value: String) {
        self.log.update_state(|s| s.model = Some(value));
        self.refresh_modes();
    }

    /// The mode in use; a read-only chat goes back to planning.
    pub(crate) fn set_mode(&mut self, mode: &str) -> Option<Effect> {
        if self.read_only() && mode != "plan" {
            return Some(Effect::Send(claude::set_mode("plan")));
        }
        self.log.update_state(|s| s.mode = Some(mode.to_owned()));
        None
    }

    fn turn_started(
        &mut self,
        now: u64,
        session: Option<String>,
        model: Option<String>,
        mode: Option<String>,
        version: Option<String>,
    ) -> Vec<Effect> {
        if session.is_some() {
            self.log.update_state(|s| s.session = session);
        }
        if version.is_some() {
            self.log.update_catalog(|c| c.version = version);
        }
        if let Some(model) = model {
            self.set_full_model(model);
        }
        let mut out: Vec<Effect> = mode.and_then(|m| self.set_mode(&m)).into_iter().collect();
        match &mut self.turn {
            Some(t) => {
                t.confirmed = true;
                if std::mem::take(&mut t.leftover) {
                    // It takes everything that waited.
                    for (_, item) in std::mem::take(&mut self.waiting) {
                        self.delivery(item, ChatDelivery::Delivered);
                    }
                }
            }
            None => out.extend(self.begin_turn(
                now,
                Turn {
                    confirmed: true,
                    ..Turn::default()
                },
                None,
            )),
        }
        out
    }

    fn delivery(&mut self, item: u64, to: ChatDelivery) {
        self.log.update(item, |b| {
            if let ChatBody::User { state, .. } = b {
                *state = to;
            }
        });
    }

    fn block_started(&mut self, now: u64, parent: Option<String>, index: u64, kind: StartedBlock) {
        // Blocks come one after the other, each finished before the next:
        // one that is not was given up (the request is retried).
        while let Some(i) = self.blocks.iter().position(|b| b.parent == parent) {
            let b = self.blocks.remove(i);
            if let StartedBlock::Tool { call, .. } = &b.kind {
                self.tools.remove(call);
            }
            if let Some(item) = b.item {
                self.log.remove(item);
            }
        }
        let item = match &kind {
            // Text gets its item with its first words.
            StartedBlock::Text => None,
            StartedBlock::Thinking => Some(self.log.push(
                parent.clone(),
                now,
                ChatBody::Thinking {
                    text: String::new(),
                    streaming: true,
                    duration_ms: None,
                },
            )),
            StartedBlock::Tool { call, name } => Some(self.push_tool(
                now,
                parent.clone(),
                call,
                name,
                claude::tool_detail(name),
                ChatToolState::Preparing,
            )),
        };
        self.blocks.push(OpenBlock {
            parent,
            index,
            kind,
            item,
        });
    }

    fn push_tool(
        &mut self,
        now: u64,
        parent: Option<String>,
        call: &str,
        name: &str,
        detail: ChatToolDetail,
        state: ChatToolState,
    ) -> u64 {
        let item = self.log.push(
            parent,
            now,
            ChatBody::Tool(ChatTool {
                call: call.to_owned(),
                name: name.to_owned(),
                detail,
                state,
                output: None,
                duration_ms: None,
            }),
        );
        self.tools.insert(
            call.to_owned(),
            OpenTool {
                item,
                since_ms: now,
            },
        );
        item
    }

    fn block_grew(&mut self, now: u64, parent: &Option<String>, index: u64, text: &str) {
        let Some(b) = self
            .blocks
            .iter_mut()
            .find(|b| b.parent == *parent && b.index == index)
        else {
            return;
        };
        let item = match (b.item, &b.kind) {
            (Some(item), _) => item,
            (None, StartedBlock::Text) => {
                let item = self.log.push(
                    parent.clone(),
                    now,
                    ChatBody::Text {
                        text: String::new(),
                        streaming: true,
                    },
                );
                b.item = Some(item);
                item
            }
            _ => return,
        };
        self.log.append(item, text);
    }

    /// The streamed item a finished block replaces.
    fn take_block(
        &mut self,
        parent: &Option<String>,
        kind: impl Fn(&StartedBlock) -> bool,
    ) -> Option<u64> {
        let i = self
            .blocks
            .iter()
            .position(|b| b.parent == *parent && kind(&b.kind))?;
        self.blocks.remove(i).item
    }

    fn message(&mut self, now: u64, m: Message) {
        if m.parent.is_none() && m.tokens.is_some() {
            self.tokens = m.tokens;
        }
        for block in m.blocks {
            match block {
                Block::Text(text) => {
                    let streamed = self.take_block(&m.parent, |k| *k == StartedBlock::Text);
                    if let Some(error) = m.error {
                        if let Some(item) = streamed {
                            self.log.remove(item);
                        }
                        self.error_message(now, error, text);
                        continue;
                    }
                    if m.parent.is_none()
                        && let Some(t) = &mut self.turn
                        && !text.trim().is_empty()
                    {
                        t.said = Some(text.clone());
                    }
                    self.finish_block(
                        now,
                        &m.parent,
                        streamed,
                        text.trim().is_empty(),
                        ChatBody::Text {
                            text,
                            streaming: false,
                        },
                    );
                }
                Block::Thinking { text, duration_ms } => {
                    let streamed = self.take_block(&m.parent, |k| *k == StartedBlock::Thinking);
                    self.finish_block(
                        now,
                        &m.parent,
                        streamed,
                        text.trim().is_empty() && duration_ms.is_none(),
                        ChatBody::Thinking {
                            text,
                            streaming: false,
                            duration_ms,
                        },
                    );
                }
                Block::Tool(call) => {
                    self.take_block(
                        &m.parent,
                        |k| matches!(k, StartedBlock::Tool { call: c, .. } if *c == call.call),
                    );
                    self.tool_call(now, m.parent.clone(), call);
                }
            }
        }
    }

    fn finish_block(
        &mut self,
        now: u64,
        parent: &Option<String>,
        streamed: Option<u64>,
        empty: bool,
        body: ChatBody,
    ) {
        match (streamed, empty) {
            (Some(item), true) => self.log.remove(item),
            (Some(item), false) => self.log.update(item, |b| *b = body),
            (None, true) => {}
            (None, false) => {
                self.log.push(parent.clone(), now, body);
            }
        }
    }

    /// An error that comes as a message of the agent.
    fn error_message(&mut self, now: u64, error: MessageError, text: String) {
        let (kind, text) = match error {
            MessageError::SignedOut => (
                ChatNoticeKind::SignedOut,
                "Claude is not signed in on this machine. Sign in with its own login in a \
                 terminal, then send the message again."
                    .to_owned(),
            ),
            MessageError::RateLimit => (ChatNoticeKind::RateLimit, text),
            MessageError::Other => (ChatNoticeKind::Error, text),
        };
        self.notice(now, kind, text);
        if let Some(t) = &mut self.turn {
            t.noticed = true;
        }
    }

    fn tool_call(&mut self, now: u64, parent: Option<String>, c: ToolCall) {
        self.loops |= c.loops;
        let detail = match c.todo {
            Some(change) => self.change_todos(parent.is_some(), &c.call, change, c.detail),
            None => c.detail,
        };
        match self.tools.get(&c.call).map(|t| t.item) {
            Some(item) => {
                self.log.update(item, |b| {
                    if let ChatBody::Tool(t) = b {
                        t.detail = detail;
                        if t.state == ChatToolState::Preparing {
                            t.state = ChatToolState::Running;
                        }
                    }
                });
                if let Some(t) = self.tools.get_mut(&c.call) {
                    t.since_ms = now;
                }
            }
            None => {
                self.push_tool(
                    now,
                    parent,
                    &c.call,
                    &c.name,
                    detail,
                    ChatToolState::Running,
                );
            }
        }
    }

    /// Apply a change to the list; what the call shows.
    fn change_todos(
        &mut self,
        subagent: bool,
        call: &str,
        change: TodoChange,
        detail: ChatToolDetail,
    ) -> ChatToolDetail {
        let pending = |text: String| ChatTodo {
            text,
            state: ChatTodoState::Pending,
        };
        if subagent {
            // Its own list, of which only this is known.
            return match change {
                TodoChange::Add(text) => ChatToolDetail::Todos(vec![pending(text)]),
                _ => detail,
            };
        }
        match change {
            TodoChange::Set(list) => {
                self.todos = list
                    .into_iter()
                    .map(|todo| Todo {
                        id: None,
                        call: None,
                        todo,
                    })
                    .collect();
            }
            TodoChange::Add(text) => {
                // A new list begins once the old one is done.
                if self
                    .todos
                    .iter()
                    .all(|t| t.todo.state == ChatTodoState::Done)
                {
                    self.todos.clear();
                }
                self.todos.push(Todo {
                    id: None,
                    call: Some(call.to_owned()),
                    todo: pending(text),
                });
            }
            TodoChange::Update {
                id,
                text,
                state,
                delete,
            } => {
                if let Some(i) = self.todos.iter().position(|t| t.id.as_ref() == Some(&id)) {
                    if delete {
                        self.todos.remove(i);
                    } else {
                        let t = &mut self.todos[i].todo;
                        t.text = text.unwrap_or_else(|| std::mem::take(&mut t.text));
                        t.state = state.unwrap_or(t.state);
                    }
                }
            }
        }
        let list: Vec<ChatTodo> = self.todos.iter().map(|t| t.todo.clone()).collect();
        self.log.update_state(|s| s.todos.clone_from(&list));
        ChatToolDetail::Todos(list)
    }

    fn launch_ended(&mut self, now: u64, open: OpenTool, state: ChatToolState) {
        self.log.update(open.item, |b| {
            if let ChatBody::Tool(t) = b {
                t.state = state;
                t.duration_ms = Some(now.saturating_sub(open.since_ms));
            }
        });
    }

    fn tool_result(&mut self, now: u64, r: ToolResult) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(i) = self
            .asks
            .iter()
            .position(|a| a.call.as_ref() == Some(&r.call))
        {
            let id = self.asks.remove(i).id;
            self.log.update_state(|s| s.pending.retain(|p| p.id != id));
            out.extend(self.settle_status());
        }
        if let Some(id) = r.todo_id
            && let Some(t) = self
                .todos
                .iter_mut()
                .find(|t| t.call.as_ref() == Some(&r.call))
        {
            t.id = Some(id);
            t.call = None;
        }
        if let Some((call, mode)) = self.mode_after.take() {
            if call == r.call {
                out.push(Effect::Send(claude::set_mode(&mode)));
            } else {
                self.mode_after = Some((call, mode));
            }
        }
        let refused = self.refused.remove(&r.call);
        let Some(open) = self.tools.remove(&r.call) else {
            return out;
        };
        if r.launched && !r.failed {
            self.launched.insert(r.call, open);
            return out;
        }
        let state = match (r.failed, self.interrupted_ms().is_some()) {
            _ if refused || r.denied => ChatToolState::Denied,
            (true, true) => ChatToolState::Interrupted,
            (true, false) => ChatToolState::Failed,
            (false, _) => ChatToolState::Done,
        };
        self.log.update(open.item, |b| {
            if let ChatBody::Tool(t) = b {
                t.state = state;
                t.duration_ms = Some(now.saturating_sub(open.since_ms));
                t.output = (!r.output.is_empty() && !matches!(t.detail, ChatToolDetail::Todos(_)))
                    .then(|| clip_middle(&r.output));
                claude::place_edits(&mut t.detail, &r.hunks);
            }
        });
        out
    }

    fn ask(&mut self, now: u64, mut ask: Ask) -> Vec<Effect> {
        if self.read_only() {
            if ask.edits_files {
                if let Some(call) = &ask.call {
                    self.refused.insert(call.clone());
                }
                let deny = ChatAnswer::Deny {
                    message: "This chat is read-only: look and answer, but change nothing.".into(),
                };
                return ask.answer(&deny).map(Effect::Send).into_iter().collect();
            }
            if let ChatAskKind::Approval { always, .. } = &mut ask.kind {
                *always = None;
            }
        }
        if let Some(call) = &ask.call {
            self.tool_state(now, call, ChatToolState::Asking);
        }
        let shown = ChatAsk {
            id: ask.id.clone(),
            call: ask.call.clone(),
            kind: ask.kind.clone(),
        };
        let message = brief(&ask_words(&ask.kind));
        self.asks.push(ask);
        self.log.update_state(|s| s.pending.push(shown));
        // A second ask too: it is news.
        self.status = AgentStatus::NeedsInput;
        vec![Effect::Status(AgentStatus::NeedsInput, message)]
    }

    fn turn_ended(&mut self, now: u64, t: TurnEnd) -> Vec<Effect> {
        if let Some(cost) = t.cost_micros {
            // The session's total. A process that counts from zero again
            // must not take back what is known.
            self.log
                .update_state(|s| s.cost_micros = s.cost_micros.max(cost));
        }
        if let (Some(used), Some(max), None) =
            (self.tokens, t.context_max, self.log.state().context)
        {
            self.log
                .update_state(|s| s.context = Some(ChatContext { used, max }));
        }
        let mut out = Vec::new();
        let (outcome, error) = if t.no_such_session {
            out.push(Effect::SessionLost);
            self.lose_prompt();
            (
                ChatOutcome::Failed,
                Some(
                    "Claude no longer has this conversation on this machine. The next message \
                     starts a new one."
                        .to_owned(),
                ),
            )
        } else if t.interrupted {
            (ChatOutcome::Interrupted, None)
        } else if t.error.is_some() {
            (ChatOutcome::Failed, t.error)
        } else {
            (ChatOutcome::Completed, None)
        };
        // A command answers only in the result.
        if outcome == ChatOutcome::Completed
            && !t.text.trim().is_empty()
            && self.turn.as_ref().is_some_and(|t| t.said.is_none())
        {
            self.log.push(
                None,
                now,
                ChatBody::Text {
                    text: t.text.clone(),
                    streaming: false,
                },
            );
        }
        out.extend(self.end_turn(now, outcome, error, t.duration_ms, &t.text));
        if !t.no_such_session {
            out.push(Effect::Send(claude::get_context()));
        }
        out
    }

    /// The agent forgot everything: so does the log, except for messages it
    /// has not taken yet.
    fn cleared(&mut self, now: u64) {
        let waiting: Vec<ChatItem> = self
            .waiting
            .iter()
            .filter_map(|(_, item)| self.log.get(*item).cloned())
            .collect();
        self.log.replace(Vec::new());
        self.blocks.clear();
        self.tools.clear();
        self.launched.clear();
        self.refused.clear();
        self.asks.clear();
        self.mode_after = None;
        self.todos.clear();
        self.tokens = None;
        self.loops = false;
        self.log.update_state(|s| {
            s.pending.clear();
            s.todos.clear();
            s.context = None;
        });
        if let Some(t) = &mut self.turn {
            t.cleared = true;
            t.prompt = None;
            t.said = None;
            // What waits is for the turns after this one.
            t.leftover = false;
        }
        self.notice(now, ChatNoticeKind::Info, "Started a new conversation");
        for item in waiting {
            let id = self.log.push(item.parent, item.at_ms, item.body);
            if let Some(w) = self.waiting.iter_mut().find(|w| w.1 == item.id) {
                w.1 = id;
            }
        }
    }

    fn lose_prompt(&mut self) {
        if let Some(item) = self.turn.as_ref().and_then(|t| t.prompt) {
            self.delivery(item, ChatDelivery::Lost);
        }
    }

    /// End the turn, if one runs, and everything open in it.
    fn end_turn(
        &mut self,
        now: u64,
        outcome: ChatOutcome,
        error: Option<String>,
        duration_ms: Option<u64>,
        last_words: &str,
    ) -> Vec<Effect> {
        self.close_open();
        let turn = self.turn.take();
        if let Some(e) = &error
            && !turn.as_ref().is_some_and(|t| t.noticed)
        {
            self.notice(now, ChatNoticeKind::Error, e.clone());
        }
        self.log.update_state(|s| {
            s.turn_started_ms = None;
            s.activity = None;
        });
        let said = turn.as_ref().and_then(|t| t.said.clone());
        if let Some(t) = turn.as_ref().filter(|t| !t.cleared) {
            self.log.push(
                None,
                now,
                ChatBody::TurnEnd {
                    outcome,
                    duration_ms: duration_ms.unwrap_or(now.saturating_sub(t.started_ms)),
                },
            );
        }
        if turn.is_none() && outcome != ChatOutcome::Failed {
            return self.settle_status().into_iter().collect();
        }
        if let Some((_, first)) = self.waiting.first()
            && outcome != ChatOutcome::Failed
        {
            // The agent goes on with what it had not taken.
            let message = match self.log.get(*first).map(|i| &i.body) {
                Some(ChatBody::User { input, .. }) => brief(&input.text),
                _ => None,
            };
            let turn = Turn {
                leftover: true,
                prompt: Some(*first),
                ..Turn::default()
            };
            return self.begin_turn(now, turn, message);
        }
        let (status, message) = match outcome {
            ChatOutcome::Completed => (
                AgentStatus::Done,
                headline(last_words).or_else(|| headline(&said.unwrap_or_default())),
            ),
            // Not Done: a queued prompt must not follow what the user
            // stopped.
            ChatOutcome::Interrupted => (AgentStatus::Idle, None),
            ChatOutcome::Failed => (AgentStatus::Failed, brief(&error.unwrap_or_default())),
        };
        self.rest_on(status, message).into_iter().collect()
    }

    /// Nothing is being written, run or asked any more (except background
    /// subagents' calls, whose results still come).
    fn close_open(&mut self) {
        for b in std::mem::take(&mut self.blocks) {
            let Some(item) = b.item else { continue };
            let empty = matches!(
                self.log.get(item).map(|i| &i.body),
                Some(ChatBody::Text { text, .. } | ChatBody::Thinking { text, .. })
                    if text.trim().is_empty()
            );
            if empty {
                self.log.remove(item);
                continue;
            }
            self.log.update(item, |b| {
                if let ChatBody::Text { streaming, .. } | ChatBody::Thinking { streaming, .. } = b {
                    *streaming = false;
                }
            });
        }
        let background = !self.log.state().background.is_empty();
        let log = &mut self.log;
        let mut ended = HashSet::new();
        self.tools.retain(|call, open| {
            let subagents = log.get(open.item).is_some_and(|i| i.parent.is_some());
            if background && subagents {
                return true;
            }
            log.update(open.item, |b| {
                if let ChatBody::Tool(t) = b
                    && t.state != ChatToolState::Denied
                {
                    t.state = ChatToolState::Interrupted;
                }
            });
            ended.insert(call.clone());
            false
        });
        // The turn's own go with it.
        let waits =
            |call: &Option<String>| background && !call.as_ref().is_some_and(|c| ended.contains(c));
        self.asks.retain(|a| waits(&a.call));
        self.log
            .update_state(|s| s.pending.retain(|p| waits(&p.call)));
        self.refused.clear();
        self.mode_after = None;
    }

    /// The process is gone: by request (`error` None), or not.
    pub(crate) fn exited(&mut self, now: u64, error: Option<String>) -> Vec<Effect> {
        self.log.update_state(|s| {
            s.process = ChatProcess::Stopped;
            s.background.clear();
            s.activity = None;
        });
        for (_, open) in std::mem::take(&mut self.launched) {
            self.launch_ended(now, open, ChatToolState::Interrupted);
        }
        self.loops = false;
        self.warned = None;
        if self.turn.as_ref().is_some_and(|t| !t.confirmed) {
            self.lose_prompt();
        }
        for (_, item) in std::mem::take(&mut self.waiting) {
            self.delivery(item, ChatDelivery::Lost);
        }
        self.asks.clear();
        self.log.update_state(|s| s.pending.clear());
        match error {
            Some(e) => self.end_turn(now, ChatOutcome::Failed, Some(e), None, ""),
            None => self.end_turn(now, ChatOutcome::Interrupted, None, None, ""),
        }
    }

    // ---- transcripts -------------------------------------------------------

    fn imported_prompt(&mut self, now: u64, input: ChatInput, steer: bool) {
        if steer && self.in_turn() {
            let state = ChatDelivery::Delivered;
            self.log.push(None, now, ChatBody::User { input, state });
            return;
        }
        self.end_imported_turn(now);
        // Transcripts name this command after what it did.
        let last = self.log.items().rev().map(|i| &i.body);
        let compacted = last
            .skip_while(|b| matches!(b, ChatBody::TurnEnd { .. }))
            .take(1)
            .any(|b| matches!(b, ChatBody::Notice(n) if n.kind == ChatNoticeKind::Compacted));
        if compacted && input.text.starts_with("/compact") {
            return;
        }
        if input == ChatInput::default() {
            self.begin_turn(now, Turn::default(), None);
        } else {
            self.prompt(now, "", input);
        }
    }

    /// Transcripts don't say when a turn ended: with its last item.
    fn end_imported_turn(&mut self, now: u64) {
        let Some(turn) = &self.turn else { return };
        let last = self.log.items().last();
        let ended = last.map_or(now, |i| i.at_ms).min(now);
        let outcome = match last.map(|i| &i.body) {
            Some(ChatBody::Text { .. } | ChatBody::Notice(_)) => ChatOutcome::Completed,
            _ => ChatOutcome::Interrupted,
        };
        let duration = ended.saturating_sub(turn.started_ms);
        self.end_turn(ended, outcome, None, Some(duration), "");
    }

    /// The conversation a transcript tells.
    pub(crate) fn imported(events: impl Iterator<Item = (u64, Event)>) -> Self {
        let mut c = Self::new(
            0,
            ChatState::default(),
            ChatCatalog::default(),
            false,
            AgentStatus::Idle,
        );
        let mut last = 0;
        for (at, event) in events {
            last = at.max(last);
            c.apply(last, event);
        }
        c.end_imported_turn(last);
        c
    }

    /// Replace the log by that of an imported conversation.
    pub(crate) fn adopt(&mut self, from: Self) {
        self.log.replace(from.log.items().cloned().collect());
        self.todos = from.todos;
        let todos = from.log.state().todos.clone();
        self.log.update_state(|s| s.todos = todos);
    }

    /// A title from the first message.
    pub(crate) fn first_prompt(&self) -> Option<String> {
        self.log.items().find_map(|i| match &i.body {
            ChatBody::User { input, .. } => title_from(&input.text),
            _ => None,
        })
    }

    // ---- a daemon restart --------------------------------------------------

    /// Take what was stored (into a new conversation with the stored
    /// state), closing what was open: its process is gone.
    pub(crate) fn restore(&mut self, models: Vec<Model>, todos: Vec<Todo>, items: Vec<ChatItem>) {
        self.models = models;
        self.todos = todos;
        self.refresh_modes();
        self.log.restore(items);
        let open: Vec<u64> = self.log.items().map(|i| i.id).collect();
        for id in open {
            self.log.update(id, |b| match b {
                ChatBody::User { state, .. } if *state == ChatDelivery::Waiting => {
                    *state = ChatDelivery::Lost;
                }
                ChatBody::Text { streaming, .. } | ChatBody::Thinking { streaming, .. } => {
                    *streaming = false;
                }
                ChatBody::Tool(t)
                    if matches!(
                        t.state,
                        ChatToolState::Preparing | ChatToolState::Asking | ChatToolState::Running
                    ) =>
                {
                    t.state = ChatToolState::Interrupted;
                }
                _ => {}
            });
        }
        if let Some(started_ms) = self.log.state().turn_started_ms {
            let last = self.log.items().last().map_or(started_ms, |i| i.at_ms);
            self.log.push(
                None,
                last,
                ChatBody::TurnEnd {
                    outcome: ChatOutcome::Interrupted,
                    duration_ms: last.saturating_sub(started_ms),
                },
            );
        }
        self.log.update_state(|s| {
            s.process = ChatProcess::Stopped;
            s.turn_started_ms = None;
            s.activity = None;
            s.pending.clear();
            s.background.clear();
            s.terminal = None;
        });
        if matches!(self.status, AgentStatus::Running | AgentStatus::NeedsInput) {
            self.status = AgentStatus::Idle;
        }
    }
}

/// What an ask is about, for a notification.
fn ask_words(kind: &ChatAskKind) -> String {
    match kind {
        ChatAskKind::Question(q) => q.first().map(|q| q.question.clone()).unwrap_or_default(),
        ChatAskKind::Plan { .. } => "The plan is ready for review".into(),
        ChatAskKind::Approval { tool, detail, .. } => match detail {
            ChatToolDetail::Command { command, .. } => format!("Run: {command}"),
            ChatToolDetail::Edit { path, .. } => format!("Edit {path}"),
            ChatToolDetail::Write { path, .. } => format!("Write {path}"),
            ChatToolDetail::Read { path, .. } => format!("Read {path}"),
            ChatToolDetail::Web { target } => format!("Open {target}"),
            _ => format!("Use {tool}"),
        },
    }
}

/// A title from a message: its first line with words, about 80 characters.
pub(crate) fn title_from(text: &str) -> Option<String> {
    let text = without_image_marks(text);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.chars().count() <= 80 {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(79).collect();
    let end = match cut.rfind(' ') {
        Some(i) if i > 40 => i,
        _ => cut.len(),
    };
    Some(format!("{}…", cut[..end].trim_end()))
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;
