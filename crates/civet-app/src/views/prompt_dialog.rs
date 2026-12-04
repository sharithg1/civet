//! PromptDialog.tsx: "Send prompt", one prompt to several agents
//! (broadcast), now or queued until each agent is done (the daemon sends it
//! then, even with this app closed). Targets are every live agent pane,
//! grouped by worktree with checkboxes; the sidebar selection or the row it
//! was opened from comes checked. Also edits or cancels a queued prompt
//! (click its sidebar row). ⇧⌘B opens it; ⌘↵ sends; Esc or a click outside
//! closes it.
//!
//! Driven by [`Prompts::dialog`]: [`Prompts::open_send_prompt`] (root's
//! ⇧⌘B, the sidebar's "Send prompt…") and [`Prompts::open_dialog`] with
//! [`PromptDialogRequest::Edit`] (a queued prompt's sidebar row).

use std::collections::{HashMap, HashSet};

use civet_proto::{PaneId, PaneInfo, PromptTrigger, QueuedPrompt};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla, KeyDownEvent,
    MouseButton, Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::{Disableable as _, Sizable as _};

use super::chrome::{DotKind, IconName, icon, kbd, status_dot};
use crate::app_state::AppState;
use crate::logic::prompts::{
    PaneRef, PromptWhen, TargetGroup, TargetWorktree, pane_target_label, target_groups,
};
use crate::logic::worktree_view::{Pane, pane_dot};
use crate::models::prompts::{PromptDialogRequest, Prompts, has_prompts};
use crate::models::store::{Store, ws_key};
use crate::theme::{ActivePalette as _, Palette, radius, text};

/// `MOD`.
const MOD: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};

/// The Edit form's "When" order.
const EDIT_WHEN: [PromptWhen; 3] = [
    PromptWhen::Queued(PromptTrigger::Done),
    PromptWhen::Queued(PromptTrigger::DoneOrNeedsInput),
    PromptWhen::Now,
];

/// The form of one opening of the dialog.
struct Form {
    /// `Prompts::dialog_seq` it was opened with.
    seq: u64,
    req: PromptDialogRequest,
    text: Entity<TextareaState>,
    when: PromptWhen,
    /// Checked targets (`PaneRef::key`), Send only.
    checked: HashSet<String>,
    busy: bool,
    task: Option<Task<()>>,
    _sub: Subscription,
}

/// The prompt dialog.
pub struct PromptDialogView {
    prompts: Entity<Prompts>,
    store: Entity<Store>,
    focus: FocusHandle,
    form: Option<Form>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for PromptDialogView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptDialogView")
            .field("open", &self.form.is_some())
            .finish_non_exhaustive()
    }
}

/// Store panes in the shape `logic::prompts` takes.
fn pane_infos(store: &Store) -> HashMap<String, HashMap<PaneId, PaneInfo>> {
    store
        .panes
        .iter()
        .map(|(h, ps)| {
            (
                h.clone(),
                ps.iter().map(|(id, p)| (*id, p.info.clone())).collect(),
            )
        })
        .collect()
}

/// `SendForm`'s groups: every worktree with live agents on hosts with
/// prompts, in sidebar order.
pub fn send_groups(store: &Store, cx: &App) -> Vec<TargetGroup> {
    let all = store.all_worktrees(false, cx);
    let list: Vec<(String, civet_proto::WorktreeInfo, String, String)> = all
        .into_iter()
        .filter(|(h, _)| has_prompts(store.host(h)))
        .map(|(h, wt)| {
            let project = store
                .repos
                .get(&h)
                .and_then(|rs| rs.iter().find(|r| r.repo.id == wt.repo))
                .map_or_else(|| wt.repo.0.clone(), |r| r.repo.name.clone());
            let host = store
                .host(&h)
                .map_or_else(|| h.clone(), |v| v.label.clone());
            (h, wt, project, host)
        })
        .collect();
    let hosts: HashSet<&str> = list.iter().map(|x| x.0.as_str()).collect();
    let targets: Vec<TargetWorktree<'_>> = list
        .iter()
        .map(|(h, wt, project, host)| TargetWorktree {
            host_id: h,
            wt,
            project,
            host,
        })
        .collect();
    target_groups(&targets, &pane_infos(store), hosts.len() > 1)
}

fn refs_of(g: &TargetGroup) -> Vec<PaneRef> {
    g.panes
        .iter()
        .map(|p| PaneRef {
            host_id: g.host_id.clone(),
            pane: p.id,
        })
        .collect()
}

impl PromptDialogView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe(&state.prompts, |_, _, cx| cx.notify()),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
        ];
        Self {
            prompts: state.prompts,
            store: state.store,
            focus: cx.focus_handle(),
            form: None,
            _subs: subs,
        }
    }

    pub fn is_open(&self, cx: &App) -> bool {
        self.prompts.read(cx).dialog().is_some()
    }

    /// The prompt's text.
    pub fn text(&self, cx: &App) -> String {
        self.form
            .as_ref()
            .map(|f| f.text.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Sets the prompt's text (tests).
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &self.form {
            f.text
                .update(cx, |s, cx| s.set_value(text.to_owned(), window, cx));
        }
        cx.notify();
    }

    pub fn when(&self) -> Option<PromptWhen> {
        self.form.as_ref().map(|f| f.when)
    }

    pub fn set_when(&mut self, when: PromptWhen, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            f.when = when;
            cx.notify();
        }
    }

    pub fn busy(&self) -> bool {
        self.form.as_ref().is_some_and(|f| f.busy)
    }

    /// Every pane the Send form lists.
    pub fn all_targets(&self, cx: &App) -> Vec<PaneRef> {
        send_groups(self.store.read(cx), cx)
            .iter()
            .flat_map(refs_of)
            .collect()
    }

    /// The checked ones.
    pub fn targets(&self, cx: &App) -> Vec<PaneRef> {
        let Some(f) = &self.form else {
            return Vec::new();
        };
        self.all_targets(cx)
            .into_iter()
            .filter(|r| f.checked.contains(&r.key()))
            .collect()
    }

    /// Checks or unchecks panes.
    pub fn toggle(&mut self, refs: &[PaneRef], on: bool, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.form {
            for r in refs {
                if on {
                    f.checked.insert(r.key());
                } else {
                    f.checked.remove(&r.key());
                }
            }
            cx.notify();
        }
    }

    /// The submit button's label.
    pub fn submit_label(&self, cx: &App) -> String {
        let Some(f) = &self.form else {
            return String::new();
        };
        match &f.req {
            PromptDialogRequest::Send { .. } => {
                let n = self.targets(cx).len();
                let agents = format!("{n} agent{}", if n == 1 { "" } else { "s" });
                if f.when == PromptWhen::Now {
                    format!("Send to {agents}")
                } else {
                    format!("Queue for {agents}")
                }
            }
            PromptDialogRequest::Edit { .. } => {
                if f.when == PromptWhen::Now {
                    "Send now".into()
                } else {
                    "Save".into()
                }
            }
        }
    }

    pub fn can_submit(&self, cx: &App) -> bool {
        let Some(f) = &self.form else {
            return false;
        };
        if f.busy || f.text.read(cx).value().trim().is_empty() {
            return false;
        }
        match f.req {
            PromptDialogRequest::Send { .. } => !self.targets(cx).is_empty(),
            PromptDialogRequest::Edit { .. } => true,
        }
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.prompts.update(cx, |p, cx| p.close_dialog(cx));
    }

    /// Opens a fresh form when the dialog (re)opens.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (req, seq) = {
            let p = self.prompts.read(cx);
            (p.dialog().cloned(), p.dialog_seq())
        };
        let Some(req) = req else {
            self.form = None;
            return;
        };
        if self.form.as_ref().is_some_and(|f| f.seq == seq) {
            return;
        }
        let (value, placeholder, when, checked) = match &req {
            PromptDialogRequest::Send { targets, when } => (
                String::new(),
                "Prompt for the selected agents",
                when.unwrap_or(PromptWhen::Now),
                targets.iter().map(PaneRef::key).collect(),
            ),
            PromptDialogRequest::Edit { prompt, .. } => (
                prompt.text.clone(),
                "Prompt",
                PromptWhen::Queued(prompt.trigger),
                HashSet::new(),
            ),
        };
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder(placeholder)
                .default_value(value)
        });
        let sub = cx.subscribe_in(
            &text,
            window,
            |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.submit(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );
        text.update(cx, |s, cx| s.focus(window, cx));
        self.form = Some(Form {
            seq,
            req,
            text,
            when,
            checked,
            busy: false,
            task: None,
            _sub: sub,
        });
    }

    /// ⌘↵ / the submit button.
    pub fn submit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let targets = self.targets(cx);
        let Some(f) = &mut self.form else { return };
        let text = f.text.read(cx).value().to_string();
        let when = f.when;
        f.busy = true;
        let prompts = self.prompts.clone();
        let task = match f.req.clone() {
            PromptDialogRequest::Send { .. } => {
                let sent = prompts.update(cx, |p, cx| p.broadcast(&targets, text, when, cx));
                cx.spawn(async move |this, cx| {
                    let outcome = sent.await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(f) = &mut this.form {
                            f.busy = false;
                        }
                        if outcome.ok > 0 {
                            this.close(cx);
                        }
                        cx.notify();
                    });
                })
            }
            PromptDialogRequest::Edit { host_id, prompt } => {
                Self::save_edit(prompts, host_id, prompt, text, when, cx)
            }
        };
        if let Some(f) = &mut self.form {
            f.task = Some(task);
        }
        cx.notify();
    }

    /// `EditForm.save`.
    fn save_edit(
        prompts: Entity<Prompts>,
        host_id: String,
        prompt: QueuedPrompt,
        text: String,
        when: PromptWhen,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let done = match when {
                PromptWhen::Now => {
                    // Off the queue first, so it can never go out twice; if
                    // that fails the daemon has (most likely) just sent it.
                    let cancel = prompts.update(cx, |p, cx| p.cancel_queued(&host_id, &prompt, cx));
                    if !cancel.await {
                        false
                    } else {
                        let target = [PaneRef {
                            host_id: host_id.clone(),
                            pane: prompt.pane,
                        }];
                        let send = prompts.update(cx, |p, cx| {
                            p.broadcast(&target, text.clone(), PromptWhen::Now, cx)
                        });
                        if send.await.ok > 0 {
                            true
                        } else {
                            // Not sent: back in the queue (at its end), and
                            // the dialog edits that one.
                            let back = prompts.update(cx, |p, cx| {
                                p.requeue(&host_id, prompt.pane, text, prompt.trigger, cx)
                            });
                            if let Some(back) = back.await {
                                prompts.update(cx, |p, cx| {
                                    p.open_dialog(
                                        PromptDialogRequest::Edit {
                                            host_id: host_id.clone(),
                                            prompt: back,
                                        },
                                        cx,
                                    )
                                });
                            }
                            false
                        }
                    }
                }
                PromptWhen::Queued(trigger) => {
                    let edit = prompts.update(cx, |p, cx| {
                        p.edit_queued(&host_id, prompt.id, text, trigger, cx)
                    });
                    edit.await.is_ok()
                }
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(f) = &mut this.form {
                    f.busy = false;
                }
                if done {
                    this.close(cx);
                }
                cx.notify();
            });
        })
    }

    /// "Cancel prompt" (Edit form).
    pub fn cancel_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(Form {
            req: PromptDialogRequest::Edit { host_id, prompt },
            ..
        }) = &self.form
        else {
            return;
        };
        let (h, q) = (host_id.clone(), prompt.clone());
        self.prompts
            .update(cx, |p, cx| p.cancel_queued(&h, &q, cx))
            .detach();
        self.close(cx);
    }

    // ── Rendering ───────────────────────────────────────────────────────

    fn when_picker(&self, options: &[PromptWhen], cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let cur = self.when();
        div()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(options.iter().enumerate().map(|(i, w)| {
                let w = *w;
                let on = cur == Some(w);
                let body = p.body;
                div()
                    .id(("prompt-when", i))
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .cursor_pointer()
                    .rounded(radius::SM)
                    .border_1()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .map(|d| {
                        if on {
                            d.border_color(p.border_strong)
                                .bg(gpui::hsla(0., 0., 1., 0.08))
                                .text_color(p.body)
                        } else {
                            d.border_color(gpui::hsla(0., 0., 1., 0.08))
                                .text_color(p.quiet)
                                .hover(move |s| s.text_color(body))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_when(w, cx)))
                    .child(w.label())
            }))
            .into_any_element()
    }

    fn prompt_text(&self, window: &Window, cx: &App) -> AnyElement {
        let Some(f) = &self.form else {
            return div().into_any_element();
        };
        let p = cx.palette();
        // `focus-visible:border-border-strong`.
        let focused = f.text.read(cx).focus_handle(cx).is_focused(window);
        div()
            .rounded(radius::SM)
            .border_1()
            .border_color(if focused { p.border_strong } else { p.border })
            .bg(p.field)
            .px(px(6.))
            .py(px(8.))
            .child(
                Textarea::new(&f.text)
                    .appearance(false)
                    .xsmall()
                    .text_size(text::SM)
                    .line_height(px(19.5)),
            )
            .into_any_element()
    }

    fn title(t: &str, p: &Palette) -> AnyElement {
        div()
            .text_size(text::BASE)
            .line_height(text::BASE_LINE)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.body)
            .child(t.to_owned())
            .into_any_element()
    }

    /// The targets' `Checkbox` (`size-[13px] rounded-[3px] [&_svg]:size-2.5`),
    /// drawn here: the row is the click target, and radix's mixed state
    /// (`Some(false)`: some of the group checked) keeps the unchecked box
    /// and shows the check in the label's colour, which gpui-component's
    /// filled dash doesn't match.
    fn check(state: Option<bool>, mark: Hsla, p: &Palette) -> gpui::Div {
        let b = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(13.))
            .rounded(px(3.))
            .border_1();
        match state {
            Some(true) => {
                b.border_color(p.body)
                    .bg(p.body)
                    .child(icon(IconName::Check, 10., p.background))
            }
            Some(false) => b.border_color(p.input).bg(p.input.opacity(0.3)).child(icon(
                IconName::Check,
                10.,
                mark,
            )),
            None => b.border_color(p.input).bg(p.input.opacity(0.3)),
        }
    }

    fn send_form(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = cx.palette().clone();
        let Some(f) = &self.form else {
            return Vec::new();
        };
        let (groups, all_panes, hosts_connected) = {
            let store = self.store.read(cx);
            let groups = send_groups(store, cx);
            let connected: HashMap<String, bool> = groups
                .iter()
                .map(|g| (g.host_id.clone(), store.is_connected(&g.host_id)))
                .collect();
            (groups, store.panes.clone(), connected)
        };
        let all: Vec<PaneRef> = groups.iter().flat_map(refs_of).collect();
        let n = all.iter().filter(|r| f.checked.contains(&r.key())).count();
        let when = f.when;
        let max_list = (window.viewport_size().height * 0.36).min(px(300.));
        let mut out = vec![
            Self::title("Send prompt", &p),
            div()
                .mt(px(-6.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.quiet)
                .child(
                    "Typed into each agent and submitted. Queued prompts wait on the host until \
                     that agent's turn ends, then go out one per turn.",
                )
                .into_any_element(),
            self.prompt_text(window, cx),
            self.when_picker(&PromptWhen::ALL, cx),
        ];
        let all_on = all.clone();
        let all_off = all.clone();
        let body = p.body;
        out.push(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.quiet)
                .child(div().flex_1().child(if all.is_empty() {
                    "No running agents on connected hosts".to_owned()
                } else {
                    format!("{n} of {} agents", all.len())
                }))
                .when(!all.is_empty(), |d| {
                    d.child(
                        div()
                            .id("prompt-all")
                            .cursor_pointer()
                            .hover(move |s| s.text_color(body))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle(&all_on, true, cx)),
                            )
                            .child("All"),
                    )
                    .child(div().text_color(p.dim).child("·"))
                    .child(
                        div()
                            .id("prompt-none")
                            .cursor_pointer()
                            .hover(move |s| s.text_color(body))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle(&all_off, false, cx)),
                            )
                            .child("None"),
                    )
                })
                .into_any_element(),
        );
        if !groups.is_empty() {
            let hover = p.hover;
            let rows = groups.iter().enumerate().map(|(gi, g)| {
                let refs = refs_of(g);
                let on = refs.iter().filter(|r| f.checked.contains(&r.key())).count();
                let state = if on == refs.len() {
                    Some(true)
                } else if on > 0 {
                    Some(false)
                } else {
                    None
                };
                let connected = hosts_connected.get(&g.host_id).copied().unwrap_or(false);
                let group_refs = refs.clone();
                let header = div()
                    .id(("prompt-group", gi))
                    .flex()
                    .cursor_pointer()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(4.))
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.quiet)
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(&group_refs, state != Some(true), cx)
                    }))
                    .child(
                        Self::check(state, p.quiet, &p)
                            .debug_selector(move || format!("prompt-group-check-{gi}")),
                    )
                    .child(div().min_w_0().truncate().child(g.label.clone()));
                let panes = g.panes.iter().map(|pi| {
                    let r = PaneRef {
                        host_id: g.host_id.clone(),
                        pane: pi.id,
                    };
                    let checked = f.checked.contains(&r.key());
                    let pane = all_panes
                        .get(&g.host_id)
                        .and_then(|m| m.get(&pi.id))
                        .cloned();
                    let label =
                        pane_target_label(pi, pane.as_ref().and_then(|x| x.prompt.as_deref()));
                    let dot = pane_dot(
                        Some(&pane.unwrap_or_else(|| Pane::new(pi.clone()))),
                        connected,
                    );
                    let key = r.key();
                    div()
                        .id(gpui::SharedString::from(format!("prompt-pane-{key}")))
                        .flex()
                        .cursor_pointer()
                        .items_center()
                        .gap(px(10.))
                        .py(px(4.))
                        .pr(px(10.))
                        .pl(px(28.))
                        .text_size(text::SM)
                        .line_height(text::SM_LINE)
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle(std::slice::from_ref(&r), !checked, cx)
                        }))
                        .child(Self::check(Some(checked).filter(|c| *c), p.body, &p))
                        .child(dot_el(dot, cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(p.body)
                                .child(label),
                        )
                });
                div()
                    .id(gpui::SharedString::from(format!(
                        "prompt-wt-{}",
                        ws_key(&g.host_id, &g.worktree.id.0)
                    )))
                    .child(header)
                    .children(panes)
            });
            out.push(
                div()
                    .id("prompt-targets")
                    .max_h(max_list)
                    .overflow_y_scroll()
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(p.border)
                    .py(px(4.))
                    .children(rows)
                    .into_any_element(),
            );
        }
        out.push(
            self.footer(
                div()
                    .mr_auto()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(11.))
                    .text_color(p.faint)
                    .child(kbd(format!("{MOD}↵"), cx))
                    .child(if when == PromptWhen::Now {
                        "to send"
                    } else {
                        "to queue"
                    })
                    .into_any_element(),
                vec![
                    md(Button::new("prompt-cancel"))
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                        .into_any_element(),
                ],
                cx,
            ),
        );
        out
    }

    fn edit_form(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = cx.palette().clone();
        let Some(Form {
            req: PromptDialogRequest::Edit { host_id, prompt },
            busy,
            ..
        }) = &self.form
        else {
            return Vec::new();
        };
        let busy = *busy;
        let store = self.store.read(cx);
        let pane = store.pane(host_id, prompt.pane).cloned();
        let connected = store.is_connected(host_id);
        let desc = div()
            .mt(px(-6.))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .text_color(p.quiet)
            .when_some(pane.as_ref(), |d, pn| {
                d.child(dot_el(pane_dot(Some(pn), connected), cx))
            })
            .child(div().truncate().child(match &pane {
                Some(pn) => pane_target_label(pn, pn.prompt.as_deref()),
                None => format!("Pane {}", prompt.pane.0),
            }))
            .into_any_element();
        vec![
            Self::title("Queued prompt", &p),
            desc,
            self.prompt_text(window, cx),
            self.when_picker(&EDIT_WHEN, cx),
            self.footer(
                md(Button::new("prompt-cancel-queued"))
                    .outline()
                    .label("Cancel prompt")
                    .text_color(p.status_err_text)
                    .mr_auto()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_prompt(cx)))
                    .into_any_element(),
                vec![
                    md(Button::new("prompt-close"))
                        .outline()
                        .label("Close")
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                        .into_any_element(),
                ],
                cx,
            ),
        ]
    }

    /// The button row: `left`, the other buttons, then the submit button.
    fn footer(
        &self,
        left: AnyElement,
        buttons: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = self.submit_label(cx);
        let ok = self.can_submit(cx);
        let busy = self.busy();
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(left)
            .children(buttons)
            .child(
                md(Button::new("prompt-submit"))
                    .primary()
                    .label(label)
                    .loading(busy)
                    .disabled(!ok)
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
            .into_any_element()
    }
}

/// `StatusDot size={6} showIdle`: the unreachable ring dashed.
fn dot_el(kind: DotKind, cx: &App) -> gpui::Div {
    status_dot(kind, 6., cx).when(kind == DotKind::Disc, |d| d.border_dashed())
}

/// `Button size="md"`, the v3 dialog button: 30px tall, px-3.5,
/// 12.5px text, 5px radius.
fn md(b: Button) -> Button {
    b.h(px(30.))
        .px(px(14.))
        .text_size(text::SM)
        .rounded(radius::SM)
}

impl Focusable for PromptDialogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PromptDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        let Some(f) = &self.form else {
            return div().into_any_element();
        };
        let p = cx.palette().clone();
        let content = match f.req {
            PromptDialogRequest::Send { .. } => self.send_form(window, cx),
            PromptDialogRequest::Edit { .. } => self.edit_form(window, cx),
        };
        div()
            .id("prompt-scrim")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .bg(p.scrim)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.close(cx);
                }),
            )
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(cx);
                }
            }))
            .child(
                div()
                    .id("prompt-dialog")
                    .track_focus(&self.focus)
                    .w(px(580.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .rounded(radius::XL)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.popover)
                    .px(px(18.))
                    .py(px(16.))
                    .text_color(p.body)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(content),
            )
            .into_any_element()
    }
}
