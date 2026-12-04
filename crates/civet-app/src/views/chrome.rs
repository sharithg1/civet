//! Small chrome shared by the views: chrome.tsx (worktree tabs, panel
//! glyph toggles), AgentLogo.tsx / ClaudeLogo.tsx, the sidebar's
//! `SidebarToggle` / `HostStateDot` / `hostMeta` (used by the title and
//! status bars too), TitleBar.tsx's `RightPanelToggle` and file icons.
//! kit's `chrome` has the rest (icon, icon_button, status_dot, kbd…).

use civet_client::events::HostState;
use civet_transport::TransportKind;
use gpui::prelude::*;
use gpui::{AnyElement, App, Div, Hsla, SharedString, Stateful, div, px, svg};
pub use kit::chrome::{
    DotKind, IconName, WindowDrag, icon, icon_button, kbd, status_dot, tooltip, vsep,
};

use crate::app_state::AppState;
use crate::logic::worktree_view::{Pane, PaneWhat, pane_what, tab_labels};
use crate::models::store::{DiffSide, DiffTarget, HostView, Store, Tab, TabId, ws_key};
use crate::theme::ActivePalette as _;
use kit::theme::hex;

/// Claude's brand colour (ClaudeLogo.tsx `#D97757`).
pub const CLAUDE_ORANGE: u32 = 0xd97757;

/// Agents with a logo; other agents show a status dot instead.
pub fn has_agent_logo(agent: Option<&str>) -> bool {
    matches!(agent, Some("claude" | "codex"))
}

/// `AgentLogo`: Claude's mark in its colour, OpenAI's in the text colour.
pub fn agent_logo(agent: Option<&str>, size: f32, cx: &App) -> Option<AnyElement> {
    let (path, color) = match agent? {
        "claude" => ("icons/claude.svg", hex(CLAUDE_ORANGE)),
        "codex" => ("icons/codex.svg", cx.palette().body),
        _ => return None,
    };
    Some(
        svg()
            .path(path)
            .flex_none()
            .size(px(size))
            .text_color(color)
            .into_any_element(),
    )
}

/// TitleBar.tsx `AgentTabIcon`: the agent's logo with its status as a
/// corner badge (none when idle). `ring` is the tab's background.
pub fn agent_tab_icon(agent: Option<&str>, dot: DotKind, ring: Hsla, cx: &App) -> Div {
    let p = cx.palette();
    let mut el = div()
        .relative()
        .flex_none()
        .size(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .children(agent_logo(agent, 14., cx));
    if dot != DotKind::Idle {
        let badge = status_dot(dot, 6., cx)
            .absolute()
            .right(px(-2.))
            .bottom(px(-2.))
            .border(px(1.5))
            .border_color(ring)
            .size(px(9.));
        let badge = if dot == DotKind::Disc {
            badge.bg(p.background)
        } else {
            badge
        };
        el = el.child(badge);
    }
    el
}

/// One tab as the chrome shows it (chrome.tsx `TabView`).
#[derive(Debug, Clone, PartialEq)]
pub struct TabView {
    /// None for a pane of a worktree not opened yet.
    pub id: Option<TabId>,
    pub label: String,
    pub agent: Option<Pane>,
    /// The focused pane; None for a file tab.
    pub focused: Option<civet_proto::PaneId>,
    /// A file tab's worktree-relative path.
    pub file: Option<String>,
    pub diff: bool,
    pub preview: bool,
    pub pane_count: usize,
    pub what: PaneWhat,
}

fn diff_what(d: &DiffTarget) -> &'static str {
    match d.side {
        DiffSide::Staged => "staged changes",
        DiffSide::Conflicted => "conflict",
        _ => "changes",
    }
}

/// `worktreeTabs` / `useWorktreeTabs`: opened worktrees use their tabs;
/// unopened ones list their live panes (what selecting it will open).
pub fn worktree_tabs(store: &Store, host_id: &str, worktree: &str) -> Vec<TabView> {
    let panes = store.panes.get(host_id);
    let pane = |id| panes.and_then(|m| m.get(&id));
    enum Group<'a> {
        Panes {
            id: Option<TabId>,
            ids: Vec<civet_proto::PaneId>,
            focused: civet_proto::PaneId,
        },
        File(&'a crate::models::store::FileTab),
    }
    let tabs = store
        .workspaces
        .get(&ws_key(host_id, worktree))
        .map(|w| w.tabs.as_slice())
        .unwrap_or(&[]);
    let groups: Vec<Group> = if tabs.is_empty() {
        store
            .panes_of_worktree(host_id, worktree)
            .into_iter()
            .map(|p| Group::Panes {
                id: None,
                ids: vec![p.id],
                focused: p.id,
            })
            .collect()
    } else {
        tabs.iter()
            .map(|t| match t {
                Tab::Panes(t) => Group::Panes {
                    id: Some(t.id),
                    ids: t.root.leaves(),
                    focused: t.focused,
                },
                Tab::File(f) => Group::File(f),
            })
            .collect()
    };
    let pane_lists: Vec<Vec<Option<&Pane>>> = groups
        .iter()
        .filter_map(|g| match g {
            Group::Panes { ids, .. } => Some(ids.iter().map(|id| pane(*id)).collect()),
            Group::File(_) => None,
        })
        .collect();
    let mut labels = tab_labels(&pane_lists).into_iter();
    groups
        .into_iter()
        .map(|g| match g {
            Group::File(f) => {
                let (dir, name) = match f.path.rfind('/') {
                    Some(i) => (&f.path[..i], &f.path[i + 1..]),
                    None => ("", f.path.as_str()),
                };
                let text = [dir, f.diff.as_ref().map_or("", diff_what)]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                TabView {
                    id: Some(f.id),
                    label: name.to_owned(),
                    agent: None,
                    focused: None,
                    file: Some(f.path.clone()),
                    diff: f.diff.is_some(),
                    preview: f.preview,
                    pane_count: 0,
                    what: PaneWhat { text, mono: true },
                }
            }
            Group::Panes { id, ids, focused } => {
                let l = labels
                    .next()
                    .unwrap_or_else(|| crate::logic::worktree_view::TabLabel {
                        label: "Terminal".into(),
                        agent: None,
                    });
                let what = pane_what(l.agent.as_ref().or(pane(focused)));
                TabView {
                    id,
                    label: l.label,
                    agent: l.agent,
                    focused: Some(focused),
                    file: None,
                    diff: false,
                    preview: false,
                    pane_count: ids.len(),
                    what,
                }
            }
        })
        .collect()
}

/// A Lucide icon for a file (FileIcon.tsx's role; by extension).
pub fn file_icon(path: &str) -> IconName {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "h" | "cpp" | "java" | "rb"
        | "swift" | "kt" | "sh" | "css" | "html" => IconName::FileCode,
        "json" | "toml" | "yaml" | "yml" => IconName::FileBraces,
        "md" | "txt" => IconName::FileText,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" => IconName::FileImage,
        _ => IconName::File,
    }
}

/// `hostMeta`: "42 ms", "ssh", "connected", "connecting", "offline"…
pub fn host_meta(h: &HostView) -> String {
    match h.state {
        HostState::Connected => match (h.rtt_ms, h.transport) {
            (Some(ms), _) => format!("{ms} ms"),
            (None, Some(TransportKind::Stream)) => "ssh".into(),
            _ => "connected".into(),
        },
        HostState::Connecting => "connecting".into(),
        HostState::Reconnecting => "reconnecting".into(),
        HostState::Failed => "failed".into(),
        HostState::Disconnected => "offline".into(),
    }
}

/// `HostStateDot`: 6 px; a ring when disconnected.
pub fn host_state_dot(h: &HostView, cx: &App) -> Div {
    let kind = match h.state {
        HostState::Connected => DotKind::Ok,
        HostState::Connecting | HostState::Reconnecting => DotKind::Wait,
        HostState::Failed => DotKind::Err,
        HostState::Disconnected => DotKind::Disc,
    };
    status_dot(kind, 6., cx)
}

/// `SidebarToggle`: ⌥B.
pub fn sidebar_toggle(open: bool, cx: &App) -> Stateful<Div> {
    let label = if open {
        "Hide sidebar (⌥B)"
    } else {
        "Show sidebar (⌥B)"
    };
    icon_button("sidebar-toggle", IconName::PanelLeft, 16., label, cx).on_click(|_, _, cx| {
        if let Some(s) = AppState::try_global(cx).cloned() {
            s.layout.update(cx, |l, cx| l.toggle_sidebar(cx));
        }
    })
}

/// `RightPanelToggle`: ⌥E.
pub fn right_panel_toggle(open: bool, cx: &App) -> Stateful<Div> {
    let label = if open {
        "Hide panel (⌥E)"
    } else {
        "Show panel (⌥E)"
    };
    icon_button("right-panel-toggle", IconName::PanelRight, 16., label, cx).on_click(|_, _, cx| {
        if let Some(s) = AppState::try_global(cx).cloned() {
            s.layout.update(cx, |l, cx| l.toggle_right_panel(cx));
        }
    })
}

/// StatsView.tsx's host stats indicator in the title bar.
// TODO(merge): logic::stats / views::stats (Phase 6) — nothing until then.
pub fn stats_indicator() -> Div {
    div()
}

/// chrome.tsx `ProjectTile`: a project's coloured square (its initial at 14
/// / 16 px).
pub fn project_tile(name: &str, size: f32, cx: &App) -> Div {
    let tile = div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(if size >= 14. { px(5.) } else { px(3.) })
        .bg(hex(crate::logic::worktree_view::tile_rgb(name)))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.palette().background);
    if size >= 14. {
        let initial: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
        tile.text_size(px(if size >= 16. { 10. } else { 9. }))
            .child(initial)
    } else {
        tile
    }
}

/// chrome.tsx `RingGlyph`: a 1.5 px ring in `faint`.
pub fn ring_glyph(size: f32, cx: &App) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .border(px(1.5))
        .border_color(cx.palette().faint)
}

/// Text with the tooltip `title` (HTML `title=`).
pub fn titled(id: impl Into<gpui::ElementId>, title: impl Into<SharedString>) -> Stateful<Div> {
    div().id(id).tooltip(tooltip(title))
}
