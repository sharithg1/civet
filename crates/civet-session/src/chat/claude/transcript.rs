//! The log Claude Code keeps of a session, as [`Event`]s. Its lines are
//! those of the live protocol with other names around them; what never
//! reached the user is left out.

use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::path::Path;

use civet_proto::{ChatInput, image_marks};
use serde_json::Value;

use super::{
    ATTACHED, Event, TurnEnd, command_output, compacted, message, opt_str, str_of, tagged, user,
};
use crate::transcripts::parse_time_ms;

/// A log's events, with their times.
pub(crate) fn read(path: &Path) -> std::io::Result<impl Iterator<Item = (u64, Event)> + use<>> {
    let mut file = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    let lines = std::iter::from_fn(move || {
        line.clear();
        match file.read_until(b'\n', &mut line) {
            Ok(n) if n > 0 => Some(serde_json::from_slice(&line).unwrap_or(Value::Null)),
            _ => None,
        }
    });
    Ok(lines.flat_map(|v| {
        let at = parse_time_ms(str_of(&v, "timestamp")).unwrap_or(0);
        events(&v).into_iter().map(move |e| (at, e))
    }))
}

/// The user's message on this line, for a title.
pub(crate) fn prompt_of(v: &Value) -> Option<String> {
    if str_of(v, "type") != "user" {
        return None;
    }
    events(v).into_iter().find_map(|e| match e {
        Event::Prompt { input, .. } if !input.text.is_empty() => Some(input.text),
        _ => None,
    })
}

fn events(v: &Value) -> Vec<Event> {
    let hidden = |key: &str| v[key].as_bool().unwrap_or(false);
    if hidden("isSidechain") || hidden("isMeta") && str_of(v, "type") != "system" {
        return Vec::new();
    }
    match str_of(v, "type") {
        "user" if hidden("isCompactSummary") || hidden("isVisibleInTranscriptOnly") => Vec::new(),
        "user" => match prompt(&v["message"]["content"]) {
            Some(e) => vec![e],
            None => user(false, v),
        },
        "assistant" => vec![Event::Message(message(None, v))],
        "system" => match str_of(v, "subtype") {
            "compact_boundary" => {
                let m = &v["compactMetadata"];
                vec![compacted(&m["preTokens"], &m["postTokens"])]
            }
            "local_command" => {
                let text = str_of(v, "content");
                typed_command(text)
                    .or_else(|| command_output(text))
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        },
        kind @ ("custom-title" | "ai-title") => {
            let by_user = kind == "custom-title";
            let key = if by_user { "customTitle" } else { "aiTitle" };
            opt_str(v, key)
                .map(|title| Event::Named { title, by_user })
                .into_iter()
                .collect()
        }
        // A message taken during a turn.
        "attachment" => {
            let a = &v["attachment"];
            let is_prompt = str_of(a, "type") == "queued_command"
                && matches!(str_of(a, "commandMode"), "prompt" | "");
            match is_prompt.then(|| prompt(&a["prompt"])).flatten() {
                Some(Event::Prompt { input, .. }) => vec![Event::Prompt { input, steer: true }],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// `/command args` the user ran.
fn typed_command(text: &str) -> Option<Event> {
    let name = tagged(text, "command-name").filter(|_| text.trim_start().starts_with('<'))?;
    if name.trim() == "/clear" {
        // Begins the session it made; what was cleared is another's.
        return None;
    }
    let args = tagged(text, "command-args").unwrap_or_default().trim();
    Some(typed(format!("{} {args}", name.trim()).trim().to_owned()))
}

fn typed(text: String) -> Event {
    let (text, files) = match text.rsplit_once(ATTACHED) {
        Some((t, list)) if list.lines().all(|l| l.starts_with("- /")) => (
            t.to_owned(),
            list.lines().map(|l| l[2..].to_owned()).collect(),
        ),
        _ => (text, Vec::new()),
    };
    Event::Prompt {
        input: ChatInput { text, files },
        steer: false,
    }
}

/// The text of a message's blocks. One that was cut only to put an image at
/// its mark is whole again.
fn joined(blocks: &[Value]) -> String {
    let mut out = String::new();
    let mut after_image = false;
    for b in blocks {
        if let Some(text) = opt_str(b, "text").filter(|_| str_of(b, "type") == "text") {
            let cut = after_image
                && image_marks(&out)
                    .last()
                    .is_some_and(|(r, _)| r.end == out.len());
            if !out.is_empty() && !cut {
                out.push('\n');
            }
            out.push_str(&text);
        }
        after_image = str_of(b, "type") == "image";
    }
    out
}

/// The user's message, if `content` is one.
fn prompt(content: &Value) -> Option<Event> {
    let (text, image) = match content {
        Value::String(s) => (s.clone(), false),
        Value::Array(blocks) => {
            let of = |kind: &'static str| blocks.iter().filter(move |b| str_of(b, "type") == kind);
            if of("tool_result").next().is_some() {
                return None;
            }
            (joined(blocks), of("image").next().is_some())
        }
        _ => return None,
    };
    let start = text.trim_start();
    if start.starts_with("[Request interrupted by user") {
        return Some(Event::TurnEnded(TurnEnd {
            interrupted: true,
            ..TurnEnd::default()
        }));
    }
    // Background work ended and Claude went on by itself.
    if start.starts_with("<task-notification>") {
        return Some(typed(String::new()));
    }
    if start.starts_with("<command-") {
        return typed_command(start);
    }
    if start.starts_with("<bash-input>") {
        return Some(typed(format!("! {}", tagged(start, "bash-input")?)));
    }
    if start.starts_with("<local-command-") || start.starts_with("<bash-") {
        return None;
    }
    match (start.is_empty(), image) {
        (true, false) => None,
        (true, true) => Some(typed("[Image]".into())),
        (false, _) => Some(typed(text)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn say(content: Value) -> Vec<Event> {
        events(&json!({"type": "user", "message": {"content": content}}))
    }

    fn typed_text(e: &[Event]) -> (&str, usize) {
        match e {
            [Event::Prompt { input, .. }] => (&input.text, input.files.len()),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn prompts_and_what_is_not() {
        assert_eq!(typed_text(&say(json!("hello"))), ("hello", 0));
        assert_eq!(
            typed_text(&say(json!("look\n\nAttached files:\n- /a\n- /b c"))),
            ("look", 2)
        );
        assert_eq!(
            typed_text(&say(json!(
                "<command-name>/compact</command-name>\n<command-args>short</command-args>"
            ))),
            ("/compact short", 0)
        );
        assert!(say(json!("<command-name>/clear</command-name>")).is_empty());
        assert_eq!(
            typed_text(&say(json!([{"type": "image", "source": {}}]))),
            ("[Image]", 0)
        );
        let text = |t: &str| json!({"type": "text", "text": t});
        assert_eq!(
            typed_text(&say(json!([
                text("see [Image #1]"), {"type": "image", "source": {}}, text(" here"), text("b")
            ]))),
            ("see [Image #1] here\nb", 0)
        );
        assert!(matches!(
            say(json!([{"type": "text", "text": "[Request interrupted by user]"}]))[..],
            [Event::TurnEnded(TurnEnd {
                interrupted: true,
                ..
            })]
        ));
        assert!(matches!(
            say(json!("<local-command-stdout>42</local-command-stdout>"))[..],
            [Event::Notice(..)]
        ));
        for flag in ["isMeta", "isSidechain", "isCompactSummary"] {
            let v = json!({"type": "user", flag: true, "message": {"content": "x"}});
            assert!(events(&v).is_empty(), "{flag}");
        }
        assert!(matches!(
            events(&json!({"type": "attachment", "attachment": {
                "type": "queued_command", "commandMode": "prompt", "prompt": "also"}}))[..],
            [Event::Prompt { steer: true, .. }]
        ));
        assert!(events(&json!({"type": "somethingNew"})).is_empty());
        assert!(events(&Value::Null).is_empty());
    }
}
