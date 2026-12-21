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
//! - **Pinned**: the threads of pinned projects (the working set's pins),
//!   whatever their state; pins never settle.
//! - **Active**: a thread that needs input, failed, is working, finished
//!   unseen, holds the selection, or was touched within
//!   [`RECENT_WINDOW_MS`].
//! - **Snoozed**: threads the user snoozed (right-click a card), until
//!   their time comes ([`Snooze`]); whatever their state or pin. Collapsed
//!   by default.
//! - **Settled**: the rest, and every quiet thread of a hidden project or
//!   an archived worktree. Collapsed by default.
//!
//! Pinned and Active sort by [`ThreadStatus`] (attention first), then the
//! newest activity; Settled by activity alone. Ties keep the input order.
//!
//! A thread is a **Task** (work: its own worktree, branch and PR) unless
//! the user made it an **Ask** ([`ThreadKind`]): a question about a
//! project, run read-only in its main checkout ([`ask_args`]). The kind is
//! the app's own (prefs, by [`thread_key`]), never inferred from where a
//! thread runs. An Ask is never [`ThreadStatus::Finished`] and settles
//! [`ASK_SETTLE_MS`] after it goes quiet, even in a pinned project.
//! (Promoting an Ask to a Task with a worktree of its own, as `civet
//! handoff` does, is to come: next to "Mark as Task" in its menu.)

use chrono::{DateTime, Datelike as _, NaiveDateTime, NaiveTime, TimeDelta, TimeZone};
use civet_proto::{AgentStatus, PaneId};
use serde::{Deserialize, Serialize};

pub use super::working_set::RECENT_WINDOW_MS;

/// How long a quiet Ask stays in Active: long enough to read the answer,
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
    /// Exited with a non-zero code.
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
    /// The newest activity (ms): the session's start or its worktree's
    /// last interaction stamp.
    pub last: u64,
    /// Its project is pinned.
    pub pinned: bool,
    /// Its project is hidden or its worktree archived.
    pub shelved: bool,
    /// It is the thread the user is in: the focused pane of the selected
    /// worktree, or (another tab focused there) its last focused thread.
    pub selected: bool,
    /// Snoozed, and its time hasn't come.
    pub snoozed: bool,
    /// An Ask: it settles [`ASK_SETTLE_MS`] after it goes quiet.
    pub ask: bool,
}

/// Where a thread goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Pinned,
    Active,
    Snoozed,
    Settled,
}

/// The group of a thread at `now`.
pub fn group_of(f: &ThreadFacts, now: u64) -> Group {
    if f.snoozed {
        return Group::Snoozed;
    }
    // A quiet Ask is done with: settled, pin or not.
    if f.ask && !f.status.is_live() && !f.selected && now.saturating_sub(f.last) >= ASK_SETTLE_MS {
        return Group::Settled;
    }
    if f.pinned && !f.shelved {
        return Group::Pinned;
    }
    if f.status.is_live() || f.selected {
        return Group::Active;
    }
    if !f.shelved && now.saturating_sub(f.last) < RECENT_WINDOW_MS {
        Group::Active
    } else {
        Group::Settled
    }
}

/// The threads split into groups, each in display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Groups<T> {
    pub pinned: Vec<T>,
    pub active: Vec<T>,
    pub snoozed: Vec<T>,
    pub settled: Vec<T>,
}

impl<T> Default for Groups<T> {
    fn default() -> Self {
        Self {
            pinned: Vec::new(),
            active: Vec::new(),
            snoozed: Vec::new(),
            settled: Vec::new(),
        }
    }
}

impl<T> Groups<T> {
    pub fn len(&self) -> usize {
        self.pinned.len() + self.active.len() + self.snoozed.len() + self.settled.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Groups and sorts `threads` (see the module docs).
pub fn group<T>(threads: Vec<T>, facts: impl Fn(&T) -> ThreadFacts, now: u64) -> Groups<T> {
    let mut g = Groups::default();
    for t in threads {
        match group_of(&facts(&t), now) {
            Group::Pinned => g.pinned.push(t),
            Group::Active => g.active.push(t),
            Group::Snoozed => g.snoozed.push(t),
            Group::Settled => g.settled.push(t),
        }
    }
    // Stable sorts: ties keep the input order.
    let by_status = |a: &T, b: &T| {
        let (a, b) = (facts(a), facts(b));
        a.status.cmp(&b.status).then(b.last.cmp(&a.last))
    };
    g.pinned.sort_by(by_status);
    g.active.sort_by(by_status);
    g.snoozed.sort_by(by_status);
    g.settled.sort_by_key(|t| std::cmp::Reverse(facts(t).last));
    g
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
            pinned: false,
            shelved: false,
            selected: false,
            snoozed: false,
            ask: false,
        }
    }

    #[test]
    fn an_ask_settles_soon_after_it_goes_quiet_and_is_never_finished() {
        let ask = |status, ago| ThreadFacts {
            ask: true,
            ..facts(status, ago)
        };
        let m = 60 * 1000;
        // Quiet for a minute: still Active; past the window: Settled,
        // where a Task stays Active for 48 h.
        assert_eq!(group_of(&ask(ThreadStatus::Idle, m), NOW), Group::Active);
        assert_eq!(
            group_of(&ask(ThreadStatus::Idle, ASK_SETTLE_MS), NOW),
            Group::Settled
        );
        assert_eq!(
            group_of(&facts(ThreadStatus::Idle, ASK_SETTLE_MS), NOW),
            Group::Active
        );
        // Working, waiting or selected: Active however old.
        assert_eq!(
            group_of(&ask(ThreadStatus::Working, 10 * H), NOW),
            Group::Active
        );
        assert_eq!(
            group_of(&ask(ThreadStatus::NeedsInput, 10 * H), NOW),
            Group::Active
        );
        let selected = ThreadFacts {
            selected: true,
            ..ask(ThreadStatus::Idle, 10 * H)
        };
        assert_eq!(group_of(&selected, NOW), Group::Active);
        // A pin doesn't keep a quiet Ask; a snooze still wins.
        let pinned = ThreadFacts {
            pinned: true,
            ..ask(ThreadStatus::Idle, 10 * H)
        };
        assert_eq!(group_of(&pinned, NOW), Group::Settled);
        let pinned_new = ThreadFacts {
            pinned: true,
            ..ask(ThreadStatus::Idle, m)
        };
        assert_eq!(group_of(&pinned_new, NOW), Group::Pinned);
        let snoozed = ThreadFacts {
            snoozed: true,
            ..ask(ThreadStatus::Idle, 10 * H)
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
    fn a_snoozed_thread_waits_in_its_own_group_whatever_its_state() {
        let mut f = facts(ThreadStatus::NeedsInput, 0);
        f.snoozed = true;
        f.pinned = true;
        f.selected = true;
        assert_eq!(group_of(&f, NOW), Group::Snoozed);
        let g = group(vec![f, facts(ThreadStatus::Idle, 0)], |f| *f, NOW);
        assert_eq!((g.snoozed.len(), g.active.len(), g.len()), (1, 1, 2));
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
        // Not kept active by a stale status: recency decides.
        assert_eq!(
            group_of(&facts(ThreadStatus::Offline, 72 * H), NOW),
            Group::Settled
        );
        assert_eq!(
            group_of(&facts(ThreadStatus::Offline, H), NOW),
            Group::Active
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
    fn groups_follow_pins_status_recency_and_shelving() {
        let idle_old = facts(ThreadStatus::Idle, 72 * H);
        let idle_new = facts(ThreadStatus::Idle, 2 * H);
        let working_old = facts(ThreadStatus::Working, 500 * H);
        assert_eq!(group_of(&idle_old, NOW), Group::Settled);
        assert_eq!(group_of(&idle_new, NOW), Group::Active);
        assert_eq!(group_of(&working_old, NOW), Group::Active);
        // The window's edge: 48 h ago is settled.
        assert_eq!(
            group_of(&facts(ThreadStatus::Idle, 48 * H), NOW),
            Group::Settled
        );
        // Pinned never settles.
        let pinned_old = ThreadFacts {
            pinned: true,
            ..idle_old
        };
        assert_eq!(group_of(&pinned_old, NOW), Group::Pinned);
        // The selection stays active.
        let selected_old = ThreadFacts {
            selected: true,
            ..idle_old
        };
        assert_eq!(group_of(&selected_old, NOW), Group::Active);
        // Shelved: settled when quiet even if recent, active when live;
        // shelving beats the pin.
        let shelved = ThreadFacts {
            shelved: true,
            pinned: true,
            ..idle_new
        };
        assert_eq!(group_of(&shelved, NOW), Group::Settled);
        let shelved_waiting = ThreadFacts {
            status: ThreadStatus::NeedsInput,
            ..shelved
        };
        assert_eq!(group_of(&shelved_waiting, NOW), Group::Active);
    }

    #[test]
    fn grouping_sorts_by_status_then_recency_and_settled_by_recency() {
        let pin = |f: ThreadFacts| ThreadFacts { pinned: true, ..f };
        let threads = vec![
            ("idle-2h", facts(ThreadStatus::Idle, 2 * H)),
            ("working-5h", facts(ThreadStatus::Working, 5 * H)),
            ("settled-100h", facts(ThreadStatus::Idle, 100 * H)),
            ("waiting-9h", facts(ThreadStatus::NeedsInput, 9 * H)),
            ("idle-1h", facts(ThreadStatus::Idle, H)),
            ("working-1h", facts(ThreadStatus::Working, H)),
            ("settled-60h", facts(ThreadStatus::Idle, 60 * H)),
            ("pin-idle", pin(facts(ThreadStatus::Idle, 300 * H))),
            ("pin-working", pin(facts(ThreadStatus::Working, 300 * H))),
            ("finished-30h", facts(ThreadStatus::Finished, 30 * H)),
        ];
        let g = group(threads, |t| t.1, NOW);
        fn names(v: &[(&'static str, ThreadFacts)]) -> Vec<&'static str> {
            v.iter().map(|t| t.0).collect()
        }
        assert_eq!(names(&g.pinned), ["pin-working", "pin-idle"]);
        assert_eq!(
            names(&g.active),
            [
                "waiting-9h",
                "working-1h",
                "working-5h",
                "finished-30h",
                "idle-1h",
                "idle-2h",
            ]
        );
        assert_eq!(names(&g.settled), ["settled-60h", "settled-100h"]);
        assert_eq!(g.len(), 10);
        assert!(!g.is_empty());
        assert!(group(Vec::<(&str, ThreadFacts)>::new(), |t| t.1, NOW).is_empty());
    }

    #[test]
    fn ties_keep_the_input_order() {
        let f = facts(ThreadStatus::Working, H);
        let g = group(vec![("b", f), ("a", f), ("c", f)], |t| t.1, NOW);
        let names: Vec<_> = g.active.iter().map(|t| t.0).collect();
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
