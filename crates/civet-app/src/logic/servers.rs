//! Running servers (threads view): one thread at a time is **live** in the
//! user's browser. Its backend runs in its worktree on its machine, its
//! files sync one way to the project's original checkout on This Mac, and
//! the UI runs there. Another thread takes over with one switch.
//!
//! Here: a project's configuration, the record of what runs, and what the
//! title bar's pill and its panel say. [`crate::models::servers`] does it.

use civet_client::checkout_sync::UnsyncedFile;
use civet_proto::PaneId;
use serde::{Deserialize, Serialize};

/// The machine a server runs on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Machine {
    /// The thread's.
    #[default]
    Thread,
    ThisMac,
    Host(String),
}

/// The directory a server runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunsIn {
    /// The thread's worktree.
    #[default]
    Worktree,
    /// The project's main checkout on that machine.
    Original,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerKind {
    Backend,
    Ui,
}

impl ServerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Backend => "Backend",
            Self::Ui => "UI",
        }
    }
}

/// One server of a project (no command: the project has none).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerSpec {
    pub command: String,
    pub port: Option<u16>,
    pub machine: Machine,
    pub runs_in: RunsIn,
}

impl ServerSpec {
    pub fn is_set(&self) -> bool {
        !self.command.trim().is_empty()
    }
}

/// What Run starts for a thread of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerConfig {
    pub backend: ServerSpec,
    pub ui: ServerSpec,
    /// Sync the thread's worktree to the original checkout on This Mac.
    pub sync: bool,
    /// What the sync leaves alone, comma-separated.
    pub skip: String,
    /// Also use the checkout's own mutagen.yml.
    pub own_mutagen: bool,
    /// The ssh host the sync connects to; empty: the thread's machine as
    /// saved. For one whose ssh config forwards ports.
    pub sync_host: String,
    /// The original checkout on This Mac; empty: the project of the same
    /// name there.
    pub checkout: String,
    pub ask_before_switch: bool,
    pub run_when_ready: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            backend: ServerSpec {
                port: Some(8000),
                ..ServerSpec::default()
            },
            ui: ServerSpec {
                port: Some(5173),
                machine: Machine::ThisMac,
                runs_in: RunsIn::Original,
                ..ServerSpec::default()
            },
            sync: true,
            skip: "node_modules, .env, dist".into(),
            own_mutagen: false,
            sync_host: String::new(),
            checkout: String::new(),
            ask_before_switch: true,
            run_when_ready: false,
        }
    }
}

impl ServerConfig {
    pub fn is_set(&self) -> bool {
        self.backend.is_set() || self.ui.is_set()
    }

    pub fn spec(&self, kind: ServerKind) -> &ServerSpec {
        match kind {
            ServerKind::Backend => &self.backend,
            ServerKind::Ui => &self.ui,
        }
    }

    pub fn spec_mut(&mut self, kind: ServerKind) -> &mut ServerSpec {
        match kind {
            ServerKind::Backend => &mut self.backend,
            ServerKind::Ui => &mut self.ui,
        }
    }

    /// The patterns the sync leaves alone (one with the user's mutagen.yml
    /// takes them from there).
    pub fn skips(&self) -> Vec<String> {
        if self.own_mutagen {
            return Vec::new();
        }
        self.skip
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// The port the user's browser shows.
    pub fn open_port(&self) -> Option<u16> {
        [&self.ui, &self.backend]
            .into_iter()
            .find(|s| s.is_set())
            .and_then(|s| s.port)
    }
}

/// Where a server runs and what: two threads that agree on it can share it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    pub host_id: String,
    pub cwd: String,
    pub command: String,
    pub port: Option<u16>,
}

/// A pane, surely the same one: a new daemon counts from 1 again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerPane {
    pub host_id: String,
    pub pane: PaneId,
    pub started_ms: u64,
}

/// A server that was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningServer {
    pub at: Placement,
    pub pane: ServerPane,
    /// Civet forwards its port to This Mac (and stops that with it).
    #[serde(default)]
    pub forwarded: bool,
}

/// The live thread and what runs for it (kept across launches: the panes
/// and the sync outlive the app).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveServers {
    pub host_id: String,
    pub repo: String,
    pub worktree: String,
    pub branch: String,
    /// The thread's title when it went live.
    pub title: String,
    #[serde(default)]
    pub open_port: Option<u16>,
    #[serde(default)]
    pub backend: Option<RunningServer>,
    #[serde(default)]
    pub ui: Option<RunningServer>,
    /// The checkout on This Mac its files sync to.
    #[serde(default)]
    pub checkout: Option<String>,
    /// Every step of its last run was done (not: it failed on the way, or
    /// the app quit).
    #[serde(default)]
    pub complete: bool,
}

impl LiveServers {
    pub fn server(&self, kind: ServerKind) -> Option<&RunningServer> {
        match kind {
            ServerKind::Backend => self.backend.as_ref(),
            ServerKind::Ui => self.ui.as_ref(),
        }
    }

    pub fn server_mut(&mut self, kind: ServerKind) -> &mut Option<RunningServer> {
        match kind {
            ServerKind::Backend => &mut self.backend,
            ServerKind::Ui => &mut self.ui,
        }
    }

    pub fn is(&self, host_id: &str, worktree: &str) -> bool {
        self.host_id == host_id && self.worktree == worktree
    }
}

/// A status's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Off,
    Ok,
    Busy,
    Warn,
    Bad,
}

/// What a panel row says on its right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    Off,
    Ready,
    UpToDate,
    Syncing,
    AnotherThread,
    Unreachable,
    Exited,
    Stopped,
    OldCode,
}

impl RowState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Ready => "Ready",
            Self::UpToDate => "Up to date",
            Self::Syncing => "Syncing",
            Self::AnotherThread => "Another thread",
            Self::Unreachable => "Unreachable",
            Self::Exited => "Exited",
            Self::Stopped => "Stopped",
            Self::OldCode => "Ready, old code",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Off => Tone::Off,
            Self::Ready | Self::UpToDate => Tone::Ok,
            Self::Syncing => Tone::Busy,
            Self::AnotherThread | Self::Stopped | Self::OldCode => Tone::Warn,
            Self::Unreachable | Self::Exited => Tone::Bad,
        }
    }
}

/// A part of the panel: the two servers and the sync between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Server(ServerKind),
    Sync,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub part: Part,
    pub detail: String,
    pub state: RowState,
}

/// A step of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepKey {
    StopOld,
    Start(ServerKind),
    Sync,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub key: StepKey,
    pub label: String,
    pub state: StepState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Todo,
    Running,
    Done,
    Failed,
}

/// Marks `key` running, the ones before it done.
pub fn begin_step(steps: &mut [Step], key: StepKey) {
    let at = steps.iter().position(|s| s.key == key);
    for (i, s) in steps.iter_mut().enumerate() {
        if at.is_some_and(|at| i < at) {
            s.state = StepState::Done;
        } else if Some(i) == at {
            s.state = StepState::Running;
        }
    }
}

/// What the panel shows for the thread on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The project has no servers.
    NoConfig,
    /// Nothing runs.
    Idle,
    /// This thread is live.
    Here,
    /// Another one is (its title).
    Away { title: String },
    /// Being switched here (or started, restarted).
    Switching { steps: Vec<Step>, tab: Option<u16> },
    /// The servers are going away.
    Stopping,
    /// A sync would overwrite edits on This Mac.
    Dirty { files: Vec<UnsyncedFile> },
    /// It could not be done.
    Failed { steps: Vec<Step>, error: String },
    /// This thread is live but its machine or its sync is gone.
    Down { message: String },
    /// This thread is live but a server exited.
    Exited { kind: ServerKind },
}

/// The title bar's pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pill {
    pub label: &'static str,
    pub tone: Tone,
    /// ":5173", while live.
    pub port: Option<u16>,
}

impl Phase {
    pub fn pill(&self, port: Option<u16>) -> Pill {
        let (label, tone, port) = match self {
            Self::NoConfig | Self::Idle => ("Run", Tone::Off, None),
            Self::Here => ("Live", Tone::Ok, port),
            Self::Away { .. } | Self::Dirty { .. } => ("Run here", Tone::Off, None),
            Self::Switching { .. } => ("Switching", Tone::Busy, None),
            Self::Stopping => ("Stopping", Tone::Busy, None),
            Self::Failed { .. } => ("Not running", Tone::Bad, None),
            Self::Down { .. } => ("Sync stopped", Tone::Warn, None),
            Self::Exited {
                kind: ServerKind::Backend,
            } => ("Backend exited", Tone::Bad, None),
            Self::Exited {
                kind: ServerKind::Ui,
            } => ("UI exited", Tone::Bad, None),
        };
        Pill { label, tone, port }
    }
}

/// "2 minutes ago", "just now".
pub fn since(then_ms: u64, now_ms: u64) -> String {
    let m = now_ms.saturating_sub(then_ms) / 60_000;
    let (n, unit) = match m {
        0 => return "just now".into(),
        1..60 => (m, "minute"),
        60..1440 => (m / 60, "hour"),
        _ => (m / 1440, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// "The UI opened port 3000, not 5173, the one in its settings."
pub fn other_ports_text(kind: ServerKind, ports: &[u16], want: u16) -> String {
    let list: Vec<String> = ports.iter().map(u16::to_string).collect();
    format!(
        "The {} opened port{} {}, not {want}, the one in its settings.",
        kind.label(),
        if ports.len() == 1 { "" } else { "s" },
        list.join(" and ")
    )
}

/// "3 files on This Mac have unsynced edits. …"; `switching`: another thread is live.
pub fn dirty_text(files: usize, switching: bool) -> String {
    let (s, have) = if files == 1 {
        ("", "has")
    } else {
        ("s", "have")
    };
    let them = if files == 1 { "it" } else { "them" };
    let what = if switching {
        "Switching"
    } else {
        "Running here"
    };
    format!(
        "{files} file{s} on This Mac {have} unsynced edits. \
         {what} would overwrite {them} in the original checkout."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_config_keeps_defaults_for_what_it_lacks() {
        let c: ServerConfig =
            serde_json::from_str(r#"{"backend":{"command":"npm run api"},"sync":false}"#).unwrap();
        assert!(c.is_set() && !c.sync && c.ask_before_switch);
        assert_eq!(c.backend.port, None);
        assert_eq!(c.ui, ServerConfig::default().ui);
        assert!(!ServerConfig::default().is_set());
        let back: ServerConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn skips_and_the_open_port() {
        let mut c = ServerConfig {
            skip: " node_modules, ,.env\ndist ".into(),
            ..ServerConfig::default()
        };
        assert_eq!(c.skips(), ["node_modules", ".env", "dist"]);
        c.own_mutagen = true;
        assert!(c.skips().is_empty());
        assert_eq!(c.open_port(), None);
        c.backend.command = "api".into();
        assert_eq!(c.open_port(), Some(8000));
        c.ui.command = "ui".into();
        assert_eq!(c.open_port(), Some(5173));
    }

    #[test]
    fn steps_advance_in_order() {
        let step = |key| Step {
            key,
            label: String::new(),
            state: StepState::Todo,
        };
        let mut s = [
            step(StepKey::StopOld),
            step(StepKey::Sync),
            step(StepKey::Start(ServerKind::Ui)),
        ];
        begin_step(&mut s, StepKey::Sync);
        assert_eq!(
            s.each_ref().map(|s| s.state),
            [StepState::Done, StepState::Running, StepState::Todo]
        );
    }

    #[test]
    fn pills_say_the_state_and_only_a_live_one_its_port() {
        let p = Phase::Here.pill(Some(5173));
        assert_eq!((p.label, p.tone, p.port), ("Live", Tone::Ok, Some(5173)));
        assert_eq!(Phase::Idle.pill(Some(5173)).port, None);
        let away = Phase::Away { title: "x".into() };
        assert_eq!(away.pill(None).label, "Run here");
    }

    #[test]
    fn wording() {
        assert_eq!(since(0, 59_000), "just now");
        assert_eq!(since(0, 2 * 60_000), "2 minutes ago");
        assert_eq!(since(0, 60 * 60_000), "1 hour ago");
        assert!(
            dirty_text(1, false)
                .ends_with("Running here would overwrite it in the original checkout.")
        );
        assert!(
            dirty_text(3, true).starts_with("3 files on This Mac have unsynced edits. Switching")
        );
    }
}
