//! WorktreeTemplateEditor.tsx: Settings → Projects → "Worktree setup", a
//! project's worktree template as saved on the host. Each field left empty
//! falls back to the repository's `.civet/worktree.toml` (shown as the
//! placeholder, with where it came from); a filled one overrides it. Saved
//! explicitly, since it is written on the host (where `civet handoff` reads
//! it too).

use civet_proto::WorktreeTemplateInfo;
use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, Subscription, Task, Window, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{Disableable as _, Sizable as _};

use crate::app_state::AppState;
use crate::models::templates::{Draft, EMPTY_TEMPLATE, Templates, draft_of, template_of};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// The editor of one project's template.
pub struct WorktreeTemplateEditor {
    host_id: String,
    repo: String,
    templates: Entity<Templates>,
    setup: Entity<TextareaState>,
    copy: Entity<TextareaState>,
    agent: Entity<InputState>,
    prompt: Entity<TextareaState>,
    /// The fields were filled from the host template (`draft` set).
    started: bool,
    busy: bool,
    error: Option<String>,
    saved: bool,
    task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for WorktreeTemplateEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorktreeTemplateEditor")
            .field("host_id", &self.host_id)
            .field("repo", &self.repo)
            .field("busy", &self.busy)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl WorktreeTemplateEditor {
    pub fn new(host_id: &str, repo: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let templates = AppState::global(cx).templates.clone();
        let area = |rows: usize, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| TextareaState::new(window, cx).rows(rows))
        };
        let setup = area(3, window, cx);
        let copy = area(2, window, cx);
        let prompt = area(2, window, cx);
        let agent = cx.new(|cx| InputState::new(window, cx));
        let mut subs = vec![cx.observe(&templates, |_, _, cx| cx.notify())];
        for t in [&setup, &copy, &prompt] {
            subs.push(cx.subscribe(t, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.saved = false;
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(&agent, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.saved = false;
                cx.notify();
            }
        }));
        templates
            .update(cx, |t, cx| t.load(host_id, repo, cx))
            .detach();
        Self {
            host_id: host_id.to_owned(),
            repo: repo.to_owned(),
            templates,
            setup,
            copy,
            agent,
            prompt,
            started: false,
            busy: false,
            error: None,
            saved: false,
            task: None,
            _subs: subs,
        }
    }

    fn info(&self, cx: &gpui::App) -> Option<WorktreeTemplateInfo> {
        self.templates
            .read(cx)
            .view(&self.host_id, &self.repo)
            .and_then(|v| v.info.clone())
    }

    /// The fields as they are.
    pub fn draft(&self, cx: &gpui::App) -> Draft {
        Draft {
            setup: self.setup.read(cx).value().to_string(),
            copy: self.copy.read(cx).value().to_string(),
            agent: self.agent.read(cx).value().to_string(),
            prompt: self.prompt.read(cx).value().to_string(),
        }
    }

    /// The fields differ from the host's template.
    pub fn dirty(&self, cx: &gpui::App) -> bool {
        self.info(cx)
            .is_some_and(|i| template_of(&self.draft(cx)) != i.host)
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn saved(&self) -> bool {
        self.saved
    }

    /// Fills the fields (tests; Revert).
    pub fn set_draft(&mut self, d: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.setup
            .update(cx, |s, cx| s.set_value(d.setup.clone(), window, cx));
        self.copy
            .update(cx, |s, cx| s.set_value(d.copy.clone(), window, cx));
        self.agent
            .update(cx, |s, cx| s.set_value(d.agent.clone(), window, cx));
        self.prompt
            .update(cx, |s, cx| s.set_value(d.prompt.clone(), window, cx));
        cx.notify();
    }

    /// Fills the fields from the host template once it is known, and the
    /// placeholders from the repository file.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.started {
            return;
        }
        let Some(info) = self.info(cx) else { return };
        self.started = true;
        let file = info.file.clone().unwrap_or(EMPTY_TEMPLATE);
        let ph = |v: Option<String>, d: &str| v.unwrap_or_else(|| d.to_owned());
        let setup_ph = ph(file.setup.clone(), "pnpm install");
        let copy_ph = ph(file.copy.as_ref().map(|c| c.join("\n")), ".env\n.env.local");
        let agent_ph = ph(file.agent.clone(), "claude");
        let prompt_ph = ph(
            file.prompt.clone(),
            "Read CONTRIBUTING.md before you start.",
        );
        self.setup
            .update(cx, |s, cx| s.set_placeholder(setup_ph, window, cx));
        self.copy
            .update(cx, |s, cx| s.set_placeholder(copy_ph, window, cx));
        self.agent
            .update(cx, |s, cx| s.set_placeholder(agent_ph, window, cx));
        self.prompt
            .update(cx, |s, cx| s.set_placeholder(prompt_ph, window, cx));
        self.set_draft(&draft_of(&info.host), window, cx);
    }

    /// Save.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.dirty(cx) {
            return;
        }
        self.busy = true;
        self.error = None;
        let t = template_of(&self.draft(cx));
        let (h, r) = (self.host_id.clone(), self.repo.clone());
        let task = self.templates.update(cx, |m, cx| m.save(&h, &r, t, cx));
        let window_handle = window.window_handle();
        self.task = Some(cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match res {
                        Ok(next) => {
                            this.set_draft(&draft_of(&next.host), window, cx);
                            this.saved = true;
                        }
                        Err(e) => this.error = Some(e.message),
                    }
                    cx.notify();
                });
            });
        }));
        cx.notify();
    }

    /// Revert.
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = self.info(cx) {
            self.set_draft(&draft_of(&info.host), window, cx);
        }
    }

    fn field(label: &str, hint: String, input: AnyElement, p: &Palette) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(label.to_owned()),
            )
            .child(input)
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(p.faint)
                    .child(hint),
            )
            .into_any_element()
    }

    /// `FIELD`: border-border, transparent, px-2, mono, text-xs; an `h-7`
    /// input (the xsmall frame is 16.25px tall).
    fn boxed(el: impl IntoElement, p: &Palette) -> AnyElement {
        div()
            .rounded(radius::MD)
            .border_1()
            .border_color(p.border)
            .px(px(8.))
            .py(px(5.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .font_family(MONO_FONT)
            .child(el)
            .into_any_element()
    }

    /// A `FIELD` textarea, `py-1.5`: the xsmall editor pads 4px across and
    /// none down, so the frame adds the rest. Lines are 20px like the
    /// webview's. The prompt's `font-sans` loses to `FIELD`'s `font-mono`
    /// in `cn`, so every field is mono.
    fn area(state: &Entity<TextareaState>, p: &Palette) -> AnyElement {
        div()
            .rounded(radius::MD)
            .border_1()
            .border_color(p.border)
            .px(px(4.))
            .py(px(6.))
            .font_family(MONO_FONT)
            .child(
                Textarea::new(state)
                    .appearance(false)
                    .xsmall()
                    .text_size(text::XS)
                    .line_height(px(20.)),
            )
            .into_any_element()
    }
}

/// `btn` with `disabled:opacity-50`, and the primary fill when `primary`.
fn editor_button(id: &'static str, label: &'static str, disabled: bool, primary: bool) -> Button {
    let b = Button::new(id).label(label).disabled(disabled);
    if primary { b.primary() } else { b.outline() }
}

impl Render for WorktreeTemplateEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.start(window, cx);
        let p = cx.palette().clone();
        let view = self
            .templates
            .read(cx)
            .view(&self.host_id, &self.repo)
            .cloned();
        let Some(info) = view.as_ref().and_then(|v| v.info.clone()) else {
            return div()
                .px(px(4.))
                .pb(px(12.))
                .text_size(text::XS)
                .line_height(text::XS_LINE)
                .text_color(p.faint)
                .child(
                    view.and_then(|v| v.error)
                        .unwrap_or_else(|| "Loading the worktree template…".into()),
                )
                .into_any_element();
        };
        let file = info.file.clone().unwrap_or(EMPTY_TEMPLATE);
        let from_file = |has: bool| {
            if has {
                "Empty: the greyed value from .civet/worktree.toml."
            } else {
                "Empty: none."
            }
        };
        let dirty = self.dirty(cx);
        let status = div()
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .text_color(p.faint);
        let status = if let Some(e) = &self.error {
            status.text_color(p.status_err_text).child(e.clone())
        } else if self.saved && !dirty {
            status.child("Saved on the host")
        } else if dirty {
            status.child("Unsaved changes")
        } else {
            status
        };
        div()
            .id("worktree-setup")
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(4.))
            .pb(px(12.))
            .child(
                div()
                    .text_size(text::XS)
                    .line_height(text::XS_LINE)
                    .text_color(p.quiet)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .child("Applied to each new worktree (and to\u{a0}")
                            .child(div().font_family(MONO_FONT).child("civet handoff"))
                            .child("). Fields set here override the repository file\u{a0}")
                            .child(
                                div()
                                    .font_family(MONO_FONT)
                                    .text_color(p.faint)
                                    .child(info.file_path.clone()),
                            )
                            .child(if info.file.is_some() {
                                "."
                            } else {
                                " (none yet)."
                            }),
                    )
                    .when_some(info.file_error.clone(), |d, e| {
                        d.child(div().mt(px(4.)).text_color(p.status_err_text).child(e))
                    }),
            )
            .child(Self::field(
                "Setup script",
                format!(
                    "Runs in a Setup tab (sh -e, or its #! line). {}",
                    from_file(file.setup.is_some())
                ),
                Self::area(&self.setup, &p),
                &p,
            ))
            .child(Self::field(
                "Copy from the main checkout",
                format!(
                    "One path per line; * and ? match within a name; existing files are kept. {}",
                    from_file(file.copy.is_some())
                ),
                Self::area(&self.copy, &p),
                &p,
            ))
            .child(Self::field(
                "Agent command",
                format!(
                    "The first agent of a new worktree. {}",
                    from_file(file.agent.is_some())
                ),
                Self::boxed(
                    Input::new(&self.agent)
                        .appearance(false)
                        .xsmall()
                        .text_size(text::XS)
                        .h(px(16.))
                        .px_0()
                        .py_0(),
                    &p,
                ),
                &p,
            ))
            .child(Self::field(
                "First prompt",
                format!(
                    "Prefills the first task; put before a handoff's brief. {}",
                    from_file(file.prompt.is_some())
                ),
                Self::area(&self.prompt, &p),
                &p,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        editor_button("template-save", "Save", self.busy || !dirty, dirty)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .child(
                        editor_button("template-revert", "Revert", self.busy || !dirty, false)
                            .on_click(cx.listener(|this, _, window, cx| this.revert(window, cx))),
                    )
                    .child(status),
            )
            .into_any_element()
    }
}
