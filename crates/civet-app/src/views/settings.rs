//! SettingsView.tsx: Settings (linked from the sidebar / ⌘,), laid out like
//! Cursor's: a full-height nav column (Back, search, pages with icons)
//! beside a centred column of titled cards whose rows carry a label, a
//! description and a right-aligned control (dropdown, switch or field).
//! Covers the workspace (which stays mounted, so panes stay attached) until
//! Back / Esc.
//!
//! - General: every pref of the TS `SECTIONS`, wired to
//!   [`crate::models::prefs::Prefs`] (changes apply live: the store pushes
//!   `prediction` to the client, the stats and usage models follow their
//!   switches), with search (⌘F), "Changes save automatically" / "Saved"
//!   and "Reset to defaults".
//! - Hosts: each host's state, transport and daemon, with Reconnect /
//!   Restart daemon… / Add project… / Disconnect, and Connect a host….
//! - Projects: each project with its saved on-create steps, Worktree
//!   setup… ([`WorktreeTemplateEditor`]) and Stop tracking….
//! - Keyboard: the shortcut list.
//!
//! Esc closes, also from the search field unless it has text (then the
//! field keeps the key), as in the source.

use std::time::Duration;

use civet_client::events::HostState;
use civet_transport::TransportKind;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla, MouseButton,
    SharedString, Subscription, Task, Window, div, px,
};
use gpui_component::button::Button;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

use super::chrome::{IconName, WindowDrag, host_meta, host_state_dot, icon, titled, tooltip};
use super::servers_editor::ServersEditor;
use super::worktree_template_editor::WorktreeTemplateEditor;
use crate::actions::{Dismiss, FocusSettingsSearch};
use crate::app_state::AppState;
use crate::logic::worktree_view::tile_hue;
use crate::models::layout::{AddProjectRequest, SettingsPage};
use crate::models::prefs::{Prediction, PrefValues, SidebarTabs, StepKind, WorktreeLabel};
use crate::models::store::{is_folder_repo, wt_key};
use crate::models::templates::has_worktree_templates;
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// How long "Saved" shows after a change.
const SAVED_FOR: Duration = Duration::from_millis(1600);

/// The settings view's key context.
pub const SETTINGS: &str = "Settings";

/// A pref row's control.
#[derive(Clone, Copy)]
enum Control {
    /// Choices (value, label): a menu.
    Choice(
        &'static [(&'static str, &'static str)],
        fn(&PrefValues) -> &'static str,
        fn(&mut PrefValues, &str),
    ),
    Switch(fn(&PrefValues) -> bool, fn(&mut PrefValues, bool)),
    /// The colour theme: a menu of `kit::theme::THEMES`.
    Theme,
    /// A text field (its placeholder).
    Input(
        &'static str,
        fn(&PrefValues) -> &str,
        fn(&mut PrefValues, String),
    ),
}

#[derive(Clone, Copy)]
struct Row {
    id: &'static str,
    label: &'static str,
    desc: Option<&'static str>,
    control: Control,
}

struct Section {
    title: &'static str,
    rows: &'static [Row],
}

const WORKTREE_LABEL: &[(&str, &str)] = &[("task", "Task title"), ("branch", "Branch")];
const SIDEBAR_TABS: &[(&str, &str)] = &[
    ("selected", "Selected worktree"),
    ("all", "Every worktree"),
    ("none", "Nowhere"),
];
const RECENT: &[(&str, &str)] = &[("3", "3"), ("5", "5"), ("8", "8"), ("10", "10")];
const PREDICTION: &[(&str, &str)] = &[("auto", "Auto"), ("off", "Off")];

fn recent_str(n: u32) -> &'static str {
    match n {
        3 => "3",
        8 => "8",
        10 => "10",
        _ => "5",
    }
}

const SECTIONS: [Section; 6] = [
    Section {
        title: "Appearance",
        rows: &[Row {
            id: "theme",
            label: "Color theme",
            desc: Some(
                "Dark and light themes, as in VS Code, for the whole window and the code in it. ⇧⌘T previews them as you move through the list.",
            ),
            control: Control::Theme,
        }],
    },
    Section {
        title: "Sidebar and switching",
        rows: &[
            Row {
                id: "worktreeLabel",
                label: "Worktree names",
                desc: Some(
                    "Task title is the agent's terminal title. The other one is shown as secondary text on the selected worktree.",
                ),
                control: Control::Choice(
                    WORKTREE_LABEL,
                    |p| match p.worktree_label {
                        WorktreeLabel::Task => "task",
                        WorktreeLabel::Branch => "branch",
                    },
                    |p, v| {
                        p.worktree_label = if v == "branch" {
                            WorktreeLabel::Branch
                        } else {
                            WorktreeLabel::Task
                        }
                    },
                ),
            },
            Row {
                id: "sidebarTabs",
                label: "Show tabs under",
                desc: None,
                control: Control::Choice(
                    SIDEBAR_TABS,
                    |p| match p.sidebar_tabs {
                        SidebarTabs::Selected => "selected",
                        SidebarTabs::All => "all",
                        SidebarTabs::None => "none",
                    },
                    |p, v| {
                        p.sidebar_tabs = match v {
                            "all" => SidebarTabs::All,
                            "none" => SidebarTabs::None,
                            _ => SidebarTabs::Selected,
                        }
                    },
                ),
            },
            Row {
                id: "recentCount",
                label: "Recent worktrees in switcher",
                desc: None,
                control: Control::Choice(
                    RECENT,
                    |p| recent_str(p.recent_count),
                    |p, v| p.recent_count = v.parse().unwrap_or(5),
                ),
            },
        ],
    },
    Section {
        title: "Sessions",
        rows: &[
            Row {
                id: "agentCommand",
                label: "Claude command",
                desc: Some(
                    "Used for new Claude tabs (⌥C) and as the on-create step for projects that don't save their own.",
                ),
                control: Control::Input("claude", |p| &p.agent_command, |p, v| p.agent_command = v),
            },
            Row {
                id: "codexCommand",
                label: "Codex command",
                desc: Some("Used for new Codex tabs (⌥X) and Codex on-create steps."),
                control: Control::Input("codex", |p| &p.codex_command, |p, v| p.codex_command = v),
            },
            Row {
                id: "confirmCloseRunning",
                label: "Confirm before closing a running agent",
                desc: None,
                control: Control::Switch(
                    |p| p.confirm_close_running,
                    |p, v| p.confirm_close_running = v,
                ),
            },
        ],
    },
    Section {
        title: "Host stats",
        rows: &[
            Row {
                id: "showHostStats",
                label: "Show host stats in the title bar",
                desc: Some(
                    "CPU and memory of the selected worktree's host; click it for the full stats view. Off also stops asking the host for them.",
                ),
                control: Control::Switch(|p| p.show_host_stats, |p, v| p.show_host_stats = v),
            },
            Row {
                id: "hostStatsSparkline",
                label: "CPU graph in the title bar",
                desc: Some("The last minute of CPU use next to the numbers."),
                control: Control::Switch(
                    |p| p.host_stats_sparkline,
                    |p, v| p.host_stats_sparkline = v,
                ),
            },
            Row {
                id: "sidebarSpend",
                label: "Agent spend in the sidebar",
                desc: Some(
                    "Each worktree's Claude Code and Codex spend over the last 30 days, estimated from the agents' logs at list prices. The stats view has the details.",
                ),
                control: Control::Switch(|p| p.sidebar_spend, |p, v| p.sidebar_spend = v),
            },
        ],
    },
    Section {
        title: "Terminal",
        rows: &[Row {
            id: "prediction",
            label: "Local echo prediction",
            desc: Some(
                "Auto shows what you type right away (underlined until the host confirms it) on connections slower than ~30 ms, like mosh. Off always waits for the host to echo.",
            ),
            control: Control::Choice(
                PREDICTION,
                |p| match p.prediction {
                    Prediction::Auto => "auto",
                    Prediction::Off => "off",
                },
                |p, v| {
                    p.prediction = if v == "off" {
                        Prediction::Off
                    } else {
                        Prediction::Auto
                    }
                },
            ),
        }],
    },
    Section {
        title: "Experimental",
        rows: &[Row {
            id: "threadsSidebar",
            label: "Experimental: threads view",
            desc: Some(
                "The sidebar lists every agent session across projects, those that need you and those working first, with quiet ones under Settled. Off shows projects and worktrees.",
            ),
            control: Control::Switch(|p| p.threads_sidebar, |p, v| p.threads_sidebar = v),
        }],
    },
];

/// On the Keyboard page with the threads view on.
const SERVERS_KEY: (&str, &str) = ("⌥R", "Run this thread's servers, or show them");

/// The Keyboard page (`KEYS`).
pub const KEYS: [(&str, &str); 18] = [
    ("⌘K", "Switch worktree"),
    (
        "⇧⌘B",
        "Send prompt to agents (⌘-click worktrees to pick several)",
    ),
    ("⌥`", "Previous worktree"),
    ("⌥↑ / ⌥↓", "Previous / next worktree"),
    ("⌥1 … ⌥9", "Go to tab"),
    ("⌥C", "New Claude tab"),
    ("⌥X", "New Codex tab"),
    ("⌥T / ⌘T", "New terminal tab"),
    ("⌘D / ⇧⌘D", "Split right / down"),
    ("⌘W", "Close focused pane"),
    ("⌥N", "New worktree"),
    ("⌥B", "Toggle sidebar"),
    ("⌥E", "Toggle right panel"),
    ("⌘,", "Settings"),
    ("⇧⌘T", "Color theme"),
    ("⌘C / ⌘A", "Copy selection / select all in a terminal"),
    ("⇧⌘O", "New browser tab"),
    (
        "⌘L / ⌘R / ⌘[ / ⌘]",
        "Browser tab: URL bar / reload / back / forward",
    ),
];

const HOSTS_TITLE: &str = "Machines running civetd. Closing Civet detaches; sessions keep running";
const PROJECTS_TITLE: &str =
    "Repositories and folders on each host, their saved on-create steps and worktree setup";
const KEYBOARD_TITLE: &str = "Shortcuts work everywhere, including inside terminals";

/// `oklch(0.76 0.09 hue)` in sRGB: a project tile's colour.
pub fn tile_color(hue: u32) -> Hsla {
    let (l, c, h) = (0.76_f32, 0.09_f32, (hue as f32).to_radians());
    let (a, b) = (c * h.cos(), c * h.sin());
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_.powi(3), m_.powi(3), s_.powi(3));
    let lin = [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ];
    let enc = |x: f32| {
        let x = x.clamp(0., 1.);
        if x <= 0.003_130_8 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        }
    };
    gpui::Rgba {
        r: enc(lin[0]),
        g: enc(lin[1]),
        b: enc(lin[2]),
        a: 1.,
    }
    .into()
}

/// chrome.tsx `ProjectTile` at 16 px: the initial on the project's colour.
fn project_tile(name: &str) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .size(px(16.))
        .items_center()
        .justify_center()
        .rounded(px(2.))
        .bg(tile_color(tile_hue(name)))
        .text_size(px(10.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(kit::theme::hex(0x151616))
        .child(
            name.chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default(),
        )
        .into_any_element()
}

/// `btn`: a small outlined button.
fn settings_button(
    id: impl Into<SharedString>,
    label: &'static str,
    disabled: bool,
    p: &Palette,
) -> gpui::Stateful<gpui::Div> {
    let (hover, body) = (p.hover, p.body);
    let id: SharedString = id.into();
    let selector = id.to_string();
    div()
        .id(gpui::ElementId::Name(id))
        .debug_selector(move || selector)
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .px(px(10.))
        .rounded(radius::MD)
        .border_1()
        .border_color(p.border)
        .text_size(text::SM)
        .line_height(text::SM_LINE)
        .text_color(p.soft)
        .when(disabled, |d| d.opacity(0.5))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(body))
        })
        .child(label)
}

/// A choice's trigger (`SelectTrigger`: gap-1 px-2, a faint border, no
/// fill, the value in text-sm, a 14 px chevron at 50 %). 36 px tall: the
/// TS asks for `h-7`, but select.tsx's `data-[size=default]:h-9` wins.
pub(crate) fn select_trigger(id: SharedString, label: String, p: &Palette) -> Button {
    Button::new(id)
        .outline()
        .h(px(36.))
        .px(px(8.))
        .rounded(radius::MD)
        .border_color(p.border)
        .bg(gpui::transparent_black())
        .text_color(p.body)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(text::SM)
                .line_height(text::SM_LINE)
                .font_weight(FontWeight::NORMAL)
                .child(label)
                .child(icon(IconName::ChevronDown, 14., p.quiet.opacity(0.5))),
        )
}

/// The settings switch: green when on (`bg-status-ok`), `bg-input` when
/// off, a white 16 px thumb (32 × 18.4, as switch.tsx's size wins).
pub fn pref_switch(id: SharedString, checked: bool, p: &Palette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w(px(32.))
        .h(px(18.4))
        .rounded_full()
        .border_1()
        .border_color(gpui::transparent_black())
        .pl(px(if checked { 17. } else { 1. }))
        .cursor_pointer()
        .bg(if checked { p.status_ok } else { p.input })
        .child(
            div()
                .flex_none()
                .size(px(16.))
                .rounded_full()
                .bg(gpui::white()),
        )
}

fn host_state_str(s: HostState) -> &'static str {
    match s {
        HostState::Connecting => "connecting",
        HostState::Connected => "connected",
        HostState::Reconnecting => "reconnecting",
        HostState::Disconnected => "disconnected",
        HostState::Failed => "failed",
    }
}

fn step_kind_str(k: StepKind) -> &'static str {
    match k {
        StepKind::Agent => "agent",
        StepKind::Codex => "codex",
        StepKind::Terminal => "terminal",
    }
}

/// The Settings view.
pub struct SettingsView {
    focus: FocusHandle,
    search: Entity<InputState>,
    /// The text fields of General, by pref id.
    inputs: Vec<(&'static str, Entity<InputState>)>,
    saved: bool,
    saved_timer: Option<Task<()>>,
    /// The project whose Worktree setup is open (`host:repo`), its editor.
    setup: Option<(String, Entity<WorktreeTemplateEditor>)>,
    /// The project whose servers are open (`host:repo`), their editor.
    servers: Option<(String, Entity<ServersEditor>)>,
    drag: WindowDrag,
    nav_drag: WindowDrag,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for SettingsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsView")
            .field("saved", &self.saved)
            .finish_non_exhaustive()
    }
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search Settings"));
        let mut subs = vec![
            cx.subscribe(&search, |this, search, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    if !search.read(cx).value().is_empty() {
                        this.set_page(SettingsPage::General, cx);
                    }
                    cx.notify();
                }
            }),
            cx.observe(&state.layout, |_, _, cx| cx.notify()),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.templates, |_, _, cx| cx.notify()),
            // Reset (or another window) changed a text pref: show it.
            cx.observe_in(&state.prefs, window, |this, prefs, window, cx| {
                let values = prefs.read(cx).get().clone();
                for (id, input) in &this.inputs {
                    if let Some(Row {
                        control: Control::Input(_, get, _),
                        ..
                    }) = Self::row(id)
                    {
                        let want = get(&values).to_owned();
                        if input.read(cx).value().as_ref() != want {
                            input.update(cx, |s, cx| s.set_value(want, window, cx));
                        }
                    }
                }
                cx.notify();
            }),
        ];
        let prefs = state.prefs.read(cx).get().clone();
        let mut inputs = Vec::new();
        for row in SECTIONS.iter().flat_map(|s| s.rows.iter()) {
            if let Control::Input(ph, get, _) = row.control {
                let value = get(&prefs).to_owned();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(ph)
                        .default_value(value)
                });
                let id = row.id;
                subs.push(
                    cx.subscribe(&input, move |this, input, e: &InputEvent, cx| {
                        if matches!(e, InputEvent::Change) {
                            let v = input.read(cx).value().to_string();
                            this.set_text(id, v, cx);
                        }
                    }),
                );
                inputs.push((row.id, input));
            }
        }
        Self {
            focus: cx.focus_handle(),
            search,
            inputs,
            saved: false,
            saved_timer: None,
            setup: None,
            servers: None,
            drag: WindowDrag::new(),
            nav_drag: WindowDrag::new(),
            _subs: subs,
        }
    }

    /// The search field's state.
    pub fn search(&self) -> &Entity<InputState> {
        &self.search
    }

    /// The text field of a pref (tests).
    pub fn input(&self, id: &str) -> Option<&Entity<InputState>> {
        self.inputs.iter().find(|(i, _)| *i == id).map(|(_, e)| e)
    }

    /// The open Worktree setup editor (tests).
    pub fn setup_editor(&self) -> Option<&Entity<WorktreeTemplateEditor>> {
        self.setup.as_ref().map(|(_, e)| e)
    }

    fn page(cx: &App) -> SettingsPage {
        AppState::global(cx)
            .layout
            .read(cx)
            .settings
            .unwrap_or(SettingsPage::General)
    }

    fn set_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        let layout = AppState::global(cx).layout.clone();
        layout.update(cx, |l, cx| l.set_settings(Some(page), cx));
    }

    fn close(cx: &mut App) {
        let layout = AppState::global(cx).layout.clone();
        layout.update(cx, |l, cx| l.set_settings(None, cx));
    }

    /// Esc: close, unless the search field has the focus and text.
    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        let in_search = self.search.focus_handle(cx).contains_focused(window, cx);
        if in_search && !self.search.read(cx).value().is_empty() {
            return;
        }
        Self::close(cx);
    }

    fn on_focus_search(
        &mut self,
        _: &FocusSettingsSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }

    fn row(id: &str) -> Option<Row> {
        SECTIONS
            .iter()
            .flat_map(|s| s.rows.iter())
            .find(|r| r.id == id)
            .copied()
    }

    /// Every pref on the General page (prefs.json field names), in order.
    pub fn pref_ids() -> Vec<&'static str> {
        SECTIONS
            .iter()
            .flat_map(|s| s.rows.iter().map(|r| r.id))
            .collect()
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    /// The labels of the rows the search leaves on the General page.
    pub fn shown_rows(&self, cx: &App) -> Vec<&'static str> {
        let query = self.query(cx);
        SECTIONS
            .iter()
            .flat_map(|s| s.rows.iter().map(move |r| (s.title, r)))
            .filter(|(title, r)| {
                query.is_empty()
                    || format!("{} {} {}", r.label, r.desc.unwrap_or(""), title)
                        .to_lowercase()
                        .contains(&query)
            })
            .map(|(_, r)| r.label)
            .collect()
    }

    fn set_pref(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut PrefValues)) {
        let prefs = AppState::global(cx).prefs.clone();
        prefs.update(cx, |p, cx| p.update(cx, f));
        self.flash_saved(cx);
    }

    /// A switch row clicked: flips pref `id`.
    pub fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(Row {
            control: Control::Switch(get, set),
            ..
        }) = Self::row(id)
        {
            self.set_pref(cx, move |p| {
                let v = get(p);
                set(p, !v)
            });
        }
    }

    /// A choice picked from row `id`'s menu.
    pub fn select(&mut self, id: &str, value: &str, cx: &mut Context<Self>) {
        if let Some(Row {
            control: Control::Theme,
            ..
        }) = Self::row(id)
        {
            if let Some(theme) = kit::theme::find(value) {
                self.set_pref(cx, move |p| p.theme = theme.id.to_owned());
            }
            return;
        }
        if let Some(Row {
            control: Control::Choice(choices, _, set),
            ..
        }) = Self::row(id)
            && choices.iter().any(|(v, _)| *v == value)
        {
            self.set_pref(cx, move |p| set(p, value));
        }
    }

    fn set_text(&mut self, id: &str, value: String, cx: &mut Context<Self>) {
        let Some(Row {
            control: Control::Input(_, get, set),
            ..
        }) = Self::row(id)
        else {
            return;
        };
        if get(AppState::global(cx).prefs.read(cx).get()) == value {
            return;
        }
        self.set_pref(cx, move |p| set(p, value));
    }

    /// "Saved" shows (after a change, for 1.6 s).
    pub fn saved(&self) -> bool {
        self.saved
    }

    fn flash_saved(&mut self, cx: &mut Context<Self>) {
        self.saved = true;
        self.saved_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.saved = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// "Reset to defaults" (keeps saved data and the layout).
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        let prefs = AppState::global(cx).prefs.clone();
        prefs.update(cx, |p, cx| p.reset(cx));
        self.saved = true;
        self.saved_timer = None;
        cx.notify();
    }

    /// Opens or closes a project's Worktree setup.
    pub fn toggle_setup(
        &mut self,
        host_id: &str,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{host_id}:{repo}");
        if self.setup.as_ref().is_some_and(|(k, _)| *k == key) {
            self.setup = None;
        } else {
            let editor = cx.new(|cx| WorktreeTemplateEditor::new(host_id, repo, window, cx));
            self.setup = Some((key, editor));
        }
        cx.notify();
    }

    /// Opens or closes a project's servers (threads view).
    pub fn toggle_servers(
        &mut self,
        host_id: &str,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{host_id}:{repo}");
        if self.servers.as_ref().is_some_and(|(k, _)| *k == key) {
            self.servers = None;
        } else {
            let editor = cx.new(|cx| ServersEditor::new(host_id, repo, window, cx));
            self.servers = Some((key, editor));
        }
        cx.notify();
    }

    /// The open servers editor (tests).
    pub fn servers_editor(&self) -> Option<&Entity<ServersEditor>> {
        self.servers.as_ref().map(|(_, e)| e)
    }

    /// The title bar's "Server settings" names the project to open.
    fn open_asked_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let servers = AppState::global(cx).servers.clone();
        if servers.read(cx).to_edit.is_none() {
            return;
        }
        if let Some((h, r)) = servers.update(cx, |s, _| s.to_edit.take()) {
            self.servers = None;
            self.toggle_servers(&h, &r, window, cx);
        }
    }

    // ── Rendering ───────────────────────────────────────────────────────

    fn render_nav(
        &self,
        page: SettingsPage,
        searching: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        // `focus-within:border-border-strong`.
        let search_focused = self.search.focus_handle(cx).contains_focused(window, cx);
        let nav_item =
            |id: &'static str, icon_name: IconName, label: &'static str, current: bool| {
                let (hover, body) = (p.hover, p.body);
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(radius::MD)
                    .cursor_pointer()
                    .text_size(text::BASE)
                    .line_height(text::BASE_LINE)
                    .when(current, |d| d.bg(p.muted).text_color(p.body))
                    .when(!current, |d| {
                        d.text_color(p.soft)
                            .hover(move |s| s.bg(hover).text_color(body))
                    })
                    .child(icon(icon_name, 16., p.quiet))
                    .child(label)
            };
        let pages = SettingsPage::ALL.map(|pg| {
            let (id, icon_name) = match pg {
                SettingsPage::General => ("settings-nav-general", IconName::Settings),
                SettingsPage::Hosts => ("settings-nav-hosts", IconName::Server),
                SettingsPage::Projects => ("settings-nav-projects", IconName::Folder),
                SettingsPage::Keyboard => ("settings-nav-keyboard", IconName::Keyboard),
            };
            nav_item(id, icon_name, pg.label(), pg == page && !searching).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.search.update(cx, |s, cx| s.set_value("", window, cx));
                    this.set_page(pg, cx);
                },
            ))
        });
        let footer = if page == SettingsPage::Projects && !searching {
            ""
        } else if self.saved {
            "Saved"
        } else {
            "Changes save automatically"
        };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(260.))
            .border_r_1()
            .border_color(p.border)
            .bg(p.sidebar)
            .text_color(p.soft)
            .child(
                self.nav_drag
                    .apply(div().id("settings-nav-top").flex_none().h(px(40.))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .gap(px(1.))
                    .px(px(8.))
                    .child(
                        nav_item("settings-back", IconName::ArrowLeft, "Back", false)
                            .text_color(p.quiet)
                            .tooltip(tooltip("Back (esc)"))
                            .on_click(|_, _, cx| Self::close(cx)),
                    )
                    .child(
                        div()
                            .my(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(30.))
                            .px(px(8.))
                            .rounded(radius::MD)
                            .border_1()
                            .border_color(if search_focused {
                                p.border_strong
                            } else {
                                p.border
                            })
                            .bg(p.field)
                            .child(icon(IconName::Search, 16., p.faint))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.search)
                                        .appearance(false)
                                        .px_0()
                                        .py_0()
                                        .h(px(28.))
                                        .text_size(text::BASE),
                                ),
                            ),
                    )
                    .children(pages),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(48.))
                    .px(px(16.))
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.faint)
                    .child(footer),
            )
            .into_any_element()
    }

    /// `Section` + `Card`: rows inset from the card edge, split by
    /// hairlines that stop at the inset.
    fn section(title: &str, rows: Vec<AnyElement>, p: &Palette) -> gpui::Div {
        let divider = p.body.opacity(0.07);
        let count = rows.len();
        div()
            .mt(px(24.))
            .child(
                div()
                    .mb(px(8.))
                    .px(px(8.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.quiet)
                    .child(title.to_owned()),
            )
            .child(div().rounded(radius::LG).bg(p.card).px(px(12.)).children(
                rows.into_iter().enumerate().map(move |(i, row)| {
                    div()
                        .when(i + 1 < count, |d| d.border_b_1().border_color(divider))
                        .child(row)
                }),
            ))
    }

    fn render_row(&self, row: Row, prefs: &PrefValues, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let id = row.id;
        let control = match row.control {
            Control::Switch(get, _) => {
                pref_switch(SharedString::from(format!("pref-{id}")), get(prefs), &p)
                    .debug_selector(move || format!("pref-{id}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx)))
                    .into_any_element()
            }
            Control::Choice(choices, get, _) => {
                let current = get(prefs);
                let label = choices
                    .iter()
                    .find(|(v, _)| *v == current)
                    .map_or_else(|| current.to_owned(), |(_, l)| (*l).to_owned());
                let this = cx.entity().downgrade();
                select_trigger(SharedString::from(format!("pref-{id}")), label, &p)
                    .dropdown_menu(move |mut menu, _, _| {
                        for &(value, text) in choices {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(text).checked(value == current).on_click(
                                    move |_, _, cx| {
                                        let _ =
                                            this.update(cx, |this, cx| this.select(id, value, cx));
                                    },
                                ),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
            Control::Theme => {
                let current = prefs.theme.clone();
                let label = kit::theme::find(&current)
                    .unwrap_or_else(|| kit::theme::find(kit::theme::DEFAULT_THEME).expect("listed"))
                    .name
                    .to_owned();
                let this = cx.entity().downgrade();
                select_trigger(SharedString::from(format!("pref-{id}")), label, &p)
                    .dropdown_menu(move |mut menu, _, _| {
                        let mut last = None;
                        for theme in kit::theme::THEMES {
                            if last.is_some_and(|a| a != theme.appearance) {
                                menu = menu.separator();
                            }
                            last = Some(theme.appearance);
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(theme.name)
                                    .checked(theme.id == current)
                                    .on_click(move |_, _, cx| {
                                        let _ = this
                                            .update(cx, |this, cx| this.select(id, theme.id, cx));
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
            Control::Input(..) => match self.input(id) {
                Some(input) => div()
                    .flex_none()
                    .w(px(220.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .rounded(radius::MD)
                    .border_1()
                    .border_color(p.border)
                    .px(px(8.))
                    .font_family(MONO_FONT)
                    .text_size(text::SM)
                    .child(
                        Input::new(input)
                            .appearance(false)
                            .px_0()
                            .py_0()
                            .h(px(26.))
                            .text_size(text::SM),
                    )
                    .into_any_element(),
                None => div().into_any_element(),
            },
        };
        div()
            .flex()
            .items_center()
            .gap(px(24.))
            .min_h(px(60.))
            .px(px(4.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(text::SM)
                            .line_height(text::SM_LINE)
                            .text_color(p.body)
                            .child(row.label),
                    )
                    .children(row.desc.map(|desc| {
                        div()
                            .mt(px(2.))
                            .text_size(text::SM)
                            .line_height(text::SM_LINE)
                            .text_color(p.quiet)
                            .child(desc)
                    })),
            )
            .child(control)
            .into_any_element()
    }

    fn render_general(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let prefs = AppState::global(cx).prefs.read(cx).get().clone();
        let p = cx.palette().clone();
        let query = self.query(cx);
        let mut out = Vec::new();
        for section in &SECTIONS {
            let rows: Vec<Row> = section
                .rows
                .iter()
                .copied()
                .filter(|r| {
                    query.is_empty()
                        || format!("{} {} {}", r.label, r.desc.unwrap_or(""), section.title)
                            .to_lowercase()
                            .contains(&query)
                })
                .collect();
            if rows.is_empty() {
                continue;
            }
            let rows = rows
                .into_iter()
                .map(|r| self.render_row(r, &prefs, cx))
                .collect();
            out.push(Self::section(section.title, rows, &p).into_any_element());
        }
        if out.is_empty() {
            out.push(
                div()
                    .mt(px(24.))
                    .px(px(8.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.faint)
                    .child("No settings match.")
                    .into_any_element(),
            );
        }
        if query.is_empty() {
            out.push(
                div()
                    .mt(px(24.))
                    .flex()
                    .child(
                        settings_button("settings-reset", "Reset to defaults", false, &p)
                            .on_click(cx.listener(|this, _, _, cx| this.reset(cx))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// `HostsPage`.
    fn render_hosts(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        let hosts: Vec<_> = {
            let store = state.store.read(cx);
            store
                .host_order
                .iter()
                .filter_map(|id| store.host(id).cloned())
                .map(|h| {
                    let upgrade = h
                        .upgrade
                        .as_ref()
                        .and_then(|_| store.upgrade_summary(&h.host_id));
                    (h, upgrade)
                })
                .collect()
        };
        let mut rows: Vec<AnyElement> = hosts
            .into_iter()
            .map(|(h, upgrade)| {
                let id = h.host_id.clone();
                let mut meta = format!(
                    "{} · {} · {}",
                    h.host_id,
                    host_state_str(h.state),
                    host_meta(&h)
                );
                if let Some(t) = h.transport {
                    meta.push_str(match t {
                        TransportKind::Quic => " · QUIC",
                        TransportKind::Stream => " · SSH tunnel",
                    });
                }
                if let Some(v) = &h.daemon_version {
                    meta.push_str(&format!(" · civetd {v}"));
                }
                let reconnect = matches!(h.state, HostState::Failed | HostState::Disconnected);
                let restart = h.state == HostState::Connected
                    || h.upgrade.is_some()
                    || h.error_code.as_deref() == Some("daemonBusy");
                let store = state.store.clone();
                let layout = state.layout.clone();
                let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
                let (i5, label) = (id.clone(), h.label.clone());
                let (s1, s2, s3) = (store.clone(), store.clone(), store);
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(4.))
                    .py(px(12.))
                    .child(
                        host_state_dot(&h, cx)
                            .when(h.state == HostState::Disconnected, |d| d.border_dashed()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(text::SM)
                                    .line_height(text::SM_LINE)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.body)
                                    .child(h.label.clone()),
                            )
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_size(text::XS)
                                    .line_height(text::XS_LINE)
                                    .text_color(p.faint)
                                    .child(meta),
                            )
                            .when_some(upgrade, |d, u| {
                                d.child(
                                    div()
                                        .mt(px(2.))
                                        .font_family(MONO_FONT)
                                        .text_size(text::XS)
                                        .line_height(text::XS_LINE)
                                        .text_color(p.status_wait)
                                        .child(u),
                                )
                            }),
                    )
                    .when(reconnect, |d| {
                        d.child(
                            settings_button(format!("host-reconnect-{id}"), "Reconnect", false, &p)
                                .on_click(move |_, _, cx| {
                                    s1.update(cx, |s, cx| s.reconnect_host(&i1, cx)).detach()
                                }),
                        )
                    })
                    .when(restart, |d| {
                        d.child(
                            settings_button(
                                format!("host-restart-{id}"),
                                "Restart daemon…",
                                false,
                                &p,
                            )
                            .on_click(move |_, _, cx| {
                                s2.update(cx, |s, cx| s.request_restart_daemon(&i2, cx))
                            }),
                        )
                    })
                    .child(
                        settings_button(
                            format!("host-add-project-{id}"),
                            "Add project…",
                            false,
                            &p,
                        )
                        .on_click(move |_, _, cx| {
                            layout.update(cx, |l, cx| {
                                l.set_add_project(
                                    Some(AddProjectRequest {
                                        host_id: Some(i3.clone()),
                                    }),
                                    cx,
                                )
                            })
                        }),
                    )
                    .child(
                        // Its browser tabs' cookies and storage (a login).
                        settings_button(
                            format!("host-clear-browser-{id}"),
                            "Clear browser data",
                            false,
                            &p,
                        )
                        .on_click(move |_, _, cx| {
                            super::browser::clear_host_browser_data(&i5, &label, cx)
                        }),
                    )
                    .child(
                        settings_button(format!("host-disconnect-{id}"), "Disconnect", false, &p)
                            .on_click(move |_, _, cx| {
                                s3.update(cx, |s, cx| s.disconnect_host(&i4, cx)).detach()
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .px(px(4.))
                    .py(px(12.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.faint)
                    .child("No hosts.")
                    .into_any_element(),
            );
        }
        let layout = state.layout.clone();
        Self::section(HOSTS_TITLE, rows, &p)
            .child(div().mt(px(12.)).flex().child(
                settings_button("settings-connect-host", "Connect a host…", false, &p).on_click(
                    move |_, _, cx| layout.update(cx, |l, cx| l.set_show_connect(true, cx)),
                ),
            ))
            .into_any_element()
    }

    /// `ProjectsPage`.
    fn render_projects(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        struct ProjectRow {
            host_id: String,
            host_label: String,
            connected: bool,
            repo: civet_client::events::RepoView,
            steps: Option<String>,
            templates: bool,
        }
        let list: Vec<ProjectRow> = {
            let store = state.store.read(cx);
            let prefs = state.prefs.read(cx).get();
            store
                .host_order
                .iter()
                .flat_map(|h| {
                    let host = store.host(h);
                    store
                        .repos
                        .get(h)
                        .into_iter()
                        .flatten()
                        .map(move |r| ProjectRow {
                            host_id: h.clone(),
                            host_label: host.map_or_else(|| h.clone(), |v| v.label.clone()),
                            connected: host.is_some_and(|v| v.state == HostState::Connected),
                            repo: r.clone(),
                            steps: prefs.create_steps.get(&wt_key(h, &r.repo.id.0)).map(|s| {
                                let line = s
                                    .iter()
                                    .map(|x| {
                                        if x.cmd.is_empty() {
                                            step_kind_str(x.kind).to_owned()
                                        } else {
                                            x.cmd.clone()
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" → ");
                                if line.is_empty() {
                                    "no steps".into()
                                } else {
                                    line
                                }
                            }),
                            templates: !is_folder_repo(Some(r)) && has_worktree_templates(host),
                        })
                })
                .collect()
        };
        let open = self.setup.as_ref().map(|(k, _)| k.clone());
        let threads = state.prefs.read(cx).get().threads_sidebar;
        let rows: Vec<AnyElement> = list
            .into_iter()
            .map(|r| {
                let key = format!("{}:{}", r.host_id, r.repo.repo.id.0);
                let folder = is_folder_repo(Some(&r.repo));
                let is_open = open.as_deref() == Some(key.as_str());
                let kind = match r.repo.kind {
                    civet_client::events::RepoKind::Workspace => "workspace",
                    _ => "folder",
                };
                let path_line = format!(
                    "{} · {}",
                    r.repo.repo.path,
                    if folder {
                        kind.to_owned()
                    } else {
                        format!(
                            "default {}",
                            r.repo.repo.default_branch.as_deref().unwrap_or("HEAD")
                        )
                    }
                );
                let (h1, r1) = (r.host_id.clone(), r.repo.repo.id.0.clone());
                let (h2, r2) = (r.host_id.clone(), r.repo.repo.id.0.clone());
                let (h3, r3) = (r.host_id.clone(), r.repo.repo.id.0.clone());
                let servers = self
                    .servers
                    .as_ref()
                    .filter(|(k, _)| threads && *k == key)
                    .map(|(_, e)| e.clone());
                let store = state.store.clone();
                let editor = if is_open && r.templates {
                    self.setup.as_ref().map(|(_, e)| e.clone())
                } else {
                    None
                };
                div()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .px(px(4.))
                            .py(px(12.))
                            .child(project_tile(&r.repo.repo.name))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .flex()
                                            .text_size(text::SM)
                                            .line_height(text::SM_LINE)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.body)
                                            .child(r.repo.repo.name.clone())
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::NORMAL)
                                                    .text_color(p.faint)
                                                    .child(format!("\u{a0}· {}", r.host_label)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(MONO_FONT)
                                            .text_size(text::XS)
                                            .line_height(text::XS_LINE)
                                            .text_color(p.faint)
                                            .child(path_line),
                                    ),
                            )
                            .child(if folder {
                                div()
                                    .text_size(text::XS)
                                    .line_height(text::XS_LINE)
                                    .text_color(p.quiet)
                                    .child("no git")
                                    .into_any_element()
                            } else {
                                titled(
                                    SharedString::from(format!("project-steps-{key}")),
                                    "Saved on-create steps",
                                )
                                .max_w(px(220.))
                                .truncate()
                                .font_family(MONO_FONT)
                                .text_size(text::XS)
                                .line_height(text::XS_LINE)
                                .text_color(p.quiet)
                                .child(r.steps.clone().unwrap_or_else(|| "default steps".into()))
                                .into_any_element()
                            })
                            .when(threads && !folder, |d| {
                                d.child(
                                    settings_button(
                                        format!("project-servers-{key}"),
                                        "Servers…",
                                        false,
                                        &p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.toggle_servers(&h3, &r3, window, cx)
                                        },
                                    )),
                                )
                            })
                            .when(r.templates, |d| {
                                d.child(
                                    settings_button(
                                        format!("project-setup-{key}"),
                                        "Worktree setup…",
                                        false,
                                        &p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.toggle_setup(&h1, &r1, window, cx)
                                        },
                                    )),
                                )
                            })
                            .child(
                                settings_button(
                                    format!("project-remove-{key}"),
                                    "Stop tracking…",
                                    !r.connected,
                                    &p,
                                )
                                .when(r.connected, |d| {
                                    d.on_click(move |_, _, cx| {
                                        store.update(cx, |s, cx| {
                                            s.request_remove_project(&h2, &r2, cx)
                                        })
                                    })
                                }),
                            ),
                    )
                    .children(editor)
                    .children(servers)
                    .into_any_element()
            })
            .collect();
        Self::section(PROJECTS_TITLE, rows, &p).into_any_element()
    }

    fn render_keyboard(&self, p: &Palette, cx: &App) -> AnyElement {
        let threads = AppState::global(cx).prefs.read(cx).get().threads_sidebar;
        let rows = KEYS
            .iter()
            .chain(threads.then_some(&SERVERS_KEY))
            .map(|(keys, label)| {
                div()
                    .flex()
                    .items_center()
                    .px(px(4.))
                    .py(px(10.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(*label)
                    .child(div().flex_1())
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(text::XS)
                            .line_height(text::XS_LINE)
                            .text_color(p.quiet)
                            .child(*keys),
                    )
                    .into_any_element()
            })
            .collect();
        Self::section(KEYBOARD_TITLE, rows, p).into_any_element()
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.open_asked_servers(window, cx);
        let p = cx.palette().clone();
        let page = Self::page(cx);
        let searching = !self.query(cx).is_empty();
        let show_general = page == SettingsPage::General || searching;
        let title = if show_general {
            "General"
        } else {
            page.label()
        };
        let content: Vec<AnyElement> = if show_general {
            self.render_general(cx)
        } else {
            match page {
                SettingsPage::Hosts => vec![self.render_hosts(cx)],
                SettingsPage::Projects => vec![self.render_projects(cx)],
                _ => vec![self.render_keyboard(&p, cx)],
            }
        };
        div()
            .id("settings")
            .key_context(SETTINGS)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_dismiss))
            .on_action(cx.listener(Self::on_focus_search))
            // Clicks don't fall through to the workspace underneath, nor
            // does hover (the sidebar's rows and their tooltips).
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .bg(p.background)
            .text_color(p.body)
            .child(self.render_nav(page, searching, window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .child(
                        self.drag
                            .apply(div().id("settings-main-top").flex_none().h(px(40.))),
                    )
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(32.))
                            .pb(px(64.))
                            .child(
                                div()
                                    .mx_auto()
                                    .max_w(px(780.))
                                    .pt(px(16.))
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .text_size(text::LG)
                                            .line_height(text::LG_LINE)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.body)
                                            .child(title),
                                    )
                                    .children(content),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_tiles_match_the_css_oklch() {
        // oklch(0.76 0.09 195) is #64c3c3 in sRGB.
        let c: gpui::Rgba = tile_color(195).into();
        let to = |v: f32| (v * 255.).round() as i32;
        let (r, g, b) = (to(c.r), to(c.g), to(c.b));
        assert!((r - 0x64).abs() <= 2, "r {r:x}");
        assert!((g - 0xc3).abs() <= 2, "g {g:x}");
        assert!((b - 0xc3).abs() <= 2, "b {b:x}");
    }

    #[test]
    fn every_choice_maps_back_to_its_value() {
        for row in SECTIONS.iter().flat_map(|s| s.rows.iter()) {
            if let Control::Choice(choices, get, set) = row.control {
                for (v, _) in choices {
                    let mut p = PrefValues::default();
                    set(&mut p, v);
                    assert_eq!(get(&p), *v, "{}", row.id);
                }
            }
        }
    }
}
