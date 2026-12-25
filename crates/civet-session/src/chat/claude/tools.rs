//! What Claude Code's tools do, from their names and inputs.

use civet_proto::{ChatEdit, ChatOption, ChatQuestion, ChatTodo, ChatTodoState, ChatToolDetail};
use serde_json::Value;

use super::{arr, opt_str, str_of};
use crate::chat::log::{Clipper, clip, clip_noting};

/// How a tool call changes the agent's to-do list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TodoChange {
    /// The whole list.
    Set(Vec<ChatTodo>),
    /// One more; its id comes with the tool's result.
    Add(String),
    /// One of them, by id.
    Update {
        id: String,
        text: Option<String>,
        state: Option<ChatTodoState>,
        delete: bool,
    },
}

/// Tools that make the session wake up by itself later; its process must
/// stay.
pub(super) fn is_loop_tool(name: &str) -> bool {
    matches!(name, "CronCreate" | "ScheduleWakeup" | "Monitor")
}

/// Whether the tool changes files itself (a command may too, unseen).
pub(super) fn edits_files(name: &str) -> bool {
    matches!(name, "Edit" | "MultiEdit" | "NotebookEdit" | "Write")
}

fn todo_state(s: &str) -> Option<ChatTodoState> {
    match s {
        "pending" => Some(ChatTodoState::Pending),
        "in_progress" => Some(ChatTodoState::Active),
        "completed" => Some(ChatTodoState::Done),
        _ => None,
    }
}

/// An id that may be written as a string or a number.
pub(super) fn id_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(super) fn todo_change(name: &str, input: &Value) -> Option<TodoChange> {
    match name {
        "TodoWrite" => Some(TodoChange::Set(todos(input))),
        "TaskCreate" => opt_str(input, "subject").map(TodoChange::Add),
        "TaskUpdate" => {
            let status = str_of(input, "status");
            Some(TodoChange::Update {
                id: id_of(&input["taskId"])?,
                text: opt_str(input, "subject"),
                state: todo_state(status),
                delete: status == "deleted",
            })
        }
        _ => None,
    }
}

fn todos(input: &Value) -> Vec<ChatTodo> {
    arr(input, "todos")
        .map(|t| ChatTodo {
            text: clip_noting(str_of(t, "content")),
            state: todo_state(str_of(t, "status")).unwrap_or(ChatTodoState::Pending),
        })
        .collect()
}

fn questions(input: &Value) -> Vec<ChatQuestion> {
    arr(input, "questions")
        .map(|q| ChatQuestion {
            question: str_of(q, "question").to_owned(),
            header: str_of(q, "header").to_owned(),
            multi: q["multiSelect"].as_bool().unwrap_or(false),
            options: arr(q, "options")
                .map(|o| ChatOption {
                    value: str_of(o, "label").to_owned(),
                    label: str_of(o, "label").to_owned(),
                    description: str_of(o, "description").to_owned(),
                })
                .collect(),
        })
        .collect()
}

/// (MCP server, the tool's name for people).
pub(super) fn label(name: &str) -> (Option<String>, String) {
    match name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
    {
        Some((server, tool)) => (Some(server.to_owned()), tool.replace('_', " ")),
        None => (None, name.to_owned()),
    }
}

/// What a call does. The input may be missing parts, or all (`Null`) while
/// it is still being written.
pub(super) fn detail(name: &str, input: &Value) -> ChatToolDetail {
    let s = |key: &str| str_of(input, key).to_owned();
    let mut clipper = Clipper::default();
    let mut edit = |v: &Value| ChatEdit {
        old: clipper.clip(str_of(v, "old_string")),
        new: clipper.clip(str_of(v, "new_string")),
        all: v["replace_all"].as_bool().unwrap_or(false),
        line: None,
    };
    match name {
        "Bash" | "PowerShell" => ChatToolDetail::Command {
            command: clip_noting(str_of(input, "command")),
            description: opt_str(input, "description"),
            background: input["run_in_background"].as_bool().unwrap_or(false),
        },
        "Read" => ChatToolDetail::Read {
            path: s("file_path"),
            offset: input["offset"].as_u64(),
            limit: input["limit"].as_u64(),
        },
        "Glob" | "Grep" => ChatToolDetail::Search {
            query: clip_noting(str_of(input, "pattern")),
            path: opt_str(input, "path"),
        },
        "Edit" => ChatToolDetail::Edit {
            path: s("file_path"),
            edits: match input["old_string"].is_string() {
                true => vec![edit(input)],
                false => Vec::new(),
            },
        },
        "MultiEdit" => ChatToolDetail::Edit {
            path: s("file_path"),
            edits: arr(input, "edits").map(edit).collect(),
        },
        "NotebookEdit" => ChatToolDetail::Edit {
            path: s("notebook_path"),
            edits: vec![ChatEdit {
                old: clip(""),
                new: clip(str_of(input, "new_source")),
                all: false,
                line: None,
            }],
        },
        "Write" => ChatToolDetail::Write {
            path: s("file_path"),
            content: clip(str_of(input, "content")),
        },
        "WebFetch" => ChatToolDetail::Web { target: s("url") },
        "WebSearch" => ChatToolDetail::Web { target: s("query") },
        // The task tools' list is known only to the conversation, which
        // fills it in (`TodoChange`).
        "TodoWrite" | "TaskCreate" | "TaskUpdate" => ChatToolDetail::Todos(todos(input)),
        "Task" | "Agent" => ChatToolDetail::Agent {
            description: s("description"),
            kind: opt_str(input, "subagent_type"),
            prompt: clip(str_of(input, "prompt")),
        },
        "AskUserQuestion" => ChatToolDetail::Question(questions(input)),
        "ExitPlanMode" => ChatToolDetail::Plan {
            plan: clip_noting(str_of(input, "plan")),
        },
        _ => {
            let (server, label) = label(name);
            let input = match input {
                Value::Null => String::new(),
                Value::Object(m) if m.is_empty() => String::new(),
                v => serde_json::to_string_pretty(v).unwrap_or_default(),
            };
            ChatToolDetail::Other {
                server,
                label,
                input: clip(&input),
            }
        }
    }
}

/// Where a file changed, from the result's `structuredPatch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hunk {
    /// First changed line in the new file, 1-based.
    line: u64,
    /// The changed lines, without their sign.
    changed: Vec<String>,
}

pub(super) fn hunks(result: &Value) -> Vec<Hunk> {
    arr(result, "structuredPatch")
        .filter_map(|h| {
            let lines: Vec<&str> = arr(h, "lines").filter_map(Value::as_str).collect();
            let context = lines.iter().take_while(|l| l.starts_with(' ')).count();
            Some(Hunk {
                line: h["newStart"].as_u64()? + context as u64,
                changed: lines
                    .iter()
                    .filter_map(|l| l.strip_prefix(['-', '+']))
                    .map(str::to_owned)
                    .collect(),
            })
        })
        .collect()
}

/// Set the lines the edits begin at, as far as `hunks` tell.
pub(crate) fn place_edits(detail: &mut ChatToolDetail, hunks: &[Hunk]) {
    let ChatToolDetail::Edit { edits, .. } = detail else {
        return;
    };
    let only = edits.len() == 1;
    for e in edits {
        let (old, new) = (&e.old.text, &e.new.text);
        // The edit may begin with lines it leaves as they are.
        let same = old
            .lines()
            .zip(new.lines())
            .take_while(|(a, b)| a == b)
            .count() as u64;
        let first = [old, new]
            .into_iter()
            .filter_map(|t| t.lines().nth(same as usize))
            .find(|l| !l.trim().is_empty());
        let hunk = match only {
            true => hunks.first(),
            false => first.and_then(|first| {
                hunks
                    .iter()
                    .find(|h| h.changed.iter().any(|l| l.contains(first)))
            }),
        };
        e.line = hunk.map(|h| h.line.saturating_sub(same).max(1));
    }
}

/// What "always allow" would allow, from the request's suggestions; None if
/// there are none, or one that can't be put in words the user could judge.
pub(super) fn always(suggestions: &Value) -> Option<String> {
    let mut out = Vec::new();
    for s in suggestions.as_array()? {
        let place = match str_of(s, "destination") {
            "session" => "in this chat",
            "localSettings" => "in this checkout",
            "projectSettings" => "in this project, for everyone",
            "userSettings" => "everywhere",
            _ => return None,
        };
        let mut what = Vec::new();
        match str_of(s, "type") {
            "setMode" if str_of(s, "mode") == "acceptEdits" => what.push("file edits".to_owned()),
            "addRules" if str_of(s, "behavior") == "allow" => {
                for r in arr(s, "rules") {
                    what.push(match (str_of(r, "toolName"), str_of(r, "ruleContent")) {
                        ("", _) => return None,
                        ("Bash", "") => "any command".to_owned(),
                        ("Bash", rule) => format!("`{rule}`"),
                        (tool, "") => match label(tool) {
                            (Some(server), tool) => format!("{tool} ({server})"),
                            (None, tool) => tool,
                        },
                        (tool, rule) => format!("{tool} {rule}"),
                    });
                }
            }
            "addDirectories" => {
                for d in arr(s, "directories").filter_map(Value::as_str) {
                    what.push(format!("access to {d}"));
                }
            }
            _ => return None,
        }
        if what.is_empty() {
            return None;
        }
        out.push(format!("{} {place}", what.join(", ")));
    }
    (!out.is_empty()).then(|| out.join("; "))
}

#[cfg(test)]
mod tests {
    use civet_proto::ChatText;
    use serde_json::json;

    use super::*;

    fn t(s: &str) -> ChatText {
        clip(s)
    }

    #[test]
    fn tools_map_to_what_they_do() {
        use ChatToolDetail as D;
        for (name, input, want) in [
            (
                "Bash",
                json!({"command": "ls", "description": "List", "run_in_background": true}),
                D::Command {
                    command: "ls".into(),
                    description: Some("List".into()),
                    background: true,
                },
            ),
            (
                "Read",
                json!({"file_path": "/a", "offset": 3, "limit": 9}),
                D::Read {
                    path: "/a".into(),
                    offset: Some(3),
                    limit: Some(9),
                },
            ),
            (
                "Grep",
                json!({"pattern": "fn", "path": "src"}),
                D::Search {
                    query: "fn".into(),
                    path: Some("src".into()),
                },
            ),
            (
                "MultiEdit",
                json!({"file_path": "/a", "edits": [
                    {"old_string": "x", "new_string": "y", "replace_all": true}]}),
                D::Edit {
                    path: "/a".into(),
                    edits: vec![ChatEdit {
                        old: t("x"),
                        new: t("y"),
                        all: true,
                        line: None,
                    }],
                },
            ),
            (
                "Write",
                json!({"file_path": "/a", "content": "c"}),
                D::Write {
                    path: "/a".into(),
                    content: t("c"),
                },
            ),
            (
                "WebSearch",
                json!({"query": "q"}),
                D::Web { target: "q".into() },
            ),
            (
                "TodoWrite",
                json!({"todos": [{"content": "a", "status": "in_progress"}]}),
                D::Todos(vec![ChatTodo {
                    text: "a".into(),
                    state: ChatTodoState::Active,
                }]),
            ),
            (
                "Task",
                json!({"description": "d", "subagent_type": "Explore", "prompt": "p"}),
                D::Agent {
                    description: "d".into(),
                    kind: Some("Explore".into()),
                    prompt: t("p"),
                },
            ),
            (
                "ExitPlanMode",
                json!({"plan": "# Plan"}),
                D::Plan {
                    plan: "# Plan".into(),
                },
            ),
            (
                "mcp__issues__list_open",
                json!({"n": 1}),
                D::Other {
                    server: Some("issues".into()),
                    label: "list open".into(),
                    input: t("{\n  \"n\": 1\n}"),
                },
            ),
            (
                "SomethingNew",
                Value::Null,
                D::Other {
                    server: None,
                    label: "SomethingNew".into(),
                    input: t(""),
                },
            ),
        ] {
            assert_eq!(detail(name, &input), want, "{name}");
        }
        // No input yet, or not what was expected: never a panic.
        for name in ["Bash", "Read", "Edit", "MultiEdit", "Write", "TodoWrite"] {
            detail(name, &Value::Null);
            detail(name, &json!({"edits": 3, "todos": "x", "command": []}));
        }
    }

    #[test]
    fn edits_find_their_lines() {
        let result = json!({"structuredPatch": [
            {"newStart": 10, "lines": [" a", " b", "-old", "+new"]},
            {"newStart": 40, "lines": [" z", "+second"]},
        ]});
        let edit = |old: &str, new: &str| json!({"old_string": old, "new_string": new});
        let mut one = detail("Edit", &edit("b\nold", "b\nnew"));
        place_edits(&mut one, &hunks(&result));
        let lines = |d: &ChatToolDetail| match d {
            ChatToolDetail::Edit { edits, .. } => edits.iter().map(|e| e.line).collect::<Vec<_>>(),
            _ => unreachable!(),
        };
        assert_eq!(lines(&one), [Some(11)]);
        let mut many = detail(
            "MultiEdit",
            &json!({"edits": [edit("z", "z\nsecond"), edit("old", "new"), edit("gone", "x!")]}),
        );
        place_edits(&mut many, &hunks(&result));
        assert_eq!(lines(&many), [Some(40), Some(12), None]);
    }

    #[test]
    fn always_is_offered_only_in_words() {
        let rule = |tool: &str, content: Value| {
            json!([{"type": "addRules", "behavior": "allow", "destination": "localSettings",
                "rules": [{"toolName": tool, "ruleContent": content}]}])
        };
        assert_eq!(
            always(&rule("Bash", json!("npm test:*"))).unwrap(),
            "`npm test:*` in this checkout"
        );
        assert_eq!(
            always(&rule("mcp__x__do_it", Value::Null)).unwrap(),
            "do it (x) in this checkout"
        );
        assert_eq!(
            always(&json!([{"type": "setMode", "mode": "acceptEdits", "destination": "session"}]))
                .unwrap(),
            "file edits in this chat"
        );
        for no in [
            Value::Null,
            json!([]),
            json!([{"type": "setMode", "mode": "bypassPermissions", "destination": "session"}]),
            json!([{"type": "somethingNew", "destination": "session"}]),
        ] {
            assert_eq!(always(&no), None);
        }
    }
}
