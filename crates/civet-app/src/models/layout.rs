//! [`Layout`]: the UI-only part of store.ts's state: which panels and
//! overlays of the main window show, and the dialog requests.
//!
//! - Panels: `sidebarOpen` / `rightPanelOpen` / `rightTab`, saved to the
//!   prefs on every change (store.ts subscribes to them; ⌥B / ⌥E).
//! - Overlays: the ⌘K switcher, the host stats view, Settings and the
//!   connect screen (`showConnect`).
//! - Dialog requests, set by anyone and read by the dialogs layer:
//!   `newWorktree`, `addProject` (+ `addProjectAfterConnect`), `confirm`,
//!   `removeWorktree`; the threads view's composer (`new_thread`) and the
//!   thread it is preparing (`pending_thread`).
//!
//! Setters notify; there are no events (observe the entity).

use std::fmt;
use std::rc::Rc;

use gpui::{App, Context, Entity, Window};

use super::prefs::{Prefs, RightTab};

/// Settings pages (`SettingsPage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    General,
    Hosts,
    Projects,
    Keyboard,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 4] = [Self::General, Self::Hosts, Self::Projects, Self::Keyboard];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Hosts => "Hosts",
            Self::Projects => "Projects",
            Self::Keyboard => "Keyboard",
        }
    }
}

/// "New worktree" dialog request (`NewWorktreeRequest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorktreeRequest {
    pub host_id: String,
    pub repo: Option<String>,
}

/// A thread the new-thread composer is preparing (experimental threads
/// view): the sidebar lists it on top until it is ready or given up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingThread {
    pub host_id: String,
    pub repo: String,
    pub title: String,
    /// Empty: an Ask, or a folder project.
    pub branch: String,
    pub ask: bool,
    /// A step failed; the composer shows it with Retry.
    pub failed: bool,
}

/// "Add project" dialog request: the location preselected (None: default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddProjectRequest {
    pub host_id: Option<String>,
}

/// What a confirm button runs.
pub type ConfirmCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// A confirmation dialog (`ConfirmRequest`).
#[derive(Clone)]
pub struct ConfirmRequest {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub on_confirm: ConfirmCallback,
    /// Focus Cancel instead of the (destructive) confirm button.
    pub focus_cancel: bool,
    /// A plain confirm button: nothing is deleted. Default: destructive.
    pub safe: bool,
}

impl fmt::Debug for ConfirmRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmRequest")
            .field("title", &self.title)
            .field("body", &self.body)
            .field("confirm_label", &self.confirm_label)
            .field("focus_cancel", &self.focus_cancel)
            .field("safe", &self.safe)
            .finish_non_exhaustive()
    }
}

/// A worktree (host, id).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorktreeRef {
    pub host_id: String,
    pub worktree: String,
}

/// The window's panels, overlays and dialog requests.
#[derive(Debug)]
pub struct Layout {
    prefs: Entity<Prefs>,
    pub sidebar_open: bool,
    pub right_panel_open: bool,
    pub right_tab: RightTab,
    pub switcher_open: bool,
    /// The host stats view fills the work area.
    pub stats_open: bool,
    pub settings: Option<SettingsPage>,
    /// The connect screen (full window without hosts, else a dialog).
    pub show_connect: bool,
    pub new_worktree: Option<NewWorktreeRequest>,
    /// Experimental threads view: the new-thread composer shows under the
    /// workspace, for this project (None: the one it had, else a default).
    pub new_thread: Option<NewWorktreeRequest>,
    /// The last request was for an Ask (⇧⌘N).
    pub new_thread_ask: bool,
    /// Counts the requests: one while the composer shows focuses it.
    pub new_thread_seq: u64,
    /// The thread the composer is preparing, listed in the sidebar.
    pub pending_thread: Option<PendingThread>,
    pub add_project: Option<AddProjectRequest>,
    /// Reopen "Add project" on the host a pending "New SSH host…" connects.
    pub add_project_after_connect: bool,
    pub confirm: Option<ConfirmRequest>,
    pub remove_worktree: Option<WorktreeRef>,
    /// "Resume a conversation" in this worktree.
    pub resume_chat: Option<WorktreeRef>,
    /// A thread card's "Rename…": the threads view turns that thread's
    /// title into a field (and clears this).
    pub rename_thread: Option<String>,
}

/// The right panel opens by default on windows at least this wide.
pub const RIGHT_PANEL_DEFAULT_MIN_WINDOW: f32 = 1100.;

impl Layout {
    /// Panels as last left (prefs), else open (the right one only on
    /// windows of at least 1100 px).
    pub fn new(prefs: Entity<Prefs>, window_width: f32, cx: &App) -> Self {
        let p = prefs.read(cx).get();
        Self {
            sidebar_open: p.sidebar_open.unwrap_or(true),
            right_panel_open: p
                .right_panel_open
                .unwrap_or(window_width >= RIGHT_PANEL_DEFAULT_MIN_WINDOW),
            right_tab: p.right_tab,
            prefs,
            switcher_open: false,
            stats_open: false,
            settings: None,
            show_connect: false,
            new_worktree: None,
            new_thread: None,
            new_thread_ask: false,
            new_thread_seq: 0,
            pending_thread: None,
            add_project: None,
            add_project_after_connect: false,
            confirm: None,
            remove_worktree: None,
            resume_chat: None,
            rename_thread: None,
        }
    }

    fn save_panels(&self, cx: &mut Context<Self>) {
        let (s, r, t) = (self.sidebar_open, self.right_panel_open, self.right_tab);
        self.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.sidebar_open = Some(s);
                v.right_panel_open = Some(r);
                v.right_tab = t;
            })
        });
    }

    pub fn set_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.sidebar_open != open {
            self.sidebar_open = open;
            self.save_panels(cx);
            cx.notify();
        }
    }

    /// ⌥B.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.set_sidebar_open(!self.sidebar_open, cx);
    }

    pub fn set_right_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.right_panel_open != open {
            self.right_panel_open = open;
            self.save_panels(cx);
            cx.notify();
        }
    }

    /// ⌥E.
    pub fn toggle_right_panel(&mut self, cx: &mut Context<Self>) {
        self.set_right_panel_open(!self.right_panel_open, cx);
    }

    pub fn set_right_tab(&mut self, tab: RightTab, cx: &mut Context<Self>) {
        if self.right_tab != tab {
            self.right_tab = tab;
            self.save_panels(cx);
            cx.notify();
        }
    }

    /// Opens the right panel on `tab` (`{ rightPanelOpen: true, rightTab }`).
    pub fn show_right_tab(&mut self, tab: RightTab, cx: &mut Context<Self>) {
        let changed = !self.right_panel_open || self.right_tab != tab;
        self.right_panel_open = true;
        self.right_tab = tab;
        if changed {
            self.save_panels(cx);
            cx.notify();
        }
    }

    pub fn set_switcher_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.switcher_open != open {
            self.switcher_open = open;
            cx.notify();
        }
    }

    pub fn set_stats_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.stats_open != open {
            self.stats_open = open;
            cx.notify();
        }
    }

    pub fn set_settings(&mut self, page: Option<SettingsPage>, cx: &mut Context<Self>) {
        if self.settings != page {
            self.settings = page;
            cx.notify();
        }
    }

    /// ⌘, : General, or closed when open.
    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        let next = if self.settings.is_some() {
            None
        } else {
            Some(SettingsPage::General)
        };
        self.set_settings(next, cx);
    }

    pub fn set_show_connect(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_connect != show {
            self.show_connect = show;
            cx.notify();
        }
    }

    /// Cancel on the connect dialog: closes it and forgets a pending
    /// "Add project" after connecting.
    pub fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        self.show_connect = false;
        self.add_project_after_connect = false;
        cx.notify();
    }

    pub fn set_new_worktree(&mut self, req: Option<NewWorktreeRequest>, cx: &mut Context<Self>) {
        self.new_worktree = req;
        cx.notify();
    }

    pub fn set_new_thread(&mut self, req: Option<NewWorktreeRequest>, cx: &mut Context<Self>) {
        if req.is_some() {
            self.new_thread_seq += 1;
            self.new_thread_ask = false;
        } else if self.new_thread.is_none() {
            return;
        }
        self.new_thread = req;
        cx.notify();
    }

    /// The composer, on Ask.
    pub fn ask_new_thread(&mut self, req: NewWorktreeRequest, cx: &mut Context<Self>) {
        self.set_new_thread(Some(req), cx);
        self.new_thread_ask = true;
    }

    pub fn set_pending_thread(&mut self, t: Option<PendingThread>, cx: &mut Context<Self>) {
        if self.pending_thread != t {
            self.pending_thread = t;
            cx.notify();
        }
    }

    pub fn set_add_project(&mut self, req: Option<AddProjectRequest>, cx: &mut Context<Self>) {
        self.add_project = req;
        cx.notify();
    }

    pub fn set_add_project_after_connect(&mut self, on: bool, cx: &mut Context<Self>) {
        self.add_project_after_connect = on;
        cx.notify();
    }

    /// Shows a confirmation (replacing one showing).
    pub fn set_confirm(&mut self, req: Option<ConfirmRequest>, cx: &mut Context<Self>) {
        self.confirm = req;
        cx.notify();
    }

    pub fn set_remove_worktree(&mut self, req: Option<WorktreeRef>, cx: &mut Context<Self>) {
        self.remove_worktree = req;
        cx.notify();
    }

    pub fn set_resume_chat(&mut self, req: Option<WorktreeRef>, cx: &mut Context<Self>) {
        self.resume_chat = req;
        cx.notify();
    }

    pub fn set_rename_thread(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        self.rename_thread = key;
        cx.notify();
    }
}
