//! What the agent does, in words.

use civet_proto::{
    ChatBody, ChatItem, ChatLimit, ChatQuestion, ChatTodo, ChatTodoState, ChatTool, ChatToolDetail,
    ChatToolState,
};

use super::Transcript;
use crate::logic::markdown::decode;
use crate::logic::terminal_paths::relative_to;

/// A tool call's line: what is done, and to what.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Label {
    pub text: String,
    /// The command, file or pattern, in the mono font.
    pub target: Option<String>,
    /// The file it opens (as [`display_path`]) and the line.
    pub file: Option<(String, Option<u32>)>,
    /// More about it, dim.
    pub note: Option<String>,
}

/// The file a call changed with an edit tool; None for any other call, and
/// one that didn't go through.
pub fn changed_path(tool: &ChatTool) -> Option<&str> {
    match &tool.detail {
        ChatToolDetail::Edit { path, .. } | ChatToolDetail::Write { path, .. }
            if tool.state == ChatToolState::Done =>
        {
            Some(path)
        }
        _ => None,
    }
}

/// Lines added and taken away, if known.
pub type LineCounts = Option<(usize, usize)>;

/// A file changed in a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// As [`display_path`].
    pub path: String,
    /// Lines added and taken away by the turn's edits, one after another;
    /// None when they can't be told.
    pub counts: LineCounts,
}

/// The files changed by the edit tools, a subagent's too, in the turn that
/// ended with item `end`, in the order they were first changed. What
/// commands changed isn't known. `counts` gives a call's lines.
pub fn turn_files(
    transcript: &Transcript,
    end: u64,
    cwd: &str,
    counts: &mut dyn FnMut(u64, &ChatTool) -> LineCounts,
) -> Vec<FileChange> {
    let mut calls: Vec<(u64, &ChatTool, &str)> = transcript
        .items()
        .rev()
        .skip_while(|i| i.id >= end)
        .take_while(|i| i.parent.is_some() || !matches!(i.body, ChatBody::TurnEnd { .. }))
        .filter_map(|i| match &i.body {
            ChatBody::Tool(t) => Some((i.id, t, changed_path(t)?)),
            _ => None,
        })
        .collect();
    calls.reverse();
    let mut files: Vec<FileChange> = Vec::new();
    for (id, tool, path) in calls {
        let path = display_path(path, cwd);
        let known = match &tool.detail {
            ChatToolDetail::Edit { edits, .. } => edits
                .iter()
                .all(|e| !e.all && e.old.clipped == 0 && e.new.clipped == 0),
            ChatToolDetail::Write { content, .. } => content.clipped == 0,
            _ => false,
        };
        let n = known.then(|| counts(id, tool)).flatten();
        match files.iter_mut().find(|f| f.path == path) {
            // Written again: what was there before is gone.
            Some(f) if matches!(tool.detail, ChatToolDetail::Write { .. }) => f.counts = n,
            Some(f) => {
                f.counts = f.counts.zip(n).map(|(a, b)| (a.0 + b.0, a.1 + b.1));
            }
            None => files.push(FileChange { path, counts: n }),
        }
    }
    files
}

/// Whether the call is over.
pub fn is_over(state: ChatToolState) -> bool {
    !matches!(
        state,
        ChatToolState::Preparing | ChatToolState::Asking | ChatToolState::Running
    )
}

/// `path` as shown: relative to the pane's directory when inside it.
pub fn display_path(path: &str, cwd: &str) -> String {
    relative_to(cwd, path).unwrap_or(path).to_owned()
}

/// The line for `tool`, in a pane at `cwd`.
pub fn tool_label(tool: &ChatTool, cwd: &str) -> Label {
    detail_label(&tool.detail, tool.state, cwd)
}

/// [`tool_label`] for what a call would do.
pub fn detail_label(detail: &ChatToolDetail, state: ChatToolState, cwd: &str) -> Label {
    use ChatToolState as S;
    // "Edited", "Editing", or "Edit" for what didn't happen (yet).
    let verb = |done: &str, doing: &str, plain: &str| {
        match state {
            S::Done => done,
            // It ran, and that failed.
            S::Failed if matches!(detail, ChatToolDetail::Command { .. }) => done,
            S::Running | S::Preparing => doing,
            _ => plain,
        }
        .to_owned()
    };
    let file = |text: String, path: &str, line: Option<u64>| {
        let shown = display_path(path, cwd);
        Label {
            text,
            target: Some(shown.clone()),
            file: Some((shown, line.and_then(|l| u32::try_from(l).ok()))),
            note: None,
        }
    };
    match detail {
        ChatToolDetail::Command {
            command,
            description,
            background,
        } => Label {
            text: description
                .clone()
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| verb("Ran", "Running", "Run")),
            target: Some(first_line(command)),
            file: None,
            note: background.then(|| "in the background".to_owned()),
        },
        ChatToolDetail::Read {
            path,
            offset,
            limit,
        } => {
            let mut l = file(verb("Read", "Reading", "Read"), path, *offset);
            l.note = match (offset, limit) {
                (Some(o), Some(n)) => Some(format!("lines {o}\u{2013}{}", o + n.saturating_sub(1))),
                (Some(o), None) => Some(format!("from line {o}")),
                (None, Some(n)) => Some(format!("first {n} lines")),
                (None, None) => None,
            };
            l
        }
        ChatToolDetail::Search { query, path } => Label {
            text: verb("Searched for", "Searching for", "Search for"),
            target: Some(first_line(query)),
            file: None,
            note: path
                .as_ref()
                .map(|p| display_path(p, cwd))
                .filter(|p| !p.is_empty() && p != "." && p != cwd)
                .map(|p| format!("in {p}")),
        },
        ChatToolDetail::Edit { path, edits } => file(
            verb("Edited", "Editing", "Edit"),
            path,
            edits.first().and_then(|e| e.line),
        ),
        ChatToolDetail::Write { path, .. } => file(verb("Wrote", "Writing", "Write"), path, None),
        ChatToolDetail::Web { target } => {
            let page = target.starts_with("http://") || target.starts_with("https://");
            Label {
                text: if page {
                    verb("Fetched", "Fetching", "Fetch")
                } else {
                    verb(
                        "Searched the web for",
                        "Searching the web for",
                        "Search the web for",
                    )
                },
                target: Some(first_line(target)),
                ..Label::default()
            }
        }
        ChatToolDetail::Todos(todos) => Label {
            text: verb(
                "Updated the to-dos",
                "Updating the to-dos",
                "Update the to-dos",
            ),
            note: Some(todo_count(todos)),
            ..Label::default()
        },
        ChatToolDetail::Agent {
            description, kind, ..
        } => Label {
            text: if description.is_empty() {
                "Subagent".into()
            } else {
                description.clone()
            },
            note: kind.clone().filter(|k| !k.is_empty()),
            ..Label::default()
        },
        ChatToolDetail::Question(q) => Label {
            text: match (state, q.len()) {
                (S::Preparing | S::Running | S::Asking, _) => "Asking you".into(),
                (_, 0 | 1) => "Asked you".into(),
                (_, n) => format!("Asked you {n} questions"),
            },
            ..Label::default()
        },
        ChatToolDetail::Plan { .. } => Label {
            text: match state {
                S::Preparing | S::Running => "Writing a plan",
                S::Asking => "Proposes a plan",
                S::Done => "Plan approved",
                S::Denied => "Plan sent back",
                S::Failed | S::Interrupted => "Plan",
            }
            .into(),
            ..Label::default()
        },
        ChatToolDetail::Other { server, label, .. } => Label {
            text: label.clone(),
            note: server.clone().filter(|s| !s.is_empty()),
            ..Label::default()
        },
    }
}

fn first_line(text: &str) -> String {
    let mut lines = text.trim().lines();
    let first = lines.next().unwrap_or_default().trim_end();
    if lines.next().is_some() {
        format!("{first} \u{2026}")
    } else {
        first.to_owned()
    }
}

/// "3 of 7".
pub fn todo_count(todos: &[ChatTodo]) -> String {
    let done = todos
        .iter()
        .filter(|t| t.state == ChatTodoState::Done)
        .count();
    format!("{done} of {}", todos.len())
}

/// A run of calls: "Read 4 files, searched twice, ran 3 commands".
pub fn group_label<'a>(tools: impl IntoIterator<Item = &'a ChatTool>) -> String {
    let (mut files, mut edited) = (Vec::new(), Vec::new());
    let (mut searches, mut pages, mut commands, mut others) = (0, 0, 0, 0);
    let (mut todos, mut busy) = (false, false);
    for t in tools {
        busy |= !is_over(t.state);
        match &t.detail {
            // The same file in parts is one file.
            ChatToolDetail::Read { path, .. } if !files.contains(&path) => files.push(path),
            ChatToolDetail::Read { .. } => {}
            ChatToolDetail::Search { .. } => searches += 1,
            ChatToolDetail::Web { .. } => pages += 1,
            ChatToolDetail::Edit { path, .. } | ChatToolDetail::Write { path, .. } => {
                if !edited.contains(&path) {
                    edited.push(path);
                }
            }
            ChatToolDetail::Command { .. } => commands += 1,
            ChatToolDetail::Todos(_) => todos = true,
            _ => others += 1,
        }
    }
    let count = |verb: &str, n: usize, what: &str| {
        (n > 0).then(|| format!("{verb} {n} {what}{}", if n == 1 { "" } else { "s" }))
    };
    let mut parts = Vec::new();
    parts.extend(count(
        if busy { "reading" } else { "read" },
        files.len(),
        "file",
    ));
    if searches > 0 {
        let verb = if busy { "searching" } else { "searched" };
        parts.push(match searches {
            1 => format!("{verb} once"),
            2 => format!("{verb} twice"),
            n => format!("{verb} {n} times"),
        });
    }
    parts.extend(count(
        if busy { "looking up" } else { "looked up" },
        pages,
        "page",
    ));
    parts.extend(count("edited", edited.len(), "file"));
    parts.extend(count("ran", commands, "command"));
    parts.extend(count("used", others, "other tool"));
    if todos {
        parts.push("updated the to-dos".into());
    }
    capitalized(&parts.join(", "))
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// "0.4s", "12s", "3m 5s", "2h 4m".
pub fn took(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0 => format!("0.{}s", (ms / 100).max(1)),
        1..60 => format!("{s}s"),
        60..3600 if s.is_multiple_of(60) => format!("{}m", s / 60),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s / 60 % 60),
    }
}

/// What was answered to each question, read from the tool's result
/// (`"question"="answer"`); None where it isn't there.
pub fn answers(questions: &[ChatQuestion], output: &str) -> Vec<Option<String>> {
    questions
        .iter()
        .map(|q| {
            let start = format!("\"{}\"=\"", q.question);
            let from = output.find(&start)? + start.len();
            let rest = &output[from..];
            // The end is the quote before the next pair, or the last one.
            let to = questions
                .iter()
                .filter_map(|n| rest.find(&format!("\", \"{}\"=\"", n.question)))
                .chain(rest.find("\". "))
                .min()
                .or_else(|| rest.find('"'))?;
            Some(rest[..to].to_owned()).filter(|a| !a.is_empty())
        })
        .collect()
}

/// Where a link in the agent's words goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatLink {
    Web(String),
    /// A file ([`display_path`]), and its line.
    File(String, Option<u32>),
}

/// The target of `href`: agents link files as `src/a.rs`, `/abs/a.rs:12`
/// or `a.rs#L12`.
pub fn chat_link(href: &str, cwd: &str) -> Option<ChatLink> {
    let lower = href.to_lowercase();
    if ["http://", "https://", "mailto:"]
        .iter()
        .any(|s| lower.starts_with(s))
    {
        return Some(ChatLink::Web(href.to_owned()));
    }
    let path = decode(href.strip_prefix("file://").unwrap_or(href));
    let (path, line) = match path.split_once('#') {
        Some((p, hash)) => {
            let digits = hash.trim_start_matches(['L', 'l']);
            (p.to_owned(), leading_number(digits))
        }
        None => {
            // `:12`, or `:12:5`.
            let mut parts = path.splitn(2, ':');
            let p = parts.next().unwrap_or_default().to_owned();
            match parts.next().map(leading_number) {
                None => (p, None),
                Some(Some(n)) => (p, Some(n)),
                // Another scheme.
                Some(None) => return None,
            }
        }
    };
    let path = path.trim_start_matches("./");
    (!path.is_empty()).then(|| ChatLink::File(display_path(path, cwd), line))
}

fn leading_number(s: &str) -> Option<u32> {
    let n: String = s.chars().take_while(char::is_ascii_digit).collect();
    n.parse().ok()
}

/// "34% of 5 hours used, resets at 15:00" (a day off: "resets Mon 15:00").
pub fn limit_line<Tz: chrono::TimeZone>(limit: &ChatLimit, now_ms: u64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let used = if limit.reached {
        format!("{} limit reached", limit.label)
    } else {
        format!("{}% of {} used", limit.used_percent, limit.label)
    };
    let at = |ms: u64| tz.timestamp_millis_opt(ms as i64).earliest();
    match limit.resets_at_ms.and_then(at) {
        Some(t) => {
            let near = limit.resets_at_ms.unwrap_or(0) < now_ms + 20 * 3_600_000;
            let t = t.format(if near { "%H:%M" } else { "%a %H:%M" });
            format!("{used}, resets {t}")
        }
        None => used,
    }
}

/// [`limit_line`] in the local time zone.
pub fn local_limit_line(limit: &ChatLimit, now_ms: u64) -> String {
    limit_line(limit, now_ms, &chrono::Local)
}

/// The agent's words in the turn that ended with item `end`.
pub fn turn_text(transcript: &Transcript, end: u64) -> String {
    let mut parts: Vec<&str> = transcript
        .items()
        .rev()
        .skip_while(|i| i.id >= end)
        .take_while(|i| !matches!(i.body, ChatBody::User { .. } | ChatBody::TurnEnd { .. }))
        .filter(|i| i.parent.is_none())
        .filter_map(|i| match &i.body {
            ChatBody::Text { text, .. } => Some(text.trim()),
            _ => None,
        })
        .collect();
    parts.reverse();
    parts.join("\n\n")
}

/// The conversation as Markdown: what was said, and a line per tool call.
pub fn conversation(transcript: &Transcript, cwd: &str) -> String {
    let mut out = String::new();
    let mut agent = false;
    for item in transcript.items().filter(|i| i.parent.is_none()) {
        let Some(part) = conversation_part(item, cwd) else {
            continue;
        };
        let user = matches!(item.body, ChatBody::User { .. });
        if user {
            out.push_str("## You\n\n");
        } else if !agent {
            out.push_str("## Agent\n\n");
        }
        agent = !user;
        out.push_str(part.trim());
        out.push_str("\n\n");
    }
    out.truncate(out.trim_end().len());
    out
}

fn conversation_part(item: &ChatItem, cwd: &str) -> Option<String> {
    match &item.body {
        ChatBody::User { input, .. } => {
            let mut s = input.text.clone();
            for f in &input.files {
                s.push_str(&format!("\n- {f}"));
            }
            Some(s)
        }
        ChatBody::Text { text, .. } => Some(text.clone()),
        ChatBody::Tool(t) => {
            let l = tool_label(t, cwd);
            Some(match l.target {
                Some(target) => format!("> {} `{target}`", l.text),
                None => format!("> {}", l.text),
            })
        }
        ChatBody::Notice(n) => Some(format!("> {}", n.text)),
        ChatBody::Thinking { .. } | ChatBody::TurnEnd { .. } => None,
    }
    .filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use civet_proto::{ChatDelivery, ChatInput, ChatPage, ChatText};

    use super::*;

    fn tool(detail: ChatToolDetail, state: ChatToolState) -> ChatTool {
        ChatTool {
            call: "c".into(),
            name: "T".into(),
            detail,
            state,
            output: None,
            duration_ms: None,
        }
    }

    fn read(path: &str) -> ChatToolDetail {
        ChatToolDetail::Read {
            path: path.into(),
            offset: Some(12),
            limit: Some(20),
        }
    }

    #[test]
    fn tools_say_what_they_do_and_did() {
        let l = tool_label(&tool(read("/w/src/a.rs"), ChatToolState::Done), "/w");
        assert_eq!(
            l,
            Label {
                text: "Read".into(),
                target: Some("src/a.rs".into()),
                file: Some(("src/a.rs".into(), Some(12))),
                note: Some("lines 12\u{2013}31".into()),
            }
        );
        let edit = ChatToolDetail::Edit {
            path: "/other/b".into(),
            edits: Vec::new(),
        };
        let text = |s| tool_label(&tool(edit.clone(), s), "/w").text;
        assert_eq!(text(ChatToolState::Running), "Editing");
        assert_eq!(text(ChatToolState::Asking), "Edit");
        assert_eq!(text(ChatToolState::Denied), "Edit");
        let cmd = |description: Option<&str>| ChatToolDetail::Command {
            command: "cat <<X\nhi\nX".into(),
            description: description.map(Into::into),
            background: true,
        };
        let l = tool_label(&tool(cmd(Some("Say hi")), ChatToolState::Done), "/w");
        assert_eq!(
            (l.text.as_str(), l.target.as_deref()),
            ("Say hi", Some("cat <<X \u{2026}"))
        );
        assert_eq!(l.note.as_deref(), Some("in the background"));
        assert_eq!(
            tool_label(&tool(cmd(None), ChatToolState::Done), "/w").text,
            "Ran"
        );
    }

    #[test]
    fn quiet_calls_are_counted() {
        let s = || ChatToolDetail::Search {
            query: "x".into(),
            path: None,
        };
        let t = |d| tool(d, ChatToolState::Done);
        let all = [t(read("a")), t(read("a")), t(read("b")), t(s()), t(s())];
        assert_eq!(group_label(&all), "Read 2 files, searched twice");
        assert_eq!(group_label(&all[3..4]), "Searched once");
        let busy = [t(s()), tool(read("a"), ChatToolState::Running)];
        assert_eq!(group_label(&busy), "Reading 1 file, searching once");
        let cmd = ChatToolDetail::Command {
            command: "ls".into(),
            description: None,
            background: false,
        };
        let edit = ChatToolDetail::Edit {
            path: "a".into(),
            edits: Vec::new(),
        };
        let mixed = [
            t(cmd.clone()),
            t(edit.clone()),
            t(edit),
            t(cmd),
            t(ChatToolDetail::Todos(Vec::new())),
        ];
        assert_eq!(
            group_label(&mixed),
            "Edited 1 file, ran 2 commands, updated the to-dos"
        );
    }

    #[test]
    fn durations_are_short() {
        assert_eq!(
            [40, 400, 4_200, 60_000, 185_000, 7_440_000].map(took),
            ["0.1s", "0.4s", "4s", "1m", "3m 5s", "2h 4m"]
        );
    }

    #[test]
    fn answers_are_read_from_the_result() {
        let q = |question: &str| ChatQuestion {
            question: question.into(),
            header: String::new(),
            multi: false,
            options: Vec::new(),
        };
        let qs = [q("Which one?"), q("Say \"hi\"?"), q("And?")];
        let out = "User has answered your questions: \"Which one?\"=\"The \"big\" one\", \
                   \"Say \"hi\"?\"=\"Yes, No\". You can now continue.";
        assert_eq!(
            answers(&qs, out),
            [Some("The \"big\" one".into()), Some("Yes, No".into()), None]
        );
    }

    #[test]
    fn links_go_to_pages_or_files() {
        let f = |p: &str, l| Some(ChatLink::File(p.into(), l));
        assert_eq!(
            chat_link("https://a.b/c", "/w"),
            Some(ChatLink::Web("https://a.b/c".into()))
        );
        assert_eq!(chat_link("src/a.rs", "/w"), f("src/a.rs", None));
        assert_eq!(chat_link("/w/src/a.rs:12:3", "/w"), f("src/a.rs", Some(12)));
        assert_eq!(chat_link("./a%20b.rs#L7-L9", "/w"), f("a b.rs", Some(7)));
        assert_eq!(chat_link("file:///etc/hosts", "/w"), f("/etc/hosts", None));
        assert_eq!(chat_link("javascript:alert(1)", "/w"), None);
        assert_eq!(chat_link("#top", "/w"), None);
    }

    #[test]
    fn limits_say_when_they_reset() {
        let mut l = ChatLimit {
            label: "5 hours".into(),
            used_percent: 34,
            resets_at_ms: Some(1_792_062_120_000),
            reached: false,
        };
        let now = 1_792_062_120_000 - 60_000;
        assert_eq!(
            limit_line(&l, now, &chrono::Utc),
            "34% of 5 hours used, resets 11:02"
        );
        l.reached = true;
        assert_eq!(
            limit_line(&l, now - 3 * 86_400_000, &chrono::Utc),
            "5 hours limit reached, resets Thu 11:02"
        );
    }

    #[test]
    fn a_turns_files_are_what_its_edits_changed() {
        use civet_proto::ChatEdit;
        let edit = |path: &str, all| ChatToolDetail::Edit {
            path: path.into(),
            edits: vec![ChatEdit {
                old: ChatText::default(),
                new: ChatText::default(),
                all,
                line: None,
            }],
        };
        let write = |path: &str| ChatToolDetail::Write {
            path: path.into(),
            content: ChatText::default(),
        };
        let done = |d| ChatBody::Tool(tool(d, ChatToolState::Done));
        let end = || ChatBody::TurnEnd {
            outcome: civet_proto::ChatOutcome::Completed,
            duration_ms: 1,
        };
        let bodies = [
            (None, done(edit("/w/before.rs", false))),
            (None, end()),
            (None, done(edit("/w/a.rs", false))),
            // A subagent's, whose turn's end isn't this one's.
            (Some("s"), done(write("/w/new.rs"))),
            (Some("s"), end()),
            (None, done(edit("/w/a.rs", false))),
            (
                None,
                ChatBody::Tool(tool(edit("/w/no.rs", false), ChatToolState::Failed)),
            ),
            (None, done(edit("/w/all.rs", true))),
            (None, done(edit("/w/new.rs", false))),
            (None, done(write("/w/a.rs"))),
            (None, end()),
        ];
        let changes = bodies.into_iter().zip(1..).map(|((parent, body), id)| {
            civet_proto::ChatChange::Item(ChatItem {
                id,
                parent: parent.map(Into::into),
                at_ms: 0,
                body,
            })
        });
        let mut t = Transcript::default();
        t.apply(
            0,
            &ChatPage {
                epoch: 1,
                rev: 1,
                reset: true,
                more_before: false,
                changes: changes.collect(),
                state: None,
                catalog: None,
            },
        )
        .unwrap();
        let files = turn_files(&t, 11, "/w", &mut |id, _| Some((id as usize, 1)));
        let f = |path: &str, counts| FileChange {
            path: path.into(),
            counts,
        };
        assert_eq!(
            files,
            [
                f("a.rs", Some((10, 1))),
                f("new.rs", Some((13, 2))),
                f("all.rs", None),
            ]
        );
    }

    #[test]
    fn a_conversation_copies_as_markdown() {
        let item = |id, body| {
            civet_proto::ChatChange::Item(ChatItem {
                id,
                parent: None,
                at_ms: 0,
                body,
            })
        };
        let text = |t: &str| ChatBody::Text {
            text: t.into(),
            streaming: false,
        };
        let mut t = Transcript::default();
        t.apply(
            0,
            &ChatPage {
                epoch: 1,
                rev: 1,
                reset: true,
                more_before: false,
                changes: vec![
                    item(
                        1,
                        ChatBody::User {
                            input: ChatInput {
                                text: "Fix it".into(),
                                files: vec!["/up/a.png".into()],
                            },
                            state: ChatDelivery::Delivered,
                        },
                    ),
                    item(2, text("Looking.")),
                    item(
                        3,
                        ChatBody::Tool(ChatTool {
                            output: Some(ChatText::default()),
                            ..tool(read("/w/a.rs"), ChatToolState::Done)
                        }),
                    ),
                    item(4, text("Done.")),
                    item(
                        5,
                        ChatBody::TurnEnd {
                            outcome: civet_proto::ChatOutcome::Completed,
                            duration_ms: 1,
                        },
                    ),
                ],
                state: None,
                catalog: None,
            },
        )
        .unwrap();
        assert_eq!(turn_text(&t, 5), "Looking.\n\nDone.");
        assert_eq!(
            conversation(&t, "/w"),
            "## You\n\nFix it\n- /up/a.png\n\n## Agent\n\nLooking.\n\n> Read `a.rs`\n\nDone."
        );
    }
}
