//! The experimental threads view's "New thread" (`threadsSidebar` pref): a
//! task-first composer that fills the work area, in place of the "New
//! worktree" dialog (which the classic sidebar keeps).
//!
//! A new worktree's branch gets a random name unless one is typed
//! (`civet_proto::worktree_name`). Under the task, compact pickers: the
//! agent (Claude / Codex / a plain terminal), the project, the host, and
//! where it runs: a new worktree (the default; base and branch editable
//! behind "Edit"), an existing worktree, or the project's main checkout,
//! only ever when picked (never inferred from a blank task or branch).
//! "Launch configuration" (collapsed, with a summary) edits the extra
//! startup commands, the worktree template's setup, and "Save as default
//! for <project>" (steps and base, `create_steps` / `create_bases`).
//! ⌘↩ or the arrow starts it through `Store::create_worktree_with_steps`.
//!
//! Then the view shows the store's real stages (worktree, setup, each
//! step) as they start and end, with the thread listed on top of the
//! sidebar (`Layout::pending_thread`). Ready: the composer closes on the
//! new worktree's tabs. A failed worktree shows its error with Retry and
//! Back to composer. The draft stays while the composer is away.
//!
//! Files and images can go with the task (`logic::attachments`): the
//! paperclip picks them, a drop from the Finder adds them, and ⌘V in the
//! task pastes a screenshot or files copied in the Finder. They show as
//! chips under the task (× removes one), and upload to the thread's host
//! as its first progress step; their paths there end the task the agent
//! gets. A plain terminal takes none (it gets no task).
//!
//! A thread in an existing worktree or the main checkout where another
//! Task is working or waiting (`sidebar::threads::busy_task`; Asks are
//! read-only and don't count) waits behind an inline warning until the
//! user starts it anyway: two agents editing one checkout trip each other.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardEntry, ClipboardItem, Context, Div, Entity, ExternalPaths,
    FontWeight, PathPromptOptions, SharedString, Subscription, Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::spinner::Spinner;

use super::new_worktree_dialog::{
    STEP_KINDS, default_steps, small_check, step_error, switched_cmd,
};
use super::sidebar::menus::menu_row;
use super::sidebar::stubs::{self, TemplateDefaults};
use super::sidebar::threads::busy_task;
use crate::app_state::AppState;
use crate::logic::attachments::{self, Attachment};
use crate::logic::branch_name::{branch_name_error, free_branch};
use crate::logic::file_drop::clipboard_image_name;
use crate::logic::worktree_view::worktree_branch;
use crate::models::layout::{NewWorktreeRequest, PendingThread};
use crate::models::prefs::{CreateStep, PrefValues, StepKind, ThreadProject, step_agent};
use crate::models::store::{
    CreateProgress, CreateStage, CreateWorktree, StageState, Store, is_folder_repo, wt_key,
};
use crate::theme::{ActivePalette as _, ButtonDisabledExt as _};
use crate::views::chrome::{
    IconName, agent_logo, button_icon, icon, icon_button, kbd, project_tile, ring_glyph,
};

const PLACEHOLDER: &str = "Describe a task, fix a bug, or explore the codebase…";

/// Where the thread runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// A new worktree from the base branch (the default).
    NewWorktree,
    /// One of the project's worktrees.
    Existing,
    /// The project directory itself, on its current branch.
    Main,
}

impl Destination {
    pub fn label(self) -> &'static str {
        match self {
            Self::NewWorktree => "New worktree",
            Self::Existing => "Existing worktree",
            Self::Main => "Main checkout",
        }
    }
}

/// The composer's agent and the steps after it: the first agent step
/// (Claude / Codex), else a plain terminal; the rest stay in order.
pub fn split_steps(mut steps: Vec<CreateStep>) -> (StepKind, String, Vec<CreateStep>) {
    match steps.iter().position(|s| step_agent(s.kind).is_some()) {
        Some(i) => {
            let a = steps.remove(i);
            (a.kind, a.cmd, steps)
        }
        None => (StepKind::Terminal, String::new(), steps),
    }
}

/// The steps a thread runs: its agent's (none for a terminal), then the
/// startup commands; a blank command is dropped, as the store would.
pub fn launch_steps(agent: StepKind, agent_cmd: &str, commands: &[CreateStep]) -> Vec<CreateStep> {
    let mut out = Vec::with_capacity(commands.len() + 1);
    if step_agent(agent).is_some() {
        out.push(CreateStep {
            kind: agent,
            cmd: agent_cmd.to_owned(),
        });
    }
    out.extend(
        commands
            .iter()
            .filter(|c| step_agent(c.kind).is_some() || !c.cmd.trim().is_empty())
            .cloned(),
    );
    out
}

/// The agent's name ("Claude", "Codex", "Terminal").
pub fn agent_label(kind: StepKind) -> &'static str {
    STEP_KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("Terminal", |(_, l)| l)
}

/// "Claude + 1 terminal": the launch configuration's summary.
pub fn launch_summary(agent: StepKind, commands: &[CreateStep]) -> String {
    let n = commands
        .iter()
        .filter(|c| !c.cmd.trim().is_empty() || step_agent(c.kind).is_some())
        .count();
    match n {
        0 => agent_label(agent).to_owned(),
        1 => format!("{} + 1 command", agent_label(agent)),
        n => format!("{} + {n} commands", agent_label(agent)),
    }
}

/// The thread's title: the task's first line (75 characters), else
/// `fallback` (the branch).
pub fn thread_title(prompt: &str, fallback: &str) -> String {
    let first = prompt.trim().lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return fallback.to_owned();
    }
    let mut t: String = first.chars().take(75).collect();
    if first.chars().count() > 75 {
        t.push('…');
    }
    t
}

/// A new worktree's branch: (name, auto). Typed wins; else the generated
/// `auto`, past taken names: never empty, so a thread never lands in the
/// main checkout unasked.
pub fn new_branch(edit: Option<&str>, auto: &str, taken: &HashSet<String>) -> (String, bool) {
    match edit.map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => (e.to_owned(), false),
        None => (free_branch(auto, taken), true),
    }
}

/// A progress row's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKey {
    Connect,
    /// The attachments' upload to the host, before the worktree.
    Attachments,
    Stage(CreateStage),
}

/// One row of the progress list.
#[derive(Debug, Clone)]
pub struct ProgressRow {
    pub key: RowKey,
    todo: String,
    running: String,
    done: String,
    /// None: not started.
    pub state: Option<StageState>,
}

impl ProgressRow {
    fn new(key: RowKey, todo: String, running: String, done: String) -> Self {
        Self {
            key,
            todo,
            running,
            done,
            state: None,
        }
    }

    /// What the row says now.
    pub fn text(&self) -> &str {
        match &self.state {
            None => &self.todo,
            Some(StageState::Running) => &self.running,
            Some(StageState::Done(_)) => &self.done,
            Some(StageState::Failed(_)) => &self.todo,
        }
    }
}

/// A thread being prepared (or failed).
#[derive(Debug, Clone)]
pub struct Provision {
    params: CreateWorktree,
    /// The launch steps as first asked for, and the task (a retry runs only
    /// the ones that didn't start).
    all_steps: Vec<CreateStep>,
    prompt: String,
    /// The files going with the task; their paths on the host once
    /// uploaded (then `prompt` ends with them).
    attachments: Vec<Attachment>,
    uploaded: Option<Vec<String>>,
    /// The store's step `j` of this run is row `Step(step_map[j])`.
    step_map: Vec<usize>,
    pub title: String,
    context: String,
    project: String,
    pub rows: Vec<ProgressRow>,
    pub running: bool,
    pub error: Option<String>,
}

#[cfg(test)]
impl Provision {
    /// What Retry runs.
    pub fn params(&self) -> &CreateWorktree {
        &self.params
    }
}

/// A startup command's row.
struct CmdRow {
    step: CreateStep,
    input: Entity<InputState>,
}

/// The composer.
pub struct NewThreadView {
    state: AppState,
    host_id: String,
    repo: String,
    prompt: Entity<TextareaState>,
    branch_input: Entity<InputState>,
    base_input: Entity<InputState>,
    /// Typed in the branch field; None or blank: `auto_name`.
    branch_edit: Option<String>,
    /// The random name the next new worktree gets unless one is typed.
    auto_name: String,
    /// Typed in the base field; None: the saved or default base.
    base_edit: Option<String>,
    dest: Destination,
    /// The worktree (id) of `Destination::Existing`.
    existing: Option<String>,
    agent: StepKind,
    agent_cmd: String,
    commands: Vec<CmdRow>,
    branch_open: bool,
    config_open: bool,
    save: bool,
    run_setup: bool,
    template: Option<TemplateDefaults>,
    touched_steps: bool,
    touched_prompt: bool,
    /// The checkout (worktree id) the user chose to share with a busy
    /// Task: "Start anyway" for that one only.
    share_anyway: Option<String>,
    provision: Option<Provision>,
    /// The draft's attachments, and the last id given to one.
    attachments: Vec<Attachment>,
    attachment_id: u64,
    /// Why the project changed with the host (it isn't on the new one),
    /// until the next pick.
    host_note: Option<String>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for NewThreadView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewThreadView")
            .field("host_id", &self.host_id)
            .field("repo", &self.repo)
            .field("dest", &self.dest)
            .finish_non_exhaustive()
    }
}

/// What the composer says when another host doesn't have the project
/// that was picked (`old`): the one it switched to (`new`, with its
/// base), or that the host has none. None when it kept the project (or
/// there was none to keep).
pub fn host_switch_note(
    old: Option<&str>,
    host: &str,
    new: Option<&str>,
    base: &str,
) -> Option<String> {
    let old = old?;
    match new {
        Some(n) if n == old => None,
        Some(n) if base.is_empty() => Some(format!("{old} isn't on {host}: switched to {n}.")),
        Some(n) => Some(format!(
            "{old} isn't on {host}: switched to {n} (from {base})."
        )),
        None => Some(format!(
            "{old} isn't on {host}, and it has no git projects: add one, or pick another host."
        )),
    }
}

/// The host's projects that can have worktrees: (id, name).
fn git_repos(store: &Store, host_id: &str) -> Vec<(String, String)> {
    store
        .repos
        .get(host_id)
        .into_iter()
        .flatten()
        .filter(|r| !is_folder_repo(Some(r)))
        .map(|r| (r.repo.id.0.clone(), r.repo.name.clone()))
        .collect()
}

impl NewThreadView {
    pub fn new(req: &NewWorktreeRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(PLACEHOLDER)
        });
        let branch_input = cx.new(|cx| InputState::new(window, cx).placeholder("Auto-generated"));
        let base_input = cx.new(|cx| InputState::new(window, cx).placeholder("HEAD"));
        let subs = vec![
            cx.subscribe_in(
                &prompt,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.touched_prompt = true;
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.submit(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &branch_input,
                window,
                |this, input, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.branch_edit = Some(input.read(cx).value().to_string());
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.submit(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &base_input,
                window,
                |this, input, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.base_edit = Some(input.read(cx).value().to_string());
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.submit(window, cx),
                    _ => {}
                },
            ),
            // A project's template loads on first ask: pick it up.
            cx.observe_in(&state.store, window, |this, _, window, cx| {
                this.sync_template(window, cx);
                cx.notify();
            }),
        ];
        let mut this = Self {
            state,
            host_id: String::new(),
            repo: String::new(),
            prompt,
            branch_input,
            base_input,
            branch_edit: None,
            auto_name: civet_proto::worktree_name(),
            base_edit: None,
            dest: Destination::NewWorktree,
            existing: None,
            agent: StepKind::Agent,
            agent_cmd: String::new(),
            commands: Vec::new(),
            branch_open: false,
            config_open: false,
            save: false,
            run_setup: true,
            template: None,
            touched_steps: false,
            touched_prompt: false,
            share_anyway: None,
            provision: None,
            attachments: Vec::new(),
            attachment_id: 0,
            host_note: None,
            _subs: subs,
        };
        this.open(req, window, cx);
        this
    }

    // ── Reading ─────────────────────────────────────────────────────────

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn destination(&self) -> Destination {
        self.dest
    }

    pub fn existing(&self) -> Option<&str> {
        self.existing.as_deref()
    }

    pub fn agent(&self) -> StepKind {
        self.agent
    }

    pub fn provision(&self) -> Option<&Provision> {
        self.provision.as_ref()
    }

    pub fn is_provisioning(&self) -> bool {
        self.provision.as_ref().is_some_and(|p| p.running)
    }

    pub fn prompt_input(&self) -> &Entity<TextareaState> {
        &self.prompt
    }

    /// The draft's attachments.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    /// Whether the thread takes attachments: an agent does, a plain
    /// terminal gets no task to put them in.
    pub fn takes_attachments(&self) -> bool {
        step_agent(self.agent).is_some()
    }

    pub fn branch_input(&self) -> &Entity<InputState> {
        &self.branch_input
    }

    /// The startup commands (the steps after the agent's).
    pub fn commands(&self) -> Vec<CreateStep> {
        self.commands.iter().map(|c| c.step.clone()).collect()
    }

    /// The steps the thread will run.
    pub fn steps(&self) -> Vec<CreateStep> {
        launch_steps(self.agent, &self.agent_cmd, &self.commands())
    }

    fn prompt_text(&self, cx: &App) -> String {
        self.prompt.read(cx).value().to_string()
    }

    fn template_prompt(&self) -> String {
        self.template
            .as_ref()
            .and_then(|t| t.prompt.clone())
            .unwrap_or_default()
    }

    fn taken(&self, cx: &App) -> HashSet<String> {
        self.state
            .store
            .read(cx)
            .worktrees
            .get(&wt_key(&self.host_id, &self.repo))
            .into_iter()
            .flatten()
            .filter_map(|w| w.branch.clone())
            .collect()
    }

    /// The new worktree's branch: (name, auto).
    pub fn branch(&self, cx: &App) -> (String, bool) {
        new_branch(
            self.branch_edit.as_deref(),
            &self.auto_name,
            &self.taken(cx),
        )
    }

    /// The random name the next new worktree gets unless one is typed.
    pub fn auto_name(&self) -> &str {
        &self.auto_name
    }

    /// The base: typed, else saved for the project, else its default
    /// branch.
    pub fn base(&self, cx: &App) -> String {
        match &self.base_edit {
            Some(b) => b.trim().to_owned(),
            None => self.default_base(cx),
        }
    }

    fn default_base(&self, cx: &App) -> String {
        let key = wt_key(&self.host_id, &self.repo);
        if let Some(b) = self.state.prefs.read(cx).get().create_bases.get(&key) {
            return b.clone();
        }
        self.state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .and_then(|r| r.repo.default_branch.clone())
            .unwrap_or_default()
    }

    /// The project's worktrees but its main checkout: (id, branch).
    pub fn existing_choices(&self, cx: &App) -> Vec<(String, String)> {
        self.state
            .store
            .read(cx)
            .worktrees
            .get(&wt_key(&self.host_id, &self.repo))
            .into_iter()
            .flatten()
            .filter(|w| !w.is_main)
            .map(|w| (w.id.0.clone(), worktree_branch(w)))
            .collect()
    }

    /// The main checkout's branch.
    fn main_branch(&self, cx: &App) -> Option<String> {
        self.state
            .store
            .read(cx)
            .worktrees
            .get(&wt_key(&self.host_id, &self.repo))
            .and_then(|l| l.iter().find(|w| w.is_main))
            .map(worktree_branch)
    }

    /// The existing checkout the thread would run in (None: a new
    /// worktree).
    fn target_worktree(&self, cx: &App) -> Option<String> {
        match self.dest {
            Destination::NewWorktree => None,
            Destination::Existing => self.existing.clone(),
            Destination::Main => self
                .state
                .store
                .read(cx)
                .worktrees
                .get(&wt_key(&self.host_id, &self.repo))
                .and_then(|l| l.iter().find(|w| w.is_main))
                .map(|w| w.id.0.clone()),
        }
    }

    /// Another Task working in the target checkout: (where, its title).
    pub fn shared_checkout(&self, cx: &App) -> Option<(String, String)> {
        let wt = self.target_worktree(cx)?;
        let store = self.state.store.read(cx);
        let title = busy_task(store, self.state.prefs.read(cx).get(), &self.host_id, &wt)?;
        let place = match self.dest {
            Destination::Main => "the main checkout".to_owned(),
            _ => store
                .worktree(&self.host_id, &wt)
                .map_or(wt.clone(), worktree_branch),
        };
        Some((place, title))
    }

    /// The shared checkout still waits for "Start anyway".
    fn share_unconfirmed(&self, cx: &App) -> Option<(String, String)> {
        let shared = self.shared_checkout(cx)?;
        (self.share_anyway.is_none() || self.share_anyway != self.target_worktree(cx))
            .then_some(shared)
    }

    /// "Start anyway": shares the checkout and starts.
    pub fn start_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.share_anyway = self.target_worktree(cx);
        self.submit(window, cx);
    }

    /// Why the thread can't start yet (None: it can).
    pub fn blocker(&self, cx: &App) -> Option<String> {
        if self.is_provisioning() {
            return Some("A thread is being prepared".into());
        }
        let store = self.state.store.read(cx);
        if self.repo.is_empty() || store.repo(&self.host_id, &self.repo).is_none() {
            return Some("Pick a project".into());
        }
        if !store.is_connected(&self.host_id) {
            return Some(format!(
                "{} is not connected",
                store.host_label(&self.host_id)
            ));
        }
        match self.dest {
            Destination::Existing if self.existing.is_none() => {
                return Some("Pick a worktree".into());
            }
            Destination::NewWorktree => {
                if let Some(e) = self
                    .branch_edit
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .and_then(branch_name_error)
                {
                    return Some(e.to_owned());
                }
            }
            _ => {}
        }
        if let Some(e) = step_error(&self.steps()) {
            return Some(e);
        }
        self.share_unconfirmed(cx)
            .map(|(place, _)| format!("A thread is already working in {place}"))
    }

    // ── Choosing ────────────────────────────────────────────────────────

    /// Shows the composer for `req`: its project (a request without one
    /// keeps the draft's, else the last used, else the host's first).
    /// While a thread is being prepared, nothing changes.
    pub fn open(&mut self, req: &NewWorktreeRequest, window: &mut Window, cx: &mut Context<Self>) {
        if self.provision.is_some() {
            return;
        }
        let (host_id, repo) = {
            let store = self.state.store.read(cx);
            let repos = git_repos(store, &req.host_id);
            let has = |r: &str| repos.iter().any(|(id, _)| id == r);
            let current_ok = !self.repo.is_empty()
                && store.is_connected(&self.host_id)
                && git_repos(store, &self.host_id)
                    .iter()
                    .any(|(id, _)| *id == self.repo);
            match req.repo.as_deref().filter(|r| has(r)) {
                Some(r) => (req.host_id.clone(), r.to_owned()),
                None if current_ok => (self.host_id.clone(), self.repo.clone()),
                None => {
                    let last = self
                        .state
                        .prefs
                        .read(cx)
                        .get()
                        .last_thread_project
                        .clone()
                        .filter(|l| l.host_id == req.host_id && has(&l.repo))
                        .map(|l| l.repo);
                    let first = repos.first().map(|(id, _)| id.clone());
                    (req.host_id.clone(), last.or(first).unwrap_or_default())
                }
            }
        };
        if host_id != self.host_id || repo != self.repo {
            self.pick(&host_id, &repo, window, cx);
        }
        self.focus(window, cx);
    }

    /// Focuses the task field.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.provision.is_none() {
            self.prompt.update(cx, |p, cx| p.focus(window, cx));
        }
    }

    /// Another project: its defaults (agent, commands, base), a new
    /// worktree. A typed task stays.
    pub fn pick(&mut self, host_id: &str, repo: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.host_note = None;
        self.host_id = host_id.to_owned();
        self.repo = repo.to_owned();
        self.branch_edit = None;
        self.auto_name = civet_proto::worktree_name();
        self.base_edit = None;
        self.dest = Destination::NewWorktree;
        self.existing = None;
        self.save = false;
        self.run_setup = true;
        self.template = if repo.is_empty() {
            None
        } else {
            stubs::worktree_template(host_id, repo, cx)
        };
        let prefs = self.state.prefs.read(cx).get().clone();
        self.load_steps(&prefs, window, cx);
        self.touched_steps = false;
        if !self.touched_prompt {
            let tp = self.template_prompt();
            self.prompt.update(cx, |p, cx| p.set_value(tp, window, cx));
        }
        self.branch_input
            .update(cx, |b, cx| b.set_value("", window, cx));
        let base = self.default_base(cx);
        self.base_input
            .update(cx, |b, cx| b.set_value(base, window, cx));
        cx.notify();
    }

    fn load_steps(&mut self, prefs: &PrefValues, window: &mut Window, cx: &mut Context<Self>) {
        let steps = default_steps(prefs, &self.host_id, &self.repo, self.template.as_ref());
        let (agent, cmd, rest) = split_steps(steps);
        self.agent = agent;
        self.agent_cmd = cmd;
        self.commands = rest
            .into_iter()
            .map(|s| self.cmd_row(s, window, cx))
            .collect();
    }

    /// The template lands after the project is picked: its agent and task
    /// unless edited.
    fn sync_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repo.is_empty() || self.provision.is_some() {
            return;
        }
        let template = stubs::worktree_template(&self.host_id, &self.repo, cx);
        if template == self.template {
            return;
        }
        self.template = template;
        if !self.touched_steps {
            let prefs = self.state.prefs.read(cx).get().clone();
            self.load_steps(&prefs, window, cx);
        }
        if !self.touched_prompt {
            let tp = self.template_prompt();
            self.prompt.update(cx, |p, cx| p.set_value(tp, window, cx));
        }
    }

    fn cmd_row(&self, step: CreateStep, window: &mut Window, cx: &mut Context<Self>) -> CmdRow {
        let cmd = step.cmd.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. pnpm dev")
                .default_value(cmd)
        });
        let weak = input.downgrade();
        cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    if let Some(row) = this
                        .commands
                        .iter_mut()
                        .find(|r| r.input.downgrade() == weak)
                    {
                        row.step.cmd = row.input.read(cx).value().to_string();
                        this.touched_steps = true;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.submit(window, cx),
                _ => {}
            },
        )
        .detach();
        CmdRow { step, input }
    }

    /// Another host: its project of the same name, else its first, and
    /// then a note under the pickers says so (and which base it took).
    pub fn pick_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (repo, old, new, host) = {
            let store = self.state.store.read(cx);
            let name = store
                .repo(&self.host_id, &self.repo)
                .map(|r| r.repo.name.clone());
            let repos = git_repos(store, host_id);
            let (id, new) = repos
                .iter()
                .find(|(_, n)| Some(n) == name.as_ref())
                .or(repos.first())
                .map(|(id, n)| (id.clone(), Some(n.clone())))
                .unwrap_or_default();
            (id, name, new, store.host_label(host_id))
        };
        self.pick(host_id, &repo, window, cx);
        self.host_note = host_switch_note(old.as_deref(), &host, new.as_deref(), &self.base(cx));
        self.focus(window, cx);
    }

    /// The note from the last host switch, if it changed the project.
    pub fn host_note(&self) -> Option<&str> {
        self.host_note.as_deref()
    }

    pub fn set_destination(&mut self, dest: Destination, cx: &mut Context<Self>) {
        self.dest = dest;
        if dest == Destination::Existing && self.existing.is_none() {
            self.existing = self.existing_choices(cx).first().map(|(id, _)| id.clone());
        }
        if dest != Destination::NewWorktree {
            self.branch_open = false;
        }
        cx.notify();
    }

    pub fn set_existing(&mut self, worktree: &str, cx: &mut Context<Self>) {
        self.dest = Destination::Existing;
        self.existing = Some(worktree.to_owned());
        cx.notify();
    }

    /// The agent: its command follows unless typed (as the dialog's step
    /// kinds).
    pub fn set_agent(&mut self, kind: StepKind, cx: &mut Context<Self>) {
        if kind == self.agent {
            return;
        }
        let prefs = self.state.prefs.read(cx).get().clone();
        let from = CreateStep {
            kind: self.agent,
            cmd: self.agent_cmd.clone(),
        };
        self.agent_cmd = switched_cmd(&from, kind, &prefs);
        self.agent = kind;
        self.touched_steps = true;
        cx.notify();
    }

    pub fn add_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cmd_row(
            CreateStep {
                kind: StepKind::Terminal,
                cmd: String::new(),
            },
            window,
            cx,
        );
        row.input.update(cx, |i, cx| i.focus(window, cx));
        self.commands.push(row);
        self.config_open = true;
        self.touched_steps = true;
        cx.notify();
    }

    pub fn remove_command(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.commands.len() {
            self.commands.remove(i);
            self.touched_steps = true;
            cx.notify();
        }
    }

    pub fn set_save(&mut self, save: bool, cx: &mut Context<Self>) {
        self.save = save;
        cx.notify();
    }

    pub fn toggle_config(&mut self, cx: &mut Context<Self>) {
        self.config_open = !self.config_open;
        cx.notify();
    }

    pub fn toggle_branch_edit(&mut self, cx: &mut Context<Self>) {
        self.branch_open = !self.branch_open;
        cx.notify();
    }

    // ── Attachments ─────────────────────────────────────────────────────

    /// Attaches files on this Mac (picked, dropped, or copied in the
    /// Finder and pasted); one already attached isn't added twice.
    pub fn attach_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if self.provision.is_some() || !self.takes_attachments() {
            return;
        }
        if attachments::add_local(&mut self.attachments, &mut self.attachment_id, &paths) > 0 {
            cx.notify();
        }
    }

    /// Attaches pasted data (a screenshot) as `name`.
    pub fn attach_bytes(&mut self, name: String, data: Vec<u8>, cx: &mut Context<Self>) {
        if self.provision.is_some() || !self.takes_attachments() || data.is_empty() {
            return;
        }
        self.attachment_id += 1;
        self.attachments
            .push(Attachment::bytes(self.attachment_id, name, data));
        cx.notify();
    }

    pub fn remove_attachment(&mut self, id: u64, cx: &mut Context<Self>) {
        self.attachments.retain(|a| a.id != id);
        cx.notify();
    }

    /// ⌘V in the task: files copied in the Finder, or an image with no
    /// text (a screenshot), become attachments; whether it took the paste
    /// (text pastes as text).
    pub fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        if !self.takes_attachments() {
            return false;
        }
        let paths: Vec<String> = item
            .entries()
            .iter()
            .filter_map(|e| match e {
                ClipboardEntry::ExternalPaths(p) => Some(p.paths().to_vec()),
                _ => None,
            })
            .flatten()
            .map(|p| p.display().to_string())
            .collect();
        if !paths.is_empty() {
            self.attach_files(paths, cx);
            return true;
        }
        if item.text().is_some_and(|t| !t.is_empty()) {
            return false;
        }
        let Some(image) = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::Image(i) => Some(i.clone()),
            _ => None,
        }) else {
            return false;
        };
        let name = clipboard_image_name(image.format.mime_type(), std::time::SystemTime::now());
        self.attach_bytes(name, image.bytes, cx);
        true
    }

    /// The paperclip: the system's file picker (several at once).
    pub fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let paths = paths.iter().map(|p| p.display().to_string()).collect();
            let _ = this.update(cx, |this, cx| this.attach_files(paths, cx));
        })
        .detach();
    }

    // ── Starting ────────────────────────────────────────────────────────

    /// ⌘↩ / the arrow: saves the defaults when asked, lists the thread in
    /// the sidebar and starts it.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocker(cx).is_some() {
            return;
        }
        // Asked again for the next thread.
        self.share_anyway = None;
        self.host_note = None;
        let steps = self.steps();
        let prompt = self.prompt_text(cx);
        let key = wt_key(&self.host_id, &self.repo);
        let base = self.base(cx);
        let (save, host_id, repo) = (self.save, self.host_id.clone(), self.repo.clone());
        let saved_steps = steps.clone();
        let saved_base = base.clone();
        self.state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if save {
                    v.create_steps.insert(key.clone(), saved_steps);
                    if saved_base.is_empty() {
                        v.create_bases.remove(&key);
                    } else {
                        v.create_bases.insert(key, saved_base);
                    }
                }
                v.last_thread_project = Some(ThreadProject { host_id, repo });
            })
        });

        let (branch, auto) = match self.dest {
            Destination::NewWorktree => self.branch(cx),
            _ => (String::new(), false),
        };
        let shown_branch = match self.dest {
            Destination::NewWorktree => branch.clone(),
            Destination::Existing => self
                .existing_choices(cx)
                .into_iter()
                .find(|(id, _)| Some(id) == self.existing.as_ref())
                .map(|(_, b)| b)
                .unwrap_or_default(),
            Destination::Main => self.main_branch(cx).unwrap_or_default(),
        };
        let setup = self.dest == Destination::NewWorktree
            && self.run_setup
            && self
                .template
                .as_ref()
                .is_some_and(|t| !t.summary.is_empty());
        let weak = cx.entity().downgrade();
        let progress = CreateProgress(Rc::new(move |stage, st, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| this.on_stage(stage, st, cx));
        }));
        let params = CreateWorktree {
            host_id: self.host_id.clone(),
            repo: self.repo.clone(),
            branch,
            base: (self.dest == Destination::NewWorktree && !base.is_empty()).then_some(base),
            steps: steps.clone(),
            prompt: prompt.clone(),
            setup,
            auto_branch: auto,
            reuse: (self.dest == Destination::Existing)
                .then(|| self.existing.clone())
                .flatten(),
            progress: Some(progress),
        };

        let (host_label, project) = {
            let store = self.state.store.read(cx);
            (
                store.host_label(&self.host_id),
                store
                    .repo(&self.host_id, &self.repo)
                    .map_or_else(|| self.repo.clone(), |r| r.repo.name.clone()),
            )
        };
        let attachments = if self.takes_attachments() {
            self.attachments.clone()
        } else {
            Vec::new()
        };
        let mut rows = self.progress_rows(&host_label, &shown_branch, setup, &steps);
        if !attachments.is_empty() {
            let n = attachments::count_label(&attachments);
            rows.insert(
                1,
                ProgressRow::new(
                    RowKey::Attachments,
                    format!("Upload {n}"),
                    format!("Uploading {n} to {host_label}"),
                    format!("Uploaded {n}"),
                ),
            );
        }
        self.provision = Some(Provision {
            params,
            step_map: (0..steps.len()).collect(),
            all_steps: steps,
            prompt: prompt.clone(),
            attachments,
            uploaded: None,
            title: thread_title(&prompt, &shown_branch),
            context: format!("{project} · {host_label}"),
            project,
            rows,
            running: false,
            error: None,
        });
        self.start(window, cx);
    }

    fn progress_rows(
        &self,
        host: &str,
        branch: &str,
        setup: bool,
        steps: &[CreateStep],
    ) -> Vec<ProgressRow> {
        let mut rows = vec![ProgressRow {
            state: Some(StageState::Done(None)),
            ..ProgressRow::new(
                RowKey::Connect,
                format!("Connect to {host}"),
                format!("Connecting to {host}"),
                format!("Connected to {host}"),
            )
        }];
        let ws = RowKey::Stage(CreateStage::Workspace);
        rows.push(match self.dest {
            Destination::NewWorktree => ProgressRow::new(
                ws,
                "Create worktree".into(),
                format!("Creating worktree {branch}"),
                "Created worktree".into(),
            ),
            Destination::Existing => ProgressRow::new(
                ws,
                "Open worktree".into(),
                "Opening worktree".into(),
                "Worktree ready".into(),
            ),
            Destination::Main => ProgressRow::new(
                ws,
                "Open main checkout".into(),
                "Opening main checkout".into(),
                "Main checkout ready".into(),
            ),
        });
        if setup {
            rows.push(ProgressRow::new(
                RowKey::Stage(CreateStage::Setup),
                "Run worktree setup".into(),
                "Starting worktree setup".into(),
                "Worktree setup started".into(),
            ));
        }
        for (i, s) in steps.iter().enumerate() {
            let key = RowKey::Stage(CreateStage::Step(i));
            rows.push(match step_agent(s.kind) {
                Some(_) => {
                    let a = agent_label(s.kind);
                    ProgressRow::new(
                        key,
                        format!("Start {a}"),
                        format!("Starting {a}"),
                        format!("{a} started"),
                    )
                }
                None => {
                    let c = s.cmd.trim();
                    ProgressRow::new(
                        key,
                        format!("Run {c}"),
                        format!("Starting {c}"),
                        format!("Started {c}"),
                    )
                }
            });
        }
        if steps.is_empty() {
            rows.push(ProgressRow::new(
                RowKey::Stage(CreateStage::Shell),
                "Open a terminal".into(),
                "Opening a terminal".into(),
                "Terminal open".into(),
            ));
        }
        rows
    }

    /// Runs (or retries) the prepared thread.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.provision.as_mut() else {
            return;
        };
        if p.running {
            return;
        }
        p.running = true;
        p.error = None;
        // A retry keeps what already worked.
        for r in &mut p.rows {
            if !matches!(r.state, Some(StageState::Done(_))) {
                r.state = None;
            }
        }
        let params = p.params.clone();
        let pending = PendingThread {
            host_id: params.host_id.clone(),
            repo: params.repo.clone(),
            title: p.title.clone(),
            branch: p
                .rows
                .iter()
                .find_map(|r| match (&r.key, &r.state) {
                    (RowKey::Stage(CreateStage::Workspace), Some(StageState::Done(Some(b)))) => {
                        Some(b.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| params.branch.clone()),
            failed: false,
        };
        // The attachments go up first (again after a failed upload).
        let upload =
            (!p.attachments.is_empty() && p.uploaded.is_none()).then(|| p.attachments.clone());
        self.state
            .layout
            .update(cx, |l, cx| l.set_pending_thread(Some(pending), cx));
        match upload {
            Some(files) => self.upload(&params.host_id, files, window, cx),
            None => self.launch(window, cx),
        }
        cx.notify();
    }

    /// Uploads the attachments to the host, then ends the task with their
    /// paths there and launches; a failure stops before the worktree.
    fn upload(
        &mut self,
        host_id: &str,
        files: Vec<Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_row(RowKey::Attachments, StageState::Running);
        let task = self.state.store.read(cx).upload_attachments(host_id, files);
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |this, window, cx| match r {
                Ok(paths) => {
                    if let Some(p) = this.provision.as_mut() {
                        p.prompt = attachments::prompt_with(&p.prompt, &paths);
                        p.params.prompt = p.prompt.clone();
                        p.uploaded = Some(paths);
                    }
                    this.set_row(RowKey::Attachments, StageState::Done(None));
                    this.launch(window, cx);
                }
                Err(e) => {
                    this.set_row(RowKey::Attachments, StageState::Failed(e.message.clone()));
                    this.failed(format!("Could not upload {}", e.message), cx);
                }
            });
        })
        .detach();
    }

    fn set_row(&mut self, key: RowKey, st: StageState) {
        if let Some(row) = self
            .provision
            .as_mut()
            .and_then(|p| p.rows.iter_mut().find(|r| r.key == key))
        {
            row.state = Some(st);
        }
    }

    /// Creates (or opens) the workspace and starts the steps.
    fn launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.provision.as_ref().map(|p| p.params.clone()) else {
            return;
        };
        let task = self
            .state
            .store
            .update(cx, |s, cx| s.create_worktree_with_steps(params, cx));
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |this, window, cx| match r {
                Ok(()) => this.settle(window, cx),
                Err(e) => this.failed(e.message, cx),
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn on_stage(&mut self, stage: CreateStage, st: StageState, cx: &mut Context<Self>) {
        let Some(p) = self.provision.as_mut() else {
            return;
        };
        let stage = match stage {
            CreateStage::Step(j) => CreateStage::Step(p.step_map.get(j).copied().unwrap_or(j)),
            s => s,
        };
        if let (CreateStage::Workspace, StageState::Done(Some(b))) = (stage, &st) {
            let b = b.clone();
            self.state.layout.update(cx, |l, cx| {
                if let Some(mut t) = l.pending_thread.clone() {
                    t.branch = b;
                    l.set_pending_thread(Some(t), cx);
                }
            });
        }
        if let Some(row) = p.rows.iter_mut().find(|r| r.key == RowKey::Stage(stage)) {
            row.state = Some(st);
        }
        cx.notify();
    }

    fn failed(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(p) = self.provision.as_mut() {
            p.running = false;
            p.error = Some(message);
        }
        self.state.layout.update(cx, |l, cx| {
            if let Some(mut t) = l.pending_thread.clone() {
                t.failed = true;
                l.set_pending_thread(Some(t), cx);
            }
        });
        cx.notify();
    }

    /// The store is through: ready, unless a launch step (or the fallback
    /// shell) failed. Then the draft and the error stay, and Retry runs only
    /// the steps that didn't start, in the workspace that now exists. (A
    /// failed setup doesn't hold the thread back: the store toasts it and
    /// can't re-run it in an existing worktree.)
    pub(crate) fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.provision.as_ref() else {
            return;
        };
        let failure = p.rows.iter().find_map(|r| match (&r.key, &r.state) {
            (
                RowKey::Stage(CreateStage::Step(_) | CreateStage::Shell),
                Some(StageState::Failed(e)),
            ) => Some(format!("{}: {e}", r.todo)),
            _ => None,
        });
        let Some(message) = failure else {
            return self.finish(window, cx);
        };
        let workspace = self.created_workspace(cx);
        if let Some(p) = self.provision.as_mut() {
            let done = |i: usize| {
                p.rows.iter().any(|r| {
                    r.key == RowKey::Stage(CreateStage::Step(i))
                        && matches!(r.state, Some(StageState::Done(_)))
                })
            };
            let left: Vec<usize> = (0..p.all_steps.len()).filter(|&i| !done(i)).collect();
            // The task goes to the first agent: only if that one is retried.
            let first_agent = p
                .all_steps
                .iter()
                .position(|s| step_agent(s.kind).is_some());
            p.params.prompt = if first_agent.is_some_and(|f| left.contains(&f)) {
                p.prompt.clone()
            } else {
                String::new()
            };
            p.params.steps = left.iter().map(|&i| p.all_steps[i].clone()).collect();
            p.step_map = left;
            if let Some(id) = workspace {
                p.params.reuse = Some(id);
                p.params.branch.clear();
                p.params.setup = false;
            }
        }
        self.failed(message, cx);
    }

    /// The worktree this run created or opened (its id), from the
    /// workspace row's branch.
    fn created_workspace(&self, cx: &App) -> Option<String> {
        let p = self.provision.as_ref()?;
        if let Some(id) = &p.params.reuse {
            return Some(id.clone());
        }
        let branch = p.rows.iter().find_map(|r| match (&r.key, &r.state) {
            (RowKey::Stage(CreateStage::Workspace), Some(StageState::Done(Some(b)))) => {
                Some(b.clone())
            }
            _ => None,
        })?;
        let store = self.state.store.read(cx);
        store
            .worktrees_of(&p.params.host_id)
            .into_iter()
            .find(|w| w.repo.0 == p.params.repo && worktree_branch(w) == branch)
            .map(|w| w.id.0.clone())
    }

    /// Ready: the store opened the worktree's tabs; a fresh draft for next
    /// time, and the composer closes.
    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.provision = None;
        self.attachments.clear();
        self.touched_prompt = false;
        self.branch_open = false;
        let (h, r) = (self.host_id.clone(), self.repo.clone());
        self.pick(&h, &r, window, cx);
        self.state.layout.update(cx, |l, cx| {
            l.set_pending_thread(None, cx);
            l.set_new_thread(None, cx);
        });
    }

    /// Retry after a failure.
    pub fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(window, cx);
    }

    /// Back to the draft after a failure (the sidebar drops the thread).
    pub fn back_to_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_provisioning() {
            return;
        }
        self.provision = None;
        self.state
            .layout
            .update(cx, |l, cx| l.set_pending_thread(None, cx));
        self.focus(window, cx);
        cx.notify();
    }
}

// ── Rendering ───────────────────────────────────────────────────────────────

/// A compact picker (`.chip`): an outlined button whose content is given.
fn chip(id: impl Into<SharedString>, cx: &App) -> Button {
    let id: SharedString = id.into();
    let sel = id.to_string();
    Button::new(id)
        .outline()
        .small()
        .debug_selector(move || sel)
        .text_color(cx.palette().soft)
}

fn chip_body(lead: Option<AnyElement>, label: impl Into<SharedString>, cx: &App) -> Div {
    let p = cx.palette();
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(kit::theme::text::XS)
        .children(lead)
        .child(div().max_w(px(220.)).truncate().child(label.into()))
        .child(icon(IconName::ChevronDown, 12., p.dim))
}

/// A two-line menu option: title, description, a check when picked.
fn option_row(
    sel: String,
    glyph: IconName,
    title: &'static str,
    detail: String,
    checked: bool,
) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        let sel = sel.clone();
        div()
            .debug_selector(move || sel)
            .flex_1()
            .py(px(4.))
            .flex()
            .items_start()
            .gap(px(10.))
            .child(div().pt(px(2.)).child(icon(glyph, 15., p.quiet)))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(kit::theme::text::SM)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.body)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(kit::theme::text::XS)
                            .text_color(p.quiet)
                            .child(detail.clone()),
                    ),
            )
            .when(checked, |d| d.child(icon(IconName::Check, 14., p.link)))
    })
}

impl NewThreadView {
    fn agent_glyph(kind: StepKind, size: f32, cx: &App) -> AnyElement {
        let name = step_agent(kind).map(|a| a.as_str());
        agent_logo(name, size, cx).unwrap_or_else(|| {
            icon(IconName::Terminal, size, cx.palette().quiet).into_any_element()
        })
    }

    /// The draft's attachments under the task: an icon, the name, ×.
    fn attachment_chips(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.attachments.is_empty() || !self.takes_attachments() {
            return None;
        }
        let p = cx.palette().clone();
        let chips = self.attachments.iter().map(|a| {
            let id = a.id;
            let sel = format!("nt-attachment:{}", a.name);
            div()
                .debug_selector(move || sel)
                .h(px(24.))
                .max_w(px(240.))
                .pl(px(8.))
                .pr(px(2.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(kit::theme::radius::MD)
                .border_1()
                .border_color(p.border)
                .bg(p.muted)
                .text_size(kit::theme::text::XS)
                .text_color(p.soft)
                .child(icon(
                    if a.is_image() {
                        IconName::FileImage
                    } else {
                        IconName::FileText
                    },
                    12.,
                    p.quiet,
                ))
                .child(div().min_w_0().truncate().child(a.name.clone()))
                .child(
                    icon_button(
                        SharedString::from(format!("nt-attachment-remove:{id}")),
                        IconName::X,
                        12.,
                        "Remove",
                        cx,
                    )
                    .debug_selector({
                        let s = format!("nt-attachment-remove:{}", a.name);
                        move || s
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(id, cx))),
                )
        });
        Some(
            div()
                .debug_selector(|| "nt-attachments".into())
                .px(px(12.))
                .pt(px(6.))
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(chips.collect::<Vec<_>>()),
        )
    }

    fn agent_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.agent;
        let this = cx.entity().downgrade();
        chip("nt-agent", cx)
            .ghost()
            .child(chip_body(
                Some(Self::agent_glyph(current, 14., cx)),
                agent_label(current),
                cx,
            ))
            .dropdown_menu_with_anchor(gpui::Anchor::BottomLeft, move |mut m: PopupMenu, _, _| {
                m = m.min_w(px(170.)).item(PopupMenuItem::label("Agent"));
                for &(kind, label) in &STEP_KINDS {
                    let this = this.clone();
                    m = m.item(
                        menu_row(
                            label,
                            (kind == current).then_some(IconName::Check),
                            false,
                            false,
                        )
                        .on_click(move |_, window, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.set_agent(kind, cx);
                                v.focus(window, cx);
                            });
                        }),
                    );
                }
                m
            })
    }

    fn context_row(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let repos = git_repos(store, &self.host_id);
        let name = repos
            .iter()
            .find(|(id, _)| *id == self.repo)
            .map_or_else(|| "Pick a project".to_owned(), |(_, n)| n.clone());
        let host_label = store.host_label(&self.host_id);
        // A host without this project says so: picking it switches project.
        let current_name = repos
            .iter()
            .find(|(id, _)| *id == self.repo)
            .map(|(_, n)| n.clone());
        let hosts: Vec<(String, String, bool)> = store
            .host_order
            .iter()
            .map(|h| {
                let label = store.host_label(h);
                let missing = h != &self.host_id
                    && store.is_connected(h)
                    && current_name
                        .as_ref()
                        .is_some_and(|n| !git_repos(store, h).iter().any(|(_, m)| m == n));
                let label = match (&current_name, missing) {
                    (Some(n), true) => format!("{label} · no {n} there"),
                    _ => label,
                };
                (h.clone(), label, store.is_connected(h))
            })
            .collect();
        let main = self.main_branch(cx).unwrap_or_else(|| "main".into());
        let existing = self.existing_choices(cx);
        let this = cx.entity().downgrade();

        let current_repo = self.repo.clone();
        let host_id = self.host_id.clone();
        let w = this.clone();
        let project = chip("nt-project", cx)
            .child(chip_body(
                Some(project_tile(&name, 12., cx).into_any_element()),
                name.clone(),
                cx,
            ))
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut m: PopupMenu, _, _| {
                m = m.min_w(px(200.)).item(PopupMenuItem::label("Project"));
                if repos.is_empty() {
                    m = m.item(
                        menu_row("No git projects on this host", None, false, true).disabled(true),
                    );
                }
                for (id, n) in &repos {
                    let (w, h, id2) = (w.clone(), host_id.clone(), id.clone());
                    m = m.item(
                        menu_row(
                            n.clone(),
                            (*id == current_repo).then_some(IconName::Check),
                            false,
                            false,
                        )
                        .on_click(move |_, window, cx| {
                            let _ = w.update(cx, |v, cx| {
                                v.pick(&h, &id2, window, cx);
                                v.focus(window, cx);
                            });
                        }),
                    );
                }
                m
            });

        let current_host = self.host_id.clone();
        let w = this.clone();
        let host = chip("nt-host", cx)
            .child(chip_body(
                Some(icon(IconName::Server, 13., p.quiet).into_any_element()),
                host_label,
                cx,
            ))
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut m: PopupMenu, _, _| {
                m = m.min_w(px(200.)).item(PopupMenuItem::label("Host"));
                for (id, label, connected) in &hosts {
                    let (w, id2) = (w.clone(), id.clone());
                    let text = if *connected {
                        label.clone()
                    } else {
                        format!("{label} (not connected)")
                    };
                    m = m.item(
                        menu_row(
                            text,
                            (*id == current_host).then_some(IconName::Check),
                            false,
                            !connected,
                        )
                        .disabled(!connected)
                        .on_click(move |_, window, cx| {
                            let _ = w.update(cx, |v, cx| v.pick_host(&id2, window, cx));
                        }),
                    );
                }
                m
            });

        let dest = self.dest;
        let w = this.clone();
        let has_existing = !existing.is_empty();
        let where_ = chip("nt-dest", cx)
            .child(chip_body(
                Some(
                    icon(
                        if dest == Destination::NewWorktree {
                            IconName::GitBranch
                        } else {
                            IconName::Folder
                        },
                        13.,
                        p.quiet,
                    )
                    .into_any_element(),
                ),
                dest.label(),
                cx,
            ))
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut m: PopupMenu, _, _| {
                m = m.min_w(px(300.)).item(PopupMenuItem::label("Workspace"));
                let opts = [
                    (
                        Destination::NewWorktree,
                        IconName::GitBranch,
                        "Start in an isolated worktree".to_owned(),
                        true,
                    ),
                    (
                        Destination::Existing,
                        IconName::Folder,
                        if has_existing {
                            "Continue in one of the project's worktrees".to_owned()
                        } else {
                            "This project has no other worktrees".to_owned()
                        },
                        has_existing,
                    ),
                    (
                        Destination::Main,
                        IconName::Folder,
                        format!("Work in the project directory, on {main}"),
                        true,
                    ),
                ];
                for (d, glyph, detail, enabled) in opts {
                    let w = w.clone();
                    m = m.item(
                        option_row(
                            format!("nt-dest:{d:?}"),
                            glyph,
                            d.label(),
                            detail,
                            d == dest,
                        )
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            let _ = w.update(cx, |v, cx| {
                                v.set_destination(d, cx);
                                v.focus(window, cx);
                            });
                        }),
                    );
                }
                m
            });

        let picked = self.existing.clone();
        let w = this.clone();
        let existing_chip = (dest == Destination::Existing).then(|| {
            let label = existing
                .iter()
                .find(|(id, _)| Some(id) == picked.as_ref())
                .map_or_else(|| "Pick a worktree".to_owned(), |(_, b)| b.clone());
            chip("nt-existing", cx)
                .child(chip_body(None, label, cx))
                .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut m: PopupMenu, _, _| {
                    m = m.min_w(px(220.)).item(PopupMenuItem::label("Worktree"));
                    for (id, b) in &existing {
                        let (w, id2) = (w.clone(), id.clone());
                        m = m.item(
                            menu_row(
                                b.clone(),
                                (Some(id) == picked.as_ref()).then_some(IconName::Check),
                                false,
                                false,
                            )
                            .on_click(move |_, window, cx| {
                                let _ = w.update(cx, |v, cx| {
                                    v.set_existing(&id2, cx);
                                    v.focus(window, cx);
                                });
                            }),
                        );
                    }
                    m
                })
        });

        div()
            .debug_selector(|| "nt-context".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(project)
            .child(host)
            .child(where_)
            .children(existing_chip)
    }

    /// The line under the pickers: where it runs and on which branch.
    fn hint(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let line = div()
            .debug_selector(|| "nt-hint".into())
            .min_h(px(20.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::XS)
            .text_color(p.quiet);
        let mono = |s: String, c| {
            div()
                .font_family(kit::theme::MONO_FONT)
                .text_size(kit::theme::text::XXS)
                .text_color(c)
                .child(s)
        };
        match self.dest {
            Destination::NewWorktree => {
                let (name, auto) = self.branch(cx);
                let base = self.base(cx);
                let open = self.branch_open;
                let (dim, body) = (p.dim, p.body);
                line.child(icon(IconName::GitBranch, 13., p.dim))
                    .child(format!(
                        "From {}",
                        if base.is_empty() { "HEAD" } else { &base }
                    ))
                    .child("·")
                    .child(mono(name, p.soft))
                    .when(auto, |d| {
                        d.child(div().text_color(p.dim).child("auto-named"))
                    })
                    .child(
                        div()
                            .id("nt-branch-edit")
                            .debug_selector(|| "nt-branch-edit".into())
                            .text_color(dim)
                            .underline()
                            .cursor_pointer()
                            .hover(move |s| s.text_color(body))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_branch_edit(cx)))
                            .child(if open { "Done" } else { "Edit" }),
                    )
            }
            Destination::Existing => {
                let b = self
                    .existing_choices(cx)
                    .into_iter()
                    .find(|(id, _)| Some(id) == self.existing.as_ref())
                    .map(|(_, b)| b);
                line.child(icon(IconName::Folder, 13., p.dim))
                    .child("Reuses the worktree")
                    .children(b.map(|b| mono(b, p.soft)))
                    .child("· its open tabs stay")
            }
            Destination::Main => {
                let b = self.main_branch(cx).unwrap_or_default();
                line.child(icon(IconName::TriangleAlert, 13., p.status_wait))
                    .child("Works directly in the project directory, on")
                    .child(mono(b, p.status_wait))
                    .child("· no new worktree")
            }
        }
    }

    /// "A thread is already working in …" with Start anyway.
    fn share_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (place, title) = self.share_unconfirmed(cx)?;
        let p = cx.palette().clone();
        let (wait, body) = (p.status_wait, p.body);
        Some(
            div()
                .debug_selector(|| "nt-shared".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .text_size(kit::theme::text::XS)
                .text_color(p.quiet)
                .child(icon(IconName::TriangleAlert, 13., wait))
                .child(format!("A thread is already working in {place}:"))
                .child(div().text_color(p.soft).child(title))
                .child(
                    div()
                        .id("nt-share-anyway")
                        .debug_selector(|| "nt-share-anyway".into())
                        .text_color(wait)
                        .underline()
                        .cursor_pointer()
                        .hover(move |s| s.text_color(body))
                        .on_click(cx.listener(|this, _, w, cx| this.start_anyway(w, cx)))
                        .child("Start anyway"),
                ),
        )
    }

    fn field(&self, label: &'static str, input: &Entity<InputState>, cx: &App) -> Div {
        let p = cx.palette();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .text_size(kit::theme::text::XXS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.quiet)
                    .child(label),
            )
            .child(
                Input::new(input)
                    .min_h(px(28.))
                    .max_h(px(28.))
                    .px(px(8.))
                    .bg(p.field)
                    .font_family(kit::theme::MONO_FONT)
                    .text_size(kit::theme::text::XS),
            )
    }

    fn branch_fields(&self, cx: &App) -> Div {
        let p = cx.palette();
        div()
            .debug_selector(|| "nt-branch-fields".into())
            .p(px(10.))
            .flex()
            .gap(px(10.))
            .rounded(kit::theme::radius::LG)
            .border_1()
            .border_color(p.border)
            .child(self.field("Base branch", &self.base_input, cx))
            .child(self.field("Branch name (optional)", &self.branch_input, cx))
    }

    fn launch_config(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let open = self.config_open;
        let (hover, body) = (p.hover, p.body);
        let commands = self.commands();
        let toggle = div()
            .id("nt-config")
            .debug_selector(|| "nt-config".into())
            .h(px(32.))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .rounded(kit::theme::radius::MD)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_size(kit::theme::text::SM)
            .text_color(p.soft)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_config(cx)))
            .child(icon(IconName::Settings, 14., p.quiet))
            .child("Launch configuration")
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "nt-config-summary".into())
                    .text_size(kit::theme::text::XS)
                    .text_color(p.quiet)
                    .child(launch_summary(self.agent, &commands)),
            )
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                14.,
                p.dim,
            ));
        let section = div()
            .mt(px(16.))
            .pt(px(8.))
            .border_t_1()
            .border_color(p.border_subtle)
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(toggle);
        if !open {
            return section;
        }
        let label = |t: &'static str| {
            div()
                .text_size(kit::theme::text::XXS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.quiet)
                .child(t)
        };
        let current = self.agent;
        let seg = STEP_KINDS.iter().map(|&(k, l)| {
            let on = k == current;
            div()
                .id(SharedString::from(format!("nt-agent-seg:{l}")))
                .debug_selector(move || format!("nt-agent-seg:{l}"))
                .flex_1()
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded(px(5.))
                .text_size(kit::theme::text::XS)
                .cursor_pointer()
                .when(on, |d| d.bg(p.field).text_color(p.body))
                .when(!on, |d| d.text_color(p.quiet))
                .on_click(cx.listener(move |this, _, _, cx| this.set_agent(k, cx)))
                .child(l)
        });
        let (muted, destructive) = (p.muted, p.destructive);
        let rows = self.commands.iter().enumerate().map(|(i, row)| {
            let lead = match step_agent(row.step.kind) {
                Some(_) => Self::agent_glyph(row.step.kind, 13., cx),
                None => icon(IconName::Terminal, 13., p.quiet).into_any_element(),
            };
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(lead)
                .child(
                    div().min_w_0().flex_1().child(
                        Input::new(&row.input)
                            .min_h(px(28.))
                            .max_h(px(28.))
                            .px(px(8.))
                            .bg(p.field)
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XS),
                    ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("nt-cmd-remove:{i}")))
                        .debug_selector(move || format!("nt-cmd-remove:{i}"))
                        .size(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(muted).text_color(destructive))
                        .tooltip(crate::views::chrome::tooltip("Remove command"))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_command(i, cx)))
                        .child(icon(IconName::X, 13., p.quiet)),
                )
        });
        let add_hover = p.veil(77. / 255.);
        let add = div()
            .id("nt-add-command")
            .debug_selector(|| "nt-add-command".into())
            .h(px(26.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(5.))
            .border_1()
            .border_dashed()
            .border_color(p.veil(41. / 255.))
            .px(px(9.))
            .text_size(kit::theme::text::XS)
            .text_color(p.quiet)
            .cursor_pointer()
            .hover(move |s| s.border_color(add_hover).text_color(body))
            .on_click(cx.listener(|this, _, w, cx| this.add_command(w, cx)))
            .child(icon(IconName::Plus, 12., p.quiet))
            .child("Add command");
        let setup = self
            .template
            .as_ref()
            .map(|t| t.summary.clone())
            .filter(|s| !s.is_empty() && self.dest == Destination::NewWorktree);
        let run_setup = self.run_setup;
        let save = self.save;
        let name = self
            .state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .map_or_else(|| "this project".to_owned(), |r| r.repo.name.clone());
        let check_line = |id: &'static str, checked: bool, text: String| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(kit::theme::text::XS)
                .text_color(p.quiet)
                .cursor_pointer()
                .child(small_check(checked, cx))
                .child(div().min_w_0().truncate().child(text))
        };
        section.child(
            div()
                .debug_selector(|| "nt-config-body".into())
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .rounded(kit::theme::radius::LG)
                .border_1()
                .border_color(p.border)
                .bg(p.card)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(label("Agent"))
                        .child(
                            div()
                                .flex()
                                .gap(px(3.))
                                .p(px(3.))
                                .rounded(kit::theme::radius::MD)
                                .bg(p.muted)
                                .children(seg),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Additional startup commands (each in its own tab)"))
                        .children(rows)
                        .child(div().flex().child(add)),
                )
                .children(setup.map(|s| {
                    check_line(
                        "nt-setup",
                        run_setup,
                        format!("Run the worktree setup: {s}"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_setup = !this.run_setup;
                        cx.notify();
                    }))
                }))
                .child(
                    check_line("nt-save", save, format!("Save as default for {name}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_save(!save, cx))),
                ),
        )
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let blocker = self.blocker(cx);
        let can = blocker.is_none();
        let tip = blocker
            .clone()
            .unwrap_or_else(|| "Start thread (⌘↩)".into());
        let start = Button::new("nt-start")
            .debug_selector(|| "nt-start".into())
            .primary_disabled(!can, cx)
            .icon(button_icon(IconName::ArrowUp))
            .w(px(32.))
            .h(px(32.))
            .tooltip(tip)
            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)));
        let takes = self.takes_attachments();
        let this = cx.entity().downgrade();
        let ring = p.ring;
        let card = div()
            .debug_selector(|| "nt-card".into())
            .rounded(kit::theme::radius::XL)
            .border_1()
            .border_color(p.border_strong)
            .bg(p.card)
            // Files dropped from the Finder go with the task.
            .when(takes, |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.border_color(ring))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        let paths = paths.paths().iter().map(|p| p.display().to_string());
                        this.attach_files(paths.collect(), cx);
                    }))
            })
            .child(
                div().px(px(14.)).pt(px(12.)).child(
                    Textarea::new(&self.prompt)
                        .appearance(false)
                        .text_size(kit::theme::text::BASE)
                        .line_height(px(22.))
                        .on_paste(move |item, _, cx| {
                            this.update(cx, |v, cx| v.paste(item, cx)).unwrap_or(false)
                        }),
                ),
            )
            .children(self.attachment_chips(cx))
            .child(
                div()
                    .px(px(10.))
                    .pb(px(10.))
                    .pt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .when(takes, |d| {
                                d.child(
                                    icon_button(
                                        "nt-attach",
                                        IconName::Paperclip,
                                        14.,
                                        "Attach files or images (or drop, or paste them)",
                                        cx,
                                    )
                                    .debug_selector(|| "nt-attach".into())
                                    .on_click(cx.listener(|this, _, w, cx| this.pick_files(w, cx))),
                                )
                            })
                            .child(self.agent_picker(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(kbd("⌘↩", cx))
                            .child(start),
                    ),
            );
        let name_error = (self.dest == Destination::NewWorktree)
            .then(|| {
                self.branch_edit
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .and_then(branch_name_error)
                    .map(str::to_owned)
            })
            .flatten();
        let step_err = step_error(&self.steps());
        div()
            .debug_selector(|| "nt-composer".into())
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(30.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.body)
                            .child("What are we working on?"),
                    )
                    .child(
                        div()
                            .text_size(kit::theme::text::SM)
                            .text_color(p.quiet)
                            .child("Start a new thread: an agent in its own workspace."),
                    ),
            )
            .child(card)
            .child(div().mt(px(12.)).child(self.context_row(cx)))
            .children(self.host_note.clone().map(|note| {
                div()
                    .debug_selector(|| "nt-host-note".into())
                    .mt(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(kit::theme::text::XS)
                    .text_color(p.quiet)
                    .child(icon(IconName::ArrowRightLeft, 12., p.quiet))
                    .child(note)
            }))
            .child(div().mt(px(10.)).child(self.hint(cx)))
            .when(
                self.branch_open && self.dest == Destination::NewWorktree,
                |d| d.child(div().mt(px(8.)).child(self.branch_fields(cx))),
            )
            .children(self.share_warning(cx).map(|w| div().mt(px(8.)).child(w)))
            .children([name_error, step_err].into_iter().flatten().map(|e| {
                div()
                    .mt(px(6.))
                    .text_size(kit::theme::text::XS)
                    .text_color(p.status_err_text)
                    .child(e)
            }))
            .child(self.launch_config(cx))
    }

    fn render_progress(&self, prov: &Provision, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let rows = prov.rows.iter().enumerate().map(|(i, r)| {
            let (glyph, color): (AnyElement, _) = match &r.state {
                Some(StageState::Done(_)) => (
                    icon(IconName::Check, 15., p.status_ok).into_any_element(),
                    p.body,
                ),
                Some(StageState::Running) => (
                    Spinner::new().small().color(p.link).into_any_element(),
                    p.body,
                ),
                Some(StageState::Failed(_)) => (
                    icon(IconName::TriangleAlert, 15., p.status_err_text).into_any_element(),
                    p.body,
                ),
                None => (ring_glyph(12., cx).into_any_element(), p.dim),
            };
            let detail = match &r.state {
                Some(StageState::Done(Some(b))) => Some(b.clone()),
                _ => None,
            };
            let err = match &r.state {
                Some(StageState::Failed(e)) => Some(e.clone()),
                _ => None,
            };
            let state = match &r.state {
                None => "todo",
                Some(StageState::Running) => "running",
                Some(StageState::Done(_)) => "done",
                Some(StageState::Failed(_)) => "failed",
            };
            div()
                .debug_selector(move || format!("nt-row:{i}:{state}"))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .text_size(kit::theme::text::SM)
                        .text_color(color)
                        .child(
                            div()
                                .size(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(glyph),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(r.text().to_owned()),
                        )
                        .children(detail.map(|b| {
                            div()
                                .flex_none()
                                .font_family(kit::theme::MONO_FONT)
                                .text_size(kit::theme::text::XXS)
                                .text_color(p.quiet)
                                .child(b)
                        })),
                )
                .children(err.map(|e| {
                    div()
                        .pl(px(26.))
                        .text_size(kit::theme::text::XS)
                        .text_color(p.status_err_text)
                        .child(e)
                }))
        });
        let subtitle = if prov.running {
            "Preparing the workspace… its tabs open here when it's ready; you can keep working meanwhile."
        } else if prov.error.is_some() {
            "The thread couldn't start."
        } else {
            "Ready."
        };
        div()
            .debug_selector(|| "nt-progress".into())
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .text_size(kit::theme::text::XS)
                    .text_color(p.quiet)
                    .child(project_tile(&prov.project, 12., cx))
                    .child(prov.context.clone()),
            )
            .child(
                div()
                    .mt(px(14.))
                    .text_size(px(22.))
                    .line_height(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.body)
                    .child(prov.title.clone()),
            )
            .child(
                div()
                    .mt(px(4.))
                    .mb(px(24.))
                    .text_size(kit::theme::text::SM)
                    .text_color(p.quiet)
                    .child(subtitle),
            )
            .child(div().flex().flex_col().gap(px(14.)).children(rows))
            .children(prov.error.clone().map(|e| {
                div()
                    .debug_selector(|| "nt-error".into())
                    .mt(px(20.))
                    .text_size(kit::theme::text::XS)
                    .text_color(p.status_err_text)
                    .child(e)
            }))
            .when(!prov.running, |d| {
                d.child(
                    div()
                        .mt(px(20.))
                        .flex()
                        .gap(px(8.))
                        .child(
                            Button::new("nt-retry")
                                .debug_selector(|| "nt-retry".into())
                                .map(crate::views::dialogs::md_button)
                                .primary()
                                .icon(button_icon(IconName::RotateCw))
                                .label("Retry")
                                .on_click(cx.listener(|this, _, w, cx| this.retry(w, cx))),
                        )
                        .child(
                            Button::new("nt-back")
                                .debug_selector(|| "nt-back".into())
                                .map(crate::views::dialogs::md_button)
                                .outline()
                                .label("Back to composer")
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.back_to_composer(w, cx)),
                                ),
                        ),
                )
            })
    }
}

impl Render for NewThreadView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let body = match self.provision.clone() {
            Some(prov) => self.render_progress(&prov, cx),
            None => self.render_composer(cx),
        };
        div()
            .id("new-thread")
            .debug_selector(|| "new-thread".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .bg(p.background)
            .flex()
            .flex_col()
            .items_center()
            .px(px(40.))
            .pb(px(48.))
            // A fixed top, so opening the launch configuration or the
            // branch fields grows the view downwards instead of moving it.
            .child(div().flex_none().h(px(120.)))
            .child(div().w_full().max_w(px(600.)).child(body))
    }
}
