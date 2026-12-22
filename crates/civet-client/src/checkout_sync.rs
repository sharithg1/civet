//! One-way sync of a thread's worktree into a checkout on this Mac, for the
//! app's "Running servers": Mutagen sessions Civet creates, and the git
//! checks that keep the user's own edits there safe.
//!
//! The checkout becomes a mirror of the worktree (`one-way-replica`: files
//! that aren't in the worktree go away), so what git ignores there, the
//! configured skips, linked worktrees and `.git` are never part of a session
//! ([`ignore_paths`]). `.git` is ignored by name because a linked worktree's
//! is a file, which Mutagen's `--ignore-vcs` (directories only) would copy
//! over the checkout's repository.
//!
//! Sessions carry the label [`LABEL`] with a hash of the checkout's path:
//! Civet only ever touches its own, one per checkout, and refuses to start
//! next to a session of the user's that uses the same directory.
//!
//! After a sync stops, the checkout still holds the synced files, so
//! `git status` can't tell them from the user's edits. [`snapshot`] records
//! the state as a git tree (through a scratch index; the checkout and its
//! index are untouched) and [`unsynced`] compares with it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::process::Command;

use crate::error::CmdError;

type Res<T> = Result<T, CmdError>;

/// The label of Civet's sessions; its value is [`checkout_id`].
pub const LABEL: &str = "civet-checkout";

/// How long the first full sync may take.
const FIRST_SYNC: Duration = Duration::from_secs(600);
/// How long any other command may take.
const COMMAND: Duration = Duration::from_secs(60);

/// The worktree a session copies from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncSource {
    Local(String),
    Ssh {
        destination: String,
        port: Option<u16>,
        path: String,
    },
}

impl SyncSource {
    /// Mutagen's URL for it.
    pub fn url(&self) -> String {
        match self {
            Self::Local(path) => path.clone(),
            Self::Ssh {
                destination,
                port: Some(port),
                path,
            } => format!("{destination}:{port}:{path}"),
            Self::Ssh {
                destination, path, ..
            } => format!("{destination}:{path}"),
        }
    }
}

/// A session to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    pub source: SyncSource,
    /// The checkout on this Mac (absolute).
    pub checkout: String,
    /// Extra ignore patterns.
    pub skip: Vec<String>,
    /// Also load the checkout's own `mutagen.yml` (its `sync.defaults`).
    pub own_config: bool,
    /// Where Civet writes the session's configuration.
    pub config_dir: PathBuf,
}

/// What a checkout's session is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    /// No session.
    Missing,
    Syncing,
    UpToDate,
    /// Disconnected, paused or halted, and why.
    Stopped(String),
}

/// A file on this Mac a sync would overwrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsyncedFile {
    pub path: String,
    /// "modified", "new" or "deleted".
    pub change: &'static str,
}

/// A checkout's label value: FNV-1a of its path.
pub fn checkout_id(checkout: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in checkout.trim_end_matches('/').bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn selector(checkout: &str) -> String {
    format!("{LABEL}={}", checkout_id(checkout))
}

/// `a` is `b` or inside it.
fn within(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(Path::new(b))
}

// ── Running programs ────────────────────────────────────────────────────────

/// The first executable `name` of $PATH and the usual install places (an app
/// opened from the Finder has a bare $PATH).
fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = dirs::home_dir().unwrap_or_default();
    std::env::split_paths(&path)
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            home.join(".local/bin"),
            home.join("bin"),
        ])
        .map(|d| d.join(name))
        .find(|p| p.is_file() && crate::open::is_executable(p))
}

/// Runs a command to its end: its stdout, or an error with the last lines
/// it printed.
async fn run(mut cmd: Command, what: &str, timeout: Duration) -> Res<Vec<u8>> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            CmdError::new(
                "timeout",
                format!("{what} took longer than {} s", timeout.as_secs()),
            )
        })?
        .map_err(|e| CmdError::new("io", format!("{what}: {e}")))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let text = [out.stderr, out.stdout]
        .iter()
        .map(|b| last_lines(&String::from_utf8_lossy(b)))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| out.status.to_string());
    Err(CmdError::new("io", format!("{what}: {text}")))
}

/// The last three lines with text (progress lines redraw with `\r`).
fn last_lines(s: &str) -> String {
    let lines: Vec<&str> = s
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(3)..].join("\n")
}

fn git(checkout: &str) -> Command {
    let mut c = Command::new(find_program("git").unwrap_or_else(|| "/usr/bin/git".into()));
    c.arg("-C").arg(checkout).env("GIT_OPTIONAL_LOCKS", "0");
    c
}

async fn git_out<S: AsRef<OsStr>>(checkout: &str, args: &[S]) -> Res<String> {
    let mut c = git(checkout);
    c.args(args);
    let out = run(c, "git", COMMAND).await?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The ports here that `ssh` to this source takes for itself (LocalForward and
/// DynamicForward in the user's ssh config; Mutagen can't turn them off). None
/// when ssh can't say: the sync then reports why.
pub async fn forwarded_ports(source: &SyncSource) -> Vec<u16> {
    let SyncSource::Ssh { destination, .. } = source else {
        return Vec::new();
    };
    let mut c = Command::new(find_program("ssh").unwrap_or_else(|| "/usr/bin/ssh".into()));
    c.args(["-G", "--", destination]);
    match run(c, "ssh -G", COMMAND).await {
        Ok(out) => forwards_in(&String::from_utf8_lossy(&out)),
        Err(e) => {
            tracing::debug!(error = %e.message, "ssh -G");
            Vec::new()
        }
    }
}

/// The local ports in `ssh -G`'s output.
fn forwards_in(config: &str) -> Vec<u16> {
    if config.lines().any(|l| l == "clearallforwardings yes") {
        return Vec::new();
    }
    config
        .lines()
        .filter_map(|l| {
            l.strip_prefix("localforward ")
                .or_else(|| l.strip_prefix("dynamicforward "))
        })
        // "5173 [localhost]:5173", "[127.0.0.1]:5173 …"
        .filter_map(|l| {
            l.split_whitespace()
                .next()?
                .rsplit(':')
                .next()?
                .parse()
                .ok()
        })
        .collect()
}

/// Who listens on this Mac's ports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listeners {
    /// The ports of programs working in the asked directory (or below).
    pub here: Vec<u16>,
    /// The ones ssh forwards to another machine.
    pub tunnels: Vec<u16>,
}

/// The ports programs working in `dir` listen on, and ssh's.
pub async fn listeners(dir: &str) -> Listeners {
    let lsof = async |args: &[&str]| {
        let mut c = Command::new("/usr/sbin/lsof");
        c.args(args).stdin(Stdio::null()).kill_on_drop(true);
        // Exit code 1: it could not say everything, or found nothing.
        match tokio::time::timeout(COMMAND, c.output()).await {
            Ok(Ok(out)) => String::from_utf8_lossy(&out.stdout).into_owned(),
            _ => String::new(),
        }
    };
    let listening = lsof(&["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]).await;
    let listening = by_process(&listening);
    if listening.is_empty() {
        return Listeners::default();
    }
    let pids: Vec<&str> = listening.iter().map(|l| l.pid).collect();
    let dirs = lsof(&["-a", "-d", "cwd", "-Fpcn", "-p", &pids.join(",")]).await;
    // lsof resolves links (/tmp is /private/tmp).
    let dir = tokio::fs::canonicalize(dir)
        .await
        .map_or_else(|_| dir.to_owned(), |d| d.to_string_lossy().into_owned());
    let here: Vec<&str> = by_process(&dirs)
        .into_iter()
        .filter(|l| within(l.name, &dir))
        .map(|l| l.pid)
        .collect();
    let ports = |of: &dyn Fn(&LsofFile<'_>) -> bool| {
        let mut ports: Vec<u16> = listening
            .iter()
            .filter(|l| of(l))
            .filter_map(|l| l.name.rsplit(':').next()?.parse().ok())
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    };
    Listeners {
        here: ports(&|l| here.contains(&l.pid)),
        tunnels: ports(&|l| l.command == "ssh"),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct LsofFile<'a> {
    pid: &'a str,
    command: &'a str,
    name: &'a str,
}

/// The files in `lsof -Fpcn`'s output.
fn by_process(out: &str) -> Vec<LsofFile<'_>> {
    let (mut pid, mut command) = ("", "");
    let mut all = Vec::new();
    for l in out.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p;
        } else if let Some(c) = l.strip_prefix('c') {
            command = c;
        } else if let Some(name) = l.strip_prefix('n') {
            all.push(LsofFile { pid, command, name });
        }
    }
    all
}

/// Whether something on this Mac listens on `port` of the loopback interface.
pub async fn port_open(port: u16) -> bool {
    let probe = |ip: std::net::IpAddr| async move {
        matches!(
            tokio::time::timeout(
                Duration::from_millis(400),
                tokio::net::TcpStream::connect((ip, port)),
            )
            .await,
            Ok(Ok(_))
        )
    };
    probe(std::net::Ipv4Addr::LOCALHOST.into()).await
        || probe(std::net::Ipv6Addr::LOCALHOST.into()).await
}

// ── What a session leaves alone ─────────────────────────────────────────────

/// A `.gitignore` in `dir` (relative to the checkout, "" for its root) as
/// Mutagen ignore patterns, which are the same but for where they start.
pub fn gitignore_patterns(dir: &str, text: &str) -> Vec<String> {
    let dir = dir.trim_matches('/');
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (not, pat) = match line.strip_prefix('!') {
            Some(rest) => ("!", rest),
            None => ("", line),
        };
        let anchored = pat.trim_end_matches('/').contains('/');
        let pat = pat.trim_start_matches('/');
        if pat.is_empty() {
            continue;
        }
        out.push(match (dir.is_empty(), anchored) {
            (true, false) => format!("{not}{pat}"),
            (true, true) => format!("{not}/{pat}"),
            (false, false) => format!("{not}/{}/**/{pat}", escape_glob(dir)),
            (false, true) => format!("{not}/{}/{pat}", escape_glob(dir)),
        });
    }
    out
}

/// A path as a pattern that matches only itself.
fn escape_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '\\' | '!') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The ignore files outside the checkout's own: `core.excludesFile` (or its
/// default) and `.git/info/exclude`.
async fn exclude_files(checkout: &str) -> Res<Vec<PathBuf>> {
    // Unset is an error.
    let user = git_out(
        checkout,
        &["config", "--type=path", "--get", "core.excludesFile"],
    )
    .await
    .map(|p| PathBuf::from(p.trim_end_matches('\n')))
    .ok()
    .or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
            .map(|d| d.join("git/ignore"))
    });
    let repo = git_out(checkout, &["rev-parse", "--git-path", "info/exclude"]).await?;
    let root = Path::new(checkout);
    Ok(user
        .into_iter()
        .chain([PathBuf::from(repo.trim_end_matches('\n'))])
        .map(|p| root.join(p))
        .collect())
}

/// The submodules and other repositories inside the checkout. Git records
/// only their commit, so edits in them would go unseen: a sync leaves them
/// alone.
async fn nested_repos(checkout: &str) -> Res<Vec<String>> {
    let staged = git_out(checkout, &["ls-files", "-z", "--stage"]).await?;
    let others = git_out(
        checkout,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )
    .await?;
    let submodules = staged
        .split('\0')
        .filter(|l| l.starts_with("160000 "))
        .filter_map(|l| l.split_once('\t'))
        .map(|(_, path)| path);
    // Git doesn't look into a repository that isn't a submodule.
    let others = others.split('\0').filter_map(|p| p.strip_suffix('/'));
    Ok(submodules.chain(others).map(str::to_owned).collect())
}

/// Everything a session into `checkout` must not touch, later patterns
/// winning: what git ignores there (the ignore files, so files made later
/// are covered, and the paths ignored now, whatever ignores them), then
/// `skip`, repositories and linked worktrees inside it, and `.git`.
pub async fn ignore_paths(checkout: &str, skip: &[String]) -> Res<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let root = Path::new(checkout);
    let files = git_out(
        checkout,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ":(glob)**/.gitignore",
        ],
    )
    .await?;
    // Lowest first, as in git: the user's own, the repository's, then the
    // checkout's files.
    for f in exclude_files(checkout).await? {
        if let Ok(text) = tokio::fs::read_to_string(f).await {
            out.extend(gitignore_patterns("", &text));
        }
    }
    let mut files: Vec<&str> = files.split('\0').filter(|f| !f.is_empty()).collect();
    // Parents first: a deeper file's patterns win, as in git.
    files.sort_by_key(|f| (f.matches('/').count(), *f));
    for f in files {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
        if let Ok(text) = tokio::fs::read_to_string(root.join(f)).await {
            out.extend(gitignore_patterns(dir, &text));
        }
    }
    let ignored = git_out(
        checkout,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )
    .await?;
    out.extend(
        ignored
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| format!("/{}", escape_glob(p.trim_end_matches('/')))),
    );
    out.extend(skips(skip).map(str::to_owned));
    let real = tokio::fs::canonicalize(root)
        .await
        .unwrap_or_else(|_| root.to_owned());
    let nested = nested_repos(checkout).await?;
    out.extend(nested.iter().map(|p| format!("/{}", escape_glob(p))));
    let worktrees = git_out(checkout, &["worktree", "list", "--porcelain"]).await?;
    for path in worktrees
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
    {
        let inside = [root, real.as_path()]
            .iter()
            .find_map(|r| Path::new(path).strip_prefix(r).ok())
            .filter(|p| !p.as_os_str().is_empty());
        if let Some(p) = inside {
            out.push(format!("/{}", escape_glob(&p.to_string_lossy())));
        }
    }
    out.push(".git".into());
    // The last of equal patterns is the one that counts.
    let mut seen = std::collections::HashSet::new();
    out.reverse();
    out.retain(|p| seen.insert(p.clone()));
    out.reverse();
    Ok(out)
}

/// The session's configuration file (a JSON string is a YAML one).
fn config_yaml(ignore: &[String]) -> String {
    let mut out = String::from("sync:\n  defaults:\n    ignore:\n      paths:\n");
    for p in ignore {
        out.push_str("        - ");
        out.push_str(&serde_json::Value::from(p.as_str()).to_string());
        out.push('\n');
    }
    out
}

// ── Sessions ────────────────────────────────────────────────────────────────

/// The `mutagen` command.
#[derive(Debug, Clone)]
pub struct Mutagen {
    program: PathBuf,
    env: Vec<(String, String)>,
}

/// A session of `mutagen sync list`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Session {
    identifier: String,
    name: String,
    alpha: Endpoint,
    beta: Endpoint,
    labels: BTreeMap<String, String>,
    paused: bool,
    status: String,
    successful_cycles: u64,
    last_error: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Endpoint {
    protocol: String,
    path: String,
}

impl Session {
    fn state(&self) -> SyncStatus {
        if self.paused {
            return SyncStatus::Stopped("The sync is paused".into());
        }
        let why = |what: &str| {
            SyncStatus::Stopped(if self.last_error.is_empty() {
                what.to_owned()
            } else {
                format!("{what}: {}", self.last_error)
            })
        };
        match self.status.as_str() {
            "watching" => SyncStatus::UpToDate,
            "disconnected" => why("Mutagen is disconnected"),
            s if s.starts_with("connecting") => why("Mutagen is connecting"),
            s if s.starts_with("halted") => why("Mutagen halted the sync"),
            _ => SyncStatus::Syncing,
        }
    }

    /// Its directory on this Mac that is `checkout`, holds it or is in it.
    fn overlaps(&self, checkout: &str) -> bool {
        [&self.alpha, &self.beta].into_iter().any(|e| {
            e.protocol == "local" && (within(&e.path, checkout) || within(checkout, &e.path))
        })
    }
}

impl Mutagen {
    /// The installed one.
    pub fn find() -> Res<Self> {
        find_program("mutagen")
            .map(|program| Self {
                program,
                env: Vec::new(),
            })
            .ok_or_else(|| {
                CmdError::new(
                    "notFound",
                    "Mutagen isn't installed on this Mac. Install it with: brew install mutagen-io/mutagen/mutagen",
                )
            })
    }

    async fn sync<S: AsRef<OsStr>>(&self, args: &[S], timeout: Duration) -> Res<Vec<u8>> {
        let mut c = Command::new(&self.program);
        c.arg("sync").args(args).envs(self.env.iter().cloned());
        run(c, "mutagen", timeout).await
    }

    async fn sessions(&self, checkout: Option<&str>) -> Res<Vec<Session>> {
        let mut args = vec!["list".to_owned(), "--template={{json .}}".to_owned()];
        if let Some(c) = checkout {
            args.push(format!("--label-selector={}", selector(c)));
        }
        let out = self.sync(&args, COMMAND).await?;
        let text = String::from_utf8_lossy(&out);
        // A daemon starting up may print a line first.
        let json = text.find('[').map_or("[]", |i| &text[i..]);
        serde_json::from_str(json.trim())
            .map_err(|e| CmdError::new("io", format!("mutagen sync list: {e}")))
    }

    /// Ends the checkout's session (none: nothing).
    pub async fn stop(&self, checkout: &str) -> Res<()> {
        let label = format!("--label-selector={}", selector(checkout));
        self.sync(&["terminate", &label], COMMAND).await?;
        Ok(())
    }

    /// Fails when a session of the user's uses the checkout.
    pub async fn check_free(&self, checkout: &str) -> Res<()> {
        // Two sessions writing one directory would undo each other's work.
        if let Some(s) = self
            .sessions(None)
            .await?
            .into_iter()
            .find(|s| !s.labels.contains_key(LABEL) && !s.paused && s.overlaps(checkout))
        {
            let id = if s.name.is_empty() {
                s.identifier
            } else {
                s.name
            };
            return Err(CmdError::new(
                "alreadyExists",
                format!(
                    "Your own Mutagen session “{id}” already uses {checkout}. Pause it first: mutagen sync pause {id}"
                ),
            ));
        }
        Ok(())
    }

    /// Mirrors the source into the checkout, in place of the session it had,
    /// and waits for the first full sync.
    pub async fn start(&self, req: &SyncRequest) -> Res<()> {
        let checkout = req.checkout.trim_end_matches('/');
        if let SyncSource::Local(path) = &req.source
            && (within(path, checkout) || within(checkout, path))
        {
            return Err(CmdError::new(
                "invalidArgument",
                format!(
                    "{path} and {checkout} are inside each other, so one can't sync into the other"
                ),
            ));
        }
        self.check_free(checkout).await?;
        self.stop(checkout).await?;

        let id = checkout_id(checkout);
        let ignore = ignore_paths(checkout, &req.skip).await?;
        let config = req.config_dir.join(format!("sync-{id}.yml"));
        let written = async {
            tokio::fs::create_dir_all(&req.config_dir).await?;
            tokio::fs::write(&config, config_yaml(&ignore)).await
        };
        written
            .await
            .map_err(|e| CmdError::new("io", format!("{}: {e}", config.display())))?;

        let mut args: Vec<String> = vec![
            "create".into(),
            format!("--name=civet-{id}"),
            format!("--label={}", selector(checkout)),
            "--mode=one-way-replica".into(),
            "--ignore-vcs".into(),
        ];
        if req.own_config {
            args.push(format!("--configuration-file={checkout}/mutagen.yml"));
        }
        args.push(format!("--configuration-file={}", config.display()));
        args.extend(["--".into(), req.source.url(), checkout.to_owned()]);
        self.sync(&args, FIRST_SYNC).await?;

        let label = format!("--label-selector={}", selector(checkout));
        self.sync(&["flush", &label], FIRST_SYNC).await?;
        match self.status(checkout).await? {
            SyncStatus::Stopped(why) => Err(CmdError::new("io", why)),
            SyncStatus::Missing => Err(CmdError::new("io", "the Mutagen session is gone")),
            _ => Ok(()),
        }
    }

    pub async fn status(&self, checkout: &str) -> Res<SyncStatus> {
        let list = self.sessions(Some(checkout)).await?;
        Ok(list.first().map_or(SyncStatus::Missing, |s| {
            match s.state() {
                // Nothing copied yet.
                SyncStatus::UpToDate if s.successful_cycles == 0 => SyncStatus::Syncing,
                state => state,
            }
        }))
    }
}

// ── The user's edits in the checkout ────────────────────────────────────────

/// A directory of its own in the temp dir, gone with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Res<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("civet-git-{}-{seq}", std::process::id()));
        std::fs::create_dir(&dir)
            .and_then(|()| std::fs::create_dir(dir.join("objects")))
            .map_err(scratch_error)?;
        Ok(Self(dir))
    }

    fn objects(&self) -> PathBuf {
        self.0.join("objects")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_error(e: std::io::Error) -> CmdError {
    CmdError::new("io", format!("checking the original checkout: {e}"))
}

/// $GIT_ALTERNATE_OBJECT_DIRECTORIES for these (quoted: a path may have a
/// colon).
fn alternates(dirs: &[&Path]) -> String {
    dirs.iter()
        .map(|d| {
            let d = d.to_string_lossy().replace('\\', "\\\\");
            format!("\"{}\"", d.replace('"', "\\\""))
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// The files there that git was told not to look at (`git update-index`), by
/// flag: it reports no edits in them, and a stash passes over them.
async fn overlooked(checkout: &str) -> Res<[(&'static str, Vec<String>); 2]> {
    let list = git_out(checkout, &["ls-files", "-z", "-v"]).await?;
    let there = |of: &dyn Fn(char) -> bool| -> Vec<String> {
        list.split('\0')
            .filter_map(|l| l.split_once(' '))
            .filter(|(tag, _)| tag.chars().all(of))
            .map(|(_, path)| path)
            // Outside a sparse checkout: nothing to lose.
            .filter(|p| Path::new(checkout).join(p).symlink_metadata().is_ok())
            .map(str::to_owned)
            .collect()
    };
    Ok([
        ("assume-unchanged", there(&|t| t.is_ascii_lowercase())),
        ("skip-worktree", there(&|t| t.eq_ignore_ascii_case(&'s'))),
    ])
}

/// Sets or clears a flag of files, in the real index or another one.
async fn mark(checkout: &str, index: Option<&Path>, flag: &str, files: &[String]) -> Res<()> {
    // A command line has a limit.
    for files in files.chunks(500) {
        let mut c = git(checkout);
        if let Some(i) = index {
            c.env("GIT_INDEX_FILE", i);
        }
        c.args(["update-index", flag, "--"]).args(files);
        run(c, "git update-index", COMMAND).await?;
    }
    Ok(())
}

/// The checkout's files (tracked and untracked, not the ignored ones) as a
/// git tree, its tree objects in `out`. Nothing is written to the repository:
/// it isn't Civet's, and a sync of the user's may mirror even its `.git` and
/// delete what is added there. File contents stay in `scratch`.
async fn write_tree(checkout: &str, scratch: &Scratch, out: &Path) -> Res<String> {
    let real = git_out(
        checkout,
        &["rev-parse", "--git-path", "index", "--git-path", "objects"],
    )
    .await?;
    let mut real = real.lines().map(|l| Path::new(checkout).join(l));
    let (Some(real_index), Some(real_objects)) = (real.next(), real.next()) else {
        return Err(CmdError::new("io", "git rev-parse: no index path"));
    };
    let real_objects = tokio::fs::canonicalize(&real_objects)
        .await
        .map_err(scratch_error)?;
    let index = scratch.0.join("index");
    // With the real one's cached file times, only changes are read.
    if real_index.is_file() {
        tokio::fs::copy(&real_index, &index)
            .await
            .map_err(scratch_error)?;
    }
    for (flag, files) in overlooked(checkout).await? {
        mark(checkout, Some(&index), &format!("--no-{flag}"), &files).await?;
    }
    let mut add = git(checkout);
    add.env("GIT_INDEX_FILE", &index)
        .env("GIT_OBJECT_DIRECTORY", scratch.objects())
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            alternates(&[&real_objects]),
        )
        .args([
            "-c",
            "advice.addEmbeddedRepo=false",
            "-c",
            "core.looseCompression=0",
            // Files outside a sparse checkout count too, if they are there.
            "-c",
            "core.sparseCheckout=false",
            "add",
            "--all",
            "--",
            ":/",
        ]);
    run(add, "git add", FIRST_SYNC).await?;
    let mut write = git(checkout);
    write
        .env("GIT_INDEX_FILE", &index)
        .env("GIT_OBJECT_DIRECTORY", out)
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            alternates(&[&scratch.objects(), &real_objects]),
        )
        .arg("write-tree");
    let tree = run(write, "git write-tree", COMMAND).await?;
    Ok(String::from_utf8_lossy(&tree).trim().to_owned())
}

/// Records the checkout's files as a git tree (kept in `trees`, without their
/// contents) for a later [`unsynced`].
pub async fn snapshot(checkout: &str, trees: &Path) -> Res<String> {
    tokio::fs::create_dir_all(trees)
        .await
        .map_err(scratch_error)?;
    write_tree(checkout, &Scratch::new()?, trees).await
}

/// Whether `file` is the download that `pointer`, a Git LFS pointer, stands
/// for: without git-lfs here, git calls it modified.
fn is_lfs_download(pointer: &str, file: &Path) -> bool {
    use sha2::Digest as _;
    if !pointer.starts_with("version https://git-lfs.github.com/spec/") {
        return false;
    }
    let field = |k: &str| pointer.lines().find_map(|l| l.strip_prefix(k));
    let (Some(oid), Some(size)) = (field("oid sha256:"), field("size ")) else {
        return false;
    };
    let same_size = std::fs::symlink_metadata(file)
        .is_ok_and(|m| m.is_file() && size.trim().parse() == Ok(m.len()));
    if !same_size {
        return false;
    }
    let mut hash = sha2::Sha256::new();
    let read = std::fs::File::open(file).and_then(|mut f| {
        use std::io::Read as _;
        let mut buf = vec![0; 1 << 16];
        loop {
            match f.read(&mut buf)? {
                0 => return Ok(()),
                n => hash.update(&buf[..n]),
            }
        }
    });
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    read.is_ok() && hex == oid.trim()
}

/// Whether a sync skips `path` (its simple patterns: a name anywhere, with
/// `*`, or a path from the root).
fn skipped(path: &str, skip: &[String]) -> bool {
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    skips(skip).any(|s| {
        // "build/" is only a directory.
        let (s, path) = s.strip_suffix('/').map_or((s, path), |s| (s, dir));
        if path.is_empty() {
            false
        } else if s.trim_start_matches('/').contains('/') || s.starts_with('/') {
            within(path, s.trim_start_matches('/'))
        } else {
            path.split('/').any(|part| wildcard(s, part))
        }
    })
}

/// The skips without exceptions ("!keep.txt"): what they name is left alone
/// too. An exception could bring in a file git ignores, whose edits the check
/// before a sync doesn't see.
fn skips(skip: &[String]) -> impl Iterator<Item = &str> {
    skip.iter()
        .map(String::as_str)
        .filter(|s| !s.starts_with('!'))
}

/// `*` matches any run of characters.
fn wildcard(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, rest)) => text.strip_prefix(head).is_some_and(|t| {
            (0..=t.len())
                .filter(|i| t.is_char_boundary(*i))
                .any(|i| wildcard(rest, &t[i..]))
        }),
    }
}

/// The files in the checkout that differ from `base` (a [`snapshot`] in `trees`
/// of what the last sync left; None, or one that is gone: its commit), but
/// for those a sync skips and LFS downloads: what the next sync would
/// overwrite.
pub async fn unsynced(
    checkout: &str,
    base: Option<&str>,
    trees: &Path,
    skip: &[String],
) -> Res<Vec<UnsyncedFile>> {
    let scratch = Scratch::new()?;
    let objects = scratch.objects();
    let nested = nested_repos(checkout).await?;
    let now = write_tree(checkout, &scratch, &objects).await?;
    let git_here = || {
        let mut c = git(checkout);
        c.env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            alternates(&[&objects, trees]),
        );
        c
    };
    let mut base_tree = "HEAD".to_owned();
    if let Some(t) = base {
        let mut c = git_here();
        c.args(["cat-file", "-e", &format!("{t}^{{tree}}")]);
        if run(c, "git", COMMAND).await.is_ok() {
            t.clone_into(&mut base_tree);
        }
    }
    let mut diff = git_here();
    diff.args([
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--name-status",
        &base_tree,
        &now,
    ]);
    let out = run(diff, "git diff-tree", COMMAND).await?;
    let out = String::from_utf8_lossy(&out);
    let mut parts = out.split('\0');
    let mut files = Vec::new();
    while let (Some(st), Some(path)) = (parts.next(), parts.next()) {
        if skipped(path, skip) || nested.iter().any(|n| n == path) {
            continue;
        }
        if st == "M" {
            let mut c = git_here();
            c.args(["cat-file", "blob", &format!("{base_tree}:{path}")]);
            // A snapshot has no contents: nothing to read, an edit.
            if let Ok(old) = run(c, "git", COMMAND).await
                && old.len() < 1024
            {
                let file = Path::new(checkout).join(path);
                let same = tokio::task::spawn_blocking(move || {
                    is_lfs_download(&String::from_utf8_lossy(&old), &file)
                });
                if same.await.unwrap_or(false) {
                    continue;
                }
            }
        }
        files.push(UnsyncedFile {
            path: path.to_owned(),
            change: match st {
                "A" => "new",
                "D" => "deleted",
                _ => "modified",
            },
        });
    }
    Ok(files)
}

/// Stashes these files of the checkout, and only them.
pub async fn stash(checkout: &str, files: &[String], message: &str) -> Res<()> {
    let tracked = git_out(checkout, &["ls-files", "-z"]).await?;
    let tracked: std::collections::HashSet<&str> = tracked.split('\0').collect();
    // A deleted file that only a sync had put there: nothing to keep, and
    // git doesn't know it.
    let files: Vec<&str> = files
        .iter()
        .map(String::as_str)
        .filter(|f| tracked.contains(f) || Path::new(checkout).join(f).symlink_metadata().is_ok())
        .collect();
    if files.is_empty() {
        return Ok(());
    }
    let scratch = Scratch::new()?;
    let list = scratch.0.join("paths");
    tokio::fs::write(&list, files.join("\0"))
        .await
        .map_err(scratch_error)?;
    let mut flags = overlooked(checkout).await?;
    for (_, marked) in &mut flags {
        marked.retain(|f| files.contains(&f.as_str()));
    }
    let stashed = async {
        for (flag, marked) in &flags {
            mark(checkout, None, &format!("--no-{flag}"), marked).await?;
        }
        push_stash(checkout, &files, &list, message).await
    }
    .await;
    // The flags stay as the user set them, also when that failed.
    for (flag, marked) in &flags {
        mark(checkout, None, &format!("--{flag}"), marked).await?;
    }
    stashed
}

async fn push_stash(checkout: &str, files: &[&str], list: &Path, message: &str) -> Res<()> {
    let from = format!("--pathspec-from-file={}", list.display());
    git_out(
        checkout,
        &[
            "--literal-pathspecs",
            "stash",
            "push",
            "--include-untracked",
            "--message",
            message,
            &from,
            "--pathspec-file-nul",
        ],
    )
    .await?;
    // The sync comes next: anything git passed over would be lost.
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=all",
    ];
    let left = git_out(checkout, &status).await?;
    let left = left
        .split('\0')
        .filter_map(|l| l.get(3..))
        .find(|p| files.contains(p));
    match left {
        Some(p) => Err(CmdError::new(
            "io",
            format!("git stash left the edits in {p}, so nothing was synced"),
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
