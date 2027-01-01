//! [`Prefs`]: state/prefs.ts as an entity. [`PrefValues`] is the TS `Prefs`
//! object (same JSON field names, so the imported `civet.prefs.v1` reads
//! as is), kept in `<state>/desktop/prefs.json`.
//!
//! - Load merges the file over [`PrefValues::default`] field by field (the
//!   TS `{...DEFAULT_PREFS, ...JSON.parse(raw)}`): a field that doesn't
//!   parse keeps its default (an unknown `rightTab` falls back to `branch`),
//!   unknown fields are kept and written back.
//! - [`Prefs::update`] is `setPrefs(patch)`: it emits [`PrefsChanged`] (the
//!   `onPrefsChange` listeners) and saves [`SAVE_DELAY`] later (at once on
//!   quit). [`Prefs::reset`] is `resetPrefs()` (keeps saved data and layout).
//!
//! Read: `prefs.read(cx).get().agent_command`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Task};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::logic::servers::{LiveServers, ServerConfig, ServerPane};
use crate::logic::threads::ThreadKind;
use crate::logic::worktree_view::ClearedLabel;

/// The prefs file in the desktop dir.
pub const PREFS_FILE: &str = "prefs.json";

/// How long after the last change prefs.json is written.
pub const SAVE_DELAY: Duration = Duration::from_millis(250);

/// Primary worktree label: the agent's task title or the branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorktreeLabel {
    #[default]
    Task,
    Branch,
}

/// Which sidebar worktrees list their tabs underneath.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SidebarTabs {
    #[default]
    Selected,
    All,
    None,
}

/// An on-create step. `Agent` is a Claude step (the name predates Codex).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepKind {
    Agent,
    Codex,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateStep {
    pub kind: StepKind,
    pub cmd: String,
}

/// A project on a host (`last_thread_project`, `thread_filter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadProject {
    pub host_id: String,
    pub repo: String,
}

/// Local echo prediction: `Auto` = mosh-style on slow links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Prediction {
    #[default]
    Auto,
    Off,
}

/// The right panel's tabs (Activity is gone: a saved pick of it falls back).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RightTab {
    Files,
    Changes,
    #[default]
    Branch,
    Ports,
}

/// A forward restored whenever its host connects: remote port →
/// `localhost:local`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedForward {
    pub remote: u16,
    pub local: u16,
}

/// Agent CLIs with their own tab command (⌥C / ⌥X) and step kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
        }
    }
}

/// The agent an on-create step runs, None for a terminal step (`stepAgent`).
pub fn step_agent(kind: StepKind) -> Option<AgentKind> {
    match kind {
        StepKind::Agent => Some(AgentKind::Claude),
        StepKind::Codex => Some(AgentKind::Codex),
        StepKind::Terminal => None,
    }
}

pub const SIDEBAR_MIN_WIDTH: f64 = 200.;
pub const SIDEBAR_MAX_WIDTH: f64 = 480.;
pub const RIGHT_PANEL_MIN_WIDTH: f64 = 280.;
pub const RIGHT_PANEL_MAX_WIDTH: f64 = 800.;

/// The TS `Prefs` (field docs there). `Record<string, true>` maps hold
/// `true` for every key present.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefValues {
    pub worktree_label: WorktreeLabel,
    pub sidebar_tabs: SidebarTabs,
    pub recent_count: u32,
    pub agent_command: String,
    pub codex_command: String,
    pub confirm_close_running: bool,
    /// Saved on-create steps per `wtKey(host, repo)`.
    pub create_steps: BTreeMap<String, Vec<CreateStep>>,
    pub prediction: Prediction,
    /// By `wsKey(host, worktree)`.
    pub archived_worktrees: BTreeMap<String, bool>,
    /// By `wsKey(host, worktree)`.
    pub cleared_labels: BTreeMap<String, ClearedLabel>,
    pub host_order: Vec<String>,
    pub repo_order: BTreeMap<String, Vec<String>>,
    pub collapsed_hosts: BTreeMap<String, bool>,
    /// By `wtKey(host, repo)`.
    pub collapsed_repos: BTreeMap<String, bool>,
    /// Projects the user opened by hand, by `wtKey(host, repo)`: they stay
    /// open in Other projects, where the rest start collapsed. A project
    /// in neither map shows its section's default.
    #[serde(default)]
    pub expanded_repos: BTreeMap<String, bool>,
    /// Projects pinned to the top of their host, by `wtKey(host, repo)`.
    #[serde(default)]
    pub pinned_repos: BTreeMap<String, bool>,
    /// Projects kept out of Pinned / Recent (still under "Other
    /// projects"), by `wtKey(host, repo)`.
    #[serde(default)]
    pub hidden_repos: BTreeMap<String, bool>,
    /// Hosts whose "Other projects" group is open (closed by default).
    #[serde(default)]
    pub open_other_projects: BTreeMap<String, bool>,
    /// A project's override of which worktrees list their tabs (true: all,
    /// false: none; else `sidebar_tabs`), by `wtKey(host, repo)`.
    #[serde(default)]
    pub repo_worktree_tabs: BTreeMap<String, bool>,
    /// The last interaction (ms since the epoch) with a worktree, by
    /// `wsKey(host, worktree)`: a selection, a pane focus, typing.
    #[serde(default)]
    pub worktree_activity: BTreeMap<String, u64>,
    pub sidebar_width: f64,
    pub right_panel_width: f64,
    pub sidebar_open: Option<bool>,
    pub right_panel_open: Option<bool>,
    pub right_tab: RightTab,
    pub pinned_forwards: BTreeMap<String, Vec<PinnedForward>>,
    /// By `wsKey(host, worktree)`.
    pub expanded_dirs: BTreeMap<String, Vec<String>>,
    /// Browser tabs to reopen at launch: their URLs in tab order, by
    /// `wsKey(host, worktree)` (Civet-only; `Store::restore_browser_tabs`).
    pub browser_tabs: BTreeMap<String, Vec<String>>,
    pub show_ignored_files: bool,
    pub paste_as_file_tip_shown: bool,
    pub show_host_stats: bool,
    pub host_stats_sparkline: bool,
    pub sidebar_spend: bool,
    /// Experimental: the sidebar lists agent threads across projects
    /// (`logic::threads`) instead of hosts, projects and worktrees.
    #[serde(default)]
    pub threads_sidebar: bool,
    /// The new-thread composer's saved base branch per `wtKey(host, repo)`
    /// ("Save as default", next to `create_steps`).
    #[serde(default)]
    pub create_bases: BTreeMap<String, String>,
    /// The project the last new thread started in: the composer's default
    /// when nothing else picks one.
    #[serde(default)]
    pub last_thread_project: Option<ThreadProject>,
    /// The project the threads view is filtered to (None: all projects),
    /// kept across launches.
    #[serde(default)]
    pub thread_filter: Option<ThreadProject>,
    /// Snoozed threads (`logic::threads::thread_key`: host, pane) and
    /// when each wakes (ms since the epoch).
    #[serde(default)]
    pub snoozed_threads: BTreeMap<String, u64>,
    /// Threads the user made Asks (or back into Tasks), by
    /// `logic::threads::thread_key`; a thread not listed is a Task.
    /// Entries go with their panes (`Store::prune_thread_prefs`), as do
    /// the other per-thread maps below.
    #[serde(default)]
    pub thread_kinds: BTreeMap<String, ThreadKind>,
    /// A thread's last meaningful interaction (ms since the epoch), by
    /// `logic::threads::thread_key`: a prompt submitted, a key answering
    /// its agent's question, a restore from Archived. Viewing it, and
    /// whatever its agent does, don't count. Orders the threads view.
    #[serde(default)]
    pub thread_activity: BTreeMap<String, u64>,
    /// Pinned threads (thread keys), in the user's order.
    #[serde(default)]
    pub pinned_threads: Vec<String>,
    /// Archived threads (thread keys) and when they were archived (ms):
    /// out of the list, their sessions untouched.
    #[serde(default)]
    pub archived_threads: BTreeMap<String, u64>,
    /// Threads the user renamed: their names, by thread key.
    #[serde(default)]
    pub thread_titles: BTreeMap<String, String>,
    /// What is typed but not sent in a chat, by thread key.
    #[serde(default)]
    pub chat_drafts: BTreeMap<String, String>,
    /// The permission mode last picked in a chat, which new ones start in
    /// ([`PrefValues::pick_chat_mode`]); None: what the agent's command and
    /// settings say.
    #[serde(default)]
    pub chat_mode: Option<String>,
    /// What Run starts for a project's threads, by `wtKey(host, repo)`
    /// (`models::servers`).
    #[serde(default)]
    pub servers: BTreeMap<String, ServerConfig>,
    /// The live thread and what runs for it.
    #[serde(default)]
    pub live_servers: Option<LiveServers>,
    /// Servers stopped while their host was away: killed when it is back.
    #[serde(default)]
    pub server_leftovers: Vec<ServerPane>,
    /// The files the last sync left in a checkout on This Mac (its path),
    /// as a git tree: anything else there is the user's edit.
    #[serde(default)]
    pub synced_trees: BTreeMap<String, String>,
    /// Dev builds sharing the installed app's daemons: whether the
    /// installed app's thread metadata was copied in once
    /// (`models::shared_prefs::import_once`); it is never copied again.
    #[serde(default)]
    pub imported_shared_thread_meta: bool,
    /// The colour theme's id (`kit::theme::THEMES`); an unknown one shows
    /// the default theme and is kept as saved.
    pub theme: String,
    /// Fields this version doesn't know, written back unchanged.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for PrefValues {
    /// `DEFAULT_PREFS`.
    fn default() -> Self {
        Self {
            worktree_label: WorktreeLabel::Task,
            sidebar_tabs: SidebarTabs::Selected,
            recent_count: 5,
            agent_command: "claude".into(),
            codex_command: "codex".into(),
            confirm_close_running: true,
            create_steps: BTreeMap::new(),
            prediction: Prediction::Auto,
            archived_worktrees: BTreeMap::new(),
            cleared_labels: BTreeMap::new(),
            host_order: Vec::new(),
            repo_order: BTreeMap::new(),
            collapsed_hosts: BTreeMap::new(),
            collapsed_repos: BTreeMap::new(),
            expanded_repos: BTreeMap::new(),
            pinned_repos: BTreeMap::new(),
            hidden_repos: BTreeMap::new(),
            open_other_projects: BTreeMap::new(),
            repo_worktree_tabs: BTreeMap::new(),
            worktree_activity: BTreeMap::new(),
            sidebar_width: 260.,
            right_panel_width: 360.,
            sidebar_open: None,
            right_panel_open: None,
            right_tab: RightTab::Branch,
            pinned_forwards: BTreeMap::new(),
            expanded_dirs: BTreeMap::new(),
            browser_tabs: BTreeMap::new(),
            show_ignored_files: false,
            paste_as_file_tip_shown: false,
            show_host_stats: true,
            host_stats_sparkline: true,
            sidebar_spend: true,
            threads_sidebar: false,
            create_bases: BTreeMap::new(),
            last_thread_project: None,
            thread_filter: None,
            snoozed_threads: BTreeMap::new(),
            thread_kinds: BTreeMap::new(),
            thread_activity: BTreeMap::new(),
            pinned_threads: Vec::new(),
            archived_threads: BTreeMap::new(),
            thread_titles: BTreeMap::new(),
            chat_drafts: BTreeMap::new(),
            chat_mode: None,
            servers: BTreeMap::new(),
            live_servers: None,
            server_leftovers: Vec::new(),
            synced_trees: BTreeMap::new(),
            imported_shared_thread_meta: false,
            theme: kit::theme::DEFAULT_THEME.into(),
            extra: Map::new(),
        }
    }
}

impl PrefValues {
    /// Parses a saved prefs object over the defaults, field by field.
    /// Anything that isn't a JSON object gives the defaults.
    pub fn from_json(raw: &str) -> Self {
        let Ok(Value::Object(saved)) = serde_json::from_str::<Value>(raw) else {
            return Self::default();
        };
        let Ok(Value::Object(mut merged)) = serde_json::to_value(Self::default()) else {
            return Self::default();
        };
        for (k, v) in saved {
            let before = merged.insert(k.clone(), v);
            if serde_json::from_value::<Self>(Value::Object(merged.clone())).is_err() {
                match before {
                    Some(b) => merged.insert(k, b),
                    None => merged.remove(&k),
                };
            }
        }
        serde_json::from_value(Value::Object(merged)).unwrap_or_default()
    }

    /// The JSON written to prefs.json.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// The configured command line for an agent kind (`agentCommandFor`).
    pub fn agent_command_for(&self, kind: AgentKind) -> &str {
        match kind {
            AgentKind::Claude => &self.agent_command,
            AgentKind::Codex => &self.codex_command,
        }
    }

    /// Keeps a permission mode picked in a chat for the next ones. Planning
    /// is for the task at hand, so it changes nothing; bypassing is only ever
    /// the command's to grant, so it goes back to what the command says.
    pub fn pick_chat_mode(&mut self, mode: &str) {
        match mode {
            "plan" => {}
            "bypassPermissions" => self.chat_mode = None,
            _ => self.chat_mode = Some(mode.to_owned()),
        }
    }

    /// A thread's kind by its `logic::threads::thread_key`.
    pub fn thread_kind(&self, key: &str) -> ThreadKind {
        self.thread_kinds.get(key).copied().unwrap_or_default()
    }

    /// Stamps a thread's last meaningful interaction (`thread_activity`).
    pub fn stamp_thread(&mut self, key: &str, now: u64) {
        self.thread_activity.insert(key.to_owned(), now);
    }

    /// Pins a thread (at the end of the pins) or unpins it.
    pub fn pin_thread(&mut self, key: &str, pinned: bool) {
        let at = self.pinned_threads.iter().position(|k| k == key);
        match (pinned, at) {
            (true, None) => self.pinned_threads.push(key.to_owned()),
            (false, Some(i)) => {
                self.pinned_threads.remove(i);
            }
            _ => {}
        }
    }

    /// Moves a pinned thread in front of `before` (None: to the end).
    pub fn move_thread_pin(&mut self, key: &str, before: Option<&str>) {
        self.pinned_threads = crate::logic::threads::move_pin(&self.pinned_threads, key, before);
    }

    /// Archives a thread (unpinned and unsnoozed: it is out of the way)
    /// or restores it, which counts as an interaction: it comes back on
    /// top of the list.
    pub fn archive_thread(&mut self, key: &str, archived: bool, now: u64) {
        if archived {
            self.archived_threads.insert(key.to_owned(), now);
            self.pin_thread(key, false);
            self.snoozed_threads.remove(key);
        } else if self.archived_threads.remove(key).is_some() {
            self.stamp_thread(key, now);
        }
    }

    /// Names a thread; an empty name gives it back its own.
    pub fn rename_thread(&mut self, key: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            self.thread_titles.remove(key);
        } else {
            self.thread_titles.insert(key.to_owned(), title.to_owned());
        }
    }

    /// Drops what is kept per thread for keys `stale` says are gone.
    /// Whether anything went.
    pub fn prune_threads(&mut self, stale: impl Fn(&String) -> bool) -> bool {
        let before = self.thread_kinds.len()
            + self.thread_activity.len()
            + self.pinned_threads.len()
            + self.archived_threads.len()
            + self.thread_titles.len()
            + self.chat_drafts.len();
        self.thread_kinds.retain(|k, _| !stale(k));
        self.thread_activity.retain(|k, _| !stale(k));
        self.pinned_threads.retain(|k| !stale(k));
        self.archived_threads.retain(|k, _| !stale(k));
        self.thread_titles.retain(|k, _| !stale(k));
        self.chat_drafts.retain(|k, _| !stale(k));
        let after = self.thread_kinds.len()
            + self.thread_activity.len()
            + self.pinned_threads.len()
            + self.archived_threads.len()
            + self.thread_titles.len()
            + self.chat_drafts.len();
        after != before
    }

    /// `resetPrefs`: the defaults, keeping saved data and the layout
    /// (`KEPT_ON_RESET`).
    pub fn reset(&self) -> Self {
        Self {
            create_steps: self.create_steps.clone(),
            create_bases: self.create_bases.clone(),
            last_thread_project: self.last_thread_project.clone(),
            thread_filter: self.thread_filter.clone(),
            snoozed_threads: self.snoozed_threads.clone(),
            thread_kinds: self.thread_kinds.clone(),
            thread_activity: self.thread_activity.clone(),
            pinned_threads: self.pinned_threads.clone(),
            archived_threads: self.archived_threads.clone(),
            thread_titles: self.thread_titles.clone(),
            chat_drafts: self.chat_drafts.clone(),
            servers: self.servers.clone(),
            live_servers: self.live_servers.clone(),
            server_leftovers: self.server_leftovers.clone(),
            synced_trees: self.synced_trees.clone(),
            imported_shared_thread_meta: self.imported_shared_thread_meta,
            archived_worktrees: self.archived_worktrees.clone(),
            cleared_labels: self.cleared_labels.clone(),
            host_order: self.host_order.clone(),
            repo_order: self.repo_order.clone(),
            collapsed_hosts: self.collapsed_hosts.clone(),
            collapsed_repos: self.collapsed_repos.clone(),
            expanded_repos: self.expanded_repos.clone(),
            pinned_repos: self.pinned_repos.clone(),
            hidden_repos: self.hidden_repos.clone(),
            open_other_projects: self.open_other_projects.clone(),
            repo_worktree_tabs: self.repo_worktree_tabs.clone(),
            worktree_activity: self.worktree_activity.clone(),
            sidebar_open: self.sidebar_open,
            sidebar_width: self.sidebar_width,
            right_panel_width: self.right_panel_width,
            right_panel_open: self.right_panel_open,
            right_tab: self.right_tab,
            pinned_forwards: self.pinned_forwards.clone(),
            expanded_dirs: self.expanded_dirs.clone(),
            browser_tabs: self.browser_tabs.clone(),
            extra: self.extra.clone(),
            ..Self::default()
        }
    }

    pub fn sidebar_width_px(&self) -> f64 {
        clamp_sidebar_width(self.sidebar_width)
    }

    pub fn right_panel_width_px(&self) -> f64 {
        clamp_right_panel_width(self.right_panel_width)
    }
}

/// Sidebar width for the drag handle, 200–480, rounded.
pub fn clamp_sidebar_width(px: f64) -> f64 {
    if !px.is_finite() {
        return PrefValues::default().sidebar_width;
    }
    px.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH).round()
}

/// Right panel width for the drag handle, 280–800, rounded.
pub fn clamp_right_panel_width(px: f64) -> f64 {
    if !px.is_finite() {
        return PrefValues::default().right_panel_width;
    }
    px.clamp(RIGHT_PANEL_MIN_WIDTH, RIGHT_PANEL_MAX_WIDTH)
        .round()
}

/// `ids` in the saved `order` first, then the rest in their original order.
pub fn apply_order(ids: &[String], order: Option<&[String]>) -> Vec<String> {
    let Some(order) = order.filter(|o| !o.is_empty()) else {
        return ids.to_vec();
    };
    let rank = |id: &String| order.iter().position(|o| o == id);
    let mut known: Vec<&String> = ids.iter().filter(|id| rank(id).is_some()).collect();
    known.sort_by_key(|id| rank(id));
    known
        .into_iter()
        .chain(ids.iter().filter(|id| rank(id).is_none()))
        .cloned()
        .collect()
}

/// Writes `<dir>/<name>` through a temp file and a rename; creates `dir`.
pub fn write_file_atomic(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let res = std::fs::write(&tmp, contents).and_then(|()| std::fs::rename(&tmp, dir.join(name)));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Emitted after every change, with the values before it.
#[derive(Debug, Clone)]
pub struct PrefsChanged {
    pub prev: PrefValues,
}

/// The preferences entity.
#[derive(Debug)]
pub struct Prefs {
    values: PrefValues,
    /// Where prefs.json lives; None keeps them in memory (tests).
    dir: Option<PathBuf>,
    save: Option<Task<()>>,
}

impl EventEmitter<PrefsChanged> for Prefs {}

impl Prefs {
    /// Loads `<dir>/prefs.json` (defaults when missing or broken) and saves
    /// changes there.
    pub fn load(dir: &Path, cx: &mut Context<Self>) -> Self {
        cx.on_app_quit(|this, _| {
            this.flush();
            async {}
        })
        .detach();
        let values = std::fs::read_to_string(dir.join(PREFS_FILE))
            .map(|raw| PrefValues::from_json(&raw))
            .unwrap_or_default();
        Self {
            values,
            dir: Some(dir.to_owned()),
            save: None,
        }
    }

    /// Prefs that are never written.
    pub fn in_memory(values: PrefValues) -> Self {
        Self {
            values,
            dir: None,
            save: None,
        }
    }

    pub fn new_entity(dir: &Path, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::load(dir, cx))
    }

    pub fn get(&self) -> &PrefValues {
        &self.values
    }

    /// `setPrefs`: change, emit [`PrefsChanged`], schedule a save. Nothing
    /// happens when `f` changes nothing.
    pub fn update(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut PrefValues)) {
        let prev = self.values.clone();
        f(&mut self.values);
        if self.values != prev {
            self.changed(prev, cx);
        }
    }

    /// `resetPrefs`.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        let prev = self.values.clone();
        self.values = prev.reset();
        if self.values != prev {
            self.changed(prev, cx);
        }
    }

    fn changed(&mut self, prev: PrefValues, cx: &mut Context<Self>) {
        cx.emit(PrefsChanged { prev });
        cx.notify();
        if self.dir.is_none() {
            return;
        }
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, _| this.flush()).ok();
        }));
    }

    /// Writes a pending change now.
    pub fn flush(&mut self) {
        if self.save.take().is_none() {
            return;
        }
        let Some(dir) = &self.dir else { return };
        if let Err(e) = write_file_atomic(dir, PREFS_FILE, &self.values.to_json()) {
            tracing::warn!(dir = %dir.display(), error = %e, "saving prefs.json");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_the_sidebar_width_to_the_drag_limits() {
        assert_eq!(clamp_sidebar_width(100.), 200.);
        assert_eq!(clamp_sidebar_width(320.6), 321.);
        assert_eq!(clamp_sidebar_width(9000.), 480.);
        assert_eq!(clamp_sidebar_width(f64::NAN), 260.);
    }

    #[test]
    fn clamps_the_right_panel_width_to_the_drag_limits() {
        assert_eq!(clamp_right_panel_width(100.), 280.);
        assert_eq!(clamp_right_panel_width(420.4), 420.);
        assert_eq!(clamp_right_panel_width(9000.), 800.);
        assert_eq!(clamp_right_panel_width(f64::NAN), 360.);
    }

    #[test]
    fn saves_the_theme_by_id() {
        assert_eq!(PrefValues::default().theme, kit::theme::DEFAULT_THEME);
        let p = PrefValues::from_json(r#"{"theme":"light-modern"}"#);
        assert_eq!(p.theme, "light-modern");
        assert!(p.to_json().contains(r#""theme": "light-modern""#));
        assert_eq!(PrefValues::from_json(&p.to_json()), p);
        // An id this version doesn't know is kept (the theme shows the
        // default); a broken value keeps the default.
        assert_eq!(
            PrefValues::from_json(r#"{"theme":"future"}"#).theme,
            "future"
        );
        assert_eq!(
            PrefValues::from_json(r#"{"theme":3}"#).theme,
            kit::theme::DEFAULT_THEME
        );
        // Reset to defaults resets the theme too.
        assert_eq!(p.reset().theme, kit::theme::DEFAULT_THEME);
    }

    #[test]
    fn keeps_the_permission_mode_picked_in_a_chat() {
        let mut p = PrefValues::default();
        assert_eq!(p.chat_mode, None);
        p.pick_chat_mode("auto");
        p.pick_chat_mode("plan");
        assert_eq!(p.chat_mode.as_deref(), Some("auto"));
        assert_eq!(PrefValues::from_json(&p.to_json()), p);
        assert_eq!(p.reset().chat_mode, None);
        p.pick_chat_mode("bypassPermissions");
        assert_eq!(p.chat_mode, None);
    }

    #[test]
    fn keeps_the_panel_widths_on_reset() {
        let p = PrefValues {
            sidebar_width: 340.,
            right_panel_width: 500.,
            codex_command: "codex --full-auto".into(),
            ..PrefValues::default()
        };
        let r = p.reset();
        assert_eq!(r.sidebar_width, 340.);
        assert_eq!(r.right_panel_width, 500.);
        assert_eq!(r.codex_command, "codex");
    }

    #[test]
    fn loads_over_the_defaults_field_by_field() {
        let p = PrefValues::from_json(
            r#"{"agentCommand":"claude --model opus","rightTab":"activity","recentCount":"x",
                "archivedWorktrees":{"local\u0000/wt":true},"sidebarOpen":false,"future":1,
                "clearedLabels":{"k":{"branch":"b","task":null,"pr":3}}}"#,
        );
        assert_eq!(p.agent_command, "claude --model opus");
        assert_eq!(p.right_tab, RightTab::Branch, "unknown tab → default");
        assert_eq!(p.recent_count, 5, "a broken field keeps its default");
        assert_eq!(p.archived_worktrees.get("local\0/wt"), Some(&true));
        assert_eq!(p.sidebar_open, Some(false));
        assert_eq!(p.cleared_labels["k"].branch.as_deref(), Some("b"));
        assert_eq!(p.extra.get("future"), Some(&Value::from(1)));
        let again = PrefValues::from_json(&p.to_json());
        assert_eq!(again, p, "round-trips");
        assert_eq!(PrefValues::from_json("[1]"), PrefValues::default());
        assert_eq!(PrefValues::from_json("{nope"), PrefValues::default());
    }

    #[test]
    fn the_working_set_prefs_load_from_old_files_and_round_trip() {
        // A prefs file from before the working set: the new maps are empty.
        let old = PrefValues::from_json(r#"{"collapsedRepos":{"h\u0000r":true}}"#);
        assert!(old.pinned_repos.is_empty());
        assert!(old.expanded_repos.is_empty());
        assert!(old.hidden_repos.is_empty());
        assert!(old.open_other_projects.is_empty());
        assert!(old.repo_worktree_tabs.is_empty());
        assert!(old.worktree_activity.is_empty());
        assert_eq!(old.collapsed_repos.len(), 1);
        let p = PrefValues::from_json(
            r#"{"pinnedRepos":{"h\u0000r":true},"expandedRepos":{"h\u0000t":true},"hiddenRepos":{"h\u0000s":true},
                "openOtherProjects":{"h":true},"repoWorktreeTabs":{"h\u0000r":false},
                "worktreeActivity":{"h\u0000a":1700000000000,"bad":"x"}}"#,
        );
        assert_eq!(p.pinned_repos.get("h\0r"), Some(&true));
        assert_eq!(p.hidden_repos.get("h\0s"), Some(&true));
        assert_eq!(p.expanded_repos.get("h\0t"), Some(&true));
        assert_eq!(p.open_other_projects.get("h"), Some(&true));
        assert_eq!(p.repo_worktree_tabs.get("h\0r"), Some(&false));
        // A broken map keeps its default rather than failing the load.
        assert!(p.worktree_activity.is_empty());
        let json = p.to_json();
        assert!(json.contains("\"pinnedRepos\""), "camelCase: {json}");
        assert_eq!(PrefValues::from_json(&json), p, "round-trips");
        // Reset keeps them (saved data, like the collapsed groups).
        let mut q = p.clone();
        q.worktree_activity.insert("h\0a".into(), 5);
        let r = q.reset();
        assert_eq!(r.pinned_repos, q.pinned_repos);
        assert_eq!(r.expanded_repos, q.expanded_repos);
        assert_eq!(r.hidden_repos, q.hidden_repos);
        assert_eq!(r.open_other_projects, q.open_other_projects);
        assert_eq!(r.repo_worktree_tabs, q.repo_worktree_tabs);
        assert_eq!(r.worktree_activity, q.worktree_activity);
    }

    #[test]
    fn the_threads_sidebar_is_off_by_default_and_round_trips() {
        assert!(!PrefValues::default().threads_sidebar);
        // A prefs file from before the toggle: off.
        assert!(!PrefValues::from_json(r#"{"sidebarSpend":false}"#).threads_sidebar);
        let p = PrefValues::from_json(r#"{"threadsSidebar":true}"#);
        assert!(p.threads_sidebar);
        assert!(p.to_json().contains(r#""threadsSidebar": true"#));
        assert_eq!(PrefValues::from_json(&p.to_json()), p);
    }

    #[test]
    fn applies_a_saved_order() {
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let order: Vec<String> = ["c", "x", "a"].map(String::from).to_vec();
        assert_eq!(apply_order(&ids, Some(&order)), ["c", "a", "b"]);
        assert_eq!(apply_order(&ids, None), ["a", "b", "c"]);
    }
}
