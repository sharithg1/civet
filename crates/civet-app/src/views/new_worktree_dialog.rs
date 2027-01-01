//! NewWorktreeDialog.tsx: "New worktree". Project chips, then the task for
//! the first agent, on a branch with a random name
//! (`civet_proto::worktree_name`); a preview line where the
//! branch and base can be edited (no task and no branch: the steps run in
//! the project's main checkout, which the line under it says); ordered
//! on-create steps (Claude / Codex / Terminal, each in its own tab) and
//! "Save as default for <project>". Enter starts it
//! (`Store::create_worktree_with_steps`). With a worktree template a Setup
//! row runs it first and its agent command and prompt are the defaults
//! (`stubs::worktree_template`, Phase 6).

use crate::theme::ButtonDisabledExt as _;
use std::collections::HashSet;

use gpui::prelude::*;
use gpui::{App, Context, Entity, FontWeight, SharedString, Subscription, Window, div, px};
use gpui_component::Disableable as _;
use gpui_component::button::Button;
use gpui_component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};

use super::dialogs::{scrim, surface, title};
use super::sidebar::stubs::{self, TemplateDefaults};
use crate::actions::Dismiss;
use crate::app_state::AppState;
use crate::logic::branch_name::{branch_name_error, free_branch};
use crate::logic::shell_words::split_shell_words;
use crate::logic::worktree_view::worktree_branch;
use crate::models::layout::NewWorktreeRequest;
use crate::models::prefs::{AgentKind, CreateStep, PrefValues, StepKind, step_agent};
use crate::models::store::{CreateWorktree, is_folder_repo, wt_key};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{IconName, icon, project_tile};
use crate::views::dialogs::md_button;

/// `STEP_KINDS`.
pub const STEP_KINDS: [(StepKind, &str); 3] = [
    (StepKind::Agent, "Claude"),
    (StepKind::Codex, "Codex"),
    (StepKind::Terminal, "Terminal"),
];

/// `switchedCmd`: a step's command after switching its kind: an agent's
/// default command follows the kind, a typed one stays.
pub fn switched_cmd(from: &CreateStep, to: StepKind, prefs: &PrefValues) -> String {
    let prev = step_agent(from.kind);
    let is_default =
        from.cmd.trim().is_empty() || prev.is_some_and(|k| from.cmd == prefs.agent_command_for(k));
    if !is_default {
        return from.cmd.clone();
    }
    step_agent(to).map_or_else(String::new, |k| prefs.agent_command_for(k).to_owned())
}

/// templates.ts `agentStepKind`: `codex …` runs Codex, anything else Claude.
pub fn agent_step_kind(cmd: &str) -> StepKind {
    let program = cmd.split_whitespace().next().unwrap_or("");
    if program.rsplit('/').next() == Some("codex") {
        StepKind::Codex
    } else {
        StepKind::Agent
    }
}

/// `defaultSteps`: the steps saved for the project, else one agent: the
/// template's command, else Settings'.
pub fn default_steps(
    prefs: &PrefValues,
    host_id: &str,
    repo: &str,
    template: Option<&TemplateDefaults>,
) -> Vec<CreateStep> {
    if let Some(saved) = prefs.create_steps.get(&wt_key(host_id, repo)) {
        return saved.clone();
    }
    if let Some(agent) = template
        .and_then(|t| t.agent.as_deref())
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        return vec![CreateStep {
            kind: agent_step_kind(agent),
            cmd: agent.to_owned(),
        }];
    }
    vec![CreateStep {
        kind: StepKind::Agent,
        cmd: prefs.agent_command.clone(),
    }]
}

/// The first bad agent command ("Step 2: unterminated quote").
pub fn step_error(steps: &[CreateStep]) -> Option<String> {
    steps.iter().enumerate().find_map(|(i, st)| {
        if step_agent(st.kind).is_none() || st.cmd.trim().is_empty() {
            return None;
        }
        split_shell_words(&st.cmd)
            .err()
            .map(|e| format!("Step {}: {e}", i + 1))
    })
}

/// The branch the dialog will create: (name, whether there is a task).
/// `edit` None: `auto` (past taken names) once there is a task, more than
/// a template's prompt; else empty, the main checkout.
pub fn branch_for(
    prompt: &str,
    template_prompt: &str,
    edit: Option<&str>,
    auto: &str,
    taken: &HashSet<String>,
) -> (String, bool) {
    let t = template_prompt.trim();
    let start = prompt.trim_start();
    let brief = if !t.is_empty() && start.starts_with(t) {
        &start[t.len()..]
    } else {
        prompt
    };
    let task = !brief.trim().is_empty();
    let name = match edit {
        Some(e) => e.to_owned(),
        None if task => free_branch(auto, taken),
        None => String::new(),
    };
    (name, task)
}

/// One step's row.
struct StepRow {
    step: CreateStep,
    input: Entity<InputState>,
}

/// The dialog.
pub struct NewWorktreeDialog {
    state: AppState,
    host_id: String,
    repo: String,
    prompt: Entity<TextareaState>,
    branch: Entity<InputState>,
    base: Entity<InputState>,
    /// None: `auto_name` once there is a task.
    branch_edit: Option<String>,
    /// The random name this worktree gets unless one is typed.
    auto_name: String,
    /// None: the repo's default branch.
    base_edit: Option<String>,
    steps: Vec<StepRow>,
    save: bool,
    run_setup: bool,
    touched_steps: bool,
    touched_prompt: bool,
    template: Option<TemplateDefaults>,
    busy: bool,
    error: Option<String>,
    /// The task field's placeholder last set.
    placeholder: String,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for NewWorktreeDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewWorktreeDialog")
            .field("host_id", &self.host_id)
            .field("repo", &self.repo)
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl NewWorktreeDialog {
    pub fn new(req: &NewWorktreeRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let repos = Self::repo_ids(&state, &req.host_id, cx);
        let repo = req
            .repo
            .clone()
            .filter(|r| repos.contains(r))
            .or_else(|| repos.first().cloned())
            .unwrap_or_default();
        const FIRST_PLACEHOLDER: &str = "What should Claude do?";
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .submit_on_enter(true)
                .placeholder(FIRST_PLACEHOLDER)
        });
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("branch"));
        let base = cx.new(|cx| InputState::new(window, cx).placeholder("HEAD"));
        prompt.update(cx, |p, cx| p.focus(window, cx));
        let subs = vec![
            cx.subscribe_in(
                &prompt,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.touched_prompt = true;
                        this.sync_branch(window, cx);
                    }
                    InputEvent::PressEnter { shift: false, .. } => this.submit(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &branch,
                window,
                |this, input, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.branch_edit = Some(input.read(cx).value().to_string());
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &base,
                window,
                |this, input, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => {
                        this.base_edit = Some(input.read(cx).value().to_string());
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    _ => {}
                },
            ),
            // The store hears a project's template land (it loads on first
            // ask): pick it up as the TS effect on `template` does.
            cx.observe_in(&state.store, window, |this, _, window, cx| {
                this.sync_template(window, cx);
                cx.notify();
            }),
        ];
        let mut this = Self {
            state,
            host_id: req.host_id.clone(),
            repo: String::new(),
            prompt,
            branch,
            base,
            branch_edit: None,
            auto_name: civet_proto::worktree_name(),
            base_edit: None,
            steps: Vec::new(),
            save: false,
            run_setup: true,
            touched_steps: false,
            touched_prompt: false,
            template: None,
            busy: false,
            error: None,
            placeholder: FIRST_PLACEHOLDER.to_owned(),
            _subs: subs,
        };
        this.pick_repo(&repo, window, cx);
        this
    }

    /// The host's projects that can have worktrees (not folders).
    fn repo_ids(state: &AppState, host_id: &str, cx: &App) -> Vec<String> {
        state
            .store
            .read(cx)
            .repos
            .get(host_id)
            .into_iter()
            .flatten()
            .filter(|r| !is_folder_repo(Some(r)))
            .map(|r| r.repo.id.0.clone())
            .collect()
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn steps(&self) -> Vec<CreateStep> {
        self.steps.iter().map(|s| s.step.clone()).collect()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn prompt_input(&self) -> &Entity<TextareaState> {
        &self.prompt
    }

    pub fn branch_input(&self) -> &Entity<InputState> {
        &self.branch
    }

    fn step_row(&self, step: CreateStep, window: &mut Window, cx: &mut Context<Self>) -> StepRow {
        let placeholder = match step.kind {
            StepKind::Agent => "claude",
            StepKind::Codex => "codex",
            StepKind::Terminal => "pnpm install",
        };
        let cmd = step.cmd.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(cmd)
        });
        let weak = input.downgrade();
        cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    if let Some(i) = this.steps.iter().position(|s| s.input.downgrade() == weak) {
                        this.steps[i].step.cmd = this.steps[i].input.read(cx).value().to_string();
                        this.touched_steps = true;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            },
        )
        .detach();
        StepRow { step, input }
    }

    fn set_steps(&mut self, steps: Vec<CreateStep>, window: &mut Window, cx: &mut Context<Self>) {
        self.steps = steps
            .into_iter()
            .map(|s| self.step_row(s, window, cx))
            .collect();
        self.sync_placeholder(window, cx);
    }

    /// A project chip: resets the branch, base, steps and prompt.
    pub fn pick_repo(&mut self, repo: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.repo = repo.to_owned();
        self.branch_edit = None;
        self.base_edit = None;
        self.template = stubs::worktree_template(&self.host_id, repo, cx);
        let prefs = self.state.prefs.read(cx).get().clone();
        let steps = default_steps(&prefs, &self.host_id, repo, self.template.as_ref());
        self.set_steps(steps, window, cx);
        let prompt = self
            .template
            .as_ref()
            .and_then(|t| t.prompt.clone())
            .unwrap_or_default();
        self.prompt
            .update(cx, |p, cx| p.set_value(prompt, window, cx));
        self.touched_steps = false;
        self.touched_prompt = false;
        self.sync_branch(window, cx);
        let base = self.default_base(cx);
        self.base.update(cx, |b, cx| b.set_value(base, window, cx));
        cx.notify();
    }

    /// Template defaults arrive after the dialog opens: they replace the
    /// steps and the task unless edited (NewWorktreeDialog.tsx's effect on
    /// `template`).
    fn sync_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repo.is_empty() {
            return;
        }
        let template = stubs::worktree_template(&self.host_id, &self.repo, cx);
        if template == self.template {
            return;
        }
        self.template = template;
        let Some(t) = self.template.clone() else {
            return;
        };
        if !self.touched_steps {
            let prefs = self.state.prefs.read(cx).get().clone();
            let steps = default_steps(&prefs, &self.host_id, &self.repo, Some(&t));
            self.set_steps(steps, window, cx);
        }
        if !self.touched_prompt {
            let prompt = t.prompt.unwrap_or_default();
            self.prompt
                .update(cx, |p, cx| p.set_value(prompt, window, cx));
            // Setting it is not the user typing.
            self.touched_prompt = false;
            self.sync_branch(window, cx);
        }
    }

    fn default_base(&self, cx: &App) -> String {
        self.state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .and_then(|r| r.repo.default_branch.clone())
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

    /// (name, whether there is a task) for the current task and edits.
    pub fn branch(&self, cx: &App) -> (String, bool) {
        let prompt = self.prompt.read(cx).value().to_string();
        let tp = self
            .template
            .as_ref()
            .and_then(|t| t.prompt.clone())
            .unwrap_or_default();
        branch_for(
            &prompt,
            &tp,
            self.branch_edit.as_deref(),
            &self.auto_name,
            &self.taken(cx),
        )
    }

    /// The random name this worktree gets unless one is typed.
    pub fn auto_name(&self) -> &str {
        &self.auto_name
    }

    /// The branch field shows the generated name while not edited.
    fn sync_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch_edit.is_none() {
            let (name, _) = self.branch(cx);
            if self.branch.read(cx).value() != name.as_str() {
                self.branch
                    .update(cx, |b, cx| b.set_value(name, window, cx));
            }
        }
        cx.notify();
    }

    /// ↺: back to the generated branch name.
    pub fn reset_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_edit = None;
        self.sync_branch(window, cx);
    }

    pub fn set_step_kind(
        &mut self,
        i: usize,
        kind: StepKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefs = self.state.prefs.read(cx).get().clone();
        let Some(row) = self.steps.get_mut(i) else {
            return;
        };
        let cmd = switched_cmd(&row.step, kind, &prefs);
        row.step = CreateStep {
            kind,
            cmd: cmd.clone(),
        };
        let placeholder = match kind {
            StepKind::Agent => "claude",
            StepKind::Codex => "codex",
            StepKind::Terminal => "pnpm install",
        };
        row.input.update(cx, |inp, cx| {
            inp.set_value(cmd, window, cx);
            inp.set_placeholder(placeholder, window, cx);
        });
        self.touched_steps = true;
        self.sync_placeholder(window, cx);
        cx.notify();
    }

    pub fn add_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.step_row(
            CreateStep {
                kind: StepKind::Terminal,
                cmd: String::new(),
            },
            window,
            cx,
        );
        self.steps.push(row);
        self.touched_steps = true;
        self.sync_placeholder(window, cx);
        cx.notify();
    }

    pub fn remove_step(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i < self.steps.len() {
            self.steps.remove(i);
            self.touched_steps = true;
            self.sync_placeholder(window, cx);
            cx.notify();
        }
    }

    /// The task field names the first agent step (or none).
    fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first_agent = self.steps().iter().find_map(|s| step_agent(s.kind));
        let placeholder = match first_agent {
            Some(AgentKind::Codex) => "What should Codex do?",
            Some(_) => "What should Claude do?",
            None => "What is it for?",
        };
        if self.placeholder != placeholder {
            self.placeholder = placeholder.to_owned();
            self.prompt
                .update(cx, |p, cx| p.set_placeholder(placeholder, window, cx));
        }
    }

    pub fn set_save(&mut self, save: bool, cx: &mut Context<Self>) {
        self.save = save;
        cx.notify();
    }

    fn close(&self, cx: &mut App) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_new_worktree(None, cx));
    }

    fn base_value(&self, cx: &App) -> String {
        self.base_edit
            .clone()
            .unwrap_or_else(|| self.default_base(cx))
    }

    /// Whether Create is enabled.
    pub fn can_submit(&self, cx: &App) -> bool {
        let (name, _) = self.branch(cx);
        let name_error = (!name.is_empty())
            .then(|| branch_name_error(&name))
            .flatten();
        !self.busy
            && !self.repo.is_empty()
            && self
                .state
                .store
                .read(cx)
                .repo(&self.host_id, &self.repo)
                .is_some()
            && name_error.is_none()
            && step_error(&self.steps()).is_none()
    }

    pub fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let (name, _) = self.branch(cx);
        let steps = self.steps();
        let key = wt_key(&self.host_id, &self.repo);
        if self.save {
            let saved = steps.clone();
            self.state.prefs.update(cx, |p, cx| {
                p.update(cx, |v| {
                    v.create_steps.insert(key, saved);
                })
            });
        }
        let use_main = name.trim().is_empty();
        let setup = !use_main
            && self.run_setup
            && self
                .template
                .as_ref()
                .is_some_and(|t| !t.summary.is_empty());
        let base = self.base_value(cx).trim().to_owned();
        let params = CreateWorktree {
            host_id: self.host_id.clone(),
            repo: self.repo.clone(),
            branch: name.trim().to_owned(),
            base: (!base.is_empty()).then_some(base),
            steps,
            prompt: self.prompt.read(cx).value().to_string(),
            files: Vec::new(),
            setup,
            auto_branch: self.branch_edit.is_none(),
            reuse: None,
            progress: None,
            composer: false,
        };
        self.busy = true;
        self.error = None;
        let task = self
            .state
            .store
            .update(cx, |s, cx| s.create_worktree_with_steps(params, cx));
        let layout = self.state.layout.clone();
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok(()) => layout.update(cx, |l, cx| l.set_new_worktree(None, cx)),
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// A 13 px checkbox (`size-[13px] rounded-[3px]`).
pub(crate) fn small_check(checked: bool, cx: &App) -> gpui::Div {
    let p = cx.palette();
    div()
        .flex_none()
        .size(px(13.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .border_color(if checked { p.body } else { p.border_strong })
        .when(checked, |d| d.bg(p.body))
        .when(checked, |d| {
            d.child(icon(IconName::Check, 10., p.background))
        })
}

/// A borderless mono field of the preview line, `chars` wide, over the
/// TS's dotted `decoration-dim` underline (the input draws no text
/// decoration, so a dashed bottom border stands in for it).
fn inline_field(state: &Entity<InputState>, chars: usize, cx: &App) -> impl IntoElement {
    // 11px mono advances ~6.7px; a little room for the caret.
    div()
        .flex_none()
        .w(px(chars as f32 * 6.7 + 3.))
        .border_b_1()
        .border_dashed()
        .border_color(cx.palette().dim)
        .child(
            Input::new(state)
                .appearance(false)
                .px_0()
                .py_0()
                // `Input::h` sizes only multi-line inputs: pin the field's height.
                .min_h(px(16.))
                .max_h(px(16.))
                // `text-muted-foreground`: the input paints its own foreground.
                .text_color(cx.palette().quiet)
                .font_family(kit::theme::MONO_FONT)
                .text_size(kit::theme::text::XXS),
        )
}

impl Render for NewWorktreeDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let host_label = store.host_label(&self.host_id);
        let repos: Vec<(String, String)> = store
            .repos
            .get(&self.host_id)
            .into_iter()
            .flatten()
            .filter(|r| !is_folder_repo(Some(r)))
            .map(|r| (r.repo.id.0.clone(), r.repo.name.clone()))
            .collect();
        let repo_name = repos
            .iter()
            .find(|(id, _)| *id == self.repo)
            .map(|(_, n)| n.clone());
        let main_wt = store
            .worktrees
            .get(&wt_key(&self.host_id, &self.repo))
            .and_then(|l| l.iter().find(|w| w.is_main))
            .map(worktree_branch);
        let (name, task) = self.branch(cx);
        let auto = self.branch_edit.is_none();
        let name_error = (!name.is_empty())
            .then(|| branch_name_error(&name))
            .flatten();
        let use_main = name.trim().is_empty();
        let base_value = self.base_value(cx);
        let steps = self.steps();
        let step_err = step_error(&steps);
        let can_submit = self.can_submit(cx);
        let setup_summary = self
            .template
            .as_ref()
            .map(|t| t.summary.clone())
            .filter(|s| !s.is_empty());
        let busy = self.busy;
        let hairline = p.veil(20. / 255.);
        let repo_label = repo_name.clone().unwrap_or_else(|| "…".into());

        let chips = repos.iter().map(|(id, rname)| {
            let selected = *id == self.repo;
            let id2 = id.clone();
            div()
                .id(SharedString::from(format!("nw-chip:{id}")))
                .debug_selector({
                    let s = format!("nw-chip:{id}");
                    move || s
                })
                .h(px(28.))
                .flex()
                .items_center()
                .gap(px(7.))
                .rounded(px(5.))
                .border_1()
                .px(px(10.))
                .text_size(kit::theme::text::SM)
                .cursor_pointer()
                .when(selected, |d| {
                    d.border_color(p.border_strong).bg(p.veil(20. / 255.))
                })
                .when(!selected, |d| d.border_color(hairline))
                .on_click(cx.listener(move |this, _, w, cx| this.pick_repo(&id2, w, cx)))
                .child(project_tile(rname, 12., cx))
                .child(rname.clone())
        });

        let preview = div()
            .flex()
            .min_w_0()
            .items_center()
            .font_family(kit::theme::MONO_FONT)
            .text_size(kit::theme::text::XXS)
            .text_color(p.faint)
            .child(
                div()
                    .flex_none()
                    .child(format!("{host_label}:{repo_label}/")),
            )
            .child(
                div()
                    .id("nw-branch")
                    .text_color(p.quiet)
                    .tooltip(crate::views::chrome::tooltip(if auto {
                        "Branch, with a generated name; type to change it"
                    } else {
                        "Branch"
                    }))
                    .child(inline_field(
                        &self.branch,
                        (name.chars().count() + 1).max(6),
                        cx,
                    )),
            )
            .when(!auto && task, |d| {
                let (dim, body) = (p.dim, p.body);
                d.child(
                    div()
                        .id("nw-branch-reset")
                        .debug_selector(|| "nw-branch-reset".into())
                        .ml(px(4.))
                        .flex_none()
                        .px(px(2.))
                        .rounded(px(3.))
                        .text_color(dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(body))
                        .tooltip(crate::views::chrome::tooltip(
                            "Use the generated name again",
                        ))
                        .on_click(cx.listener(|this, _, w, cx| this.reset_branch(w, cx)))
                        .child("↺"),
                )
            })
            .when(!use_main, |d| {
                d.child(div().flex_none().child("\u{a0}· from\u{a0}"))
                    .child(
                        div()
                            .id("nw-base")
                            .text_color(p.quiet)
                            .tooltip(crate::views::chrome::tooltip("Base branch"))
                            .child(inline_field(
                                &self.base,
                                (base_value.chars().count() + 1).max(4),
                                cx,
                            )),
                    )
            });

        let mut steps_box = div()
            .overflow_hidden()
            .rounded(kit::theme::radius::LG)
            .border_1()
            .border_color(p.border);
        if let Some(summary) = setup_summary.clone().filter(|_| !use_main) {
            let checked = self.run_setup;
            steps_box = steps_box.child(
                div()
                    .id("nw-setup")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(hairline)
                    .px(px(8.))
                    .py(px(6.))
                    .cursor_pointer()
                    .tooltip(crate::views::chrome::tooltip(
                        "From the project's worktree template (Settings → Projects, .civet/worktree.toml)",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_setup = !this.run_setup;
                        cx.notify();
                    }))
                    .child(small_check(checked, cx))
                    .child(
                        div()
                            .flex_none()
                            .text_size(kit::theme::text::XS)
                            .text_color(p.body)
                            .child("Setup"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XXS)
                            .text_color(p.quiet)
                            .child(summary),
                    ),
            );
        }
        for (i, row) in self.steps.iter().enumerate() {
            let kind = row.step.kind;
            let seg = STEP_KINDS.iter().map(|&(k, label)| {
                let on = k == kind;
                div()
                    .id(SharedString::from(format!("nw-step-kind:{i}:{label}")))
                    .debug_selector(move || format!("nw-step-kind:{i}:{label}"))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .px(px(8.))
                    .text_size(kit::theme::text::XS)
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.field).text_color(p.body))
                    .when(!on, |d| d.text_color(p.quiet))
                    .on_click(cx.listener(move |this, _, w, cx| this.set_step_kind(i, k, w, cx)))
                    .child(label)
            });
            let (muted, body) = (p.muted, p.body);
            steps_box = steps_box.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(hairline)
                    .px(px(8.))
                    .py(px(6.))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .text_right()
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XXS)
                            .text_color(p.dim)
                            .child((i + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap(px(2.))
                            .rounded(kit::theme::radius::MD)
                            .bg(p.muted)
                            .p(px(2.))
                            .children(seg),
                    )
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&row.input)
                                // `Input::h` sizes only multi-line inputs.
                                .min_h(px(26.))
                                .max_h(px(26.))
                                .px(px(8.))
                                // FIELD with `border-white/[0.08]`.
                                .bg(p.field)
                                .border_color(p.veil(20. / 255.))
                                .font_family(kit::theme::MONO_FONT)
                                .text_size(kit::theme::text::XS),
                        ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("nw-step-remove:{i}")))
                            .debug_selector(move || format!("nw-step-remove:{i}"))
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .text_size(kit::theme::text::SM)
                            .text_color(p.faint)
                            .cursor_pointer()
                            .hover(move |s| s.bg(muted).text_color(body))
                            .tooltip(crate::views::chrome::tooltip("Remove step"))
                            .on_click(cx.listener(move |this, _, w, cx| this.remove_step(i, w, cx)))
                            .child("×"),
                    ),
            );
        }
        let save = self.save;
        let (add_hover, body) = (p.veil(77. / 255.), p.body);
        steps_box = steps_box.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .child(
                    div()
                        .id("nw-add-step")
                        .debug_selector(|| "nw-add-step".into())
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_dashed()
                        .border_color(p.veil(41. / 255.))
                        .px(px(9.))
                        .text_size(kit::theme::text::XS)
                        .text_color(p.quiet)
                        .cursor_pointer()
                        .hover(move |s| s.border_color(add_hover).text_color(body))
                        .on_click(cx.listener(|this, _, w, cx| this.add_step(w, cx)))
                        .child("+ Add step"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("nw-save")
                        .debug_selector(|| "nw-save".into())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(kit::theme::text::XS)
                        .text_color(p.quiet)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.set_save(!save, cx)))
                        .child(small_check(save, cx))
                        .child(format!(
                            "Save as default for {}",
                            repo_name.clone().unwrap_or_else(|| "this project".into())
                        )),
                ),
        );

        let layout = self.state.layout.clone();
        let close_busy = busy;
        scrim(
            "new-worktree-scrim",
            move |_, cx| {
                if !close_busy {
                    layout.update(cx, |l, cx| l.set_new_worktree(None, cx))
                }
            },
            cx,
        )
        .child(
            surface("new-worktree-dialog", 540., cx)
                .on_action(cx.listener(|this, _: &Escape, _, cx| {
                    if !this.busy {
                        this.close(cx)
                    }
                }))
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                    if !this.busy {
                        this.close(cx)
                    }
                }))
                .child(title("New worktree", cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(div().flex().flex_wrap().gap(px(4.)).children(chips))
                        .child(
                            div()
                                .rounded(px(5.))
                                .border_1()
                                .border_color(p.border)
                                .bg(p.field)
                                .child(
                                    // `text-sm leading-normal`: the input's own
                                    // medium text and 1.25 rem lines are smaller.
                                    Textarea::new(&self.prompt)
                                        .appearance(false)
                                        .text_size(kit::theme::text::SM)
                                        .line_height(px(19.5)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(preview)
                                .when_some(name_error, |d, e| {
                                    d.child(
                                        div()
                                            .text_size(kit::theme::text::XXS)
                                            .text_color(p.status_err_text)
                                            .child(e),
                                    )
                                })
                                .when(use_main, |d| {
                                    d.child(
                                        div()
                                            .truncate()
                                            .text_size(kit::theme::text::XXS)
                                            .text_color(p.status_wait)
                                            .child(format!(
                                                "No branch: runs in {repo_label}'s main checkout{}, no new worktree",
                                                main_wt
                                                    .clone()
                                                    .map_or(String::new(), |b| format!(" ({b})"))
                                            )),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .justify_between()
                                        .text_size(kit::theme::text::XS)
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.body)
                                                .child("On create"),
                                        )
                                        .child(div().text_color(p.faint).child(
                                            if steps.is_empty() {
                                                "just creates the worktree"
                                            } else {
                                                "runs in order, each in its own tab"
                                            },
                                        )),
                                )
                                .child(steps_box)
                                .when_some(step_err, |d, e| {
                                    d.child(
                                        div()
                                            .text_size(kit::theme::text::XXS)
                                            .text_color(p.status_err_text)
                                            .child(e),
                                    )
                                }),
                        )
                        .when_some(self.error.clone(), |d, e| {
                            d.child(
                                div()
                                    .text_size(kit::theme::text::XS)
                                    .text_color(p.status_err_text)
                                    .child(e),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    Button::new("nw-cancel")
                                        .map(md_button)
                                        .outline()
                                        .label("Cancel")
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                                )
                                .child(
                                    Button::new("nw-create")
                                        .map(md_button)
                                        .primary_disabled(!can_submit, cx)
                                        .loading(busy)
                                        .label(if use_main {
                                            "Open in main checkout"
                                        } else {
                                            "Create"
                                        })
                                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                                ),
                        ),
                ),
        )
    }
}
