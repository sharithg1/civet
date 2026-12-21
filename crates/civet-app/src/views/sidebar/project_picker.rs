//! The threads view's project picker: the popover under the project
//! selector (`threads`). A search field ("Find a project…"), then the
//! rows `logic::project_picker` lays out: All projects, Recent, Projects,
//! and Add project…. Each project shows its tile (a workspace's layers, a
//! folder's folder), its name and its host, so same-named projects on two
//! hosts tell apart. ↑↓ / Tab move, ⏎ picks, Esc closes; the sidebar acts
//! on the [`PickerEvent`].

use gpui::prelude::*;
use gpui::{
    App, Context, Entity, EventEmitter, FontWeight, HighlightStyle, Hsla, ScrollHandle,
    SharedString, StyledText, Subscription, Window, div, px,
};
use gpui_component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline,
};

use super::threads::ProjectFilter;
use crate::logic::project_picker::{
    ChoiceKind, PickerRow, PickerSection, ProjectChoice, picker_sections,
};
use crate::theme::ActivePalette as _;
use crate::views::chrome::{IconName, icon, project_tile};

/// What the picker asks of the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerEvent {
    /// Filter the threads to this project (None: all projects).
    Pick(ProjectFilter),
    AddProject,
    Dismiss,
}

/// The picker's body.
pub struct ProjectPicker {
    input: Entity<InputState>,
    choices: Vec<ProjectChoice>,
    current: ProjectFilter,
    recent: usize,
    idx: usize,
    scroll: ScrollHandle,
    scrolled: Option<usize>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ProjectPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectPicker")
            .field("idx", &self.idx)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<PickerEvent> for ProjectPicker {}

/// A row's debug selector: `picker-all`, `picker-add` or
/// `picker-row:<host>:<repo>`.
pub fn row_selector(row: &PickerRow) -> String {
    match row {
        PickerRow::All => "picker-all".into(),
        PickerRow::AddProject => "picker-add".into(),
        PickerRow::Project(c, _) => format!("picker-row:{}:{}", c.host_id, c.repo),
    }
}

/// `text` with the chars at `idxs` in `hit`, semibold.
fn hl(text: &str, idxs: &[usize], hit: Hsla) -> StyledText {
    let mut runs = Vec::new();
    let mut byte = 0;
    for (i, ch) in text.chars().enumerate() {
        let len = ch.len_utf8();
        if idxs.contains(&i) {
            runs.push((
                byte..byte + len,
                HighlightStyle {
                    color: Some(hit),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            ));
        }
        byte += len;
    }
    StyledText::new(text.to_owned()).with_highlights(runs)
}

impl ProjectPicker {
    /// A picker over `choices` (sidebar order) with `current` checked and
    /// selected; the search field takes the focus.
    pub fn new(
        choices: Vec<ProjectChoice>,
        current: ProjectFilter,
        recent: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find a project…"));
        input.update(cx, |i, cx| i.focus(window, cx));
        let subs = vec![cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                this.idx = 0;
                cx.notify();
            }
        })];
        let mut this = Self {
            input,
            choices,
            current,
            recent,
            idx: 0,
            scroll: ScrollHandle::new(),
            scrolled: None,
            _subs: subs,
        };
        this.idx = this
            .rows(cx)
            .iter()
            .position(|r| this.is_current(r))
            .unwrap_or(0);
        this
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    pub fn sections(&self, cx: &App) -> Vec<PickerSection> {
        let q = self.input.read(cx).value().to_string();
        picker_sections(&self.choices, &q, self.recent)
    }

    /// The selectable rows in order.
    pub fn rows(&self, cx: &App) -> Vec<PickerRow> {
        self.sections(cx).into_iter().flat_map(|s| s.rows).collect()
    }

    /// The selected row (clamped).
    pub fn selected(&self, n: usize) -> usize {
        self.idx.min(n.saturating_sub(1))
    }

    fn is_current(&self, row: &PickerRow) -> bool {
        match row {
            PickerRow::All => self.current.is_none(),
            PickerRow::Project(c, _) => self
                .current
                .as_ref()
                .is_some_and(|(h, r)| *h == c.host_id && *r == c.repo),
            PickerRow::AddProject => false,
        }
    }

    pub fn move_by(&mut self, d: i64, cx: &mut Context<Self>) {
        let n = self.rows(cx).len() as i64;
        if n == 0 {
            return;
        }
        let sel = self.selected(n as usize) as i64;
        self.idx = (sel + d + n).rem_euclid(n) as usize;
        cx.notify();
    }

    pub fn choose(&mut self, row: &PickerRow, cx: &mut Context<Self>) {
        cx.emit(match row {
            PickerRow::All => PickerEvent::Pick(None),
            PickerRow::Project(c, _) => {
                PickerEvent::Pick(Some((c.host_id.clone(), c.repo.clone())))
            }
            PickerRow::AddProject => PickerEvent::AddProject,
        });
    }

    fn choose_selected(&mut self, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if let Some(r) = rows.get(self.selected(rows.len())).cloned() {
            self.choose(&r, cx);
        }
    }
}

impl Render for ProjectPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let sections = self.sections(cx);
        let total: usize = sections.iter().map(|s| s.rows.len()).sum();
        let sel = self.selected(total);
        let vh = window.viewport_size().height;

        let mut children = Vec::new();
        let mut n = 0;
        let mut sel_child = 0;
        for (si, s) in sections.iter().enumerate() {
            if si > 0 {
                let label = s.label;
                children.push(
                    div()
                        .when(label.is_none(), |d| {
                            d.my(px(4.)).mx(px(4.)).h(px(1.)).bg(p.border)
                        })
                        .when_some(label, |d, l| {
                            d.px(px(8.))
                                .pt(px(8.))
                                .pb(px(4.))
                                .text_size(kit::theme::text::XXS)
                                .line_height(kit::theme::text::XXS_LINE)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.dim)
                                .child(l.to_uppercase())
                        })
                        .into_any_element(),
                );
            }
            for row in &s.rows {
                let i = n;
                n += 1;
                if i == sel {
                    sel_child = children.len();
                }
                let selector = row_selector(row);
                let checked = self.is_current(row);
                let (lead, main, second) = match row {
                    PickerRow::All => (
                        icon(IconName::Layers, 16., p.quiet).into_any_element(),
                        StyledText::new("All projects".to_owned()),
                        None,
                    ),
                    PickerRow::AddProject => (
                        icon(IconName::Plus, 16., p.quiet).into_any_element(),
                        StyledText::new("Add project…".to_owned()),
                        None,
                    ),
                    PickerRow::Project(c, idxs) => (
                        match c.kind {
                            ChoiceKind::Workspace => {
                                icon(IconName::Layers, 16., p.quiet).into_any_element()
                            }
                            ChoiceKind::Folder => {
                                icon(IconName::Folder, 16., p.quiet).into_any_element()
                            }
                            ChoiceKind::Git => project_tile(&c.name, 16., cx).into_any_element(),
                        },
                        hl(&c.name, idxs, p.body),
                        Some(if c.kind == ChoiceKind::Workspace {
                            format!("Workspace · {}", c.host)
                        } else {
                            c.host.clone()
                        }),
                    ),
                };
                let row = row.clone();
                children.push(
                    div()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector)
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(kit::theme::radius::MD)
                        .px(px(8.))
                        .py(px(5.))
                        .cursor_pointer()
                        .text_color(p.soft)
                        .when(i == sel, |d| d.bg(p.muted).text_color(p.body))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(&row, cx)))
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.idx != i {
                                this.idx = i;
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex_none()
                                .w(px(16.))
                                .flex()
                                .justify_center()
                                .child(lead),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_baseline()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(kit::theme::text::SM)
                                        .line_height(kit::theme::text::SM_LINE)
                                        .child(main),
                                )
                                .children(second.map(|h| {
                                    div()
                                        .flex_none()
                                        .max_w(px(120.))
                                        .truncate()
                                        .text_size(kit::theme::text::XS)
                                        .line_height(kit::theme::text::XS_LINE)
                                        .text_color(p.dim)
                                        .child(h)
                                })),
                        )
                        .when(checked, |d| d.child(icon(IconName::Check, 14., p.quiet)))
                        .into_any_element(),
                );
            }
        }
        if self.scrolled != Some(sel) {
            self.scrolled = Some(sel);
            self.scroll.scroll_to_item(sel_child);
        }

        div()
            .id("project-picker")
            .debug_selector(|| "project-picker".into())
            .w_full()
            .flex()
            .flex_col()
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
                this.choose_selected(cx)
            }))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(PickerEvent::Dismiss)))
            .child(
                div()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(icon(IconName::Search, 14., p.dim))
                    .child(
                        div().min_w_0().flex_1().child(
                            Input::new(&self.input)
                                .appearance(false)
                                .px_0()
                                .text_size(kit::theme::text::SM),
                        ),
                    ),
            )
            .child(
                div()
                    .id("project-picker-list")
                    .max_h((vh * 0.6).min(px(420.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .children(children),
            )
    }
}
