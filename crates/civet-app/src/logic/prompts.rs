//! Pure helpers for broadcast and queued prompts (lib/prompts.ts; the
//! prompts model, the prompt dialog and the sidebar's queued-prompt rows):
//! which panes a prompt can go to, how the dialog's "When" maps to a daemon
//! trigger, and how a broadcast's per-pane outcomes read as one toast.

use std::collections::HashMap;

use civet_proto::{PaneId, PaneInfo, PromptTrigger, WorktreeInfo};

/// One agent pane a prompt can go to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaneRef {
    pub host_id: String,
    pub pane: PaneId,
}

impl PaneRef {
    /// `host \0 pane`, as the TS `refKey`.
    pub fn key(&self) -> String {
        format!("{}\u{0}{}", self.host_id, self.pane.0)
    }
}

/// The dialog's "When": now (broadcast) or queued with a trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptWhen {
    Now,
    Queued(PromptTrigger),
}

impl PromptWhen {
    /// Every choice, in the dialog's order.
    pub const ALL: [PromptWhen; 3] = [
        PromptWhen::Now,
        PromptWhen::Queued(PromptTrigger::Done),
        PromptWhen::Queued(PromptTrigger::DoneOrNeedsInput),
    ];

    /// The dialog's label (`WHEN_LABEL`).
    pub fn label(self) -> &'static str {
        match self {
            PromptWhen::Now => "Now",
            PromptWhen::Queued(PromptTrigger::Done) => "When done",
            PromptWhen::Queued(PromptTrigger::DoneOrNeedsInput) => "When done or needs input",
        }
    }
}

/// Short trigger text for a queued prompt's row.
pub fn trigger_label(trigger: PromptTrigger) -> &'static str {
    match trigger {
        PromptTrigger::Done => "when done",
        PromptTrigger::DoneOrNeedsInput => "when done or needs input",
    }
}

/// A live agent pane: prompts make sense there (not in plain terminals).
pub fn is_prompt_target(p: Option<&PaneInfo>) -> bool {
    p.is_some_and(|p| p.agent.as_deref().is_some_and(|a| !a.is_empty()) && !p.exited)
}

/// A worktree's live agent panes, oldest first.
pub fn agent_panes_of<'a>(
    panes: Option<&'a HashMap<PaneId, PaneInfo>>,
    worktree: &str,
) -> Vec<&'a PaneInfo> {
    let mut out: Vec<&PaneInfo> = panes
        .into_iter()
        .flat_map(HashMap::values)
        .filter(|p| {
            p.worktree.as_ref().is_some_and(|w| w.0 == worktree) && is_prompt_target(Some(p))
        })
        .collect();
    out.sort_by_key(|p| p.id);
    out
}

/// Strip leading spinner / status glyphs agents put in terminal titles
/// ("✳ Fix …"), worktree-view.ts `cleanTitle`.
fn clean_title(title: &str) -> &str {
    title
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim()
}

/// An agent pane's own title, or None while it is only a placeholder
/// ("✳ Claude Code") or the command line (worktree-view.ts `agentTitle`).
pub fn agent_title(p: &PaneInfo) -> Option<&str> {
    let t = clean_title(&p.title);
    let low = t.to_lowercase();
    if t.is_empty() || ["claude code", "claude", "codex"].contains(&low.as_str()) {
        return None;
    }
    if low == p.agent.as_deref().unwrap_or("").to_lowercase()
        || low == p.command.join(" ").to_lowercase()
    {
        return None;
    }
    Some(t)
}

/// "claude" → "Claude"; custom commands use their program name
/// (worktree-view.ts `agentName`).
pub fn agent_name(p: &PaneInfo) -> String {
    let raw = p
        .agent
        .as_deref()
        .or(p.command.first().map(String::as_str))
        .unwrap_or("agent");
    let base = raw.rsplit('/').next().unwrap_or(raw);
    let mut chars = base.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// "Claude · Fix the flaky test" for a target row; `prompt` is the pane's
/// first prompt, when the app knows it.
pub fn pane_target_label(p: &PaneInfo, prompt: Option<&str>) -> String {
    let name = agent_name(p);
    match agent_title(p).or(prompt.filter(|s| !s.is_empty())) {
        Some(what) => format!("{name} · {what}"),
        None => name,
    }
}

/// One worktree with live agent panes, as the dialog lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetGroup {
    pub host_id: String,
    pub worktree: WorktreeInfo,
    /// "project · branch" (host appended when there are several hosts).
    pub label: String,
    pub panes: Vec<PaneInfo>,
}

/// A worktree of the sidebar, for [`target_groups`].
#[derive(Debug, Clone, Copy)]
pub struct TargetWorktree<'a> {
    pub host_id: &'a str,
    pub wt: &'a WorktreeInfo,
    pub project: &'a str,
    /// The host's label.
    pub host: &'a str,
}

/// Every worktree with live agent panes, as the dialog lists them: in the
/// order given (sidebar order), worktrees without agents left out. `panes`
/// is keyed by host id.
pub fn target_groups(
    worktrees: &[TargetWorktree<'_>],
    panes: &HashMap<String, HashMap<PaneId, PaneInfo>>,
    multi_host: bool,
) -> Vec<TargetGroup> {
    worktrees
        .iter()
        .filter_map(|w| {
            let agents = agent_panes_of(panes.get(w.host_id), &w.wt.id.0);
            if agents.is_empty() {
                return None;
            }
            let branch =
                w.wt.branch
                    .clone()
                    .unwrap_or_else(|| w.wt.path.rsplit('/').next().unwrap_or("").to_owned());
            let host = if multi_host {
                format!(" · {}", w.host)
            } else {
                String::new()
            };
            Some(TargetGroup {
                host_id: w.host_id.to_owned(),
                worktree: w.wt.clone(),
                label: format!("{} · {branch}{host}", w.project),
                panes: agents.into_iter().cloned().collect(),
            })
        })
        .collect()
}

/// Outcome of sending (or queueing) one prompt to several panes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BroadcastOutcome {
    pub ok: usize,
    pub failed: Vec<(PaneRef, String)>,
}

/// Toast text for a broadcast's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastSummary {
    /// An error toast (else info).
    pub error: bool,
    pub title: String,
    pub body: Option<String>,
}

pub fn broadcast_summary(when: PromptWhen, o: &BroadcastOutcome) -> BroadcastSummary {
    let total = o.ok + o.failed.len();
    let agents = |n: usize| format!("{n} agent{}", if n == 1 { "" } else { "s" });
    let now = when == PromptWhen::Now;
    let verb = if now { "Sent to" } else { "Queued for" };
    let Some((_, first)) = o.failed.first() else {
        return BroadcastSummary {
            error: false,
            title: format!("{verb} {}", agents(o.ok)),
            body: None,
        };
    };
    let title = if o.ok > 0 {
        format!("{verb} {} of {}", o.ok, agents(total))
    } else {
        let what = if now { "send to" } else { "queue for" };
        format!("Could not {what} {}", agents(total))
    };
    let body = if o.failed.len() > 1 {
        format!("{first} (and {} more)", o.failed.len() - 1)
    } else {
        first.clone()
    };
    BroadcastSummary {
        error: true,
        title,
        body: Some(body),
    }
}

/// The prompt preview's default width.
pub const PREVIEW_MAX: usize = 80;

/// First line of a prompt, collapsed, for one-line rows and toasts; `max`
/// counts chars.
pub fn prompt_preview(text: &str, max: usize) -> String {
    let line = text
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let more = if text.trim().contains('\n') {
        " …"
    } else {
        ""
    };
    if line.chars().count() > max {
        let cut: String = line.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    } else {
        format!("{line}{more}")
    }
}

#[cfg(test)]
mod tests {
    use civet_proto::{AgentStatus, TermSize, WorktreeId};

    use super::*;

    fn pane(id: u64) -> PaneInfo {
        PaneInfo {
            id: PaneId(id),
            worktree: Some(WorktreeId("/w/a".into())),
            cwd: "/w/a".into(),
            command: vec!["claude".into()],
            title: "claude".into(),
            size: TermSize::new(80, 24),
            agent: Some("claude".into()),
            status: AgentStatus::Running,
            exit_code: None,
            exited: false,
            created_at_ms: 0,
            state: 1,
        }
    }

    fn wt(id: &str, branch: Option<&str>) -> WorktreeInfo {
        WorktreeInfo {
            id: WorktreeId(id.into()),
            repo: civet_proto::RepoId("r".into()),
            path: id.into(),
            branch: branch.map(Into::into),
            head: None,
            is_main: false,
            locked: false,
        }
    }

    #[test]
    fn targets_are_the_live_agent_panes_of_a_worktree_oldest_first() {
        let mut terminal = pane(2);
        terminal.agent = None;
        terminal.command = vec!["zsh".into()];
        let mut exited = pane(4);
        exited.exited = true;
        let mut other = pane(5);
        other.worktree = Some(WorktreeId("/w/b".into()));
        let panes: HashMap<PaneId, PaneInfo> = [pane(3), pane(1), terminal, exited, other]
            .into_iter()
            .map(|p| (p.id, p))
            .collect();
        let ids: Vec<u64> = agent_panes_of(Some(&panes), "/w/a")
            .iter()
            .map(|p| p.id.0)
            .collect();
        assert_eq!(ids, [1, 3]);
        assert!(agent_panes_of(None, "/w/a").is_empty());
    }

    #[test]
    fn group_by_worktree_in_the_given_order_leaving_out_worktrees_without_agents() {
        let mut two = pane(2);
        two.worktree = Some(WorktreeId("/w/c".into()));
        let panes: HashMap<String, HashMap<PaneId, PaneInfo>> = [(
            "h".to_owned(),
            [pane(1), two].into_iter().map(|p| (p.id, p)).collect(),
        )]
        .into();
        let (c, b, a) = (
            wt("/w/c", None),
            wt("/w/b", Some("empty")),
            wt("/w/a", Some("feat/x")),
        );
        let list: Vec<TargetWorktree> = [&c, &b, &a]
            .into_iter()
            .map(|wt| TargetWorktree {
                host_id: "h",
                wt,
                project: "civet",
                host: "devbox",
            })
            .collect();
        let groups = target_groups(&list, &panes, false);
        let got: Vec<(String, Vec<u64>)> = groups
            .iter()
            .map(|g| (g.label.clone(), g.panes.iter().map(|p| p.id.0).collect()))
            .collect();
        assert_eq!(
            got,
            [
                ("civet · c".to_owned(), vec![2]),
                ("civet · feat/x".to_owned(), vec![1])
            ]
        );
        assert_eq!(
            target_groups(&list, &panes, true)[0].label,
            "civet · c · devbox"
        );
    }

    #[test]
    fn label_panes_by_agent_and_task() {
        assert_eq!(pane_target_label(&pane(1), None), "Claude");
        let mut titled = pane(1);
        titled.title = "Fix the flaky test".into();
        assert_eq!(
            pane_target_label(&titled, None),
            "Claude · Fix the flaky test"
        );
        let mut codex = pane(1);
        codex.agent = Some("codex".into());
        assert_eq!(
            pane_target_label(&codex, Some("add docs")),
            "Codex · add docs"
        );
        let mut spinner = pane(1);
        spinner.title = "✳ Claude Code".into();
        assert_eq!(pane_target_label(&spinner, None), "Claude");
        let mut custom = pane(1);
        custom.agent = None;
        custom.command = vec!["/usr/local/bin/aider".into()];
        assert_eq!(agent_name(&custom), "Aider");
    }

    fn r() -> PaneRef {
        PaneRef {
            host_id: "h".into(),
            pane: PaneId(1),
        }
    }

    #[test]
    fn broadcast_summary_counts_agents() {
        let ok = |n| BroadcastOutcome {
            ok: n,
            failed: vec![],
        };
        assert_eq!(
            broadcast_summary(PromptWhen::Now, &ok(3)),
            BroadcastSummary {
                error: false,
                title: "Sent to 3 agents".into(),
                body: None
            }
        );
        assert_eq!(
            broadcast_summary(PromptWhen::Queued(PromptTrigger::Done), &ok(1)).title,
            "Queued for 1 agent"
        );
    }

    #[test]
    fn broadcast_summary_reports_failures_with_the_first_message() {
        let one = BroadcastOutcome {
            ok: 1,
            failed: vec![(r(), "pane 1 has exited".into())],
        };
        assert_eq!(
            broadcast_summary(PromptWhen::Now, &one),
            BroadcastSummary {
                error: true,
                title: "Sent to 1 of 2 agents".into(),
                body: Some("pane 1 has exited".into())
            }
        );
        let two = BroadcastOutcome {
            ok: 0,
            failed: vec![(r(), "unsupported".into()), (r(), "x".into())],
        };
        assert_eq!(
            broadcast_summary(PromptWhen::Queued(PromptTrigger::Done), &two),
            BroadcastSummary {
                error: true,
                title: "Could not queue for 2 agents".into(),
                body: Some("unsupported (and 1 more)".into())
            }
        );
    }

    #[test]
    fn previews_the_first_line() {
        assert_eq!(
            prompt_preview("  run   the tests  ", PREVIEW_MAX),
            "run the tests"
        );
        assert_eq!(prompt_preview("\nfirst\nsecond", PREVIEW_MAX), "first …");
        assert_eq!(
            prompt_preview(&"x".repeat(100), 10),
            format!("{}…", "x".repeat(9))
        );
        assert_eq!(prompt_preview("", PREVIEW_MAX), "");
    }

    #[test]
    fn names_triggers_and_whens() {
        assert_eq!(trigger_label(PromptTrigger::Done), "when done");
        assert_eq!(
            trigger_label(PromptTrigger::DoneOrNeedsInput),
            "when done or needs input"
        );
        let labels: Vec<&str> = PromptWhen::ALL.iter().map(|w| w.label()).collect();
        assert_eq!(labels, ["Now", "When done", "When done or needs input"]);
        assert_eq!(r().key(), "h\u{0}1");
    }
}
