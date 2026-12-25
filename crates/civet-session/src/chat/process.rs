//! A chat's child process: one thread starts it and waits for it, one each
//! writes its input and reads its output and errors.

use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::{Chat, Command, KILL_AFTER};
use crate::hooks::ShellKind;
use crate::pane::lock;
use crate::{SessionError, sys};

/// How much of the errors is kept, from their end.
const STDERR_TAIL: usize = 4096;
/// After the process is gone, how long its output is still read (something
/// it started may hold the pipe open).
const DRAIN: Duration = Duration::from_millis(500);

/// A running (or starting) process.
#[derive(Debug)]
pub(super) struct Process {
    /// Lines for its input; None: closed.
    lines: Option<mpsc::Sender<String>>,
    shared: Arc<Mutex<Shared>>,
    /// Asked to end, at.
    ending: Option<Instant>,
}

#[derive(Debug, Default)]
struct Shared {
    /// Also its process group; None before it is started and after it is
    /// gone.
    pid: Option<u32>,
    /// A signal it is to get as soon as it is started.
    signal: Option<libc::c_int>,
}

impl Process {
    /// Start `command` for `chat`. Failures come through `Chat::on_exit`
    /// like any other end.
    pub(super) fn start(
        chat: Arc<Chat>,
        generation: u64,
        command: Command,
    ) -> Result<Self, SessionError> {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name(format!("chat-{}", chat.id.0))
            .spawn(move || {
                let error = match spawn(&chat, command) {
                    Ok(child) => run(&chat, generation, child, rx, &theirs),
                    Err(e) => Some(e),
                };
                chat.on_exit(generation, error);
            })?;
        Ok(Self {
            lines: Some(tx),
            shared,
            ending: None,
        })
    }

    /// Queue a line for its input.
    pub(super) fn send(&self, line: String) {
        if let Some(tx) = &self.lines {
            // Fails only once it is gone, which `on_exit` tells.
            let _ = tx.send(line);
        }
    }

    pub(super) fn pid(&self) -> Option<u32> {
        lock(&self.shared).pid
    }

    pub(super) fn is_ending(&self) -> bool {
        self.ending.is_some()
    }

    /// Close its input and signal its group.
    pub(super) fn end(&mut self, signal: libc::c_int) {
        if self.ending.is_some() && signal != libc::SIGKILL {
            return;
        }
        self.lines = None;
        self.ending.get_or_insert_with(Instant::now);
        let mut s = lock(&self.shared);
        match s.pid {
            Some(pid) => {
                let _ = sys::killpg(pid as i32, signal);
            }
            None => s.signal = Some(signal),
        }
    }

    /// SIGKILL if it was asked to end long enough ago.
    pub(super) fn escalate(&mut self, now: Instant) {
        if self
            .ending
            .is_some_and(|at| now.duration_since(at) >= KILL_AFTER)
        {
            self.end(libc::SIGKILL);
        }
    }
}

/// Through the login shell, as panes are (`SessionManager::spawn_pane`).
fn spawn(chat: &Chat, command: Command) -> Result<Child, String> {
    if !chat.cwd.is_dir() {
        return Err(format!("The folder {} is gone.", chat.cwd.display()));
    }
    let shell = &chat.host.shell;
    let kind = ShellKind::of(shell);
    let mut c = std::process::Command::new(shell);
    c.arg(kind.command_flag());
    let prefix = kind.path_prefix();
    match command {
        Command::Line(l) => c.arg(format!("{prefix}{l}")),
        Command::Argv(argv) => c.arg(format!("{prefix}{}", kind.exec_args())).args(argv),
    };
    c.envs(chat.process_env())
        // Its status comes from the protocol, not from hooks.
        .env_remove(civet_proto::ENV_STATUS_FILE)
        .current_dir(&chat.cwd)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("The agent could not be started: {e}"))
}

/// Serve the process until it is gone. Returns what an unexpected end was
/// about.
fn run(
    chat: &Arc<Chat>,
    generation: u64,
    mut child: Child,
    lines: mpsc::Receiver<String>,
    shared: &Mutex<Shared>,
) -> Option<String> {
    let pid = child.id();
    {
        let mut s = lock(shared);
        s.pid = Some(pid);
        if let Some(signal) = s.signal.take() {
            let _ = sys::killpg(pid as i32, signal);
        }
    }
    let thread =
        |what: &str| std::thread::Builder::new().name(format!("chat-{what}-{}", chat.id.0));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = thread("in").spawn(move || {
            for mut line in lines {
                line.push('\n');
                if stdin.write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
        });
    }
    // Both readers hold a sender: the channel closes when they are done.
    let (reading, done) = mpsc::channel::<()>();
    if let Some(stdout) = child.stdout.take() {
        let (chat, reading) = (chat.clone(), reading.clone());
        let _ = thread("out").spawn(move || {
            let _reading = reading;
            let mut out = BufReader::new(stdout);
            let mut line = Vec::new();
            while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                chat.on_line(generation, &String::from_utf8_lossy(&line));
                line.clear();
            }
        });
    }
    let errors = Arc::new(Mutex::new(Vec::new()));
    if let Some(stderr) = child.stderr.take() {
        let errors = errors.clone();
        let _ = thread("err").spawn(move || {
            let _reading = reading;
            keep_tail(stderr, &errors);
        });
    }
    let status = child.wait();
    let _ = done.recv_timeout(DRAIN);
    lock(shared).pid = None;
    // What it left running goes with it, as with a closed terminal.
    let _ = sys::killpg(pid as i32, libc::SIGHUP);
    let errors = lock(&errors);
    match status {
        Ok(s) => why(s, &String::from_utf8_lossy(&errors)),
        Err(e) => Some(format!("The agent is gone: {e}")),
    }
}

fn keep_tail(mut from: impl Read, tail: &Mutex<Vec<u8>>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 {
            break;
        }
        let mut t = lock(tail);
        t.extend_from_slice(&buf[..n]);
        let extra = t.len().saturating_sub(STDERR_TAIL);
        t.drain(..extra);
    }
}

/// An end nobody asked for, in words. None: it was a plain one.
fn why(status: ExitStatus, errors: &str) -> Option<String> {
    let mut last: Vec<&str> = errors
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    last.drain(..last.len().saturating_sub(10));
    let said = super::claude::strip_ansi(&last.join("\n"));
    let what = match (status.code(), status.signal()) {
        (Some(0), _) => return None,
        // A path that isn't there is 126 or 127, as the shell likes.
        (Some(code @ (126 | 127)), _) if code == 127 || said.contains("No such file") => {
            "Claude Code was not found on this machine. Install it, or give its path in the \
             agent's command."
                .to_owned()
        }
        (Some(code), _) => format!("Claude ended unexpectedly (exit code {code})."),
        (None, signal) => format!(
            "Claude ended unexpectedly (signal {}).",
            signal.unwrap_or_default()
        ),
    };
    Some(match said.is_empty() {
        true => what,
        false => format!("{what}\n{said}"),
    })
}
