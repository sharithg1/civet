//! [`SessionManager`]: repos, worktrees, panes, input, subscriptions.

mod chats;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use civet_proto::{
    AgentStatus, ChatInput, ClientId, Event, InputMessage, KillSignal, LaunchAgentRequest, PaneId,
    PaneInfo, ProjectInfo, ProjectKind, PromptTrigger, QueuedPrompt, RepoId, RepoInfo,
    ScrollbackPage, ScrollbackRequest, SpawnPaneRequest, TermSize, WorkspaceInfo, WorktreeId,
    WorktreeInfo, WorktreeSetup, WorktreeTemplate, WorktreeTemplateInfo,
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::activity::{self, ActivityStore, PaneFacts, Recorder};
use crate::chat::{self, Chat};
use crate::files::Scope;
use crate::git::{
    Git, branch_dir_name, canonical_lenient, canonical_or_same, parse_worktree_porcelain,
    path_string, repo_id_for,
};
use crate::hooks::{self, HookFiles, ShellKind, basename};
use crate::pane::{Pane, SpawnParams, lock};
use crate::prompts::{self, PromptQueues};
use crate::subscription::Subscription;
use crate::templates;
use crate::watch::{WorktreeWatch, common_dir};
use crate::workspaces::{self, StoredWorkspace, WORKSPACES_FILE};
use crate::{ENV_WORKTREE, InputOutcome, KNOWN_AGENTS, SessionConfig, SessionError};

/// Event broadcast capacity.
const EVENT_CAPACITY: usize = 1024;
/// Status ticker period (heuristics).
const TICK: Duration = Duration::from_millis(50);
/// Hook files are polled every this many ticks (250 ms).
const HOOK_POLL_TICKS: u32 = 5;
const REPOS_FILE: &str = "repos.json";
/// Files trashed from the Files tab (see [`crate::fileops`]).
const TRASH_DIR: &str = "trash";
/// Under the state dir: new worktrees, by repo ([`SessionManager::worktrees_dir`]).
const WORKTREES_DIR: &str = "worktrees";

/// A registered repository (or folder project) as persisted in
/// `repos.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRepo {
    id: String,
    name: String,
    path: String,
    /// Missing in files written before folder projects: a repository.
    #[serde(default)]
    kind: ProjectKind,
    /// A floating workspace seen as a folder project (its directory is the
    /// folder). Never in `repos.json`: workspaces have their own file.
    #[serde(skip)]
    workspace: bool,
}

impl From<&StoredWorkspace> for StoredRepo {
    fn from(w: &StoredWorkspace) -> Self {
        Self {
            id: w.id.clone(),
            name: w.name.clone(),
            path: w.path.clone(),
            kind: ProjectKind::Folder,
            workspace: true,
        }
    }
}

impl StoredRepo {
    fn is_folder(&self) -> bool {
        self.kind == ProjectKind::Folder
    }

    /// Unsupported for a folder project: `what` needs git.
    fn require_git(&self, what: &str) -> Result<(), SessionError> {
        if self.is_folder() {
            let kind = if self.workspace {
                "workspace"
            } else {
                "folder"
            };
            return Err(SessionError::Unsupported(format!(
                "{} is a {kind}, not a git repository: no {what}",
                self.name
            )));
        }
        Ok(())
    }

    /// The only "worktree" of a folder project: its root.
    fn folder_root(&self) -> WorktreeInfo {
        let path = path_string(&canonical_lenient(Path::new(&self.path)));
        WorktreeInfo {
            id: WorktreeId(path.clone()),
            repo: RepoId(self.id.clone()),
            path,
            branch: None,
            head: None,
            is_main: true,
            locked: false,
        }
    }
}

struct Inner {
    config: SessionConfig,
    shell: String,
    git: Git,
    hook_files: HookFiles,
    events: broadcast::Sender<Event>,
    panes: Mutex<BTreeMap<PaneId, Arc<Pane>>>,
    /// Agent chats: panes without a terminal (see [`crate::chat`]).
    chats: Mutex<BTreeMap<PaneId, Arc<Chat>>>,
    /// Every id that is or was a chat's in this run.
    chat_ids: Mutex<HashSet<PaneId>>,
    chat_host: Arc<chat::Host>,
    next_pane: AtomicU64,
    repos: tokio::sync::Mutex<Vec<StoredRepo>>,
    /// Floating workspaces (`workspaces.json`, see [`crate::workspaces`]).
    workspaces: tokio::sync::Mutex<Vec<StoredWorkspace>>,
    pushed_branches: crate::lifecycle::PushedBranches,
    /// Host-saved worktree templates by repo id (`worktree-templates.json`).
    templates: tokio::sync::Mutex<BTreeMap<String, WorktreeTemplate>>,
    /// `CIVET_PORT` by worktree id (`worktree-ports.json`).
    ports: Mutex<BTreeMap<String, u16>>,
    /// Queued prompts and pending Enter presses (see [`crate::prompts`]);
    /// driven by the status ticker.
    prompts: Mutex<PromptQueues>,
    shutdown: AtomicBool,
    activity: Arc<Mutex<ActivityStore>>,
}

/// Owns repos/worktrees, panes, input sequencing and subscriptions.
/// Clone = same manager (Arc inside). Send + Sync.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionManager")
            .field("state_dir", &self.inner.config.state_dir)
            .field("shell", &self.inner.shell)
            .field("panes", &lock(&self.inner.panes).len())
            .finish_non_exhaustive()
    }
}

fn default_shell(configured: Option<&str>) -> String {
    if let Some(s) = configured.filter(|s| !s.is_empty()) {
        return s.to_owned();
    }
    if let Some(s) = std::env::var("SHELL").ok().filter(|s| !s.is_empty()) {
        return s;
    }
    if Path::new("/bin/bash").exists() {
        "/bin/bash".to_owned()
    } else {
        "/bin/sh".to_owned()
    }
}

/// `~` / `~/x` → home-relative path.
pub(crate) fn expand_home(p: &str) -> PathBuf {
    if p == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(p));
    }
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

fn load_repos(path: &Path) -> Vec<StoredRepo> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    match serde_json::from_slice(&data) {
        Ok(v) => v,
        Err(e) => {
            let backup = path.with_extension("json.corrupt");
            tracing::warn!(
                "corrupt {} ({e}); moved to {}",
                path.display(),
                backup.display()
            );
            let _ = std::fs::rename(path, &backup);
            Vec::new()
        }
    }
}

/// `path` (`~` expanded) if it is a directory, else InvalidArgument.
fn project_dir(path: &str) -> Result<PathBuf, SessionError> {
    let dir = expand_home(path.trim());
    if !dir.is_dir() {
        return Err(SessionError::InvalidArgument(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    Ok(dir)
}

/// First word of a command string (for `program` given as a whole string).
fn first_word(s: &str) -> &str {
    s.split_whitespace().next().unwrap_or("")
}

fn is_command_string(cmd: &civet_proto::CommandSpec) -> bool {
    cmd.args.is_empty() && cmd.program.trim().contains(char::is_whitespace)
}

impl SessionManager {
    /// Loads `<state_dir>/repos.json` (missing = empty), creates
    /// `<state_dir>/status/`, writes `<state_dir>/hooks/`, starts the status
    /// ticker thread.
    pub fn new(config: SessionConfig) -> Result<Self, SessionError> {
        std::fs::create_dir_all(config.state_dir.join("status"))?;
        let hook_files = hooks::install(&config.state_dir, config.cli_program.as_deref())?;
        let repos = load_repos(&config.state_dir.join(REPOS_FILE));
        let stored_workspaces: Vec<StoredWorkspace> =
            templates::load_json(&config.state_dir.join(WORKSPACES_FILE));
        stored_workspaces.iter().for_each(workspaces::ensure_links);
        let host_templates =
            templates::load_json(&config.state_dir.join(templates::HOST_TEMPLATES_FILE));
        let ports = templates::load_json(&config.state_dir.join(templates::PORTS_FILE));
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let activity_dir = config.state_dir.join(activity::ACTIVITY_DIR);
        let activity = Arc::new(Mutex::new(ActivityStore::new(activity_dir.clone())));
        let shell = default_shell(config.shell.as_deref());
        let inner = Arc::new_cyclic(|weak| Inner {
            chat_host: chats::host(&config, &shell, &hook_files, &events, weak.clone()),
            chats: Mutex::new(BTreeMap::new()),
            chat_ids: Mutex::new(HashSet::new()),
            shell,
            git: Git::new(config.git.clone()),
            hook_files,
            events,
            panes: Mutex::new(BTreeMap::new()),
            next_pane: AtomicU64::new(1),
            repos: tokio::sync::Mutex::new(repos),
            workspaces: tokio::sync::Mutex::new(stored_workspaces),
            pushed_branches: Default::default(),
            templates: tokio::sync::Mutex::new(host_templates),
            ports: Mutex::new(ports),
            prompts: Mutex::new(PromptQueues::default()),
            shutdown: AtomicBool::new(false),
            activity,
            config,
        });
        chats::restore(&inner);
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("civet-status-ticker".into())
            .spawn(move || ticker(weak))?;
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("civet-worktree-watch".into())
            .spawn(move || worktree_watcher(weak))?;
        let recorder = Recorder::new(
            inner.activity.clone(),
            inner.git.clone(),
            activity_dir.join("index.tmp"),
        );
        let events = inner.events.subscribe();
        let (weak, alive) = (Arc::downgrade(&inner), Arc::downgrade(&inner));
        std::thread::Builder::new()
            .name("civet-activity".into())
            .spawn(move || {
                let pane = move |id| pane_facts(&weak, id);
                let alive = move || {
                    alive
                        .upgrade()
                        .is_some_and(|i| !i.shutdown.load(Ordering::SeqCst))
                };
                activity::run(recorder, events, pane, alive)
            })?;
        Ok(Self { inner })
    }

    /// All daemon events (pane lifecycle, titles, status, bells, repo
    /// changes). Lagging receivers lose events (broadcast); capacity 1024.
    pub fn subscribe_events(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// The shell used for panes.
    pub fn shell(&self) -> &str {
        &self.inner.shell
    }

    fn emit(&self, e: Event) {
        let _ = self.inner.events.send(e);
    }

    // ----- repos & worktrees -------------------------------------------

    async fn save_repos(&self, repos: &[StoredRepo]) -> Result<(), SessionError> {
        let path = self.inner.config.state_dir.join(REPOS_FILE);
        let data = serde_json::to_vec_pretty(repos).map_err(std::io::Error::other)?;
        tokio::task::spawn_blocking(move || hooks::write_atomic(&path, &data))
            .await
            .map_err(std::io::Error::other)??;
        Ok(())
    }

    async fn repo_info(&self, r: &StoredRepo) -> RepoInfo {
        let path = Path::new(&r.path);
        let default_branch = if !r.is_folder() && path.is_dir() {
            self.inner.git.default_branch(path).await
        } else {
            None
        };
        RepoInfo {
            id: RepoId(r.id.clone()),
            name: r.name.clone(),
            path: r.path.clone(),
            default_branch,
        }
    }

    /// A registered project, or a floating workspace as the folder project
    /// it is to everything but the workspace requests.
    async fn find_repo(&self, repo: &RepoId) -> Result<StoredRepo, SessionError> {
        let found = self
            .inner
            .repos
            .lock()
            .await
            .iter()
            .find(|r| r.id == repo.0)
            .cloned();
        if let Some(r) = found {
            return Ok(r);
        }
        self.inner
            .workspaces
            .lock()
            .await
            .iter()
            .find(|w| w.id == repo.0)
            .map(StoredRepo::from)
            .ok_or_else(|| SessionError::NotFound(format!("repo {repo}")))
    }

    // ----- floating workspaces -----------------------------------------

    async fn save_workspaces(&self, list: &[StoredWorkspace]) -> Result<(), SessionError> {
        let path = self.inner.config.state_dir.join(WORKSPACES_FILE);
        let data = serde_json::to_vec_pretty(list).map_err(std::io::Error::other)?;
        tokio::task::spawn_blocking(move || hooks::write_atomic(&path, &data))
            .await
            .map_err(std::io::Error::other)??;
        Ok(())
    }

    /// The workspace whose directory is `worktree`, if it is one.
    async fn workspace_at(&self, worktree: &WorktreeId) -> Option<StoredWorkspace> {
        let list = self.inner.workspaces.lock().await;
        list.iter().find(|w| w.path == worktree.0).cloned()
    }

    /// Floating workspaces, in the order created.
    pub async fn list_workspaces(&self) -> Vec<WorkspaceInfo> {
        let list = self.inner.workspaces.lock().await;
        list.iter().map(StoredWorkspace::info).collect()
    }

    /// Create a floating workspace: a directory under
    /// `<state>/workspaces` with a link to each of `roots` (paths anywhere
    /// on the host, see [`crate::workspaces`]). Persists workspaces.json
    /// and emits ReposChanged. AlreadyExists if the name is taken;
    /// InvalidArgument for a bad name or root.
    pub async fn create_workspace(
        &self,
        name: &str,
        roots: &[String],
    ) -> Result<WorkspaceInfo, SessionError> {
        let name = workspaces::check_name(name)?;
        let info = {
            let mut list = self.inner.workspaces.lock().await;
            if list.iter().any(|w| w.name == name) {
                return Err(SessionError::AlreadyExists(format!("workspace {name}")));
            }
            let mut ws = workspaces::create(&self.inner.config.state_dir, &name)?;
            let linked = workspaces::resolve_roots(roots, Path::new(&ws.path))
                .and_then(|paths| workspaces::set_roots(&mut ws, paths));
            if let Err(e) = linked {
                workspaces::remove(&ws);
                return Err(e);
            }
            list.push(ws.clone());
            if let Err(e) = self.save_workspaces(&list).await {
                list.pop();
                workspaces::remove(&ws);
                return Err(e);
            }
            tracing::info!(workspace = %ws.id, path = %ws.path, "workspace created");
            ws.info()
        };
        self.emit(Event::ReposChanged);
        Ok(info)
    }

    /// Replace a workspace's roots (see [`workspaces::set_roots`]). Emits
    /// ReposChanged. Panes already running keep their environment.
    pub async fn set_workspace_roots(
        &self,
        workspace: &RepoId,
        roots: &[String],
    ) -> Result<WorkspaceInfo, SessionError> {
        let info = {
            let mut list = self.inner.workspaces.lock().await;
            let Some(i) = list.iter().position(|w| w.id == workspace.0) else {
                return Err(SessionError::NotFound(format!("workspace {workspace}")));
            };
            let mut ws = list[i].clone();
            let paths = workspaces::resolve_roots(roots, Path::new(&ws.path))?;
            workspaces::set_roots(&mut ws, paths)?;
            list[i] = ws.clone();
            self.save_workspaces(&list).await?;
            ws.info()
        };
        self.emit(Event::ReposChanged);
        Ok(info)
    }

    /// Remove a workspace (see [`workspaces::remove`]); false if `id` is
    /// none.
    async fn remove_workspace(&self, id: &RepoId) -> Result<bool, SessionError> {
        let mut list = self.inner.workspaces.lock().await;
        let Some(i) = list.iter().position(|w| w.id == id.0) else {
            return Ok(false);
        };
        let ws = list.remove(i);
        if let Err(e) = self.save_workspaces(&list).await {
            list.insert(i, ws);
            return Err(e);
        }
        workspaces::remove(&ws);
        Ok(true)
    }

    /// Registered repositories (folder projects left out: see
    /// [`Self::list_projects`]).
    pub async fn list_repos(&self) -> Result<Vec<RepoInfo>, SessionError> {
        let repos = self.promote_folders().await;
        let mut out = Vec::with_capacity(repos.len());
        for r in repos.iter().filter(|r| !r.is_folder()) {
            out.push(self.repo_info(r).await);
        }
        Ok(out)
    }

    /// Registered projects: repositories and folders, in the order added.
    pub async fn list_projects(&self) -> Result<Vec<ProjectInfo>, SessionError> {
        let repos = self.promote_folders().await;
        let mut out = Vec::with_capacity(repos.len());
        for r in &repos {
            out.push(ProjectInfo {
                repo: self.repo_info(r).await,
                kind: r.kind,
            });
        }
        Ok(out)
    }

    /// Re-register folder projects that became git repositories (`git init`,
    /// `git clone` into them) as repositories, in place, and return the
    /// registered projects. A folder whose repository is already registered
    /// is dropped. Emits ReposChanged if anything changed.
    ///
    /// Why only folders holding a `.git` of their own: it is a `stat` per
    /// folder, so git only runs for the one that changed, and a repository
    /// created around a folder does not swallow it.
    async fn promote_folders(&self) -> Vec<StoredRepo> {
        let candidates: Vec<(String, String)> = self
            .inner
            .repos
            .lock()
            .await
            .iter()
            .filter(|r| r.is_folder() && common_dir(Path::new(&r.path)).is_some())
            .map(|r| (r.id.clone(), r.path.clone()))
            .collect();
        // Why git runs without the lock: it has no timeout, and a stalled
        // one must not hold up every other repository request.
        let mut found = Vec::new();
        for (id, path) in candidates {
            match self.git_repo_at(Path::new(&path)).await {
                Ok(Some(stored)) => found.push((id, stored)),
                Ok(None) => {}
                Err(e) => tracing::debug!(%path, "folder not promoted: {e}"),
            }
        }
        let mut repos = self.inner.repos.lock().await;
        let mut changed = false;
        for (id, stored) in found {
            // Removed (or already promoted) while git ran: nothing to do.
            let Some(i) = repos.iter().position(|r| r.id == id && r.is_folder()) else {
                continue;
            };
            tracing::info!(folder = %id, repo = %stored.id, path = %stored.path, "folder is now a git repository");
            if repos.iter().any(|o| o.id == stored.id) {
                repos.remove(i);
            } else {
                repos[i] = stored;
            }
            changed = true;
        }
        let out = repos.clone();
        if changed {
            if let Err(e) = self.save_repos(&repos).await {
                tracing::warn!("saving {REPOS_FILE}: {e}");
            }
            drop(repos);
            self.emit(Event::ReposChanged);
        }
        out
    }

    /// Register the repository containing `path`. RepoId = hex of the first
    /// 8 bytes of SHA-256(canonical common git dir). Persists repos.json and
    /// emits ReposChanged. AlreadyExists if registered; InvalidArgument if
    /// `path` is in no git repository.
    pub async fn add_repo(&self, path: &str) -> Result<RepoInfo, SessionError> {
        let dir = project_dir(path)?;
        let stored = match self.git_repo_at(&dir).await? {
            Some(stored) => stored,
            None => {
                return Err(SessionError::InvalidArgument(format!(
                    "{} is not a git repository",
                    dir.display()
                )));
            }
        };
        let stored = self.register(stored).await?;
        Ok(self.repo_info(&stored).await)
    }

    /// Like [`Self::add_repo`], but a directory in no git repository is
    /// registered as a [`ProjectKind::Folder`] (RepoId: the same hash of its
    /// canonical path).
    pub async fn add_project(&self, path: &str) -> Result<ProjectInfo, SessionError> {
        let dir = project_dir(path)?;
        let stored = match self.git_repo_at(&dir).await? {
            Some(stored) => stored,
            None => {
                let root = canonical_or_same(&dir);
                StoredRepo {
                    id: repo_id_for(&root),
                    name: root
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path_string(&root)),
                    path: path_string(&root),
                    kind: ProjectKind::Folder,
                    workspace: false,
                }
            }
        };
        let stored = self.register(stored).await?;
        Ok(ProjectInfo {
            repo: self.repo_info(&stored).await,
            kind: stored.kind,
        })
    }

    /// The repository containing `dir`, or None if git says there is none.
    async fn git_repo_at(&self, dir: &Path) -> Result<Option<StoredRepo>, SessionError> {
        let git = &self.inner.git;
        let common = match git
            .run(
                dir,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await
        {
            Ok(c) => c,
            // Why only this message (git runs with LC_ALL=C): any other
            // failure (git missing, "dubious ownership") may hide a real
            // repository, which must not be registered as a folder.
            Err(SessionError::Git(msg)) if msg.contains("not a git repository") => {
                tracing::debug!("{} is not in a git repository: {msg}", dir.display());
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let common = canonical_or_same(Path::new(common.trim()));
        let list = git.run(dir, &["worktree", "list", "--porcelain"]).await?;
        let main = parse_worktree_porcelain(&list)
            .into_iter()
            .next()
            .ok_or_else(|| SessionError::Git("git worktree list returned nothing".into()))?;
        let main_path = canonical_or_same(Path::new(&main.path));
        let raw_name = main_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repo".to_owned());
        let name = if main.bare {
            raw_name
                .strip_suffix(".git")
                .unwrap_or(&raw_name)
                .to_owned()
        } else {
            raw_name
        };
        Ok(Some(StoredRepo {
            id: repo_id_for(&common),
            name,
            path: path_string(&main_path),
            kind: ProjectKind::Git,
            workspace: false,
        }))
    }

    /// Persist a new project and emit ReposChanged (AlreadyExists if its id
    /// is registered).
    async fn register(&self, stored: StoredRepo) -> Result<StoredRepo, SessionError> {
        {
            let mut repos = self.inner.repos.lock().await;
            if repos.iter().any(|r| r.id == stored.id) {
                return Err(SessionError::AlreadyExists(format!(
                    "repo {} ({})",
                    stored.name, stored.path
                )));
            }
            repos.push(stored.clone());
            self.save_repos(&repos).await?;
        }
        tracing::info!(repo = %stored.id, path = %stored.path, kind = ?stored.kind, "repo added");
        self.emit(Event::ReposChanged);
        Ok(stored)
    }

    /// Unregister a repository (files and worktrees are untouched), or
    /// remove a floating workspace: its links, and its directory if that
    /// leaves it empty.
    pub async fn remove_repo(&self, repo: &RepoId) -> Result<(), SessionError> {
        let registered = {
            let mut repos = self.inner.repos.lock().await;
            let before = repos.len();
            repos.retain(|r| r.id != repo.0);
            let found = repos.len() != before;
            if found {
                self.save_repos(&repos).await?;
            }
            found
        };
        if !registered && !self.remove_workspace(repo).await? {
            return Err(SessionError::NotFound(format!("repo {repo}")));
        }
        self.emit(Event::ReposChanged);
        Ok(())
    }

    /// `prunable`: include worktrees whose directory is gone (git reports
    /// them as "prunable"). Why: clients never see those (selecting one
    /// could only fail), but removal must still find them by id.
    async fn worktrees_of(
        &self,
        r: &StoredRepo,
        prunable: bool,
    ) -> Result<Vec<WorktreeInfo>, SessionError> {
        if r.is_folder() {
            return Ok(vec![r.folder_root()]);
        }
        let out = self
            .inner
            .git
            .run(Path::new(&r.path), &["worktree", "list", "--porcelain"])
            .await?;
        Ok(parse_worktree_porcelain(&out)
            .into_iter()
            .enumerate()
            .filter(|(_, w)| !w.bare && (prunable || !w.prunable))
            .map(|(i, w)| {
                let path = path_string(&canonical_lenient(Path::new(&w.path)));
                WorktreeInfo {
                    id: WorktreeId(path.clone()),
                    repo: RepoId(r.id.clone()),
                    path,
                    branch: w.branch,
                    head: w.head,
                    is_main: i == 0,
                    locked: w.locked,
                }
            })
            .collect())
    }

    /// `git worktree list --porcelain`, without bare entries and without
    /// "prunable" ones whose directory was deleted (removable by id until
    /// git prunes them; `create_worktree` does).
    pub async fn list_worktrees(&self, repo: &RepoId) -> Result<Vec<WorktreeInfo>, SessionError> {
        let r = self.find_repo(repo).await?;
        self.worktrees_of(&r, false).await
    }

    /// The repository's recent pull requests (`gh pr list`, see
    /// [`crate::github`]).
    pub async fn list_pull_requests(
        &self,
        repo: &RepoId,
    ) -> Result<Vec<civet_proto::PullRequestInfo>, SessionError> {
        let r = self.find_repo(repo).await?;
        r.require_git("pull requests")?;
        crate::github::list_pull_requests(Path::new(&r.path)).await
    }

    /// The pull request of the worktree's branch, with checks and reviews
    /// (see [`crate::github::pull_request_detail`]). None on a detached HEAD.
    pub async fn pull_request_detail(
        &self,
        worktree: &WorktreeId,
        threads: bool,
    ) -> Result<Option<civet_proto::PullRequestDetail>, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("pull requests")?;
        let Some(branch) = w.branch else {
            return Ok(None);
        };
        crate::github::pull_request_detail(Path::new(&w.path), &branch, threads).await
    }

    /// Open a pull request for the worktree's branch (`gh pr create`, see
    /// [`crate::github::create_pull_request`]).
    pub async fn create_pull_request(
        &self,
        req: civet_proto::CreatePullRequest,
    ) -> Result<civet_proto::PullRequestInfo, SessionError> {
        let (r, w) = self.find_worktree(&req.worktree).await?;
        r.require_git("pull requests")?;
        let branch = w.branch.ok_or_else(|| {
            SessionError::InvalidArgument("a detached HEAD can't have a pull request".into())
        })?;
        crate::github::create_pull_request(Path::new(&w.path), &branch, &req).await
    }

    /// The worktree's uncommitted changes (see [`crate::changes::status`]).
    pub async fn git_status(
        &self,
        worktree: &WorktreeId,
    ) -> Result<civet_proto::GitStatusInfo, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("changes")?;
        crate::changes::status(&self.inner.git, Path::new(&w.path)).await
    }

    /// One file's diff in the worktree (see [`crate::changes::diff`]).
    pub async fn git_diff(
        &self,
        worktree: &WorktreeId,
        path: &str,
        old_path: Option<&str>,
        staged: bool,
        context_lines: u32,
    ) -> Result<civet_proto::GitDiffInfo, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("diffs")?;
        crate::changes::diff(
            &self.inner.git,
            Path::new(&w.path),
            path,
            old_path,
            staged,
            context_lines,
        )
        .await
    }

    /// The worktree's agent activity timeline (see [`crate::activity`]);
    /// empty if no agent worked there.
    pub async fn agent_activity(
        &self,
        worktree: &WorktreeId,
    ) -> Result<civet_proto::AgentActivity, SessionError> {
        let store = self.inner.activity.clone();
        let key = worktree.0.clone();
        tokio::task::spawn_blocking(move || lock(&store).activity(&key))
            .await
            .map_err(|e| SessionError::Io(std::io::Error::other(e)))
    }

    /// One file's diff within an agent turn, between its snapshots (see
    /// [`crate::changes::diff_trees`]).
    pub async fn turn_diff(
        &self,
        worktree: &WorktreeId,
        from: &str,
        to: &str,
        path: &str,
        old_path: Option<&str>,
        context_lines: u32,
    ) -> Result<civet_proto::GitDiffInfo, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("diffs")?;
        crate::changes::diff_trees(
            &self.inner.git,
            Path::new(&w.path),
            from,
            to,
            path,
            old_path,
            context_lines,
        )
        .await
    }

    /// The worktree's branch and upstream (see [`crate::git_actions::branch`]).
    pub async fn git_branch(
        &self,
        worktree: &WorktreeId,
    ) -> Result<civet_proto::GitBranchInfo, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("branch")?;
        crate::git_actions::branch(&self.inner.git, Path::new(&w.path)).await
    }

    /// Run a git write operation in the worktree (see
    /// [`crate::git_actions::run`]). Returns the snapshot of a
    /// [`civet_proto::GitAction::Discard`], None for the others.
    pub async fn git_action(
        &self,
        worktree: &WorktreeId,
        action: civet_proto::GitAction,
    ) -> Result<Option<civet_proto::GitDiscardSnapshot>, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("git actions")?;
        let out = crate::git_actions::run(&self.inner.git, Path::new(&w.path), action).await?;
        Ok(match out {
            crate::git_actions::ActionOutcome::Done => None,
            crate::git_actions::ActionOutcome::Discarded(s) => Some(s),
        })
    }

    /// Ahead / behind and staleness of every worktree of the repository
    /// (see [`crate::lifecycle::repo_lifecycle`]).
    pub async fn worktree_lifecycle(
        &self,
        repo: &RepoId,
        fetch: bool,
        review: bool,
    ) -> Result<civet_proto::RepoLifecycle, SessionError> {
        let r = self.find_repo(repo).await?;
        r.require_git("worktree lifecycle")?;
        let worktrees = self.worktrees_of(&r, false).await?;
        crate::lifecycle::repo_lifecycle(
            &self.inner.git,
            Path::new(&r.path),
            &worktrees,
            fetch,
            review,
            &self.inner.pushed_branches,
        )
        .await
    }

    /// Bring the default branch into the worktree's branch (see
    /// [`crate::lifecycle::update`]). Emits WorktreesChanged when HEAD
    /// moved, so every client re-lists (and recounts).
    pub async fn update_worktree(
        &self,
        worktree: &WorktreeId,
        strategy: civet_proto::UpdateStrategy,
    ) -> Result<civet_proto::WorktreeUpdate, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("updates")?;
        let out = crate::lifecycle::update(
            &self.inner.git,
            Path::new(&r.path),
            Path::new(&w.path),
            strategy,
        )
        .await?;
        if out.outcome != civet_proto::UpdateOutcome::UpToDate {
            self.emit(Event::WorktreesChanged {
                repo: RepoId(r.id.clone()),
            });
        }
        Ok(out)
    }

    /// `git worktree add [-b branch] -- <path> [base]`. Default path:
    /// `<state dir>/worktrees/<repo name>/<branch, '/' -> '-'>` (see
    /// [`Self::worktrees_dir`]).
    /// With `base` (must resolve to a commit: `git rev-parse --verify
    /// --end-of-options <base>^{commit}`, else InvalidArgument): create
    /// `branch` from it (the new branch does not track `base`); an existing
    /// `branch` is checked out only if it points at `base` and no worktree
    /// has it, else AlreadyExists. Without: check out `branch` if it exists,
    /// else create it from HEAD. Stale registrations of deleted worktree
    /// directories are pruned first. A newly created branch gets
    /// `branch.<b>.remote=origin` / `branch.<b>.merge=refs/heads/<b>` when
    /// an `origin` remote exists (no repo-wide config). Emits
    /// WorktreesChanged.
    pub async fn create_worktree(
        &self,
        repo: &RepoId,
        branch: &str,
        base: Option<&str>,
        path: Option<&str>,
    ) -> Result<WorktreeInfo, SessionError> {
        let r = self.find_repo(repo).await?;
        r.require_git("worktrees")?;
        let git = &self.inner.git;
        let main = PathBuf::from(&r.path);
        git.check_branch_name(&main, branch).await?;
        let target = match path.map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => {
                let p = expand_home(p);
                if p.is_absolute() {
                    p
                } else {
                    main.parent().unwrap_or(&main).join(p)
                }
            }
            None => self.worktrees_dir(&r).await.join(branch_dir_name(branch)),
        };
        if target.exists() {
            let empty_dir =
                target.is_dir() && std::fs::read_dir(&target).is_ok_and(|mut d| d.next().is_none());
            if !empty_dir {
                return Err(SessionError::AlreadyExists(format!(
                    "path {}",
                    target.display()
                )));
            }
        }
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        // Why: git records the path it is given; registering the canonical
        // one keeps the worktree's id equal to what `git worktree list`
        // reports, even after a symlinked parent changes or disappears.
        let target = canonical_lenient(&target);
        let target_s = path_string(&target);
        // Why: a worktree whose directory was deleted without `git worktree
        // remove` still holds its path and branch, and `worktree add` then
        // refuses both ("missing but already registered", "already used by
        // worktree"). Prune only drops registrations whose directory is gone
        // and that are not locked.
        if let Err(e) = git.run(&main, &["worktree", "prune"]).await {
            tracing::debug!("git worktree prune: {e}");
        }
        let exists = git.branch_exists(&main, branch).await?;
        // `base` is user input: it must name a commit, never an option.
        let base = match base.map(str::trim) {
            Some(b) => Some((b.to_owned(), git.verify_commit(&main, b).await?)),
            None => None,
        };
        let mut args: Vec<&str> = vec!["worktree", "add"];
        let created_branch = match &base {
            Some((_, sha)) if exists => {
                // Why: removing a worktree keeps its branch, so re-creating
                // the same name right after would always fail. A branch that
                // still points at the base and is not checked out anywhere
                // holds no work of its own: check it out instead.
                if !self.can_adopt_branch(&r, branch, sha).await? {
                    return Err(SessionError::AlreadyExists(format!("branch {branch}")));
                }
                args.extend(["--", &target_s, branch]);
                false
            }
            Some((b, _)) => {
                args.extend(["--no-track", "-b", branch, "--", &target_s, b]);
                true
            }
            None if exists => {
                args.extend(["--", &target_s, branch]);
                false
            }
            None => {
                args.extend(["-b", branch, "--", &target_s]);
                true
            }
        };
        git.run(&main, &args).await?;
        if created_branch {
            // Let a plain `git push` / `git status` in the new worktree use
            // origin/<branch>: per-branch upstream config only (never
            // repo-wide push.* settings, which would change `git push` in
            // the user's other checkouts). Best effort; nothing without an
            // origin remote.
            if let Err(e) = git.set_branch_upstream(&main, branch, "origin").await {
                tracing::debug!(branch, "branch upstream config: {e}");
            }
        }
        let canonical = path_string(&canonical_or_same(&target));
        let wt = self
            .worktrees_of(&r, false)
            .await?
            .into_iter()
            .find(|w| w.path == canonical)
            .ok_or_else(|| {
                SessionError::Git(format!(
                    "worktree {canonical} missing after git worktree add"
                ))
            })?;
        tracing::info!(repo = %r.id, path = %wt.path, branch, "worktree created");
        self.emit(Event::WorktreesChanged {
            repo: RepoId(r.id.clone()),
        });
        Ok(wt)
    }

    /// Where a repo's new worktrees go: `<state dir>/worktrees/<repo name>`,
    /// the name with a hash of the repo's path when another project has the
    /// same one. Existing worktrees stay where git has them.
    async fn worktrees_dir(&self, r: &StoredRepo) -> PathBuf {
        let mut name = branch_dir_name(&r.name);
        let shared = self
            .inner
            .repos
            .lock()
            .await
            .iter()
            .any(|o| o.id != r.id && branch_dir_name(&o.name).eq_ignore_ascii_case(&name));
        if shared {
            name = format!("{name}-{}", crate::git::short_hash(&r.path));
        }
        self.inner.config.state_dir.join(WORKTREES_DIR).join(name)
    }

    /// True if local `branch` points at `sha` and no worktree has it checked
    /// out.
    async fn can_adopt_branch(
        &self,
        r: &StoredRepo,
        branch: &str,
        sha: &str,
    ) -> Result<bool, SessionError> {
        let main = Path::new(&r.path);
        let tip = self
            .inner
            .git
            .verify_commit(main, &format!("refs/heads/{branch}"))
            .await?;
        if tip != sha {
            return Ok(false);
        }
        let list = self.worktrees_of(r, true).await?;
        Ok(!list.iter().any(|w| w.branch.as_deref() == Some(branch)))
    }

    async fn find_worktree(
        &self,
        worktree: &WorktreeId,
    ) -> Result<(StoredRepo, WorktreeInfo), SessionError> {
        let wanted = path_string(&canonical_lenient(Path::new(&worktree.0)));
        let mut repos = self.inner.repos.lock().await.clone();
        repos.extend(self.inner.workspaces.lock().await.iter().map(Into::into));
        for r in repos {
            let Ok(list) = self.worktrees_of(&r, true).await else {
                continue;
            };
            if let Some(w) = list
                .into_iter()
                .find(|w| w.id == *worktree || w.path == wanted)
            {
                return Ok((r, w));
            }
        }
        Err(SessionError::NotFound(format!("worktree {worktree}")))
    }

    /// What the file requests below may reach in a worktree: its
    /// directory, and a workspace's roots through its links.
    async fn file_scope(&self, worktree: &WorktreeId) -> Result<Scope, SessionError> {
        Ok(self.listing_scope(worktree).await?.0)
    }

    /// [`Self::file_scope`], and the git to ask about ignored files (None
    /// in a folder project, where nothing is ignored).
    async fn listing_scope(
        &self,
        worktree: &WorktreeId,
    ) -> Result<(Scope, Option<&Git>), SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        let root = Path::new(&w.path);
        if r.workspace {
            let links = match self.workspace_at(&w.id).await {
                Some(ws) => ws.links(),
                None => Vec::new(),
            };
            return Ok((Scope::workspace(root, links)?, Some(&self.inner.git)));
        }
        let git = (!r.is_folder()).then_some(&self.inner.git);
        Ok((Scope::worktree(root)?, git))
    }

    /// One directory level of a worktree (`dir` relative to its root),
    /// gitignored entries left out unless `include_ignored`. Paths that
    /// leave the worktree are InvalidArgument (see [`crate::files`]).
    pub async fn list_files(
        &self,
        worktree: &WorktreeId,
        dir: &str,
        include_ignored: bool,
    ) -> Result<civet_proto::DirListing, SessionError> {
        let (scope, git) = self.listing_scope(worktree).await?;
        crate::files::list_dir(git, &scope, dir, include_ignored).await
    }

    /// The subdirectories of any directory on the host (`~` expanded;
    /// relative paths are relative to the home directory), flagging git
    /// repositories, for completing a path to add as a project.
    pub async fn list_dirs(&self, path: &str) -> Result<civet_proto::HostDirListing, SessionError> {
        let path = path.trim();
        let mut dir = expand_home(path);
        if dir.is_relative() {
            dir = dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("/"))
                .join(dir);
        }
        crate::files::list_host_dirs(dir).await
    }

    /// The start of a worktree file for a read-only preview (same path
    /// rules as [`Self::list_files`]).
    pub async fn read_file(
        &self,
        worktree: &WorktreeId,
        path: &str,
        max_bytes: u64,
    ) -> Result<civet_proto::FilePreview, SessionError> {
        let scope = self.file_scope(worktree).await?;
        crate::files::read_file(scope, path, max_bytes).await
    }

    /// Up to `len` bytes of a worktree file from `offset`, for downloads
    /// (same path rules as [`Self::list_files`]).
    pub async fn read_file_chunk(
        &self,
        worktree: &WorktreeId,
        path: &str,
        offset: u64,
        len: u64,
    ) -> Result<civet_proto::FileChunk, SessionError> {
        let scope = self.file_scope(worktree).await?;
        crate::files::read_chunk(scope, path, offset, len).await
    }

    /// Up to `len` bytes of a regular file anywhere on the host from
    /// `offset` (`len` 0: only check it is there), for opening a file named
    /// in a pane. `path` is absolute, `~/…`, or relative to `cwd` (an
    /// absolute directory).
    pub async fn read_host_file(
        &self,
        path: &str,
        cwd: Option<&str>,
        offset: u64,
        len: u64,
    ) -> Result<civet_proto::HostFileChunk, SessionError> {
        if path.is_empty() || path.contains('\0') {
            return Err(SessionError::InvalidArgument("not a file path".into()));
        }
        let mut file = expand_home(path);
        if file.is_relative() {
            let base = cwd.map(Path::new).filter(|c| c.is_absolute());
            let Some(base) = base else {
                return Err(SessionError::InvalidArgument(format!(
                    "{path:?} is relative and there is no directory to resolve it against"
                )));
            };
            file = base.join(file);
        }
        crate::files::read_host_chunk(file, offset, len).await
    }

    /// Create, move, copy, write, trash or restore worktree files (see
    /// [`crate::fileops`]). Trash goes to `<state>/trash`.
    pub async fn file_op(
        &self,
        worktree: &WorktreeId,
        op: civet_proto::FileOp,
    ) -> Result<civet_proto::FileOpResult, SessionError> {
        let scope = self.file_scope(worktree).await?;
        let trash = self.inner.config.state_dir.join(TRASH_DIR);
        crate::fileops::apply(scope, trash, op).await
    }

    /// Replace a worktree file's contents unless it changed since the
    /// client read it (see [`crate::fileops::save`]).
    pub async fn save_file(
        &self,
        worktree: &WorktreeId,
        path: &str,
        data: Vec<u8>,
        expected: Option<String>,
    ) -> Result<civet_proto::FileSaveResult, SessionError> {
        let scope = self.file_scope(worktree).await?;
        crate::fileops::save(scope, path.to_owned(), data, expected).await
    }

    /// Every tracked and untracked, not ignored file of a worktree (every
    /// file of a folder project).
    pub async fn list_all_files(
        &self,
        worktree: &WorktreeId,
    ) -> Result<civet_proto::FileList, SessionError> {
        let (scope, git) = self.listing_scope(worktree).await?;
        crate::files::list_all(git, &scope).await
    }

    /// `git worktree remove [--force]`. Refuses the main worktree. With
    /// `force`, a locked worktree is removed too (`-f -f`). A worktree whose
    /// directory is already gone is unregistered with `git worktree prune`
    /// when `remove` fails (older git refuses a missing directory). Fails
    /// unless git no longer lists the worktree afterwards. Emits
    /// WorktreesChanged whenever git was asked to change something.
    pub async fn remove_worktree(
        &self,
        worktree: &WorktreeId,
        force: bool,
    ) -> Result<(), SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        if w.is_main {
            return Err(SessionError::InvalidArgument(format!(
                "{} is the main worktree of {}",
                w.path, r.name
            )));
        }
        let git = &self.inner.git;
        let main = Path::new(&r.path);
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
            if w.locked {
                // Why: git wants `-f` twice for a locked worktree; "Remove
                // anyway" in the UI means exactly that.
                args.push("--force");
            }
        }
        args.push(&w.path);
        if let Err(e) = git.run(main, &args).await {
            if Path::new(&w.path).exists() {
                return Err(e);
            }
            // Why: the directory was deleted behind git's back (or an earlier
            // remove died half way): only the registration is left, and
            // prune clears it. A locked one stays unless the user forces it.
            if w.locked {
                if !force {
                    return Err(e);
                }
                let _ = git.run(main, &["worktree", "unlock", &w.path]).await;
            }
            tracing::info!(path = %w.path, "worktree directory missing, pruning: {e}");
            git.run(main, &["worktree", "prune"]).await?;
        }
        // Why: tell clients to re-list either way; they may have hidden the
        // row optimistically and must see it again if git kept it.
        self.emit(Event::WorktreesChanged {
            repo: RepoId(r.id.clone()),
        });
        if self
            .worktrees_of(&r, true)
            .await?
            .iter()
            .any(|x| x.id == w.id)
        {
            return Err(SessionError::Git(format!(
                "{} is still registered after git worktree remove",
                w.path
            )));
        }
        tracing::info!(repo = %r.id, path = %w.path, "worktree removed");
        self.forget_worktree(&w.id).await;
        Ok(())
    }

    /// Base rev for a new agent branch: the default branch (local if it
    /// exists, else `origin/<name>`), else HEAD.
    async fn default_base(&self, main: &Path) -> String {
        let git = &self.inner.git;
        if let Some(name) = git.default_branch(main).await {
            if git.branch_exists(main, &name).await.unwrap_or(false) {
                return name;
            }
            let remote = format!("refs/remotes/origin/{name}");
            if git.ref_exists(main, &remote).await.unwrap_or(false) {
                return format!("origin/{name}");
            }
        }
        "HEAD".to_owned()
    }

    // ----- worktree templates ------------------------------------------

    /// The repository's template: the host-saved one, the parsed
    /// `.civet/worktree.toml` of its main checkout, and the two merged.
    pub async fn worktree_template(
        &self,
        repo: &RepoId,
    ) -> Result<WorktreeTemplateInfo, SessionError> {
        let r = self.find_repo(repo).await?;
        r.require_git("worktree templates")?;
        let host = self
            .inner
            .templates
            .lock()
            .await
            .get(&r.id)
            .cloned()
            .unwrap_or_default();
        Ok(self.template_info(&r, host).await)
    }

    async fn template_info(&self, r: &StoredRepo, host: WorktreeTemplate) -> WorktreeTemplateInfo {
        let main = PathBuf::from(&r.path);
        let file_path = path_string(&main.join(templates::TEMPLATE_FILE));
        let read = tokio::task::spawn_blocking(move || templates::read_template_file(&main))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let (file, file_error) = match read {
            Ok(f) => (f, None),
            Err(e) => (None, Some(e)),
        };
        WorktreeTemplateInfo {
            repo: RepoId(r.id.clone()),
            effective: templates::merge(&host, file.as_ref()),
            host,
            file_path,
            file,
            file_error,
        }
    }

    /// Replace the host-saved template of a repository (all fields None:
    /// delete it). Persists `worktree-templates.json`.
    pub async fn set_worktree_template(
        &self,
        repo: &RepoId,
        template: WorktreeTemplate,
    ) -> Result<WorktreeTemplateInfo, SessionError> {
        let r = self.find_repo(repo).await?;
        r.require_git("worktree templates")?;
        let template = templates::normalize(template);
        {
            let mut all = self.inner.templates.lock().await;
            // Saved first: a failed write must not leave the change applied.
            let mut next = all.clone();
            if templates::is_unset(&template) {
                next.remove(&r.id);
            } else {
                next.insert(r.id.clone(), template.clone());
            }
            let path = self
                .inner
                .config
                .state_dir
                .join(templates::HOST_TEMPLATES_FILE);
            let data = serde_json::to_vec_pretty(&next).map_err(std::io::Error::other)?;
            tokio::task::spawn_blocking(move || hooks::write_atomic(&path, &data))
                .await
                .map_err(std::io::Error::other)??;
            *all = next;
        }
        tracing::info!(repo = %r.id, "worktree template saved");
        Ok(self.template_info(&r, template).await)
    }

    /// Apply the repository's template to a new (non-main) worktree: copy
    /// the `copy` paths from the main checkout (keeping files the worktree
    /// has), assign its `CIVET_PORT`, and start the setup script in a
    /// "Setup" pane (`sh -e`, or the script's `#!` interpreter) with
    /// `CIVET_MAIN_CHECKOUT` and `CIVET_BRANCH` set. Problems that should
    /// not stop the agent (a missing file, a bad repository file, the pane
    /// failing to start) come back as warnings.
    pub async fn setup_worktree(
        &self,
        worktree: &WorktreeId,
        size: TermSize,
    ) -> Result<WorktreeSetup, SessionError> {
        let (r, w) = self.find_worktree(worktree).await?;
        r.require_git("worktree templates")?;
        if w.is_main {
            return Err(SessionError::InvalidArgument(format!(
                "{} is the main checkout of {}; templates apply to new worktrees",
                w.path, r.name
            )));
        }
        let info = self.worktree_template(&RepoId(r.id.clone())).await?;
        let template = info.effective;
        let mut warnings: Vec<String> = info.file_error.into_iter().collect();

        let patterns = template.copy.clone().unwrap_or_default();
        let (main, wt) = (PathBuf::from(&r.path), PathBuf::from(&w.path));
        let (copied, copy_warnings) = tokio::task::spawn_blocking(move || {
            let (paths, mut warnings) = templates::expand_copy(&main, &patterns);
            let mut copied = Vec::new();
            for p in paths {
                match templates::copy_missing(&main, &wt, &p) {
                    Ok(true) => copied.push(p),
                    Ok(false) => {}
                    Err(e) => warnings.push(format!("{p}: {e}")),
                }
            }
            (copied, warnings)
        })
        .await
        .map_err(std::io::Error::other)?;
        warnings.extend(copy_warnings);
        if !copied.is_empty() {
            tracing::info!(path = %w.path, ?copied, "copied from the main checkout");
        }

        let port = self.worktree_port(&w.id).await;
        let script = template.setup.clone().unwrap_or_default();
        let setup_pane = if script.trim().is_empty() {
            None
        } else {
            match self.spawn_setup(&r, &w, &script, size).await {
                Ok(p) => Some(p),
                Err(e) => {
                    warnings.push(format!("the setup script did not start: {e}"));
                    None
                }
            }
        };
        Ok(WorktreeSetup {
            template,
            copied,
            warnings,
            port,
            setup_pane,
        })
    }

    async fn spawn_setup(
        &self,
        r: &StoredRepo,
        w: &WorktreeInfo,
        script: &str,
        size: TermSize,
    ) -> Result<PaneInfo, SessionError> {
        let file = self.setup_script_path(&w.id);
        let data = script.as_bytes().to_vec();
        let exec = script.starts_with("#!");
        let dest = file.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::create_dir_all(dest.parent().expect("in setup/"))?;
            hooks::write_atomic(&dest, &data)?;
            let mode = if exec { 0o700 } else { 0o600 };
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode))
        })
        .await
        .map_err(std::io::Error::other)??;
        let (program, args) = templates::setup_command(script, &file);
        let mut env = vec![("CIVET_MAIN_CHECKOUT".to_owned(), r.path.clone())];
        if let Some(b) = &w.branch {
            env.push(("CIVET_BRANCH".to_owned(), b.clone()));
        }
        self.spawn_pane(SpawnPaneRequest {
            worktree: Some(w.id.clone()),
            cwd: None,
            command: Some(civet_proto::CommandSpec { program, args }),
            env,
            size,
            title: Some("Setup".to_owned()),
            agent: None,
        })
        .await
    }

    fn setup_script_path(&self, worktree: &WorktreeId) -> PathBuf {
        self.inner
            .config
            .state_dir
            .join(templates::SETUP_DIR)
            .join(format!("{}.sh", repo_id_for(Path::new(&worktree.0))))
    }

    /// The worktree's `CIVET_PORT`, assigned (and persisted) on first use;
    /// None when every block is taken. Assignments of worktrees whose
    /// directory is gone are dropped first. Runs off the async threads: a
    /// new assignment stats paths, test-binds ports and writes a file.
    async fn worktree_port(&self, worktree: &WorktreeId) -> Option<u16> {
        let (this, w) = (self.clone(), worktree.clone());
        tokio::task::spawn_blocking(move || this.worktree_port_blocking(&w))
            .await
            .ok()
            .flatten()
    }

    fn worktree_port_blocking(&self, worktree: &WorktreeId) -> Option<u16> {
        let mut ports = lock(&self.inner.ports);
        if let Some(p) = ports.get(&worktree.0) {
            return Some(*p);
        }
        ports.retain(|path, _| Path::new(path).exists());
        let port = templates::pick_port(&ports, templates::port_is_free)?;
        ports.insert(worktree.0.clone(), port);
        self.save_ports(&ports);
        tracing::debug!(worktree = %worktree.0, port, "CIVET_PORT assigned");
        Some(port)
    }

    fn save_ports(&self, ports: &BTreeMap<String, u16>) {
        let path = self.inner.config.state_dir.join(templates::PORTS_FILE);
        let r = serde_json::to_vec_pretty(ports)
            .map_err(std::io::Error::other)
            .and_then(|d| hooks::write_atomic(&path, &d));
        if let Err(e) = r {
            tracing::warn!("saving {}: {e}", templates::PORTS_FILE);
        }
    }

    /// A removed worktree's port and setup script.
    async fn forget_worktree(&self, worktree: &WorktreeId) {
        let (this, w) = (self.clone(), worktree.clone());
        let _ = tokio::task::spawn_blocking(move || this.forget_worktree_blocking(&w)).await;
    }

    fn forget_worktree_blocking(&self, worktree: &WorktreeId) {
        let mut ports = lock(&self.inner.ports);
        if ports.remove(&worktree.0).is_some() {
            self.save_ports(&ports);
        }
        drop(ports);
        let _ = std::fs::remove_file(self.setup_script_path(worktree));
    }

    // ----- panes ---------------------------------------------------------

    fn pane(&self, pane: PaneId) -> Result<Arc<Pane>, SessionError> {
        if let Some(p) = lock(&self.inner.panes).get(&pane) {
            return Ok(p.clone());
        }
        Err(match self.chat(pane) {
            Ok(_) => SessionError::Unsupported(format!("{pane} is a chat: it has no terminal")),
            Err(e) => e,
        })
    }

    /// Spawn a PTY and start its reader/writer/waiter threads and status
    /// detection. Emits PaneCreated.
    ///
    /// * cwd: `req.cwd`, else the worktree path, else `$HOME` (must exist).
    /// * argv: no command → `[$SHELL, -l]`; with command →
    ///   `[$SHELL, -lc, exec "$0" "$@", program, args...]`. A command with no
    ///   args whose `program` contains whitespace is treated as a shell
    ///   command string: `[$SHELL, -lc, program]`. csh/tcsh get `-c` and
    ///   `exec $argv:q` instead (they reject `-lc`).
    /// * env: daemon env + TERM, COLORTERM, CIVET_PANE_ID,
    ///   CIVET_STATUS_FILE, CIVET_SHIM_DIR, PATH (shim dir first),
    ///   TERM_PROGRAM=civet, shell integration (zsh `ZDOTDIR`, bash
    ///   `PROMPT_COMMAND`, fish `-C`) keeping the shim dir first after the
    ///   user's rc files, CIVET_WORKTREE and CIVET_PORT (the worktree's,
    ///   assigned on its first pane), then `req.env`. `-lc` commands are
    ///   prefixed with `PATH="$CIVET_SHIM_DIR:$PATH"; `.
    /// * Claude Code / Codex get their hooks from the PATH shims
    ///   (`<state>/hooks/bin`); an explicit-path `claude` program (or the
    ///   `claude` agent hint on another launcher) gets `--settings` appended
    ///   to its argv.
    pub async fn spawn_pane(&self, req: SpawnPaneRequest) -> Result<PaneInfo, SessionError> {
        if self.inner.shutdown.load(Ordering::SeqCst) {
            return Err(SessionError::Spawn(
                "session manager is shutting down".into(),
            ));
        }
        if req.size.cols == 0 || req.size.rows == 0 {
            return Err(SessionError::InvalidArgument(format!(
                "invalid size {}x{}",
                req.size.cols, req.size.rows
            )));
        }
        let cwd = match (&req.cwd, &req.worktree) {
            (Some(c), _) => expand_home(c),
            (None, Some(w)) => PathBuf::from(&w.0),
            (None, None) => dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
        };
        if !cwd.is_dir() {
            return Err(SessionError::InvalidArgument(format!(
                "working directory {} does not exist",
                cwd.display()
            )));
        }
        let shell = self.inner.shell.clone();
        let kind = ShellKind::of(&shell);
        let setup = hooks::shell_setup(&shell, &self.inner.hook_files, |k| std::env::var(k).ok());
        // Runs after the login files, so the agent shims stay first on PATH
        // even if they prepend their own directories.
        let prefix = kind.path_prefix();
        let agent = req.agent.clone().filter(|a| !a.trim().is_empty());
        let (argv, display, program_base) = match &req.command {
            None => {
                let mut argv = vec![shell.clone(), "-l".to_owned()];
                argv.extend(setup.interactive_args.iter().cloned());
                (
                    argv,
                    vec![shell.clone(), "-l".to_owned()],
                    basename(&shell).to_owned(),
                )
            }
            Some(cmd) if cmd.program.trim().is_empty() => {
                return Err(SessionError::InvalidArgument("empty command".into()));
            }
            Some(cmd) if is_command_string(cmd) => {
                // `claude`, `FOO=1 claude`, `cd x && claude` all reach the
                // PATH shim, which adds the hook settings.
                let base = basename(first_word(&cmd.program)).to_owned();
                let line = cmd.program.trim().to_owned();
                (
                    vec![
                        shell.clone(),
                        kind.command_flag().to_owned(),
                        format!("{prefix}{line}"),
                    ],
                    vec![line],
                    base,
                )
            }
            Some(cmd) => {
                let args = hooks::claude_args(
                    &cmd.program,
                    &cmd.args,
                    agent.as_deref(),
                    &self.inner.hook_files,
                );
                let mut argv = vec![
                    shell.clone(),
                    kind.command_flag().to_owned(),
                    format!("{prefix}{}", kind.exec_args()),
                    cmd.program.clone(),
                ];
                argv.extend(args.iter().cloned());
                let mut display = vec![cmd.program.clone()];
                display.extend(args);
                (argv, display, basename(&cmd.program).to_owned())
            }
        };
        let is_agent = agent.is_some()
            || (req.command.is_some() && KNOWN_AGENTS.contains(&program_base.as_str()));

        let id = PaneId(self.inner.next_pane.fetch_add(1, Ordering::SeqCst));
        let status_file = self
            .inner
            .config
            .state_dir
            .join("status")
            .join(format!("{}.status", id.0));
        tokio::fs::write(&status_file, b"").await?;

        let mut env = pane_env(id, setup.env);
        env.push((
            civet_proto::ENV_STATUS_FILE.into(),
            status_file.to_string_lossy().into_owned(),
        ));
        if let Some(w) = req.worktree.clone() {
            let inner = self.inner.clone();
            env.extend(
                tokio::task::spawn_blocking(move || worktree_env(&Self { inner }, &w))
                    .await
                    .unwrap_or_default(),
            );
        }
        env.extend(req.env.iter().cloned());

        let params = SpawnParams {
            id,
            argv,
            display_command: display,
            cwd,
            env,
            size: req.size,
            title: req
                .title
                .clone()
                .filter(|t| !t.is_empty())
                .unwrap_or(program_base),
            agent,
            is_agent,
            worktree: req.worktree.clone(),
            idle_after: self.inner.config.idle_after,
            scrollback_limit: self.inner.config.scrollback_limit,
            status_file: status_file.clone(),
        };
        let events = self.inner.events.clone();
        let spawned = tokio::task::spawn_blocking(move || Pane::spawn(params, events))
            .await
            .map_err(|e| SessionError::Spawn(format!("spawn task: {e}")))?;
        let pane = match spawned {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_file(&status_file);
                return Err(e);
            }
        };
        lock(&self.inner.panes).insert(id, pane.clone());
        Ok(pane.announce())
    }

    /// Create a worktree on a NEW branch (AlreadyExists if it exists) from
    /// `base` (default: the repo's default branch, else HEAD), then spawn
    /// `command` in it with `title.unwrap_or(branch)`. If the spawn fails the
    /// worktree is left in place and a Spawn error is returned.
    pub async fn launch_agent(
        &self,
        req: LaunchAgentRequest,
    ) -> Result<(WorktreeInfo, PaneInfo), SessionError> {
        let r = self.find_repo(&req.repo).await?;
        r.require_git("worktrees or sessions")?;
        let main = PathBuf::from(&r.path);
        let git = &self.inner.git;
        git.check_branch_name(&main, &req.branch).await?;
        // An existing branch is refused (or adopted) by create_worktree.
        let base = match req.base.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(b) => b.to_owned(),
            None => self.default_base(&main).await,
        };
        let wt = self
            .create_worktree(
                &req.repo,
                &req.branch,
                Some(&base),
                req.worktree_path.as_deref(),
            )
            .await?;
        let spawn = SpawnPaneRequest {
            worktree: Some(wt.id.clone()),
            cwd: None,
            command: Some(req.command),
            env: req.env,
            size: req.size,
            title: Some(req.title.unwrap_or_else(|| req.branch.clone())),
            agent: req.agent,
        };
        let pane = self.spawn_pane(spawn).await.map_err(|e| match e {
            SessionError::Spawn(_) => e,
            other => SessionError::Spawn(other.to_string()),
        })?;
        Ok((wt, pane))
    }

    /// All panes (including exited ones) and chats, by id.
    pub fn list_panes(&self) -> Vec<PaneInfo> {
        let panes: Vec<_> = lock(&self.inner.panes).values().cloned().collect();
        let mut list: Vec<PaneInfo> = panes.iter().map(|p| p.info()).collect();
        list.extend(self.chats().iter().map(|c| c.info()));
        list.sort_by_key(|p| p.id);
        list
    }

    /// Running panes' root processes (pane, pid, worktree), for attributing
    /// listening ports to panes.
    pub fn pane_processes(&self) -> Vec<(PaneId, u32, Option<WorktreeId>)> {
        let mut list: Vec<_> = lock(&self.inner.panes)
            .values()
            .filter(|p| !p.is_exited())
            .filter_map(|p| Some((p.id, p.pid()?, p.worktree())))
            .collect();
        list.extend(
            self.chats()
                .iter()
                .filter_map(|c| Some((c.id, c.pid()?, c.worktree.clone()))),
        );
        list
    }

    /// One pane's info.
    pub fn pane_info(&self, pane: PaneId) -> Result<PaneInfo, SessionError> {
        match self.chat(pane) {
            Ok(chat) => Ok(chat.info()),
            Err(_) => Ok(self.pane(pane)?.info()),
        }
    }

    /// PTY resize (TIOCSWINSZ) + terminal resize. Emits PaneResized. Last
    /// caller wins. Nothing happens to a chat.
    pub fn resize_pane(&self, pane: PaneId, size: TermSize) -> Result<(), SessionError> {
        if self.chat(pane).is_ok() {
            return Ok(());
        }
        self.pane(pane)?.resize(size)
    }

    /// Signal the process group, close the PTY, drop the pane. Emits
    /// PaneClosed. Subscriptions for it end (`next()` returns None). If the
    /// process survives a non-SIGKILL signal for 3 s it gets SIGKILL. A
    /// chat's history goes with it.
    pub fn kill_pane(&self, pane: PaneId, signal: KillSignal) -> Result<(), SessionError> {
        let chat = lock(&self.inner.chats).remove(&pane);
        match chat {
            Some(chat) => chat.kill(signal),
            None => lock(&self.inner.panes)
                .remove(&pane)
                .ok_or_else(|| SessionError::NotFound(pane.to_string()))?
                .kill(signal),
        }
        tracing::info!(pane = pane.0, ?signal, "pane closed");
        self.emit(Event::PaneClosed { pane });
        Ok(())
    }

    /// Override a pane's agent status (source Client).
    pub fn set_agent_status(&self, pane: PaneId, status: AgentStatus) -> Result<(), SessionError> {
        self.pane(pane)?.set_status_from_client(status);
        Ok(())
    }

    // ----- prompts (see crate::prompts) ----------------------------------

    /// Type `text` into the pane and press Enter [`prompts::SUBMIT_DELAY`]
    /// later (the ticker does). Returns once the text is queued for the PTY,
    /// or, while the pane's previous prompt still waits for its Enter (or
    /// its PTY is backlogged), once it is set to follow. `Busy` when
    /// [`civet_proto::MAX_QUEUED_PROMPTS`] already wait that way. To a chat
    /// it is a message.
    pub fn send_prompt(&self, pane: PaneId, text: &str) -> Result<(), SessionError> {
        let text = prompts::clean_prompt(text)?;
        let p = self.prompt_target(pane)?;
        // Check and write under the queue lock (lock order: prompts, then
        // the pane's), so the ticker cannot type into the pane in between.
        // Older held prompts go first.
        let mut q = lock(&self.inner.prompts);
        if q.submitting(pane) || q.has_deferred(pane) {
            return q.defer(pane, text);
        }
        match p.type_prompt(&text) {
            Ok(true) => q.submit_at(pane, Instant::now() + prompts::SUBMIT_DELAY),
            Ok(false) => {}
            // PTY backlogged: typed once it drains.
            Err(SessionError::Busy(_)) => q.defer(pane, text)?,
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Queue a prompt on a pane, sent the next time its agent changes into
    /// a status `trigger` fires on. Emits PromptQueue.
    pub fn queue_prompt(
        &self,
        pane: PaneId,
        text: &str,
        trigger: PromptTrigger,
    ) -> Result<QueuedPrompt, SessionError> {
        let text = prompts::clean_prompt(text)?;
        let p = self.prompt_target(pane)?;
        let prompt = lock(&self.inner.prompts).push(pane, p.status(), text, trigger)?;
        self.emit_prompt_queue(pane, None);
        Ok(prompt)
    }

    /// Change a queued prompt's text and trigger. Emits PromptQueue.
    pub fn edit_queued_prompt(
        &self,
        id: u64,
        text: &str,
        trigger: PromptTrigger,
    ) -> Result<QueuedPrompt, SessionError> {
        let text = prompts::clean_prompt(text)?;
        let prompt = lock(&self.inner.prompts).edit(id, text, trigger)?;
        self.emit_prompt_queue(prompt.pane, None);
        Ok(prompt)
    }

    /// Drop a queued prompt. Emits PromptQueue.
    pub fn cancel_queued_prompt(&self, id: u64) -> Result<(), SessionError> {
        let prompt = lock(&self.inner.prompts)
            .remove(id)
            .ok_or_else(|| SessionError::NotFound(format!("queued prompt {id}")))?;
        self.emit_prompt_queue(prompt.pane, None);
        Ok(())
    }

    /// Every queued prompt, by pane, oldest first.
    pub fn queued_prompts(&self) -> Vec<QueuedPrompt> {
        lock(&self.inner.prompts).all()
    }

    /// One pane's queued prompts, oldest first.
    pub fn queued_prompts_of(&self, pane: PaneId) -> Vec<QueuedPrompt> {
        lock(&self.inner.prompts).of(pane)
    }

    fn emit_prompt_queue(&self, pane: PaneId, sent: Option<u64>) {
        emit_prompt_queue(&self.inner, pane, sent);
    }

    /// Serve a scrollback page.
    pub fn fetch_scrollback(
        &self,
        req: &ScrollbackRequest,
    ) -> Result<ScrollbackPage, SessionError> {
        let pane = self.pane(req.pane)?;
        let term = lock(&pane.term);
        Ok(term.scrollback_page(req))
    }

    /// Visible screen rows as plain text (debugging, tests, CLI).
    pub fn screen_text(&self, pane: PaneId) -> Result<Vec<String>, SessionError> {
        let pane = self.pane(pane)?;
        let term = lock(&pane.term);
        Ok(term.screen_text())
    }

    // ----- input ---------------------------------------------------------

    /// Apply `msg` iff `msg.seq > last_input_seq(client, pane)`, then record
    /// seq and write time (echo ack). Gaps are allowed (logged). Never
    /// blocks on the PTY. Error if the pane exited.
    pub fn write_input(
        &self,
        client: ClientId,
        msg: &InputMessage,
    ) -> Result<InputOutcome, SessionError> {
        self.pane(msg.pane)?.write_input(client, msg.seq, &msg.data)
    }

    /// After [`SessionError::Busy`] from `write_input`: resolves once the
    /// pane's PTY input queue has room again (or the pane is gone); then
    /// retry the same message. Awaiting this in the connection's input path
    /// is the backpressure (the client's sends block on flow control).
    pub async fn wait_input_capacity(&self, pane: PaneId) {
        if let Ok(p) = self.pane(pane) {
            p.wait_input_capacity().await;
        }
    }

    /// Highest applied input seq from `client` for `pane` (0 if none).
    pub fn last_input_seq(&self, client: ClientId, pane: PaneId) -> u64 {
        self.pane(pane)
            .map(|p| p.last_input_seq(client))
            .unwrap_or(0)
    }

    /// Forget all per-client input seqs (fresh, non-resumed session).
    pub fn reset_client(&self, client: ClientId) {
        let panes: Vec<_> = lock(&self.inner.panes).values().cloned().collect();
        for p in panes {
            p.forget_client(client);
        }
    }

    // ----- screen subscriptions -----------------------------------------

    /// New per-(client, pane) subscription. Its first `next()` yields a Full
    /// update (or a Diff after `reset_baseline` with a held state).
    pub fn subscribe(&self, client: ClientId, pane: PaneId) -> Result<Subscription, SessionError> {
        Ok(Subscription::new(client, self.pane(pane)?))
    }

    /// Kill all panes (SIGHUP), save the chats and end their processes, stop
    /// threads.
    pub async fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.shut_down_chats().await;
        let panes: Vec<_> = std::mem::take(&mut *lock(&self.inner.panes))
            .into_values()
            .collect();
        for p in panes {
            p.kill(KillSignal::Hangup);
            self.emit(Event::PaneClosed { pane: p.id });
        }
    }
}

/// What every pane's environment has, chats' too: `setup` is the shell's
/// ([`hooks::shell_setup`]).
pub(crate) fn pane_env(id: PaneId, setup: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut env = vec![
        ("TERM".into(), "xterm-256color".into()),
        ("COLORTERM".into(), "truecolor".into()),
        (civet_proto::ENV_PANE_ID.into(), id.0.to_string()),
    ];
    env.extend(setup);
    env
}

/// What a worktree adds to its panes' environment. Blocks.
fn worktree_env(manager: &SessionManager, w: &WorktreeId) -> Vec<(String, String)> {
    let mut env = vec![(ENV_WORKTREE.to_owned(), w.0.clone())];
    if let Some(port) = manager.worktree_port_blocking(w) {
        env.push((civet_proto::ENV_PORT.into(), port.to_string()));
    }
    let workspaces = manager.inner.workspaces.blocking_lock();
    if let Some(ws) = workspaces.iter().find(|ws| ws.path == w.0) {
        env.push((civet_proto::ENV_WORKSPACE_ROOTS.into(), ws.roots_env()));
    }
    env
}

/// What the activity recorder needs to know about a live pane.
fn pane_facts(weak: &Weak<Inner>, id: PaneId) -> Option<PaneFacts> {
    let inner = weak.upgrade()?;
    if let Some(chat) = lock(&inner.chats).get(&id) {
        return Some(PaneFacts {
            worktree: chat.worktree.clone(),
            is_agent: true,
            label: "claude".into(),
        });
    }
    let pane = lock(&inner.panes).get(&id).cloned()?;
    let info = pane.info();
    Some(PaneFacts {
        worktree: info.worktree,
        is_agent: pane.is_agent(),
        label: info.agent.filter(|a| !a.is_empty()).unwrap_or(info.title),
    })
}

/// Emits WorktreesChanged for repos whose worktrees changed outside Civet
/// (see [`crate::watch`]), every `worktree_poll`. Exits when the manager is
/// dropped or shut down.
fn worktree_watcher(weak: Weak<Inner>) {
    let mut watch = WorktreeWatch::default();
    // Folder projects that held a `.git` last round.
    let mut folders_with_git: Vec<String> = Vec::new();
    loop {
        let Some(inner) = weak.upgrade() else { return };
        if inner.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let period = inner.config.worktree_poll;
        // Why: blocking_lock is fine on this plain thread; a repo being
        // added right now is simply picked up on the next round.
        let (folders, repos): (Vec<_>, Vec<_>) = inner
            .repos
            .blocking_lock()
            .iter()
            .map(|r| (r.is_folder(), r.id.clone(), PathBuf::from(&r.path)))
            .partition(|(folder, _, _)| *folder);
        let repos: Vec<(String, PathBuf)> = repos.into_iter().map(|(_, id, p)| (id, p)).collect();
        // A folder that became a repository: clients re-list projects, and
        // listing promotes it (see `promote_folders`).
        let with_git: Vec<String> = folders
            .into_iter()
            .filter(|(_, _, p)| common_dir(p).is_some())
            .map(|(_, id, _)| id)
            .collect();
        if with_git.iter().any(|id| !folders_with_git.contains(id)) {
            tracing::debug!("a folder project became a git repository");
            let _ = inner.events.send(Event::ReposChanged);
        }
        folders_with_git = with_git;
        for repo in watch.changed(&repos) {
            tracing::debug!(%repo, "worktrees changed on disk");
            let _ = inner
                .events
                .send(Event::WorktreesChanged { repo: RepoId(repo) });
        }
        drop(inner);
        // Sleep in short steps so a dropped manager's thread ends promptly.
        let until = Instant::now() + period;
        while Instant::now() < until {
            std::thread::sleep(TICK.min(period));
            if weak.strong_count() == 0 {
                return;
            }
        }
    }
}

/// Periodic status heuristics and hook-file polling. Exits when the manager
/// is dropped or shut down.
fn ticker(weak: Weak<Inner>) {
    let mut n: u32 = 0;
    loop {
        std::thread::sleep(TICK);
        let Some(inner) = weak.upgrade() else { return };
        if inner.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let panes: Vec<_> = lock(&inner.panes).values().cloned().collect();
        n = n.wrapping_add(1);
        let now = Instant::now();
        for p in &panes {
            if n % HOOK_POLL_TICKS == 0 {
                p.poll_hook_file();
            }
            p.tick(now);
        }
        let chats = chats::tick(&inner, &panes, now);
        run_prompts(&inner, &panes, &chats, now);
        drop(inner);
    }
}

fn emit_prompt_queue(inner: &Inner, pane: PaneId, sent: Option<u64>) {
    let prompts = lock(&inner.prompts).of(pane);
    let _ = inner.events.send(Event::PromptQueue {
        pane,
        prompts,
        sent,
    });
}

/// Where a prompt goes.
enum Target {
    Pane(Arc<Pane>),
    Chat(Arc<Chat>),
}

impl Target {
    fn is_exited(&self) -> bool {
        match self {
            Self::Pane(p) => p.is_exited(),
            Self::Chat(_) => false,
        }
    }

    fn status(&self) -> AgentStatus {
        match self {
            Self::Pane(p) => p.status(),
            Self::Chat(c) => c.status(),
        }
    }

    /// True: Enter has to follow.
    fn type_prompt(&self, text: &str) -> Result<bool, SessionError> {
        match self {
            Self::Pane(p) => p.type_prompt(text).map(|()| true),
            Self::Chat(c) => c
                .send(ChatInput {
                    text: text.to_owned(),
                    files: Vec::new(),
                })
                .map(|()| false),
        }
    }

    fn press_enter(&self) -> Result<(), SessionError> {
        match self {
            Self::Pane(p) => p.press_enter(),
            Self::Chat(_) => Ok(()),
        }
    }
}

/// One ticker round of the prompt queues: drop the queues of panes that
/// exited or closed, feed the others' status, press the Enters that are
/// due, then type deferred and due prompts into panes with no Enter
/// pending. All under the queue lock, so nothing is typed into a pane
/// between a prompt and its Enter; pane writes never block (they queue
/// for the PTY writer), so this is cheap.
fn run_prompts(inner: &Inner, panes: &[Arc<Pane>], chats: &[Arc<Chat>], now: Instant) {
    let by_id: BTreeMap<PaneId, Target> = panes
        .iter()
        .map(|p| (p.id, Target::Pane(p.clone())))
        .chain(chats.iter().map(|c| (c.id, Target::Chat(c.clone()))))
        .collect();
    // (pane, sent prompt id) whose queue changed, announced after the lock.
    let mut changed: Vec<(PaneId, Option<u64>)> = Vec::new();
    {
        let mut q = lock(&inner.prompts);
        for pane in q.panes() {
            match by_id.get(&pane) {
                Some(p) if !p.is_exited() => q.observe(pane, p.status(), now),
                // Exited: tell clients the queue is gone. Closed: the pane
                // itself is gone for them.
                Some(_) => {
                    q.drop_pane(pane);
                    changed.push((pane, None));
                }
                None => {
                    q.drop_pane(pane);
                }
            }
        }
        for pane in q.due_submits(now) {
            match by_id.get(&pane).map(|p| p.press_enter()) {
                // The paste is in; the Enter must follow once the PTY drains.
                Some(Err(SessionError::Busy(_))) => q.submit_at(pane, now + prompts::FIRE_RETRY),
                Some(Err(e)) => tracing::debug!(pane = pane.0, error = %e, "prompt submit dropped"),
                _ => {}
            }
        }
        for (pane, text) in q.ready_deferred() {
            let Some(p) = by_id.get(&pane) else {
                q.drop_pane(pane);
                continue;
            };
            match p.type_prompt(&text) {
                Ok(enter) => {
                    q.take_deferred(pane);
                    if enter {
                        q.submit_at(pane, now + prompts::SUBMIT_DELAY);
                    }
                }
                // Stays deferred: tried again next round.
                Err(SessionError::Busy(_)) => {}
                Err(e) => {
                    tracing::debug!(pane = pane.0, error = %e, "prompt not sent");
                    q.take_deferred(pane);
                }
            }
        }
        for prompt in q.due(now, |pane| by_id.get(&pane).map(|p| p.status())) {
            let pane = prompt.pane;
            let Some(p) = by_id.get(&pane) else {
                continue;
            };
            if q.submitting(pane) || q.has_deferred(pane) {
                q.retry(pane, now + prompts::SUBMIT_DELAY);
                continue;
            }
            match p.type_prompt(&prompt.text) {
                Ok(enter) => {
                    tracing::info!(pane = pane.0, id = prompt.id, "queued prompt sent");
                    q.remove(prompt.id);
                    if enter {
                        q.submit_at(pane, now + prompts::SUBMIT_DELAY);
                    }
                    changed.push((pane, Some(prompt.id)));
                }
                Err(SessionError::Busy(_)) => q.retry(pane, now + prompts::FIRE_RETRY),
                Err(e) => {
                    tracing::debug!(pane = pane.0, error = %e, "queued prompt not sent");
                }
            }
        }
    }
    for (pane, sent) in changed {
        emit_prompt_queue(inner, pane, sent);
    }
}
