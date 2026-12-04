//! AgentUsage.tsx's `AgentUsagePanel`: agent token use and estimated spend
//! in the stats view (spend today / 7 / 30 days, a bar per day, by project,
//! by worktree and the recent sessions). Every amount is an estimate at the
//! daemon's list prices, and says so. The daily chart is one series in the
//! chart hue, like the other stats.
//!
//! The sidebar's per-worktree figure (`useWorktreeSpend`) is
//! [`crate::models::usage::Usage::worktree_spend`].

use std::collections::HashMap;

use civet_proto::{AgentSessionUsage, AgentUsage, TokenCounts, UsageAgent, WorktreeInfo};
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, FontWeight, Hsla, SharedString, Window, div, px, relative};

use super::chrome::{IconName, agent_logo, icon, titled};
use super::stats::{chart_color, panel_bg};
use crate::app_state::AppState;
use crate::logic::usage::{
    UsageDay, UsageRow, UsageTotals, by_project, by_worktree, daily_usage, format_tokens,
    format_usd, model_label, start_of_local_day, total_tokens, totals,
};
use crate::logic::worktree_view::{ago, compact_worktree_name, worktree_branch};
use crate::models::store::{Store, wt_key};
use crate::models::usage::{USAGE_DAYS, has_agent_usage};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

const DAY_MS: u64 = 86_400_000;

/// Recent sessions listed in the panel.
pub const MAX_SESSIONS: usize = 12;

/// `useWorktreeInfos`: worktree id → info, across the host's projects.
pub fn worktree_infos(store: &Store, host_id: &str) -> HashMap<String, WorktreeInfo> {
    let mut m = HashMap::new();
    for r in store.repos.get(host_id).into_iter().flatten() {
        for w in store
            .worktrees
            .get(&wt_key(host_id, &r.repo.id.0))
            .into_iter()
            .flatten()
        {
            m.insert(w.id.0.clone(), w.clone());
        }
    }
    m
}

/// A worktree's short name in the usage and process tables.
pub fn worktree_name(infos: &HashMap<String, WorktreeInfo>, id: &str) -> String {
    match infos.get(id) {
        Some(wt) => compact_worktree_name(&worktree_branch(wt), 32),
        None => id.rsplit('/').next().unwrap_or(id).to_owned(),
    }
}

fn token_breakdown(t: &TokenCounts) -> String {
    [
        format!("Input {}", format_tokens(t.input)),
        format!("Output {}", format_tokens(t.output)),
        format!("Cache write {}", format_tokens(t.cache_write)),
        format!("Cache read {}", format_tokens(t.cache_read)),
    ]
    .join(" · ")
}

/// "Wed, Dec 3" (`toLocaleDateString(undefined, {weekday, month, day})`).
fn fmt_day(ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms)
        .earliest()
        .map(|d| d.format("%a, %b %-d").to_string())
        .unwrap_or_default()
}

/// The panel: one per stats view, following its host.
#[derive(Debug, Default)]
pub struct AgentUsagePanel {
    host_id: String,
    active_worktree: String,
    /// The day under the pointer in the daily chart.
    hover: Option<usize>,
}

impl AgentUsagePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        if let Some(state) = AppState::try_global(cx).cloned() {
            cx.observe(&state.usage.clone(), |_, _, cx| cx.notify())
                .detach();
            cx.observe(&state.store.clone(), |_, _, cx| cx.notify())
                .detach();
        }
        Self::default()
    }

    /// Follows the active worktree (its host's usage, it marked as this
    /// one).
    fn follow_active(&mut self, cx: &App) {
        let (h, w) = match AppState::global(cx).store.read(cx).active.as_ref() {
            Some(a) => (a.host_id.clone(), a.worktree.clone()),
            None => (String::new(), String::new()),
        };
        if self.host_id != h || self.active_worktree != w {
            self.host_id = h;
            self.active_worktree = w;
            self.hover = None;
        }
    }

    /// The hovered day of the daily chart (tests).
    pub fn set_hover(&mut self, day: Option<usize>, cx: &mut Context<Self>) {
        self.hover = day;
        cx.notify();
    }

    fn prices_note(usage: &AgentUsage, p: &Palette) -> AnyElement {
        let per = |micros: u64| {
            let usd = micros as f64 / 1e6;
            if micros < 1_000_000 {
                format!("${usd:.3}")
            } else {
                format!("${usd:.2}")
            }
        };
        let mut lines = vec![
            format!(
                "Estimated from the agents' token counts at API list prices per million tokens (as of {}). Subscriptions and discounts are not known.",
                usage.prices_as_of
            ),
            String::new(),
        ];
        lines.extend(usage.prices.iter().map(|m| {
            format!(
                "{}: in {} · out {} · cache write {}/{} (5m/1h) · read {}",
                m.model,
                per(m.input),
                per(m.output),
                per(m.cache_write_5m),
                per(m.cache_write_1h),
                per(m.cache_read)
            )
        }));
        titled("usage-prices", lines.join("\n"))
            .underline()
            .text_decoration_color(p.dim)
            .child("Estimates at list prices")
            .into_any_element()
    }

    fn tile(label: &str, t: &UsageTotals, p: &Palette) -> AnyElement {
        let sessions = format!(
            "{} tokens · {} session{}",
            format_tokens(total_tokens(&t.tokens)),
            t.sessions,
            if t.sessions == 1 { "" } else { "s" }
        );
        let selector = format!("usage-tile-{label}");
        titled(
            SharedString::from(format!("usage-tile-{label}")),
            token_breakdown(&t.tokens),
        )
        .debug_selector(move || selector)
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .rounded(radius::SM)
        .bg(p.field)
        .px(px(10.))
        .py(px(8.))
        .child(
            div()
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.faint)
                .child(label.to_owned()),
        )
        .child(
            div()
                .font_family(MONO_FONT)
                .text_size(text::LG)
                .line_height(text::LG_LINE)
                .text_color(p.body)
                .child(format_usd(t.cost_micros)),
        )
        .child(
            div()
                .truncate()
                .font_family(MONO_FONT)
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.quiet)
                .child(sessions),
        )
        .into_any_element()
    }

    fn daily_chart(&self, days: &[UsageDay], p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let max = days.iter().map(|d| d.cost_micros).max().unwrap_or(0).max(1);
        let hovered = self.hover.and_then(|i| days.get(i));
        let readout = match hovered {
            Some(d) => format!(
                "{} · {} · {} tokens",
                fmt_day(d.day_ms),
                format_usd(d.cost_micros),
                format_tokens(d.tokens)
            ),
            None => format!("max {}", format_usd(max)),
        };
        let chart = chart_color();
        let bars = days.iter().enumerate().map(|(i, d)| {
            let frac = d.cost_micros as f32 / max as f32;
            let color: Hsla = if self.hover == Some(i) {
                chart
            } else {
                chart.opacity(0.75)
            };
            div()
                .id(("usage-day", i))
                .flex()
                .h_full()
                .min_w_0()
                .flex_1()
                .items_end()
                .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                    if *on {
                        this.hover = Some(i);
                        cx.notify();
                    }
                }))
                .when(d.cost_micros > 0, |el| {
                    el.child(
                        div()
                            .w_full()
                            .h(relative(frac))
                            .min_h(px(2.))
                            .rounded_t(px(3.))
                            .bg(color),
                    )
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .child(div().text_color(p.faint).child("Per day"))
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_color(p.soft)
                            .child(readout),
                    ),
            )
            .child(
                div()
                    .id("usage-days")
                    .flex()
                    .h(px(64.))
                    .items_end()
                    .gap(px(2.))
                    .rounded(radius::SM)
                    .bg(p.field)
                    .px(px(4.))
                    .pt(px(4.))
                    .on_hover(cx.listener(|this, on: &bool, _, cx| {
                        if !*on {
                            this.hover = None;
                            cx.notify();
                        }
                    }))
                    .children(bars),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.dim)
                    .child(days.first().map(|d| fmt_day(d.day_ms)).unwrap_or_default())
                    .child("Today"),
            )
            .into_any_element()
    }

    /// `UsageTable`: one row per key, the active one marked.
    fn table<K>(
        id: &'static str,
        title: &str,
        rows: &[UsageRow<K>],
        name: impl Fn(&K) -> (String, bool),
        tooltip: impl Fn(&K) -> String,
        is_active: impl Fn(&K) -> bool,
        p: &Palette,
    ) -> AnyElement {
        let header = table_row(vec![
            (None, div().child(title.to_owned()).into_any_element()),
            (Some(64.), right("Spend")),
            (Some(64.), right("Tokens")),
            (
                Some(40.),
                titled(SharedString::from(format!("{id}-sess")), "Sessions")
                    .text_right()
                    .child("Sess.")
                    .into_any_element(),
            ),
        ])
        .border_b_1()
        .border_color(p.border_subtle)
        .text_color(p.dim);
        let body = rows.iter().enumerate().map(|(i, r)| {
            let (label, outside) = name(&r.key);
            let active = is_active(&r.key);
            let t = &r.totals;
            table_row(vec![
                (
                    None,
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .font_family(MONO_FONT)
                        .text_color(if outside { p.soft } else { p.body })
                        .child(div().truncate().child(label))
                        .when(active, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(kit::theme::UI_FONT)
                                    .text_color(p.dim)
                                    .child("this worktree"),
                            )
                        })
                        .into_any_element(),
                ),
                (Some(64.), mono_right(format_usd(t.cost_micros), p.soft)),
                (
                    Some(64.),
                    mono_right(format_tokens(total_tokens(&t.tokens)), p.quiet),
                ),
                (Some(40.), mono_right(t.sessions.to_string(), p.faint)),
            ])
            .id((id, i))
            .rounded(radius::SM)
            .when(active, |d| d.bg(p.hover))
            .tooltip(super::chrome::tooltip(format!(
                "{}\n{}",
                tooltip(&r.key),
                token_breakdown(&t.tokens)
            )))
        });
        div()
            .flex()
            .min_w_0()
            .flex_1()
            .flex_col()
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .child(header)
            .children(body)
            .into_any_element()
    }

    fn sessions(
        sessions: &[AgentSessionUsage],
        wt_name: &dyn Fn(&str) -> String,
        now: u64,
        p: &Palette,
        cx: &App,
    ) -> AnyElement {
        let header = sessions_row(vec![
            div().child("Recent sessions").into_any_element(),
            div().child("Model").into_any_element(),
            right("Spend"),
            right("Tokens"),
            right("Last"),
        ])
        .border_b_1()
        .border_color(p.border_subtle)
        .text_color(p.dim);
        let shown = &sessions[..sessions.len().min(MAX_SESSIONS)];
        let rows = shown.iter().enumerate().map(|(i, s)| {
            let agent = match s.agent {
                UsageAgent::Claude => "claude",
                UsageAgent::Codex => "codex",
            };
            let title = format!(
                "{} session {}\n{}\n{}\n{}",
                if s.agent == UsageAgent::Claude {
                    "Claude Code"
                } else {
                    "Codex"
                },
                s.session_id,
                s.cwd,
                s.models.join(", "),
                token_breakdown(&s.tokens)
            );
            let place = match &s.worktree {
                Some(w) => wt_name(&w.0),
                None => s.cwd.clone(),
            };
            // One run of text, so a long model name ends in "…" (`truncate`
            // on a flex row clips it instead); the " +N" in text-dim.
            let mut label = s
                .models
                .first()
                .map_or_else(|| "–".to_owned(), |m| model_label(m));
            let first = label.len();
            if s.models.len() > 1 {
                label.push_str(&format!(" +{}", s.models.len() - 1));
            }
            let more = (first < label.len()).then(|| {
                (
                    first..label.len(),
                    gpui::HighlightStyle {
                        color: Some(p.dim),
                        ..Default::default()
                    },
                )
            });
            let model = div()
                .min_w_0()
                .truncate()
                .text_color(p.quiet)
                .child(gpui::StyledText::new(label).with_highlights(more))
                .into_any_element();
            let spend = if s.unpriced_tokens > 0 && s.cost_micros == 0 {
                titled(("usage-unpriced", i), "No price for this model")
                    .text_right()
                    .text_color(p.dim)
                    .child("–")
                    .into_any_element()
            } else {
                mono_right(format_usd(s.cost_micros), p.soft)
            };
            sessions_row(vec![
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .children(agent_logo(Some(agent), 12., cx))
                    .child(
                        div()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_color(if s.worktree.is_some() { p.body } else { p.soft })
                            .child(place),
                    )
                    .into_any_element(),
                model,
                spend,
                mono_right(format_tokens(total_tokens(&s.tokens)), p.quiet),
                div()
                    .text_right()
                    .text_color(p.faint)
                    .child(ago(s.last_ms, now))
                    .into_any_element(),
            ])
            .id(("usage-session", i))
            .debug_selector(move || format!("usage-session-{i}"))
            .items_center()
            .tooltip(super::chrome::tooltip(title))
        });
        div()
            .flex()
            .flex_col()
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .child(header)
            .children(rows)
            .when(sessions.len() > shown.len(), |d| {
                d.child(div().px(px(6.)).pt(px(4.)).text_color(p.dim).child(format!(
                    "and {} more in the last {USAGE_DAYS} days",
                    sessions.len() - shown.len()
                )))
            })
            .into_any_element()
    }

    fn body(&self, usage: &AgentUsage, wide: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = cx.palette().clone();
        let now = usage.scanned_at_ms;
        let today = start_of_local_day(now as i64).max(0) as u64;
        let at = |days: u64| totals(&usage.sessions, today.saturating_sub((days - 1) * DAY_MS));
        let (day, week, month) = (at(1), at(7), totals(&usage.sessions, 0));
        let days = daily_usage(&usage.sessions, USAGE_DAYS, now as i64);
        let projects = by_project(&usage.sessions, 0);
        let worktrees = by_worktree(&usage.sessions, 0);
        let (infos, repo_names) = {
            let store = AppState::global(cx).store.read(cx);
            let names: HashMap<String, String> = store
                .repos
                .get(&self.host_id)
                .into_iter()
                .flatten()
                .map(|r| (r.repo.id.0.clone(), r.repo.name.clone()))
                .collect();
            (worktree_infos(store, &self.host_id), names)
        };
        let active = self.active_worktree.clone();
        let wt_name = |id: &str| worktree_name(&infos, id);
        let mut out = vec![
            div()
                .flex()
                .gap(px(8.))
                .child(Self::tile("Today", &day, &p))
                .child(Self::tile("7 days", &week, &p))
                .child(Self::tile(&format!("{USAGE_DAYS} days"), &month, &p))
                .into_any_element(),
            self.daily_chart(&days, &p, cx),
        ];
        if month.unpriced_tokens > 0 {
            out.push(
                div()
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.faint)
                    .child(format!(
                        "{} tokens from models without a known price are not in these amounts.",
                        format_tokens(month.unpriced_tokens)
                    ))
                    .into_any_element(),
            );
        }
        let by_project = Self::table(
            "usage-project",
            "By project",
            &projects,
            |k| match k {
                None => ("Outside projects".into(), true),
                Some(id) => (
                    repo_names
                        .get(&id.0)
                        .cloned()
                        .unwrap_or_else(|| id.0.clone()),
                    false,
                ),
            },
            |k| match k {
                None => "Outside projects".into(),
                Some(id) => repo_names
                    .get(&id.0)
                    .cloned()
                    .unwrap_or_else(|| id.0.clone()),
            },
            |_| false,
            &p,
        );
        let by_worktree = Self::table(
            "usage-worktree",
            "By worktree",
            &worktrees,
            |k| match k {
                None => ("Outside worktrees".into(), true),
                Some(id) => (wt_name(&id.0), false),
            },
            |k| match k {
                None => "Sessions whose directory is in no worktree of a project".into(),
                Some(id) => id.0.clone(),
            },
            |k| k.as_ref().is_some_and(|w| w.0 == active),
            &p,
        );
        out.push(
            div()
                .flex()
                .gap(px(12.))
                .when(!wide, |d| d.flex_col())
                .child(by_project)
                .child(by_worktree)
                .into_any_element(),
        );
        out.push(Self::sessions(&usage.sessions, &wt_name, now, &p, cx));
        out
    }
}

fn right(label: &'static str) -> AnyElement {
    div().text_right().child(label).into_any_element()
}

fn mono_right(text: String, color: Hsla) -> AnyElement {
    div()
        .text_right()
        .font_family(MONO_FONT)
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// `grid-cols-[minmax(0,1fr)_64px_64px_40px] gap-2 px-1.5 py-1`: the first
/// cell takes the rest; the others have fixed widths.
fn table_row(cells: Vec<(Option<f32>, AnyElement)>) -> gpui::Div {
    div()
        .flex()
        .gap(px(8.))
        .px(px(6.))
        .py(px(4.))
        .children(cells.into_iter().map(|(w, el)| match w {
            None => div().flex_1().min_w_0().child(el),
            Some(w) => div().flex_none().w(px(w)).child(el),
        }))
}

/// `grid-cols-[minmax(0,1fr)_96px_64px_64px_44px]`.
fn sessions_row(cells: Vec<AnyElement>) -> gpui::Div {
    let widths = [None, Some(96.), Some(64.), Some(64.), Some(44.)];
    table_row(widths.into_iter().zip(cells).collect())
}

impl Render for AgentUsagePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_active(cx);
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        let host = state.store.read(cx).host(&self.host_id).cloned();
        let view = state.usage.read(cx).view(&self.host_id).cloned();
        let usage = view.as_ref().and_then(|v| v.usage.clone());
        let error = view.as_ref().and_then(|v| v.error.clone());
        let wide = window.viewport_size().width >= px(1280.);
        let status = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .text_color(p.dim)
            .when_some(error.clone(), |d, e| {
                d.child(
                    titled("usage-error", e)
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_color(p.status_err_text)
                        .child(icon(IconName::TriangleAlert, 12., p.status_err_text))
                        .child("Not updating"),
                )
            })
            .when_some(usage.as_ref(), |d, u| d.child(Self::prices_note(u, &p)));
        let note = |s: String| {
            div()
                .py(px(8.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.faint)
                .child(s)
                .into_any_element()
        };
        let content: Vec<AnyElement> = match &usage {
            None => vec![note(if has_agent_usage(host.as_ref()) {
                error.unwrap_or_else(|| "Reading agent logs…".into())
            } else {
                format!(
                    "Agent usage needs civetd 0.4.5 or newer on {}",
                    host.as_ref()
                        .map_or(self.host_id.as_str(), |h| h.label.as_str())
                )
            })],
            Some(u) if u.sessions.is_empty() => vec![note(format!(
                "No Claude Code or Codex sessions in the last {USAGE_DAYS} days."
            ))],
            Some(u) => self.body(u, wide, cx),
        };
        div()
            .id("agent-usage")
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(radius::LG)
            .border_1()
            .border_color(p.border_subtle)
            .bg(panel_bg(&p))
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .gap_x(px(12.))
                    .gap_y(px(4.))
                    .child(
                        div()
                            .text_size(text::XS)
                            .line_height(text::XS_LINE)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.quiet)
                            .child("Agent usage"),
                    )
                    .child(status),
            )
            .children(content)
    }
}
