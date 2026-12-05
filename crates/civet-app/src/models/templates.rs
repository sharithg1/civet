//! [`Templates`]: state/templates.ts, worktree templates (civetd >= 0.4.2):
//! per-project setup script, files copied from the main checkout, default
//! agent command and first prompt. Saved on the host (so `civet handoff`
//! uses them too) and merged there with the repository's
//! `.civet/worktree.toml`; this keeps the last reply per project for the
//! New worktree dialog and Settings → Projects.
//!
//! - [`Templates::load`] (`loadTemplate`), [`Templates::save`]
//!   (`saveTemplate`), [`Templates::view`] (`useTemplates(s => s[wtKey])`).
//! - Pure helpers for the dialog and the editor: [`describe_template`],
//!   [`Draft`] / [`draft_of`] / [`template_of`], [`agent_step_kind`].

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use civet_client::error::CmdError;
use civet_proto::{RepoId, WorktreeTemplate, WorktreeTemplateInfo};
use futures::future::LocalBoxFuture;
use gpui::{App, Context, Entity, Task};

use super::floating::version_at_least;
use super::prefs::StepKind;
use super::store::{HostView, Store, wt_key};
use crate::client::Client;

/// Oldest civetd with worktree templates.
pub const WORKTREE_TEMPLATE_MIN_DAEMON_VERSION: &str =
    civet_proto::WORKTREE_TEMPLATE_MIN_DAEMON_VERSION;

/// `EMPTY_TEMPLATE`.
pub const EMPTY_TEMPLATE: WorktreeTemplate = WorktreeTemplate {
    setup: None,
    copy: None,
    agent: None,
    prompt: None,
};

/// A project's template as last fetched (`TemplateView`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateView {
    pub info: Option<WorktreeTemplateInfo>,
    pub error: Option<String>,
}

/// `hasWorktreeTemplates`: the host is connected with a daemon new enough.
pub fn has_worktree_templates(h: Option<&HostView>) -> bool {
    h.is_some_and(|h| {
        h.connected()
            && h.daemon_version
                .as_deref()
                .is_some_and(|v| version_at_least(v, WORKTREE_TEMPLATE_MIN_DAEMON_VERSION))
    })
}

/// The daemon calls (a fake in tests).
pub trait TemplatesApi {
    fn get(
        &self,
        host: &str,
        repo: &str,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>>;
    fn set(
        &self,
        host: &str,
        repo: &str,
        template: WorktreeTemplate,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>>;
}

impl TemplatesApi for Client {
    fn get(
        &self,
        host: &str,
        repo: &str,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>> {
        if let Some(e) = super::prompts::unknown_host(self, host) {
            return e;
        }
        let (h, r) = (host.to_owned(), RepoId(repo.to_owned()));
        Box::pin(self.call(move |m| async move { m.worktree_template(&h, r).await }))
    }

    fn set(
        &self,
        host: &str,
        repo: &str,
        template: WorktreeTemplate,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>> {
        if let Some(e) = super::prompts::unknown_host(self, host) {
            return e;
        }
        let (h, r) = (host.to_owned(), RepoId(repo.to_owned()));
        Box::pin(self.call(move |m| async move { m.set_worktree_template(&h, r, template).await }))
    }
}

/// Worktree templates by `wtKey(host, repo)`.
/// A project's effective worktree template, as the New worktree dialog
/// uses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateDefaults {
    /// The agent command (`template.agent`).
    pub agent: Option<String>,
    /// The first task (`template.prompt`).
    pub prompt: Option<String>,
    /// `describeTemplate`: "pnpm install (+1) · copies .env"; empty: no setup.
    pub summary: String,
}

impl TemplateDefaults {
    pub fn of(t: &WorktreeTemplate) -> Self {
        Self {
            agent: t.agent.clone(),
            prompt: t.prompt.clone(),
            summary: describe_template(t),
        }
    }
}

/// [`Templates::effective`] on the app's model; None without one (tests).
pub fn effective(host_id: &str, repo: &str, cx: &mut App) -> Option<TemplateDefaults> {
    let templates = crate::app_state::AppState::try_global(cx)?
        .templates
        .clone();
    templates.update(cx, |t, cx| t.effective(host_id, repo, cx))
}

pub struct Templates {
    store: Entity<Store>,
    api: Rc<dyn TemplatesApi>,
    views: HashMap<String, TemplateView>,
    /// Projects `effective` has started loading.
    asked: HashSet<String>,
}

impl std::fmt::Debug for Templates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Templates")
            .field("views", &self.views)
            .finish_non_exhaustive()
    }
}

impl Templates {
    pub fn new(store: Entity<Store>, client: Client) -> Self {
        Self {
            store,
            api: Rc::new(client),
            views: HashMap::new(),
            asked: HashSet::new(),
        }
    }

    /// Replaces the daemon calls (tests).
    pub fn set_api(&mut self, api: Rc<dyn TemplatesApi>) {
        self.api = api;
    }

    /// The last reply (or error) for a project.
    pub fn view(&self, host_id: &str, repo: &str) -> Option<&TemplateView> {
        self.views.get(&wt_key(host_id, repo))
    }

    /// `hasWorktreeTemplates(hostId)`.
    pub fn supported(&self, host_id: &str, cx: &App) -> bool {
        has_worktree_templates(self.store.read(cx).host(host_id))
    }

    /// The project's effective template as the New worktree dialog uses it
    /// (`hasWorktreeTemplates` + `loadTemplate` + `info.effective`). None
    /// until it has loaded, or without templates; the first ask loads it,
    /// and the store's observers are notified when it lands.
    pub fn effective(
        &mut self,
        host_id: &str,
        repo: &str,
        cx: &mut Context<Self>,
    ) -> Option<TemplateDefaults> {
        if !self.supported(host_id, cx) {
            return None;
        }
        let key = wt_key(host_id, repo);
        if let Some(info) = self.views.get(&key).and_then(|v| v.info.as_ref()) {
            return Some(TemplateDefaults::of(&info.effective));
        }
        if self.asked.insert(key) {
            let store = self.store.clone();
            let load = self.load(host_id, repo, cx);
            cx.spawn(async move |_, cx| {
                if load.await.is_some() {
                    store.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        None
    }

    fn put(&mut self, host_id: &str, repo: &str, view: TemplateView, cx: &mut Context<Self>) {
        self.views.insert(wt_key(host_id, repo), view);
        cx.notify();
    }

    /// `loadTemplate`: fetch a project's template; None if the daemon is
    /// too old or it failed (the error is kept in the view, over the last
    /// good info).
    pub fn load(
        &mut self,
        host_id: &str,
        repo: &str,
        cx: &mut Context<Self>,
    ) -> Task<Option<WorktreeTemplateInfo>> {
        if !self.supported(host_id, cx) {
            return Task::ready(None);
        }
        let fut = self.api.get(host_id, repo);
        let (h, r) = (host_id.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| {
            let res = fut.await;
            this.update(cx, |this, cx| match res {
                Ok(info) => {
                    let view = TemplateView {
                        info: Some(info.clone()),
                        error: None,
                    };
                    this.put(&h, &r, view, cx);
                    Some(info)
                }
                Err(err) => {
                    let prev = this.view(&h, &r).and_then(|v| v.info.clone());
                    let view = TemplateView {
                        info: prev,
                        error: Some(err.message),
                    };
                    this.put(&h, &r, view, cx);
                    None
                }
            })
            .ok()
            .flatten()
        })
    }

    /// `saveTemplate`: saves the host template; the error goes to the
    /// caller (the editor shows it).
    pub fn save(
        &mut self,
        host_id: &str,
        repo: &str,
        template: WorktreeTemplate,
        cx: &mut Context<Self>,
    ) -> Task<Result<WorktreeTemplateInfo, CmdError>> {
        let fut = self.api.set(host_id, repo, template);
        let (h, r) = (host_id.to_owned(), repo.to_owned());
        cx.spawn(async move |this, cx| {
            let info = fut.await?;
            this.update(cx, |this, cx| {
                let view = TemplateView {
                    info: Some(info.clone()),
                    error: None,
                };
                this.put(&h, &r, view, cx);
            })
            .map_err(super::store::gone)?;
            Ok(info)
        })
    }
}

/// One-line summary of what a template does, for the dialog and Settings.
pub fn describe_template(t: &WorktreeTemplate) -> String {
    let mut parts: Vec<String> = Vec::new();
    let lines: Vec<&str> = t
        .setup
        .as_deref()
        .unwrap_or("")
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if let Some(first) = lines.first() {
        parts.push(if lines.len() > 1 {
            format!("{first} (+{})", lines.len() - 1)
        } else {
            (*first).to_owned()
        });
    }
    if let Some(copy) = t.copy.as_ref().filter(|c| !c.is_empty()) {
        parts.push(format!("copies {}", copy.join(", ")));
    }
    parts.join(" · ")
}

/// The Settings editor's text fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub setup: String,
    pub copy: String,
    pub agent: String,
    pub prompt: String,
}

/// The editor's text fields for a host template (None = empty).
pub fn draft_of(t: &WorktreeTemplate) -> Draft {
    Draft {
        setup: t.setup.clone().unwrap_or_default(),
        copy: t.copy.as_ref().map(|c| c.join("\n")).unwrap_or_default(),
        agent: t.agent.clone().unwrap_or_default(),
        prompt: t.prompt.clone().unwrap_or_default(),
    }
}

/// A host template from the editor: blank fields are unset (the
/// repository file applies).
pub fn template_of(d: &Draft) -> WorktreeTemplate {
    let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_owned());
    let copy: Vec<String> = d
        .copy
        .split(['\n', ','])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    WorktreeTemplate {
        setup: text(d.setup.trim_end()),
        copy: (!copy.is_empty()).then_some(copy),
        agent: text(d.agent.trim()),
        prompt: text(d.prompt.trim()),
    }
}

/// The on-create step kind of an agent command line (`codex …` is Codex,
/// anything else Claude).
pub fn agent_step_kind(cmd: &str) -> StepKind {
    let program = cmd.split_whitespace().next().unwrap_or("");
    if program.rsplit('/').next() == Some("codex") {
        StepKind::Codex
    } else {
        StepKind::Agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(setup: &str, copy: &str, agent: &str, prompt: &str) -> Draft {
        Draft {
            setup: setup.into(),
            copy: copy.into(),
            agent: agent.into(),
            prompt: prompt.into(),
        }
    }

    #[test]
    fn turns_editor_fields_into_a_host_template_blank_is_unset() {
        assert_eq!(template_of(&draft("  \n", "", " ", "")), EMPTY_TEMPLATE);
        assert_eq!(
            template_of(&draft(
                "pnpm install\ncp a b\n\n",
                ".env\n apps/*/.env , .env.local\n",
                " claude --model opus ",
                " Read CLAUDE.md. "
            )),
            WorktreeTemplate {
                setup: Some("pnpm install\ncp a b".into()),
                copy: Some(vec![
                    ".env".into(),
                    "apps/*/.env".into(),
                    ".env.local".into()
                ]),
                agent: Some("claude --model opus".into()),
                prompt: Some("Read CLAUDE.md.".into()),
            }
        );
        let t = WorktreeTemplate {
            setup: Some("make".into()),
            copy: Some(vec![".env".into(), "x".into()]),
            agent: Some("codex".into()),
            prompt: None,
        };
        assert_eq!(template_of(&draft_of(&t)), t);
    }

    #[test]
    fn summarizes_what_a_template_does() {
        assert_eq!(describe_template(&EMPTY_TEMPLATE), "");
        assert_eq!(
            describe_template(&WorktreeTemplate {
                setup: Some("#!/usr/bin/env bash\n# deps\npnpm install\npnpm build\n".into()),
                copy: Some(vec![".env".into()]),
                agent: None,
                prompt: None,
            }),
            "pnpm install (+1) · copies .env"
        );
        assert_eq!(
            describe_template(&WorktreeTemplate {
                setup: Some("# only a comment".into()),
                ..EMPTY_TEMPLATE
            }),
            ""
        );
    }

    #[test]
    fn picks_the_step_kind_from_the_agent_command() {
        assert_eq!(agent_step_kind("codex --full-auto"), StepKind::Codex);
        assert_eq!(agent_step_kind("/opt/bin/codex"), StepKind::Codex);
        assert_eq!(agent_step_kind("claude --model opus"), StepKind::Agent);
        assert_eq!(agent_step_kind("npx @openai/codex"), StepKind::Agent);
    }
}
