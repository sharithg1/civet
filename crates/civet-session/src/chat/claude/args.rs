//! The user's `claude` command, and what headless use adds to it.

use civet_proto::CommandSpec;

use crate::hooks::sh_quote;

/// Added to every headless run (docs/CHAT.md, "The process").
const HEADLESS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--permission-prompt-tool",
    "stdio",
    "--forward-subagent-text",
    "--thinking-display",
    "summarized",
];

/// A command as the shell gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Command {
    /// Program and arguments.
    Argv(Vec<String>),
    /// A line with shell syntax in it (`FOO="a b" claude`); more arguments
    /// go at its end.
    Line(String),
}

/// How to continue a session, or begin one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Launch<'a> {
    pub(crate) session: &'a str,
    /// It exists.
    pub(crate) resume: bool,
    pub(crate) read_only: bool,
    /// Instead of what the user's command or settings say.
    pub(crate) mode: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
}

/// The user's command without what decides the session, which is the
/// chat's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UserCommand {
    command: Command,
    /// The session it named (`--resume <id>`).
    pub(crate) resume: Option<String>,
}

/// Whether a line needs a shell to make sense of it.
fn has_syntax(line: &str) -> bool {
    line.contains(|c: char| !(c.is_alphanumeric() || " \t-_./=:,@+%".contains(c)))
        // An assignment before the program.
        || line
            .split_whitespace()
            .next()
            .is_some_and(|w| w.contains('='))
}

/// The value given to `--flag`, as `--flag value` or `--flag=value`.
fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| {
        if a == flag {
            return args.get(i + 1).map(String::as_str);
        }
        a.strip_prefix(flag)?.strip_prefix('=')
    })
}

/// `args` without `flag`; its value goes with it if it takes one (`Some`:
/// whether it may be missing).
fn without(args: Vec<String>, flag: &str, value: Option<bool>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut args = args.into_iter().peekable();
    while let Some(a) = args.next() {
        if a == "--" {
            out.push(a);
            out.extend(args);
            break;
        }
        if a == flag {
            if let Some(optional) = value
                && args
                    .peek()
                    .is_some_and(|v| !optional || !v.starts_with('-'))
            {
                args.next();
            }
        } else if !a.strip_prefix(flag).is_some_and(|r| r.starts_with('=')) {
            out.push(a);
        }
    }
    out
}

/// Turns every permission check off, whatever mode is named beside it.
const SKIP: &str = "--dangerously-skip-permissions";
/// Only lets that be picked.
const ALLOW_SKIP: &str = "--allow-dangerously-skip-permissions";

/// The permission mode `args` name; the last one counts.
fn named_mode<'a>(args: &[&'a str]) -> Option<&'a str> {
    let end = args.iter().position(|a| *a == "--").unwrap_or(args.len());
    let args = &args[..end];
    args.iter()
        .enumerate()
        .rev()
        .find_map(|(i, a)| match a.strip_prefix("--permission-mode")? {
            "" => args.get(i + 1).copied(),
            rest => rest.strip_prefix('='),
        })
}

/// Session ids go on a command line and into file names.
pub(crate) fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The session a command line continues.
pub(crate) fn resumed_session(command: &[String]) -> Option<String> {
    let words: Vec<String> = command
        .iter()
        .flat_map(|a| a.split_whitespace())
        .map(|w| w.trim_matches(['\'', '"']).to_owned())
        .collect();
    flag_value(&words, "--resume")
        .or_else(|| flag_value(&words, "-r"))
        .filter(|id| is_session_id(id))
        .map(str::to_owned)
}

impl UserCommand {
    /// Err: why it can't be used.
    pub(crate) fn new(spec: &CommandSpec, read_only: bool) -> Result<Self, String> {
        let line = spec.program.trim();
        if line.is_empty() {
            return Err("empty command".into());
        }
        if spec.args.is_empty() && has_syntax(line) && line.contains(char::is_whitespace) {
            let has = |flag: &str| line.contains(flag);
            if has("--resume") || has("--continue") || has("--session-id") {
                return Err(format!(
                    "`{line}` says which session to run; a chat has its own"
                ));
            }
            if read_only && (has("--permission-mode") || has("dangerously-skip-permissions")) {
                return Err(format!(
                    "`{line}` sets permissions; a read-only chat can't use it"
                ));
            }
            return Ok(Self {
                command: Command::Line(line.to_owned()),
                resume: None,
            });
        }
        let mut argv: Vec<String> = match spec.args.is_empty() && !has_syntax(line) {
            true => line.split_whitespace().map(str::to_owned).collect(),
            false => vec![spec.program.clone()],
        };
        argv.extend(spec.args.iter().cloned());
        let resume = resumed_session(&argv);
        for (flag, value) in [
            ("--resume", Some(true)),
            ("-r", Some(true)),
            ("--session-id", Some(false)),
            ("--continue", None),
            ("-c", None),
            ("--fork-session", None),
        ] {
            argv = without(argv, flag, value);
        }
        if read_only {
            argv = without(argv, "--permission-mode", Some(false));
            argv = without(argv, "--dangerously-skip-permissions", None);
            argv = without(argv, "--allow-dangerously-skip-permissions", None);
        }
        Ok(Self {
            command: Command::Argv(argv),
            resume,
        })
    }

    /// Whether the user lets this command skip permissions.
    pub(crate) fn bypass(&self) -> bool {
        match &self.command {
            Command::Line(l) => {
                l.contains("dangerously-skip-permissions") || l.contains("bypassPermissions")
            }
            Command::Argv(a) => {
                a.iter()
                    .any(|a| a.ends_with("dangerously-skip-permissions"))
                    || flag_value(a, "--permission-mode") == Some("bypassPermissions")
            }
        }
    }

    /// For [`civet_proto::PaneInfo::command`].
    pub(crate) fn display(&self) -> Vec<String> {
        match &self.command {
            Command::Argv(a) => a.clone(),
            Command::Line(l) => vec![l.clone()],
        }
    }

    fn with(&self, launch: &Launch<'_>, extra: &[&str]) -> Command {
        let mut add: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        let mut flag = |name: &str, value: &str| add.extend([name.to_owned(), value.to_owned()]);
        flag(
            match launch.resume {
                true => "--resume",
                false => "--session-id",
            },
            launch.session,
        );
        let mode = match launch.read_only {
            true => Some("plan"),
            false => launch.mode,
        };
        if let Some(mode) = mode {
            flag("--permission-mode", mode);
        }
        // Another mode than bypassing has to hold: the user's flag for that
        // would win over it.
        let checks = |named: Option<&str>| {
            mode.or(named)
                .is_some_and(|m| m.trim_matches(['\'', '"']) != "bypassPermissions")
        };
        if let Some(model) = launch.model {
            flag("--model", model);
        }
        match &self.command {
            // The last of a flag given twice counts.
            Command::Line(l) => {
                let words: Vec<&str> = l.split_whitespace().collect();
                let line = match checks(named_mode(&words)) {
                    true => l.replace(SKIP, ALLOW_SKIP),
                    false => l.clone(),
                };
                Command::Line(
                    std::iter::once(line)
                        .chain(add.iter().map(|a| sh_quote(a)))
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            }
            Command::Argv(argv) => {
                let mut argv = argv.clone();
                let words: Vec<&str> = argv.iter().map(String::as_str).collect();
                if checks(named_mode(&words)) {
                    for a in argv.iter_mut().take_while(|a| *a != "--") {
                        if a == SKIP {
                            ALLOW_SKIP.clone_into(a);
                        }
                    }
                }
                if mode.is_some() {
                    argv = without(argv, "--permission-mode", Some(false));
                }
                if launch.model.is_some() {
                    argv = without(argv, "--model", Some(false));
                }
                let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
                argv.splice(end..end, add);
                Command::Argv(argv)
            }
        }
    }

    /// The chat's process.
    pub(crate) fn headless(&self, launch: &Launch<'_>) -> Command {
        self.with(launch, HEADLESS)
    }

    /// The same session in Claude's own terminal UI.
    pub(crate) fn terminal(&self, launch: &Launch<'_>) -> CommandSpec {
        match self.with(launch, &[]) {
            Command::Line(program) => CommandSpec {
                program,
                args: Vec::new(),
            },
            Command::Argv(mut argv) => CommandSpec {
                program: argv.remove(0),
                args: argv,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(line: &str) -> CommandSpec {
        CommandSpec {
            program: line.into(),
            args: vec![],
        }
    }

    const LAUNCH: Launch<'_> = Launch {
        session: "abc-1",
        resume: false,
        read_only: false,
        mode: None,
        model: None,
    };

    fn terminal(line: &str, read_only: bool, launch: Launch<'_>) -> String {
        let c = UserCommand::new(&spec(line), read_only).unwrap();
        let t = c.terminal(&Launch {
            read_only,
            ..launch
        });
        [vec![t.program], t.args].concat().join(" ")
    }

    #[test]
    fn a_new_chat_and_a_resumed_one() {
        let c = UserCommand::new(&spec("claude --model opus"), false).unwrap();
        let Command::Argv(a) = c.headless(&LAUNCH) else {
            panic!()
        };
        assert_eq!(a[..4], ["claude", "--model", "opus", "-p"]);
        assert_eq!(a[a.len() - 2..], ["--session-id", "abc-1"]);
        let resumed = Launch {
            resume: true,
            mode: Some("acceptEdits"),
            model: Some("haiku"),
            ..LAUNCH
        };
        assert_eq!(
            terminal(
                "claude --model opus --permission-mode=plan --chrome",
                false,
                resumed
            ),
            "claude --chrome --resume abc-1 --permission-mode acceptEdits --model haiku"
        );
        // Shell syntax stays the shell's.
        assert_eq!(
            terminal("FOO=1 claude --append 'a b'", false, resumed),
            "FOO=1 claude --append 'a b' '--resume' 'abc-1' '--permission-mode' 'acceptEdits' \
             '--model' 'haiku'"
        );
        // Before a "--".
        let c = CommandSpec {
            program: "claude".into(),
            args: vec!["--".into(), "-c".into()],
        };
        let c = UserCommand::new(&c, false).unwrap();
        assert_eq!(
            c.terminal(&LAUNCH).args,
            ["--session-id", "abc-1", "--", "-c"]
        );
    }

    #[test]
    fn the_session_is_the_chats() {
        for (line, resume) in [
            ("claude --resume x1 --chrome", Some("x1")),
            ("claude -r --chrome", None),
            ("claude --resume=x1 --chrome", Some("x1")),
            ("claude -c --chrome", None),
            ("claude --session-id x1 --chrome --fork-session", None),
        ] {
            let c = UserCommand::new(&spec(line), false).unwrap();
            assert_eq!(c.resume.as_deref(), resume, "{line}");
            assert_eq!(c.display(), ["claude", "--chrome"], "{line}");
        }
        assert!(UserCommand::new(&spec("A=\"b\" claude --continue"), false).is_err());
        assert!(UserCommand::new(&spec("  "), false).is_err());
        let line = |s: &str| resumed_session(&[s.to_owned()]);
        assert_eq!(line("claude '--resume' 'abc'").as_deref(), Some("abc"));
        assert_eq!(line("claude --resume --chrome"), None);
    }

    #[test]
    fn a_mode_holds_against_the_flag_that_skips_permissions() {
        let skip = "claude --dangerously-skip-permissions";
        let allow = "claude --allow-dangerously-skip-permissions";
        let in_mode = |mode| Launch {
            mode: Some(mode),
            ..LAUNCH
        };
        for mode in ["default", "acceptEdits", "plan"] {
            assert_eq!(
                terminal(skip, false, in_mode(mode)),
                format!("{allow} --session-id abc-1 --permission-mode {mode}")
            );
            // A new chat's is in its command.
            assert_eq!(
                terminal(&format!("{skip} --permission-mode {mode}"), false, LAUNCH),
                format!("{allow} --permission-mode {mode} --session-id abc-1")
            );
            assert_eq!(
                terminal(&format!("A='b' {skip}"), false, in_mode(mode)),
                format!("A='b' {allow} '--session-id' 'abc-1' '--permission-mode' '{mode}'")
            );
        }
        // The last mode named counts.
        let two = "claude --permission-mode bypassPermissions --dangerously-skip-permissions \
                   --permission-mode=default";
        assert!(terminal(two, false, LAUNCH).contains("--allow-dangerously"));
        // Picked, or nothing else said: as the user has it.
        assert_eq!(
            terminal(skip, false, in_mode("bypassPermissions")),
            format!("{skip} --session-id abc-1 --permission-mode bypassPermissions")
        );
        assert_eq!(
            terminal(skip, false, LAUNCH),
            format!("{skip} --session-id abc-1")
        );
        // It can still be picked.
        assert!(UserCommand::new(&spec(allow), false).unwrap().bypass());
    }

    #[test]
    fn read_only_is_locked() {
        assert_eq!(
            terminal(
                "claude --dangerously-skip-permissions --permission-mode auto",
                true,
                LAUNCH
            ),
            "claude --session-id abc-1 --permission-mode plan"
        );
        let bypass = |l: &str| UserCommand::new(&spec(l), false).unwrap().bypass();
        assert!(bypass("claude --dangerously-skip-permissions"));
        assert!(bypass("claude --permission-mode bypassPermissions"));
        assert!(!bypass("claude --permission-mode plan"));
        assert!(UserCommand::new(&spec("A='b' claude --permission-mode auto"), true).is_err());
    }
}
