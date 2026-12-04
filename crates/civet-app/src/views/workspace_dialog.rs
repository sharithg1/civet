//! WorkspaceDialog.tsx: "New workspace" / "Roots of <name>". A floating
//! workspace (`models::floating`) is a name plus roots, each a path on the
//! host typed with the Add project folder completion (a file's name is
//! typed out; only folders are suggested). The host's projects are one
//! click away as roots. Opened from the sidebar nav, a host's menu, or a
//! workspace row's menu (roots only: the name and host are fixed once
//! created).

use crate::theme::ButtonDisabledExt as _;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{App, Context, Entity, SharedString, Subscription, Window, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use gpui_component::{Disableable as _, Sizable as _};

use super::dialogs::{
    OnPick, busy_line, default_location, error_line, header, label, location_select, locations,
    note, scrim, surface,
};
use super::folder_path_input::{FolderInputEvent, FolderPathInput};
use super::sidebar::stubs;
use crate::actions::Dismiss;
use crate::app_state::AppState;
use crate::models::floating::{
    WORKSPACES_MIN_DAEMON_VERSION, WorkspaceDialogRequest, clean_roots, has_floating_workspaces,
};
use crate::models::store::is_workspace_repo;
use crate::theme::ActivePalette as _;
use crate::views::chrome::{IconName, icon};
use crate::views::dialogs::md_button;

/// `addRoot`: a suggestion fills the first empty row before adding one.
pub fn add_root(roots: &[String], value: &str) -> (Vec<String>, Option<usize>) {
    let mut out = roots.to_vec();
    if !value.is_empty()
        && let Some(blank) = out.iter().position(|r| r.trim().is_empty())
    {
        out[blank] = value.to_owned();
        return (out, Some(blank));
    }
    out.push(value.to_owned());
    (out, None)
}

/// The dialog.
pub struct WorkspaceDialog {
    state: AppState,
    /// The workspace whose roots are edited (None: a new one).
    editing: Option<String>,
    host_id: String,
    name: Entity<InputState>,
    roots: Vec<Entity<FolderPathInput>>,
    busy: bool,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for WorkspaceDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceDialog")
            .field("editing", &self.editing)
            .field("host_id", &self.host_id)
            .finish_non_exhaustive()
    }
}

impl WorkspaceDialog {
    pub fn new(req: &WorkspaceDialogRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let host_id = req
            .host_id
            .clone()
            .unwrap_or_else(|| default_location(state.store.read(cx)));
        let editing = req
            .repo
            .clone()
            .filter(|r| is_workspace_repo(state.store.read(cx).repo(&host_id, r)));
        let initial: Vec<String> = editing
            .as_ref()
            .and_then(|r| state.store.read(cx).repo(&host_id, r))
            .and_then(|r| r.roots.clone())
            .map(|roots| roots.into_iter().map(|r| r.path).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| vec![String::new()]);
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("release notes"));
        let subs = vec![
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &name,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    _ => {}
                },
            ),
        ];
        let mut this = Self {
            state,
            editing,
            host_id,
            name,
            roots: Vec::new(),
            busy: false,
            error: None,
            _subs: subs,
        };
        for r in initial {
            let root = this.root_input(&r, this.roots.len(), window, cx);
            this.roots.push(root);
        }
        if this.editing.is_none() {
            this.name.update(cx, |n, cx| n.focus(window, cx));
        }
        this
    }

    fn root_input(
        &mut self,
        value: &str,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FolderPathInput> {
        let placeholder = if i == 0 {
            "~/src/project"
        } else {
            "~/notes/todo.md"
        };
        let host = self.host_id.clone();
        let input = cx.new(|cx| {
            let mut f = FolderPathInput::new(&host, placeholder, window, cx);
            if !value.is_empty() {
                f.set_value(value, window, cx);
            }
            f
        });
        cx.subscribe_in(
            &input,
            window,
            |this, _, e: &FolderInputEvent, window, cx| match e {
                FolderInputEvent::Change(_) => cx.notify(),
                FolderInputEvent::Submit => this.submit(window, cx),
            },
        )
        .detach();
        input
    }

    pub fn editing(&self) -> Option<&str> {
        self.editing.as_deref()
    }

    pub fn roots(&self, cx: &App) -> Vec<String> {
        self.roots.iter().map(|r| r.read(cx).value(cx)).collect()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn close(&self, cx: &mut App) {
        self.state.floating.update(cx, |f, cx| f.close(cx));
    }

    pub fn pick_location(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        self.host_id = host;
        self.error = None;
        self.roots.clear();
        let root = self.root_input("", 0, window, cx);
        self.roots.push(root);
        cx.notify();
    }

    pub fn add_root(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (next, filled) = add_root(&self.roots(cx), value);
        match filled {
            Some(i) => self.roots[i].update(cx, |r, cx| r.set_value(value, window, cx)),
            None => {
                let root = self.root_input(&next[next.len() - 1], self.roots.len(), window, cx);
                self.roots.push(root);
            }
        }
        cx.notify();
    }

    pub fn remove_root(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.roots.len() > 1 {
            self.roots.remove(i);
        } else if let Some(r) = self.roots.first() {
            r.update(cx, |r, cx| r.set_value("", window, cx));
        }
        cx.notify();
    }

    /// The host has workspaces (This Mac before its daemon runs: yes).
    fn supported(&self, cx: &App) -> bool {
        let host = self.state.store.read(cx).hosts.get(&self.host_id);
        has_floating_workspaces(host)
            || (self.host_id == "local" && host.is_none_or(|h| h.daemon_version.is_none()))
    }

    pub fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().to_string();
        if self.busy || !self.supported(cx) || (self.editing.is_none() && name.trim().is_empty()) {
            return;
        }
        self.busy = true;
        self.error = None;
        let roots = self.roots(cx);
        let host = self.host_id.clone();
        let editing = self.editing.clone();
        let task = self.state.store.update(cx, |s, cx| match &editing {
            Some(repo) => s.set_floating_workspace_roots(&host, repo, &roots, cx),
            None => s.create_floating_workspace(&host, &name, &roots, cx),
        });
        let floating = self.state.floating.clone();
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok(()) => {
                        if let Some(repo) = &editing {
                            // The root's files changed: reload them.
                            let root = this
                                .state
                                .store
                                .read(cx)
                                .worktrees
                                .get(&crate::models::store::wt_key(&host, repo))
                                .and_then(|l| l.first())
                                .map(|w| w.id.0.clone());
                            if let Some(root) = root {
                                stubs::refresh_files(&host, &root, cx);
                            }
                        }
                        floating.update(cx, |f, cx| f.close(cx));
                    }
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for WorkspaceDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let editing_name = self
            .editing
            .as_ref()
            .and_then(|r| store.repo(&self.host_id, r))
            .map(|r| r.repo.name.clone());
        let items = locations(store);
        let host = store.hosts.get(&self.host_id).cloned();
        let roots = self.roots(cx);
        let given = clean_roots(&roots);
        let suggestions: Vec<(String, String)> = store
            .repos
            .get(&self.host_id)
            .into_iter()
            .flatten()
            .filter(|r| !is_workspace_repo(Some(r)) && !given.contains(&r.repo.path))
            .map(|r| (r.repo.name.clone(), r.repo.path.clone()))
            .collect();
        let supported = self.supported(cx);
        let busy = self.busy;
        let name_empty = self.name.read(cx).value().trim().is_empty();
        for r in &self.roots {
            r.update(cx, |r, cx| r.set_disabled(busy, cx));
        }
        let (t, d) = match &editing_name {
            Some(n) => (
                format!("Roots of {n}"),
                "New sessions see the change; agents already running keep the roots they started with.",
            ),
            None => (
                "New workspace".to_owned(),
                "A place for a task that is not tied to one repository. Sessions start in a folder of its own that links to each root.",
            ),
        };
        let this = cx.entity().downgrade();
        let pick: OnPick = Rc::new(move |h, w, cx| {
            if let Some(h) = h {
                let _ = this.update(cx, |d, cx| d.pick_location(h, w, cx));
            }
        });
        let root_rows = self.roots.iter().enumerate().map(|(i, r)| {
            div().flex().gap(px(6.)).child(r.clone()).child(
                Button::new(SharedString::from(format!("ws-root-remove:{i}")))
                    .ghost()
                    .with_size(px(28.))
                    .icon(IconName::X)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, w, cx| this.remove_root(i, w, cx))),
            )
        });
        let chips = suggestions.into_iter().map(|(name, path)| {
            let (pp, tip) = (path.clone(), format!("Add {path}"));
            Button::new(SharedString::from(format!("ws-suggest:{name}")))
                .ghost()
                .compact()
                .h(px(24.))
                .icon(IconName::Plus)
                .label(name)
                .tooltip(tip)
                .disabled(busy)
                .on_click(cx.listener(move |this, _, w, cx| this.add_root(&pp, w, cx)))
        });
        let floating = self.state.floating.clone();
        scrim("workspace-scrim", move |_, cx| floating.update(cx, |f, cx| f.close(cx)), cx).child(
            surface("workspace-dialog", 512., cx)
                .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
                .child(super::dialogs::close_x(
                    "workspace-close",
                    cx.listener(|this, _, _, cx| this.close(cx)),
                    cx,
                ))
                .child(header(t, d, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .when(self.editing.is_none(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(label("Location", cx))
                                    .child(location_select(
                                        "workspace-location",
                                        &self.host_id,
                                        items,
                                        false,
                                        busy,
                                        pick,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(label("Name", cx))
                                    .child(
                                        Input::new(&self.name)
                                            // `Input::h` sizes only multi-line inputs: pin the field's height.
                                            .min_h(px(32.))
                                            .max_h(px(32.))
                                            .text_size(kit::theme::text::SM)
                                            .disabled(busy),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(label("Roots", cx))
                                .children(root_rows)
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            Button::new("ws-add-root")
                                                .outline()
                                                .compact()
                                                .h(px(24.))
                                                .icon(icon(IconName::Plus, 14., p.body))
                                                .label("Add root")
                                                .disabled(busy)
                                                .on_click(cx.listener(|this, _, w, cx| {
                                                    this.add_root("", w, cx)
                                                })),
                                        )
                                        .children(chips),
                                )
                                .child(note(
                                    "Repositories, worktrees, folders or single files on the host. \
                                     Claude Code and Codex get each folder as --add-dir; nothing is \
                                     copied or moved.",
                                    cx,
                                )),
                        )
                        .when(busy, |d| {
                            d.child(busy_line(
                                if self.editing.is_some() {
                                    "Saving roots…"
                                } else {
                                    "Creating workspace…"
                                },
                                cx,
                            ))
                        })
                        .when(!supported && !busy, |d| {
                            let text = match &host {
                                Some(h) if h.connected() => format!(
                                    "civetd {} on {} has no workspaces; they need v{WORKSPACES_MIN_DAEMON_VERSION} or newer (restart the daemon to upgrade).",
                                    h.daemon_version.clone().unwrap_or_default(),
                                    h.label
                                ),
                                Some(h) => format!("{} is not connected.", h.label),
                                None => format!("{} is not connected.", self.host_id),
                            };
                            d.child(
                                div()
                                    .text_size(kit::theme::text::XS)
                                    .text_color(p.status_wait)
                                    .child(text),
                            )
                        })
                        .when_some(self.error.clone().filter(|_| !busy), |d, e| {
                            d.child(error_line(e, cx))
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .child(
                                    Button::new("workspace-cancel")
                                        .map(md_button)
                                        .outline()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                                )
                                .child(
                                    Button::new("workspace-submit")
                                        .map(md_button)
                                        .primary_disabled(
                                            busy || !supported
                                                || (self.editing.is_none() && name_empty),
                                            cx,
                                        )
                                        .label(if self.editing.is_some() {
                                            "Save roots"
                                        } else {
                                            "Create workspace"
                                        })
                                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                                ),
                        ),
                ),
        )
    }
}
