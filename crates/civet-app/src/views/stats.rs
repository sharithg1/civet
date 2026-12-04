//! StatsView.tsx: btop-style host stats. The title bar's indicator
//! ([`stats_indicator`]: CPU sparkline, CPU %, memory, and a warning when
//! memory or a disk is nearly full) and the view it opens over the work
//! area ([`StatsView`]): CPU (history and every core), memory, network,
//! disk I/O, filesystems, GPUs, what each worktree's processes use, then
//! agent token use and spend ([`super::agent_usage`]). Data comes from
//! [`crate::models::stats`] (the active worktree's host). Every chart is one
//! series in the chart hue; the status colours only mark trouble, always
//! next to a label.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use civet_proto::{HostStats, PaneId, ProcessUsage, StatsSample, WorktreeInfo};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FontWeight, Hsla, MouseMoveEvent, PathBuilder,
    Pixels, ScrollHandle, SharedString, Window, canvas, div, point, px, relative,
};

use super::agent_usage::{AgentUsagePanel, worktree_infos};
use super::chrome::{IconName, icon, titled, tooltip};
use crate::app_state::AppState;
use crate::logic::stats::{
    MAX_SAMPLES, UsageGroup, WARN_FRACTION, format_bytes, format_permille, format_rate,
    format_uptime, group_by_worktree, warnings,
};
use crate::logic::worktree_view::{
    Pane, agent_name, compact_worktree_name, pane_what, worktree_branch,
};
use crate::models::stats::has_host_stats;
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// Samples in the indicator's sparkline (one minute at 2 s).
pub const INDICATOR_SAMPLES: usize = 30;

/// `chart-2` (Tailwind blue-500), the one series hue.
pub fn chart_color() -> Hsla {
    kit::theme::hex(0x2b7fff)
}

/// `bg-card/40`, the panels' background.
pub fn panel_bg(p: &Palette) -> Hsla {
    p.card.opacity(0.4)
}

// ---------------------------------------------------------------------------
// Title bar indicator
// ---------------------------------------------------------------------------

/// The title bar's content width (`@container`): the window less the open
/// side panels and the row's padding.
fn title_bar_width(window: &Window, cx: &App) -> f32 {
    let state = AppState::global(cx);
    let layout = state.layout.read(cx);
    let prefs = state.prefs.read(cx).get();
    let mut w = f32::from(window.viewport_size().width) - 20.;
    if layout.sidebar_open {
        w -= prefs.sidebar_width_px() as f32;
    }
    if layout.right_panel_open {
        w -= prefs.right_panel_width_px() as f32;
    }
    w
}

/// `StatsIndicator`: the right end of the title bar; toggles the stats
/// view. None until stats arrive, and when Settings turns it off
/// (`showHostStats`).
pub fn stats_indicator(window: &Window, cx: &App) -> Option<AnyElement> {
    let state = AppState::global(cx).clone();
    let store = state.store.read(cx);
    let host_id = store.active.as_ref()?.host_id.clone();
    let prefs = state.prefs.read(cx).get();
    if !prefs.show_host_stats || !has_host_stats(store.host(&host_id)) {
        return None;
    }
    let stats = state.stats.read(cx).view(&host_id)?.stats.as_ref()?;
    let latest = stats.samples.last()?;
    let open = state.layout.read(cx).stats_open;
    let p = cx.palette().clone();
    let warn = warnings(stats);
    let cpu: Vec<f64> = stats
        .samples
        .iter()
        .rev()
        .take(INDICATOR_SAMPLES)
        .rev()
        .map(|s| f64::from(s.cpu))
        .collect();
    let mut tip = vec![
        format!(
            "CPU {} · load {:.2}",
            format_permille(latest.cpu.into()),
            f64::from(stats.load[0]) / 100.
        ),
        format!(
            "Memory {} of {}",
            format_bytes(latest.mem_used),
            format_bytes(stats.mem_total)
        ),
    ];
    tip.extend(warn.iter().map(|w| format!("⚠ {w}")));
    tip.push(
        if open {
            "Hide host stats"
        } else {
            "Show host stats"
        }
        .into(),
    );
    let width = title_bar_width(window, cx);
    let (numbers, warn_text) = (width >= 768., width >= 576.);
    let layout = state.layout.clone();
    let el = div()
        .id("stats-indicator")
        .debug_selector(|| "stats-indicator".into())
        .flex()
        .flex_none()
        .h(px(28.))
        .cursor_pointer()
        .items_center()
        .gap(px(6.))
        .rounded(radius::MD)
        .px(px(8.))
        .font_family(MONO_FONT)
        .text_size(text::XS)
        .line_height(text::XS_LINE)
        .tooltip(tooltip(tip.join("\n")))
        .map(|d| {
            if open {
                d.bg(p.card).text_color(p.body)
            } else {
                d.text_color(p.quiet)
                    .hover(|s| s.bg(p.hover).text_color(p.soft))
            }
        })
        .on_click(move |_, _, cx| {
            layout.update(cx, |l, cx| {
                let open = l.stats_open;
                l.set_stats_open(!open, cx);
            });
        })
        .when(numbers, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(prefs.host_stats_sparkline, |d| {
                        d.child(div().flex_none().h(px(14.)).w(px(36.)).child(sparkline(
                            cpu,
                            INDICATOR_SAMPLES,
                            1000.,
                            None,
                        )))
                    })
                    .child(
                        div()
                            .w(px(32.))
                            .text_right()
                            .child(format_permille(latest.cpu.into())),
                    )
                    .child(div().text_color(p.dim).child("·"))
                    .child(format_bytes(latest.mem_used)),
            )
        })
        .map(|d| match warn.first() {
            Some(w) => d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_color(p.status_err_text)
                    .child(icon(IconName::TriangleAlert, 12., p.status_err_text))
                    .when(warn_text, |d| {
                        d.child(div().whitespace_nowrap().child(w.clone()))
                    }),
            ),
            None if !numbers => d.child(icon(IconName::Activity, 14., p.quiet)),
            None => d,
        });
    Some(el.into_any_element())
}

// ---------------------------------------------------------------------------
// Charts
// ---------------------------------------------------------------------------

/// Paints `Sparkline`: line + soft area, newest at the right edge; `slots`
/// fixes the time span so a short history fills from the right instead of
/// stretching.
fn paint_sparkline(b: Bounds<Pixels>, values: &[f64], slots: usize, max: f64, window: &mut Window) {
    if values.len() < 2 {
        return;
    }
    let color = chart_color();
    let top = max.max(1.);
    let offset = slots.saturating_sub(values.len());
    let span = slots.saturating_sub(1).max(1) as f32;
    let (x0, y0) = (f32::from(b.origin.x), f32::from(b.origin.y));
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let pts: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let y = 100. - (v.min(top) / top) as f32 * 98. - 1.;
            point(
                px(x0 + w * (offset + i) as f32 / span),
                px(y0 + h * y / 100.),
            )
        })
        .collect();
    let bottom = px(y0 + h);
    let mut area = PathBuilder::fill();
    area.move_to(pts[0]);
    for pt in &pts[1..] {
        area.line_to(*pt);
    }
    area.line_to(point(pts[pts.len() - 1].x, bottom));
    area.line_to(point(pts[0].x, bottom));
    area.close();
    if let Ok(path) = area.build() {
        window.paint_path(path, color.opacity(0.16));
    }
    let mut line = PathBuilder::stroke(px(1.5));
    line.move_to(pts[0]);
    for pt in &pts[1..] {
        line.line_to(*pt);
    }
    if let Ok(path) = line.build() {
        window.paint_path(path, color);
    }
}

type BoundsMap = Rc<RefCell<HashMap<SharedString, Bounds<Pixels>>>>;

/// A sparkline filling its parent; `track` records its bounds under a key
/// (for the hover crosshair).
fn sparkline(
    values: Vec<f64>,
    slots: usize,
    max: f64,
    track: Option<(BoundsMap, SharedString)>,
) -> impl IntoElement {
    canvas(
        move |b, _, _| {
            if let Some((map, key)) = track {
                map.borrow_mut().insert(key, b);
            }
        },
        move |b, (), window, _| paint_sparkline(b, &values, slots, max, window),
    )
    .size_full()
}

/// "45s", "2m", "2m 5s".
pub fn format_age(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let (m, s) = (secs / 60, secs % 60);
    if s > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{m}m")
    }
}

/// `Meter`: horizontal fill; the status colour from [`WARN_FRACTION`].
fn meter(fraction: f64, p: &Palette) -> AnyElement {
    let f = fraction.clamp(0., 1.);
    let warn = f >= WARN_FRACTION;
    div()
        .h(px(6.))
        .w_full()
        .overflow_hidden()
        .rounded_full()
        .bg(p.field)
        .child(
            div()
                .h_full()
                .w(relative(f as f32))
                .rounded_full()
                .bg(if warn { p.destructive } else { chart_color() }),
        )
        .into_any_element()
}

/// `LabeledMeter`.
fn labeled_meter(label: &str, used: u64, total: u64, p: &Palette) -> AnyElement {
    let f = if total > 0 {
        used as f64 / total as f64
    } else {
        0.
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(8.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .font_family(MONO_FONT)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(p.soft)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(4.))
                        .text_color(p.faint)
                        .when(f >= WARN_FRACTION, |d| {
                            d.child(icon(IconName::TriangleAlert, 12., p.status_err_text))
                        })
                        .child(format!("{} / {}", format_bytes(used), format_bytes(total)))
                        .child(
                            div()
                                .w(px(36.))
                                .text_right()
                                .text_color(p.soft)
                                .child(format!("{}%", (f * 100.).round())),
                        ),
                ),
        )
        .child(meter(f, p))
        .into_any_element()
}

/// `Panel`.
fn panel(title: &str, value: Option<AnyElement>, p: &Palette) -> gpui::Div {
    let selector = format!("stats-panel-{title}");
    div()
        .debug_selector(move || selector)
        .flex()
        .min_w_0()
        .flex_col()
        .gap(px(10.))
        .rounded(radius::LG)
        .border_1()
        .border_color(p.border_subtle)
        .bg(panel_bg(p))
        .p(px(12.))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(text::XS)
                        .line_height(text::XS_LINE)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.quiet)
                        .child(title.to_owned()),
                )
                .children(value.map(|v| {
                    div()
                        .font_family(MONO_FONT)
                        .text_size(text::SM)
                        .line_height(text::SM_LINE)
                        .text_color(p.body)
                        .child(v)
                })),
        )
}

/// `paneKinds`: "Claude ×2 · Terminal", busiest kind first.
pub fn pane_kinds(panes: &[Option<&Pane>]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for p in panes {
        let kind = match p {
            Some(p) if p.agent.is_some() => agent_name(p),
            _ => "Terminal".into(),
        };
        match counts.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((kind, 1)),
        }
    }
    counts
        .into_iter()
        .map(|(k, n)| if n > 1 { format!("{k} ×{n}") } else { k })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A rate panel's series: its label and value.
type RateSeries = (&'static str, fn(&StatsSample) -> u64);

/// A history chart's series.
struct Series {
    /// Hover state key.
    key: SharedString,
    values: Vec<u64>,
    /// None: scale to the largest value shown.
    max: Option<f64>,
    format: fn(u64) -> String,
    height: f32,
}

fn fmt_permille(v: u64) -> String {
    format_permille(u32::try_from(v).unwrap_or(u32::MAX))
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// The stats view of the active worktree's host.
pub struct StatsView {
    /// Hovered sample index per chart.
    hover: HashMap<SharedString, usize>,
    bounds: BoundsMap,
    /// Process groups opened or closed by hand (the active one starts open).
    toggled: HashMap<String, bool>,
    usage: Entity<AgentUsagePanel>,
    scroll: ScrollHandle,
}

impl std::fmt::Debug for StatsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatsView")
            .field("hover", &self.hover)
            .finish_non_exhaustive()
    }
}

impl StatsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        if let Some(state) = AppState::try_global(cx).cloned() {
            cx.observe(&state.stats.clone(), |_, _, cx| cx.notify())
                .detach();
            cx.observe(&state.store.clone(), |_, _, cx| cx.notify())
                .detach();
        }
        Self {
            hover: HashMap::new(),
            bounds: Rc::default(),
            toggled: HashMap::new(),
            usage: cx.new(AgentUsagePanel::new),
            scroll: ScrollHandle::new(),
        }
    }

    /// The agent usage panel (tests).
    pub fn usage_panel(&self) -> &Entity<AgentUsagePanel> {
        &self.usage
    }

    /// Whether a process group is expanded.
    pub fn group_open(&self, key: &str, active: &str) -> bool {
        self.toggled.get(key).copied().unwrap_or(key == active)
    }

    /// Opens or closes a process group.
    pub fn toggle_group(&mut self, key: &str, active: &str, cx: &mut Context<Self>) {
        let open = self.group_open(key, active);
        self.toggled.insert(key.to_owned(), !open);
        cx.notify();
    }

    /// Hovers sample `i` of a chart (tests).
    pub fn set_hover(&mut self, chart: &str, i: Option<usize>, cx: &mut Context<Self>) {
        match i {
            Some(i) => self.hover.insert(chart.to_owned().into(), i),
            None => self.hover.remove(chart),
        };
        cx.notify();
    }

    /// `HistoryChart`: hover crosshair that reads out the value and its age.
    fn history_chart(
        &self,
        series: Series,
        samples: &[StatsSample],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Series {
            key,
            values,
            max,
            format,
            height,
        } = series;
        let top =
            max.unwrap_or_else(|| values.iter().copied().max().unwrap_or(0).max(1) as f64 * 1.15);
        let offset = MAX_SAMPLES.saturating_sub(values.len());
        let hover = self.hover.get(&key).copied().filter(|i| *i < values.len());
        let span = MAX_SAMPLES.saturating_sub(1).max(1) as f32;
        let readout = hover.map(|i| {
            let age = match (samples.get(i), samples.last()) {
                (Some(h), Some(n)) => {
                    ((n.at_ms.saturating_sub(h.at_ms)) as f64 / 1000.).round() as u64
                }
                _ => 0,
            };
            let frac = (offset + i) as f32 / span;
            let when = if age < 2 {
                "now".to_owned()
            } else {
                format!("{} ago", format_age(age))
            };
            (frac, format(values[i]), when)
        });
        let bounds = self.bounds.clone();
        let (k1, k2) = (key.clone(), key.clone());
        let n = values.len();
        let floats: Vec<f64> = values.iter().map(|v| *v as f64).collect();
        div()
            .id(SharedString::from(format!("chart-{key}")))
            .relative()
            .w_full()
            .h(px(height))
            .rounded(radius::SM)
            .bg(p.field)
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let Some(b) = this.bounds.borrow().get(&k1).copied() else {
                    return;
                };
                let w = f32::from(b.size.width).max(1.);
                let x = f32::from(e.position.x - b.origin.x) / w;
                let slot = (x * span).round() as i64;
                let i = slot - offset as i64;
                let next = (i >= 0 && (i as usize) < n).then_some(i as usize);
                if this.hover.get(&k1).copied() != next {
                    match next {
                        Some(i) => this.hover.insert(k1.clone(), i),
                        None => this.hover.remove(&k1),
                    };
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                if !*on && this.hover.remove(&k2).is_some() {
                    cx.notify();
                }
            }))
            .child(div().absolute().inset_0().child(sparkline(
                floats,
                MAX_SAMPLES,
                top,
                Some((bounds, key)),
            )))
            .when_some(readout, |d, (frac, value, when)| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(frac))
                        .w(px(1.))
                        .bg(p.border_strong),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(-28.))
                        .map(|d| {
                            if frac * span / MAX_SAMPLES as f32 > 0.6 {
                                d.right(relative(1. - frac))
                            } else {
                                d.left(relative(frac))
                            }
                        })
                        .flex()
                        .rounded(radius::SM)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.popover)
                        .px(px(6.))
                        .py(px(2.))
                        .text_size(text::XS)
                        .line_height(text::XS_LINE)
                        .whitespace_nowrap()
                        .text_color(p.body)
                        .shadow_lg()
                        .child(div().font_family(MONO_FONT).child(value))
                        .child(div().text_color(p.faint).child(format!("\u{a0}· {when}"))),
                )
            })
            .into_any_element()
    }

    fn cpu_panel(&self, s: &HostStats, latest: &StatsSample, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let chart = self.history_chart(
            Series {
                key: "cpu".into(),
                values: s.samples.iter().map(|x| u64::from(x.cpu)).collect(),
                max: Some(1000.),
                format: fmt_permille,
                height: 64.,
            },
            &s.samples,
            &p,
            cx,
        );
        let cores = s.cores.iter().enumerate().map(|(i, c)| {
            div()
                .id(("core", i))
                .flex()
                .h_full()
                .min_w(px(1.))
                .flex_1()
                .items_end()
                .rounded(px(2.))
                .bg(p.field)
                .tooltip(tooltip(format!(
                    "Core {i}: {}",
                    format_permille(u32::from(*c))
                )))
                .child(
                    div()
                        .w_full()
                        .h(relative((f32::from(*c) / 1000.).min(1.)))
                        .rounded(px(2.))
                        .bg(chart_color()),
                )
        });
        panel(
            "CPU",
            Some(format_permille(latest.cpu.into()).into_any_element()),
            &p,
        )
        .child(chart)
        .child(
            div()
                .flex()
                .h(px(32.))
                .items_end()
                .gap(px(1.))
                .children(cores),
        )
        .into_any_element()
    }

    fn memory_panel(
        &self,
        s: &HostStats,
        latest: &StatsSample,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let chart = self.history_chart(
            Series {
                key: "mem".into(),
                values: s.samples.iter().map(|x| x.mem_used).collect(),
                max: Some(s.mem_total as f64),
                format: format_bytes,
                height: 64.,
            },
            &s.samples,
            &p,
            cx,
        );
        let value = div()
            .flex()
            .child(format_bytes(latest.mem_used))
            .child(
                div()
                    .text_color(p.faint)
                    .child(format!("\u{a0}/ {}", format_bytes(s.mem_total))),
            )
            .into_any_element();
        panel("Memory", Some(value), &p)
            .child(chart)
            .child(labeled_meter("Memory", latest.mem_used, s.mem_total, &p))
            .when(s.swap_total > 0, |d| {
                d.child(labeled_meter("Swap", latest.swap_used, s.swap_total, &p))
            })
            .into_any_element()
    }

    /// `RatePanel`: two rates as small multiples on one shared scale.
    fn rate_panel(
        &self,
        title: &str,
        key: &str,
        samples: &[StatsSample],
        series: [RateSeries; 2],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let latest = samples.last();
        let max = series
            .iter()
            .flat_map(|(_, f)| samples.iter().map(f))
            .max()
            .unwrap_or(0)
            .max(1000) as f64
            * 1.15;
        let mut el = panel(title, None, &p);
        for (i, (label, f)) in series.into_iter().enumerate() {
            let chart = self.history_chart(
                Series {
                    key: format!("{key}-{i}").into(),
                    values: samples.iter().map(f).collect(),
                    max: Some(max),
                    format: format_rate,
                    height: 40.,
                },
                samples,
                &p,
                cx,
            );
            el =
                el.child(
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
                                .child(div().text_color(p.faint).child(label.to_owned()))
                                .child(div().font_family(MONO_FONT).text_color(p.soft).child(
                                    latest.map_or_else(|| "–".into(), |l| format_rate(f(l))),
                                )),
                        )
                        .child(chart),
                );
        }
        el.into_any_element()
    }

    fn disks_panel(s: &HostStats, p: &Palette) -> AnyElement {
        panel("Disks", None, p)
            .when(s.disks.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(text::XS)
                        .line_height(text::XS_LINE)
                        .text_color(p.faint)
                        .child("No local disks found."),
                )
            })
            .children(
                s.disks.iter().map(|d| {
                    labeled_meter(&d.mount, d.total.saturating_sub(d.available), d.total, p)
                }),
            )
            .into_any_element()
    }

    fn gpu_panel(&self, s: &HostStats, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let latest = s.samples.last();
        let many = s.gpus.len() > 1;
        let mut el = panel(if many { "GPUs" } else { "GPU" }, None, &p);
        for (i, g) in s.gpus.iter().enumerate() {
            let values: Vec<u64> = s
                .samples
                .iter()
                .map(|x| u64::from(x.gpus.get(i).copied().unwrap_or(0)))
                .collect();
            let chart = self.history_chart(
                Series {
                    key: format!("gpu-{i}").into(),
                    values,
                    max: Some(1000.),
                    format: fmt_permille,
                    height: 40.,
                },
                &s.samples,
                &p,
                cx,
            );
            let now = latest.and_then(|l| l.gpus.get(i).copied()).unwrap_or(0);
            el = el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .text_size(text::XS)
                            .line_height(text::XS_LINE)
                            .child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(p.soft)
                                    .when(many, |d| {
                                        d.child(
                                            div().text_color(p.faint).child(format!("{i} ·\u{a0}")),
                                        )
                                    })
                                    .child(g.name.clone()),
                            )
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_color(p.soft)
                                    .child(format_permille(now.into())),
                            ),
                    )
                    .child(chart)
                    .child(labeled_meter("Memory", g.mem_used, g.mem_total, &p)),
            );
        }
        el.into_any_element()
    }

    /// `ProcessesPanel`: processes by worktree.
    fn processes_panel(
        &self,
        host_id: &str,
        active: &str,
        processes: &[ProcessUsage],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = cx.palette().clone();
        let groups = group_by_worktree(processes);
        let state = AppState::global(cx).clone();
        let (info, panes) = {
            let store = state.store.read(cx);
            (
                worktree_infos(store, host_id),
                store.panes.get(host_id).cloned().unwrap_or_default(),
            )
        };
        let head = div()
            .flex()
            .items_baseline()
            .justify_between()
            .gap(px(8.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.quiet)
                    .child("By worktree"),
            )
            .child(div().text_color(p.dim).child("CPU in % of one core"));
        let body = if groups.is_empty() {
            div()
                .py(px(8.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.faint)
                .child("Measuring processes…")
                .into_any_element()
        } else {
            let header = proc_row(vec![
                div().child("Worktree").into_any_element(),
                div().text_right().child("CPU").into_any_element(),
                div().text_right().child("Memory").into_any_element(),
                div().text_right().child("Procs").into_any_element(),
            ])
            .border_b_1()
            .border_color(p.border_subtle)
            .py(px(4.))
            .text_color(p.dim);
            let mut rows: Vec<AnyElement> = vec![header.into_any_element()];
            for (gi, g) in groups.iter().enumerate() {
                let key = g.worktree.as_ref().map(|w| w.0.clone()).unwrap_or_default();
                let open = self.group_open(&key, active);
                rows.push(self.group_row(gi, g, &key, active, open, &info, &panes, &p, cx));
                if open {
                    rows.extend(g.processes.iter().map(|x| process_row(x, &p)));
                }
            }
            div()
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .children(rows)
                .into_any_element()
        };
        div()
            .id("processes")
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(radius::LG)
            .border_1()
            .border_color(p.border_subtle)
            .bg(panel_bg(&p))
            .p(px(12.))
            .child(head)
            .child(body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn group_row(
        &self,
        gi: usize,
        g: &UsageGroup,
        key: &str,
        active: &str,
        open: bool,
        info: &HashMap<String, WorktreeInfo>,
        panes: &std::collections::BTreeMap<PaneId, Pane>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = match &g.worktree {
            Some(w) => match info.get(&w.0) {
                Some(wt) => compact_worktree_name(&worktree_branch(wt), 32),
                None => w.0.rsplit('/').next().unwrap_or(&w.0).to_owned(),
            },
            None => "Other processes".into(),
        };
        let is_active = g.worktree.as_ref().is_some_and(|w| w.0 == active);
        let ps: Vec<Option<&Pane>> = g.panes.iter().map(|id| panes.get(id)).collect();
        let kinds = pane_kinds(&ps);
        let what = ps
            .iter()
            .map(|p| pane_what(*p).text)
            .collect::<Vec<_>>()
            .join("\n");
        let title = g
            .worktree
            .as_ref()
            .map_or_else(|| "Processes in no Civet pane".to_owned(), |w| w.0.clone());
        let (k, a) = (key.to_owned(), active.to_owned());
        let hover = p.hover;
        proc_row(vec![
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                // `ChevronRight … open && 'rotate-90'`: one icon, turned.
                .child(icon(IconName::ChevronRight, 12., p.dim).when(open, |i| {
                    i.rotate(gpui::radians(std::f32::consts::FRAC_PI_2))
                }))
                .child(
                    div()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_color(if g.worktree.is_some() { p.body } else { p.soft })
                        .child(name),
                )
                .when(is_active, |d| {
                    d.child(div().flex_none().text_color(p.dim).child("this worktree"))
                })
                .when(!kinds.is_empty(), |d| {
                    d.child(
                        titled(("proc-kinds", gi), what)
                            .min_w_0()
                            .truncate()
                            .text_color(p.faint)
                            .child(kinds),
                    )
                })
                .into_any_element(),
            mono(
                format_permille(u32::try_from(g.cpu).unwrap_or(u32::MAX)),
                p.soft,
            ),
            mono(format_bytes(g.mem), p.soft),
            mono(g.processes.len().to_string(), p.faint),
        ])
        .id(("proc-group", gi))
        .debug_selector(move || format!("proc-group-{gi}"))
        .cursor_pointer()
        .items_center()
        .py(px(6.))
        .rounded(radius::SM)
        .hover(move |s| s.bg(hover))
        .when(is_active, |d| d.bg(p.hover))
        .tooltip(tooltip(title))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&k, &a, cx)))
        .into_any_element()
    }
}

fn mono(text: String, color: Hsla) -> AnyElement {
    div()
        .text_right()
        .font_family(MONO_FONT)
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// `grid-cols-[minmax(0,1fr)_64px_72px_40px] gap-2 px-1.5`.
fn proc_row(cells: Vec<AnyElement>) -> gpui::Div {
    let widths = [None, Some(64.), Some(72.), Some(40.)];
    div()
        .flex()
        .gap(px(8.))
        .px(px(6.))
        .children(widths.into_iter().zip(cells).map(|(w, el)| match w {
            None => div().flex_1().min_w_0().child(el),
            Some(w) => div().flex_none().w(px(w)).child(el),
        }))
}

fn process_row(x: &ProcessUsage, p: &Palette) -> AnyElement {
    proc_row(vec![
        div()
            .flex()
            .min_w_0()
            .gap(px(8.))
            .pl(px(18.))
            .font_family(MONO_FONT)
            .child(
                div()
                    .flex_none()
                    .w(px(48.))
                    .text_right()
                    .text_color(p.dim)
                    .child(x.pid.to_string()),
            )
            .child(div().flex_none().text_color(p.soft).child(x.name.clone()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(p.faint)
                    .child(x.command.clone()),
            )
            .into_any_element(),
        mono(format_permille(x.cpu), p.quiet),
        mono(format_bytes(x.mem), p.quiet),
        div().into_any_element(),
    ])
    .id(SharedString::from(format!("proc-{}", x.pid)))
    .debug_selector({
        let pid = x.pid;
        move || format!("proc-{pid}")
    })
    .py(px(2.))
    .tooltip(tooltip(x.command.clone()))
    .into_any_element()
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        let (host_id, worktree) = match state.store.read(cx).active.as_ref() {
            Some(a) => (a.host_id.clone(), a.worktree.clone()),
            None => (String::new(), String::new()),
        };
        let host = state.store.read(cx).host(&host_id).cloned();
        let view = state.stats.read(cx).view(&host_id).cloned();
        let stats = view.as_ref().and_then(|v| v.stats.clone());
        let latest = stats.as_ref().and_then(|s| s.samples.last().cloned());
        let label = host
            .as_ref()
            .map_or_else(|| host_id.clone(), |h| h.label.clone());
        let (Some(s), Some(latest)) = (stats, latest) else {
            return div()
                .id("stats-view")
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_size(text::SM)
                .line_height(text::SM_LINE)
                .text_color(p.quiet)
                .child(if has_host_stats(host.as_ref()) {
                    "Measuring…".to_owned()
                } else {
                    format!("Host stats need civetd 0.2.1 or newer on {label}")
                })
                .into_any_element();
        };
        let error = view.and_then(|v| v.error);
        let wide = window.viewport_size().width >= px(1280.);
        let header = div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .text_color(p.faint)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(icon(IconName::Activity, 14., p.quiet))
                    .child(label),
            )
            .child(format!("up {}", format_uptime(s.uptime_secs)))
            .child(div().font_family(MONO_FONT).child(format!(
                    "load {}",
                    s.load
                        .iter()
                        .map(|l| format!("{:.2}", f64::from(*l) / 100.))
                        .collect::<Vec<_>>()
                        .join(" ")
                )))
            .child(format!(
                "{} cores · {}",
                s.cores.len(),
                format_bytes(s.mem_total)
            ))
            .when_some(error, |d, e| {
                d.child(
                    titled("stats-error", e)
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_color(p.status_err_text)
                        .child(icon(IconName::TriangleAlert, 12., p.status_err_text))
                        .child("Not updating"),
                )
            });
        let mut panels = vec![
            self.cpu_panel(&s, &latest, cx),
            self.memory_panel(&s, &latest, cx),
            self.rate_panel(
                "Network",
                "net",
                &s.samples,
                [("Received", |x| x.net_rx), ("Sent", |x| x.net_tx)],
                cx,
            ),
            self.rate_panel(
                "Disk I/O",
                "disk",
                &s.samples,
                [("Read", |x| x.disk_read), ("Written", |x| x.disk_write)],
                cx,
            ),
            Self::disks_panel(&s, &p),
        ];
        if !s.gpus.is_empty() {
            panels.push(self.gpu_panel(&s, cx));
        }
        let processes = self.processes_panel(&host_id, &worktree, &s.processes, cx);
        // `CIVET_DEV_STATS_SCROLL=bottom` (feature `dev-hooks`): keeps the
        // view scrolled to the end, for review shots of the agent usage
        // (kit's input driver has no scroll command).
        #[cfg(feature = "dev-hooks")]
        if std::env::var("CIVET_DEV_STATS_SCROLL").is_ok_and(|v| v == "bottom") {
            self.scroll.scroll_to_bottom();
        }
        div()
            .id("stats-view")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .px(px(16.))
                    .pt(px(8.))
                    .pb(px(24.))
                    .child(header)
                    .child(
                        div()
                            .grid()
                            .grid_cols(if wide { 2 } else { 1 })
                            .gap(px(12.))
                            .children(panels),
                    )
                    .child(processes)
                    .child(self.usage.clone()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use civet_proto::PaneInfo;

    use super::*;
    use crate::logic::worktree_view::tests::pane;

    #[test]
    fn formats_a_samples_age() {
        assert_eq!(format_age(5), "5s");
        assert_eq!(format_age(59), "59s");
        assert_eq!(format_age(60), "1m");
        assert_eq!(format_age(125), "2m 5s");
    }

    #[test]
    fn names_what_runs_in_a_worktrees_panes() {
        let agent = |id: u64, a: &str| {
            let mut p = pane(id);
            p.info = PaneInfo {
                agent: Some(a.into()),
                ..p.info
            };
            p
        };
        let (c1, c2, x, t) = (
            agent(1, "claude"),
            agent(2, "claude"),
            agent(3, "codex"),
            pane(4),
        );
        assert_eq!(
            pane_kinds(&[Some(&c1), Some(&t), Some(&c2), Some(&x), None]),
            "Claude ×2 · Terminal ×2 · Codex"
        );
        assert_eq!(pane_kinds(&[]), "");
    }
}
