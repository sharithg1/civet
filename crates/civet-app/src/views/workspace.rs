//! Workspace.tsx: the work area for the selected worktree. The connection
//! banner, then the active tab: its split layout of [`TerminalPane`]s and
//! [`ChatView`]s, or a file / diff tab, or the host stats view while open. Only the active
//! tab's panes are mounted: switching tabs drops (detaches) the hidden ones
//! and re-attaching replays a Full. A few chats stay, with what is typed
//! and attached in them. While the worktree is being removed its
//! panes are inert under a "Removing this worktree…" veil.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use civet_proto::PaneId;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, MouseButton, MouseMoveEvent, Subscription,
    Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::spinner::Spinner;

use super::browser::{BrowserEvent, BrowserView};
use super::chrome::kbd;
use super::connection_banner::connection_banner;
use super::diff_tab::DiffTab;
use super::file_view::FileView;
use super::split_layout::{
    DividerDrag, OnDividerDown, OnPaneDown, SplitBounds, SplitCtx, split_layout,
};
use super::stats::StatsView;
use std::time::Duration;

use kit::toasts::NewToast;

use crate::app_state::AppState;
use crate::logic::pane_tree::SplitDirection;
use crate::logic::threads::thread_key;
use crate::models::changes::{find_diff, git_models};
use crate::models::prefs::RightTab;
use crate::models::store::{BrowserTab, FileTab, Store, Tab, TabId, ws_key};
use crate::terminal::TerminalPane;
use crate::terminal::events::{
    OpenFileIn, TerminalEvent, ToastKind as TerminalToastKind, paste_as_file_tip,
};
use crate::theme::ActivePalette as _;
use crate::views::chat::{ChatEvent, ChatView};
use crate::views::pane_view::PaneView;
use civet_client::error::CmdError;

/// The work area.
pub struct WorkspaceView {
    store: Entity<Store>,
    /// Mounted panes of the active tab, by (host, pane).
    panes: HashMap<(String, PaneId), PaneView>,
    /// Chats shown lately, the last one last ([`KEPT_CHATS`]): mounted or
    /// not, they keep their place, attachments and connection.
    chats: Vec<((String, PaneId), Entity<ChatView>, Subscription)>,
    /// Their `TerminalEvent` subscriptions.
    pane_subs: HashMap<(String, PaneId), Subscription>,
    /// The host link each was last told (`set_host_connected`).
    pane_connected: HashMap<(String, PaneId), bool>,
    bounds: SplitBounds,
    drag: Option<(String, TabId, DividerDrag)>,
    /// The pane last given focus (focus moves when the store's changes).
    focused: Option<(String, PaneId)>,
    /// The active file tab's view, by (tab, path): a preview tab replaced
    /// in place gets a new one, and a tab shown again reloads.
    file_view: Option<((TabId, String), Entity<FileView>)>,
    /// The active diff tab's view (kept while it shows the same file).
    diff_tab: Option<Entity<DiffTab>>,
    /// The host stats page (shown over the tab while open).
    stats: Entity<StatsView>,
    /// Every browser tab's page, kept while its tab exists: only the shown
    /// one is painted, which hides the others' web views (and keeps their
    /// pages loaded).
    browsers: HashMap<TabId, Entity<BrowserView>>,
    /// Each page's [`BrowserEvent`]s, into the store.
    browser_subs: HashMap<TabId, Subscription>,
    /// The browser tab shown at the last sync (a newly shown one gets the
    /// keys; one going away gives them back).
    shown_browser: Option<TabId>,
    /// Restored browser tabs whose port is being forwarded again (their
    /// page waits for it).
    forwarding: HashSet<TabId>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for WorkspaceView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceView")
            .field("panes", &self.panes.len())
            .finish_non_exhaustive()
    }
}

/// Hidden chats kept, so switching threads is instant.
const KEPT_CHATS: usize = 6;

impl WorkspaceView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        // Panes mount (and attach) when the store changes, not when a frame
        // is drawn: a hidden or minimised window draws none.
        let subs = vec![
            cx.observe_in(&state.store, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
            cx.observe_in(&state.layout, window, |this, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
            cx.observe(&state.prompts, |this, _, cx| this.sync_queues(cx)),
        ];
        Self {
            store: state.store,
            panes: HashMap::new(),
            chats: Vec::new(),
            pane_subs: HashMap::new(),
            pane_connected: HashMap::new(),
            bounds: SplitBounds::default(),
            drag: None,
            focused: None,
            file_view: None,
            diff_tab: None,
            stats: cx.new(StatsView::new),
            browsers: HashMap::new(),
            browser_subs: HashMap::new(),
            shown_browser: None,
            forwarding: HashSet::new(),
            _subs: subs,
        }
    }

    /// The mounted terminals (tests, dev hooks).
    pub fn pane_views(&self) -> impl Iterator<Item = &Entity<TerminalPane>> {
        self.panes.values().filter_map(PaneView::terminal)
    }

    /// The chat of (host, pane), when it is mounted or kept.
    pub fn chat_view(&self, host: &str, pane: PaneId) -> Option<&Entity<ChatView>> {
        let (_, v, _) = self
            .chats
            .iter()
            .find(|((h, p), _, _)| h == host && *p == pane)?;
        Some(v)
    }

    /// The terminal of (host, pane), when mounted.
    pub fn pane_view(&self, host: &str, pane: PaneId) -> Option<&Entity<TerminalPane>> {
        self.panes.get(&(host.to_owned(), pane))?.terminal()
    }

    /// The focus handle of the focused pane of the active tab.
    pub fn focused_pane_handle(&self, cx: &App) -> Option<FocusHandle> {
        let store = self.store.read(cx);
        let (h, p) = store.focused_pane().or_else(|| {
            let s = store.active_workspace()?.active()?.as_server()?;
            Some((s.host_id.clone(), s.pane))
        })?;
        Some(self.panes.get(&(h, p))?.focus_handle(cx))
    }

    /// Brings the mounted panes in line with the store: the active tab's
    /// panes when it is a pane tab (and the stats page is closed), none
    /// otherwise; focus follows the store's focused pane.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_browsers(window, cx);
        self.sync_file_view(window, cx);
        self.sync_diff_tab(cx);
        self.sync_chats(cx);
        let store = self.store.read(cx);
        let Some(active) = store.active.clone() else {
            self.panes.clear();
            self.pane_subs.clear();
            self.pane_connected.clear();
            self.focused = None;
            return;
        };
        let host = active.host_id;
        let connected = store.is_connected(&host);
        let covered = AppState::global(cx).tab_covered(cx);
        let tab = store
            .workspaces
            .get(&ws_key(&host, &active.worktree))
            .and_then(|w| w.active())
            .filter(|_| !covered);
        let (host, connected, leaves, focused) = match tab {
            Some(Tab::Panes(t)) => (host, connected, t.root.leaves(), t.focused),
            // Its pane may be on another host than the worktree.
            Some(Tab::Server(t)) => (
                t.host_id.clone(),
                store.is_connected(&t.host_id),
                vec![t.pane],
                t.pane,
            ),
            _ => {
                self.sync_panes(&[], None, &host, connected, window, cx);
                // The panes are dropped; coming back mounts new views to focus.
                self.focused = None;
                return;
            }
        };
        self.sync_panes(&leaves, Some(focused), &host, connected, window, cx);
        let want = (host, focused);
        if self.focused.as_ref() != Some(&want)
            && let Some(view) = self.panes.get(&want)
        {
            let handle = view.focus_handle(cx);
            window.focus(&handle, cx);
            self.focused = Some(want);
        }
    }

    /// Makes a [`BrowserView`] for the shown browser tab (once), drops those
    /// of closed tabs, and moves the keys: into a page as its tab shows, out
    /// of one as it hides.
    fn sync_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let covered = AppState::global(cx).tab_covered(cx);
        let tabs: HashMap<TabId, (String, BrowserTab)> = store
            .browser_tabs_by_host()
            .map(|(h, t)| (t.id, (h.to_owned(), t.clone())))
            .collect();
        let shown = store.shown_browser_tab(covered).cloned();
        let connected = shown
            .as_ref()
            .and_then(|t| tabs.get(&t.id))
            .is_some_and(|(h, _)| store.is_connected(h));
        self.browsers.retain(|id, _| tabs.contains_key(id));
        self.browser_subs.retain(|id, _| tabs.contains_key(id));
        // A tab sent somewhere else (a terminal link, the Ports tab).
        for (id, view) in self.browsers.clone() {
            if let Some((_, tab)) = tabs.get(&id)
                && view.read(cx).load_seq() != tab.load_seq
            {
                view.update(cx, |v, cx| v.sync_tab(tab, window, cx));
            }
        }
        // A restored tab on a remote host's dev server: forward its port
        // again (once the host is connected) before the page loads.
        if let Some(tab) = shown.as_ref().filter(|t| t.needs_forward)
            && !self.forwarding.contains(&tab.id)
            && let Some((host, _)) = tabs.get(&tab.id)
            && connected
        {
            let id = tab.id;
            self.forwarding.insert(id);
            let ports = AppState::global(cx).ports.clone();
            let reach = ports.update(cx, |p, cx| p.reach(host, &tab.url, cx));
            cx.spawn(async move |this, cx| {
                // Failed: a toast said why; the page shows its error.
                let _ = reach.await;
                let _ = this.update(cx, |w, cx| {
                    w.forwarding.remove(&id);
                    w.store.update(cx, |s, cx| s.browser_tab_forwarded(id, cx));
                });
            })
            .detach();
        }
        if let Some(tab) = shown.as_ref().filter(|t| !t.needs_forward)
            && !self.browsers.contains_key(&tab.id)
        {
            let host = tabs.get(&tab.id).map_or("", |(h, _)| h.as_str());
            let view = cx.new(|cx| BrowserView::new(tab, host, window, cx));
            let store = self.store.clone();
            let id = tab.id;
            // The tab strip follows the page's URL and title.
            let sub = cx.subscribe(&view, move |_, _, e: &BrowserEvent, cx| {
                store.update(cx, |s, cx| match e {
                    BrowserEvent::PageChanged { url, title } => {
                        s.set_browser_page(id, url.clone(), title.clone(), cx)
                    }
                    BrowserEvent::OpenTab(url) => {
                        s.open_browser_tab_beside(id, url, cx);
                    }
                });
            });
            self.browser_subs.insert(tab.id, sub);
            self.browsers.insert(tab.id, view);
        }
        let shown = shown.map(|t| t.id);
        if shown == self.shown_browser {
            return;
        }
        let left = self.shown_browser.and_then(|id| self.browsers.get(&id));
        if left.is_some_and(|b| b.read(cx).contains_focused(window, cx)) {
            // The root takes it back (its render focuses itself when
            // nothing is focused); a pane tab's sync focuses its pane.
            window.blur(cx);
        }
        if let Some(b) = shown.and_then(|id| self.browsers.get(&id)).cloned() {
            b.update(cx, |b, cx| b.focus_page(window, cx));
        }
        self.shown_browser = shown;
    }

    /// The page of a browser tab, while its tab exists and has been shown.
    pub fn browser_view(&self, tab: TabId) -> Option<&Entity<BrowserView>> {
        self.browsers.get(&tab)
    }

    /// Takes the keys back from a web page (to its tab's own handle), when
    /// one has them: a dialog is opening over it.
    pub fn release_browser_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let views: Vec<_> = self.browsers.values().cloned().collect();
        for b in views {
            b.update(cx, |b, cx| b.release_page_focus(window, cx));
        }
    }

    /// The active file tab's view (not a diff tab's: Phase 5b).
    pub fn file_view(&self) -> Option<&Entity<FileView>> {
        self.file_view.as_ref().map(|(_, v)| v)
    }

    /// Mounts the active (non-diff) file tab's [`FileView`], drops any other.
    fn sync_file_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let want = store.active.as_ref().and_then(|a| {
            let ws = store.workspaces.get(&ws_key(&a.host_id, &a.worktree))?;
            match ws.active()? {
                Tab::File(f) if f.diff.is_none() => Some((
                    (f.id, f.path.clone()),
                    a.host_id.clone(),
                    a.worktree.clone(),
                )),
                _ => None,
            }
        });
        match want {
            None => self.file_view = None,
            Some((k, _, _)) if self.file_view.as_ref().is_some_and(|(have, _)| *have == k) => {}
            Some((k, host, wt)) => {
                let path = k.1.clone();
                let view = cx.new(|cx| FileView::new(&host, &wt, &path, window, cx));
                self.file_view = Some((k, view));
            }
        }
    }

    /// Mounts the active tab's panes (attaching needs the host connected;
    /// mounted ones stay readable while it is not), drops the rest, and
    /// tells each its state: one of several, focused, its `PaneInfo`, the
    /// host's link.
    fn sync_panes(
        &mut self,
        leaves: &[PaneId],
        focused: Option<PaneId>,
        host: &str,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep = |(h, p): &(String, PaneId)| h == host && leaves.contains(p);
        self.panes.retain(|k, _| keep(k));
        self.pane_subs.retain(|k, _| keep(k));
        self.pane_connected.retain(|k, _| keep(k));
        let client = AppState::global(cx).client.clone();
        for &p in leaves {
            let key = (host.to_owned(), p);
            let info = self.store.read(cx).pane(host, p).map(|p| p.info.clone());
            if let Some(info) = info.as_ref().filter(|i| i.is_chat()) {
                if connected || self.chat_view(host, p).is_some() {
                    let view = self.mount_chat(&key, info, window, cx);
                    view.update(cx, |v, cx| {
                        v.set_multi_pane(leaves.len() > 1, cx);
                        v.set_focused(focused == Some(p), window, cx);
                    });
                }
                continue;
            }
            if connected && !self.panes.contains_key(&key) {
                let (c, h) = (client.clone(), host.to_owned());
                let view = cx.new(|cx| TerminalPane::new(c, h, p, window, cx));
                let (h, pane) = (host.to_owned(), p);
                let sub = cx.subscribe_in(&view, window, move |this, _, e, window, cx| {
                    this.on_pane_event(&h, pane, e, window, cx)
                });
                self.pane_subs.insert(key.clone(), sub);
                self.panes.insert(key.clone(), PaneView::Terminal(view));
            }
            let Some(view) = self.panes.get(&key).and_then(PaneView::terminal).cloned() else {
                continue;
            };
            let was_connected = self.pane_connected.insert(key, connected);
            view.update(cx, |v, cx| {
                v.set_multi_pane(leaves.len() > 1, cx);
                v.set_focused(focused == Some(p), cx);
                if let Some(info) = info
                    && v.info() != Some(&info)
                {
                    v.set_info(info, cx);
                }
                if was_connected != Some(connected) {
                    v.set_host_connected(connected, cx);
                }
            });
        }
    }

    /// A ⌘-clicked link to a dev server (`http(s)://localhost:*`,
    /// `127.0.0.1`, `0.0.0.0`) in pane `pane` of `host`: opened in a browser
    /// tab of the pane's worktree, on a remote host through a forward of the
    /// same port (`Ports::open_in_civet`, which reuses a tab on the same
    /// origin). None (the system browser's) for any other URL.
    pub fn open_url_in_civet(
        &mut self,
        host: &str,
        pane: PaneId,
        url: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !crate::logic::browser::opens_in_civet(url) {
            return false;
        }
        let store = self.store.read(cx);
        let worktree = store
            .pane(host, pane)
            .and_then(|p| p.info.worktree.as_ref())
            .map(|w| w.0.clone())
            .or_else(|| {
                store
                    .active
                    .as_ref()
                    .filter(|a| a.host_id == host)
                    .map(|a| a.worktree.clone())
            });
        let Some(worktree) = worktree else {
            return false;
        };
        let ports = AppState::global(cx).ports.clone();
        // Detached: dropping it would cancel a forward in flight.
        ports
            .update(cx, |p, cx| p.open_in_civet(host, &worktree, url, cx))
            .detach();
        true
    }

    /// The tab showing is a server's, with this pane.
    fn server_shown(&self, host: &str, pane: PaneId, cx: &App) -> bool {
        self.store
            .read(cx)
            .active_workspace()
            .and_then(|w| w.active()?.as_server())
            .is_some_and(|s| s.host_id == host && s.pane == pane)
    }

    /// What a pane asks of the workspace (`TerminalEvent`).
    /// The chat of `key`, made or kept, mounted.
    fn mount_chat(
        &mut self,
        key: &(String, PaneId),
        info: &civet_proto::PaneInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChatView> {
        let (host, pane) = (key.0.clone(), key.1);
        if let Some(i) = self.chats.iter().position(|(k, _, _)| k == key) {
            let kept = self.chats.remove(i);
            self.chats.push(kept);
        } else {
            let state = AppState::global(cx).clone();
            let api = Rc::new(state.client.clone());
            let draft = state
                .prefs
                .read(cx)
                .get()
                .chat_drafts
                .get(&thread_key(&host, pane, info.created_at_ms))
                .cloned();
            let queued = state.prompts.read(cx).queue(&host, pane).to_vec();
            let (h, i) = (host.clone(), info.clone());
            let view = cx.new(|cx| {
                let mut v = ChatView::new(api, h, i, window, cx);
                if let Some(d) = draft {
                    v.set_draft(&d, window, cx);
                }
                v.set_queued(queued, cx);
                v
            });
            let sub = cx.subscribe_in(&view, window, move |this, view, e, window, cx| {
                this.on_chat_event(&host, pane, view, e, window, cx)
            });
            self.chats.push((key.clone(), view, sub));
            // The oldest hidden ones go; their drafts are saved. Not those
            // with more than that to lose.
            let mut over = self.chats.len().saturating_sub(KEPT_CHATS);
            let shown = &self.panes;
            self.chats.retain(|(k, v, _)| {
                let drop =
                    over > 0 && k != key && !shown.contains_key(k) && !v.read(cx).holds_unsent(cx);
                over -= usize::from(drop);
                !drop
            });
        }
        let view = self.chats.last().expect("just put there").1.clone();
        self.panes.insert(key.clone(), PaneView::Chat(view.clone()));
        view
    }

    /// Tells every chat its pane's news and its host's link, and drops those
    /// whose pane is gone.
    fn sync_chats(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        self.chats.retain(|((h, p), view, _)| {
            let s = store.read(cx);
            let connected = s.is_connected(h);
            let Some(info) = s.pane(h, *p).map(|p| p.info.clone()) else {
                return false;
            };
            view.update(cx, |v, cx| {
                v.set_info(info, cx);
                v.set_host_connected(connected, cx);
            });
            true
        });
    }

    /// Tells every chat its queued prompts.
    fn sync_queues(&mut self, cx: &mut Context<Self>) {
        let prompts = AppState::global(cx).prompts.clone();
        for ((h, p), view, _) in &self.chats {
            let queued = prompts.read(cx).queue(h, *p).to_vec();
            view.update(cx, |v, cx| v.set_queued(queued, cx));
        }
    }

    fn on_chat_event(
        &mut self,
        host: &str,
        pane: PaneId,
        view: &Entity<ChatView>,
        event: &ChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = AppState::global(cx).clone();
        let info = self.store.read(cx).pane(host, pane).map(|p| p.info.clone());
        let worktree = info
            .as_ref()
            .and_then(|i| i.worktree.as_ref())
            .map(|w| w.0.clone());
        let failed = |title: &'static str, task: gpui::Task<Result<(), CmdError>>, cx: &mut App| {
            let toaster = state.toaster.clone();
            cx.spawn(async move |cx| {
                if let Err(e) = task.await {
                    cx.update(|cx| toaster.error(cx, title, &e));
                }
            })
            .detach();
        };
        match event {
            ChatEvent::Focus => self.store.update(cx, |s, cx| {
                s.note_pane_interaction(host, pane, cx);
                s.focus_pane(host, pane, cx)
            }),
            ChatEvent::Submitted => self
                .store
                .update(cx, |s, cx| s.note_pane_keys(host, pane, true, cx)),
            ChatEvent::DraftChanged => {
                let Some(info) = info else { return };
                let (key, text) = (
                    thread_key(host, pane, info.created_at_ms),
                    view.read(cx).draft(cx),
                );
                state.prefs.update(cx, |p, cx| {
                    p.update(cx, |v| {
                        if text.is_empty() {
                            v.chat_drafts.remove(&key);
                        } else {
                            v.chat_drafts.insert(key, text);
                        }
                    })
                });
            }
            ChatEvent::ModePicked(mode) => state
                .prefs
                .update(cx, |p, cx| p.update(cx, |v| v.pick_chat_mode(mode))),
            ChatEvent::OpenFile { path, line } => {
                let Some(w) = worktree.filter(|_| !path.starts_with('/')) else {
                    return open_host_file(&state, host, path, cx);
                };
                if line.is_some() {
                    let key = crate::models::files::file_key(host, &w, path);
                    state
                        .files
                        .update(cx, |f, cx| f.set_pending_line(&key, *line, cx));
                }
                self.store
                    .update(cx, |s, cx| s.open_file_tab(host, &w, path, false, cx));
            }
            ChatEvent::OpenDiff(path) => {
                let Some(w) = worktree.filter(|_| !path.starts_with('/')) else {
                    return open_host_file(&state, host, path, cx);
                };
                // Asked for now: the panel's list is only kept up while it
                // shows.
                let status = git_models(cx).changes.read(cx).api().status(host, &w);
                let (store, host, path) = (self.store.clone(), host.to_owned(), path.clone());
                cx.spawn(async move |_, cx| {
                    let diff = status.await.ok().and_then(|s| find_diff(&s, &path));
                    cx.update(|cx| {
                        store.update(cx, |s, cx| match diff {
                            Some(d) => s.open_diff_tab(&host, &w, &path, d, false, cx),
                            // Committed since, or no repository.
                            None => s.open_file_tab(&host, &w, &path, false, cx),
                        })
                    });
                })
                .detach();
            }
            ChatEvent::ReviewChanges => state
                .layout
                .update(cx, |l, cx| l.show_right_tab(RightTab::Changes, cx)),
            ChatEvent::OpenWeb(url) => {
                if !self.open_url_in_civet(host, pane, url, cx) {
                    open_web(&state, url.clone(), cx);
                }
            }
            ChatEvent::SignIn => {
                let Some(w) = worktree else { return };
                let task = self
                    .store
                    .update(cx, |s, cx| s.sign_in_to_claude(host, &w, cx));
                failed("Could not open a terminal", task, cx);
            }
            ChatEvent::OpenInTerminal(new) => {
                let (new, id) = (new.clone(), new.id);
                self.store.update(cx, |s, cx| {
                    s.add_pane_snapshot(host, new, cx);
                    if let Some(w) = worktree {
                        s.show_agent_pane(host, &w, id, cx);
                    }
                });
            }
            ChatEvent::OpenTerminalPane(id) => {
                let Some(w) = worktree else { return };
                self.store
                    .update(cx, |s, cx| s.show_agent_pane(host, &w, *id, cx));
            }
            ChatEvent::Queue(text) => {
                let (h, t) = (host.to_owned(), text.clone());
                let call = state.client.call(move |m| async move {
                    let when = civet_proto::PromptTrigger::Done;
                    m.queue_prompt(&h, pane, t, when).await.map(|_| ())
                });
                // Refused: the text goes back where it was typed.
                let (view, text) = (view.downgrade(), text.clone());
                let toaster = state.toaster.clone();
                cx.spawn_in(window, async move |_, cx| {
                    let Err(e) = call.await else { return };
                    let _ = view.update_in(cx, |v, window, cx| {
                        if v.is_blank(cx) {
                            v.set_draft(&text, window, cx);
                        }
                        toaster.error(cx, "Could not queue the message", &e);
                    });
                })
                .detach();
            }
            ChatEvent::EditQueued(id) => crate::models::prompts::open_edit(host, *id, cx),
            ChatEvent::CancelQueued(id) => state
                .prompts
                .update(cx, |p, cx| p.cancel(host, *id, cx).detach()),
            ChatEvent::Error(title, e) => state.toaster.error(cx, title.clone(), e),
        }
    }

    fn on_pane_event(
        &mut self,
        host: &str,
        pane: PaneId,
        event: &TerminalEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = AppState::global(cx).clone();
        match event {
            TerminalEvent::OpenUrl(url) => {
                if self.open_url_in_civet(host, pane, url, cx) {
                    return;
                }
                open_web(&state, url.clone(), cx);
            }
            TerminalEvent::OpenFile {
                host,
                path,
                line,
                open_in,
            } => match open_in {
                OpenFileIn::Civet { worktree, relative } => {
                    // The file view reveals `line` once the file shows.
                    let (h, w, r) = (host.clone(), worktree.clone(), relative.clone());
                    if let Some(line) = *line {
                        let key = crate::models::files::file_key(&h, &w, &r);
                        state
                            .files
                            .update(cx, |f, cx| f.set_pending_line(&key, Some(line), cx));
                    }
                    self.store
                        .update(cx, |s, cx| s.open_file_tab(&h, &w, &r, false, cx));
                }
                OpenFileIn::DefaultApp => open_host_file(&state, host, path, cx),
            },
            TerminalEvent::Toast(t) => {
                let toast = match t.kind {
                    TerminalToastKind::Info => NewToast::info(t.title.clone()),
                    TerminalToastKind::Error => NewToast::error(t.title.clone()),
                };
                let toast = match &t.body {
                    Some(b) => toast.body(b.clone()),
                    None => toast,
                };
                state.toaster.push(cx, toast, Some(t.ttl));
            }
            TerminalEvent::LargePaste => {
                // Once ever (`pasteAsFileTipShown`).
                if !state.prefs.read(cx).get().paste_as_file_tip_shown {
                    state.prefs.update(cx, |p, cx| {
                        p.update(cx, |v| v.paste_as_file_tip_shown = true)
                    });
                    let tip = paste_as_file_tip();
                    state
                        .toaster
                        .push(cx, NewToast::info(tip.title), Some(tip.ttl));
                }
            }
            TerminalEvent::Focused => {
                self.store.update(cx, |s, cx| {
                    s.note_pane_interaction(host, pane, cx);
                    s.focus_pane(host, pane, cx)
                });
            }
            TerminalEvent::Input => {
                self.store
                    .update(cx, |s, cx| s.note_pane_interaction(host, pane, cx));
            }
            TerminalEvent::Sent { submit } => {
                let submit = *submit;
                self.store
                    .update(cx, |s, cx| s.note_pane_keys(host, pane, submit, cx));
            }
            // The tab title comes from the daemon's PaneInfo; a closed pane
            // leaves through the daemon's events.
            TerminalEvent::TitleChanged(_) | TerminalEvent::Closed => {}
            TerminalEvent::SplitRight | TerminalEvent::SplitDown => {
                let dir = if matches!(event, TerminalEvent::SplitRight) {
                    SplitDirection::Row
                } else {
                    SplitDirection::Column
                };
                self.store.update(cx, |s, cx| {
                    s.focus_pane(host, pane, cx);
                    s.split_focused(dir, cx).detach();
                });
            }
            TerminalEvent::ClosePane if self.server_shown(host, pane, cx) => {
                // Only the tab: Stop, in the servers panel, ends the server.
                self.store.update(cx, |s, cx| s.close_focused(cx));
            }
            TerminalEvent::ClosePane => {
                self.store
                    .update(cx, |s, cx| s.close_panes(host, vec![pane], cx));
            }
        }
    }

    fn empty_state(
        &self,
        title: &str,
        hint: AnyElement,
        extra: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let p = cx.palette();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(kit::theme::text::SM)
            .text_color(p.quiet)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(title.to_owned())
                    .child(hint)
                    .children(extra),
            )
            .into_any_element()
    }

    /// Mounts the active diff tab's [`DiffTab`] (made again for another
    /// file), drops it otherwise (which stops its polling). From the store
    /// and layout observers, not render: a hidden window draws no frame, so
    /// a view made in render would load only once one is drawn.
    fn sync_diff_tab(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let covered = AppState::global(cx).tab_covered(cx);
        let want = store.active.as_ref().and_then(|a| {
            let ws = store.workspaces.get(&ws_key(&a.host_id, &a.worktree))?;
            match ws.active()? {
                Tab::File(FileTab {
                    path,
                    diff: Some(target),
                    ..
                }) if !covered => Some((
                    a.host_id.clone(),
                    a.worktree.clone(),
                    path.clone(),
                    target.clone(),
                )),
                _ => None,
            }
        });
        let Some((host, worktree, path, target)) = want else {
            self.diff_tab = None;
            return;
        };
        let same = self
            .diff_tab
            .as_ref()
            .is_some_and(|t| t.read(cx).shows(&host, &worktree, &path, &target));
        if !same {
            self.diff_tab = Some(cx.new(|cx| DiffTab::new(&host, &worktree, &path, target, cx)));
        }
    }

    /// The diff tab showing, if any (tests).
    pub fn diff_tab(&self) -> Option<&Entity<DiffTab>> {
        self.diff_tab.as_ref()
    }

    fn render_tab(&mut self, store_key: &str, host: &str, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let p = cx.palette().clone();
        let ws = store.workspaces.get(store_key);
        let tab = ws.and_then(|w| w.active()).cloned();
        let folder = store
            .active
            .as_ref()
            .is_some_and(|a| store.is_folder_worktree(&a.host_id, &a.worktree));
        let stats = AppState::global(cx).layout.read(cx).stats_open;
        if stats {
            return self.stats.clone().into_any_element();
        }
        match tab {
            Some(Tab::Panes(t)) => {
                let this = cx.entity().downgrade();
                let (k, tab_id) = (store_key.to_owned(), t.id);
                let on_divider_down: OnDividerDown = Rc::new(move |d, _, app| {
                    let k = k.clone();
                    let _ = this.update(app, |v, cx| {
                        v.drag = Some((k, tab_id, d));
                        cx.notify();
                    });
                });
                let store_entity = self.store.clone();
                let host_id = host.to_owned();
                let on_pane_down: OnPaneDown = Rc::new(move |pane, _, app| {
                    let h = host_id.clone();
                    store_entity.update(app, |s, cx| s.focus_pane(&h, pane, cx));
                });
                let panes: HashMap<PaneId, PaneView> = self
                    .panes
                    .iter()
                    .map(|((_, p), v)| (*p, v.clone()))
                    .collect();
                let ctx = SplitCtx {
                    panes: &panes,
                    bounds: self.bounds.clone(),
                    dragging: self.drag.as_ref().map(|(_, _, d)| &d.path),
                    on_divider_down,
                    on_pane_down,
                    tab_id: t.id.0,
                };
                split_layout(&t.root, Vec::new(), &ctx, cx)
            }
            Some(Tab::File(FileTab { diff: None, .. })) => match &self.file_view {
                Some((_, view)) => view.clone().into_any_element(),
                None => div().size_full().into_any_element(),
            },
            Some(Tab::File(FileTab { diff: Some(_), .. })) => {
                // Mounted by `sync_diff_tab`.
                self.diff_tab
                    .clone()
                    .map_or_else(|| div().into_any_element(), |t| t.into_any_element())
            }
            // Made by `sync_browsers`; the only one painted.
            Some(Tab::Browser(b)) => match self.browsers.get(&b.id) {
                Some(v) => v.clone().into_any_element(),
                // Restored, its port not forwarded yet.
                None if b.needs_forward => {
                    let port = crate::logic::browser::parse_web_url(&b.url).map(|u| u.port);
                    div()
                        .id("browser-forwarding")
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(p.dim)
                        .child(match port {
                            Some(n) => {
                                format!("Forwarding port {n} from {}…", store.host_label(host))
                            }
                            None => "Forwarding…".to_owned(),
                        })
                        .into_any_element()
                }
                None => div().into_any_element(),
            },
            Some(Tab::Server(s)) => match self.panes.get(&(s.host_id.clone(), s.pane)) {
                Some(v) => div()
                    .debug_selector(move || format!("server-log:{}", s.kind.label()))
                    .size_full()
                    .child(v.element())
                    .into_any_element(),
                None => div().into_any_element(),
            },
            None => {
                let hint = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(p.dim)
                    .child(kbd("⌥C", cx))
                    .child("Claude Code ·")
                    .child(kbd("⌥X", cx))
                    .child("Codex ·")
                    .child(kbd("⌥T", cx))
                    .child("Terminal")
                    .into_any_element();
                let soft = p.soft;
                let extra = folder.then(|| {
                    div()
                        .id("open-files-panel")
                        .cursor_pointer()
                        .text_color(p.dim)
                        .hover(move |s| s.text_color(soft))
                        .child("Open a file from the Files panel")
                        .on_click(|_, _, cx| {
                            if let Some(s) = AppState::try_global(cx).cloned() {
                                s.layout
                                    .update(cx, |l, cx| l.show_right_tab(RightTab::Files, cx));
                            }
                        })
                        .into_any_element()
                });
                self.empty_state("No tabs open", hint, extra, cx)
            }
        }
    }
}

/// Opens a link in the browser.
fn open_web(state: &AppState, url: String, cx: &mut App) {
    let toaster = state.toaster.clone();
    let open = state
        .client
        .call(move |_| async move { civet_client::open::open_web_url(&url).await });
    cx.spawn(async move |cx| {
        if let Err(err) = open.await {
            cx.update(|cx| toaster.error(cx, "Could not open the link", &err));
        }
    })
    .detach();
}

/// fileops.ts `openHostFile`: the host's file in this Mac's default app
/// (downloaded first from a remote host; an executable is revealed in
/// Finder instead).
fn open_host_file(state: &AppState, host: &str, path: &str, cx: &mut App) {
    let name = crate::logic::worktree_view::basename(path).to_owned();
    let (h, p) = (host.to_owned(), path.to_owned());
    let open = state
        .client
        .call(move |m| async move { civet_client::open::open_host_file(&m, &h, p, None).await });
    let toaster = state.toaster.clone();
    cx.spawn(async move |cx| {
        let result = open.await;
        cx.update(|cx| match result {
            Ok(o) if o.revealed => {
                let t = NewToast::info(format!(
                    "{name} can run, so it was shown in Finder instead of opened"
                ));
                let t = if o.downloaded { t.body(o.path) } else { t };
                toaster.push(cx, t, Some(Duration::from_millis(6000)));
            }
            Ok(o) if o.downloaded => toaster.info(
                cx,
                format!("Downloaded {name} to {}", o.path),
                Duration::from_millis(4000),
            ),
            Ok(_) => {}
            Err(err) => toaster.error(cx, format!("Could not open {name}"), &err),
        });
    })
    .detach();
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        // Normally a no-op: the store observer already synced.
        self.sync(window, cx);
        let Some(active) = self.store.read(cx).active.clone() else {
            let hint = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(p.dim)
                .child(kbd("⌘K", cx))
                .child("to switch")
                .into_any_element();
            return div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(p.background)
                .child(self.empty_state("Select a worktree", hint, None, cx))
                .into_any_element();
        };
        if tracing::enabled!(tracing::Level::DEBUG) && !self.browsers.is_empty() {
            // Where AppKit put each web view once this frame is drawn (the
            // offscreen screenshots can't show them).
            let views: Vec<_> = self.browsers.iter().map(|(t, v)| (*t, v.clone())).collect();
            window.on_next_frame(move |_, cx| {
                for (tab, v) in &views {
                    tracing::debug!(%tab, "browser: {}", v.read(cx).debug_state());
                }
            });
        }
        let key = ws_key(&active.host_id, &active.worktree);
        let removing = self.store.read(cx).removing.contains(&key);
        let banner = connection_banner(self.store.read(cx), &active.host_id, cx);
        let content = self.render_tab(&key, &active.host_id, cx);
        let dragging = self.drag.is_some();
        div()
            .id("workspace")
            .debug_selector(|| "workspace".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.background)
            .children(banner)
            .child(
                div()
                    .id("workspace-area")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(content)
                    .when(dragging, |d| {
                        d.on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                            if let Some((k, tab, drag)) = &this.drag {
                                let r = drag.ratio_at(e.position);
                                let (k, tab, path) = (k.clone(), *tab, drag.path.clone());
                                this.store
                                    .update(cx, |s, cx| s.set_split_ratio(&k, tab, &path, r, cx));
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.drag = None;
                                cx.notify();
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.drag = None;
                                cx.notify();
                            }),
                        )
                    })
                    .when(removing, |d| {
                        d.child(
                            div()
                                .id("removing-veil")
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(8.))
                                .bg(p.background.opacity(0.7))
                                .text_size(kit::theme::text::SM)
                                .text_color(p.faint)
                                // Inert: presses don't reach the panes.
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(Spinner::new().xsmall().color(p.faint))
                                .child("Removing this worktree…"),
                        )
                    }),
            )
            .into_any_element()
    }
}
