//! [`AppState`]: the app-wide models as a GPUI global, so any view or model
//! reaches them: `AppState::global(cx).store.clone()`, then
//! `cx.observe(&store, …)`.
//!
//! What the later models (files, changes, git actions, ports, prompts,
//! stats, templates, usage) need:
//! - the client core: `state.client.hosts` (`HostManager`; async calls via
//!   [`Client::call`] on the tokio runtime);
//! - the active worktree: `state.store.read(cx).active` (and
//!   [`Store::worktree_info`]), daemon events: subscribe to
//!   [`StoreEvent`](crate::models::store::StoreEvent);
//! - toasts: `state.toaster.error(cx, title, &err)` / `.info(…)`;
//! - prefs: `state.prefs.read(cx).get()`, `state.prefs.update(cx, |p, cx|
//!   p.update(cx, |v| …))`.
//!
//! Desktop files live in `<state dir>/desktop/` (prefs.json, hosts.json),
//! imported once from the Tauri app's WebKit localStorage
//! (`CIVET_WEBKIT_DIR` overrides `~/Library/WebKit`; dev runs must set it).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use gpui::{App, AppContext as _, Entity, Global};

use crate::client::{Client, UiEvent};
use crate::models::files::Files;
use crate::models::floating::Floating;
use crate::models::layout::Layout;
use crate::models::local_storage;
use crate::models::ports::Ports;
use crate::models::prefs::Prefs;
use crate::models::prompts::Prompts;
use crate::models::saved_hosts::SavedHosts;
use crate::models::servers::Servers;
use crate::models::stats::Stats;
use crate::models::store::Store;
use crate::models::templates::Templates;
use crate::models::toasts::Toaster;
use crate::models::usage::Usage;

/// The desktop app's files under the state dir.
pub const DESKTOP_DIR: &str = "desktop";

/// The app-wide models.
#[derive(Debug, Clone)]
pub struct AppState {
    pub client: Client,
    pub state_dir: PathBuf,
    /// `<state dir>/desktop`.
    pub desktop_dir: PathBuf,
    pub prefs: Entity<Prefs>,
    pub saved_hosts: Entity<SavedHosts>,
    pub layout: Entity<Layout>,
    pub toaster: Toaster,
    pub store: Entity<Store>,
    pub floating: Entity<Floating>,
    /// Phase 5a: the Files tab's data and file ops (`models::files`).
    pub files: Entity<Files>,
    /// Phase 5a: ports and forwards (`models::ports`).
    pub ports: Entity<Ports>,
    /// The live thread's servers (`models::servers`).
    pub servers: Entity<Servers>,
    // Phase 6: prompts, agent usage, host stats, worktree templates.
    pub prompts: Entity<Prompts>,
    pub usage: Entity<Usage>,
    pub stats: Entity<Stats>,
    pub templates: Entity<Templates>,
}

impl Global for AppState {}

impl AppState {
    /// Something shows in place of the active tab: the host's stats, or the
    /// New thread page. Its panes are not mounted and its web page hidden.
    pub fn tab_covered(&self, cx: &App) -> bool {
        let l = self.layout.read(cx);
        l.stats_open || (l.new_thread.is_some() && self.prefs.read(cx).get().threads_sidebar)
    }

    /// Imports the Tauri app's localStorage once, loads prefs and saved
    /// hosts, creates the models and installs the global. `window_width`
    /// picks the right panel's default.
    pub fn init(client: Client, state_dir: &Path, window_width: f32, cx: &mut App) -> Self {
        let desktop_dir = state_dir.join(DESKTOP_DIR);
        if let Err(e) = std::fs::create_dir_all(&desktop_dir) {
            tracing::warn!(dir = %desktop_dir.display(), error = %e, "creating the desktop dir");
        }
        let webkit = local_storage::webkit_app_dir();
        local_storage::import_once(&desktop_dir, webkit.as_deref());
        let prefs = Prefs::new_entity(&desktop_dir, cx);
        let saved_hosts = cx.new(|_| SavedHosts::load(&desktop_dir));
        Self::with_models(client, state_dir, prefs, saved_hosts, window_width, cx)
    }

    /// Models over given prefs and saved hosts (tests: in memory).
    pub fn with_models(
        client: Client,
        state_dir: &Path,
        prefs: Entity<Prefs>,
        saved_hosts: Entity<SavedHosts>,
        window_width: f32,
        cx: &mut App,
    ) -> Self {
        let layout = cx.new(|cx| Layout::new(prefs.clone(), window_width, cx));
        let toaster = Toaster::new(cx);
        let store = cx.new(|cx| {
            let mut s = Store::new(
                client.clone(),
                prefs.clone(),
                saved_hosts.clone(),
                layout.clone(),
                toaster.clone(),
            );
            // Before anything can save over them.
            s.restore_browser_tabs(cx);
            s
        });
        let files = Files::new_entity(
            std::rc::Rc::new(client.clone()),
            prefs.clone(),
            store.clone(),
            toaster.clone(),
            cx,
        );
        let ports = Ports::new_entity(
            std::rc::Rc::new(client.clone()),
            store.clone(),
            prefs.clone(),
            toaster.clone(),
            cx,
        );
        let servers = cx.new(|cx| {
            Servers::new(
                std::rc::Rc::new(client.clone()),
                store.clone(),
                prefs.clone(),
                saved_hosts.clone(),
                toaster.clone(),
                state_dir.join(DESKTOP_DIR).join("servers"),
                cx,
            )
        });
        let prompts = cx.new(|cx| Prompts::new(store.clone(), client.clone(), toaster.clone(), cx));
        let usage = cx.new(|cx| {
            Usage::new(
                store.clone(),
                prefs.clone(),
                layout.clone(),
                client.clone(),
                cx,
            )
        });
        let stats = cx.new(|cx| {
            Stats::new(
                store.clone(),
                prefs.clone(),
                layout.clone(),
                client.clone(),
                cx,
            )
        });
        let templates = cx.new(|_| Templates::new(store.clone(), client.clone()));
        let state = Self {
            client,
            state_dir: state_dir.to_owned(),
            desktop_dir: state_dir.join(DESKTOP_DIR),
            prefs,
            saved_hosts,
            layout,
            toaster,
            store,
            floating: cx.new(|_| Floating::default()),
            files,
            ports,
            servers,
            prompts,
            usage,
            stats,
            templates,
        };
        cx.set_global(state.clone());
        crate::theme::follow_pref(&state.prefs, cx);
        state
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn try_global(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    /// The store, when the app state exists (callbacks that may outlive it).
    pub fn try_store(cx: &App) -> Option<Entity<Store>> {
        Self::try_global(cx).map(|s| s.store.clone())
    }

    /// A window of the app gained or lost focus (no native notification
    /// while focused; regained: the TS's `visibilitychange`).
    pub fn set_window_focused(&self, focused: bool, cx: &mut App) {
        let was = self.client.focused.swap(focused, Ordering::Relaxed);
        if focused && !was {
            self.store.update(cx, |s, cx| s.on_window_activated(cx));
        }
    }

    /// The client core's events → the models (store.ts's listeners).
    pub fn on_ui_event(&self, event: UiEvent, cx: &mut App) {
        self.store.update(cx, |s, cx| match event {
            UiEvent::HostState(e) => s.on_host_state(e, cx),
            UiEvent::BootstrapProgress(e) => s.on_bootstrap_progress(e, cx),
            UiEvent::Daemon(e) => s.on_daemon_event(e, cx),
            UiEvent::AgentAttention(e) => s.on_agent_attention(e, cx),
            UiEvent::Clipboard(e) => s.on_clipboard(e, cx),
            UiEvent::Ports(e) => s.on_ports(e, cx),
            UiEvent::Forwards(e) => s.on_forwards(e, cx),
            UiEvent::Notify { title, body } => crate::notifications::show(&title, &body, cx),
        });
    }
}
