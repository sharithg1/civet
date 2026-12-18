//! The experimental threads view (`threadsSidebar` pref): every agent
//! session across hosts and projects as a card, grouped by
//! `logic::threads` (Pinned, Active, then a collapsed "Settled (N)").
//!
//! On top: Search (⌘K) with a new-thread button (the new worktree dialog),
//! then a project filter with an add-project button. A card shows its
//! project (pin, age on the right, in the accent colour when it wants the
//! user), its title, and its branch with the PR number and a status glyph.
//! A click focuses the pane, as a notification does (`Store::reveal_pane`).

use civet_proto::PaneId;
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Div, SharedString, Stateful, div, px};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::DropdownMenu as _;
use gpui_component::spinner::Spinner;

use super::{Sidebar, nav_item, row_action};
use crate::app_state::AppState;
use crate::logic::threads::{self, Groups, ThreadFacts, ThreadStatus};
use crate::logic::worktree_view::{agent_name, agent_title, ago, now_ms, worktree_branch};
use crate::models::layout::{AddProjectRequest, NewWorktreeRequest};
use crate::models::prefs::AgentKind;
use crate::models::store::{is_folder_repo, is_workspace_repo, ws_key, wt_key};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{DotKind, IconName, agent_logo, icon, project_tile, status_dot};
use crate::views::sidebar::menus::menu_row;

/// What "New thread" does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewThread {
    /// The new worktree dialog, for this project (or to pick one).
    Worktree(NewWorktreeRequest),
    /// A Claude tab in a folder project's or workspace's root.
    AgentTab { host_id: String, worktree: String },
}

impl NewThread {
    pub fn start(&self, cx: &mut App) {
        let Some(state) = AppState::try_global(cx).cloned() else {
            return;
        };
        match self {
            Self::Worktree(req) => {
                let req = req.clone();
                state
                    .layout
                    .update(cx, |l, cx| l.set_new_worktree(Some(req), cx));
            }
            Self::AgentTab { host_id, worktree } => state.store.update(cx, |s, cx| {
                s.select_worktree(host_id, worktree, cx);
                s.new_agent_tab(host_id, worktree, AgentKind::Claude, cx)
                    .detach();
            }),
        }
    }
}

/// A project the list can be filtered to: (host, repo).
pub type ProjectFilter = Option<(String, String)>;

/// One thread card's data, read from the store and prefs.
#[derive(Debug, Clone)]
pub struct ThreadCard {
    pub host_id: String,
    pub worktree: String,
    pub pane: PaneId,
    pub project: String,
    /// The host's label, when more than one host is listed.
    pub host_label: Option<String>,
    pub title: String,
    pub branch: String,
    /// A linked worktree (not the project's main checkout).
    pub linked: bool,
    pub pr: Option<u64>,
    pub agent: Option<String>,
    pub facts: ThreadFacts,
}

impl ThreadCard {
    /// `thread:<host>:<pane>`: its element id and debug selector.
    pub fn selector(&self) -> String {
        format!("thread:{}:{}", self.host_id, self.pane.0)
    }
}

impl Sidebar {
    /// Every thread (optionally of one project), grouped and sorted.
    pub fn thread_groups(&self, cx: &App) -> Groups<ThreadCard> {
        let store = self.state.store.read(cx);
        let prefs = self.state.prefs.read(cx).get();
        let focused = store.focused_pane();
        let hosts = self.host_ids(cx);
        let many_hosts = hosts.len() > 1;
        let mut cards = Vec::new();
        for host_id in &hosts {
            let connected = store.is_connected(host_id);
            for repo in store.sorted_repos(host_id, cx) {
                let repo_id = &repo.repo.id.0;
                if self
                    .thread_filter
                    .as_ref()
                    .is_some_and(|(h, r)| h != host_id || r != repo_id)
                {
                    continue;
                }
                let k = wt_key(host_id, repo_id);
                let pinned = prefs.pinned_repos.contains_key(&k);
                let hidden = prefs.hidden_repos.contains_key(&k);
                for wt in store.worktrees.get(&k).into_iter().flatten() {
                    let key = ws_key(host_id, &wt.id.0);
                    let archived = prefs.archived_worktrees.contains_key(&key);
                    let unread = store.unread.get(&key).copied();
                    let stamp = prefs.worktree_activity.get(&key).copied().unwrap_or(0);
                    let pr = store.worktree_pull_request(host_id, wt).map(|p| p.number);
                    let mut panes = store.panes_of_worktree(host_id, &wt.id.0);
                    panes.sort_by_key(|p| p.id);
                    for p in panes {
                        if !threads::is_thread(
                            p.agent.as_deref(),
                            p.prompt.as_deref(),
                            p.status,
                            p.exited,
                        ) {
                            continue;
                        }
                        let status =
                            ThreadStatus::of(p.status, p.exited, p.exit_code, unread, connected);
                        cards.push(ThreadCard {
                            host_id: host_id.clone(),
                            worktree: wt.id.0.clone(),
                            pane: p.id,
                            project: repo.repo.name.clone(),
                            host_label: many_hosts.then(|| store.host_label(host_id)),
                            title: threads::thread_title(
                                agent_title(p),
                                p.prompt.clone(),
                                &agent_name(p),
                            ),
                            branch: worktree_branch(wt),
                            linked: !wt.is_main
                                && !is_folder_repo(Some(repo))
                                && !is_workspace_repo(Some(repo)),
                            pr,
                            agent: p.agent.clone(),
                            facts: ThreadFacts {
                                status,
                                last: p.created_at_ms.max(stamp),
                                pinned,
                                shelved: hidden || archived,
                                selected: focused
                                    .as_ref()
                                    .is_some_and(|(h, id)| h == host_id && *id == p.id),
                            },
                        });
                    }
                }
            }
        }
        threads::group(cards, |c| c.facts, now_ms())
    }

    /// The projects the filter offers: (host, repo, label).
    fn filter_choices(&self, cx: &App) -> Vec<(String, String, String)> {
        let store = self.state.store.read(cx);
        let hosts = self.host_ids(cx);
        let many = hosts.len() > 1;
        hosts
            .iter()
            .flat_map(|h| {
                store.sorted_repos(h, cx).into_iter().map(move |r| {
                    let label = if many {
                        format!("{} · {}", r.repo.name, store.host_label(h))
                    } else {
                        r.repo.name.clone()
                    };
                    (h.clone(), r.repo.id.0.clone(), label)
                })
            })
            .collect()
    }

    pub fn set_thread_filter(&mut self, filter: ProjectFilter, cx: &mut Context<Self>) {
        self.thread_filter = filter;
        cx.notify();
    }

    pub fn toggle_settled(&mut self, cx: &mut Context<Self>) {
        self.settled_open = !self.settled_open;
        cx.notify();
    }

    pub fn settled_open(&self) -> bool {
        self.settled_open
    }

    /// Where a new thread starts (the button and ⌥N while this view is
    /// on): the filtered project, else the selected worktree's, else the
    /// first connected host (pick a project there). A folder project or a
    /// workspace has no worktrees to add: the thread is an agent tab in its
    /// root, never another project.
    pub fn new_thread_target(&self, cx: &App) -> Option<NewThread> {
        let store = self.state.store.read(cx);
        let in_project = |host_id: &str, repo: &str| -> Option<NewThread> {
            if !store.is_connected(host_id) {
                return None;
            }
            let r = store.repo(host_id, repo);
            if is_folder_repo(r) || is_workspace_repo(r) {
                let root = store.worktrees.get(&wt_key(host_id, repo))?.first()?;
                return Some(NewThread::AgentTab {
                    host_id: host_id.to_owned(),
                    worktree: root.id.0.clone(),
                });
            }
            Some(NewThread::Worktree(NewWorktreeRequest {
                host_id: host_id.to_owned(),
                repo: Some(repo.to_owned()),
            }))
        };
        if let Some((h, r)) = &self.thread_filter {
            return in_project(h, r);
        }
        if let Some(a) = &store.active
            && store.is_connected(&a.host_id)
        {
            return match store.worktree(&a.host_id, &a.worktree) {
                Some(w) => in_project(&a.host_id, &w.repo.0),
                None => Some(NewThread::Worktree(NewWorktreeRequest {
                    host_id: a.host_id.clone(),
                    repo: None,
                })),
            };
        }
        self.host_ids(cx)
            .into_iter()
            .find(|h| store.is_connected(h))
            .map(|host_id| {
                NewThread::Worktree(NewWorktreeRequest {
                    host_id,
                    repo: None,
                })
            })
    }

    /// Search with the new-thread button, then the project filter with the
    /// add-project button.
    fn threads_nav(&self, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let layout = self.state.layout.clone();
        let search = nav_item(
            "nav-search",
            IconName::Search,
            "Search",
            Some("⌘K"),
            false,
            move |cx| layout.update(cx, |l, cx| l.set_switcher_open(true, cx)),
            cx,
        )
        .flex_1()
        .min_w_0();
        let target = self.new_thread_target(cx);
        let new_thread = row_action(
            "threads-new",
            IconName::SquarePen,
            "New thread (⌥N)".into(),
            cx,
        )
        .debug_selector(|| "threads-new".into())
        .when(target.is_none(), |d| d.opacity(0.5))
        .when_some(target, |d, t| d.on_click(move |_, _, cx| t.start(cx)));

        let label = self
            .thread_filter
            .as_ref()
            .and_then(|(h, r)| {
                self.filter_choices(cx)
                    .into_iter()
                    .find(|(ch, cr, _)| ch == h && cr == r)
                    .map(|c| c.2)
            })
            .unwrap_or_else(|| "All projects".into());
        let choices = self.filter_choices(cx);
        let current = self.thread_filter.clone();
        let this = cx.entity().downgrade();
        let filter = Button::new("threads-filter")
            .ghost()
            .w_full()
            .h(px(30.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(kit::theme::text::BASE)
                    .text_color(p.soft)
                    .child(icon(IconName::Folder, 16., p.quiet))
                    .child(div().min_w_0().flex_1().truncate().child(label))
                    .child(icon(IconName::ChevronDown, 14., p.dim)),
            )
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut m, _, _| {
                m = m.min_w(px(220.));
                let all = this.clone();
                m = m.item(
                    menu_row(
                        "All projects",
                        current.is_none().then_some(IconName::Check),
                        false,
                        false,
                    )
                    .on_click(move |_, _, cx| {
                        let _ = all.update(cx, |s, cx| s.set_thread_filter(None, cx));
                    }),
                );
                if !choices.is_empty() {
                    m = m.separator();
                }
                for (h, r, label) in &choices {
                    let pick = Some((h.clone(), r.clone()));
                    let checked = current == pick;
                    let this = this.clone();
                    m = m.item(
                        menu_row(
                            label.clone(),
                            checked.then_some(IconName::Check),
                            false,
                            false,
                        )
                        .on_click(move |_, _, cx| {
                            let pick = pick.clone();
                            let _ = this.update(cx, |s, cx| s.set_thread_filter(pick, cx));
                        }),
                    );
                }
                m
            });

        let layout = self.state.layout.clone();
        let add_host = self
            .thread_filter
            .as_ref()
            .map(|(h, _)| h.clone())
            .or_else(|| {
                self.state
                    .store
                    .read(cx)
                    .active
                    .as_ref()
                    .map(|a| a.host_id.clone())
            });
        let add = row_action(
            "threads-add-project",
            IconName::FolderPlus,
            "Add project… (⌘O)".into(),
            cx,
        )
        .debug_selector(|| "threads-add-project".into())
        .on_click(move |_, _, cx| {
            let host_id = add_host.clone();
            layout.update(cx, |l, cx| {
                l.set_add_project(Some(AddProjectRequest { host_id }), cx)
            });
        });

        let row = |d: Div| d.flex().items_center().gap(px(2.));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(1.))
            .px(px(8.))
            .pt(px(4.))
            .child(row(div()).child(search).child(new_thread))
            .child(
                row(div())
                    .debug_selector(|| "threads-filter-row".into())
                    .child(div().flex_1().min_w_0().child(filter))
                    .child(add),
            )
    }

    /// A thread's card.
    fn thread_card(&self, c: &ThreadCard, cx: &App) -> Stateful<Div> {
        let p = cx.palette().clone();
        let now = now_ms();
        let f = c.facts;
        let bright = f.selected || f.status.is_live();
        let hover = p.hover;
        let age_color = if f.status.wants_attention() {
            p.status_wait
        } else {
            p.dim
        };
        let project = match &c.host_label {
            Some(h) => format!("{} · {h}", c.project),
            None => c.project.clone(),
        };
        let head = div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .child(project_tile(&c.project, 12., cx))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(p.quiet)
                    .child(project),
            )
            .when(f.pinned, |d| d.child(icon(IconName::Pin, 12., p.dim)))
            .child(
                div()
                    .flex_none()
                    .text_color(age_color)
                    .child(ago(f.last, now)),
            );
        let title = div()
            .min_w_0()
            .truncate()
            .text_size(kit::theme::text::BASE)
            .line_height(kit::theme::text::BASE_LINE)
            .when(bright, |d| {
                d.text_color(p.body).font_weight(gpui::FontWeight::MEDIUM)
            })
            .when(!bright, |d| d.text_color(p.quiet))
            .child(c.title.clone());
        let glyph: AnyElement = match f.status {
            ThreadStatus::Working => Spinner::new().xsmall().color(p.quiet).into_any_element(),
            ThreadStatus::NeedsInput => status_dot(DotKind::Wait, 6., cx).into_any_element(),
            ThreadStatus::Failed => status_dot(DotKind::Err, 6., cx).into_any_element(),
            ThreadStatus::Finished => status_dot(DotKind::Ok, 6., cx).into_any_element(),
            ThreadStatus::Offline => status_dot(DotKind::Disc, 6., cx).into_any_element(),
            ThreadStatus::Idle => agent_logo(c.agent.as_deref(), 12., cx).unwrap_or_else(|| {
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(p.ghost)
                    .into_any_element()
            }),
        };
        let sel = c.selector();
        let foot = div()
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(kit::theme::text::SM)
            .text_color(p.dim)
            .when(c.linked, |d| d.child(icon(IconName::GitBranch, 12., p.dim)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .font_family(kit::theme::MONO_FONT)
                    .text_size(kit::theme::text::XS)
                    .child(c.branch.clone()),
            )
            .children(c.pr.map(|n| div().flex_none().text_color(p.quiet).child(format!("#{n}"))))
            .child(
                div()
                    .id(SharedString::from(format!("{sel}:status")))
                    .debug_selector({
                        let s = format!("{sel}:status:{:?}", f.status);
                        move || s
                    })
                    .flex_none()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(crate::views::chrome::tooltip(f.status.label()))
                    .child(glyph),
            );
        let (h, w, pane) = (c.host_id.clone(), c.worktree.clone(), c.pane);
        div()
            .id(SharedString::from(sel.clone()))
            .debug_selector(move || sel)
            .mx(px(8.))
            .px(px(8.))
            .py(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(kit::theme::radius::LG)
            .cursor_pointer()
            .when(f.selected, |d| d.bg(p.muted))
            .when(!f.selected, |d| d.hover(move |s| s.bg(hover)))
            .on_click(move |_, _, cx| {
                if let Some(s) = AppState::try_store(cx) {
                    s.update(cx, |s, cx| s.reveal_pane(&h, Some(&w), pane, cx));
                }
            })
            .child(head)
            .child(title)
            .child(foot)
    }

    /// The "Settled (N)" row: a rule and a chevron; toggles the group.
    fn settled_row(&self, n: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = cx.palette().clone();
        let (hover, quiet) = (p.hover, p.quiet);
        div()
            .id("threads-settled")
            .debug_selector(|| "threads-settled".into())
            .group("threads-settled")
            .mx(px(8.))
            .mt(px(8.))
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(kit::theme::radius::MD)
            .px(px(8.))
            .text_size(kit::theme::text::SM)
            .text_color(p.dim)
            .cursor_pointer()
            .hover(move |s| s.bg(hover).text_color(quiet))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_settled(cx)))
            .child(div().flex_none().child(format!("Settled ({n})")))
            .child(div().flex_1().h(px(1.)).bg(p.border_subtle))
            .child(icon(
                if self.settled_open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                14.,
                p.dim,
            ))
    }

    /// The scrolling list: Pinned, a rule, Active, then Settled.
    fn threads_list(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let g = self.thread_groups(cx);
        let p = cx.palette().clone();
        let mut out: Vec<AnyElement> = Vec::new();
        if g.is_empty() {
            let text = if self.thread_filter.is_some() {
                "No agent threads in this project."
            } else {
                "No agent threads yet. Start one with the new thread button."
            };
            out.push(
                div()
                    .debug_selector(|| "threads-empty".into())
                    .mx(px(8.))
                    .px(px(8.))
                    .py(px(8.))
                    .text_size(kit::theme::text::SM)
                    .line_height(kit::theme::text::SM_LINE)
                    .text_color(p.dim)
                    .child(text)
                    .into_any_element(),
            );
            return out;
        }
        for c in &g.pinned {
            out.push(self.thread_card(c, cx).into_any_element());
        }
        if !g.pinned.is_empty() && !g.active.is_empty() {
            out.push(
                div()
                    .debug_selector(|| "threads-pinned-rule".into())
                    .mx(px(16.))
                    .my(px(6.))
                    .h(px(1.))
                    .bg(p.border_subtle)
                    .into_any_element(),
            );
        }
        for c in &g.active {
            out.push(self.thread_card(c, cx).into_any_element());
        }
        if !g.settled.is_empty() {
            out.push(self.settled_row(g.settled.len(), cx).into_any_element());
            if self.settled_open {
                for c in &g.settled {
                    out.push(self.thread_card(c, cx).into_any_element());
                }
            }
        }
        out
    }

    /// The threads view's body between the top bar and the footer.
    pub(super) fn threads_body(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let list = self.threads_list(cx);
        [
            self.threads_nav(cx).into_any_element(),
            div()
                .id("sidebar-scroll")
                .debug_selector(|| "sidebar-scroll".into())
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .pt(px(8.))
                .pb(px(12.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(list)
                .into_any_element(),
        ]
    }
}
