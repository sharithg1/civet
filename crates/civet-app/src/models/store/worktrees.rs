//! Projects, new worktrees and agents, removal, archive / clear label,
//! sidebar order and keyboard navigation between worktrees.

use std::rc::Rc;
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::{HostTarget, RepoView, TransportChoice};
use civet_proto::{
    CommandSpec, LaunchAgentRequest, PaneId, RepoId, SpawnPaneRequest, WorktreeId, WorktreeInfo,
    WorktreeSetup, without_image_marks,
};
use gpui::{Context, Task};

use super::chats::AgentStart;
use super::{DEFAULT_SPAWN_SIZE, Store, gone, is_folder_repo, is_workspace_repo, ws_key, wt_key};
use crate::logic::attachments::{Attachment, AttachmentSource, prompt_with};
use crate::logic::shell_words::{agent_of, parse_command};
use crate::logic::threads::{ThreadKind, thread_key};
use crate::logic::working_set::Section;
use crate::logic::worktree_view::{ClearedLabel, worktree_branch};
use crate::models::layout::ConfirmRequest;
use crate::models::prefs::{AgentKind, CreateStep, apply_order, step_agent};
use crate::models::toasts::{NewToast, ToastExtra, ToastTarget};

/// Suffixes tried for a branch named from the task (`civet handoff`'s
/// MAX_SUFFIX).
pub const MAX_BRANCH_SUFFIX: u32 = 50;

/// A setup pane started from this window: a failure toasts.
#[derive(Debug, Clone)]
pub(super) struct SetupPane {
    worktree: String,
    branch: String,
}

/// The agent of "New worktree with an agent" (`AgentChoice`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentChoice {
    Claude,
    Codex,
    Custom,
}

/// `createWorktreeWithSteps`'s parameters.
#[derive(Debug, Clone)]
pub struct CreateWorktree {
    pub host_id: String,
    pub repo: String,
    /// Empty: no new worktree, the steps run in the main checkout.
    pub branch: String,
    pub base: Option<String>,
    pub steps: Vec<CreateStep>,
    /// The first task, for the first agent step: a chat's first message, or
    /// the command's last argument.
    pub prompt: String,
    /// Files on the host that go with it.
    pub files: Vec<String>,
    /// Apply the project's worktree template first (copied files,
    /// `CIVET_PORT`, a Setup tab); the agents then start after the copies.
    pub setup: bool,
    /// `branch` was made from the task: a taken name becomes `branch-2`…
    pub auto_branch: bool,
    /// An existing worktree (id) to run the steps in instead of creating
    /// one; `branch` is then empty and ignored.
    pub reuse: Option<String>,
    /// Told as each stage starts, ends or fails (the composer's progress).
    pub progress: Option<CreateProgress>,
    /// From the new-thread composer: selected once ready only while the
    /// composer still shows (hidden, the user went on elsewhere).
    pub composer: bool,
}

/// A stage of [`Store::create_worktree_with_steps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateStage {
    /// Creating the worktree (or finding the one to reuse).
    Workspace,
    /// The worktree template's setup.
    Setup,
    /// On-create step `i` (of the steps left after dropping empty
    /// terminal ones).
    Step(usize),
    /// The plain shell opened when no step opened a tab.
    Shell,
}

/// Where a [`CreateStage`] is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageState {
    Running,
    /// Done; the workspace stage carries the branch it ended up on.
    Done(Option<String>),
    Failed(String),
}

/// A listener for [`CreateStage`] changes.
#[derive(Clone)]
pub struct CreateProgress(pub Rc<ProgressFn>);

/// What a [`CreateProgress`] calls.
pub type ProgressFn = dyn Fn(CreateStage, StageState, &mut gpui::App);

impl std::fmt::Debug for CreateProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreateProgress")
    }
}

/// One on-create step, resolved.
#[derive(Debug, Clone)]
struct Step {
    agent: Option<AgentKind>,
    cmd: String,
    spec: Option<crate::logic::shell_words::ParsedCommand>,
}

fn err(code: &str, msg: impl Into<String>) -> CmdError {
    CmdError::new(code, msg.into())
}

/// The start of a prompt, for a title.
fn first_chars(s: &str, n: usize) -> String {
    without_image_marks(s).trim().chars().take(n).collect()
}

impl Store {
    /// `addRepo`: registers a repo or folder, then reloads the host's
    /// projects.
    pub fn add_repo(
        &mut self,
        host_id: &str,
        path: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<RepoView, CmdError>> {
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.add_repo(&h, path).await });
        let host_id = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let repo = call.await?;
            let refresh = this
                .update(cx, |s, cx| s.refresh_repos(host_id, cx))
                .map_err(gone)?;
            refresh.await;
            Ok(repo)
        })
    }

    /// `addProject`: "Add project" on a host, starting This Mac's daemon
    /// first when needed, then opens its main worktree.
    pub fn add_project(
        &mut self,
        host_id: &str,
        path: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        let connect = (host_id == "local" && !self.is_connected("local"))
            .then(|| self.connect_host(HostTarget::Local, TransportChoice::Auto, cx));
        let host_id = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            if let Some(c) = connect {
                c.await?;
            }
            let add = this
                .update(cx, |s, cx| s.add_repo(&host_id, path, cx))
                .map_err(gone)?;
            let repo = add.await?;
            this.update(cx, |s, cx| {
                let id = repo.repo.id.0.clone();
                let k = wt_key(&host_id, &id);
                // Selecting it stamps it into Recent and opens it.
                let list = s.worktrees.get(&k).cloned().unwrap_or_default();
                let main = list.iter().find(|w| w.is_main).or(list.first());
                if let Some(main) = main {
                    s.select_worktree(&host_id, &main.id.0.clone(), cx);
                }
            })
            .map_err(gone)
        })
    }

    /// `projectPanes`: live panes in any worktree of a project.
    pub fn project_panes(&self, host_id: &str, repo: &str) -> Vec<PaneId> {
        let ids: Vec<&str> = self
            .worktrees
            .get(&wt_key(host_id, repo))
            .into_iter()
            .flatten()
            .map(|w| w.id.0.as_str())
            .collect();
        self.panes
            .get(host_id)
            .into_iter()
            .flat_map(|m| m.values())
            .filter(|p| {
                p.worktree
                    .as_ref()
                    .is_some_and(|w| ids.contains(&w.0.as_str()))
            })
            .map(|p| p.id)
            .collect()
    }

    /// `requestRemoveProject`: asks, then stops tracking a project (its
    /// panes close; files and worktrees stay). A floating workspace is
    /// removed instead.
    pub fn request_remove_project(&mut self, host_id: &str, repo: &str, cx: &mut Context<Self>) {
        let Some(r) = self.repo(host_id, repo) else {
            return;
        };
        let n = self.project_panes(host_id, repo).len();
        let s = if n == 1 { "" } else { "s" };
        let panes = if n > 0 {
            format!(" Its {n} open pane{s} will be closed.")
        } else {
            String::new()
        };
        let workspace = is_workspace_repo(Some(r));
        let verb = if workspace { "Remove" } else { "Stop tracking" };
        let label = self.host_label(host_id);
        let name = &r.repo.name;
        let path = &r.repo.path;
        let req = ConfirmRequest {
            title: if workspace {
                format!("Remove workspace {name}?")
            } else {
                format!("Stop tracking {name}?")
            },
            body: if workspace {
                format!(
                    "Its links to the roots are removed, and its folder {path} on {label} too unless a task left files in it. The roots themselves are not touched.{panes}"
                )
            } else {
                format!(
                    "{path} on {label} leaves Civet; its files, branches and worktrees stay on disk, and you can add it again any time.{panes}"
                )
            },
            confirm_label: if n > 0 {
                format!("{verb} (closes {n} pane{s})")
            } else {
                verb.to_owned()
            },
            // A pane opened (or closed) while asking: ask again with the new
            // count rather than close sessions the dialog didn't mention.
            on_confirm: Rc::new({
                let (host_id, repo) = (host_id.to_owned(), repo.to_owned());
                move |_, cx| {
                    let Some(store) = crate::app_state::AppState::try_store(cx) else {
                        return;
                    };
                    store.update(cx, |st, cx| {
                        if st.project_panes(&host_id, &repo).len() == n {
                            st.remove_project(&host_id, &repo, cx).detach();
                        } else {
                            st.request_remove_project(&host_id, &repo, cx);
                        }
                    });
                }
            }),
            focus_cancel: true,
            // Closing panes ends their sessions: that stays destructive.
            safe: n == 0,
        };
        self.layout.update(cx, |l, cx| l.set_confirm(Some(req), cx));
    }

    /// `removeProject`: unregisters first (if civetd refuses, nothing has
    /// been closed yet), drops its worktrees and moves the selection off
    /// it, then closes its panes.
    pub fn remove_project(
        &mut self,
        host_id: &str,
        repo: &str,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let panes = self.project_panes(host_id, repo);
        let (h, r) = (host_id.to_owned(), repo.to_owned());
        let call = self
            .client
            .call(move |m| async move { m.remove_repo(&h, RepoId(r)).await });
        let (host_id, repo) = (host_id.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let refresh = this.update(cx, |s, cx| {
                if let Err(e) = result {
                    s.toaster
                        .error(cx, "Could not stop tracking the project", &e);
                    return None;
                }
                *s.sync.repos_gen.entry(host_id.clone()).or_default() += 1;
                if let Some(list) = s.repos.get_mut(&host_id) {
                    list.retain(|x| x.repo.id.0 != repo);
                }
                s.bump_worktree_epoch(&host_id, &repo);
                s.apply_worktree_list(&host_id, &repo, Vec::new(), cx);
                for &pane in &panes {
                    let h = host_id.clone();
                    let kill = s.client.call(move |m| async move {
                        m.kill_pane(&h, pane, Some(civet_proto::KillSignal::Hangup))
                            .await
                    });
                    let host_id = host_id.clone();
                    cx.spawn(async move |this, cx| {
                        let result = kill.await;
                        let _ = this.update(cx, |s, cx| {
                            if let Err(e) = result
                                && e.code != "notFound"
                            {
                                s.toaster.error(
                                    cx,
                                    format!(
                                        "Could not close pane {}; it may still run on the host",
                                        pane.0
                                    ),
                                    &e,
                                );
                            }
                            s.remove_pane_everywhere(&host_id, pane, cx);
                        });
                    })
                    .detach();
                }
                Some(s.refresh_repos(host_id.clone(), cx))
            });
            if let Ok(Some(t)) = refresh {
                t.await;
            }
        })
    }

    /// `checkGitRepo`.
    fn check_git_repo(&self, host_id: &str, repo: &str) -> Result<(), CmdError> {
        if is_folder_repo(self.repo(host_id, repo)) {
            return Err(err(
                "unsupported",
                "Folders and workspaces have no worktrees",
            ));
        }
        Ok(())
    }

    /// `launchAgentInNewWorktree`.
    #[allow(clippy::too_many_arguments)]
    pub fn launch_agent_in_new_worktree(
        &mut self,
        host_id: &str,
        repo: &str,
        branch: String,
        base: Option<String>,
        agent: AgentChoice,
        command: CommandSpec,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        if let Err(e) = self.check_git_repo(host_id, repo) {
            return Task::ready(Err(e));
        }
        let agent = match agent {
            AgentChoice::Claude => Some("claude".to_owned()),
            AgentChoice::Codex => Some("codex".to_owned()),
            AgentChoice::Custom => agent_of(&command, None),
        };
        let req = LaunchAgentRequest {
            repo: RepoId(repo.to_owned()),
            branch,
            base,
            worktree_path: None,
            command,
            env: Vec::new(),
            size: DEFAULT_SPAWN_SIZE,
            title,
            agent,
        };
        let h = host_id.to_owned();
        let call = self
            .client
            .call(move |m| async move { m.launch_agent(&h, req).await });
        let host_id = host_id.to_owned();
        cx.spawn(async move |this, cx| {
            let launched = call.await?;
            this.update(cx, |s, cx| {
                let (wt, pane) = (launched.worktree, launched.pane);
                let (wt_id, pane_id) = (wt.id.0.clone(), pane.id);
                s.add_pane_snapshot(&host_id, pane, cx);
                s.apply_created_worktree(&host_id, wt, cx);
                s.select_worktree(&host_id, &wt_id, cx);
                s.open_pane_in_tab(&host_id, &wt_id, pane_id, true, cx);
            })
            .map_err(gone)
        })
    }

    /// `newAgentTab` (⌥C / ⌥X / "+" → Claude Code, Codex): a tab running
    /// the configured agent command in the worktree.
    pub fn new_agent_tab(
        &mut self,
        host_id: &str,
        worktree: &str,
        kind: AgentKind,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.is_removing(host_id, worktree) {
            return Task::ready(());
        }
        let line = self.prefs.read(cx).get().agent_command_for(kind).to_owned();
        let Some(parsed) = parse_command(&line) else {
            self.toaster.error(
                cx,
                "Could not start the agent",
                &"No agent command configured",
            );
            return Task::ready(());
        };
        let start = AgentStart {
            mode: self.chat_mode(&parsed, cx),
            worktree: WorktreeId::from(worktree),
            cwd: self.worktree(host_id, worktree).map(|w| w.path.clone()),
            agent: Some(kind),
            command: parsed,
            prompt: String::new(),
            files: Vec::new(),
            read_only: false,
            title: None,
        };
        let chat = self.starts_chat(host_id, Some(kind), cx);
        let h = host_id.to_owned();
        let call = self.client.call(move |m| start.run(m, h, chat));
        let (host_id, worktree) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(pane) => {
                    let id = pane.id;
                    s.add_pane_snapshot(&host_id, pane, cx);
                    s.open_pane_in_tab(&host_id, &worktree, id, true, cx);
                }
                Err(e) => s.toaster.error(cx, "Could not start the agent", &e),
            });
        })
    }

    /// Makes a new thread's attachments usable on `host_id`
    /// (`logic::attachments`): a file on This Mac is used where it is, as
    /// a pane's drop does; anything else is uploaded into a fresh temp
    /// directory on the host. Their paths there, in order; the first one
    /// that fails stops it ("<name>: <why>").
    pub fn upload_attachments(
        &self,
        host_id: &str,
        files: Vec<Attachment>,
    ) -> impl std::future::Future<Output = Result<Vec<String>, CmdError>> + 'static + use<> {
        let host = host_id.to_owned();
        self.client.call(move |h| async move {
            let mut out = Vec::with_capacity(files.len());
            for f in files {
                let r = match f.source {
                    AttachmentSource::Local(path) => h
                        .prepare_file_drop(&host, vec![path.clone()])
                        .await
                        .and_then(|v| {
                            let d = v.into_iter().next();
                            d.as_ref().and_then(|d| d.path.clone()).ok_or_else(|| {
                                CmdError::new(
                                    "io",
                                    d.and_then(|d| d.error)
                                        .unwrap_or_else(|| format!("could not read {path}")),
                                )
                            })
                        }),
                    AttachmentSource::Bytes(data) => {
                        h.upload_file(&host, f.name.clone(), data.to_vec()).await
                    }
                };
                match r {
                    Ok(p) => out.push(p),
                    Err(e) if e.message.starts_with(&f.name) => return Err(e),
                    Err(e) => {
                        return Err(CmdError::new(e.code, format!("{}: {}", f.name, e.message)));
                    }
                }
            }
            Ok(out)
        })
    }

    /// The new-thread composer's Ask: `kind`'s agent, read-only (a chat's
    /// `read_only`, or `logic::threads::ask_args`), asked `prompt` about
    /// `files` in `worktree` (a
    /// project's main checkout or a workspace's root), listed as an Ask.
    /// Resolves to the pane once it runs; a failure is the caller's to show.
    pub fn start_ask(
        &mut self,
        host_id: &str,
        worktree: &str,
        kind: AgentKind,
        prompt: &str,
        files: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<PaneId, CmdError>> {
        let prompt = prompt.trim().to_owned();
        if prompt.is_empty() && files.is_empty() {
            return Task::ready(Err(err("invalid", "Type a question")));
        }
        let Some(wt) = self.worktree(host_id, worktree).cloned() else {
            return Task::ready(Err(err("notFound", "That checkout is gone")));
        };
        let line = self.prefs.read(cx).get().agent_command_for(kind).to_owned();
        let Some(parsed) = parse_command(&line) else {
            return Task::ready(Err(err("invalid", "No agent command configured")));
        };
        let start = AgentStart {
            worktree: wt.id.clone(),
            cwd: Some(wt.path.clone()),
            agent: Some(kind),
            command: parsed,
            title: Some(first_chars(&prompt, 80)).filter(|t| !t.is_empty()),
            prompt,
            files,
            read_only: true,
            mode: None,
        };
        let chat = self.starts_chat(host_id, Some(kind), cx);
        let h = host_id.to_owned();
        let call = self.client.call(move |m| start.run(m, h, chat));
        let (host_id, worktree) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let pane = call.await?;
            this.update(cx, |s, cx| {
                // Hidden meanwhile: the user went on elsewhere.
                let show = s.layout.read(cx).new_thread.is_some();
                s.adopt_ask(&host_id, &worktree, pane, show, cx)
            })
            .map_err(gone)
        })
    }

    /// Whether a finished run may switch `worktree` to its tab: hidden (not
    /// `show`), never in the worktree the user is in, whose tab would
    /// change under them.
    fn may_activate(&self, host_id: &str, worktree: &str, show: bool) -> bool {
        show || self
            .active
            .as_ref()
            .is_none_or(|a| a.host_id != host_id || a.worktree != worktree)
    }

    /// An Ask's pane is up: listed as an Ask, and with `show` selected (as
    /// a new thread is).
    pub fn adopt_ask(
        &mut self,
        host_id: &str,
        worktree: &str,
        pane: civet_proto::PaneInfo,
        show: bool,
        cx: &mut Context<Self>,
    ) -> PaneId {
        let (id, key) = (pane.id, thread_key(host_id, pane.id, pane.created_at_ms));
        self.add_pane_snapshot(host_id, pane, cx);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.thread_kinds.insert(key, ThreadKind::Ask);
            })
        });
        if show {
            self.select_worktree(host_id, worktree, cx);
        }
        let activate = self.may_activate(host_id, worktree, show);
        self.open_pane_in_tab(host_id, worktree, id, activate, cx);
        id
    }

    /// `setupExited`. Why only failures toast: a shell pane exiting is not
    /// news, but a setup script failing is easy to miss behind the agent.
    pub(super) fn setup_exited(
        &mut self,
        host_id: &str,
        pane: PaneId,
        exit_code: Option<i32>,
        setup: SetupPane,
        cx: &mut Context<Self>,
    ) {
        if exit_code == Some(0) {
            return;
        }
        let body = match exit_code {
            None => "killed by a signal".to_owned(),
            Some(c) => format!("exit {c}; see its Setup tab"),
        };
        self.toaster.push_with(
            cx,
            NewToast::error(format!("Setup failed in {}", setup.branch)).body(body),
            Some(Duration::from_millis(12_000)),
            ToastExtra {
                attention: None,
                target: Some(ToastTarget {
                    host_id: host_id.to_owned(),
                    worktree: Some(setup.worktree),
                    pane,
                }),
            },
        );
    }

    /// `createWorktreeWithSteps`: "New worktree" with on-create steps, each
    /// in its own tab, in order. The first agent step goes through
    /// `launch_agent` (worktree + agent in one call, unless the template
    /// runs first) and gets the first task as its last argument; terminal
    /// steps are login shells with the command typed into them.
    pub fn create_worktree_with_steps(
        &mut self,
        p: CreateWorktree,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), CmdError>> {
        // A folder's or workspace's root runs steps; it adds no worktrees.
        if p.reuse.is_none()
            && let Err(e) = self.check_git_repo(&p.host_id, &p.repo)
        {
            return Task::ready(Err(e));
        }
        let prefs = self.prefs.read(cx).get().clone();
        let prompt = p.prompt.trim().to_owned();
        let mut resolved: Vec<Step> = Vec::new();
        let raw: Vec<(Option<AgentKind>, String)> = p
            .steps
            .iter()
            .map(|st| {
                let agent = step_agent(st.kind);
                let cmd = match st.cmd.trim() {
                    "" => agent
                        .map(|a| prefs.agent_command_for(a).to_owned())
                        .unwrap_or_default(),
                    c => c.to_owned(),
                };
                (agent, cmd)
            })
            .filter(|(a, c)| a.is_some() || !c.is_empty())
            .collect();
        let first_agent = raw.iter().position(|(a, _)| a.is_some());
        for (i, (agent, cmd)) in raw.into_iter().enumerate() {
            let spec = match agent {
                None => None,
                Some(_) => {
                    let Some(spec) = parse_command(&cmd) else {
                        return Task::ready(Err(err(
                            "invalid",
                            format!("Step {}: enter a command", i + 1),
                        )));
                    };
                    Some(spec)
                }
            };
            resolved.push(Step { agent, cmd, spec });
        }
        let steps = resolved;
        // A chat starts in a worktree that exists: no `launch_agent`.
        let first_is_chat =
            first_agent.is_some_and(|i| self.starts_chat(&p.host_id, steps[i].agent, cx));
        let task_text = prompt_with(&prompt, &p.files);
        let client = self.client.clone();
        let main = self
            .worktrees_of(&p.host_id)
            .into_iter()
            .find(|w| w.repo.0 == p.repo && w.is_main)
            .cloned();
        let reuse = p
            .reuse
            .as_ref()
            .map(|id| self.worktree(&p.host_id, id).cloned());
        let progress = p.progress.clone();
        let report = move |this: &gpui::WeakEntity<Store>,
                           cx: &mut gpui::AsyncApp,
                           stage: CreateStage,
                           state: StageState| {
            if let Some(pr) = &progress {
                let pr = pr.clone();
                let _ = this.update(cx, move |_, cx| (pr.0)(stage, state, cx));
            }
        };

        cx.spawn(async move |this, cx| {
            let host_id = p.host_id.clone();
            let mut opened: Vec<Option<PaneId>> = vec![None; steps.len()];
            let mut branch = p.branch.trim().to_owned();
            let mut launched = false;
            let title_for = |name: &str| {
                Some(first_chars(&prompt, 80))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| name.to_owned())
            };

            report(&this, cx, CreateStage::Workspace, StageState::Running);
            let found =
                match reuse {
                    Some(wt) => Some(wt.ok_or_else(|| err("notFound", "That worktree is gone"))),
                    None if branch.is_empty() => Some(main.ok_or_else(|| {
                        err("notFound", "This project's main checkout was not found")
                    })),
                    None => None,
                };
            if found.is_some() {
                branch.clear();
            }
            let worktree: WorktreeInfo = if let Some(found) = found {
                match found {
                    Ok(wt) => wt,
                    Err(e) => {
                        report(
                            &this,
                            cx,
                            CreateStage::Workspace,
                            StageState::Failed(e.message.clone()),
                        );
                        return Err(e);
                    }
                }
            } else {
                let stem = branch.clone();
                let mut n = 1;
                loop {
                    let result = if p.setup || first_agent.is_none() || first_is_chat {
                        let (h, r, b, base) = (
                            host_id.clone(),
                            p.repo.clone(),
                            branch.clone(),
                            p.base.clone(),
                        );
                        client
                            .call(move |m| async move {
                                m.create_worktree(&h, RepoId(r), b, base, None).await
                            })
                            .await
                    } else {
                        let i = first_agent.unwrap_or_default();
                        let mut spec = steps[i].spec.clone().unwrap_or_else(|| unreachable!());
                        if !task_text.is_empty() {
                            spec.command.push_prompt(task_text.clone());
                        }
                        let req = LaunchAgentRequest {
                            repo: RepoId(p.repo.clone()),
                            branch: branch.clone(),
                            base: p.base.clone(),
                            worktree_path: None,
                            agent: agent_of(&spec.command, steps[i].agent.map(AgentKind::as_str)),
                            command: spec.command,
                            env: spec.env,
                            size: DEFAULT_SPAWN_SIZE,
                            title: Some(title_for(&branch)),
                        };
                        let h = host_id.clone();
                        report(&this, cx, CreateStage::Step(i), StageState::Running);
                        match client
                            .call(move |m| async move { m.launch_agent(&h, req).await })
                            .await
                        {
                            Ok(res) => {
                                let id = res.pane.id;
                                this.update(cx, |s, cx| {
                                    s.add_pane_snapshot(&host_id, res.pane, cx)
                                })
                                .map_err(gone)?;
                                opened[i] = Some(id);
                                launched = true;
                                report(&this, cx, CreateStage::Step(i), StageState::Done(None));
                                Ok(res.worktree)
                            }
                            Err(e) => Err(e),
                        }
                    };
                    match result {
                        Ok(wt) => break wt,
                        Err(e)
                            if p.auto_branch
                                && n < MAX_BRANCH_SUFFIX
                                && e.code == "alreadyExists" =>
                        {
                            n += 1;
                            branch = format!("{stem}-{n}");
                        }
                        Err(e) => {
                            report(
                                &this,
                                cx,
                                CreateStage::Workspace,
                                StageState::Failed(e.message.clone()),
                            );
                            if !p.setup && first_agent.is_some() && !first_is_chat {
                                // The agent never started either.
                                let i = first_agent.unwrap_or_default();
                                report(
                                    &this,
                                    cx,
                                    CreateStage::Step(i),
                                    StageState::Failed(e.message.clone()),
                                );
                            }
                            return Err(e);
                        }
                    }
                }
            };
            report(
                &this,
                cx,
                CreateStage::Workspace,
                StageState::Done(Some(worktree_branch(&worktree))),
            );

            let mut setup: Option<WorktreeSetup> = None;
            if !branch.is_empty() && p.setup {
                report(&this, cx, CreateStage::Setup, StageState::Running);
                let (h, w) = (host_id.clone(), worktree.id.clone());
                let result = client
                    .call(move |m| async move { m.setup_worktree(&h, w, DEFAULT_SPAWN_SIZE).await })
                    .await;
                let wt_id = worktree.id.0.clone();
                let br = branch.clone();
                let setup_state = match &result {
                    Ok(_) => StageState::Done(None),
                    Err(e) => StageState::Failed(e.message.clone()),
                };
                setup = this
                    .update(cx, |s, cx| match result {
                        Err(e) => {
                            s.toaster
                                .error(cx, format!("Worktree setup failed for {br}"), &e);
                            None
                        }
                        Ok(setup) => {
                            if let Some(pane) = &setup.setup_pane {
                                let id = pane.id;
                                s.add_pane_snapshot(&host_id, pane.clone(), cx);
                                // Why: a quick script can exit before this reply
                                // arrives; its PaneExited found no entry then.
                                let now = s.pane(&host_id, id).map_or_else(
                                    || (pane.exited, pane.exit_code),
                                    |p| (p.exited, p.exit_code),
                                );
                                let entry = SetupPane {
                                    worktree: wt_id.clone(),
                                    branch: br.clone(),
                                };
                                if now.0 {
                                    s.setup_exited(&host_id, id, now.1, entry, cx);
                                } else {
                                    s.sync
                                        .setup_panes
                                        .insert(ws_key(&host_id, &id.0.to_string()), entry);
                                }
                            }
                            if !setup.warnings.is_empty() {
                                s.toaster.push(
                                    cx,
                                    NewToast::error(format!("Worktree template: {br}"))
                                        .body(setup.warnings.join("\n")),
                                    Some(Duration::from_millis(12_000)),
                                );
                            }
                            Some(setup)
                        }
                    })
                    .map_err(gone)?;
                report(&this, cx, CreateStage::Setup, setup_state);
            }
            if !branch.is_empty() {
                let wt = worktree.clone();
                this.update(cx, |s, cx| s.apply_created_worktree(&host_id, wt, cx))
                    .map_err(gone)?;
            }

            for (i, st) in steps.iter().enumerate() {
                if Some(i) == first_agent && launched {
                    continue;
                }
                let title = (Some(i) == first_agent)
                    .then(|| {
                        // One that is only images has no words.
                        Some(first_chars(&prompt, 80))
                            .filter(|t| !t.is_empty())
                            .or_else(|| (!branch.is_empty()).then(|| branch.clone()))
                    })
                    .flatten();
                let h = host_id.clone();
                report(&this, cx, CreateStage::Step(i), StageState::Running);
                let result = match st.spec.clone() {
                    Some(command) => {
                        let mine = Some(i) == first_agent;
                        let (chat, mode) = this
                            .update(cx, |s, cx| {
                                let chat = s.starts_chat(&host_id, st.agent, cx);
                                (chat, s.chat_mode(&command, cx))
                            })
                            .map_err(gone)?;
                        let start = AgentStart {
                            worktree: worktree.id.clone(),
                            cwd: Some(worktree.path.clone()),
                            agent: st.agent,
                            command,
                            prompt: if mine { prompt.clone() } else { String::new() },
                            files: if mine { p.files.clone() } else { Vec::new() },
                            read_only: false,
                            title,
                            mode,
                        };
                        client.call(move |m| start.run(m, h, chat)).await
                    }
                    None => {
                        let req = SpawnPaneRequest {
                            worktree: Some(worktree.id.clone()),
                            cwd: Some(worktree.path.clone()),
                            command: None,
                            env: Vec::new(),
                            size: DEFAULT_SPAWN_SIZE,
                            title,
                            agent: None,
                        };
                        client
                            .call(move |m| async move { m.spawn_pane(&h, req).await })
                            .await
                    }
                };
                let result = match result {
                    Ok(pane) => {
                        let id = pane.id;
                        this.update(cx, |s, cx| s.add_pane_snapshot(&host_id, pane, cx))
                            .map_err(gone)?;
                        opened[i] = Some(id);
                        if st.agent.is_none() {
                            client
                                .hosts
                                .write_input(&host_id, id, format!("{}\r", st.cmd).into_bytes())
                                .map(|_| ())
                        } else {
                            Ok(())
                        }
                    }
                    Err(e) => Err(e),
                };
                report(
                    &this,
                    cx,
                    CreateStage::Step(i),
                    match &result {
                        Ok(()) => StageState::Done(None),
                        Err(e) => StageState::Failed(e.message.clone()),
                    },
                );
                if let Err(e) = result {
                    this.update(cx, |s, cx| {
                        s.toaster
                            .error(cx, format!("On-create step {} failed", i + 1), &e)
                    })
                    .map_err(gone)?;
                }
            }
            let mut extra_shell = None;
            if opened.iter().all(Option::is_none) {
                let req = SpawnPaneRequest {
                    worktree: Some(worktree.id.clone()),
                    cwd: Some(worktree.path.clone()),
                    command: None,
                    env: Vec::new(),
                    size: DEFAULT_SPAWN_SIZE,
                    title: None,
                    agent: None,
                };
                let h = host_id.clone();
                report(&this, cx, CreateStage::Shell, StageState::Running);
                match client
                    .call(move |m| async move { m.spawn_pane(&h, req).await })
                    .await
                {
                    Ok(pane) => {
                        extra_shell = Some(pane.id);
                        this.update(cx, |s, cx| s.add_pane_snapshot(&host_id, pane, cx))
                            .map_err(gone)?;
                        report(&this, cx, CreateStage::Shell, StageState::Done(None));
                    }
                    Err(e) => report(&this, cx, CreateStage::Shell, StageState::Failed(e.message)),
                }
            }

            this.update(cx, |s, cx| {
                let wt_id = worktree.id.0.clone();
                let show = !p.composer || s.layout.read(cx).new_thread.is_some();
                let activate = s.may_activate(&host_id, &wt_id, show);
                if show {
                    s.select_worktree(&host_id, &wt_id, cx);
                }
                // The Setup tab comes first, left of the agents it prepares.
                if let Some(pane) = setup.as_ref().and_then(|x| x.setup_pane.as_ref()) {
                    s.open_pane_in_tab(&host_id, &wt_id, pane.id, false, cx);
                }
                let all: Vec<PaneId> = opened
                    .iter()
                    .flatten()
                    .copied()
                    .chain(extra_shell)
                    .collect();
                for &pane in &all {
                    s.open_pane_in_tab(&host_id, &wt_id, pane, false, cx);
                }
                let focus = opened
                    .get(first_agent.unwrap_or(0))
                    .copied()
                    .flatten()
                    .or(all.first().copied());
                if let Some(focus) = focus {
                    s.open_pane_in_tab(&host_id, &wt_id, focus, activate, cx);
                }
                let mut done: Vec<String> = steps
                    .iter()
                    .map(|st| {
                        if st.agent.is_some() {
                            format!("opened {}", st.cmd)
                        } else {
                            format!("ran {}", st.cmd)
                        }
                    })
                    .collect();
                if let Some(setup) = &setup {
                    if !setup.copied.is_empty() {
                        let what = if setup.copied.len() == 1 {
                            setup.copied[0].clone()
                        } else {
                            format!("{} files", setup.copied.len())
                        };
                        done.insert(0, format!("copied {what}"));
                    }
                    if setup.setup_pane.is_some() {
                        done.insert(0, "setup running".into());
                    }
                }
                let label = if done.is_empty() {
                    "no on-create steps".to_owned()
                } else {
                    done.join(", ")
                };
                let what = if branch.is_empty() {
                    format!("Opened in {}", worktree_branch(&worktree))
                } else {
                    format!("Created {branch}")
                };
                s.toaster
                    .info(cx, format!("{what} · {label}"), Duration::from_millis(3200));
            })
            .map_err(gone)
        })
    }

    /// `removeWorktree`: removes a worktree on the host in the background
    /// (only it is marked `removing`), then closes the panes that ran in
    /// it. A second call while one is in flight is ignored; git's refusal is
    /// kept in `remove_refused` ("Remove anyway"); a worktree the host no
    /// longer knows counts as removed. Resolves true once removed; `quiet`
    /// leaves out the success toast.
    pub fn remove_worktree(
        &mut self,
        host_id: &str,
        worktree: &str,
        force: bool,
        quiet: bool,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let key = ws_key(host_id, worktree);
        if self.removing.contains(&key) {
            return Task::ready(false);
        }
        let wt = self.worktree(host_id, worktree).cloned();
        let name = wt
            .as_ref()
            .and_then(|w| w.branch.clone())
            .unwrap_or_else(|| worktree.to_owned());
        self.removing.insert(key.clone());
        cx.notify();
        // Why: a forced removal deletes files under running sessions; an
        // agent still writing there makes git fail ("Directory not empty").
        // A plain removal may be refused (dirty), so its sessions are only
        // closed once git has succeeded.
        if force {
            self.close_worktree_panes(host_id, worktree, cx);
        }
        let (h, w) = (host_id.to_owned(), WorktreeId::from(worktree));
        let call = self
            .client
            .call(move |m| async move { m.remove_worktree(&h, w, force).await });
        let (host_id, worktree) = (host_id.to_owned(), worktree.to_owned());
        cx.spawn(async move |this, cx| {
            let result = call.await;
            this.update(cx, |s, cx| {
                s.removing.remove(&key);
                if let Err(e) = result
                    && e.code != "notFound"
                {
                    s.remove_refused.insert(key.clone(), e.message.clone());
                    s.toaster.error(cx, format!("Could not remove {name}"), &e);
                    if let Some(wt) = &wt {
                        s.refresh_worktrees(host_id.clone(), wt.repo.0.clone(), cx)
                            .detach();
                    }
                    cx.notify();
                    return false;
                }
                s.remove_refused.remove(&key);
                if let Some(wt) = &wt {
                    s.bump_worktree_epoch(&host_id, &wt.repo.0);
                }
                if s.prefs.read(cx).get().archived_worktrees.contains_key(&key) {
                    s.set_worktree_archived(&host_id, &worktree, false, cx);
                }
                s.close_worktree_panes(&host_id, &worktree, cx);
                s.workspaces.remove(&key);
                s.save_browser_tabs(cx);
                if let Some(wt) = &wt
                    && let Some(list) = s.worktrees.get_mut(&wt_key(&host_id, &wt.repo.0))
                {
                    list.retain(|w| w.id.0 != worktree);
                }
                s.mru.retain(|k| k != &key);
                // Why: the removal can take a while; if the user moved to
                // another worktree meanwhile, leave the selection alone.
                if s.active_key().as_deref() == Some(key.as_str()) {
                    let main = s
                        .worktrees_of(&host_id)
                        .into_iter()
                        .find(|w| w.is_main && wt.as_ref().is_none_or(|x| w.repo == x.repo))
                        .map(|w| w.id.0.clone());
                    match main {
                        Some(main) => s.select_worktree(&host_id, &main, cx),
                        None => s.active = None,
                    }
                }
                if let Some(wt) = &wt {
                    s.refresh_worktrees(host_id.clone(), wt.repo.0.clone(), cx)
                        .detach();
                }
                if !quiet {
                    let label = s.host_label(&host_id);
                    s.toaster.info(
                        cx,
                        format!("Removed {name} on {label}"),
                        Duration::from_millis(3200),
                    );
                }
                cx.notify();
                true
            })
            .unwrap_or(false)
        })
    }

    fn close_worktree_panes(&mut self, host_id: &str, worktree: &str, cx: &mut Context<Self>) {
        let panes: Vec<PaneId> = self
            .panes_of_worktree(host_id, worktree)
            .iter()
            .map(|p| p.id)
            .collect();
        for pane in panes {
            let h = host_id.to_owned();
            let kill = self.client.call(move |m| async move {
                m.kill_pane(&h, pane, Some(civet_proto::KillSignal::Hangup))
                    .await
            });
            let host_id = host_id.to_owned();
            cx.spawn(async move |this, cx| {
                let _ = kill.await;
                let _ = this.update(cx, |s, cx| s.remove_pane_everywhere(&host_id, pane, cx));
            })
            .detach();
        }
    }

    /// `sortedHostIds`: the user's drag order, then new hosts.
    pub fn sorted_host_ids(&self, cx: &gpui::App) -> Vec<String> {
        apply_order(
            &self.host_order,
            Some(&self.prefs.read(cx).get().host_order),
        )
    }

    /// `sortedRepos`: a host's repos in sidebar order.
    pub fn sorted_repos(&self, host_id: &str, cx: &gpui::App) -> Vec<&RepoView> {
        let repos = self.repos.get(host_id).map(Vec::as_slice).unwrap_or(&[]);
        let ids: Vec<String> = repos.iter().map(|r| r.repo.id.0.clone()).collect();
        let prefs = self.prefs.read(cx).get();
        apply_order(&ids, prefs.repo_order.get(host_id).map(Vec::as_slice))
            .into_iter()
            .filter_map(|id| repos.iter().find(|r| r.repo.id.0 == id))
            .collect()
    }

    /// `allWorktrees`: (host, worktree) in sidebar order (floating
    /// workspaces, then the projects by section); `visible_only` skips
    /// collapsed hosts and repos, a closed "Other projects" group and
    /// archived worktrees.
    pub fn all_worktrees(&self, visible_only: bool, cx: &gpui::App) -> Vec<(String, WorktreeInfo)> {
        let prefs = self.prefs.read(cx).get();
        let mut out = Vec::new();
        for host_id in self.sorted_host_ids(cx) {
            if visible_only && prefs.collapsed_hosts.contains_key(&host_id) {
                continue;
            }
            let workspaces = self
                .sorted_repos(&host_id, cx)
                .into_iter()
                .filter(|r| is_workspace_repo(Some(r)))
                .map(|r| r.repo.id.0.clone());
            let sections = self.project_sections(&host_id, cx);
            let other_open = !visible_only || self.other_projects_open(&host_id, cx);
            // Floating workspaces: never collapsed by default.
            let repos: Vec<(String, Section)> = workspaces
                .map(|r| (r, Section::Recent))
                .chain(
                    sections
                        .walk(other_open)
                        .map(|r| (r.clone(), sections.section_of(r).unwrap_or(Section::Other))),
                )
                .collect();
            for (repo, section) in repos {
                let k = wt_key(&host_id, &repo);
                // Folder projects and workspaces are single rows: never
                // collapsed.
                let single = self
                    .repo(&host_id, &repo)
                    .is_some_and(|r| is_folder_repo(Some(r)) || is_workspace_repo(Some(r)));
                if visible_only
                    && !single
                    && self.repo_collapsed_in(&host_id, &repo, section, prefs)
                {
                    continue;
                }
                for wt in self.worktrees.get(&k).into_iter().flatten() {
                    if visible_only
                        && prefs
                            .archived_worktrees
                            .contains_key(&ws_key(&host_id, &wt.id.0))
                    {
                        continue;
                    }
                    out.push((host_id.clone(), wt.clone()));
                }
            }
        }
        out
    }

    /// `setWorktreeLabelCleared`: hides a row's current branch, task title
    /// and PR badge (None: shows them again).
    pub fn set_worktree_label_cleared(
        &mut self,
        host_id: &str,
        worktree: &str,
        cleared: Option<ClearedLabel>,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| match cleared {
                Some(c) => {
                    v.cleared_labels.insert(key, c);
                }
                None => {
                    v.cleared_labels.remove(&key);
                }
            })
        });
    }

    /// `setWorktreeArchived`: archiving the selected worktree moves the
    /// selection to its repo's main one.
    pub fn set_worktree_archived(
        &mut self,
        host_id: &str,
        worktree: &str,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        let key = ws_key(host_id, worktree);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if archived {
                    v.archived_worktrees.insert(key.clone(), true);
                } else {
                    v.archived_worktrees.remove(&key);
                }
            })
        });
        if archived && self.active_key().as_deref() == Some(key.as_str()) {
            let repo = self.worktree(host_id, worktree).map(|w| w.repo.clone());
            let main = self
                .worktrees_of(host_id)
                .into_iter()
                .find(|w| w.is_main && repo.as_ref().is_none_or(|r| &w.repo == r))
                .map(|w| w.id.0.clone());
            if let Some(main) = main {
                self.select_worktree(host_id, &main, cx);
            }
        }
    }

    /// ⌥` : back to the previously selected worktree.
    pub fn select_previous_worktree(&mut self, cx: &mut Context<Self>) {
        let cur = self.active_key();
        let all = self.all_worktrees(false, cx);
        let hit = self
            .mru
            .iter()
            .filter(|k| Some(*k) != cur.as_ref())
            .find_map(|key| {
                all.iter()
                    .find(|(h, wt)| &ws_key(h, &wt.id.0) == key)
                    .map(|(h, wt)| (h.clone(), wt.id.0.clone()))
            });
        if let Some((h, w)) = hit {
            self.select_worktree(&h, &w, cx);
        }
    }

    /// ⌥↑ / ⌥↓ : previous / next worktree in the sidebar.
    pub fn cycle_worktree(&mut self, dir: i32, cx: &mut Context<Self>) {
        let list = self.all_worktrees(true, cx);
        if list.is_empty() {
            return;
        }
        let i = self
            .active
            .as_ref()
            .and_then(|a| {
                list.iter()
                    .position(|(h, wt)| h == &a.host_id && wt.id.0 == a.worktree)
            })
            .map_or(-1, |i| i as i64);
        let n = list.len() as i64;
        let next = (i + dir as i64 + n).rem_euclid(n) as usize;
        let (h, w) = (list[next].0.clone(), list[next].1.id.0.clone());
        self.select_worktree(&h, &w, cx);
    }

    /// A project header's click (opening a project is not activity).
    pub fn toggle_repo_collapsed(&mut self, host_id: &str, repo: &str, cx: &mut Context<Self>) {
        let collapsed = self.repo_collapsed(host_id, repo, cx);
        self.set_repo_collapsed(host_id, repo, !collapsed, cx);
    }

    pub fn toggle_host_collapsed(&mut self, host_id: &str, cx: &mut Context<Self>) {
        let k = host_id.to_owned();
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                if v.collapsed_hosts.remove(&k).is_none() {
                    v.collapsed_hosts.insert(k, true);
                }
            })
        });
        cx.notify();
    }
}
