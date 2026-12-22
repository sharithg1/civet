//! Small chrome shared by the views: chrome.tsx (worktree tabs, panel
//! glyph toggles), AgentLogo.tsx / ClaudeLogo.tsx, the sidebar's
//! `SidebarToggle` / `HostStateDot` / `hostMeta` (used by the title and
//! status bars too), TitleBar.tsx's `RightPanelToggle` and file icons.
//! The tooltip (tooltip.tsx) and IconButton.tsx are here too: kit's draw
//! gpui-component's dark popover tooltip at the pointer.
//! kit's `chrome` has the rest (icon, status_dot, kbd…).

use civet_client::events::HostState;
use civet_transport::TransportKind;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, AnyView, App, Bounds, Context, Div, ElementId, Hsla, MouseButton, Pixels, Point,
    SharedString, Stateful, TextRun, Window, canvas, div, point, px, size, svg,
};
use gpui_component::Icon;
pub use kit::chrome::{DotKind, IconName, WindowDrag, icon, kbd, vsep};

use crate::app_state::AppState;
use crate::logic::worktree_view::{Pane, PaneWhat, pane_what, tab_labels};
use crate::models::store::{DiffSide, DiffTarget, HostView, Store, Tab, TabId, ws_key};
use crate::theme::ActivePalette as _;
use kit::theme::hex;

/// `StatusDot`: kit's dot, with the dashed ring StatusDot.tsx draws while
/// the host is unreachable (`disc`: `border-dashed`); kit draws it solid.
pub fn status_dot(kind: DotKind, size: f32, cx: &App) -> Div {
    let d = kit::chrome::status_dot(kind, size, cx);
    if kind == DotKind::Disc {
        d.border_dashed()
    } else {
        d
    }
}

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
    /// A browser tab (the WKWebView prototype).
    pub browser: bool,
    /// The live thread's Backend or UI: its pane, on its host.
    pub server: Option<(String, civet_proto::PaneId)>,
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
        Browser(&'a crate::models::store::BrowserTab),
        Server(&'a crate::models::store::ServerTab),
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
                Tab::Browser(b) => Group::Browser(b),
                Tab::Server(s) => Group::Server(s),
            })
            .collect()
    };
    let pane_lists: Vec<Vec<Option<&Pane>>> = groups
        .iter()
        .filter_map(|g| match g {
            Group::Panes { ids, .. } => Some(ids.iter().map(|id| pane(*id)).collect()),
            Group::File(_) | Group::Browser(_) | Group::Server(_) => None,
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
                    browser: false,
                    server: None,
                    pane_count: 0,
                    what: PaneWhat { text, mono: true },
                }
            }
            Group::Browser(b) => TabView {
                id: Some(b.id),
                label: b.label(),
                agent: None,
                focused: None,
                file: None,
                diff: false,
                preview: false,
                browser: true,
                server: None,
                pane_count: 0,
                what: PaneWhat {
                    text: b.current_url().to_owned(),
                    mono: true,
                },
            },
            Group::Server(s) => TabView {
                id: Some(s.id),
                label: s.kind.label().to_owned(),
                agent: None,
                focused: None,
                file: None,
                diff: false,
                preview: false,
                browser: false,
                server: Some((s.host_id.clone(), s.pane)),
                pane_count: 0,
                what: PaneWhat {
                    text: "server log".to_owned(),
                    mono: false,
                },
            },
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
                    browser: false,
                    server: None,
                    pane_count: ids.len(),
                    what,
                }
            }
        })
        .collect()
}

/// A Lucide icon for a file (FileIcon.tsx's role; by extension).
pub fn file_icon(path: &str) -> IconName {
    // FilesTab.tsx's `ICONS` table (the tab strip uses `FileIcon` too).
    super::files_tab::file_icon(path)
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

/// `HostStateDot`: 6 px; a dashed ring when disconnected
/// (`border-[1.5px] border-dashed border-dim`; kit's ring is solid).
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
    icon_button_side(
        "sidebar-toggle",
        IconName::PanelLeft,
        16.,
        label,
        TipSide::Bottom,
        cx,
    )
    .on_click(|_, _, cx| {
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
    icon_button_side(
        "right-panel-toggle",
        IconName::PanelRight,
        16.,
        label,
        TipSide::Bottom,
        cx,
    )
    .on_click(|_, _, cx| {
        if let Some(s) = AppState::try_global(cx).cloned() {
            s.layout.update(cx, |l, cx| l.toggle_right_panel(cx));
        }
    })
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

/// button.tsx `size="default"`: `h-9` (36 px), `px-4` (`px-3` beside an
/// icon), 13 px text. gpui-component's medium button is 26 px with 11.4 px
/// text (kit's 13 px rem); give it its icon with [`button_icon`].
pub fn ts_button(
    b: gpui_component::button::Button,
    with_icon: bool,
) -> gpui_component::button::Button {
    b.h(px(36.))
        .px(px(if with_icon { 12. } else { 16. }))
        .text_size(kit::theme::text::SM)
}

/// button.tsx's `[&_svg]:size-4`: a 16 px icon in the button's text colour
/// (a child, not `Button::icon`, which sizes it to the button's 13 px).
pub fn button_icon(name: IconName) -> Icon {
    gpui_component::Sizable::with_size(Icon::new(name), px(16.))
}

/// input.tsx: `h-9 px-3 text-sm`. gpui-component's medium input is 26 px; its large
/// one is 35.75 px with 12 px padding and 13 px text (kit's 13 px rem).
pub fn ts_input(i: gpui_component::input::Input) -> gpui_component::input::Input {
    gpui_component::Sizable::large(i)
}

/// Text with the tooltip `title` (HTML `title=`).
pub fn titled(id: impl Into<gpui::ElementId>, title: impl Into<SharedString>) -> Stateful<Div> {
    div().id(id).tooltip(tooltip(title))
}

// ── Tooltips (ui/tooltip.tsx) ────────────────────────────────────────────

/// What `.tooltip(…)` takes.
pub type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView>;

/// main.tsx's `TooltipProvider delayDuration={400}`.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(400);
/// IconButton.tsx `sideOffset={4}` plus the arrow's 10 px box, which Radix
/// adds to the offset: the bubble's edge is 14 px from the trigger.
const TIP_GAP: f32 = 14.;
/// The visible part of the arrow (a 10 px square turned 45°, mostly under
/// the bubble): 10 px wide, 5 px tall.
const ARROW_W: f32 = 10.;
const ARROW_H: f32 = 5.;
/// `px-3 py-1.5`, `text-xs` (12 / 18 px).
const TIP_PAD_X: f32 = 12.;
const TIP_PAD_Y: f32 = 6.;
const TIP_LINE: f32 = 18.;
/// A pointer-anchored tooltip (no trigger bounds, HTML `title=`) sits
/// below the cursor, as the native one does.
const POINTER_DY: f32 = 18.;
/// HTML `title=` in the old (WebView) app: macOS shows the native tooltip
/// only once the pointer has rested on the element for about a second, so
/// passing over rows and labels shows nothing. GPUI opens a tooltip 500 ms
/// after the pointer enters, moving or not, so ours then waits until the
/// pointer has been still this long.
pub const TITLE_REST: Duration = Duration::from_millis(700);
/// How often a `title=` tooltip that is still waiting for the pointer to
/// rest looks at it again.
const REST_POLL: Duration = Duration::from_millis(100);

/// Which side of the trigger the bubble is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipSide {
    Top,
    Bottom,
}

/// Where a tooltip goes, in window coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TipPlacement {
    pub bubble: Bounds<Pixels>,
    pub side: TipSide,
    /// The arrow's centre x; None for a pointer-anchored tooltip.
    pub arrow_x: Option<Pixels>,
}

/// Radix's placement for `TooltipContent`: on the `side` asked for (above
/// by default), centred on the trigger; flipped to the other side when it
/// doesn't fit; shifted sideways to stay in the window, the arrow staying
/// on the trigger's centre.
pub fn place_tooltip(
    anchor: Bounds<Pixels>,
    side: TipSide,
    bubble: gpui::Size<Pixels>,
    viewport: gpui::Size<Pixels>,
) -> TipPlacement {
    let gap = px(TIP_GAP);
    let above = anchor.top() - gap - bubble.height;
    let below = anchor.bottom() + gap;
    let fits_above = above >= px(0.);
    let fits_below = below + bubble.height <= viewport.height;
    let side = match side {
        TipSide::Top if !fits_above && fits_below => TipSide::Bottom,
        TipSide::Bottom if !fits_below && fits_above => TipSide::Top,
        s => s,
    };
    let y = match side {
        TipSide::Top => above,
        TipSide::Bottom => below,
    };
    let centre = anchor.center().x;
    let max_x = (viewport.width - bubble.width).max(px(0.));
    let x = (centre - bubble.width / 2.).clamp(px(0.), max_x);
    let inset = kit::theme::radius::MD + px(ARROW_W / 2.);
    let arrow_x = if bubble.width > inset * 2. {
        centre.clamp(x + inset, x + bubble.width - inset)
    } else {
        x + bubble.width / 2.
    };
    TipPlacement {
        bubble: Bounds::new(point(x, y), bubble),
        side,
        arrow_x: Some(arrow_x),
    }
}

/// A tooltip without its trigger's bounds: below the pointer, kept in the
/// window, no arrow.
pub fn place_at_pointer(
    pointer: Point<Pixels>,
    bubble: gpui::Size<Pixels>,
    viewport: gpui::Size<Pixels>,
) -> TipPlacement {
    let max_x = (viewport.width - bubble.width).max(px(0.));
    let x = (pointer.x - px(TIP_PAD_X)).clamp(px(0.), max_x);
    let below = pointer.y + px(POINTER_DY);
    let (side, y) = if below + bubble.height <= viewport.height {
        (TipSide::Bottom, below)
    } else {
        (
            TipSide::Top,
            (pointer.y - px(4.) - bubble.height).max(px(0.)),
        )
    };
    TipPlacement {
        bubble: Bounds::new(point(x, y), bubble),
        side,
        arrow_x: None,
    }
}

/// The trigger's last painted bounds.
type Anchor = Rc<Cell<Option<Bounds<Pixels>>>>;

/// The bubble: `bg-foreground text-background rounded-md px-3 py-1.5
/// text-xs`, with its arrow.
struct TooltipView {
    text: SharedString,
    anchor: Option<(Anchor, TipSide)>,
    /// The pointer when the tooltip opened: GPUI paints a tooltip's root
    /// one pixel right of and below it.
    pointer: Point<Pixels>,
    /// A pointer tooltip (`title=`) waiting for the pointer to rest
    /// ([`TITLE_REST`]); None once it shows, and for `.tip()`.
    rest: Option<Rest>,
    /// Where a pointer tooltip's bubble goes: below the pointer where it
    /// came to rest.
    shown_at: Point<Pixels>,
}

/// Where the pointer was last seen, since when, and whether a re-check is
/// already scheduled.
struct Rest {
    at: Point<Pixels>,
    since: Instant,
    polling: bool,
}

impl TooltipView {
    fn bubble_size(&self, window: &Window) -> gpui::Size<Pixels> {
        let font = gpui::font(crate::theme::UI_FONT);
        let ts = window.text_system();
        let mut width = px(0.);
        let mut lines = 0usize;
        for line in self.text.split('\n') {
            lines += 1;
            if line.is_empty() {
                continue;
            }
            let run = TextRun {
                len: line.len(),
                font: font.clone(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = ts.shape_line(
                SharedString::from(line.to_owned()),
                kit::theme::text::XS,
                &[run],
                None,
            );
            width = width.max(shaped.width);
        }
        // A pixel of slack so the text never wraps on rounding.
        size(
            (width + px(TIP_PAD_X * 2. + 1.)).ceil(),
            px(TIP_LINE * lines as f32 + TIP_PAD_Y * 2.),
        )
    }
}

impl TooltipView {
    /// Whether a pointer tooltip may show yet: the pointer hasn't moved
    /// for [`TITLE_REST`]. Until then the view draws nothing and looks
    /// again shortly; GPUI still hides it when the pointer leaves.
    fn rested(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(rest) = self.rest.as_mut() else {
            return true;
        };
        let now = cx.background_executor().now();
        let at = window.mouse_position();
        if at != rest.at {
            rest.at = at;
            rest.since = now;
        }
        let waited = now.saturating_duration_since(rest.since);
        if waited >= TITLE_REST {
            self.shown_at = at;
            self.rest = None;
            return true;
        }
        if !rest.polling {
            rest.polling = true;
            let wait = (TITLE_REST - waited).min(REST_POLL);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |v, cx| {
                    if let Some(r) = v.rest.as_mut() {
                        r.polling = false;
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        false
    }
}

impl Render for TooltipView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.rested(window, cx) {
            return div().size_0().into_any_element();
        }
        let p = cx.palette();
        let (bg, fg) = (p.body, p.background);
        let bubble = self.bubble_size(window);
        let viewport = window.viewport_size();
        let anchor = self
            .anchor
            .as_ref()
            .and_then(|(a, side)| Some((a.get()?, *side)));
        let place = match anchor {
            Some((anchor, side)) => place_tooltip(anchor, side, bubble, viewport),
            None => place_at_pointer(self.shown_at, bubble, viewport),
        };
        let origin = self.pointer + point(px(1.), px(1.));
        let b = place.bubble;
        let arrow = place.arrow_x.map(|ax| {
            // Half-pixel rows: a clean 45° edge at 2×.
            let rows = (ARROW_H * 2.) as usize;
            let tri = div()
                .absolute()
                .left(ax - b.origin.x - px(ARROW_W / 2.))
                .w(px(ARROW_W))
                .h(px(ARROW_H))
                .flex()
                .items_center();
            let tri = match place.side {
                TipSide::Bottom => tri.top(px(-ARROW_H)).flex_col(),
                TipSide::Top => tri.bottom(px(-ARROW_H)).flex_col_reverse(),
            };
            tri.children((0..rows).map(|i| {
                let w = ((i + 1) as f32).clamp(2., ARROW_W);
                div().flex_none().h(px(0.5)).w(px(w)).bg(bg)
            }))
        });
        let lines: Vec<_> = self
            .text
            .split('\n')
            .map(|l| {
                div()
                    .whitespace_nowrap()
                    .child(SharedString::from(l.to_owned()))
            })
            .collect();
        div()
            .size_0()
            .child(
                div()
                    .debug_selector(|| "tooltip".into())
                    .absolute()
                    .left(b.origin.x - origin.x)
                    .top(b.origin.y - origin.y)
                    .w(b.size.width)
                    .h(b.size.height)
                    .px(px(TIP_PAD_X))
                    .py(px(TIP_PAD_Y))
                    .rounded(kit::theme::radius::MD)
                    .bg(bg)
                    .text_color(fg)
                    .font_family(crate::theme::UI_FONT)
                    .text_size(kit::theme::text::XS)
                    .line_height(px(TIP_LINE))
                    .font_weight(gpui::FontWeight::NORMAL)
                    .children(lines)
                    .children(arrow),
            )
            .into_any_element()
    }
}

fn tooltip_with(text: SharedString, anchor: Option<(Anchor, TipSide)>) -> TooltipBuilder {
    Box::new(move |window, cx| {
        let pointer = window.mouse_position();
        let view = TooltipView {
            text: text.clone(),
            // `.tip()` (tooltip.tsx) opens on its own delay; only the
            // `title=` ones wait for the pointer to rest.
            rest: anchor.is_none().then(|| Rest {
                at: pointer,
                since: cx.background_executor().now(),
                polling: false,
            }),
            anchor: anchor.clone(),
            pointer,
            shown_at: pointer,
        };
        cx.new(|_| view).into()
    })
}

/// A tooltip builder for `.tooltip(…)`: tooltip.tsx's light bubble, below
/// the pointer, as the native tooltip of an HTML `title=` is (a builder
/// can't know its trigger's bounds), and like it only once the pointer
/// rests on the element ([`TITLE_REST`]). Use [`TooltipExt::tip`] for the TS's
/// `Tooltip` / `IconButton` tooltips, centred on the trigger with an arrow.
pub fn tooltip(text: impl Into<SharedString>) -> TooltipBuilder {
    tooltip_with(text.into(), None)
}

/// `.tip(text)`: tooltip.tsx's `Tooltip` around a trigger: after 400 ms a
/// light bubble with an arrow, centred above the element (below when
/// there's no room above). `.tip_side(text, TipSide::Bottom)` for the TS's
/// `side="bottom"`.
pub trait TooltipExt: Sized {
    fn tip_side(self, text: impl Into<SharedString>, side: TipSide) -> Self;

    fn tip(self, text: impl Into<SharedString>) -> Self {
        self.tip_side(text, TipSide::Top)
    }
}

impl TooltipExt for Stateful<Div> {
    fn tip_side(self, text: impl Into<SharedString>, side: TipSide) -> Self {
        let anchor: Anchor = Rc::new(Cell::new(None));
        let a = anchor.clone();
        // An absolute, unpainted child that records the trigger's bounds
        // each frame; it takes no part in the trigger's layout.
        let probe = canvas(move |bounds, _, _| a.set(Some(bounds)), |_, _, _, _| {})
            .absolute()
            .top_0()
            .left_0()
            .size_full();
        self.child(probe)
            .tooltip(tooltip_with(text.into(), Some((anchor, side))))
            .tooltip_show_delay(TOOLTIP_DELAY)
    }
}

/// IconButton.tsx: a 24 px ghost button with an icon (16 px, or 14 px for
/// `size-3.5` icons) and its tooltip. Muted, brighter on hover. Its
/// mouse-down doesn't reach a title row's window drag.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    icon_size: f32,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    icon_button_side(id, name, icon_size, label, TipSide::Top, cx)
}

/// [`icon_button`] with its tooltip's `side`.
pub fn icon_button_side(
    id: impl Into<ElementId>,
    name: IconName,
    icon_size: f32,
    label: impl Into<SharedString>,
    side: TipSide,
    cx: &App,
) -> Stateful<Div> {
    let p = cx.palette();
    icon_button_styled(
        id,
        name,
        icon_size,
        label,
        side,
        (p.quiet, p.body, None),
        cx,
    )
}

/// [`icon_button`] for a toggle: while `on`, `on_color` on a highlighted
/// background, hover included (`bg-hover text-<on> hover:text-<on>`).
pub fn icon_toggle_button(
    id: impl Into<ElementId>,
    name: IconName,
    icon_size: f32,
    label: impl Into<SharedString>,
    on: bool,
    on_color: Hsla,
    cx: &App,
) -> Stateful<Div> {
    let p = cx.palette();
    if on {
        icon_button_styled(
            id,
            name,
            icon_size,
            label,
            TipSide::Top,
            (on_color, on_color, Some(p.hover)),
            cx,
        )
    } else {
        icon_button(id, name, icon_size, label, cx)
    }
}

/// The icon button with `(fg, hover_fg, bg)`.
fn icon_button_styled(
    id: impl Into<ElementId>,
    name: IconName,
    icon_size: f32,
    label: impl Into<SharedString>,
    side: TipSide,
    (fg, hover_fg, bg): (Hsla, Hsla, Option<Hsla>),
    cx: &App,
) -> Stateful<Div> {
    let hover_bg = cx.palette().hover_strong;
    div()
        .id(id)
        .flex_none()
        .size(px(24.))
        .rounded(kit::theme::radius::MD)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(fg)
        .when_some(bg, |d, bg| d.bg(bg))
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(Icon::new(name).size(px(icon_size)))
        .tip_side(label, side)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    const VIEW: gpui::Size<Pixels> = gpui::Size {
        width: px(1400.),
        height: px(900.),
    };

    #[test]
    fn a_tooltip_sits_centred_above_its_trigger() {
        let p = place_tooltip(
            b(500., 400., 24., 24.),
            TipSide::Top,
            size(px(100.), px(30.)),
            VIEW,
        );
        assert_eq!(p.side, TipSide::Top);
        // 14 px from the trigger (sideOffset 4 + the arrow's box), centred.
        assert_eq!(p.bubble, b(462., 356., 100., 30.));
        assert_eq!(p.arrow_x, Some(px(512.)));
    }

    #[test]
    fn a_tooltip_without_room_above_flips_below() {
        // The title bar's "Next worktree": 06-tooltip.png.
        let p = place_tooltip(
            b(228., 8., 24., 24.),
            TipSide::Top,
            size(px(120.), px(30.)),
            VIEW,
        );
        assert_eq!(p.side, TipSide::Bottom);
        assert_eq!(p.bubble.origin, point(px(180.), px(46.)));
        // And `side="bottom"` near the window's bottom flips above.
        let p = place_tooltip(
            b(500., 870., 24., 24.),
            TipSide::Bottom,
            size(px(100.), px(30.)),
            VIEW,
        );
        assert_eq!(p.side, TipSide::Top);
    }

    #[test]
    fn a_tooltip_stays_in_the_window_and_its_arrow_on_the_trigger() {
        // The right panel toggle at the window's right edge.
        let p = place_tooltip(
            b(1370., 8., 24., 24.),
            TipSide::Bottom,
            size(px(110.), px(30.)),
            VIEW,
        );
        assert_eq!(p.bubble.origin.x, px(1290.));
        assert_eq!(p.arrow_x, Some(px(1382.)));
        // At the left edge; the arrow stays clear of the rounded corner.
        let p = place_tooltip(
            b(0., 400., 10., 24.),
            TipSide::Top,
            size(px(110.), px(30.)),
            VIEW,
        );
        assert_eq!(p.bubble.origin.x, px(0.));
        assert_eq!(p.arrow_x, Some(kit::theme::radius::MD + px(ARROW_W / 2.)));
    }

    #[test]
    fn a_title_tooltip_sits_below_the_pointer() {
        let p = place_at_pointer(point(px(300.), px(200.)), size(px(100.), px(30.)), VIEW);
        assert_eq!(p.bubble.origin, point(px(288.), px(218.)));
        assert_eq!(p.arrow_x, None);
        // Above it at the window's bottom, inside at its right.
        let p = place_at_pointer(point(px(1390.), px(890.)), size(px(100.), px(30.)), VIEW);
        assert_eq!(p.bubble.origin, point(px(1300.), px(856.)));
    }

    #[gpui::test]
    fn only_a_disconnected_host_dot_is_dashed(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx);
            let host = |state| HostView {
                host_id: "h".into(),
                label: "h".into(),
                state,
                transport: None,
                daemon_version: None,
                instance_id: None,
                upgrade: None,
                rtt_ms: None,
                message: None,
                bootstrap: None,
                error_code: None,
            };
            let style = |state| host_state_dot(&host(state), cx).style().border_style;
            assert_eq!(
                style(HostState::Disconnected),
                Some(gpui::BorderStyle::Dashed)
            );
            assert_ne!(style(HostState::Failed), Some(gpui::BorderStyle::Dashed));
            assert_ne!(style(HostState::Connected), Some(gpui::BorderStyle::Dashed));
        });
    }

    #[test]
    fn a_ts_button_is_button_tsx_s_default_size() {
        use gpui::{DefiniteLength, Length};
        let mut b = ts_button(gpui_component::button::Button::new("b"), true);
        let s = b.style();
        // h-9 at the TS's 16 px rem, not gpui-component's 26 px.
        assert_eq!(
            s.size.height,
            Some(Length::Definite(DefiniteLength::Absolute(
                gpui::AbsoluteLength::Pixels(px(36.))
            )))
        );
        assert_eq!(s.text.font_size, Some(kit::theme::text::SM.into()));
    }
}
