//! WorktreeSwitcher.tsx: the ⌘K worktree switcher, also opened from the
//! sidebar's Search. Rows, order and sections come from `logic::switcher`:
//! current + recent first when the query is empty, fuzzy matches on name,
//! task, project and directory otherwise. ↑↓ / Tab move, ⏎ opens, Esc
//! closes.

use std::collections::HashMap;

use civet_client::events::RepoKind;
use gpui::prelude::*;
use gpui::{
    App, Context, Entity, FontWeight, HighlightStyle, Hsla, ScrollHandle, SharedString, StyledText,
    Subscription, Window, div, px,
};
use gpui_component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline,
};

use crate::app_state::AppState;
use crate::logic::switcher::{SwitcherEntry, SwitcherGroup, SwitcherOpts, switcher_groups};
use crate::logic::worktree_view::{
    ago, now_ms, short_path, worktree_branch, worktree_dot, worktree_task,
};
use crate::models::store::ws_key;
use crate::theme::ActivePalette as _;
use crate::views::chrome::{DotKind, IconName, icon, project_tile, ring_glyph, status_dot};

/// What a row shows besides its [`SwitcherEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemInfo {
    pub worktree: String,
    pub is_main: bool,
    /// A folder project's root (no branch).
    pub folder: bool,
    pub dot: DotKind,
    pub tabs: usize,
}

/// The switcher dialog.
pub struct WorktreeSwitcher {
    state: AppState,
    input: Entity<InputState>,
    idx: usize,
    scroll: ScrollHandle,
    /// The row last scrolled into view.
    scrolled: Option<usize>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for WorktreeSwitcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorktreeSwitcher")
            .field("idx", &self.idx)
            .finish_non_exhaustive()
    }
}

/// `Hl`: `text` with the chars at `idxs` in `hit` (bold when `bold`).
fn hl(text: &str, idxs: &[usize], hit: Hsla, bold: bool) -> StyledText {
    let mut runs = Vec::new();
    let mut byte = 0;
    for (i, ch) in text.chars().enumerate() {
        let len = ch.len_utf8();
        if idxs.contains(&i) {
            runs.push((
                byte..byte + len,
                HighlightStyle {
                    color: Some(hit),
                    font_weight: bold.then_some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            ));
        }
        byte += len;
    }
    StyledText::new(text.to_owned()).with_highlights(runs)
}

impl WorktreeSwitcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Switch to worktree…  (name, task, or project)")
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        let subs = vec![
            cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
                if let InputEvent::Change = e {
                    this.idx = 0;
                    cx.notify();
                }
            }),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
        ];
        Self {
            state,
            input,
            idx: 0,
            scroll: ScrollHandle::new(),
            scrolled: None,
            _subs: subs,
        }
    }

    pub fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    /// Every worktree as the switcher sees it, in sidebar order.
    pub fn items(&self, cx: &App) -> (Vec<SwitcherEntry>, HashMap<String, ItemInfo>) {
        let store = self.state.store.read(cx);
        let mut entries = Vec::new();
        let mut info = HashMap::new();
        for (host_id, wt) in store.all_worktrees(false, cx) {
            let panes = store.panes_of_worktree(&host_id, &wt.id.0);
            let key = ws_key(&host_id, &wt.id.0);
            let repo = store.repo(&host_id, &wt.repo.0);
            let connected = store.is_connected(&host_id);
            let tabs = store
                .workspaces
                .get(&key)
                .map(|w| w.tabs.len())
                .filter(|n| *n > 0)
                .unwrap_or(panes.len());
            info.insert(
                key.clone(),
                ItemInfo {
                    worktree: wt.id.0.clone(),
                    is_main: wt.is_main,
                    folder: repo.is_some_and(|r| r.kind == RepoKind::Folder),
                    dot: worktree_dot(
                        panes.iter().copied(),
                        connected,
                        store.unread.get(&key).copied(),
                    ),
                    tabs,
                },
            );
            entries.push(SwitcherEntry {
                key,
                host_id: host_id.clone(),
                repo: wt.repo.0.clone(),
                name: worktree_branch(&wt),
                path: wt.path.clone(),
                project: repo.map_or_else(|| wt.repo.0.clone(), |r| r.repo.name.clone()),
                host: store.host_label(&host_id),
                local: host_id == "local",
                task: if wt.is_main {
                    None
                } else {
                    worktree_task(&wt, panes.iter().copied())
                },
            });
        }
        (entries, info)
    }

    /// The sections for the current query.
    pub fn groups(&self, cx: &App) -> Vec<SwitcherGroup> {
        let (entries, _) = self.items(cx);
        let store = self.state.store.read(cx);
        let current = store.active_key();
        let q = self.query(cx);
        switcher_groups(
            &entries,
            SwitcherOpts {
                query: &q,
                mru: &store.mru,
                current_key: current.as_deref(),
                recent_count: self.state.prefs.read(cx).get().recent_count as usize,
            },
        )
    }

    /// The rows' keys in order.
    pub fn flat_keys(&self, cx: &App) -> Vec<String> {
        self.groups(cx)
            .into_iter()
            .flat_map(|g| g.rows.into_iter().map(|r| r.entry.key))
            .collect()
    }

    /// The selected row (clamped).
    pub fn selected(&self, n: usize) -> usize {
        self.idx.min(n.saturating_sub(1))
    }

    pub fn selected_key(&self, cx: &App) -> Option<String> {
        let keys = self.flat_keys(cx);
        keys.get(self.selected(keys.len())).cloned()
    }

    pub fn move_by(&mut self, d: i64, cx: &mut Context<Self>) {
        let n = self.flat_keys(cx).len() as i64;
        if n == 0 {
            return;
        }
        let sel = self.selected(n as usize) as i64;
        self.idx = (sel + d + n).rem_euclid(n) as usize;
        cx.notify();
    }

    /// Opens a row's worktree (which closes the switcher).
    pub fn open(&mut self, key: &str, cx: &mut Context<Self>) {
        let (_, info) = self.items(cx);
        let Some(i) = info.get(key) else { return };
        let host = crate::models::store::split_key(key).0.to_owned();
        let wt = i.worktree.clone();
        self.state
            .store
            .update(cx, |s, cx| s.select_worktree(&host, &wt, cx));
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(k) = self.selected_key(cx) {
            self.open(&k, cx);
        }
    }

    fn close(&self, cx: &mut App) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_switcher_open(false, cx));
    }
}

impl Render for WorktreeSwitcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let (_, info) = self.items(cx);
        let groups = self.groups(cx);
        let seen = self.state.store.read(cx).seen.clone();
        let total: usize = groups.iter().map(|g| g.rows.len()).sum();
        let sel = self.selected(total);
        let now = now_ms();
        let vh = window.viewport_size().height;

        // Headers and rows are the list's direct children, so the selected
        // row can be scrolled to by index.
        let mut children = Vec::new();
        let mut n = 0;
        let mut sel_child = 0;
        for g in &groups {
            if let Some(label) = &g.label {
                children.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(4.))
                        .text_size(kit::theme::text::XS)
                        .line_height(kit::theme::text::XS_LINE)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.quiet)
                        .when(g.project, |d| d.child(project_tile(label, 10., cx)))
                        .child(label.clone())
                        .children(g.host.clone().map(|h| {
                            div()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(p.dim)
                                .child(h)
                        }))
                        .into_any_element(),
                );
            }
            for (ri, row) in g.rows.iter().enumerate() {
                let i = n;
                n += 1;
                if i == sel {
                    sel_child = children.len();
                }
                let it = &row.entry;
                let extra = info.get(&it.key).cloned().unwrap_or(ItemInfo {
                    worktree: String::new(),
                    is_main: false,
                    folder: false,
                    dot: DotKind::Idle,
                    tabs: 0,
                });
                let when = if row.current {
                    "current".to_owned()
                } else {
                    seen.get(&it.key).map_or("—".into(), |ms| ago(*ms, now))
                };
                let s = if extra.tabs == 1 { "" } else { "s" };
                let meta = format!("{when} · {} tab{s}", extra.tabs);
                let key = it.key.clone();
                let second = div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .text_size(kit::theme::text::XS)
                    .line_height(px(16.))
                    .text_color(p.faint)
                    .when(!g.project, |d| {
                        d.child(div().flex_none().child(hl(
                            &it.project,
                            &row.hits.project,
                            p.body,
                            false,
                        )))
                        .child(div().text_color(p.dim).child("·"))
                        .child(icon(
                            if it.local {
                                IconName::Laptop
                            } else {
                                IconName::Server
                            },
                            12.,
                            p.faint,
                        ))
                        .child(div().flex_none().child(it.host.clone()))
                    })
                    .when(g.project && it.task.is_none(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .font_family(kit::theme::MONO_FONT)
                                .child(short_path(&it.path)),
                        )
                    })
                    .when_some(it.task.clone(), |d, task| {
                        d.when(!g.project, |d| d.child(div().text_color(p.dim).child("·")))
                            .child(div().min_w_0().truncate().child(hl(
                                &task,
                                &row.hits.task,
                                p.body,
                                false,
                            )))
                    });
                let row_el = div()
                    .id(SharedString::from(format!("sw:{i}")))
                    .debug_selector(move || format!("sw:{i}"))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(kit::theme::radius::MD)
                    .px(px(8.))
                    .py(px(6.))
                    .when(i == sel, |d| d.bg(p.muted))
                    .when(ri + 1 == g.rows.len(), |d| d.mb(px(4.)))
                    .on_click(cx.listener(move |this, _, _, cx| this.open(&key, cx)))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.idx != i {
                            this.idx = i;
                            cx.notify();
                        }
                    }))
                    .child(status_dot(extra.dot, 7., cx))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(kit::theme::MONO_FONT)
                                            .text_size(kit::theme::text::SM)
                                            .line_height(kit::theme::text::SM_LINE)
                                            .text_color(p.body)
                                            .child(hl(&it.name, &row.hits.name, p.body, true)),
                                    )
                                    .when(extra.is_main, |d| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .rounded(px(3.))
                                                .bg(p.muted)
                                                .px(px(5.))
                                                .text_size(kit::theme::text::XXS)
                                                .line_height(px(16.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.body)
                                                .child(if extra.folder {
                                                    "folder"
                                                } else {
                                                    "default"
                                                }),
                                        )
                                    }),
                            )
                            .child(second),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XXS)
                            .text_color(if row.current { p.quiet } else { p.faint })
                            .child(meta),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(14.))
                            .text_right()
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XXS)
                            .text_color(p.quiet)
                            .child(if i == sel { "⏎" } else { "" }),
                    );
                children.push(row_el.into_any_element());
            }
        }
        if total == 0 {
            children.push(
                div()
                    .p(px(22.))
                    .text_center()
                    .text_size(kit::theme::text::SM)
                    .text_color(p.faint)
                    .child("No worktrees match.")
                    .into_any_element(),
            );
        } else if self.scrolled != Some(sel) {
            self.scrolled = Some(sel);
            self.scroll.scroll_to_item(sel_child);
        }

        let s = if total == 1 { "" } else { "s" };
        let send_hover = p.body;
        let panel = div()
            .id("switcher")
            .debug_selector(|| "switcher".into())
            .w(px(580.))
            .max_w(window.viewport_size().width - px(32.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(kit::theme::radius::XL)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.move_by(1, cx)
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                cx.stop_propagation();
                this.move_by(1, cx)
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.move_by(-1, cx)
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                cx.stop_propagation();
                this.move_by(-1, cx)
            }))
            .capture_action(cx.listener(|this, _: &Enter, _, cx| {
                cx.stop_propagation();
                this.open_selected(cx)
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
            .child(
                div()
                    .h(px(46.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(p.border)
                    .px(px(14.))
                    .child(ring_glyph(11., cx))
                    .child(
                        div().min_w_0().flex_1().child(
                            // Borderless and unpadded, as the TS's bare `<input>`.
                            Input::new(&self.input)
                                .appearance(false)
                                .px_0()
                                .text_size(kit::theme::text::BASE),
                        ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(kit::theme::MONO_FONT)
                            .text_size(kit::theme::text::XXS)
                            .text_color(p.faint)
                            .child(format!("{total} worktree{s}")),
                    ),
            )
            .child(
                div()
                    .id("switcher-list")
                    .max_h((vh * 0.58).min(px(440.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .children(children),
            )
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .border_t_1()
                    .border_color(p.border)
                    .px(px(14.))
                    .py(px(8.))
                    .font_family(kit::theme::MONO_FONT)
                    .text_size(kit::theme::text::XXS)
                    .text_color(p.faint)
                    .child("↑↓ move")
                    .child("⏎ open")
                    .child("⌥` previous worktree")
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("switcher-send-prompt")
                            .cursor_pointer()
                            .hover(move |s| s.text_color(send_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close(cx);
                                super::sidebar::stubs::open_send_prompt(Vec::new(), cx);
                            }))
                            .child("⇧⌘B send prompt"),
                    )
                    .child("esc"),
            );
        let layout = self.state.layout.clone();
        div()
            .id("switcher-scrim")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(vh * 0.13)
            .px(px(16.))
            .bg(p.scrim)
            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                layout.update(cx, |l, cx| l.set_switcher_open(false, cx))
            })
            .child(panel)
    }
}
