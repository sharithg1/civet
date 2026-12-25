//! What the composer completes: `@` mentions of the worktree's files and
//! `/` commands from the chat's catalog.

use std::ops::Range;

use civet_proto::ChatCommand;

use crate::logic::fuzzy::{fuzzy_filter, fuzzy_match};

/// Completions shown at most.
const LIMIT: usize = 50;

/// What is being completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completing {
    File,
    Command,
}

/// The word at the cursor that asks for completions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub what: Completing,
    /// Its bytes in the text, the `@` or `/` included.
    pub range: Range<usize>,
    /// What follows the sign.
    pub query: String,
}

/// The token at byte `cursor` of `text`: an `@` that starts a word, or a
/// `/` that starts the message.
pub fn token_at(text: &str, cursor: usize) -> Option<Token> {
    let before = text.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let word = &before[start..];
    let what = if word.starts_with('@') {
        Completing::File
    } else if start == 0 && word.starts_with('/') && !word[1..].contains('/') {
        Completing::Command
    } else {
        return None;
    };
    Some(Token {
        what,
        range: start..cursor,
        query: word[1..].to_owned(),
    })
}

/// The files that match a mention, best first. Without a query: the first
/// ones, shallow ones first.
pub fn matching_files(query: &str, files: &[String]) -> Vec<String> {
    if query.is_empty() {
        let mut out: Vec<&String> = files.iter().collect();
        out.sort_by_key(|f| f.matches('/').count());
        return out.into_iter().take(LIMIT).cloned().collect();
    }
    fuzzy_filter(query, files, LIMIT)
        .into_iter()
        .map(|m| m.path)
        .collect()
}

/// The commands that match what is typed: those that start with it, then
/// the rest.
pub fn matching_commands(query: &str, commands: &[ChatCommand]) -> Vec<ChatCommand> {
    let q = query.to_lowercase();
    let starts = |c: &&ChatCommand| c.name.to_lowercase().starts_with(&q);
    commands
        .iter()
        .filter(starts)
        .chain(
            commands
                .iter()
                .filter(|c| !starts(c) && fuzzy_match(&q, &c.name).is_some()),
        )
        .take(LIMIT)
        .cloned()
        .collect()
}

/// `text` with `token` completed to `value`, and the cursor after it.
pub fn complete(text: &str, token: &Token, value: &str) -> (String, usize) {
    let sign = match token.what {
        Completing::File => '@',
        Completing::Command => '/',
    };
    let rest = &text[token.range.end..];
    let space = if rest.starts_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let head = format!("{}{sign}{value}{space}", &text[..token.range.start]);
    let cursor = head.len() + usize::from(space.is_empty());
    (format!("{head}{rest}"), cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Option<(Completing, String)> {
        token_at(text, text.len()).map(|t| (t.what, t.query))
    }

    fn command(name: &str) -> ChatCommand {
        ChatCommand {
            name: name.into(),
            description: String::new(),
            hint: String::new(),
        }
    }

    #[test]
    fn mentions_start_words_and_commands_start_messages() {
        assert_eq!(at("see @src/ma"), Some((Completing::File, "src/ma".into())));
        assert_eq!(at("@"), Some((Completing::File, String::new())));
        assert_eq!(at("a\n@b"), Some((Completing::File, "b".into())));
        assert_eq!(at("me@example.com"), None);
        assert_eq!(at("@a done"), None);
        assert_eq!(at("/com"), Some((Completing::Command, "com".into())));
        assert_eq!(at("/compact now"), None);
        assert_eq!(at("look at /etc"), None);
        assert_eq!(at("/etc/hosts"), None, "a path, not a command");
        assert_eq!(token_at("@né x", 4).unwrap().range, 0..4);
    }

    #[test]
    fn completing_replaces_the_token_and_leaves_one_space() {
        let t = token_at("see @ma please", 7).unwrap();
        assert_eq!(
            complete("see @ma please", &t, "src/main.rs"),
            ("see @src/main.rs please".into(), 17)
        );
        let t = token_at("/co", 3).unwrap();
        assert_eq!(complete("/co", &t, "compact"), ("/compact ".into(), 9));
    }

    #[test]
    fn matches_are_ordered() {
        let c: Vec<String> =
            matching_commands("re", &["compare", "review", "resume", "x"].map(command))
                .into_iter()
                .map(|c| c.name)
                .collect();
        assert_eq!(c, ["review", "resume", "compare"]);
        let files = ["a/b/c.rs", "z.rs", "a/y.rs"].map(String::from);
        assert_eq!(matching_files("", &files), ["z.rs", "a/y.rs", "a/b/c.rs"]);
        assert_eq!(matching_files("yrs", &files), ["a/y.rs"]);
    }
}
