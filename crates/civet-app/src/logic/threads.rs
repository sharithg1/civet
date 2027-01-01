//! The experimental threads sidebar (`threadsSidebar` pref): every agent
//! session across hosts and projects as one flat list, grouped and sorted
//! by what it needs from the user.
//!
//! A **thread** is one agent pane: spawned as an agent, labelled by its
//! first prompt (an agent started in a shell that reports through hooks),
//! or a live pane reporting "needs input" / "done" (only agents' hooks and
//! notifications do; a shell's OSC 133 marks report running and idle,
//! so those don't count). Whether the daemon saw hooks isn't on the wire:
//! after an app restart, an agent started in a shell shows once it reports
//! one of those or a new prompt.
//!
//! - **Pinned**: threads the user pinned (a card's menu), in the order
//!   they put them (the menu's Move up / down, or a drag). Never settled.
//! - **Threads**: the rest, newest meaningful interaction first: started,
//!   a prompt submitted, a key answering its agent, a restore from
//!   Archived ([`ThreadFacts::last`]). Selecting or viewing a thread
//!   doesn't count, and neither does anything its agent does (output,
//!   tool calls, waiting, finishing, failing): that changes its status
//!   glyph, never its place.
//! - **Settled** (collapsed): an unpinned thread that is done with: its
//!   PR merged, its project hidden or worktree archived, an Ask quiet for
//!   [`ASK_SETTLE_MS`], or nothing done with it for [`RECENT_WINDOW_MS`].
//!   Never while it works or waits for the user, nor while selected.
//! - **Snoozed** and **Archived**: out of the other groups until woken
//!   ([`Snooze`]) or restored; collapsed sections at the bottom. Archiving
//!   leaves the session running.
//!
//! Each group is a section under a heading of the same kind
//! ([`Group::label`], [`Group::about`] says who belongs there); a settled
//! card says why it settled ([`settle_reason`]).
//!
//! A thread is a **Task** (work: its own worktree, branch and PR) unless
//! the user made it an **Ask** ([`ThreadKind`]): a question about a
//! project, run read-only in its main checkout ([`ask_args`]). The kind is
//! the app's own (prefs, by [`thread_key`]), never inferred from where a
//! thread runs. An Ask is never [`ThreadStatus::Finished`] and settles
//! [`ASK_SETTLE_MS`] after it goes quiet, unless pinned.
//! (Promoting an Ask to a Task with a worktree of its own, as `civet
//! handoff` does, is to come: next to "Mark as Task" in its menu.)

use chrono::{DateTime, Datelike as _, NaiveDateTime, NaiveTime, TimeDelta, TimeZone};
use civet_proto::{AgentStatus, PaneId};
use serde::{Deserialize, Serialize};

pub use super::working_set::RECENT_WINDOW_MS;

/// How long a quiet Ask stays in Threads: long enough to read the answer,
/// short enough that questions don't crowd out the work.
pub const ASK_SETTLE_MS: u64 = 5 * 60 * 1000;

/// What a thread is for (`PrefValues::thread_kinds`; none stored: a Task).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadKind {
    /// Work: a worktree, a branch, maybe a PR.
    #[default]
    Task,
    /// A question about a project: read-only, in its main checkout.
    Ask,
}

/// Whether a pane is a thread: an agent hint, a first prompt, or (while
/// it runs) a status only agents report.
pub fn is_thread(
    agent: Option<&str>,
    prompt: Option<&str>,
    status: AgentStatus,
    exited: bool,
) -> bool {
    agent.is_some()
        || prompt.is_some()
        || (!exited && matches!(status, AgentStatus::NeedsInput | AgentStatus::Done))
}

/// What a thread is doing, most attention-worthy first (the sort order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThreadStatus {
    /// Blocked on the user (a permission prompt, a question).
    NeedsInput,
    /// Exited with a non-zero code, or a chat that failed.
    Failed,
    /// Running now.
    Working,
    /// Finished while the user was elsewhere (its worktree is unread).
    Finished,
    /// Its host is not connected: the last status is stale.
    Offline,
    /// Quiet: idle, done and seen, or exited cleanly.
    Idle,
}

impl ThreadStatus {
    /// A pane's thread status. `unread` is its worktree's unread badge;
    /// on a host that isn't `connected` every pane is [`Self::Offline`].
    pub fn of(
        status: AgentStatus,
        exited: bool,
        exit_code: Option<i32>,
        unread: Option<AgentStatus>,
        connected: bool,
    ) -> Self {
        if !connected {
            return Self::Offline;
        }
        if exited {
            return if exit_code.is_some_and(|c| c != 0) {
                Self::Failed
            } else {
                Self::Idle
            };
        }
        match status {
            AgentStatus::NeedsInput => Self::NeedsInput,
            AgentStatus::Running => Self::Working,
            AgentStatus::Failed => Self::Failed,
            AgentStatus::Done if unread == Some(AgentStatus::Done) => Self::Finished,
            _ => Self::Idle,
        }
    }

    /// The status a thread of `kind` shows: an Ask is never news once it
    /// is done (it settles instead), so Finished reads as Idle.
    pub fn of_kind(self, kind: ThreadKind) -> Self {
        match (self, kind) {
            (Self::Finished, ThreadKind::Ask) => Self::Idle,
            (s, _) => s,
        }
    }

    /// Wants the user: the card's age shows in the accent colour.
    pub fn wants_attention(self) -> bool {
        matches!(self, Self::NeedsInput | Self::Failed | Self::Finished)
    }

    /// Something to show for it now: never settled.
    pub fn is_live(self) -> bool {
        !matches!(self, Self::Idle | Self::Offline)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => "Needs input",
            Self::Failed => "Exited with an error",
            Self::Working => "Working",
            Self::Finished => "Finished",
            Self::Offline => "Disconnected",
            Self::Idle => "Idle",
        }
    }
}

/// What grouping needs to know about one thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadFacts {
    pub status: ThreadStatus,
    /// Its last meaningful interaction (ms): its start, a prompt
    /// submitted, a key answering its agent, a restore from Archived
    /// (`PrefValues::thread_activity`). Never a view or its agent's work.
    pub last: u64,
    /// Its place among the pinned threads (the user's order).
    pub pin: Option<usize>,
    /// Its project is hidden or its worktree archived.
    pub shelved: Option<Shelved>,
    /// Its worktree's pull request was merged: the work is done.
    pub merged: bool,
    /// It is the thread the user is in: the focused pane of the selected
    /// worktree, or (another tab focused there) its last focused thread.
    pub selected: bool,
    /// Snoozed, and its time hasn't come.
    pub snoozed: bool,
    /// When the user archived it (ms).
    pub archived: Option<u64>,
    /// An Ask: it settles [`ASK_SETTLE_MS`] after it goes quiet.
    pub ask: bool,
    /// When its status last changed (ms): how long an Ask has been quiet.
    pub quiet_since: u64,
}

/// How a thread's project or worktree was put away (the classic
/// sidebar's Hide project / Archive worktree).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shelved {
    ProjectHidden,
    WorktreeArchived,
}

/// Where a thread goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Pinned,
    Threads,
    Settled,
    Snoozed,
    Archived,
}

impl Group {
    /// Every group, in the list's order: each a section with a heading.
    pub const ALL: [Self; 5] = [
        Self::Pinned,
        Self::Threads,
        Self::Settled,
        Self::Snoozed,
        Self::Archived,
    ];

    /// Its section's heading.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pinned => "Pinned",
            Self::Threads => "Active",
            Self::Settled => "Settled",
            Self::Snoozed => "Snoozed",
            Self::Archived => "Archived",
        }
    }

    /// Which threads its section holds (its heading's tooltip).
    pub fn about(self) -> &'static str {
        match self {
            Self::Pinned => {
                "Threads you pinned, in your order (drag one, or Move up / down \
                 in its menu). A pinned thread never settles."
            }
            Self::Threads => {
                "Threads you're working with, newest interaction first: \
                 started, a prompt sent, an answer to its agent, a restore. What \
                 an agent does changes its status, not its place."
            }
            Self::Settled => {
                "Threads you're done with: PR merged, project hidden, worktree \
                 archived, an Ask quiet for 5 minutes, or 48 hours without an \
                 interaction. Never while working, waiting for you, or selected."
            }
            Self::Snoozed => "Threads snoozed from their menu: back in the list when they wake.",
            Self::Archived => {
                "Threads you archived (their sessions keep running). Restore \
                 one from its menu to put it back on top."
            }
        }
    }

    /// Its section's id (`threads-section:<id>`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Threads => "active",
            Self::Settled => "settled",
            Self::Snoozed => "snoozed",
            Self::Archived => "archived",
        }
    }

    /// Open until the user collapses it: Pinned and Active; the put-away
    /// ones start collapsed.
    pub fn starts_open(self) -> bool {
        matches!(self, Self::Pinned | Self::Threads)
    }
}

/// Why a thread settled (its card says so, unless it is just old).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettleReason {
    Merged,
    ProjectHidden,
    WorktreeArchived,
    /// An Ask quiet for [`ASK_SETTLE_MS`].
    Answered,
    /// Nothing done with it for [`RECENT_WINDOW_MS`] (its age says so).
    Quiet,
}

impl SettleReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Merged => "PR merged",
            Self::ProjectHidden => "project hidden",
            Self::WorktreeArchived => "worktree archived",
            Self::Answered => "answered",
            Self::Quiet => "quiet",
        }
    }
}

/// Why an unpinned thread is put away under Settled at `now`, if it is:
/// its PR merged, its project hidden or worktree archived, an Ask quiet
/// for [`ASK_SETTLE_MS`], or nothing done with it for
/// [`RECENT_WINDOW_MS`]. Never while it works or waits for the user.
pub fn settle_reason(f: &ThreadFacts, now: u64) -> Option<SettleReason> {
    if matches!(f.status, ThreadStatus::NeedsInput | ThreadStatus::Working) {
        return None;
    }
    if f.merged {
        Some(SettleReason::Merged)
    } else if let Some(s) = f.shelved {
        Some(match s {
            Shelved::ProjectHidden => SettleReason::ProjectHidden,
            Shelved::WorktreeArchived => SettleReason::WorktreeArchived,
        })
    } else if f.ask && now.saturating_sub(f.quiet_since) >= ASK_SETTLE_MS {
        Some(SettleReason::Answered)
    } else if now.saturating_sub(f.last) >= RECENT_WINDOW_MS {
        Some(SettleReason::Quiet)
    } else {
        None
    }
}

fn settles(f: &ThreadFacts, now: u64) -> bool {
    settle_reason(f, now).is_some()
}

/// The group of a thread at `now`. Archived and snoozed threads leave the
/// list (the footer's views list them); a pin keeps a thread on top and
/// never settles; the selection never settles under the user.
pub fn group_of(f: &ThreadFacts, now: u64) -> Group {
    if f.archived.is_some() {
        Group::Archived
    } else if f.snoozed {
        Group::Snoozed
    } else if f.pin.is_some() {
        Group::Pinned
    } else if !f.selected && settles(f, now) {
        Group::Settled
    } else {
        Group::Threads
    }
}

/// The threads split into groups, each in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Groups<T> {
    pub pinned: Vec<T>,
    pub threads: Vec<T>,
    pub settled: Vec<T>,
    pub snoozed: Vec<T>,
    pub archived: Vec<T>,
}

impl<T> Default for Groups<T> {
    fn default() -> Self {
        Self {
            pinned: Vec::new(),
            threads: Vec::new(),
            settled: Vec::new(),
            snoozed: Vec::new(),
            archived: Vec::new(),
        }
    }
}

impl<T> Groups<T> {
    /// The threads the list shows (pinned, threads, settled): not the
    /// snoozed or archived ones.
    pub fn listed(&self) -> usize {
        self.pinned.len() + self.threads.len() + self.settled.len()
    }

    pub fn len(&self) -> usize {
        self.listed() + self.snoozed.len() + self.archived.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One group's threads.
    pub fn of(&self, group: Group) -> &[T] {
        match group {
            Group::Pinned => &self.pinned,
            Group::Threads => &self.threads,
            Group::Settled => &self.settled,
            Group::Snoozed => &self.snoozed,
            Group::Archived => &self.archived,
        }
    }
}

/// Groups and sorts `threads` (see the module docs). Pinned keeps the
/// user's order; the rest go newest interaction first, archived newest
/// archived first. What an agent does never reorders them. Ties keep the
/// input order (stable: host, project, worktree, pane).
pub fn group<T>(threads: Vec<T>, facts: impl Fn(&T) -> ThreadFacts, now: u64) -> Groups<T> {
    let mut g = Groups::default();
    for t in threads {
        match group_of(&facts(&t), now) {
            Group::Pinned => g.pinned.push(t),
            Group::Threads => g.threads.push(t),
            Group::Settled => g.settled.push(t),
            Group::Snoozed => g.snoozed.push(t),
            Group::Archived => g.archived.push(t),
        }
    }
    g.pinned.sort_by_key(|t| facts(t).pin);
    for v in [&mut g.threads, &mut g.settled, &mut g.snoozed] {
        v.sort_by_key(|t| std::cmp::Reverse(facts(t).last));
    }
    g.archived
        .sort_by_key(|t| std::cmp::Reverse(facts(t).archived));
    g
}

/// The pinned order with `key` moved in front of `before` (None: to the
/// end); a key not pinned yet is added. `before` == `key` leaves it.
pub fn move_pin(order: &[String], key: &str, before: Option<&str>) -> Vec<String> {
    if before == Some(key) {
        return order.to_vec();
    }
    let mut out: Vec<String> = order.iter().filter(|k| *k != key).cloned().collect();
    let at = before
        .and_then(|b| out.iter().position(|k| k == b))
        .unwrap_or(out.len());
    out.insert(at, key.to_owned());
    out
}

/// What goes in front of which pinned thread to move `key` (shown at
/// `i` of the `shown` pinned threads) by `by` places among them: the
/// shown one there, or after the last shown one (the next pin in `order`,
/// shown or not). None when it can't move that way.
pub fn pin_target(
    order: &[String],
    shown: &[String],
    i: usize,
    by: isize,
) -> Option<Option<String>> {
    let to = i.checked_add_signed(by)?;
    if to >= shown.len() || to == i {
        return None;
    }
    if by < 0 {
        return Some(Some(shown[to].clone()));
    }
    // Down: in front of what follows the one it passes.
    let passed = order.iter().position(|k| *k == shown[to])?;
    Some(order.get(passed + 1).cloned())
}

/// Whether bytes sent to a pane submit a line (a prompt, a command, an
/// answer picked with ↩): a bare CR. ESC CR (⇧↩ / ⌥↩, a newline in the
/// prompt) and CRs inside a bracketed paste don't.
pub fn submits(data: &[u8]) -> bool {
    const PASTE_START: &[u8] = b"\x1b[200~";
    const PASTE_END: &[u8] = b"\x1b[201~";
    let mut pasting = false;
    let mut i = 0;
    while i < data.len() {
        let rest = &data[i..];
        if rest.starts_with(PASTE_START) {
            pasting = true;
            i += PASTE_START.len();
        } else if rest.starts_with(PASTE_END) {
            pasting = false;
            i += PASTE_END.len();
        } else if data[i] == 0x1b {
            // ESC and the byte it prefixes (ESC CR is a newline).
            i += 2;
        } else if data[i] == b'\r' && !pasting {
            return true;
        } else {
            i += 1;
        }
    }
    false
}

/// A thread's key in `PrefValues::snoozed_threads`: its host, pane and
/// start time (pane ids start over when a daemon restarts, so the id alone
/// could hand a snooze to a new thread).
pub fn thread_key(host_id: &str, pane: PaneId, started_ms: u64) -> String {
    format!("{host_id}\0{}\0{started_ms}", pane.0)
}

/// An agent command's arguments for an Ask: read-only, whatever the
/// configured command allows. Claude plans (`--permission-mode plan`);
/// Codex runs in its read-only sandbox (`--sandbox read-only`). Flags that
/// would loosen that (skip permissions, another mode or sandbox, Codex's
/// `--full-auto` / bypass) are dropped. Another program's (a wrapper's)
/// flags are its own: unchanged.
pub fn ask_args(program: &str, args: &[String]) -> Vec<String> {
    let base = program.rsplit('/').next().unwrap_or(program);
    // (flags dropped alone, flags dropped with their value, what's added)
    let (lone, valued, add): (&[&str], &[&str], [&str; 2]) = match base {
        "claude" => (
            &["--dangerously-skip-permissions"],
            &["--permission-mode"],
            ["--permission-mode", "plan"],
        ),
        "codex" => (
            &[
                "--full-auto",
                "--dangerously-bypass-approvals-and-sandbox",
                "--yolo",
            ],
            &["--sandbox", "-s"],
            ["--sandbox", "read-only"],
        ),
        _ => return args.to_vec(),
    };
    let mut out = Vec::with_capacity(args.len() + 2);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if lone.contains(&a.as_str()) {
            continue;
        }
        if valued.contains(&a.as_str()) {
            it.next();
            continue;
        }
        if valued
            .iter()
            .any(|v| a.strip_prefix(v).is_some_and(|r| r.starts_with('=')))
        {
            continue;
        }
        out.push(a.clone());
    }
    out.extend(add.map(str::to_owned));
    out
}

/// How long a thread sleeps (its card's right-click menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snooze {
    Hour,
    ThreeHours,
    /// 9:00 the next day.
    Tomorrow,
    /// 9:00 next Monday.
    NextWeek,
}

/// Snoozed threads wake at this local time of day.
const WAKE_HOUR: u32 = 9;

impl Snooze {
    pub const ALL: [Self; 4] = [Self::Hour, Self::ThreeHours, Self::Tomorrow, Self::NextWeek];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hour => "Snooze for 1 hour",
            Self::ThreeHours => "Snooze for 3 hours",
            Self::Tomorrow => "Snooze until tomorrow",
            Self::NextWeek => "Snooze until next week",
        }
    }

    /// When it wakes, from `now`: an hourly snooze is elapsed time (right
    /// across a daylight-saving change); tomorrow and next week are the
    /// wall clock's 9:00 in `now`'s zone.
    pub fn until<Tz: TimeZone>(self, now: DateTime<Tz>) -> DateTime<Tz> {
        let morning = |days: u64| {
            let at: NaiveDateTime = (now.date_naive() + chrono::Days::new(days))
                .and_time(NaiveTime::from_hms_opt(WAKE_HOUR, 0, 0).unwrap_or_default());
            // A 9:00 skipped by a clock change: an hour later.
            now.timezone()
                .from_local_datetime(&at)
                .earliest()
                .or_else(|| {
                    now.timezone()
                        .from_local_datetime(&(at + TimeDelta::hours(1)))
                        .earliest()
                })
                .unwrap_or_else(|| now.clone() + TimeDelta::days(days as i64))
        };
        match self {
            Self::Hour => now + TimeDelta::hours(1),
            Self::ThreeHours => now + TimeDelta::hours(3),
            Self::Tomorrow => morning(1),
            Self::NextWeek => morning(7 - u64::from(now.weekday().num_days_from_monday())),
        }
    }

    /// [`Self::until`] from now, in ms since the epoch.
    pub fn until_ms(self) -> u64 {
        self.until(chrono::Local::now()).timestamp_millis().max(0) as u64
    }
}

/// When a snoozed thread wakes, for its card: "14:05" today, else
/// "Tue 9:00".
pub fn wake_label(until_ms: u64, now_ms: u64) -> String {
    let local = |ms: u64| {
        chrono::Local
            .timestamp_millis_opt(ms as i64)
            .single()
            .map(|t| t.naive_local())
    };
    match (local(until_ms), local(now_ms)) {
        (Some(at), Some(now)) if at.date() == now.date() => at.format("%-H:%M").to_string(),
        (Some(at), Some(_)) => at.format("%a %-H:%M").to_string(),
        _ => String::new(),
    }
}

/// A thread's title: the agent's own title, else its first prompt, else
/// "<Agent> session".
pub fn thread_title(own: Option<String>, prompt: Option<String>, agent_name: &str) -> String {
    own.or(prompt)
        .unwrap_or_else(|| format!("{agent_name} session"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentStatus::*;

    const H: u64 = 60 * 60 * 1000;
    const NOW: u64 = 1_000 * H;

    /// A status on a connected host.
    fn st(
        s: AgentStatus,
        exited: bool,
        code: Option<i32>,
        unread: Option<AgentStatus>,
    ) -> ThreadStatus {
        ThreadStatus::of(s, exited, code, unread, true)
    }

    fn facts(status: ThreadStatus, ago: u64) -> ThreadFacts {
        ThreadFacts {
            status,
            last: NOW - ago,
            pin: None,
            shelved: None,
            merged: false,
            selected: false,
            snoozed: false,
            archived: None,
            ask: false,
            quiet_since: NOW - ago,
        }
    }

    #[test]
    fn an_ask_settles_soon_after_it_goes_quiet_and_is_never_finished() {
        let m = 60 * 1000;
        let ask = |status, quiet: u64| ThreadFacts {
            ask: true,
            quiet_since: NOW - quiet,
            ..facts(status, m)
        };
        // Quiet for a minute: still listed; past the window: Settled,
        // where a Task stays for 48 h.
        assert_eq!(group_of(&ask(ThreadStatus::Idle, m), NOW), Group::Threads);
        assert_eq!(
            group_of(&ask(ThreadStatus::Idle, ASK_SETTLE_MS), NOW),
            Group::Settled
        );
        let task = ThreadFacts {
            quiet_since: NOW - ASK_SETTLE_MS,
            ..facts(ThreadStatus::Idle, ASK_SETTLE_MS)
        };
        assert_eq!(group_of(&task, NOW), Group::Threads);
        // Working, waiting or selected: listed however long quiet.
        assert_eq!(
            group_of(&ask(ThreadStatus::Working, 10 * H), NOW),
            Group::Threads
        );
        assert_eq!(
            group_of(&ask(ThreadStatus::NeedsInput, 10 * H), NOW),
            Group::Threads
        );
        let selected = ThreadFacts {
            selected: true,
            ..ask(ThreadStatus::Idle, 10 * H)
        };
        assert_eq!(group_of(&selected, NOW), Group::Threads);
        // A pin keeps it; a snooze still wins.
        let pinned = ThreadFacts {
            pin: Some(0),
            ..ask(ThreadStatus::Idle, 10 * H)
        };
        assert_eq!(group_of(&pinned, NOW), Group::Pinned);
        let snoozed = ThreadFacts {
            snoozed: true,
            ..pinned
        };
        assert_eq!(group_of(&snoozed, NOW), Group::Snoozed);
        // Done and unread: Finished for a Task, Idle for an Ask.
        let done = st(Done, false, None, Some(Done));
        assert_eq!(done.of_kind(ThreadKind::Task), ThreadStatus::Finished);
        assert_eq!(done.of_kind(ThreadKind::Ask), ThreadStatus::Idle);
        assert_eq!(
            ThreadStatus::NeedsInput.of_kind(ThreadKind::Ask),
            ThreadStatus::NeedsInput
        );
    }
    #[test]
    fn ask_args_make_the_agent_read_only() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(ask_args("claude", &[]), v(&["--permission-mode", "plan"]));
        // Loosening flags go; the rest stay in order.
        assert_eq!(
            ask_args(
                "/usr/local/bin/claude",
                &v(&[
                    "--model",
                    "opus",
                    "--dangerously-skip-permissions",
                    "--permission-mode",
                    "acceptEdits",
                    "--permission-mode=auto",
                ])
            ),
            v(&["--model", "opus", "--permission-mode", "plan"])
        );
        assert_eq!(
            ask_args(
                "codex",
                &v(&[
                    "--full-auto",
                    "-s",
                    "workspace-write",
                    "--sandbox=danger-full-access",
                    "-m",
                    "o3"
                ])
            ),
            v(&["-m", "o3", "--sandbox", "read-only"])
        );
        assert_eq!(
            ask_args("codex", &v(&["--yolo"])),
            v(&["--sandbox", "read-only"])
        );
        // A wrapper's flags are its own.
        assert_eq!(
            ask_args(
                "npx",
                &v(&["claude-code", "--dangerously-skip-permissions"])
            ),
            v(&["claude-code", "--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn a_thread_kind_reads_and_writes_camel_case() {
        assert_eq!(ThreadKind::default(), ThreadKind::Task);
        assert_eq!(serde_json::to_string(&ThreadKind::Ask).unwrap(), "\"ask\"");
        assert_eq!(
            serde_json::from_str::<ThreadKind>("\"task\"").unwrap(),
            ThreadKind::Task
        );
    }

    #[test]
    fn snoozed_and_archived_threads_leave_the_list_whatever_their_state() {
        let mut f = facts(ThreadStatus::NeedsInput, 0);
        f.snoozed = true;
        f.pin = Some(0);
        f.selected = true;
        assert_eq!(group_of(&f, NOW), Group::Snoozed);
        // Archived wins over everything, a snooze included.
        let archived = ThreadFacts {
            archived: Some(NOW),
            ..f
        };
        assert_eq!(group_of(&archived, NOW), Group::Archived);
        let g = group(vec![f, archived, facts(ThreadStatus::Idle, 0)], |f| *f, NOW);
        assert_eq!(
            (g.snoozed.len(), g.archived.len(), g.threads.len()),
            (1, 1, 1)
        );
        assert_eq!((g.listed(), g.len()), (1, 3));
    }

    #[test]
    fn archived_threads_list_newest_archived_first() {
        let at = |t: u64, last: u64| ThreadFacts {
            archived: Some(NOW - t),
            ..facts(ThreadStatus::Idle, last)
        };
        let g = group(
            vec![("old", at(5 * H, 0)), ("new", at(H, 9 * H))],
            |t| t.1,
            NOW,
        );
        let names: Vec<_> = g.archived.iter().map(|t| t.0).collect();
        assert_eq!(names, ["new", "old"]);
    }
    #[test]
    fn snoozes_wake_later_today_tomorrow_morning_or_next_monday() {
        use chrono::FixedOffset;
        let zone = FixedOffset::east_opt(2 * 3600).unwrap();
        let at = |d: u32, h: u32, m: u32| {
            zone.with_ymd_and_hms(2026, 12, d, h, m, 0)
                .single()
                .unwrap()
        };
        // Saturday 19 December 2026, 23:30.
        let now = at(19, 23, 30);
        assert_eq!(Snooze::Hour.until(now), at(20, 0, 30));
        assert_eq!(Snooze::ThreeHours.until(now), at(20, 2, 30));
        assert_eq!(Snooze::Tomorrow.until(now), at(20, 9, 0));
        assert_eq!(Snooze::NextWeek.until(now), at(21, 9, 0), "Monday");
        // On a Monday, next week is the Monday after.
        assert_eq!(Snooze::NextWeek.until(at(21, 8, 0)), at(28, 9, 0));
    }

    #[test]
    fn an_hourly_snooze_is_elapsed_time() {
        // Whatever the zone does to the wall clock, an hour is 3,600 s.
        let now = chrono::Local::now();
        assert_eq!((Snooze::Hour.until(now) - now).num_seconds(), 3600);
        assert_eq!(
            (Snooze::ThreeHours.until(now) - now).num_seconds(),
            3 * 3600
        );
    }

    #[test]
    fn a_snooze_belongs_to_one_run_of_a_pane() {
        // The same pane id after a daemon restart is another thread.
        assert_ne!(
            thread_key("h", PaneId(7), 1_000),
            thread_key("h", PaneId(7), 2_000)
        );
        assert_eq!(thread_key("h", PaneId(7), 1_000), "h\u{0}7\u{0}1000");
    }

    #[test]
    fn a_thread_is_an_agent_pane_one_with_a_prompt_or_an_agent_status() {
        assert!(is_thread(Some("claude"), None, Unknown, false));
        assert!(is_thread(None, Some("Fix the build"), Unknown, false));
        assert!(!is_thread(None, None, Unknown, false));
        // A hooked agent started in a shell, its prompt not seen by this
        // app session: what it reports still marks it.
        assert!(is_thread(None, None, NeedsInput, false));
        assert!(is_thread(None, None, Done, false));
        // A shell's OSC 133 marks report running / idle: not a thread.
        assert!(!is_thread(None, None, Running, false));
        assert!(!is_thread(None, None, Idle, false));
        // Gone: only a known agent stays listed.
        assert!(!is_thread(None, None, NeedsInput, true));
        assert!(is_thread(Some("codex"), None, Done, true));
    }

    #[test]
    fn a_disconnected_host_shows_offline_not_its_stale_status() {
        assert_eq!(
            ThreadStatus::of(Running, false, None, None, false),
            ThreadStatus::Offline
        );
        assert_eq!(
            ThreadStatus::of(NeedsInput, false, None, Some(NeedsInput), false),
            ThreadStatus::Offline
        );
        assert!(!ThreadStatus::Offline.is_live());
        assert!(!ThreadStatus::Offline.wants_attention());
        assert_eq!(ThreadStatus::Offline.label(), "Disconnected");
        // Not kept listed by a stale status: recency decides.
        assert_eq!(
            group_of(&facts(ThreadStatus::Offline, 72 * H), NOW),
            Group::Settled
        );
        assert_eq!(
            group_of(&facts(ThreadStatus::Offline, H), NOW),
            Group::Threads
        );
    }

    #[test]
    fn statuses_come_from_the_pane_and_its_unread_badge() {
        assert_eq!(st(NeedsInput, false, None, None), ThreadStatus::NeedsInput);
        assert_eq!(st(Running, false, None, None), ThreadStatus::Working);
        // Done is only news while its worktree is unread.
        assert_eq!(st(Done, false, None, Some(Done)), ThreadStatus::Finished);
        assert_eq!(st(Done, false, None, None), ThreadStatus::Idle);
        assert_eq!(st(Idle, false, None, None), ThreadStatus::Idle);
        assert_eq!(st(Unknown, false, None, None), ThreadStatus::Idle);
        // Exit wins over the last status.
        assert_eq!(st(Running, true, Some(1), None), ThreadStatus::Failed);
        assert_eq!(st(Running, true, Some(0), None), ThreadStatus::Idle);
        assert_eq!(st(Running, true, None, None), ThreadStatus::Idle);
    }

    #[test]
    fn attention_comes_first_in_the_status_order() {
        let mut v = [
            ThreadStatus::Idle,
            ThreadStatus::Offline,
            ThreadStatus::Working,
            ThreadStatus::Finished,
            ThreadStatus::NeedsInput,
            ThreadStatus::Failed,
        ];
        v.sort();
        assert_eq!(
            v,
            [
                ThreadStatus::NeedsInput,
                ThreadStatus::Failed,
                ThreadStatus::Working,
                ThreadStatus::Finished,
                ThreadStatus::Offline,
                ThreadStatus::Idle,
            ]
        );
        assert!(ThreadStatus::Finished.wants_attention());
        assert!(!ThreadStatus::Working.wants_attention());
        assert!(!ThreadStatus::Idle.is_live());
    }

    #[test]
    fn groups_follow_pins_recency_merges_and_shelving() {
        let idle_old = facts(ThreadStatus::Idle, 72 * H);
        let idle_new = facts(ThreadStatus::Idle, 2 * H);
        let working_old = facts(ThreadStatus::Working, 500 * H);
        assert_eq!(group_of(&idle_old, NOW), Group::Settled);
        assert_eq!(group_of(&idle_new, NOW), Group::Threads);
        assert_eq!(group_of(&working_old, NOW), Group::Threads);
        // The window's edge: 48 h ago is settled.
        assert_eq!(
            group_of(&facts(ThreadStatus::Idle, 48 * H), NOW),
            Group::Settled
        );
        // Finished or failed long ago: settled with the rest (news doesn't
        // move a thread; its glyph shows it).
        assert_eq!(
            group_of(&facts(ThreadStatus::Finished, 72 * H), NOW),
            Group::Settled
        );
        // Pinned never settles.
        let pinned_old = ThreadFacts {
            pin: Some(3),
            ..idle_old
        };
        assert_eq!(group_of(&pinned_old, NOW), Group::Pinned);
        // The selection stays listed.
        let selected_old = ThreadFacts {
            selected: true,
            ..idle_old
        };
        assert_eq!(group_of(&selected_old, NOW), Group::Threads);
        // Shelved or merged: settled at once, even unread or failed, but
        // not while it works or waits; a pin keeps it.
        for put_away in [
            ThreadFacts {
                shelved: Some(Shelved::ProjectHidden),
                ..idle_new
            },
            ThreadFacts {
                merged: true,
                ..idle_new
            },
        ] {
            assert_eq!(group_of(&put_away, NOW), Group::Settled);
            for (status, group) in [
                (ThreadStatus::Finished, Group::Settled),
                (ThreadStatus::Failed, Group::Settled),
                (ThreadStatus::NeedsInput, Group::Threads),
                (ThreadStatus::Working, Group::Threads),
            ] {
                let f = ThreadFacts { status, ..put_away };
                assert_eq!(group_of(&f, NOW), group, "{status:?}");
            }
            let pinned = ThreadFacts {
                pin: Some(0),
                ..put_away
            };
            assert_eq!(group_of(&pinned, NOW), Group::Pinned);
            let selected = ThreadFacts {
                selected: true,
                ..put_away
            };
            assert_eq!(group_of(&selected, NOW), Group::Threads);
        }
    }
    #[test]
    fn a_settled_thread_knows_why() {
        let m = 60 * 1000;
        let recent = facts(ThreadStatus::Idle, 20 * m);
        assert_eq!(settle_reason(&recent, NOW), None);
        let with = |f: ThreadFacts| settle_reason(&f, NOW);
        assert_eq!(
            with(ThreadFacts {
                merged: true,
                ..recent
            }),
            Some(SettleReason::Merged)
        );
        assert_eq!(
            with(ThreadFacts {
                shelved: Some(Shelved::WorktreeArchived),
                ..recent
            }),
            Some(SettleReason::WorktreeArchived)
        );
        assert_eq!(
            with(ThreadFacts {
                shelved: Some(Shelved::ProjectHidden),
                ..recent
            }),
            Some(SettleReason::ProjectHidden)
        );
        // A 20-minute-old Ask, quiet past its window: answered.
        assert_eq!(
            with(ThreadFacts {
                ask: true,
                quiet_since: NOW - ASK_SETTLE_MS,
                ..recent
            }),
            Some(SettleReason::Answered)
        );
        assert_eq!(
            with(facts(ThreadStatus::Idle, 48 * H)),
            Some(SettleReason::Quiet)
        );
        // Working or waiting: never, whatever else.
        assert_eq!(
            with(ThreadFacts {
                merged: true,
                ..facts(ThreadStatus::Working, 100 * H)
            }),
            None
        );
    }

    #[test]
    fn every_group_is_a_section_with_a_heading() {
        let g = group(
            vec![
                facts(ThreadStatus::Idle, H),
                facts(ThreadStatus::Idle, 100 * H),
            ],
            |f| *f,
            NOW,
        );
        assert_eq!(g.of(Group::Threads).len(), 1);
        assert_eq!(g.of(Group::Settled).len(), 1);
        assert!(g.of(Group::Archived).is_empty());
        let labels: Vec<_> = Group::ALL.iter().map(|g| g.label()).collect();
        assert_eq!(
            labels,
            ["Pinned", "Active", "Settled", "Snoozed", "Archived"]
        );
        let open: Vec<_> = Group::ALL.iter().map(|g| g.starts_open()).collect();
        assert_eq!(open, [true, true, false, false, false]);
        for g in Group::ALL {
            assert!(!g.about().is_empty());
        }
    }

    #[test]
    fn threads_sort_by_interaction_and_pins_by_the_users_order() {
        let pin = |i, f: ThreadFacts| ThreadFacts { pin: Some(i), ..f };
        let threads = vec![
            ("idle-2h", facts(ThreadStatus::Idle, 2 * H)),
            ("working-5h", facts(ThreadStatus::Working, 5 * H)),
            ("settled-100h", facts(ThreadStatus::Idle, 100 * H)),
            ("waiting-9h", facts(ThreadStatus::NeedsInput, 9 * H)),
            ("idle-1h", facts(ThreadStatus::Idle, H)),
            ("working-1h", facts(ThreadStatus::Working, H)),
            ("settled-60h", facts(ThreadStatus::Idle, 60 * H)),
            ("pin-b", pin(1, facts(ThreadStatus::Working, 300 * H))),
            ("pin-a", pin(0, facts(ThreadStatus::Idle, 300 * H))),
            ("finished-30h", facts(ThreadStatus::Finished, 30 * H)),
        ];
        let g = group(threads, |t| t.1, NOW);
        fn names(v: &[(&'static str, ThreadFacts)]) -> Vec<&'static str> {
            v.iter().map(|t| t.0).collect()
        }
        assert_eq!(names(&g.pinned), ["pin-a", "pin-b"]);
        // Newest interaction first; status plays no part.
        assert_eq!(
            names(&g.threads),
            [
                "idle-1h",
                "working-1h",
                "idle-2h",
                "working-5h",
                "waiting-9h",
                "finished-30h",
            ]
        );
        assert_eq!(names(&g.settled), ["settled-60h", "settled-100h"]);
        assert_eq!(g.len(), 10);
        assert!(!g.is_empty());
        assert!(group(Vec::<(&str, ThreadFacts)>::new(), |t| t.1, NOW).is_empty());
    }

    #[test]
    fn what_an_agent_does_never_reorders_the_threads() {
        // Three threads; each in turn works, waits, finishes, fails: the
        // order stays the one their interactions give.
        let base = [
            ("a", facts(ThreadStatus::Idle, H)),
            ("b", facts(ThreadStatus::Idle, 2 * H)),
            ("c", facts(ThreadStatus::Idle, 3 * H)),
        ];
        let order = |v: &[(&'static str, ThreadFacts)]| -> Vec<&'static str> {
            group(v.to_vec(), |t| t.1, NOW)
                .threads
                .iter()
                .map(|t| t.0)
                .collect()
        };
        for i in 0..base.len() {
            for status in [
                ThreadStatus::Working,
                ThreadStatus::NeedsInput,
                ThreadStatus::Finished,
                ThreadStatus::Failed,
                ThreadStatus::Offline,
            ] {
                let mut v = base.to_vec();
                v[i].1.status = status;
                // Its status changed just now: no matter.
                v[i].1.quiet_since = NOW;
                assert_eq!(order(&v), ["a", "b", "c"], "{} {status:?}", v[i].0);
            }
        }
        // A prompt to c moves it to the top.
        let mut v = base.to_vec();
        v[2].1.last = NOW;
        assert_eq!(order(&v), ["c", "a", "b"]);
    }

    #[test]
    fn pins_move_in_front_of_another_or_to_the_end() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let order = v(&["a", "b", "c", "d"]);
        assert_eq!(move_pin(&order, "d", Some("a")), v(&["d", "a", "b", "c"]));
        assert_eq!(move_pin(&order, "a", Some("c")), v(&["b", "a", "c", "d"]));
        assert_eq!(move_pin(&order, "a", None), v(&["b", "c", "d", "a"]));
        assert_eq!(move_pin(&order, "b", Some("b")), order);
        // A new pin goes to the end, or where it was dropped.
        assert_eq!(move_pin(&order, "e", None), v(&["a", "b", "c", "d", "e"]));
        assert_eq!(
            move_pin(&order, "e", Some("b")),
            v(&["a", "e", "b", "c", "d"])
        );
        // An unknown target: the end.
        assert_eq!(move_pin(&order, "a", Some("z")), v(&["b", "c", "d", "a"]));
    }

    #[test]
    fn move_up_and_down_step_over_the_shown_pins() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // x and y are pinned in another project (filtered out).
        let order = v(&["a", "x", "b", "y", "c"]);
        let shown = v(&["a", "b", "c"]);
        // Up: in front of the one above.
        assert_eq!(pin_target(&order, &shown, 1, -1), Some(Some("a".into())));
        assert_eq!(pin_target(&order, &shown, 0, -1), None);
        // Down: after the one below (in front of what follows it).
        assert_eq!(pin_target(&order, &shown, 0, 1), Some(Some("y".into())));
        assert_eq!(pin_target(&order, &shown, 1, 1), Some(None));
        assert_eq!(pin_target(&order, &shown, 2, 1), None);
        let moved = move_pin(&order, "a", Some("y"));
        assert_eq!(moved, v(&["x", "b", "a", "y", "c"]));
    }

    #[test]
    fn a_line_is_submitted_by_return() {
        assert!(submits(b"fix the build\r"));
        assert!(submits(b"\r"));
        assert!(!submits(b"fix the"));
        assert!(!submits(b"\x1b[A"));
        // ⇧↩ is a newline in the prompt.
        assert!(!submits(b"\x1b\r"));
        // A multi-line paste isn't sent; ↩ after it is.
        assert!(!submits(b"\x1b[200~one\rtwo\x1b[201~"));
        assert!(submits(b"\x1b[200~one\x1b[201~\r"));
        // Without bracketed paste, its CRs do submit.
        assert!(submits(b"one\rtwo"));
    }
    #[test]
    fn ties_keep_the_input_order() {
        let f = facts(ThreadStatus::Working, H);
        let g = group(vec![("b", f), ("a", f), ("c", f)], |t| t.1, NOW);
        let names: Vec<_> = g.threads.iter().map(|t| t.0).collect();
        assert_eq!(names, ["b", "a", "c"]);
    }
    #[test]
    fn titles_fall_back_to_the_prompt_then_the_agent() {
        assert_eq!(
            thread_title(Some("Fix CI".into()), Some("p".into()), "Claude"),
            "Fix CI"
        );
        assert_eq!(thread_title(None, Some("p".into()), "Claude"), "p");
        assert_eq!(thread_title(None, None, "Codex"), "Codex session");
    }
}
