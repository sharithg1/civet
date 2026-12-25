//! The experimental threads view's "New thread" (`threadsSidebar` pref): a
//! page in place of the work area, the chat before its first message (the
//! classic sidebar keeps the "New worktree" dialog). Going to any thread or
//! tab leaves it, and the draft stays.
//!
//! What to do goes in the box; where and how is one sentence under it,
//! "Claude works on civet in a new worktree on This Mac.", whose underlined
//! words are pickers: the agent (once more than one has a chat,
//! [`CHAT_AGENTS`]; the others run in tabs), the project (one entry per project, whatever hosts have it), where it runs
//! (a new worktree, one of the project's, or its original checkout, only
//! ever when picked) and the machine. The line under it says exactly which
//! branch or directory that is. A folder project or a workspace has no
//! worktrees: the thread runs in its root. A new worktree's branch gets a
//! random name unless one is typed (`civet_proto::worktree_name`).
//!
//! Task / Ask on top: an Ask (⇧⌘N opens the composer on it) is a question,
//! answered read-only in the original checkout (`Store::start_ask`).
//!
//! "Options" edits the branch and its base, the startup commands, the
//! worktree template's setup, and "Save as default for <project>" (steps
//! and base, `create_steps` / `create_bases`). ↩ (⇧↩ is a new line) or the button starts it
//! through `Store::create_worktree_with_steps`; on a disconnected machine
//! it reconnects first.
//!
//! Then the page shows the store's real stages as they start and end, with
//! the thread listed on top of the sidebar (`Layout::pending_thread`).
//! Ready: the composer closes on the new thread, unless it was hidden
//! meanwhile (the user is elsewhere: the thread is just listed). A failure
//! shows its error with Retry and Back, and for a branch that exists
//! already a retry under the next free name. The draft stays while the
//! composer is away.
//!
//! Files and images can go with the task (`logic::attachments`): Attach
//! picks them, a drop from the Finder adds them, and ⌘V in the task pastes
//! a screenshot or files copied in the Finder. They show as chips under the
//! task (× removes one), and upload to the thread's host as its first
//! progress step; their paths there end the task the agent gets. A plain
//! terminal takes none (it gets no task).
//!
//! A thread in an existing worktree or the original checkout where another
//! Task is working or waiting (`sidebar::threads::busy_task`; Asks are
//! read-only and don't count) is warned about: ⌘↩ then switches to a new
//! worktree, and only "Start anyway" shares the checkout.

use std::collections::HashSet;
use std::rc::Rc;

use civet_client::events::RepoKind;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClipboardEntry, ClipboardItem, Context, Div, Entity, ExternalPaths,
    FocusHandle, FontWeight, HighlightStyle, Hsla, KeyDownEvent, PathPromptOptions, SharedString,
    Stateful, StyledText, Subscription, Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::spinner::Spinner;

use super::new_worktree_dialog::{
    STEP_KINDS, default_steps, small_check, step_error, switched_cmd,
};
use super::sidebar::stubs::{self, TemplateDefaults};
use super::sidebar::threads::{busy_task, last_thread_in, project_home};
use crate::app_state::AppState;
use crate::logic::attachments::{self, Attachment};
use crate::logic::branch_name::{branch_name_error, free_branch};
use crate::logic::file_drop::clipboard_image_name;
use crate::logic::worktree_view::{short_path, worktree_branch};
use crate::models::layout::{NewWorktreeRequest, PendingThread, WorktreeRef};
use crate::models::prefs::{
    AgentKind, CreateStep, PrefValues, StepKind, ThreadProject, step_agent,
};
use crate::models::store::{
    CreateProgress, CreateStage, CreateWorktree, StageState, Store, is_folder_repo, wt_key,
};
use crate::models::templates::has_worktree_templates;
use crate::theme::{ActivePalette as _, ButtonDisabledExt as _};
use crate::views::chrome::{
    IconName, agent_logo, icon, icon_button, kbd, project_tile, ring_glyph,
};

const TASK_HINT: &str = "What should it do?";
const ASK_HINT: &str = "What do you want to know?";

/// Where the thread runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// A new worktree from the base branch (the default).
    NewWorktree,
    /// One of the project's worktrees.
    Existing,
    /// The project directory itself, on its current branch (a folder
    /// project's or workspace's root).
    Main,
}

/// The agents a thread can be: those Civet has a chat for.
pub const CHAT_AGENTS: [StepKind; 1] = [StepKind::Agent];

/// How wide the page's column is.
const PAGE_WIDTH: f32 = 720.;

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

/// What the sentence calls the agent.
pub fn agent_words(kind: StepKind) -> &'static str {
    match step_agent(kind) {
        Some(_) => agent_label(kind),
        None => "Plain terminal",
    }
}

/// What the sentence says the agent does with the project.
pub fn sentence_verb(ask: bool, agent: StepKind, git: bool) -> &'static str {
    if ask {
        "reads"
    } else if step_agent(agent).is_none() {
        "opens in"
    } else if git {
        "works on"
    } else {
        "works in"
    }
}

/// "a, b and c".
pub fn name_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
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

fn setup_row() -> ProgressRow {
    ProgressRow::new(
        RowKey::Stage(CreateStage::Setup),
        "Run setup steps".into(),
        "Starting setup steps".into(),
        "Setup steps started".into(),
    )
}

/// A thread being prepared (or failed).
#[derive(Debug, Clone)]
pub struct Provision {
    params: CreateWorktree,
    /// An Ask, and the agent that answers it.
    ask: Option<AgentKind>,
    /// The branch it runs on, as the sidebar lists it (none for an Ask or
    /// a folder).
    branch: String,
    /// The host was away, and with it whether the project has a template:
    /// the setup is decided once it is back.
    setup_unknown: bool,
    /// It failed because the (typed) branch exists already.
    branch_taken: bool,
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
    /// A question, answered read-only, instead of a task.
    ask: bool,
    options_open: bool,
    save: bool,
    run_setup: bool,
    /// Run the thread's servers once it is ready.
    run_servers: bool,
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
    focus: FocusHandle,
    drag: kit::chrome::WindowDrag,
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

/// A project in the sentence's picker: the same one (name and kind) on
/// several hosts is one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOption {
    pub name: String,
    pub kind: RepoKind,
    pub path: String,
    /// Where it is: (host, repo), in the hosts' order.
    pub places: Vec<(String, String)>,
}

impl ProjectOption {
    /// Its repo on `host`.
    pub fn on(&self, host: &str) -> Option<&str> {
        self.places
            .iter()
            .find(|(h, _)| h == host)
            .map(|(_, r)| r.as_str())
    }
}

/// Every host's projects. Two of one name on the same host stay apart.
pub fn project_options(store: &Store) -> Vec<ProjectOption> {
    let mut out: Vec<ProjectOption> = Vec::new();
    for h in &store.host_order {
        for r in store.repos.get(h).into_iter().flatten() {
            let place = (h.clone(), r.repo.id.0.clone());
            match out
                .iter_mut()
                .find(|o| o.name == r.repo.name && o.kind == r.kind && o.on(h).is_none())
            {
                Some(o) => o.places.push(place),
                None => out.push(ProjectOption {
                    name: r.repo.name.clone(),
                    kind: r.kind,
                    path: r.repo.path.clone(),
                    places: vec![place],
                }),
            }
        }
    }
    out
}

impl NewThreadView {
    pub fn new(
        req: &NewWorktreeRequest,
        ask: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = AppState::global(cx).clone();
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 16)
                .submit_on_enter(true)
                .placeholder(TASK_HINT)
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
                    InputEvent::PressEnter { shift: true, .. } => {}
                    // ↩ alone starts nothing empty.
                    InputEvent::PressEnter { secondary, .. }
                        if *secondary || !this.prompt_text(cx).trim().is_empty() =>
                    {
                        this.submit(window, cx)
                    }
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
            ask: false,
            options_open: false,
            save: false,
            run_setup: true,
            run_servers: false,
            template: None,
            touched_steps: false,
            touched_prompt: false,
            share_anyway: None,
            provision: None,
            attachments: Vec::new(),
            attachment_id: 0,
            focus: cx.focus_handle(),
            drag: kit::chrome::WindowDrag::new(),
            _subs: subs,
        };
        this.open(req, ask, window, cx);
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

    /// A question rather than a task.
    pub fn is_ask(&self) -> bool {
        self.ask
    }

    /// Whether the keys go to the composer (a pane beside it can have
    /// them while it shows).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    fn kind(&self, cx: &App) -> RepoKind {
        self.state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .map_or(RepoKind::Git, |r| r.kind)
    }

    fn is_git(&self, cx: &App) -> bool {
        self.kind(cx) == RepoKind::Git
    }

    fn project_name(&self, cx: &App) -> Option<String> {
        self.state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .map(|r| r.repo.name.clone())
    }

    /// The picker's entry for the project picked.
    fn current_option(&self, cx: &App) -> Option<ProjectOption> {
        project_options(self.state.store.read(cx))
            .into_iter()
            .find(|o| o.on(&self.host_id) == Some(self.repo.as_str()))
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
    /// worktree). An Ask reads the original one.
    fn target_worktree(&self, cx: &App) -> Option<String> {
        let home = || project_home(self.state.store.read(cx), &self.host_id, &self.repo);
        if self.ask {
            return home();
        }
        match self.dest {
            Destination::NewWorktree => None,
            Destination::Existing => self.existing.clone(),
            Destination::Main => home(),
        }
    }

    /// The checkout whose past conversations "Resume" lists: the one the
    /// thread would run in, else the original one. None when its Claude
    /// wouldn't be a chat.
    pub fn resume_target(&self, cx: &App) -> Option<WorktreeRef> {
        let store = self.state.store.read(cx);
        if self.ask || !store.starts_chat(&self.host_id, step_agent(self.agent), cx) {
            return None;
        }
        Some(WorktreeRef {
            host_id: self.host_id.clone(),
            worktree: self
                .target_worktree(cx)
                .or_else(|| project_home(store, &self.host_id, &self.repo))?,
        })
    }

    /// Another Task working in the target checkout: (where, its title).
    pub fn shared_checkout(&self, cx: &App) -> Option<(String, String)> {
        // An Ask changes nothing; a folder has no worktree to go to instead.
        if self.ask || !self.is_git(cx) {
            return None;
        }
        let wt = self.target_worktree(cx)?;
        let store = self.state.store.read(cx);
        let title = busy_task(store, self.state.prefs.read(cx).get(), &self.host_id, &wt)?;
        let place = match self.dest {
            Destination::Main => "the original checkout".to_owned(),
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

    /// The live thread whose files sync into the target checkout (its
    /// title), while that waits for "Start anyway".
    pub fn synced_checkout(&self, cx: &App) -> Option<String> {
        // An Ask only reads.
        if self.ask {
            return None;
        }
        let wt = self.target_worktree(cx)?;
        if self.share_anyway.as_ref() == Some(&wt) {
            return None;
        }
        self.state
            .servers
            .read(cx)
            .syncing_into(&self.host_id, &wt, cx)
    }

    /// A warning about the checkout waits for "Start anyway".
    fn checkout_unconfirmed(&self, cx: &App) -> bool {
        self.synced_checkout(cx).is_some() || self.share_unconfirmed(cx).is_some()
    }

    /// "Run servers when it's ready", if the project has any.
    fn servers_option(&self, cx: &App) -> Option<String> {
        let servers = self.state.servers.read(cx);
        if !servers.config(&self.host_id, &self.repo, cx).is_set() {
            return None;
        }
        Some(match servers.live_title(cx) {
            Some(t) => {
                format!("Run servers when it's ready. Your UI switches here from {t}.")
            }
            None => "Run servers when it's ready.".to_owned(),
        })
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
        if self.ask {
            return self
                .prompt_text(cx)
                .trim()
                .is_empty()
                .then(|| "Type a question".into());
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
        if let Some(title) = self.synced_checkout(cx) {
            return Some(format!("{title} is syncing into this checkout"));
        }
        self.share_unconfirmed(cx)
            .map(|(place, _)| format!("A thread is already working in {place}"))
    }

    // ── Choosing ────────────────────────────────────────────────────────

    /// Shows the composer for `req`: its project (a request without one
    /// keeps the draft's, else the last used, else the host's first); `ask`
    /// turns it to a question. While a thread is being prepared, nothing
    /// changes: it shows that one.
    pub fn open(
        &mut self,
        req: &NewWorktreeRequest,
        ask: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.provision.is_some() {
            return self.focus(window, cx);
        }
        let (host_id, repo) = {
            let store = self.state.store.read(cx);
            let known = |h: &str, r: &str| store.repo(h, r).is_some();
            match req.repo.as_deref().filter(|r| known(&req.host_id, r)) {
                Some(r) => (req.host_id.clone(), r.to_owned()),
                None if known(&self.host_id, &self.repo) => {
                    (self.host_id.clone(), self.repo.clone())
                }
                None => {
                    let last = self
                        .state
                        .prefs
                        .read(cx)
                        .get()
                        .last_thread_project
                        .clone()
                        .filter(|l| l.host_id == req.host_id && known(&l.host_id, &l.repo))
                        .map(|l| l.repo);
                    let first = store.repos.get(&req.host_id).and_then(|l| {
                        l.iter()
                            .find(|r| !is_folder_repo(Some(r)))
                            .or(l.first())
                            .map(|r| r.repo.id.0.clone())
                    });
                    (req.host_id.clone(), last.or(first).unwrap_or_default())
                }
            }
        };
        if host_id != self.host_id || repo != self.repo {
            self.pick(&host_id, &repo, window, cx);
        }
        if ask {
            self.set_ask(true, window, cx);
        }
        self.focus(window, cx);
    }

    /// Task or Ask. A plain terminal can't answer: Claude does.
    pub fn set_ask(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ask = ask;
        if ask {
            self.options_open = false;
            if step_agent(self.agent).is_none() {
                self.set_agent(StepKind::Agent, cx);
            }
        }
        let hint = if ask { ASK_HINT } else { TASK_HINT };
        self.prompt
            .update(cx, |p, cx| p.set_placeholder(hint, window, cx));
        cx.notify();
    }

    /// Hides the composer; the draft (or the thread being prepared) stays.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_new_thread(None, cx));
    }

    /// Esc: closes the options, else the composer.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.options_open && self.provision.is_none() {
            self.options_open = false;
            self.focus(window, cx);
            cx.notify();
        } else {
            self.hide(cx);
        }
    }

    /// Focuses the task field (the panel while it shows progress).
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.provision.is_none() {
            self.prompt.update(cx, |p, cx| p.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// Another project: its defaults (agent, commands, base), a new
    /// worktree (a folder has none: its root). A typed task stays.
    pub fn pick(&mut self, host_id: &str, repo: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.host_id = host_id.to_owned();
        self.repo = repo.to_owned();
        self.branch_edit = None;
        self.auto_name = civet_proto::worktree_name();
        self.base_edit = None;
        self.dest = if self.is_git(cx) {
            Destination::NewWorktree
        } else {
            Destination::Main
        };
        self.existing = None;
        self.save = false;
        self.run_setup = true;
        self.run_servers = self
            .state
            .servers
            .read(cx)
            .config(host_id, repo, cx)
            .run_when_ready;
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
        // Codex or a plain terminal (a default the dialog saved) is a tab,
        // not a thread.
        if !CHAT_AGENTS.contains(&self.agent) {
            self.set_agent(StepKind::Agent, cx);
            self.touched_steps = false;
        }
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

    /// The project of `option`: on this machine when it is here, else on a
    /// connected one that has it.
    pub fn pick_project(
        &mut self,
        option: &ProjectOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = {
            let store = self.state.store.read(cx);
            option
                .places
                .iter()
                .find(|(h, _)| *h == self.host_id)
                .or_else(|| option.places.iter().find(|(h, _)| store.is_connected(h)))
                .or(option.places.first())
                .cloned()
        };
        if let Some((h, r)) = place {
            self.pick(&h, &r, window, cx);
        }
    }

    /// The same project on another machine; one that lacks it isn't
    /// offered.
    pub fn pick_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self
            .current_option(cx)
            .and_then(|o| o.on(host_id).map(str::to_owned));
        if let Some(repo) = repo.filter(|_| host_id != self.host_id) {
            self.pick(host_id, &repo, window, cx);
        }
    }

    pub fn set_destination(&mut self, dest: Destination, cx: &mut Context<Self>) {
        self.dest = dest;
        if dest == Destination::Existing && self.existing.is_none() {
            self.existing = self.existing_choices(cx).first().map(|(id, _)| id.clone());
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
        self.options_open = true;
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

    /// Opens or closes the options.
    pub fn toggle_options(&mut self, cx: &mut Context<Self>) {
        self.options_open = !self.options_open;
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

    /// ⌘↩ / the button: saves the defaults when asked, lists the thread in
    /// the sidebar and starts it. In a checkout another Task is working in
    /// it switches to a new worktree instead (to be started from there).
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_provisioning() && self.checkout_unconfirmed(cx) {
            return self.set_destination(Destination::NewWorktree, cx);
        }
        if self.blocker(cx).is_some() {
            return;
        }
        // Asked again for the next thread.
        self.share_anyway = None;
        let ask = step_agent(self.agent).filter(|_| self.ask);
        let new = self.dest == Destination::NewWorktree && ask.is_none();
        let connected = self.state.store.read(cx).is_connected(&self.host_id);
        let steps = if ask.is_some() {
            Vec::new()
        } else {
            self.steps()
        };
        let prompt = self.prompt_text(cx);
        let key = wt_key(&self.host_id, &self.repo);
        let base = self.base(cx);
        let (save, host_id, repo) = (
            self.save && ask.is_none(),
            self.host_id.clone(),
            self.repo.clone(),
        );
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

        let (branch, auto) = if new {
            self.branch(cx)
        } else {
            (String::new(), false)
        };
        let shown_branch = match self.dest {
            _ if ask.is_some() || !self.is_git(cx) => String::new(),
            Destination::NewWorktree => branch.clone(),
            Destination::Existing => self
                .existing_choices(cx)
                .into_iter()
                .find(|(id, _)| Some(id) == self.existing.as_ref())
                .map(|(_, b)| b)
                .unwrap_or_default(),
            Destination::Main => self.main_branch(cx).unwrap_or_default(),
        };
        let setup_unknown = new && self.run_setup && self.template.is_none() && !connected;
        let setup = new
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
            base: (new && !base.is_empty()).then_some(base),
            steps: steps.clone(),
            prompt: prompt.clone(),
            files: Vec::new(),
            setup,
            auto_branch: auto,
            reuse: self.target_worktree(cx),
            progress: Some(progress),
            composer: true,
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
        let mut rows = self.progress_rows(&host_label, connected, &shown_branch, setup, &steps);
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
        let fallback = if shown_branch.is_empty() {
            format!("New {} thread", agent_label(self.agent))
        } else {
            shown_branch.clone()
        };
        self.options_open = false;
        self.provision = Some(Provision {
            params,
            ask,
            setup_unknown,
            branch_taken: false,
            step_map: (0..steps.len()).collect(),
            all_steps: steps,
            prompt: prompt.clone(),
            attachments,
            uploaded: None,
            title: thread_title(&prompt, &fallback),
            branch: shown_branch,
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
        connected: bool,
        branch: &str,
        setup: bool,
        steps: &[CreateStep],
    ) -> Vec<ProgressRow> {
        let again = if connected { "C" } else { "Rec" };
        let mut rows = vec![ProgressRow {
            state: connected.then_some(StageState::Done(None)),
            ..ProgressRow::new(
                RowKey::Connect,
                format!("{again}onnect to {host}"),
                format!("{again}onnecting to {host}"),
                format!("Connected to {host}"),
            )
        }];
        if self.ask {
            let a = agent_label(self.agent);
            rows.push(ProgressRow::new(
                RowKey::Stage(CreateStage::Step(0)),
                format!("Start {a}"),
                format!("Starting {a}"),
                format!("{a} started"),
            ));
            return rows;
        }
        if self.dest == Destination::NewWorktree {
            rows.push(ProgressRow::new(
                RowKey::Stage(CreateStage::Workspace),
                "Create the worktree".into(),
                format!("Creating worktree {branch}"),
                "Created the worktree".into(),
            ));
        }
        if setup {
            rows.push(setup_row());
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
                "Open the terminal".into(),
                "Opening the terminal".into(),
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
        p.branch_taken = false;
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
                .unwrap_or_else(|| p.branch.clone()),
            ask: p.ask.is_some(),
            failed: false,
        };
        self.state
            .layout
            .update(cx, |l, cx| l.set_pending_thread(Some(pending), cx));
        if self.state.store.read(cx).is_connected(&params.host_id) {
            self.connected(window, cx);
        } else {
            self.reconnect(params.host_id, window, cx);
        }
        cx.notify();
    }

    /// The machine is away: back first, then the thread.
    fn reconnect(&mut self, host_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_row(RowKey::Connect, StageState::Running);
        let task = self
            .state
            .store
            .update(cx, |s, cx| s.reconnect_host(&host_id, cx));
        cx.spawn_in(window, async move |this, cx| {
            task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let (back, label, why) = {
                    let s = this.state.store.read(cx);
                    (
                        s.is_connected(&host_id),
                        s.host_label(&host_id),
                        s.hosts.get(&host_id).and_then(|h| h.message.clone()),
                    )
                };
                if back {
                    return this.connected(window, cx);
                }
                let message = match why {
                    Some(why) => format!("Could not reconnect to {label}: {why}"),
                    None => format!("Could not reconnect to {label}"),
                };
                this.set_row(RowKey::Connect, StageState::Failed(message.clone()));
                this.failed(message, cx);
            });
        })
        .detach();
    }

    /// The machine is there: the attachments go up first (again after a
    /// failed upload), then the thread starts.
    fn connected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_row(RowKey::Connect, StageState::Done(None));
        let Some(p) = self.provision.as_mut() else {
            return;
        };
        let host_id = p.params.host_id.clone();
        if std::mem::take(&mut p.setup_unknown)
            && has_worktree_templates(self.state.store.read(cx).hosts.get(&host_id))
        {
            // Without a template the daemon's setup does nothing.
            p.params.setup = true;
            let at = p
                .rows
                .iter()
                .position(|r| r.key == RowKey::Stage(CreateStage::Workspace));
            p.rows.insert(at.map_or(1, |i| i + 1), setup_row());
        }
        let upload =
            (!p.attachments.is_empty() && p.uploaded.is_none()).then(|| p.attachments.clone());
        match upload {
            Some(files) => self.upload(&host_id, files, window, cx),
            None => self.launch(window, cx),
        }
    }

    /// Uploads the attachments to the host, then launches with their paths
    /// there; a failure stops before the worktree.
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
                        p.params.files = paths.clone();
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
        let Some((mut params, ask)) = self.provision.as_ref().map(|p| (p.params.clone(), p.ask))
        else {
            return;
        };
        if params.reuse.is_none() && params.branch.is_empty() {
            // Not listed yet while its host was away.
            params.reuse = project_home(self.state.store.read(cx), &params.host_id, &params.repo);
        }
        if let Some(kind) = ask {
            return self.launch_ask(&params, kind, window, cx);
        }
        let task = self
            .state
            .store
            .update(cx, |s, cx| s.create_worktree_with_steps(params, cx));
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |this, window, cx| match r {
                Ok(()) => this.settle(window, cx),
                Err(e) => {
                    let mut message = e.message;
                    if let Some(p) = this.provision.as_mut() {
                        p.branch_taken = e.code == "alreadyExists" && !p.params.auto_branch;
                        if p.branch_taken {
                            message = format!("{} already exists", p.branch);
                        }
                        // The store fails an agent launched with its
                        // worktree too: without one it never started.
                        for r in &mut p.rows {
                            if matches!(r.key, RowKey::Stage(CreateStage::Step(_))) {
                                r.state = None;
                            }
                        }
                    }
                    this.failed(message, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Starts an Ask's agent in the original checkout.
    fn launch_ask(
        &mut self,
        params: &CreateWorktree,
        kind: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = RowKey::Stage(CreateStage::Step(0));
        self.set_row(step, StageState::Running);
        let worktree = params.reuse.clone().unwrap_or_default();
        let task = self.state.store.update(cx, |s, cx| {
            let files = params.files.clone();
            s.start_ask(&params.host_id, &worktree, kind, &params.prompt, files, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |this, window, cx| match r {
                Ok(_) => this.finish(window, cx),
                Err(e) => {
                    this.set_row(step, StageState::Failed(e.message.clone()));
                    this.failed(e.message, cx);
                }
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
        if let (CreateStage::Workspace, StageState::Done(Some(b))) = (stage, &st)
            && p.params.reuse.is_none()
        {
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
            (p.params.prompt, p.params.files) = if first_agent.is_some_and(|f| left.contains(&f)) {
                (p.prompt.clone(), p.uploaded.clone().unwrap_or_default())
            } else {
                (String::new(), Vec::new())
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
        let run = (self.run_servers && !self.ask && self.servers_option(cx).is_some())
            .then(|| self.created_workspace(cx))
            .flatten()
            .map(|worktree| WorktreeRef {
                host_id: self.host_id.clone(),
                worktree,
            });
        self.provision = None;
        self.attachments.clear();
        self.touched_prompt = false;
        self.options_open = false;
        self.set_ask(false, window, cx);
        let (h, r) = (self.host_id.clone(), self.repo.clone());
        self.pick(&h, &r, window, cx);
        self.state.layout.update(cx, |l, cx| {
            l.set_pending_thread(None, cx);
            l.set_new_thread(None, cx);
        });
        if let Some(target) = run {
            self.state
                .servers
                .update(cx, |s, cx| s.run_new_thread(target, cx));
        }
    }

    /// Retry after a failure.
    pub fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(window, cx);
    }

    /// The branch exists already: again, under the next free name.
    pub fn retry_renamed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.provision.as_mut() {
            p.params.auto_branch = true;
        }
        self.start(window, cx);
    }

    /// A failure as when the branch exists already.
    #[cfg(test)]
    pub fn fail_branch_taken(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.provision.as_mut() {
            p.params.auto_branch = false;
            p.branch_taken = true;
        }
        self.failed("a branch named do-a-thing already exists".into(), cx);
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

/// What a choice in one of the sentence's pickers sets.
#[derive(Debug, Clone)]
enum Pick {
    Agent(StepKind),
    Project(ProjectOption),
    Host(String),
    NewWorktree,
    Existing(String),
    Main,
}

/// A choice's glyph.
#[derive(Debug, Clone)]
enum Lead {
    Icon(IconName),
    Agent(StepKind),
    Project(String),
}

/// One choice of a picker: a title over a line about it.
#[derive(Debug, Clone)]
struct Choice {
    pick: Pick,
    lead: Lead,
    title: String,
    detail: String,
    /// The title is a branch.
    mono: bool,
    on: bool,
    off: bool,
}

/// How wide a picker is.
const PICKER_WIDTH: f32 = 330.;

/// A choice's row (`sel`: its debug selector).
fn choice_row(c: &Choice, sel: String) -> PopupMenuItem {
    let c = c.clone();
    let off = c.off;
    PopupMenuItem::element(move |_, cx| {
        let p = cx.palette();
        let sel = sel.clone();
        let lead = match &c.lead {
            Lead::Icon(i) => icon(*i, 15., p.quiet).into_any_element(),
            Lead::Agent(k) => NewThreadView::agent_glyph(*k, 15., cx),
            Lead::Project(n) => project_tile(n, 12., cx).into_any_element(),
        };
        div()
            .debug_selector(move || sel)
            .w(px(PICKER_WIDTH - 24.))
            .py(px(4.))
            .flex()
            .items_start()
            .gap(px(10.))
            .when(c.off, |d| d.opacity(0.5))
            .child(div().flex_none().w(px(15.)).pt(px(2.)).child(lead))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(kit::theme::text::SM)
                            .line_height(px(19.))
                            .when(c.mono, |d| {
                                d.font_family(kit::theme::MONO_FONT)
                                    .text_size(kit::theme::text::XS)
                            })
                            .text_color(p.body)
                            .child(c.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(kit::theme::text::XS)
                            .line_height(px(17.))
                            .text_color(p.quiet)
                            .child(c.detail.clone()),
                    ),
            )
            .when(c.on, |d| {
                d.child(
                    div()
                        .flex_none()
                        .pt(px(2.))
                        .child(icon(IconName::Check, 14., p.link)),
                )
            })
    })
    .disabled(off)
}

/// An underlined text button.
fn text_link(id: &'static str, label: &'static str, color: Hsla, hover: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .text_color(color)
        .underline()
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        .child(label)
}

/// A notice above the footer: `strong` (a thread, a machine), then `text`.
fn notice(sel: &'static str, strong: String, text: &str, cx: &App) -> Div {
    let p = cx.palette();
    let bold = 0..strong.len();
    let line = StyledText::new(format!("{strong}{text}")).with_highlights([(
        bold,
        HighlightStyle {
            color: Some(p.body),
            ..HighlightStyle::default()
        },
    )]);
    div()
        .debug_selector(move || sel.into())
        .mt(px(11.))
        .px(px(16.))
        .flex()
        .items_start()
        .gap(px(9.))
        .text_size(kit::theme::text::SM)
        .line_height(px(19.))
        .text_color(p.quiet)
        .child(div().flex_none().pt(px(2.)).child(icon(
            IconName::TriangleAlert,
            14.,
            p.status_wait,
        )))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_wrap()
                .gap_x(px(4.))
                .child(div().min_w_0().child(line)),
        )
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

    fn apply(&mut self, pick: &Pick, window: &mut Window, cx: &mut Context<Self>) {
        match pick {
            Pick::Agent(k) => self.set_agent(*k, cx),
            Pick::Project(o) => self.pick_project(o, window, cx),
            Pick::Host(h) => self.pick_host(h, window, cx),
            Pick::NewWorktree => self.set_destination(Destination::NewWorktree, cx),
            Pick::Existing(w) => self.set_existing(w, cx),
            Pick::Main => self.set_destination(Destination::Main, cx),
        }
        self.focus(window, cx);
    }

    /// Underlined words of the sentence that open a picker under them.
    fn slot(
        &self,
        id: &'static str,
        words: String,
        heading: &'static str,
        choices: Vec<Choice>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = cx.palette();
        let this = cx.entity().downgrade();
        Button::new(id)
            .text()
            .debug_selector(move || id.into())
            .child(
                div()
                    .max_w(px(280.))
                    .truncate()
                    .border_b_1()
                    .border_color(p.dim)
                    .text_size(kit::theme::text::BASE)
                    .line_height(px(20.))
                    .text_color(p.body)
                    .child(words),
            )
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |m: PopupMenu, _, _| {
                let mut m = m
                    .min_w(px(PICKER_WIDTH))
                    .max_w(px(PICKER_WIDTH))
                    .max_h(px(420.))
                    .scrollable(true)
                    .item(PopupMenuItem::label(heading));
                for (i, c) in choices.iter().enumerate() {
                    let (this, pick) = (this.clone(), c.pick.clone());
                    m = m.item(choice_row(c, format!("{id}:{i}")).on_click(
                        move |_, window, cx| {
                            let _ = this.update(cx, |v, cx| v.apply(&pick, window, cx));
                        },
                    ));
                }
                m
            })
    }

    fn agent_choices(&self) -> Vec<Choice> {
        CHAT_AGENTS
            .into_iter()
            .map(|k| Choice {
                pick: Pick::Agent(k),
                lead: Lead::Agent(k),
                title: agent_words(k).into(),
                detail: match step_agent(k) {
                    Some(AgentKind::Claude) => "Claude Code",
                    Some(AgentKind::Codex) => "Codex CLI",
                    None => "No agent, just a shell",
                }
                .into(),
                mono: false,
                on: k == self.agent,
                off: false,
            })
            .collect()
    }

    fn project_choices(&self, cx: &App) -> Vec<Choice> {
        let store = self.state.store.read(cx);
        let options = project_options(store);
        let twins: Vec<bool> = options
            .iter()
            .map(|o| options.iter().filter(|x| x.name == o.name).count() > 1)
            .collect();
        options
            .into_iter()
            .zip(twins)
            .map(|(o, twin)| {
                let kind = match o.kind {
                    RepoKind::Git => "Git",
                    RepoKind::Folder => "Folder",
                    RepoKind::Workspace => "Workspace",
                };
                let hosts: Vec<String> = o
                    .places
                    .iter()
                    .map(|(h, _)| {
                        let label = store.host_label(h);
                        if store.is_connected(h) {
                            label
                        } else {
                            format!("{label} (disconnected)")
                        }
                    })
                    .collect();
                let mut detail = format!("{kind}, on {}", name_list(&hosts));
                // Two of one name: their directories tell them apart.
                if twin {
                    detail = format!("{detail}, {}", short_path(&o.path));
                }
                Choice {
                    on: o.on(&self.host_id) == Some(self.repo.as_str()),
                    lead: Lead::Project(o.name.clone()),
                    title: o.name.clone(),
                    detail,
                    mono: false,
                    off: false,
                    pick: Pick::Project(o),
                }
            })
            .collect()
    }

    fn host_choices(&self, cx: &App) -> Vec<Choice> {
        let store = self.state.store.read(cx);
        let option = self.current_option(cx);
        store
            .host_order
            .iter()
            .map(|h| {
                let here = option.as_ref().is_some_and(|o| o.on(h).is_some());
                let connected = store.is_connected(h);
                let detail = match (&option, connected) {
                    (_, false) => "Disconnected".to_owned(),
                    (Some(o), true) if !here => format!("{} isn't on this machine", o.name),
                    _ => "Connected".to_owned(),
                };
                Choice {
                    pick: Pick::Host(h.clone()),
                    lead: Lead::Icon(IconName::Server),
                    title: store.host_label(h),
                    detail,
                    mono: false,
                    on: *h == self.host_id,
                    off: !here,
                }
            })
            .collect()
    }

    fn where_choices(&self, cx: &App) -> Vec<Choice> {
        let store = self.state.store.read(cx);
        let prefs = self.state.prefs.read(cx).get();
        let mut out = vec![Choice {
            pick: Pick::NewWorktree,
            lead: Lead::Icon(IconName::GitBranch),
            title: "New worktree".into(),
            detail: "Start in its own copy, on a new branch".into(),
            mono: false,
            on: self.dest == Destination::NewWorktree,
            off: false,
        }];
        for (id, branch) in self.existing_choices(cx) {
            let detail = match (
                busy_task(store, prefs, &self.host_id, &id),
                last_thread_in(store, &self.host_id, &id),
            ) {
                (Some(t), _) => format!("In use by {t}"),
                (None, Some(t)) => format!("Last used by {t}"),
                (None, None) => "No threads in it".to_owned(),
            };
            out.push(Choice {
                on: self.dest == Destination::Existing && self.existing.as_ref() == Some(&id),
                pick: Pick::Existing(id),
                lead: Lead::Icon(IconName::GitBranch),
                title: branch,
                detail,
                mono: true,
                off: false,
            });
        }
        out.push(Choice {
            pick: Pick::Main,
            lead: Lead::Icon(IconName::Folder),
            title: "Original checkout".into(),
            detail: format!(
                "Work in the project directory, on {}",
                self.main_branch(cx).unwrap_or_else(|| "its branch".into())
            ),
            mono: false,
            on: self.dest == Destination::Main,
            off: false,
        });
        out
    }

    /// The branch of the existing worktree picked.
    fn existing_branch(&self, cx: &App) -> Option<String> {
        self.existing_choices(cx)
            .into_iter()
            .find(|(id, _)| Some(id) == self.existing.as_ref())
            .map(|(_, b)| b)
    }

    /// The sentence as plain text.
    pub fn sentence(&self, cx: &App) -> String {
        let (agent, project, place, host) = self.sentence_words(cx);
        let verb = sentence_verb(self.ask, self.agent, self.is_git(cx));
        let place = place.map(|w| format!(" in {w}")).unwrap_or_default();
        let tail = if self.ask {
            " and changes nothing."
        } else {
            "."
        };
        format!("{agent} {verb} {project}{place} on {host}{tail}")
    }

    /// Its pickers' words: agent, project, where (git tasks), machine.
    fn sentence_words(&self, cx: &App) -> (String, String, Option<String>, String) {
        let place = (!self.ask && self.is_git(cx)).then(|| match self.dest {
            Destination::NewWorktree => "a new worktree".to_owned(),
            Destination::Existing => self
                .existing_branch(cx)
                .unwrap_or_else(|| "a worktree".into()),
            Destination::Main => "the original checkout".to_owned(),
        });
        (
            agent_words(self.agent).to_owned(),
            self.project_name(cx)
                .unwrap_or_else(|| "a project".to_owned()),
            place,
            self.state.store.read(cx).host_label(&self.host_id),
        )
    }

    fn render_sentence(&self, cx: &mut Context<Self>) -> Div {
        let quiet = cx.palette().quiet;
        let (agent, project, place, host) = self.sentence_words(cx);
        let verb = sentence_verb(self.ask, self.agent, self.is_git(cx));
        let agents = self.agent_choices();
        let projects = self.project_choices(cx);
        let hosts = self.host_choices(cx);
        let places = self.where_choices(cx);
        let host = div()
            .flex()
            .items_center()
            .child(self.slot("nt-host", host, "Machine", hosts, cx))
            .when(!self.ask, |d| d.child("."));
        div()
            .debug_selector(|| "nt-sentence".into())
            .px(px(16.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(4.))
            .text_size(kit::theme::text::BASE)
            .line_height(px(26.))
            .text_color(quiet)
            .map(|d| match agents.len() {
                // Nothing to pick.
                0 | 1 => d.child(agent),
                _ => d.child(self.slot("nt-agent", agent, "Agent", agents, cx)),
            })
            .child(verb)
            .child(self.slot("nt-project", project, "Project", projects, cx))
            .when_some(place, |d, w| {
                d.child("in")
                    .child(self.slot("nt-dest", w, "Runs in", places, cx))
            })
            .child("on")
            .child(host)
            .when(self.ask, |d| d.child("and changes nothing."))
    }

    /// Exactly where that is: the branch or the directory.
    pub fn place_line(&self, cx: &App) -> String {
        let store = self.state.store.read(cx);
        let repo = store.repo(&self.host_id, &self.repo);
        let path = repo.map(|r| short_path(&r.repo.path)).unwrap_or_default();
        let roots: Vec<String> = repo
            .and_then(|r| r.roots.as_ref())
            .into_iter()
            .flatten()
            .map(|r| r.name.clone())
            .collect();
        let across = if roots.is_empty() {
            path.clone()
        } else {
            name_list(&roots)
        };
        let head = self.main_branch(cx).unwrap_or_default();
        match (self.kind(cx), self.ask) {
            (RepoKind::Git, true) => {
                format!("Original checkout, on {head}. Read-only, no worktree.")
            }
            (RepoKind::Folder, true) => format!("{path}. Read-only."),
            (RepoKind::Workspace, true) => format!("Read-only, across {across}."),
            (RepoKind::Folder, false) => {
                format!("Works directly in {path}. Folders have no branches.")
            }
            (RepoKind::Workspace, false) => format!("Works across {across}, in their own files."),
            (RepoKind::Git, false) => match self.dest {
                Destination::NewWorktree => {
                    let base = self.base(cx);
                    let base = if base.is_empty() { "HEAD" } else { &base };
                    format!("From {base} · {}", self.branch(cx).0)
                }
                Destination::Existing => format!(
                    "Branch {}, in a worktree you already have",
                    self.existing_branch(cx).unwrap_or_default()
                ),
                Destination::Main => {
                    format!("Original checkout, on {head}. Changes those files directly.")
                }
            },
        }
    }

    fn render_place(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let new = self.has_new_branch(cx);
        let glyph = if self.ask {
            IconName::MessageCircleQuestionMark
        } else if self.is_git(cx) && self.dest != Destination::Main {
            IconName::GitBranch
        } else {
            IconName::Folder
        };
        let line = self.place_line(cx);
        let line = div()
            .debug_selector(|| "nt-hint".into())
            .px(px(16.))
            .pt(px(5.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .line_height(px(18.))
            .text_color(p.quiet)
            .child(icon(glyph, 13., p.quiet))
            .map(|d| match line.split_once(" · ").filter(|_| new) {
                Some((from, branch)) => d.child(format!("{from} ·")).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(kit::theme::MONO_FONT)
                        .text_size(kit::theme::text::XS)
                        .text_color(p.soft)
                        .child(branch.to_owned()),
                ),
                None => d.child(div().min_w_0().child(line)),
            });
        line.when(new, |d| {
            d.child(
                text_link("nt-branch-edit", "Edit", p.quiet, p.body)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_options(cx))),
            )
        })
    }

    /// The thread gets a branch of its own.
    fn has_new_branch(&self, cx: &App) -> bool {
        !self.ask && self.dest == Destination::NewWorktree && self.is_git(cx)
    }

    /// "<Thread> is already working here…" (or syncs its files here) with
    /// Start anyway.
    fn share_warning(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (sel, link, title, text) = if let Some(title) = self.synced_checkout(cx) {
            let text = " is syncing into this checkout, so its files would overwrite this work.";
            ("nt-synced", "nt-sync-anyway", title, text)
        } else {
            let (_, title) = self.share_unconfirmed(cx)?;
            let text = " is already working here, and two agents can overwrite each other.";
            ("nt-shared", "nt-share-anyway", title, text)
        };
        let (wait, body) = (cx.palette().status_wait, cx.palette().body);
        Some(
            notice(sel, title, text, cx).child(
                text_link(link, "Start anyway", wait, body)
                    .on_click(cx.listener(|this, _, w, cx| this.start_anyway(w, cx))),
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

    fn render_options(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let body = p.body;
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
        let new = self.has_new_branch(cx);
        let setup = self
            .template
            .as_ref()
            .map(|t| t.summary.clone())
            .filter(|s| !s.is_empty() && new);
        let run_setup = self.run_setup;
        let save = self.save;
        let name = self
            .project_name(cx)
            .unwrap_or_else(|| "this project".to_owned());
        let check_line = |id: &'static str, checked: bool, text: String| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .items_center()
                .gap(px(9.))
                .text_size(kit::theme::text::SM)
                .text_color(p.quiet)
                .cursor_pointer()
                .child(small_check(checked, cx))
                .child(div().min_w_0().truncate().child(text))
        };
        div()
            .debug_selector(|| "nt-options-body".into())
            .mt(px(12.))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(11.))
            .rounded(kit::theme::radius::LG)
            .border_1()
            .border_color(p.border)
            .bg(p.background)
            .when(new, |d| {
                d.child(
                    div()
                        .debug_selector(|| "nt-branch-fields".into())
                        .flex()
                        .gap(px(10.))
                        .child(self.field("Branch name", &self.branch_input, cx))
                        .child(
                            self.field("Start from", &self.base_input, cx)
                                .flex_none()
                                .w(px(200.)),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(kit::theme::text::XS)
                            .text_color(p.quiet)
                            .child("Startup commands, each in its own tab"),
                    )
                    .children(rows)
                    .child(div().flex().child(add)),
            )
            .children(setup.map(|s| {
                check_line("nt-setup", run_setup, format!("Run setup: {s}")).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.run_setup = !this.run_setup;
                        cx.notify();
                    },
                ))
            }))
            .children(self.servers_option(cx).map(|t| {
                check_line("nt-servers", self.run_servers, t).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.run_servers = !this.run_servers;
                        cx.notify();
                    },
                ))
            }))
            .child(
                check_line("nt-save", save, format!("Save as default for {name}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_save(!save, cx))),
            )
    }

    /// What the button does now.
    pub fn start_label(&self, cx: &App) -> &'static str {
        if self.checkout_unconfirmed(cx) {
            "New worktree instead"
        } else if !self.state.store.read(cx).is_connected(&self.host_id) {
            "Connect and start"
        } else if self.ask {
            "Ask"
        } else if step_agent(self.agent).is_some() && self.prompt_text(cx).trim().is_empty() {
            "Start empty"
        } else {
            "Start"
        }
    }

    /// The page's name, and Task | Ask.
    fn render_top(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let seg = [("nt-task", "Task", false), ("nt-ask", "Ask", true)].map(|(id, label, ask)| {
            let on = self.ask == ask;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(24.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(if on { p.body } else { p.quiet })
                .when(on, |d| d.bg(p.border_strong))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_ask(ask, window, cx);
                    this.focus(window, cx);
                }))
                .child(label)
        });
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(20.))
                    .line_height(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.body)
                    .child("New thread"),
            )
            .child(
                div()
                    .flex()
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(p.muted)
                    .text_size(kit::theme::text::SM)
                    .children(seg),
            )
    }

    /// In place of the title bar: drags the window, closes the page.
    fn render_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = cx.palette().clone();
        let hover = p.hover_strong;
        let sidebar = self.state.layout.read(cx).sidebar_open;
        let row = div()
            .id("nt-bar")
            .flex_none()
            .h(px(super::title_bar::TITLE_BAR_HEIGHT))
            .flex()
            .items_center()
            .pr(px(10.))
            .pl(if sidebar {
                px(12.)
            } else {
                kit::chrome::traffic_lights_inset(window)
            });
        self.drag
            .apply(row)
            .when(!sidebar, |d| {
                d.child(crate::views::chrome::sidebar_toggle(false, cx))
            })
            .child(div().flex_1())
            .child(
                div()
                    .id("nt-close")
                    .debug_selector(|| "nt-close".into())
                    .h(px(24.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(kit::theme::text::SM)
                    .text_color(p.quiet)
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, _, cx| this.hide(cx)))
                    .child("esc"),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        // The warning's button goes to a new worktree: never stuck.
        let blocker = self.blocker(cx).filter(|_| !self.checkout_unconfirmed(cx));
        let can = blocker.is_none();
        let tool = |id: &'static str, glyph: IconName, label: &'static str, on: bool| {
            let hover = p.hover_strong;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(7.))
                .rounded(kit::theme::radius::MD)
                .cursor_pointer()
                .text_color(p.quiet)
                .when(on, |d| d.bg(p.hover_strong))
                .hover(move |s| s.bg(hover))
                .child(icon(glyph, 14., p.quiet))
                .child(label)
        };
        div()
            .pt(px(10.))
            .pb(px(10.))
            .pl(px(8.))
            .pr(px(10.))
            .flex()
            .items_center()
            .gap(px(2.))
            .text_size(kit::theme::text::SM)
            .when(self.takes_attachments(), |d| {
                d.child(
                    tool("nt-attach", IconName::Paperclip, "Attach", false)
                        .tooltip(crate::views::chrome::tooltip(
                            "Attach files or images (or drop, or paste them)",
                        ))
                        .on_click(cx.listener(|this, _, w, cx| this.pick_files(w, cx))),
                )
            })
            // An Ask has nothing to set up.
            .when(!self.ask, |d| {
                d.child(
                    tool(
                        "nt-options",
                        IconName::SlidersHorizontal,
                        "Options",
                        self.options_open,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_options(cx))),
                )
            })
            .when_some(self.resume_target(cx), |d, target| {
                d.child(
                    tool("nt-resume", IconName::RotateCcwClock, "Resume", false)
                        .tooltip(crate::views::chrome::tooltip(
                            "Go on with one of Claude's past conversations here",
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state
                                .layout
                                .update(cx, |l, cx| l.set_resume_chat(Some(target.clone()), cx))
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(kbd(
                        if self.prompt_text(cx).trim().is_empty() {
                            "⌘↩"
                        } else {
                            "↩"
                        },
                        cx,
                    ))
                    .child(
                        Button::new("nt-start")
                            .debug_selector(|| "nt-start".into())
                            .primary_disabled(!can, cx)
                            .h(px(30.))
                            .px(px(12.))
                            .label(self.start_label(cx))
                            .when_some(blocker, |b, why| b.tooltip(why))
                            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                    ),
            )
    }

    fn card(&self, cx: &App) -> Div {
        let p = cx.palette();
        div()
            .rounded(kit::theme::radius::XL)
            .border_1()
            .border_color(p.border_strong)
            .bg(p.card)
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let this = cx.entity().downgrade();
        let ring = p.ring;
        let name_error = self
            .has_new_branch(cx)
            .then(|| {
                self.branch_edit
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .and_then(branch_name_error)
                    .map(str::to_owned)
            })
            .flatten();
        let step_err = step_error(&self.steps()).filter(|_| !self.ask);
        let store = self.state.store.read(cx);
        let away = (store.repo(&self.host_id, &self.repo).is_some()
            && !store.is_connected(&self.host_id))
        .then(|| store.host_label(&self.host_id));
        let in_terminal = (store.is_connected(&self.host_id)
            && !store.starts_chat(&self.host_id, step_agent(self.agent), cx))
        .then(|| store.host_label(&self.host_id));
        div()
            .debug_selector(|| "nt-composer".into())
            .flex()
            .flex_col()
            // Files dropped from the Finder go with the task.
            .when(self.takes_attachments(), |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(ring.opacity(0.08)))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        let paths = paths.paths().iter().map(|p| p.display().to_string());
                        this.attach_files(paths.collect(), cx);
                    }))
            })
            .child(self.render_top(cx))
            .child(
                self.card(cx)
                    .mt(px(14.))
                    .mb(px(14.))
                    // The textarea pads its text by 10.
                    .child(
                        div().px(px(6.)).pt(px(8.)).pb(px(2.)).child(
                            Textarea::new(&self.prompt)
                                .appearance(false)
                                .text_size(kit::theme::text::BASE)
                                .line_height(px(21.))
                                .on_paste(move |item, _, cx| {
                                    this.update(cx, |v, cx| v.paste(item, cx)).unwrap_or(false)
                                }),
                        ),
                    )
                    .children(self.attachment_chips(cx))
                    .child(self.render_footer(cx)),
            )
            .child(self.render_sentence(cx))
            .child(self.render_place(cx))
            .when(self.options_open && !self.ask, |d| {
                d.child(self.render_options(cx))
            })
            .children(self.share_warning(cx))
            .children(in_terminal.map(|host| {
                notice(
                    "nt-in-terminal",
                    host,
                    " runs an older Civet without chats: Claude opens in a terminal there.",
                    cx,
                )
            }))
            .children(away.map(|host| {
                notice(
                    "nt-offline",
                    host,
                    " is disconnected. Civet reconnects first, then starts the thread.",
                    cx,
                )
            }))
            .children([name_error, step_err].into_iter().flatten().map(|e| {
                div()
                    .mt(px(8.))
                    .px(px(16.))
                    .text_size(kit::theme::text::XS)
                    .text_color(p.status_err_text)
                    .child(e)
            }))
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
        });
        let no_worktree = prov.rows.iter().any(|r| {
            r.key == RowKey::Stage(CreateStage::Workspace)
                && matches!(r.state, Some(StageState::Failed(_)))
        });
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .debug_selector(move || id.into())
                .map(crate::views::dialogs::md_button)
                .label(label)
        };
        div()
            .debug_selector(|| "nt-progress".into())
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(13.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .text_size(kit::theme::text::SM)
                            .text_color(p.quiet)
                            .child(project_tile(&prov.project, 12., cx))
                            .child(prov.context.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(23.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.body)
                            .child(prov.title.clone()),
                    ),
            )
            .child(div().flex().flex_col().gap(px(9.)).children(rows))
            .children(prov.error.clone().map(|e| {
                let what = if no_worktree {
                    "Couldn't create the worktree."
                } else {
                    "Couldn't start the thread."
                };
                let e = e.trim_end_matches('.');
                let line = StyledText::new(format!("{what} {e}. Your task is kept."))
                    .with_highlights([(
                        0..what.len(),
                        HighlightStyle {
                            color: Some(p.status_err_text),
                            ..HighlightStyle::default()
                        },
                    )]);
                div()
                    .debug_selector(|| "nt-error".into())
                    .text_size(kit::theme::text::SM)
                    .line_height(px(19.))
                    .text_color(p.quiet)
                    .child(line)
            }))
            .when(!prov.running, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .when(prov.branch_taken, |d| {
                            d.child(
                                button("nt-rename", "Add “-2” and retry")
                                    .primary()
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.retry_renamed(w, cx)),
                                    ),
                            )
                        })
                        .child(
                            button("nt-retry", "Retry")
                                .map(|b| {
                                    if prov.branch_taken {
                                        b.outline()
                                    } else {
                                        b.primary()
                                    }
                                })
                                .on_click(cx.listener(|this, _, w, cx| this.retry(w, cx))),
                        )
                        .child(
                            button("nt-back", "Back").outline().on_click(
                                cx.listener(|this, _, w, cx| this.back_to_composer(w, cx)),
                            ),
                        ),
                )
            })
            .when(prov.running, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.))
                        .text_size(kit::theme::text::SM)
                        .text_color(p.quiet)
                        .child("Opens here when it's ready. You can keep working meanwhile.")
                        .child(
                            button("nt-hide", "Hide")
                                .outline()
                                .on_click(cx.listener(|this, _, _, cx| this.hide(cx))),
                        ),
                )
            })
    }
}

impl Render for NewThreadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let body = match self.provision.clone() {
            Some(prov) => self.card(cx).child(self.render_progress(&prov, cx)),
            None => self.render_composer(cx),
        };
        div()
            .debug_selector(|| "new-thread".into())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.escape(window, cx);
                }
            }))
            // The task passes ↩ on, and one nobody takes is typed.
            .on_action(|_: &gpui_component::input::Enter, _, _| {})
            .size_full()
            .flex()
            .flex_col()
            .bg(p.background)
            .child(self.render_bar(window, cx))
            .child(
                // A short window scrolls it.
                div()
                    .id("nt-page")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(24.))
                    .pb(px(24.))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(PAGE_WIDTH))
                            .mx_auto()
                            .pt(window.viewport_size().height * 0.16)
                            .child(body),
                    ),
            )
    }
}
