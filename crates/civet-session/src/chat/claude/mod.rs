//! Claude Code's stream-json protocol (`claude -p --input-format stream-json
//! --output-format stream-json`): its lines as [`Event`]s, and the lines
//! sent to it. This is the only part of the chat that knows the agent.
//!
//! Everything is optional here: a line, field or kind that is not
//! understood is skipped (docs/CHAT.md, "Rules"). Verified against claude
//! 2.1.358.

mod args;
mod tools;
pub(crate) mod transcript;

use civet_proto::{
    ChatAnswer, ChatAskKind, ChatCommand, ChatContext, ChatInput, ChatLimit, ChatNoticeKind,
    ChatOption, ChatTask, ChatToolDetail, image_marks,
};
use serde_json::{Value, json};

use super::log::clip_noting;
pub(crate) use args::{Command, Launch, UserCommand, is_session_id, resumed_session};
pub(crate) use tools::{Hunk, TodoChange, place_edits};

/// Something the agent said or did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    /// The answer to [`initialize`].
    Ready(Catalog),
    /// A turn begins (also one the agent starts by itself).
    TurnStarted {
        session: Option<String>,
        model: Option<String>,
        mode: Option<String>,
        version: Option<String>,
    },
    Mode(String),
    Model(String),
    /// What it does, when not plainly working.
    Activity(Option<String>),
    /// A block of a message is being written. Blocks are finished by
    /// [`Event::Message`], one at a time, in order.
    BlockStarted {
        parent: Option<String>,
        index: u64,
        block: StartedBlock,
    },
    /// Its text grew.
    BlockGrew {
        parent: Option<String>,
        index: u64,
        text: String,
    },
    Message(Message),
    ToolResult(ToolResult),
    /// Background work that `call` started ended.
    TaskEnded {
        call: String,
        failed: bool,
    },
    Notice(ChatNoticeKind, String),
    /// The agent took a message sent during a turn.
    PromptTaken(String),
    Ask(Box<Ask>),
    /// It no longer waits for this ask.
    AskGone(String),
    /// A request the daemon can't do anything with; answered with
    /// [`refuse_request`].
    UnknownRequest(String),
    Background(Vec<ChatTask>),
    Limits {
        limits: Vec<ChatLimit>,
        /// Which is near or reached, in words.
        warning: Option<String>,
    },
    Context(ChatContext),
    TurnEnded(TurnEnd),
    /// `/clear`: it forgot the conversation and goes on in a new session,
    /// which the next [`Event::TurnStarted`] names.
    Cleared,
    /// The answer to [`generate_title`] for this session; no title: it
    /// could not.
    TitleMade {
        session: String,
        title: Option<String>,
    },
    /// The session has a name; `by_user`: they gave it (`/rename`).
    Named {
        title: String,
        by_user: bool,
    },
    /// A setting (the model, else the mode) was refused.
    SettingFailed {
        model: bool,
        error: String,
    },
    /// The user's message (transcripts only: live ones are the daemon's).
    /// An empty one stands for work the agent began by itself.
    Prompt {
        input: ChatInput,
        /// Taken during a turn.
        steer: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartedBlock {
    Text,
    Thinking,
    Tool { call: String, name: String },
}

/// Finished blocks of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) parent: Option<String>,
    pub(crate) blocks: Vec<Block>,
    /// It is an error, not the agent's words.
    pub(crate) error: Option<MessageError>,
    /// Tokens in the context after it.
    pub(crate) tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageError {
    SignedOut,
    RateLimit,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block {
    Text(String),
    Thinking {
        text: String,
        duration_ms: Option<u64>,
    },
    Tool(ToolCall),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolCall {
    pub(crate) call: String,
    pub(crate) name: String,
    pub(crate) detail: ChatToolDetail,
    pub(crate) todo: Option<TodoChange>,
    /// The session will wake up by itself.
    pub(crate) loops: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResult {
    pub(crate) call: String,
    pub(crate) output: String,
    pub(crate) failed: bool,
    pub(crate) denied: bool,
    /// Where files changed.
    pub(crate) hunks: Vec<Hunk>,
    /// Id of the to-do it made ([`TodoChange::Add`]).
    pub(crate) todo_id: Option<String>,
    /// Only that a subagent started in the background; it goes on.
    pub(crate) launched: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TurnEnd {
    pub(crate) interrupted: bool,
    /// Why it failed.
    pub(crate) error: Option<String>,
    pub(crate) duration_ms: Option<u64>,
    /// The whole session's.
    pub(crate) cost_micros: Option<u64>,
    /// Its last words.
    pub(crate) text: String,
    /// `--resume` named a session the agent doesn't have.
    pub(crate) no_such_session: bool,
    pub(crate) context_max: Option<u64>,
}

/// See [`Event::Ready`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Catalog {
    pub(crate) models: Vec<Model>,
    pub(crate) commands: Vec<ChatCommand>,
    pub(crate) plan: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Model {
    pub(crate) option: ChatOption,
    /// The full name turns report.
    pub(crate) resolved: Option<String>,
    /// Has the mode "auto".
    pub(crate) auto: bool,
}

/// A question to the user, with what its answer needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ask {
    pub(crate) id: String,
    pub(crate) call: Option<String>,
    pub(crate) kind: ChatAskKind,
    /// Allowing it would change files.
    pub(crate) edits_files: bool,
    input: Value,
    suggestions: Value,
}

/// Before what the user said while refusing: without it the agent takes the
/// words for the tool's output.
const REFUSED_WITH: &str =
    "The user refused this call and gave this instruction to follow instead:\n";

impl Ask {
    /// The line that answers it; Err: the answer does not fit.
    pub(crate) fn answer(&self, answer: &ChatAnswer) -> Result<String, &'static str> {
        let mut input = self.input.clone();
        let mut response = json!({ "behavior": "allow" });
        match (answer, &self.kind) {
            (ChatAnswer::Deny { message }, _) => {
                let message = match message.trim() {
                    "" => "The user refused this. Ask what to do instead if it isn't clear.".into(),
                    m => format!("{REFUSED_WITH}{m}"),
                };
                return Ok(self.reply(&json!({ "behavior": "deny", "message": message })));
            }
            (ChatAnswer::Allow { always: true, .. }, ChatAskKind::Approval { always, .. }) => {
                if always.is_none() {
                    return Err("this can't be allowed from now on");
                }
                response["updatedPermissions"] = self.suggestions.clone();
            }
            (ChatAnswer::Allow { .. }, ChatAskKind::Approval { .. } | ChatAskKind::Plan { .. }) => {
            }
            (ChatAnswer::Answers(answers), ChatAskKind::Question(questions)) => {
                if answers.len() != questions.len() {
                    return Err("one answer per question is needed");
                }
                let map: serde_json::Map<String, Value> = questions
                    .iter()
                    .zip(answers)
                    .map(|(q, a)| (q.question.clone(), a.join(", ").into()))
                    .collect();
                input["answers"] = map.into();
            }
            _ => return Err("this answer doesn't fit what was asked"),
        }
        response["updatedInput"] = input;
        Ok(self.reply(&response))
    }

    fn reply(&self, response: &Value) -> String {
        json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": self.id, "response": response}})
        .to_string()
    }
}

/// An image shown to the agent.
#[derive(Debug, Clone)]
pub(crate) struct Image {
    pub(crate) media_type: &'static str,
    pub(crate) base64: String,
}

// Ids of the daemon's own requests: the answer carries only the id, so it
// says what was asked.
const INIT: &str = "init";
const CONTEXT: &str = "context";
const MODE: &str = "mode";
const MODEL: &str = "model";
/// Before the session it is for.
const TITLE: &str = "title:";
/// Most characters of a message a title is made from.
const MAX_TITLE_SOURCE: usize = 2000;

fn request(id: &str, request: &Value) -> String {
    json!({"type": "control_request", "request_id": id, "request": request}).to_string()
}

/// The first line sent; answered with [`Event::Ready`].
pub(crate) fn initialize() -> String {
    request(INIT, &json!({"subtype": "initialize"}))
}

pub(crate) fn interrupt() -> String {
    request("interrupt", &json!({"subtype": "interrupt"}))
}

pub(crate) fn get_context() -> String {
    request(CONTEXT, &json!({"subtype": "get_context_usage"}))
}

/// Ask for a name for `session`, whose user wrote `text`; the agent keeps it
/// with the session. One the user gave stays, and is the answer.
pub(crate) fn generate_title(session: &str, text: &str) -> String {
    let about: String = text.chars().take(MAX_TITLE_SOURCE).collect();
    request(
        &format!("{TITLE}{session}"),
        &json!({"subtype": "generate_session_title", "description": about, "persist": true}),
    )
}

pub(crate) fn set_mode(mode: &str) -> String {
    request(
        MODE,
        &json!({"subtype": "set_permission_mode", "mode": mode}),
    )
}

pub(crate) fn set_model(model: &str) -> String {
    request(MODEL, &json!({"subtype": "set_model", "model": model}))
}

pub(crate) fn refuse_request(id: &str) -> String {
    json!({"type": "control_response", "response": {
        "subtype": "error", "request_id": id, "error": "not supported by this client"}})
    .to_string()
}

/// A message to the agent; `uuid` names it in [`Event::PromptTaken`].
/// `images` has one entry per file, None for a file given by its path. What
/// the text marks ([`image_marks`]) goes where its mark is; other images go
/// first, and other paths last.
pub(crate) fn user_message(
    uuid: &str,
    text: &str,
    files: &[String],
    images: &[Option<Image>],
) -> String {
    let image = |i: &Image| {
        json!({"type": "image", "source": {
            "type": "base64", "media_type": i.media_type, "data": i.base64}})
    };
    let words = |s: &str| json!({"type": "text", "text": s});
    let mut placed = vec![false; files.len()];
    let mut blocks = Vec::new();
    let mut part = String::new();
    let mut at = 0;
    for (range, n) in image_marks(text) {
        // The mark stays: the text can name the image by it, and a text
        // block may not be blank.
        part.push_str(&text[at..range.end]);
        at = range.end;
        let Some(shown) = images.get(n - 1) else {
            continue;
        };
        if std::mem::replace(&mut placed[n - 1], true) {
            continue;
        }
        match shown {
            Some(i) => {
                blocks.push(words(&std::mem::take(&mut part)));
                blocks.push(image(i));
            }
            None => part.push_str(&format!("({})", files[n - 1])),
        }
    }
    part.push_str(&text[at..]);
    let rest = |i: &usize| !placed[*i];
    let paths: Vec<&str> = (0..files.len())
        .filter(rest)
        .filter(|i| images[*i].is_none())
        .map(|i| files[i].as_str())
        .collect();
    if !paths.is_empty() {
        part.push_str(&format!("{ATTACHED}- {}", paths.join("\n- ")));
    }
    let mut content: Vec<Value> = (0..files.len())
        .filter(rest)
        .filter_map(|i| images[i].as_ref().map(image))
        .collect();
    content.append(&mut blocks);
    let content = if content.is_empty() {
        Value::from(part)
    } else {
        if !part.trim().is_empty() {
            content.push(words(&part));
        }
        content.into()
    };
    json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": content}})
        .to_string()
}

/// Begins the list of files that goes with a message.
const ATTACHED: &str = "\n\nAttached files:\n";

/// What a tool does, as far as its name tells.
pub(crate) fn tool_detail(name: &str) -> ChatToolDetail {
    tools::detail(name, &Value::Null)
}

/// Permission modes a chat offers.
pub(crate) fn modes(read_only: bool, auto: bool, bypass: bool) -> Vec<ChatOption> {
    let option = |value: &str, label: &str, description: &str| ChatOption {
        value: value.into(),
        label: label.into(),
        description: description.into(),
    };
    let plan = option("plan", "Plan", "Looks around and proposes a plan first");
    if read_only {
        return vec![plan];
    }
    let mut out = vec![
        option(
            "default",
            "Ask first",
            "Asks before it edits or runs things",
        ),
        option("acceptEdits", "Accept edits", "Edits files without asking"),
        plan,
    ];
    if auto {
        out.push(option(
            "auto",
            "Auto",
            "Goes ahead unless something looks risky",
        ));
    }
    if bypass {
        out.push(option(
            "bypassPermissions",
            "Bypass permissions",
            "Never asks",
        ));
    }
    out
}

// ---- parsing ---------------------------------------------------------------

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// A non-empty string field.
fn opt_str(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn arr<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// The events of one line of output.
pub(crate) fn parse(line: &str) -> Vec<Event> {
    let line = line.trim();
    if line.is_empty() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        tracing::debug!(bytes = line.len(), "chat: a line that is not JSON");
        return Vec::new();
    };
    let parent = opt_str(&v, "parent_tool_use_id");
    let one = match str_of(&v, "type") {
        "user" => return user(parent.is_some(), &v),
        "assistant" => Some(Event::Message(message(parent, &v))),
        "stream_event" => stream_event(parent, &v["event"]),
        "system" => system(&v),
        "result" => Some(result(&v)),
        "control_request" => Some(control_request(&v)),
        "control_response" => control_response(&v["response"]),
        "control_cancel_request" => opt_str(&v, "request_id").map(Event::AskGone),
        "command_lifecycle" => match str_of(&v, "state") {
            "started" | "completed" => opt_str(&v, "command_uuid").map(Event::PromptTaken),
            _ => None,
        },
        "conversation_reset" => Some(Event::Cleared),
        "rate_limit_event" => limits(&v["rate_limit_info"]),
        other => {
            tracing::debug!(kind = other, "chat: a message of an unknown type");
            None
        }
    };
    one.into_iter().collect()
}

fn system(v: &Value) -> Option<Event> {
    match str_of(v, "subtype") {
        "init" => Some(Event::TurnStarted {
            session: opt_str(v, "session_id"),
            model: opt_str(v, "model"),
            mode: opt_str(v, "permissionMode"),
            version: opt_str(v, "claude_code_version"),
        }),
        "status" => match (opt_str(v, "permissionMode"), str_of(v, "status")) {
            (_, "compacting") => Some(Event::Activity(Some("Compacting".into()))),
            (Some(mode), _) => Some(Event::Mode(mode)),
            // Each request to the model; nothing to tell.
            (None, "requesting") => None,
            _ => Some(Event::Activity(None)),
        },
        "api_retry" => {
            let n = |key: &str| v[key].as_u64();
            let text = match (n("attempt"), n("max_retries")) {
                (Some(a), Some(m)) => format!("Retrying ({a}/{m})"),
                _ => "Retrying".into(),
            };
            Some(Event::Activity(Some(text)))
        }
        "compact_boundary" => {
            let m = &v["compact_metadata"];
            Some(compacted(&m["pre_tokens"], &m["post_tokens"]))
        }
        "session_title_changed" => Some(Event::Named {
            title: opt_str(v, "title")?,
            by_user: true,
        }),
        "task_notification" => Some(Event::TaskEnded {
            call: opt_str(v, "tool_use_id")?,
            failed: str_of(v, "status") != "completed",
        }),
        "background_tasks_changed" => Some(Event::Background(
            arr(v, "tasks")
                .filter_map(|t| {
                    Some(ChatTask {
                        id: opt_str(t, "task_id")?,
                        title: opt_str(t, "description")
                            .or_else(|| opt_str(t, "task_type"))
                            .unwrap_or_default(),
                        started_ms: t["start_time"].as_u64().unwrap_or(0),
                    })
                })
                .collect(),
        )),
        other => {
            tracing::trace!(kind = other, "chat: a system message");
            None
        }
    }
}

fn compacted(pre: &Value, post: &Value) -> Event {
    let k = |v: &Value| v.as_u64().map(|n| n.div_ceil(1000));
    let text = match (k(pre), k(post)) {
        (Some(pre), Some(post)) => {
            format!("Summarized the conversation so far ({pre}k → {post}k tokens)")
        }
        _ => "Summarized the conversation so far".into(),
    };
    Event::Notice(ChatNoticeKind::Compacted, text)
}

fn stream_event(parent: Option<String>, e: &Value) -> Option<Event> {
    let index = e["index"].as_u64().unwrap_or(0);
    match str_of(e, "type") {
        "content_block_start" => {
            let b = &e["content_block"];
            let block = match str_of(b, "type") {
                "text" => StartedBlock::Text,
                "thinking" => StartedBlock::Thinking,
                "tool_use" => StartedBlock::Tool {
                    call: opt_str(b, "id")?,
                    name: opt_str(b, "name")?,
                },
                _ => return None,
            };
            Some(Event::BlockStarted {
                parent,
                index,
                block,
            })
        }
        "content_block_delta" => {
            let d = &e["delta"];
            let text = opt_str(d, "text").or_else(|| opt_str(d, "thinking"))?;
            Some(Event::BlockGrew {
                parent,
                index,
                text,
            })
        }
        _ => None,
    }
}

fn message(parent: Option<String>, v: &Value) -> Message {
    let m = &v["message"];
    let error = match str_of(v, "error") {
        "" => (v["isApiErrorMessage"].as_bool() == Some(true)).then_some(MessageError::Other),
        "authentication_failed" | "oauth_org_not_allowed" => Some(MessageError::SignedOut),
        "rate_limit" => Some(MessageError::RateLimit),
        _ => Some(MessageError::Other),
    };
    // Snake case live, camel case in transcripts; as elsewhere below.
    let duration_ms = v["thinking_duration_ms"]
        .as_u64()
        .or_else(|| v["thinkingDurationMs"].as_u64());
    let synthetic = str_of(m, "model") == "<synthetic>";
    let blocks = arr(m, "content")
        .filter_map(|b| match str_of(b, "type") {
            "text" => {
                let text = str_of(b, "text");
                // Claude's own stand-in for a turn without an answer.
                let nothing = synthetic && text == "No response requested.";
                (!nothing).then(|| Block::Text(clip_noting(text)))
            }
            "thinking" => Some(Block::Thinking {
                text: clip_noting(str_of(b, "thinking")),
                duration_ms,
            }),
            "tool_use" => {
                let name = opt_str(b, "name")?;
                Some(Block::Tool(ToolCall {
                    call: opt_str(b, "id")?,
                    detail: tools::detail(&name, &b["input"]),
                    todo: tools::todo_change(&name, &b["input"]),
                    loops: tools::is_loop_tool(&name),
                    name,
                }))
            }
            _ => None,
        })
        .collect();
    let tokens = [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|k| m["usage"][*k].as_u64())
    .sum::<u64>();
    Message {
        parent,
        blocks,
        error,
        tokens: (tokens > 0).then_some(tokens),
    }
}

/// Tool results, and what local commands print. Other texts are the
/// daemon's own messages, a subagent's instructions (its call has them) or
/// the agent's notes to itself.
fn user(subagent: bool, v: &Value) -> Vec<Event> {
    let content = &v["message"]["content"];
    if let Some(text) = content.as_str() {
        return match subagent {
            true => Vec::new(),
            false => command_output(text).into_iter().collect(),
        };
    }
    arr(&v["message"], "content")
        .filter_map(|b| match str_of(b, "type") {
            "tool_result" => tool_result(b, v).map(Event::ToolResult),
            "text" if !subagent => command_output(str_of(b, "text")),
            _ => None,
        })
        .collect()
}

fn command_output(text: &str) -> Option<Event> {
    let (kind, inner) = [
        (ChatNoticeKind::Info, "local-command-stdout"),
        (ChatNoticeKind::Error, "local-command-stderr"),
    ]
    .into_iter()
    .find_map(|(kind, tag)| {
        let at_start = text.trim_start().starts_with(&format!("<{tag}>"));
        at_start
            .then(|| tagged(text, tag))
            .flatten()
            .map(|t| (kind, t))
    })?;
    let text = strip_ansi(inner.trim());
    // Compaction has its own notice.
    (!text.is_empty() && text != "Compacted").then(|| Event::Notice(kind, clip_noting(&text)))
}

/// What is between the first `<tag>` and the last `</tag>`.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let len = text[start..].rfind(&format!("</{tag}>"))?;
    Some(&text[start..start + len])
}

/// Without terminal colours and other escape sequences.
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        }
    }
    out
}

/// A subagent's report without the words around it, which are for the agent.
fn subagent_report(output: &str) -> Option<String> {
    let (_, framed) = output.split_once("[Subagent hand-back]")?;
    let (_, report) = framed.split_once("The report follows:\n")?;
    let lines = report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l));
    Some(lines.collect::<Vec<_>>().join("\n"))
}

/// `block` of the message `v`.
fn tool_result(block: &Value, v: &Value) -> Option<ToolResult> {
    let call = opt_str(block, "tool_use_id")?;
    let mut output = match &block["content"] {
        Value::String(s) => s.clone(),
        content => content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| match str_of(p, "type") {
                "text" => Some(str_of(p, "text")),
                "image" => Some("[image]"),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    if output.trim_start().starts_with("<tool_use_error>")
        && let Some(inner) = tagged(&output, "tool_use_error")
    {
        output = inner.to_owned();
    }
    // Notes to the agent, not the tool's output.
    while output.trim_end().ends_with("</system-reminder>")
        && let Some(at) = output.rfind("<system-reminder>")
    {
        output.truncate(output[..at].trim_end().len());
    }
    if let Some(words) = output.strip_prefix(REFUSED_WITH) {
        output = words.to_owned();
    }
    if let Some(report) = subagent_report(&output) {
        output = report;
    }
    let detail = match &v["tool_use_result"] {
        Value::Null => &v["toolUseResult"],
        d => d,
    };
    let rejected = |d: &Value| str_of(d, "decision") == "reject";
    let denied = arr(v, "tool_result_meta")
        .any(|m| str_of(m, "id") == call && rejected(&m["permission_decision"]))
        || rejected(&v["permissionDecision"]);
    Some(ToolResult {
        call,
        output,
        failed: block["is_error"].as_bool().unwrap_or(false),
        denied,
        hunks: tools::hunks(detail),
        todo_id: tools::id_of(&detail["task"]["id"]),
        launched: detail["isAsync"].as_bool().unwrap_or(false)
            || str_of(detail, "status") == "async_launched",
    })
}

fn result(v: &Value) -> Event {
    let interrupted = str_of(v, "terminal_reason").starts_with("aborted");
    let text = str_of(v, "result");
    let subtype = str_of(v, "subtype");
    let failed = v["is_error"].as_bool().unwrap_or(false) || subtype.starts_with("error");
    let error = (failed && !interrupted).then(|| {
        let errors: Vec<&str> = arr(v, "errors").filter_map(Value::as_str).collect();
        match (errors.join("\n"), text, subtype) {
            (e, _, _) if !e.is_empty() => clip_noting(&e),
            (_, t, _) if !t.is_empty() => clip_noting(t),
            (_, _, "error_max_turns") => "Stopped at the limit of turns.".into(),
            (_, _, "error_max_budget_usd") => "Stopped at the cost limit.".into(),
            _ => "The turn ended with an error.".into(),
        }
    });
    Event::TurnEnded(TurnEnd {
        interrupted,
        error,
        duration_ms: v["duration_ms"].as_u64(),
        cost_micros: v["total_cost_usd"]
            .as_f64()
            .map(|usd| (usd * 1e6).round() as u64),
        text: clip_noting(text),
        no_such_session: str_of(v, "startup_failure_reason") == "resume_target_not_found",
        context_max: v["modelUsage"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
            .filter_map(|m| m["contextWindow"].as_u64())
            .max(),
    })
}

fn control_request(v: &Value) -> Event {
    let id = str_of(v, "request_id").to_owned();
    let r = &v["request"];
    let name = str_of(r, "tool_name");
    if str_of(r, "subtype") != "can_use_tool" || name.is_empty() {
        return Event::UnknownRequest(id);
    }
    let input = match &r["input"] {
        Value::Object(_) => r["input"].clone(),
        _ => json!({}),
    };
    let kind = match tools::detail(name, &input) {
        ChatToolDetail::Question(q) => ChatAskKind::Question(q),
        ChatToolDetail::Plan { plan } => ChatAskKind::Plan { plan },
        detail => ChatAskKind::Approval {
            tool: opt_str(r, "display_name").unwrap_or_else(|| tools::label(name).1),
            detail,
            reason: opt_str(r, "decision_reason"),
            always: tools::always(&r["permission_suggestions"]),
        },
    };
    Event::Ask(Box::new(Ask {
        id,
        call: opt_str(r, "tool_use_id"),
        kind,
        edits_files: tools::edits_files(name),
        input,
        suggestions: r["permission_suggestions"].clone(),
    }))
}

fn control_response(r: &Value) -> Option<Event> {
    let failed = str_of(r, "subtype") == "error";
    let v = &r["response"];
    match str_of(r, "request_id") {
        // Without it the chat works, only offers less.
        INIT if failed => Some(Event::Ready(Catalog::default())),
        INIT => Some(Event::Ready(catalog(v))),
        id @ (MODE | MODEL) if failed => Some(Event::SettingFailed {
            model: id == MODEL,
            error: opt_str(r, "error").unwrap_or_else(|| "The setting was refused.".into()),
        }),
        MODE => opt_str(v, "mode").map(Event::Mode),
        MODEL => opt_str(v, "model").map(Event::Model),
        CONTEXT => Some(Event::Context(ChatContext {
            used: v["totalTokens"].as_u64()?,
            max: v["maxTokens"].as_u64()?,
        })),
        id => Some(Event::TitleMade {
            session: id.strip_prefix(TITLE)?.to_owned(),
            title: opt_str(v, "title").filter(|_| !failed),
        }),
    }
}

fn catalog(v: &Value) -> Catalog {
    Catalog {
        models: arr(v, "models")
            .filter_map(|m| {
                let value = opt_str(m, "value")?;
                Some(Model {
                    option: ChatOption {
                        label: opt_str(m, "displayName").unwrap_or_else(|| value.clone()),
                        description: str_of(m, "description").to_owned(),
                        value,
                    },
                    resolved: opt_str(m, "resolvedModel"),
                    auto: m["supportsAutoMode"].as_bool().unwrap_or(false),
                })
            })
            .collect(),
        commands: arr(v, "commands")
            .filter_map(|c| {
                Some(ChatCommand {
                    name: opt_str(c, "name")?,
                    description: str_of(c, "description").to_owned(),
                    hint: str_of(c, "argumentHint").to_owned(),
                })
            })
            .collect(),
        // Nothing else of the account is looked at.
        plan: opt_str(&v["account"], "subscriptionType"),
        version: opt_str(v, "claude_code_version"),
        mode: opt_str(v, "current_permission_mode"),
    }
}

fn limit_label(kind: &str) -> String {
    match kind {
        "five_hour" => "5 hours".into(),
        "seven_day" => "7 days".into(),
        other => match other.strip_prefix("seven_day_") {
            Some(model) => format!("7 days ({})", model.replace('_', " ")),
            None => other.replace('_', " "),
        },
    }
}

fn limits(info: &Value) -> Option<Event> {
    let limit = |kind: &str, v: &Value| {
        let reached = str_of(v, "status") == "rejected";
        let used = v["utilization"]
            .as_f64()
            .map(|u| (u * 100.0).round() as u32);
        ChatLimit {
            label: limit_label(kind),
            used_percent: used.unwrap_or(if reached { 100 } else { 0 }),
            resets_at_ms: v["resetsAt"].as_u64().map(|s| s * 1000),
            reached,
        }
    };
    let kind = str_of(info, "rateLimitType");
    let status = str_of(info, "status");
    let mut limits: Vec<ChatLimit> = info["unifiedWindows"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(kind, w)| limit(kind, w))
        .collect();
    if limits.is_empty() && !kind.is_empty() && status != "allowed" {
        limits.push(limit(kind, info));
    }
    let which = match kind {
        "" => "usage limit".to_owned(),
        kind => format!("usage limit for {}", limit_label(kind)),
    };
    let warning = match status {
        "rejected" => Some(format!("The {which} is reached.")),
        "allowed_warning" => Some(format!("The {which} is near.")),
        _ => None,
    };
    (!limits.is_empty() || warning.is_some()).then_some(Event::Limits { limits, warning })
}
