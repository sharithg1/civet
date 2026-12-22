//! Running servers in the title bar (threads view): the pill that says
//! whether the thread on screen is the live one, and its panel, where the
//! servers run, switch here, stop and say what is wrong
//! (`models::servers`). The sidebar's parts too: the live thread's mark and
//! the row that leads back to it.

use gpui::prelude::*;
use gpui::{AnyElement, App, Div, FontWeight, Hsla, SharedString, Stateful, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::spinner::Spinner;
use gpui_component::{Disableable as _, Sizable as _};

use super::chrome::{self, IconName, icon, icon_button, kbd};
use crate::app_state::AppState;
use crate::logic::servers::{
    Part, Phase, Row, ServerKind, Step, StepState, Tone, dirty_text, other_ports_text,
};
use crate::models::layout::{SettingsPage, WorktreeRef};
use crate::models::servers::{RunMode, Servers, ServersView};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// How many of the edited files the panel names.
const FILES_SHOWN: usize = 6;

fn tone_color(tone: Tone, p: &Palette) -> Hsla {
    match tone {
        Tone::Off => p.faint,
        Tone::Ok => p.status_ok,
        Tone::Busy => p.status_run,
        Tone::Warn => p.status_wait,
        Tone::Bad => p.status_err_text,
    }
}

fn dot(tone: Tone, p: &Palette) -> Div {
    div()
        .flex_none()
        .size(px(6.))
        .rounded_full()
        .bg(tone_color(tone, p))
}

fn update(cx: &mut App, f: impl FnOnce(&mut Servers, &mut gpui::Context<Servers>)) {
    if let Some(s) = AppState::try_global(cx).cloned() {
        s.servers.update(cx, f);
    }
}

/// Settings › Projects, the project's servers open.
fn open_settings(host_id: &str, repo: &str, cx: &mut App) {
    let Some(s) = AppState::try_global(cx).cloned() else {
        return;
    };
    s.servers.update(cx, |v, cx| {
        v.to_edit = Some((host_id.to_owned(), repo.to_owned()));
        v.set_panel_open(false, cx);
    });
    s.layout
        .update(cx, |l, cx| l.set_settings(Some(SettingsPage::Projects), cx));
}

/// The pill with its panel; None where servers don't apply.
pub fn servers_pill(target: &WorktreeRef, cx: &App) -> Option<AnyElement> {
    let state = AppState::try_global(cx)?;
    let servers = state.servers.read(cx);
    let view = servers.view(target, cx)?;
    let p = cx.palette();
    let pill = view.phase.pill(view.port);
    let lead = match pill.tone {
        Tone::Off => icon(IconName::Play, 12., p.quiet).into_any_element(),
        Tone::Busy => Spinner::new()
            .xsmall()
            .color(p.status_run)
            .into_any_element(),
        t => dot(t, p).into_any_element(),
    };
    let label = pill.label;
    let trigger = Button::new("servers-pill")
        .outline()
        .debug_selector(|| "servers-pill".into())
        .h(px(28.))
        .px(px(9.))
        .rounded(radius::MD)
        .border_color(p.border)
        .bg(gpui::transparent_black())
        .text_color(p.soft)
        .tooltip("Servers for this thread (⌥R)")
        .child(
            div()
                .debug_selector(move || format!("servers-pill:{label}"))
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(text::SM)
                .child(lead)
                .child(label)
                .children(pill.port.map(|n| {
                    div()
                        .font_family(MONO_FONT)
                        .text_size(text::XS)
                        .text_color(p.quiet)
                        .child(format!(":{n}"))
                }))
                .child(icon(IconName::ChevronDown, 12., p.dim)),
        );
    Some(
        div()
            .flex_none()
            .mr(px(4.))
            // The bar's empty parts drag the window.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Popover::new("servers-popover")
                    .anchor(gpui::Anchor::TopRight)
                    .offset(px(6.))
                    .w(px(420.))
                    .p_0()
                    .open(servers.panel_open)
                    .on_open_change(|open, _, cx| {
                        let open = *open;
                        update(cx, |s, cx| s.set_panel_open(open, cx));
                    })
                    .trigger(trigger)
                    .content(move |_, _, cx| panel(&view, cx)),
            )
            .into_any_element(),
    )
}

fn row(r: &Row, clickable: bool, p: &Palette) -> Stateful<Div> {
    let (name, glyph) = match r.part {
        Part::Server(ServerKind::Backend) => ("Backend", IconName::Server),
        Part::Sync => ("Sync", IconName::ArrowRightLeft),
        Part::Server(ServerKind::Ui) => ("UI", IconName::Globe),
    };
    let hover = p.hover;
    let state = r.state.label();
    div()
        .id(name)
        .debug_selector(move || format!("servers-row:{name}:{state}"))
        .h(px(34.))
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(8.))
        .rounded(radius::MD)
        .when(clickable, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(chrome::tooltip("Show its log"))
        })
        .child(icon(glyph, 14., p.quiet))
        .child(div().flex_none().w(px(60.)).text_color(p.body).child(name))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(text::XS)
                .text_color(p.quiet)
                .child(r.detail.clone()),
        )
        .child(dot(r.state.tone(), p))
        .child(
            div()
                .flex_none()
                .text_size(text::XS)
                .text_color(tone_color(r.state.tone(), p))
                .child(state),
        )
}

fn steps(steps: &[Step], p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(8.))
        .py(px(6.))
        .children(steps.iter().map(|s| {
            let glyph = match s.state {
                StepState::Done => icon(IconName::Check, 14., p.status_ok).into_any_element(),
                StepState::Running => Spinner::new()
                    .xsmall()
                    .color(p.status_run)
                    .into_any_element(),
                StepState::Failed => icon(IconName::X, 14., p.status_err_text).into_any_element(),
                StepState::Todo => div()
                    .size(px(8.))
                    .rounded_full()
                    .border_1()
                    .border_color(p.border_strong)
                    .into_any_element(),
            };
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .text_color(if s.state == StepState::Todo {
                    p.dim
                } else {
                    p.body
                })
                .child(
                    div()
                        .flex_none()
                        .size(px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(glyph),
                )
                .child(div().min_w_0().truncate().child(s.label.clone()))
        }))
}

fn button(id: &'static str, label: impl Into<SharedString>, primary: bool) -> Button {
    let b = Button::new(id)
        .debug_selector(move || id.into())
        .label(label)
        .h(px(28.));
    if primary { b.primary() } else { b.outline() }
}

fn panel(v: &ServersView, cx: &App) -> AnyElement {
    let p = cx.palette();
    let phase = v.phase.clone();
    let (live, switching) = AppState::try_global(cx)
        .and_then(|s| s.servers.read(cx).live(cx))
        .map_or((false, false), |l| {
            let here = l.is(&v.target.host_id, &v.target.worktree);
            (here, !here)
        });
    let run = |id, label: &'static str, primary, mode| {
        let t = v.target.clone();
        button(id, label, primary).on_click(move |_, _, cx| {
            let t = t.clone();
            update(cx, |s, cx| s.run(t, mode, cx));
        })
    };
    let stop = || {
        button("servers-stop", "Stop", false).on_click(|_, _, cx| update(cx, |s, cx| s.stop(cx)))
    };
    // The ports a server opened instead: the settings can follow it.
    let use_ports = || {
        let (kind, ports) = v.other_ports.clone()?;
        let buttons = ports.into_iter().take(3).map(move |port| {
            let t = v.target.clone();
            Button::new(("servers-use-port", usize::from(port)))
                .debug_selector(move || format!("servers-use-port:{port}"))
                .label(format!("Use port {port}"))
                .h(px(28.))
                .primary()
                .on_click(move |_, _, cx| update(cx, |s, cx| s.use_port(&t, kind, port, cx)))
        });
        Some(buttons.collect::<Vec<_>>())
    };
    let mut message: Option<(SharedString, Hsla)> = None;
    let mut buttons: Vec<Button> = Vec::new();
    let mut shortcut = false;
    let mut list: Option<Div> = None;
    let mut below: Option<AnyElement> = None;
    match &phase {
        Phase::NoConfig => {
            message = Some(("No servers set up for this project yet.".into(), p.quiet));
            let (h, r) = (v.target.host_id.clone(), v.repo.clone());
            buttons.push(
                button("servers-setup", "Set up servers", true)
                    .on_click(move |_, _, cx| open_settings(&h, &r, cx)),
            );
        }
        Phase::Idle => {
            let synced = v.rows.iter().any(|r| r.part == Part::Sync);
            let text = if synced {
                "The backend runs in this worktree. Its files sync to This Mac, where the UI runs."
            } else {
                "Starts this project's servers for this thread."
            };
            message = Some((text.into(), p.quiet));
            buttons.push(run("servers-run", "Run", true, RunMode::Start));
            shortcut = true;
        }
        Phase::Here => {
            if let Some(port) = v.port {
                buttons.push(
                    button("servers-open", format!("Open localhost:{port}"), true)
                        .on_click(move |_, _, cx| update(cx, |s, cx| s.open_in_browser(port, cx))),
                );
            }
            buttons.push(run("servers-restart", "Restart", false, RunMode::Restart));
            buttons.push(stop());
        }
        Phase::Away { title } => {
            message = Some((
                format!("Your UI is showing {title}. This Mac can follow one worktree at a time.")
                    .into(),
                p.quiet,
            ));
            buttons.push(run(
                "servers-switch",
                "Switch to this thread",
                true,
                RunMode::Start,
            ));
            shortcut = true;
        }
        Phase::Switching { steps: s, tab } => {
            list = Some(steps(s, p));
            message = tab.map(|n| {
                (
                    format!("The same localhost:{n} tab will show this thread.").into(),
                    p.quiet,
                )
            });
            if let Some((kind, ports)) = &v.other_ports {
                let want = AppState::try_global(cx)
                    .and_then(|s| {
                        let c = s.servers.read(cx).config(&v.target.host_id, &v.repo, cx);
                        c.spec(*kind).port
                    })
                    .unwrap_or_default();
                message = Some((other_ports_text(*kind, ports, want).into(), p.body));
                buttons.extend(use_ports().into_iter().flatten());
            }
            buttons.push(stop());
        }
        Phase::Stopping => {
            message = Some(("Stopping the servers…".into(), p.quiet));
        }
        Phase::Dirty { files } => {
            message = Some((dirty_text(files.len(), switching).into(), p.body));
            let more = files.len().saturating_sub(FILES_SHOWN);
            below = Some(
                div()
                    .debug_selector(|| "servers-dirty".into())
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(8.))
                    .rounded(radius::MD)
                    .bg(p.muted)
                    .text_size(text::XS)
                    .children(files.iter().take(FILES_SHOWN).map(|f| {
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .font_family(MONO_FONT)
                                    .text_color(p.soft)
                                    .child(f.path.clone()),
                            )
                            .child(div().flex_none().text_color(p.status_wait).child(f.change))
                    }))
                    .when(more > 0, |d| {
                        d.child(div().text_color(p.quiet).child(format!("and {more} more")))
                    })
                    .into_any_element(),
            );
            buttons.push(run(
                "servers-stash",
                if switching {
                    "Stash and switch"
                } else {
                    "Stash and run"
                },
                true,
                RunMode::Stash,
            ));
            buttons.push(
                button("servers-cancel", "Cancel", false)
                    .on_click(|_, _, cx| update(cx, |s, cx| s.dismiss(cx))),
            );
        }
        Phase::Failed { steps: s, error } => {
            if !s.is_empty() {
                list = Some(steps(s, p));
            }
            message = Some((error.clone().into(), p.status_err_text));
            let fixes = use_ports().unwrap_or_default();
            let primary = fixes.is_empty();
            buttons.extend(fixes);
            buttons.push(run("servers-retry", "Try again", primary, RunMode::Start));
            if live {
                buttons.push(stop());
            } else {
                buttons.push(
                    button("servers-cancel", "Cancel", false)
                        .on_click(|_, _, cx| update(cx, |s, cx| s.dismiss(cx))),
                );
            }
        }
        Phase::Down { message: m } => {
            message = Some((m.clone().into(), p.quiet));
            buttons.push(
                button("servers-reconnect", "Reconnect", true)
                    .on_click(|_, _, cx| update(cx, |s, cx| s.reconnect(cx))),
            );
            buttons.push(stop());
        }
        Phase::Exited { kind } => {
            let kind = *kind;
            message = Some((
                format!("The {} exited.", kind.label()).into(),
                p.status_err_text,
            ));
            buttons.push(run("servers-restart", "Start again", true, RunMode::Start));
            buttons.push(
                button("servers-log", "Show its log", false)
                    .on_click(move |_, _, cx| update(cx, |s, cx| s.show_log(kind, cx))),
            );
            buttons.push(stop());
        }
    }
    let list =
        list.unwrap_or_else(|| {
            div().flex().flex_col().children(v.rows.iter().map(|r| {
                match r.part {
                    Part::Server(kind) if live => row(r, true, p)
                        .on_click(move |_, _, cx| update(cx, |s, cx| s.show_log(kind, cx))),
                    _ => row(r, false, p),
                }
            }))
        });
    let (h, r) = (v.target.host_id.clone(), v.repo.clone());
    div()
        .debug_selector(|| "servers-panel".into())
        .w_full()
        .flex()
        .flex_col()
        .p(px(8.))
        .text_size(text::SM)
        .line_height(text::SM_LINE)
        .child(
            div()
                .h(px(28.))
                .flex()
                .items_center()
                .pl(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.body)
                        .child(format!("Servers for {}", v.project)),
                )
                .child(
                    icon_button(
                        "servers-settings",
                        IconName::Settings,
                        14.,
                        "Server settings",
                        cx,
                    )
                    .debug_selector(|| "servers-settings".into())
                    .on_click(move |_, _, cx| open_settings(&h, &r, cx)),
                ),
        )
        .when(phase != Phase::NoConfig, |d| d.child(list))
        .child(
            div()
                .mt(px(6.))
                .pt(px(10.))
                .px(px(8.))
                .pb(px(4.))
                .border_t_1()
                .border_color(p.border_subtle)
                .flex()
                .flex_col()
                .gap(px(10.))
                .children(message.map(|(m, c)| {
                    div()
                        .debug_selector(|| "servers-message".into())
                        .text_color(c)
                        .child(m)
                }))
                .children(below)
                .when(!buttons.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .children(buttons.into_iter().map(|b| b.disabled(false)))
                            .when(shortcut, |d| d.child(kbd("⌥R", cx))),
                    )
                }),
        )
        .into_any_element()
}

/// The live thread's mark on its card: green, amber when something is down.
pub fn live_mark(host_id: &str, worktree: &str, cx: &App) -> Option<Stateful<Div>> {
    let s = AppState::try_global(cx)?.servers.read(cx);
    if !s.live(cx)?.is(host_id, worktree) {
        return None;
    }
    let p = cx.palette();
    let ok = s.healthy(cx);
    let color = if ok { p.status_ok } else { p.status_wait };
    Some(
        div()
            .id("live-mark")
            .debug_selector(|| "live-mark".into())
            .flex_none()
            .tooltip(chrome::tooltip("Live in your browser"))
            .child(icon(IconName::Radio, 12., color)),
    )
}

/// The sidebar's row above Settings: the live thread, and the way to it.
pub fn live_row(cx: &App) -> Option<Stateful<Div>> {
    let state = AppState::try_global(cx)?;
    if !state.prefs.read(cx).get().threads_sidebar {
        return None;
    }
    let s = state.servers.read(cx);
    let l = s.live(cx)?;
    let p = cx.palette();
    let color = if s.healthy(cx) {
        p.status_ok
    } else {
        p.status_wait
    };
    let (hover, body) = (p.hover, p.body);
    let (h, w) = (l.host_id.clone(), l.worktree.clone());
    Some(
        div()
            .id("sidebar-live")
            .debug_selector(|| "sidebar-live".into())
            .mx(px(8.))
            .mt(px(6.))
            .h(px(30.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(8.))
            .rounded(radius::MD)
            .text_size(text::SM)
            .text_color(p.soft)
            .cursor_pointer()
            .hover(move |s| s.bg(hover).text_color(body))
            .tooltip(chrome::tooltip("Live in your browser"))
            .on_click(move |_, _, cx| {
                if let Some(s) = AppState::try_global(cx).cloned() {
                    s.layout.update(cx, |l, cx| l.set_new_thread(None, cx));
                    s.store.update(cx, |s, cx| s.select_worktree(&h, &w, cx));
                }
            })
            .child(icon(IconName::Radio, 14., color))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(s.live_title(cx).unwrap_or_default()),
            )
            .children(l.open_port.map(|n| {
                div()
                    .flex_none()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(format!(":{n}"))
            })),
    )
}
