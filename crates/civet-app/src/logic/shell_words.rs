//! lib/shell-words.ts: minimal POSIX-ish word splitting for agent command
//! lines. Whitespace separates words; single quotes are literal; double
//! quotes allow `\"` and `\\`; a backslash outside quotes escapes the next
//! character.

/// An unterminated quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellWordsError(pub &'static str);

impl std::fmt::Display for ShellWordsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ShellWordsError {}

pub fn split_shell_words(input: &str) -> Result<Vec<String>, ShellWordsError> {
    let chars: Vec<char> = input.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            let end = chars[i + 1..]
                .iter()
                .position(|c| *c == '\'')
                .ok_or(ShellWordsError("unterminated single quote"))?;
            cur.extend(&chars[i + 1..i + 1 + end]);
            in_word = true;
            i += end + 2;
        } else if ch == '"' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '"' {
                    closed = true;
                    i += 1;
                    break;
                }
                if c == '\\' && matches!(chars.get(i + 1), Some('"' | '\\')) {
                    cur.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                cur.push(c);
                i += 1;
            }
            if !closed {
                return Err(ShellWordsError("unterminated double quote"));
            }
            in_word = true;
        } else if ch == '\\' && i + 1 < chars.len() {
            cur.push(chars[i + 1]);
            in_word = true;
            i += 2;
        } else if ch.is_whitespace() {
            if in_word {
                words.push(std::mem::take(&mut cur));
            }
            cur.clear();
            in_word = false;
            i += 1;
        } else {
            cur.push(ch);
            in_word = true;
            i += 1;
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

/// A command line the user typed, parsed (store.ts `ParsedCommand`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub command: civet_proto::CommandSpec,
    pub env: Vec<(String, String)>,
}

/// A `NAME=value` word (`^[A-Za-z_][A-Za-z0-9_]*=`).
fn env_word(word: &str) -> Option<(String, String)> {
    let (name, value) = word.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    let ok = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| (name.to_owned(), value.to_owned()))
}

/// `parseCommand`: "claude --model opus". Leading `NAME=value` words become
/// the pane's environment, as in a shell ("FOO=1 claude"): the daemon execs
/// the program directly, so they would otherwise be taken as the program.
/// None without a program (or with an unterminated quote).
pub fn parse_command(line: &str) -> Option<ParsedCommand> {
    let words = split_shell_words(line).ok()?;
    let mut env = Vec::new();
    let mut rest = words.into_iter().peekable();
    while let Some(pair) = rest.peek().and_then(|w| env_word(w)) {
        env.push(pair);
        rest.next();
    }
    let program = rest.next()?;
    Some(ParsedCommand {
        command: civet_proto::CommandSpec {
            program,
            args: rest.collect(),
        },
        env,
    })
}

/// The agent hint for a command (`agentOf`): its program name, or `kind`
/// when the program is some other launcher (`npx @openai/codex`), so the tab
/// still gets the agent's name and logo.
pub fn agent_of(cmd: &civet_proto::CommandSpec, kind: Option<&str>) -> Option<String> {
    let program = cmd
        .program
        .rsplit('/')
        .next()
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    match kind {
        Some(k) if !matches!(program.as_deref(), Some("claude" | "codex")) => Some(k.to_owned()),
        _ => program,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_env_words_become_the_pane_env() {
        let p = parse_command("CODE_MODE=1 MSG='a b' claude --model opus 'x=1 is wrong'").unwrap();
        assert_eq!(
            p.env,
            vec![
                ("CODE_MODE".to_owned(), "1".to_owned()),
                ("MSG".to_owned(), "a b".to_owned())
            ]
        );
        assert_eq!(p.command.program, "claude");
        assert_eq!(p.command.args, ["--model", "opus", "x=1 is wrong"]);
        assert_eq!(parse_command("FOO=1"), None);
        assert_eq!(parse_command("   "), None);
        assert_eq!(parse_command("1X=2 run").unwrap().command.program, "1X=2");
    }

    #[test]
    fn agent_of_names_launchers_after_the_agent() {
        let spec = |p: &str| civet_proto::CommandSpec {
            program: p.into(),
            args: vec![],
        };
        assert_eq!(
            agent_of(&spec("/usr/bin/claude"), Some("codex")).as_deref(),
            Some("claude")
        );
        assert_eq!(
            agent_of(&spec("npx"), Some("codex")).as_deref(),
            Some("codex")
        );
        assert_eq!(agent_of(&spec("aider"), None).as_deref(), Some("aider"));
    }

    fn split(s: &str) -> Vec<String> {
        split_shell_words(s).unwrap()
    }

    #[test]
    fn splits_on_whitespace_and_honours_quotes_and_escapes() {
        assert_eq!(
            split("aider --model sonnet"),
            ["aider", "--model", "sonnet"]
        );
        assert_eq!(
            split(r#"claude -p 'fix the bug' --x "a \"b\" c""#),
            ["claude", "-p", "fix the bug", "--x", "a \"b\" c"]
        );
        assert_eq!(split(r#"a\ b  """#), ["a b", ""]);
        assert!(split("   ").is_empty());
    }

    #[test]
    fn rejects_unterminated_quotes() {
        assert!(split_shell_words("a 'b").is_err());
        assert!(split_shell_words("a \"b").is_err());
    }
}
