//! The window's Phase 3 dialogs, and Dialogs.tsx's "Add project".
//!
//! [`DialogLayer`] mounts each dialog while its request is set (the ⌘K
//! switcher, New worktree, Add project, the workspace dialog, Remove
//! worktree) and drops it when it closes, so a form starts fresh each time
//! as the React components remount. The helpers here draw the shadcn
//! `Dialog` look: the scrim, the surface (rounded-xl, border, popover,
//! px-18 py-16, gap-12, max-w-lg), the title and description, a field
//! label, a "Location" select.

use crate::theme::ButtonDisabledExt as _;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, MouseButton, PathPromptOptions, SharedString,
    Stateful, Subscription, Window, div, px,
};
use gpui_component::button::Button;
use gpui_component::input::Escape;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::spinner::Spinner;
use gpui_component::{Disableable as _, Sizable as _};

use super::folder_path_input::{FolderInputEvent, FolderPathInput};
use super::new_worktree_dialog::NewWorktreeDialog;
use super::remove_worktree_dialog::RemoveWorktreeDialog;
use super::resume_chat_dialog::ResumeChatDialog;
use super::workspace_dialog::WorkspaceDialog;
use super::worktree_switcher::WorktreeSwitcher;
use crate::actions::Dismiss;
use crate::app_state::AppState;
use crate::models::floating::WorkspaceDialogRequest;
use crate::models::layout::{AddProjectRequest, NewWorktreeRequest, WorktreeRef};
use crate::models::store::Store;
use crate::theme::ActivePalette as _;

// ── Shared dialog chrome ────────────────────────────────────────────────────

/// The scrim behind a dialog; a press on it (outside the surface) runs
/// `close` (Radix's outside click).
pub fn scrim(
    id: &'static str,
    close: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(16.))
        .bg(cx.palette().scrim)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            close(window, cx);
        })
}

/// The dialog surface, `width` px at most.
pub fn surface(id: &'static str, width: f32, cx: &App) -> Stateful<gpui::Div> {
    let p = cx.palette();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .relative()
        .w_full()
        .max_w(px(width))
        .flex()
        .flex_col()
        .gap(px(12.))
        .rounded(kit::theme::radius::XL)
        .border_1()
        .border_color(p.border)
        .bg(p.popover)
        .px(px(18.))
        .py(px(16.))
        .shadow_lg()
        .text_color(p.body)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// `DialogContent`'s close button: an ✕ at the top right, 70% until
/// hovered.
pub fn close_x(
    id: &'static str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let p = cx.palette();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .absolute()
        .top(px(16.))
        .right(px(16.))
        .size(px(16.))
        .rounded(px(2.))
        .opacity(0.7)
        .hover(|s| s.opacity(1.))
        .cursor_pointer()
        .on_click(on_click)
        .child(crate::views::chrome::icon(
            crate::views::chrome::IconName::X,
            16.,
            p.body,
        ))
}

/// `DialogTitle`: text-base semibold.
pub fn title(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .text_size(kit::theme::text::BASE)
        .line_height(kit::theme::text::BASE_LINE)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.palette().body)
        .child(text.into())
}

/// `DialogDescription`: text-sm muted.
pub fn description(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .text_size(kit::theme::text::SM)
        .line_height(kit::theme::text::SM_LINE)
        .text_color(cx.palette().quiet)
        .child(text.into())
}

/// `DialogHeader className="gap-1.5"`: title over description.
pub fn header(t: impl Into<SharedString>, d: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(title(t, cx))
        .child(description(d, cx))
}

/// A field `Label` (text-xs muted).
pub fn label(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .text_size(kit::theme::text::XS)
        .line_height(kit::theme::text::XS_LINE)
        .text_color(cx.palette().quiet)
        .child(text.into())
}

/// A field's note (text-2xs muted).
pub fn note(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .text_size(kit::theme::text::XXS)
        .line_height(kit::theme::text::XXS_LINE)
        .text_color(cx.palette().quiet)
        .child(text.into())
}

/// The busy line: a spinner and what runs (text-xs muted).
pub fn busy_line(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    let p = cx.palette();
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .text_size(kit::theme::text::XS)
        .text_color(p.quiet)
        .child(Spinner::new().xsmall().color(p.quiet))
        .child(text.into())
}

/// An error line (text-xs destructive).
pub fn error_line(text: impl Into<SharedString>, cx: &App) -> gpui::Div {
    div()
        .text_size(kit::theme::text::XS)
        .line_height(kit::theme::text::XS_LINE)
        .text_color(cx.palette().destructive)
        .child(text.into())
}

/// The locations a project or workspace can go: This Mac first (always
/// offered: its daemon starts on submit), then the hosts.
pub fn locations(store: &Store) -> Vec<(String, String)> {
    let mut ids = store.host_order.clone();
    if !ids.iter().any(|h| h == "local") {
        ids.insert(0, "local".into());
    }
    ids.into_iter()
        .map(|id| {
            let label = if id == "local" {
                "This Mac".to_owned()
            } else {
                store.host_label(&id)
            };
            (id, label)
        })
        .collect()
}

/// `defaultLocation`: the selected worktree's host, else the first host,
/// else This Mac.
pub fn default_location(store: &Store) -> String {
    store
        .active
        .as_ref()
        .map(|a| a.host_id.clone())
        .or_else(|| store.host_order.first().cloned())
        .unwrap_or_else(|| "local".into())
}

/// Button.tsx's `md` size (the dialogs' buttons): 30 px tall, 14 px
/// across, 13 px text, 5 px corners. gpui-component's own sizes are rem
/// based (the rem is 13 px), so its medium button is 26 px with 11.4 px text.
pub fn md_button(b: Button) -> Button {
    // A pixel size makes the label `text_base` (13 px) and sets no height.
    b.with_size(px(30.)).h(px(30.)).px(px(14.)).rounded(px(5.))
}

/// What a Location select item does.
pub type OnPick = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;

/// The "Location" `Select`: an outline button with the host, its menu the
/// locations and, with `new_host`, "New SSH host…" (`on_pick(None)`).
pub fn location_select(
    id: &'static str,
    current: &str,
    items: Vec<(String, String)>,
    new_host: bool,
    disabled: bool,
    on_pick: OnPick,
) -> impl IntoElement {
    let shown = items
        .iter()
        .find(|(h, _)| h == current)
        .map_or_else(|| current.to_owned(), |(_, l)| l.clone());
    let current = current.to_owned();
    // SelectTrigger: `h-8`, but its `data-[size=default]:h-9` wins (36 px).
    Button::new(id)
        .outline()
        .with_size(px(36.))
        .w_full()
        .h(px(36.))
        .px(px(12.))
        .rounded(px(5.))
        .justify_between()
        .label(shown)
        .dropdown_caret(true)
        .disabled(disabled)
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.min_w(px(240.));
            for (h, l) in &items {
                let (pick, h2) = (on_pick.clone(), h.clone());
                menu = menu.item(
                    PopupMenuItem::new(l.clone())
                        .checked(*h == current)
                        .on_click(move |_, w, cx| pick(Some(h2.clone()), w, cx)),
                );
            }
            if new_host {
                let pick = on_pick.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new("New SSH host…").on_click(move |_, w, cx| pick(None, w, cx)),
                );
            }
            menu
        })
}

// ── Add project ─────────────────────────────────────────────────────────────

/// Dialogs.tsx `AddProjectDialog`: a git repository or a plain folder on any
/// host, This Mac included even when its daemon is not running yet.
pub struct AddProjectDialog {
    state: AppState,
    host_id: String,
    path: Entity<FolderPathInput>,
    busy: bool,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for AddProjectDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddProjectDialog")
            .field("host_id", &self.host_id)
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

fn path_placeholder(store: &Store, host_id: &str) -> String {
    if host_id == "local" {
        "~/src/project".into()
    } else {
        format!("~/src/project on {}", store.host_label(host_id))
    }
}

impl AddProjectDialog {
    pub fn new(req: &AddProjectRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let host_id = req
            .host_id
            .clone()
            .unwrap_or_else(|| default_location(state.store.read(cx)));
        let placeholder = path_placeholder(state.store.read(cx), &host_id);
        let path = cx.new(|cx| FolderPathInput::new(&host_id, &placeholder, window, cx));
        path.update(cx, |p, cx| p.focus(window, cx));
        let subs = vec![
            cx.observe(&state.store, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &path,
                window,
                |this, _, e: &FolderInputEvent, window, cx| match e {
                    FolderInputEvent::Submit => this.submit(window, cx),
                    FolderInputEvent::Change(_) => cx.notify(),
                },
            ),
        ];
        Self {
            state,
            host_id,
            path,
            busy: false,
            error: None,
            _subs: subs,
        }
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn path_input(&self) -> &Entity<FolderPathInput> {
        &self.path
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn close(&self, cx: &mut App) {
        self.state
            .layout
            .update(cx, |l, cx| l.set_add_project(None, cx));
    }

    /// The Location select: a host, or "New SSH host…" (the connect dialog,
    /// then this dialog again on the new host).
    pub fn pick_location(
        &mut self,
        host: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = host else {
            self.state.layout.update(cx, |l, cx| {
                l.set_add_project(None, cx);
                l.set_add_project_after_connect(true, cx);
                l.set_show_connect(true, cx);
            });
            return;
        };
        let placeholder = path_placeholder(self.state.store.read(cx), &host);
        self.host_id = host.clone();
        self.error = None;
        self.path.update(cx, |p, cx| {
            p.set_host(&host, window, cx);
            p.set_value("", window, cx);
            p.set_placeholder(&placeholder, window, cx);
        });
        cx.notify();
    }

    pub fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.read(cx).value(cx).trim().to_owned();
        if self.busy || path.is_empty() {
            return;
        }
        self.busy = true;
        self.error = None;
        let host = self.host_id.clone();
        let task = self
            .state
            .store
            .update(cx, |s, cx| s.add_project(&host, path, cx));
        let layout = self.state.layout.clone();
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok(()) => layout.update(cx, |l, cx| l.set_add_project(None, cx)),
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// "Choose…": the native folder picker (This Mac only).
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a repository or folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await.ok().and_then(Result::ok).flatten();
            let Some(path) = picked.and_then(|v| v.into_iter().next()) else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let s = path.to_string_lossy().into_owned();
                this.path.update(cx, |p, cx| p.set_value(&s, window, cx));
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for AddProjectDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let store = self.state.store.read(cx);
        let items = locations(store);
        let is_local = self.host_id == "local";
        let local_up = store.is_connected("local");
        let busy = self.busy;
        let empty = self.path.read(cx).value(cx).trim().is_empty();
        let this = cx.entity().downgrade();
        let pick: OnPick = Rc::new(move |h, w, cx| {
            let _ = this.update(cx, |d, cx| d.pick_location(h, w, cx));
        });
        let close = cx.listener(|this, _, _, cx| this.close(cx));
        let close_top = cx.listener(|this, _, _, cx| this.close(cx));
        scrim(
            "add-project-scrim",
            {
                let layout = self.state.layout.clone();
                move |_, cx| layout.update(cx, |l, cx| l.set_add_project(None, cx))
            },
            cx,
        )
        .child(
            surface("add-project-dialog", 512., cx)
                .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
                .child(close_x("add-project-close", close_top, cx))
                .child(header(
                    "Add project",
                    "A git repository or any folder on this Mac or a connected host.",
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(label("Location", cx))
                                .child(location_select(
                                    "add-project-location",
                                    &self.host_id,
                                    items,
                                    true,
                                    busy,
                                    pick,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(label("Folder", cx))
                                .child(div().flex().gap(px(8.)).child(self.path.clone()).when(
                                    is_local,
                                    |d| {
                                        d.child(
                                            Button::new("add-project-choose")
                                                .map(md_button)
                                                .outline()
                                                .label("Choose…")
                                                .disabled(busy)
                                                .on_click(
                                                    cx.listener(|this, _, w, cx| {
                                                        this.choose(w, cx)
                                                    }),
                                                ),
                                        )
                                    },
                                ))
                                .child(note(
                                    "A folder that is not a git repository has no worktrees or \
                                     git; it becomes a repository once you run git init in it.",
                                    cx,
                                )),
                        )
                        .when(busy, |d| {
                            d.child(busy_line(
                                if is_local && !local_up {
                                    "Starting Civet on this Mac…"
                                } else {
                                    "Adding project…"
                                },
                                cx,
                            ))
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
                                    Button::new("add-project-cancel")
                                        .map(md_button)
                                        .outline()
                                        .label("Cancel")
                                        .on_click(close),
                                )
                                .child(
                                    Button::new("add-project-submit")
                                        .map(md_button)
                                        .debug_selector(|| "add-project-submit".into())
                                        .primary_disabled(busy || empty, cx)
                                        .label("Add project")
                                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                                ),
                        ),
                ),
        )
        .text_color(p.body)
    }
}

// ── The layer ───────────────────────────────────────────────────────────────

/// Mounts the Phase 3 dialogs over the window while their requests are set.
pub struct DialogLayer {
    state: AppState,
    switcher: Option<Entity<WorktreeSwitcher>>,
    new_worktree: Option<(NewWorktreeRequest, Entity<NewWorktreeDialog>)>,
    add_project: Option<(AddProjectRequest, Entity<AddProjectDialog>)>,
    workspace: Option<(WorkspaceDialogRequest, Entity<WorkspaceDialog>)>,
    remove: Option<(WorktreeRef, Entity<RemoveWorktreeDialog>)>,
    resume: Option<(WorktreeRef, Entity<ResumeChatDialog>)>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for DialogLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialogLayer").finish_non_exhaustive()
    }
}

/// Keeps `slot` in step with `req`: a new dialog for a new request, none
/// without one.
fn sync<R: Clone + PartialEq, V: 'static>(
    slot: &mut Option<(R, Entity<V>)>,
    req: Option<R>,
    build: impl FnOnce(&R) -> Entity<V>,
) {
    match req {
        None => *slot = None,
        Some(r) if slot.as_ref().is_none_or(|(old, _)| *old != r) => {
            let v = build(&r);
            *slot = Some((r, v));
        }
        Some(_) => {}
    }
}

impl DialogLayer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let subs = vec![
            cx.observe(&state.layout, |_, _, cx| cx.notify()),
            cx.observe(&state.floating, |_, _, cx| cx.notify()),
        ];
        Self {
            state,
            switcher: None,
            new_worktree: None,
            add_project: None,
            workspace: None,
            remove: None,
            resume: None,
            _subs: subs,
        }
    }

    pub fn switcher(&self) -> Option<&Entity<WorktreeSwitcher>> {
        self.switcher.as_ref()
    }

    pub fn new_worktree(&self) -> Option<&Entity<NewWorktreeDialog>> {
        self.new_worktree.as_ref().map(|(_, v)| v)
    }

    pub fn add_project(&self) -> Option<&Entity<AddProjectDialog>> {
        self.add_project.as_ref().map(|(_, v)| v)
    }

    pub fn workspace(&self) -> Option<&Entity<WorkspaceDialog>> {
        self.workspace.as_ref().map(|(_, v)| v)
    }

    pub fn remove_worktree(&self) -> Option<&Entity<RemoveWorktreeDialog>> {
        self.remove.as_ref().map(|(_, v)| v)
    }

    pub fn resume_chat(&self) -> Option<&Entity<ResumeChatDialog>> {
        self.resume.as_ref().map(|(_, v)| v)
    }
}

impl Render for DialogLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (switcher, nw, ap, rm, resume) = {
            let l = self.state.layout.read(cx);
            (
                l.switcher_open,
                l.new_worktree.clone(),
                l.add_project.clone(),
                l.remove_worktree.clone(),
                l.resume_chat.clone(),
            )
        };
        let ws = self.state.floating.read(cx).request.clone();
        match (switcher, &self.switcher) {
            (true, None) => self.switcher = Some(cx.new(|cx| WorktreeSwitcher::new(window, cx))),
            (false, Some(_)) => self.switcher = None,
            _ => {}
        }
        sync(&mut self.new_worktree, nw, |r| {
            cx.new(|cx| NewWorktreeDialog::new(r, window, cx))
        });
        sync(&mut self.add_project, ap, |r| {
            cx.new(|cx| AddProjectDialog::new(r, window, cx))
        });
        sync(&mut self.workspace, ws, |r| {
            cx.new(|cx| WorkspaceDialog::new(r, window, cx))
        });
        sync(&mut self.remove, rm, |r| {
            cx.new(|cx| RemoveWorktreeDialog::new(r, window, cx))
        });
        sync(&mut self.resume, resume, |r| {
            cx.new(|cx| ResumeChatDialog::new(r, window, cx))
        });
        let views: Vec<AnyElement> = [
            self.new_worktree
                .as_ref()
                .map(|(_, v)| v.clone().into_any_element()),
            self.add_project
                .as_ref()
                .map(|(_, v)| v.clone().into_any_element()),
            self.workspace
                .as_ref()
                .map(|(_, v)| v.clone().into_any_element()),
            self.remove
                .as_ref()
                .map(|(_, v)| v.clone().into_any_element()),
            self.resume
                .as_ref()
                .map(|(_, v)| v.clone().into_any_element()),
            self.switcher.clone().map(|v| v.into_any_element()),
        ]
        .into_iter()
        .flatten()
        .collect();
        if views.is_empty() {
            return div().into_any_element();
        }
        div()
            .id("dialog-layer")
            .absolute()
            .inset_0()
            .children(views)
            .into_any_element()
    }
}
