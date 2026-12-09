//! A browser tab: a web page in the system WKWebView, inside the tab's
//! bounds, under a toolbar (back / forward / reload-or-stop, the URL bar).
//! The main use is a dev server on a Civet host (a forwarded port) next to
//! the agent panes.
//!
//! # How it works
//!
//! GPUI (gpui-pre 0.3.14) already composites native views: [`NativeView`]
//! attaches an `NSView` *beneath* the window's GPUI view and punches an
//! opening in GPUI's Metal layer wherever the handle is painted as an
//! element. So the hard parts are GPUI's, not ours:
//!
//! - **Embedding / frame sync:** GPUI places the view every frame from the
//!   element's bounds and content mask (it does the AppKit flip and the
//!   title bar offset), clipped by a container view.
//! - **Visibility:** a native view that isn't painted in a frame is hidden.
//!   [`super::workspace::WorkspaceView`] keeps one [`BrowserView`] per
//!   browser tab alive (the page survives tab and worktree switches) but
//!   paints only the shown one, so another tab, another worktree, the stats
//!   view or a closed window leave no ghost on screen. The error page works
//!   the same way: while it shows, the web view isn't painted.
//! - **Layering:** GPUI's layer is *above* the web view, so anything painted
//!   after the element (dialogs, the switcher, toasts, menus, popovers,
//!   tooltips, drag previews) covers it with no snapshot or hiding. An
//!   overlay that should catch clicks over the page needs a hitbox (the
//!   existing backdrops have one via `on_mouse_down`); an element without one
//!   is drawn over the page and lets clicks through to it.
//! - **Keyboard:** while the handle is focused the web view is first
//!   responder and sees each key first. ⌘ / ⌃ keys are offered to it as key
//!   equivalents, and whatever the page leaves comes back to GPUI's key
//!   bindings. ⌘C / ⌘V / ⌘A / ⌘X in page fields come back too (no GPUI
//!   binding in this context) and reach the web view through the Edit menu's
//!   `copy:` / `paste:` / `selectAll:` / `cut:` (`OsAction`s).
//!
//! What this module adds on top:
//!
//! - [`RESERVED`]: the app's own ⌘ shortcuts (⌘T, ⌘W, ⌘K, ⌘D, ⌘,…), the
//!   tab's navigation keys (⌘L, ⌘R, ⌘[, ⌘]) and ⌥↑ / ⌥↓ are reserved with
//!   [`NativeView::reserve_action`], so they reach GPUI before the page and
//!   a page can't swallow them (as Chrome reserves ⌘T / ⌘W). Other keys go
//!   to the page first; the ⌥ shortcuts (⌥1…⌥9, ⌥T…) still work when the
//!   page leaves them (no text field focused) and type their character in a
//!   page field, like the ⌥ rule in `keymap`.
//! - Navigation state: a `WKNavigationDelegate` (load started / failed /
//!   finished) and KVO on `URL`, `title`, `loading`, `canGoBack`,
//!   `canGoForward`. The delegate only posts a [`WebEvent`] on a channel:
//!   WebKit calls it synchronously from inside our own calls (`loadRequest`
//!   fires the `loading` KVO at once), where re-entering the GPUI entity
//!   would panic. The view drains the channel on the foreground executor and
//!   reads a [`platform::PageSnapshot`] from the web view. The tab's title
//!   follows the page's (fallback: host:port, `logic::browser`).
//! - The URL bar takes `3000`, `localhost:3000`, … (normalised by
//!   `logic::browser::normalize_url_input`); a failed load (nothing
//!   listening yet, a bad host) shows a plain error page with Retry instead
//!   of a blank page; cancelled loads are ignored.
//! - Focus back to GPUI: a press outside the page moves GPUI's focus from
//!   the page to the tab's own handle (still under the `Workspace` and
//!   [`BROWSER`] key contexts), before the pressed element takes it if it
//!   wants it; `RootView` does the same while a dialog is open, so the page
//!   never keeps the keys under an overlay. A newly shown tab focuses its
//!   page.
//! - Cookies and storage per Civet host ([`data_store_for`]): one
//!   `WKWebsiteDataStore` per host, so `localhost:3000` on two hosts never
//!   shares a login, persistent (`dataStoreForIdentifier:`, macOS 14+;
//!   under `~/Library/WebKit/<bundle id>/WebsiteDataStore/<uuid>`) so a
//!   login survives closing the tab and relaunching. The UUID is derived
//!   from the state dir and the host id (`logic::browser::data_store_id`).
//!   Dev runs (background mode, a scratch `$CIVET_STATE_DIR`) keep it in
//!   memory unless [`PERSIST_ENV`] is set, and even then under their own
//!   UUID; before macOS 14 it is in memory too. Settings → Hosts → "Clear
//!   browser data" empties a host's store ([`clear_host_browser_data`]).
//! - Microphone / camera (`getUserMedia`): the `WKUIDelegate`
//!   media-capture decision grants them to loopback origins (a dev server,
//!   here or forwarded to the same port; `127.x` only as an address, never
//!   a name like `127.example.com`) and denies everything else
//!   (`logic::browser::media_decision`); macOS then asks once for Civet
//!   itself (`NSMicrophoneUsageDescription` / `NSCameraUsageDescription` in
//!   `bundle/Info.plist`, and the hardened runtime's audio-input / camera
//!   entitlements in `bundle/Civet.entitlements`).
//! - `window.open` / `target=_blank` open the URL in a new browser tab
//!   beside the page's (`createWebViewWithConfiguration:…` returns nil);
//!   `window.opener` is then null, so popup-based logins don't work
//!   (redirect-based ones, like Okta's here, do).
//! - `inspectable` for Safari's Web Inspector (macOS 13.3+).
//! - Browser tabs come back after a relaunch (their current URLs, by
//!   worktree, in the prefs' `browserTabs`; `Store::restore_browser_tabs`),
//!   after the worktree's pane tabs; a page loads when its tab first shows,
//!   a remote host's dev server once its port is forwarded again
//!   (`Ports::reach`; forwards don't outlive the app unless pinned).
//!
//! Opening one: ⇧⌘O ([`crate::actions::NewBrowserTab`]) on
//! `$CIVET_BROWSER_URL`, else `http://localhost:3000` ([`default_url`]);
//! the Ports tab's globe button (`Ports::open_in_civet`), which forwards a
//! remote host's port to the **same** local port first (the page's origin
//! must match the host's: OAuth redirects to `window.location.origin`; a
//! taken port is a toast, never another port) and reuses a tab already on
//! that origin; a ⌘-clicked `http(s)://localhost:*` / `127.0.0.1` /
//! `0.0.0.0` link in a terminal pane, the same way, in the pane's worktree
//! (`WorkspaceView::open_url_in_civet`; other links still open in the
//! system browser).
//!
//! # Status (Dec 2026)
//!
//! Verified in tests (`views::browser_tests`): the tab model; that only the
//! shown tab paints its page, at the tab's bounds, following resizes, tab /
//! worktree / stats switches; that pages survive being hidden and drop
//! when their tab closes; focus moves into a shown page and out on a press
//! elsewhere, a dialog, or the tab hiding; the Workspace shortcuts dispatch
//! from the page's focus; the toolbar and navigation keys drive the page;
//! navigation events update the URL bar, the tab title and the error page;
//! opening from the Ports tab and terminal links (same-port forward,
//! origin reuse, taken-port toast); per-host stores and clearing them;
//! `window.open` tabs; restoring tabs.
//!
//! The WebKit side (delegate, KVO, data stores) can't run in
//! `#[gpui::test]`s (a placeholder stands in). A hidden dev run
//! (`CIVET_DEV_BACKGROUND`, offscreen screenshots) confirmed it against
//! real WebKit: a page's title and URL reach the tab and URL bar, ⌘L /
//! typing / Enter load, ⌘[ goes back, a dead port shows the error page with
//! the failing URL. Not yet seen on screen: the mic / camera prompts (they
//! need the bundled, signed app), persistence across a relaunch, a remote
//! host's forwarded port, `window.open`. The user's visible run of the
//! prototype confirmed placement, overlays over the page, focus and the
//! key-equivalent round trip.
//!
//! # Remaining risks
//!
//! - GPUI moves the view through AppKit while it presents its own frame
//!   through Metal, so for a frame or two after a resize / layout change the
//!   opening and the page can disagree. [`NativeView::set_background`] (the
//!   theme background here) fills the gap instead of black.
//! - Native view support is new in gpui-pre (`NativeView` exists since the
//!   0.3 snapshots), so a GPUI bump can change it; Zed upstream is its
//!   source of truth.
//! - Undo / Redo: GPUI's menu sends `handleGPUIMenuItem:` for those, not
//!   `undo:` / `redo:`, so ⌘Z in a page field relies on the page / WebKit
//!   taking the key itself.
//! - App Transport Security: an unbundled dev build has no Info.plist;
//!   `http://localhost` is exempt, other plain-http hosts may need
//!   `NSAllowsArbitraryLoadsInWebContent` in the bundle's plist.
//! - A page's own ⌘K / ⌘D / ⌘, / ⌘L / ⌘R / ⌘[ / ⌘] never fire (reserved
//!   for the app).
//! - Before macOS 14 cookies live in memory only (no
//!   `dataStoreForIdentifier:`): a login lasts until the app quits.
//! - Mic / camera: an unbundled `cargo run` has no usage descriptions, so
//!   macOS may refuse (or kill the app on) a capture; test it from
//!   `scripts/bundle.sh`'s app. Non-loopback origins are always denied.
//! - Saved browser tabs of a worktree removed while Civet wasn't running
//!   stay in the prefs (harmless, never shown) until that key is reused.
//!
//! `#[gpui::test]`s can't show a WKWebView (offscreen windows), but the test
//! platform attaches any pointer as a native view, so the tests use a
//! placeholder ([`platform::WebView`] under `cfg(test)`, which records the
//! calls made to it and reports what tests set) and check GPUI's side:
//! what is painted, focus, reserved keys, the toolbar.

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::prelude::*;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, NativeView, SharedString,
    Subscription, Task, Window, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::input::{Input, InputEvent, InputState};

use super::chrome::{IconName, icon_button};
use crate::actions::*;
use crate::logic::browser::{
    DataStore, LoadFailure, data_store, error_text, normalize_url_input, shows_error,
};
use crate::models::store::{BrowserTab, TabId};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, text};

pub use platform::PageSnapshot;

/// The env var naming the URL a new browser tab opens.
pub const URL_ENV: &str = "CIVET_BROWSER_URL";

/// The browser tab's key context (its navigation keys, see `keymap`).
pub const BROWSER: &str = "Browser";

/// What a new browser tab opens: `$CIVET_BROWSER_URL`, else a dev server
/// on `localhost:3000` (a forwarded port; see `civet_client::forwards`).
pub fn default_url() -> String {
    std::env::var(URL_ENV)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "http://localhost:3000".into())
}

/// Set (non-empty, not `0`) to give a dev run (background mode, a scratch
/// `$CIVET_STATE_DIR`) persistent browser data anyway, keyed off its state
/// dir (never the installed app's stores): to check a login survives a
/// relaunch.
pub const PERSIST_ENV: &str = "CIVET_BROWSER_PERSIST";

/// The cookies / storage of `host_id`'s browser tabs ([`data_store`]).
pub fn data_store_for(host_id: &str) -> DataStore {
    let scratch = std::env::var_os(civet_proto::ENV_STATE_DIR).is_some_and(|d| !d.is_empty());
    let dev_run = crate::app::background() || scratch;
    let opt_in = std::env::var_os(PERSIST_ENV).is_some_and(|v| !v.is_empty() && v != "0");
    let dir = crate::client::state_dir();
    data_store(dev_run, opt_in, &dir.to_string_lossy(), host_id)
}

/// Clears `host_id`'s browser data (cookies, storage, caches: a login),
/// open tabs included; a toast says when it is done.
pub fn clear_host_browser_data(host_id: &str, label: &str, cx: &mut App) {
    let done = platform::clear_data(data_store_for(host_id));
    let toaster = crate::app_state::AppState::global(cx).toaster.clone();
    let label = label.to_owned();
    cx.spawn(async move |cx| {
        let _ = done.await;
        cx.update(|cx| {
            toaster.push(
                cx,
                kit::toasts::NewToast::info(format!("Cleared browser data for {label}")).body(
                    "Cookies and storage of its browser tabs; reload a tab to sign in again.",
                ),
                Some(std::time::Duration::from_millis(5000)),
            )
        });
    })
    .detach();
}

/// Tests: the stores [`clear_host_browser_data`] cleared on this thread.
#[cfg(test)]
pub fn cleared_stores() -> Vec<DataStore> {
    platform::CLEARED.with_borrow(Clone::clone)
}

/// The actions whose bindings apply before the page sees the key: the
/// app's own ⌘ shortcuts, the tab's navigation keys and the worktree arrows
/// (which a page would take to scroll). Their handlers decline
/// (`cx.propagate()`) when they don't apply, and the key is then gone, not
/// given to the page.
pub fn reserve_app_shortcuts(view: &NativeView) {
    view.reserve_action::<Quit>();
    view.reserve_action::<OpenSettings>();
    view.reserve_action::<OpenColorTheme>();
    view.reserve_action::<ToggleSwitcher>();
    view.reserve_action::<SendPrompt>();
    view.reserve_action::<AddProject>();
    view.reserve_action::<NewTerminal>();
    view.reserve_action::<NewBrowserTab>();
    view.reserve_action::<SplitRight>();
    view.reserve_action::<SplitDown>();
    view.reserve_action::<CloseFocused>();
    view.reserve_action::<NextWorktreeInList>();
    view.reserve_action::<PrevWorktreeInList>();
    view.reserve_action::<BrowserFocusUrl>();
    view.reserve_action::<BrowserReload>();
    view.reserve_action::<BrowserBack>();
    view.reserve_action::<BrowserForward>();
}

/// The shortcuts [`reserve_app_shortcuts`] keeps from the page (docs).
pub const RESERVED: &[&str] = &[
    "⌘Q", "⌘,", "⇧⌘T", "⌘K", "⌘P", "⇧⌘B", "⌘O", "⌘T", "⇧⌘O", "⌘D", "⇧⌘D", "⌘W", "⌥↑", "⌥↓", "⌘L",
    "⌘R", "⌘[", "⌘]",
];

/// What the web view tells its [`BrowserView`] (through a channel: see the
/// module doc).
#[derive(Debug, Clone, PartialEq)]
pub enum WebEvent {
    /// Something in the [`PageSnapshot`] may have changed (KVO, a finished
    /// load).
    Changed,
    /// A load started: a previous error is over.
    Started,
    /// A load failed (shown unless it was only cancelled).
    Failed(LoadFailure),
    /// The page opened a window (`window.open`, `target=_blank`): its URL.
    OpenWindow(String),
}

/// What a [`BrowserView`] tells the workspace.
#[derive(Debug, Clone, PartialEq)]
pub enum BrowserEvent {
    /// The page moved or retitled (the tab strip follows).
    PageChanged {
        url: Option<String>,
        title: Option<String>,
    },
    /// The page opened a window: a new browser tab beside this one.
    OpenTab(String),
}

/// One browser tab's page.
pub struct BrowserView {
    tab: TabId,
    /// The URL last asked for (the tab's, or one typed in the URL bar).
    url: String,
    /// The tab's `load_seq` this view has loaded.
    load_seq: u64,
    /// What the page last reported.
    page: PageSnapshot,
    /// The load that failed, while its error page shows.
    error: Option<LoadFailure>,
    url_bar: Entity<InputState>,
    /// The web view, and GPUI's handle on it; `Err` when it couldn't be made
    /// (shown in its place).
    native: Result<(platform::WebView, NativeView), String>,
    /// The tab's own focus: where a press outside the page moves it (the
    /// `Workspace` and `Browser` bindings stay on its path).
    focus: FocusHandle,
    /// Tests: inject [`WebEvent`]s as WebKit would.
    #[cfg(test)]
    events: mpsc::UnboundedSender<WebEvent>,
    _events_task: Task<()>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for BrowserView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserView")
            .field("tab", &self.tab)
            .field("url", &self.url)
            .field("native", &self.native.is_ok())
            .finish_non_exhaustive()
    }
}

impl EventEmitter<BrowserEvent> for BrowserView {}

impl BrowserView {
    #[allow(unsafe_code)]
    /// The page of `tab`, on host `host_id` (whose cookies / storage it
    /// uses: [`data_store_for`]).
    pub fn new(
        tab: &BrowserTab,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded();
        let url = tab.url.clone();
        let store = data_store_for(host_id);
        let native = platform::WebView::new(&url, store, tx.clone()).and_then(|web| {
            // SAFETY: `web.ptr()` is a live NSView (or, in tests, a
            // placeholder the test platform never dereferences) that is in
            // no view hierarchy; `web` keeps it alive past the handle, and
            // only GPUI moves or hides it.
            let view =
                unsafe { NativeView::new(web.ptr(), window, cx) }.map_err(|e| format!("{e:#}"))?;
            reserve_app_shortcuts(&view);
            view.set_background(cx.palette().background, cx);
            Ok((web, view))
        });
        if let Err(err) = &native {
            tracing::warn!(url, "browser tab without a web view: {err}");
        }
        let url_bar = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Enter a URL or a port");
            s.set_value(url.clone(), window, cx);
            s
        });
        let subs = vec![cx.subscribe_in(&url_bar, window, Self::on_url_bar)];
        let events_task = cx.spawn_in(window, async move |this, cx| {
            while let Some(ev) = rx.next().await {
                if this
                    .update_in(cx, |b, window, cx| b.on_web_event(ev, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            tab: tab.id,
            url,
            load_seq: tab.load_seq,
            page: PageSnapshot::default(),
            error: None,
            url_bar,
            native,
            focus: cx.focus_handle(),
            #[cfg(test)]
            events: tx,
            _events_task: events_task,
            _subs: subs,
        }
    }

    pub fn tab(&self) -> TabId {
        self.tab
    }

    /// The tab's `load_seq` this view has loaded.
    pub fn load_seq(&self) -> u64 {
        self.load_seq
    }

    /// The URL last asked for.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// What the page last reported.
    pub fn page(&self) -> &PageSnapshot {
        &self.page
    }

    /// The failed load whose error page shows.
    pub fn error(&self) -> Option<&LoadFailure> {
        self.error.as_ref()
    }

    pub fn url_bar(&self) -> &Entity<InputState> {
        &self.url_bar
    }

    /// Whether the page has a web view (not the error text).
    pub fn has_web_view(&self) -> bool {
        self.native.is_ok()
    }

    fn web(&self) -> Option<&platform::WebView> {
        self.native.as_ref().ok().map(|(w, _)| w)
    }

    /// The page's focus handle (focused: the web view has the keys).
    pub fn page_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.native.as_ref().ok().map(|(_, v)| v.focus_handle(cx))
    }

    /// Whether the page has GPUI's focus.
    pub fn page_focused(&self, window: &Window, cx: &App) -> bool {
        self.page_focus(cx).is_some_and(|h| h.is_focused(window))
    }

    /// Whether the page, the URL bar or the tab's own handle has the focus.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Gives the page the keys (a newly shown tab), or the tab's handle
    /// while the error page shows.
    pub fn focus_page(&self, window: &mut Window, cx: &mut App) {
        match self.page_focus(cx).filter(|_| self.error.is_none()) {
            Some(h) => window.focus(&h, cx),
            None => window.focus(&self.focus, cx),
        }
    }

    /// Takes the keys back from the page, to the tab's own handle.
    pub fn release_page_focus(&self, window: &mut Window, cx: &mut App) {
        if self.page_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
    }

    /// The tab's `load_seq` moved: load its `url` (a terminal link, the
    /// Ports tab).
    pub fn sync_tab(&mut self, tab: &BrowserTab, window: &mut Window, cx: &mut Context<Self>) {
        if tab.load_seq != self.load_seq {
            self.load_seq = tab.load_seq;
            self.load(&tab.url.clone(), window, cx);
        }
    }

    /// Loads `url` (from the URL bar, a retry, the store).
    pub fn load(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.url = url.to_owned();
        self.error = None;
        if let Some(web) = self.web() {
            web.load(url);
        }
        self.set_url_bar(url, window, cx);
        cx.notify();
    }

    /// Back (⌘[); nothing without history.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        if self.page.can_go_back
            && let Some(web) = self.web()
        {
            web.back();
            self.error = None;
            cx.notify();
        }
    }

    /// Forward (⌘]).
    pub fn forward(&mut self, cx: &mut Context<Self>) {
        if self.page.can_go_forward
            && let Some(web) = self.web()
        {
            web.forward();
            self.error = None;
            cx.notify();
        }
    }

    /// Reload (⌘R); on the error page, retry the failed URL.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(failed) = self.error.take() {
            let url = failed.url.unwrap_or_else(|| self.url.clone());
            self.load(&url, window, cx);
            self.focus_page(window, cx);
            return;
        }
        if let Some(web) = self.web() {
            // Nothing loaded yet (the first load is still pending or was
            // cancelled): load the URL again rather than reload nothing.
            if self.page.url.is_none() {
                web.load(&self.url);
            } else {
                web.reload();
            }
        }
        cx.notify();
    }

    /// Stops the current load.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(web) = self.web() {
            web.stop();
        }
        cx.notify();
    }

    /// ⌘L: the URL bar, its text selected.
    pub fn focus_url_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_bar.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    fn on_url_bar(
        &mut self,
        bar: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::PressEnter { .. } => {
                let typed = bar.read(cx).value().to_string();
                let url = normalize_url_input(&typed);
                if let Some(url) = &url {
                    self.load(url, window, cx);
                }
                // The URL loading, or (nothing we can load) what the page
                // shows.
                let shown = url.unwrap_or_else(|| self.shown_url());
                bar.update(cx, |s, cx| s.set_value(shown, window, cx));
                self.focus_page(window, cx);
            }
            // Leaving the bar unsubmitted puts the page's URL back.
            InputEvent::Blur => {
                let shown = self.shown_url();
                self.set_url_bar(&shown, window, cx);
            }
            _ => {}
        }
    }

    /// The URL the bar shows when not being edited: the failed one on the
    /// error page, else the page's, else the one asked for.
    pub fn shown_url(&self) -> String {
        match &self.error {
            Some(e) => e.url.clone().unwrap_or_else(|| self.url.clone()),
            None => self.page.url.clone().unwrap_or_else(|| self.url.clone()),
        }
    }

    /// Sets the URL bar's text unless it is being edited.
    fn set_url_bar(&self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let editing = self.url_bar.read(cx).focus_handle(cx).is_focused(window);
        if !editing && self.url_bar.read(cx).value() != url {
            self.url_bar
                .update(cx, |s, cx| s.set_value(url.to_owned(), window, cx));
        }
    }

    fn on_web_event(&mut self, ev: WebEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            WebEvent::Changed => {}
            WebEvent::Started => self.error = None,
            WebEvent::OpenWindow(url) => {
                // A blank window the page would write into can't be a tab.
                if crate::logic::browser::parse_web_url(&url).is_some() {
                    cx.emit(BrowserEvent::OpenTab(url));
                }
                return;
            }
            WebEvent::Failed(mut f) => {
                // No failing URL from WebKit: the one we asked for.
                f.url = f.url.or_else(|| Some(self.url.clone()));
                if shows_error(&f) {
                    tracing::debug!(?f, "browser: load failed");
                    // The web view stops being painted: keep the keys on
                    // the tab (⌘R retries).
                    let had_keys = self.page_focused(window, cx);
                    self.error = Some(f);
                    if had_keys {
                        window.focus(&self.focus, cx);
                    }
                }
            }
        }
        self.refresh(window, cx);
    }

    /// Reads the page's state; tells the workspace when its URL or title
    /// moved; the URL bar follows.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snap) = self.web().map(platform::WebView::snapshot) else {
            return;
        };
        let moved = snap.url != self.page.url || snap.title != self.page.title;
        self.page = snap;
        if moved {
            cx.emit(BrowserEvent::PageChanged {
                url: self.page.url.clone(),
                title: self.page.title.clone(),
            });
        }
        let shown = self.shown_url();
        self.set_url_bar(&shown, window, cx);
        cx.notify();
    }

    /// Where the web view is and what it shows (dev logs).
    pub fn debug_state(&self) -> String {
        match &self.native {
            Ok((web, _)) => web.debug_state(),
            Err(e) => format!("no web view: {e}"),
        }
    }

    /// Tests: the placeholder web view.
    #[cfg(test)]
    pub fn fake_web(&self) -> Option<&platform::WebView> {
        self.web()
    }

    /// Tests: a [`WebEvent`] as WebKit would send it.
    #[cfg(test)]
    pub fn send_web_event(&self, ev: WebEvent) {
        let _ = self.events.unbounded_send(ev);
    }

    fn toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let nav = |id: &'static str,
                   name: IconName,
                   label: &'static str,
                   enabled: bool,
                   cx: &mut Context<Self>,
                   f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            icon_button(id, name, 14., label, cx)
                .debug_selector(move || id.into())
                .when(!enabled, |d| d.opacity(0.35))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
                })
        };
        let loading = self.page.loading && self.error.is_none();
        div()
            .flex_none()
            .h(px(34.))
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(6.))
            .border_b_1()
            .border_color(p.border)
            .bg(p.chrome)
            .child(nav(
                "browser-back",
                IconName::ArrowLeft,
                "Back (⌘[)",
                self.page.can_go_back,
                cx,
                |this, _, cx| this.back(cx),
            ))
            .child(nav(
                "browser-forward",
                IconName::ArrowRight,
                "Forward (⌘])",
                self.page.can_go_forward,
                cx,
                |this, _, cx| this.forward(cx),
            ))
            .child(if loading {
                nav(
                    "browser-stop",
                    IconName::X,
                    "Stop",
                    true,
                    cx,
                    |this, _, cx| this.stop(cx),
                )
            } else {
                nav(
                    "browser-reload",
                    IconName::RotateCw,
                    "Reload (⌘R)",
                    true,
                    cx,
                    |this, window, cx| this.reload(window, cx),
                )
            })
            .child(
                div()
                    .ml(px(4.))
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "browser-url-bar".into())
                    .child(
                        Input::new(&self.url_bar)
                            .small()
                            .font_family(MONO_FONT)
                            .text_size(text::XS),
                    ),
            )
    }

    fn error_page(&self, f: &LoadFailure, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, hint) = error_text(f);
        let url = f.url.clone().unwrap_or_else(|| self.url.clone());
        div()
            .debug_selector(|| "browser-error".into())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .px(px(24.))
            .child(
                div()
                    .text_size(text::BASE)
                    .text_color(p.body)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .text_color(p.faint)
                    .child(url),
            )
            .when_some(hint, |d, h| {
                d.child(div().text_size(text::SM).text_color(p.quiet).child(h))
            })
            .child(
                div()
                    .text_size(text::XS)
                    .text_color(p.dim)
                    .child(format!("{} ({} {})", f.message, f.domain, f.code)),
            )
            .child(
                div()
                    .id("browser-retry")
                    .debug_selector(|| "browser-retry".into())
                    .mt(px(6.))
                    .h(px(26.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(p.border)
                    .text_size(text::SM)
                    .text_color(p.soft)
                    .cursor_pointer()
                    .hover({
                        let h = p.hover;
                        move |s| s.bg(h)
                    })
                    .child("Retry")
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
    }
}

impl Focusable for BrowserView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BrowserView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let loading = self.page.loading && self.error.is_none();
        let progress = self.page.progress.clamp(0.05, 1.);
        let body = div()
            .id("browser-page")
            // Tests: where the page (the web view's opening) was painted.
            .debug_selector(|| "browser-page".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(p.background)
            // A press anywhere else (sidebar, tab strip, toolbar, right
            // panel…) takes the keys from the page. GPUI's click-to-focus
            // already gives them to the nearest focusable ancestor (often
            // the root), but not when a handler stops the press (the tab
            // strip does). Capture phase: the pressed element can still
            // focus itself.
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.release_page_focus(window, cx);
            }));
        let body = match (&self.native, &self.error) {
            (Ok(_), Some(f)) => body.child(self.error_page(&f.clone(), &p, cx)),
            (Ok((_, view)), None) => body.child(
                div()
                    // Tests: the web view itself was painted (so shown).
                    .debug_selector(|| "browser-web-view".into())
                    .size_full()
                    .child(view.clone()),
            ),
            (Err(err), _) => body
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
                        .gap(px(6.))
                        .child(format!("Could not show {}", self.url))
                        .child(div().text_color(p.dim).child(err.clone())),
                ),
        };
        div()
            .id("browser-tab")
            .key_context(BROWSER)
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(p.background)
            .on_action(
                cx.listener(|this, _: &BrowserFocusUrl, window, cx| this.focus_url_bar(window, cx)),
            )
            .on_action(cx.listener(|this, _: &BrowserReload, window, cx| this.reload(window, cx)))
            .on_action(cx.listener(|this, _: &BrowserBack, _, cx| this.back(cx)))
            .on_action(cx.listener(|this, _: &BrowserForward, _, cx| this.forward(cx)))
            .child(self.toolbar(&p, cx))
            .child(
                // The load's progress, under the toolbar.
                div().relative().h(px(0.)).when(loading, |d| {
                    d.child(
                        div()
                            .debug_selector(|| "browser-loading".into())
                            .absolute()
                            .top(px(-2.))
                            .left_0()
                            .h(px(2.))
                            .w(gpui::relative(progress as f32))
                            .bg(p.link),
                    )
                }),
            )
            .child(body)
    }
}

/// The platform web view behind a [`BrowserView`].
#[cfg(all(target_os = "macos", not(test)))]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    use block2::RcBlock;
    use futures::channel::mpsc::UnboundedSender;
    use futures::channel::oneshot;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{
        ClassType as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class,
        msg_send, sel,
    };
    use objc2_foundation::{
        NSDate, NSError, NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration as _,
        NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest, NSUUID,
    };
    use objc2_web_kit::{
        WKFrameInfo, WKMediaCaptureType, WKNavigation, WKNavigationAction, WKNavigationDelegate,
        WKPermissionDecision, WKSecurityOrigin, WKUIDelegate, WKWebView, WKWebViewConfiguration,
        WKWebsiteDataStore, WKWindowFeatures,
    };

    use super::WebEvent;
    use crate::logic::browser::{DataStore, LoadFailure, MediaDecision, media_decision};

    thread_local! {
        /// Each host's WebKit data store, made once: an in-memory one then
        /// lives as long as the app and is shared by the host's tabs.
        static STORES: RefCell<HashMap<[u8; 16], Retained<WKWebsiteDataStore>>> =
            RefCell::default();
    }

    /// The WebKit store for `store`: `dataStoreForIdentifier:` (macOS 14+)
    /// when persistent, else (or on older systems) a non-persistent one.
    fn website_data_store(store: DataStore, mtm: MainThreadMarker) -> Retained<WKWebsiteDataStore> {
        STORES.with_borrow_mut(|stores| {
            stores
                .entry(store.id)
                .or_insert_with(|| {
                    let by_id =
                        WKWebsiteDataStore::class().responds_to(sel!(dataStoreForIdentifier:));
                    // SAFETY: main thread (`mtm`); the identifier is never
                    // nil (`data_store_id`), and the selector exists.
                    unsafe {
                        if store.persistent && by_id {
                            WKWebsiteDataStore::dataStoreForIdentifier(
                                &NSUUID::from_bytes(store.id),
                                mtm,
                            )
                        } else {
                            if store.persistent {
                                tracing::info!("browser data is in memory only before macOS 14");
                            }
                            WKWebsiteDataStore::nonPersistentDataStore(mtm)
                        }
                    }
                })
                .clone()
        })
    }

    /// Removes everything in `store` (cookies, storage, caches), live
    /// pages' included. Resolves when WebKit is done.
    pub fn clear_data(store: DataStore) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let Some(mtm) = MainThreadMarker::new() else {
            return rx;
        };
        let ds = website_data_store(store, mtm);
        let tx = Cell::new(Some(tx));
        let done = RcBlock::new(move || {
            if let Some(tx) = tx.take() {
                let _ = tx.send(());
            }
        });
        // SAFETY: main thread; WebKit copies the block.
        unsafe {
            ds.removeDataOfTypes_modifiedSince_completionHandler(
                &WKWebsiteDataStore::allWebsiteDataTypes(mtm),
                &NSDate::distantPast(),
                &done,
            );
        }
        rx
    }

    /// What the page shows and can do (read after each [`WebEvent`]).
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct PageSnapshot {
        pub url: Option<String>,
        pub title: Option<String>,
        pub loading: bool,
        pub can_go_back: bool,
        pub can_go_forward: bool,
        /// 0…1 while loading.
        pub progress: f64,
    }

    /// The web view properties observed with KVO.
    const OBSERVED: [&str; 6] = [
        "URL",
        "title",
        "loading",
        "canGoBack",
        "canGoForward",
        "estimatedProgress",
    ];

    pub struct DelegateIvars {
        events: UnboundedSender<WebEvent>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; `Delegate`
        // doesn't implement Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CivetBrowserDelegate"]
        #[ivars = DelegateIvars]
        struct Delegate;

        impl Delegate {
            // KVO on the web view (OBSERVED).
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe_value(
                &self,
                _key_path: Option<&NSString>,
                _object: Option<&AnyObject>,
                _change: Option<&AnyObject>,
                _context: *mut c_void,
            ) {
                self.send(WebEvent::Changed);
            }
        }

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl WKNavigationDelegate for Delegate {
            #[unsafe(method(webView:didStartProvisionalNavigation:))]
            fn did_start(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
                self.send(WebEvent::Started);
            }

            #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
            fn did_fail_provisional(
                &self,
                _web: &WKWebView,
                _nav: Option<&WKNavigation>,
                error: &NSError,
            ) {
                self.send(WebEvent::Failed(failure(error)));
            }

            #[unsafe(method(webView:didFailNavigation:withError:))]
            fn did_fail(&self, _web: &WKWebView, _nav: Option<&WKNavigation>, error: &NSError) {
                self.send(WebEvent::Failed(failure(error)));
            }

            #[unsafe(method(webView:didFinishNavigation:))]
            fn did_finish(&self, _web: &WKWebView, _nav: Option<&WKNavigation>) {
                self.send(WebEvent::Changed);
            }

            #[unsafe(method(webViewWebContentProcessDidTerminate:))]
            fn did_terminate(&self, web: &WKWebView) {
                // SAFETY: a getter on the main thread.
                let url = unsafe { web.URL() }
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string());
                self.send(WebEvent::Failed(LoadFailure {
                    url,
                    domain: "Civet".into(),
                    code: 0,
                    message: "The page's web content process stopped".into(),
                }));
            }
        }

        unsafe impl WKUIDelegate for Delegate {
            // `window.open` / `target=_blank`: no second web view here; the
            // URL opens in a new tab beside this one (`window.opener` is
            // then null: popup-based logins don't work, redirects do).
            #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
            fn create_web_view(
                &self,
                _web: &WKWebView,
                _config: &WKWebViewConfiguration,
                action: &WKNavigationAction,
                _features: &WKWindowFeatures,
            ) -> *mut WKWebView {
                // SAFETY: getters on the main thread.
                let url = unsafe { action.request().URL() }
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string());
                if let Some(url) = url {
                    self.send(WebEvent::OpenWindow(url));
                }
                // nil: WebKit opens no window of its own.
                std::ptr::null_mut()
            }

            // getUserMedia (macOS 12+; before, WebKit's default applies):
            // `logic::browser::media_decision`. macOS then asks the user
            // once for Civet itself (Info.plist's usage descriptions).
            #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
            fn media_capture(
                &self,
                _web: &WKWebView,
                origin: &WKSecurityOrigin,
                _frame: &WKFrameInfo,
                kind: WKMediaCaptureType,
                decision_handler: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
            ) {
                // SAFETY: getters on the main thread.
                let (protocol, host) =
                    unsafe { (origin.protocol().to_string(), origin.host().to_string()) };
                let decision = media_decision(&protocol, &host);
                tracing::info!(protocol, host, kind = kind.0, ?decision, "browser: media capture");
                decision_handler.call((match decision {
                    MediaDecision::Grant => WKPermissionDecision::Grant,
                    MediaDecision::Deny => WKPermissionDecision::Deny,
                },));
            }
        }
    );

    impl Delegate {
        fn new(mtm: MainThreadMarker, events: UnboundedSender<WebEvent>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(DelegateIvars { events });
            // SAFETY: NSObject's designated initialiser.
            unsafe { msg_send![super(this), init] }
        }

        fn send(&self, ev: WebEvent) {
            // The view is gone: nothing to tell.
            let _ = self.ivars().events.unbounded_send(ev);
        }
    }

    /// An `NSError` from WebKit as a [`LoadFailure`].
    fn failure(error: &NSError) -> LoadFailure {
        let info = error.userInfo();
        // WebKit sets the NSURL (`NSURLErrorFailingURLErrorKey`); the string
        // form is often missing.
        let url = info
            .objectForKey(&NSString::from_str("NSErrorFailingURLKey"))
            .and_then(|o| o.downcast::<NSURL>().ok())
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string())
            .or_else(|| {
                info.objectForKey(&NSString::from_str("NSErrorFailingURLStringKey"))
                    .and_then(|o| o.downcast::<NSString>().ok())
                    .map(|s| s.to_string())
            });
        LoadFailure {
            url,
            domain: error.domain().to_string(),
            code: error.code() as i64,
            message: error.localizedDescription().to_string(),
        }
    }

    /// A WKWebView loading a URL, with its delegate and observers.
    pub struct WebView {
        view: Retained<WKWebView>,
        delegate: Retained<Delegate>,
    }

    impl WebView {
        pub fn new(
            url: &str,
            store: DataStore,
            events: UnboundedSender<WebEvent>,
        ) -> Result<Self, String> {
            let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
            let delegate = Delegate::new(mtm, events);
            // SAFETY: plain WebKit calls on the main thread (`mtm`), with
            // objects made here. The delegates are weak references: `self`
            // keeps the delegate alive, and Drop clears them and the
            // observers before either goes.
            let view = unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                // The host's cookies and storage (`data_store_for`).
                config.setWebsiteDataStore(&website_data_store(store, mtm));
                // GPUI sets the frame on the first frame that paints it.
                let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(640., 480.));
                let view =
                    WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
                // Safari's Develop menu can attach (macOS 13.3+).
                if view.respondsToSelector(sel!(setInspectable:)) {
                    view.setInspectable(true);
                }
                view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                for key in OBSERVED {
                    view.addObserver_forKeyPath_options_context(
                        &delegate,
                        &NSString::from_str(key),
                        NSKeyValueObservingOptions::New,
                        std::ptr::null_mut(),
                    );
                }
                view
            };
            let web = Self { view, delegate };
            web.load(url);
            Ok(web)
        }

        pub fn ptr(&self) -> NonNull<c_void> {
            NonNull::from(&*self.view).cast()
        }

        pub fn load(&self, url: &str) {
            let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
                self.delegate.send(WebEvent::Failed(LoadFailure {
                    url: Some(url.to_owned()),
                    domain: "Civet".into(),
                    code: 0,
                    message: "Not a URL".into(),
                }));
                return;
            };
            // SAFETY: main thread (the view is MainThreadOnly and lives in a
            // GPUI entity).
            unsafe {
                self.view
                    .loadRequest(&NSURLRequest::requestWithURL(&ns_url));
            }
        }

        pub fn back(&self) {
            // SAFETY: as `load`.
            unsafe { self.view.goBack() };
        }

        pub fn forward(&self) {
            // SAFETY: as `load`.
            unsafe { self.view.goForward() };
        }

        pub fn reload(&self) {
            // SAFETY: as `load`.
            unsafe { self.view.reload() };
        }

        pub fn stop(&self) {
            // SAFETY: as `load`.
            unsafe { self.view.stopLoading() };
        }

        pub fn snapshot(&self) -> PageSnapshot {
            // SAFETY: getters on the main thread.
            unsafe {
                let v = &self.view;
                PageSnapshot {
                    url: v
                        .URL()
                        .and_then(|u| u.absoluteString())
                        .map(|s| s.to_string())
                        .filter(|s| !s.is_empty()),
                    title: v.title().map(|t| t.to_string()).filter(|t| !t.is_empty()),
                    loading: v.isLoading(),
                    can_go_back: v.canGoBack(),
                    can_go_forward: v.canGoForward(),
                    progress: v.estimatedProgress(),
                }
            }
        }

        /// Frame in window points (AppKit's bottom-left origin), whether
        /// hidden, URL, title, loading.
        pub fn debug_state(&self) -> String {
            let v = &self.view;
            let in_window = v.convertRect_toView(v.bounds(), None);
            format!(
                "frame={:?} hidden={} in_window={} {:?}",
                (
                    in_window.origin.x,
                    in_window.origin.y,
                    in_window.size.width,
                    in_window.size.height
                ),
                v.isHiddenOrHasHiddenAncestor(),
                v.window().is_some(),
                self.snapshot(),
            )
        }
    }

    impl Drop for WebView {
        fn drop(&mut self) {
            // SAFETY: main thread; the observers were added in `new`.
            unsafe {
                for key in OBSERVED {
                    self.view
                        .removeObserver_forKeyPath(&self.delegate, &NSString::from_str(key));
                }
                self.view.setNavigationDelegate(None);
                self.view.setUIDelegate(None);
                self.view.stopLoading();
            }
        }
    }
}

/// Tests: a placeholder the test platform attaches without touching it,
/// recording what was asked of it. Elsewhere (not macOS): none.
#[cfg(any(test, not(target_os = "macos")))]
mod platform {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use futures::channel::mpsc::UnboundedSender;
    use futures::channel::oneshot;

    use super::WebEvent;
    use crate::logic::browser::DataStore;

    thread_local! {
        /// Tests: every store [`clear_data`] cleared.
        pub static CLEARED: RefCell<Vec<DataStore>> = RefCell::default();
    }

    /// Records the store as cleared; done at once.
    pub fn clear_data(store: DataStore) -> oneshot::Receiver<()> {
        CLEARED.with_borrow_mut(|c| c.push(store));
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(());
        rx
    }

    /// What the page shows and can do (read after each [`WebEvent`]).
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct PageSnapshot {
        pub url: Option<String>,
        pub title: Option<String>,
        pub loading: bool,
        pub can_go_back: bool,
        pub can_go_forward: bool,
        /// 0…1 while loading.
        pub progress: f64,
    }

    #[derive(Debug)]
    pub struct WebView {
        /// Every call made: `load <url>`, `back`, `forward`, `reload`, `stop`.
        pub calls: RefCell<Vec<String>>,
        /// What [`Self::snapshot`] reports.
        pub page: RefCell<PageSnapshot>,
        /// The data store it was made with.
        pub store: DataStore,
    }

    impl WebView {
        pub fn new(
            url: &str,
            store: DataStore,
            _events: UnboundedSender<WebEvent>,
        ) -> Result<Self, String> {
            if !cfg!(test) {
                return Err("browser tabs need macOS".into());
            }
            let web = Self {
                calls: RefCell::default(),
                page: RefCell::default(),
                store,
            };
            web.load(url);
            Ok(web)
        }

        pub fn ptr(&self) -> NonNull<c_void> {
            NonNull::dangling()
        }

        pub fn load(&self, url: &str) {
            self.calls.borrow_mut().push(format!("load {url}"));
        }

        pub fn back(&self) {
            self.calls.borrow_mut().push("back".into());
        }

        pub fn forward(&self) {
            self.calls.borrow_mut().push("forward".into());
        }

        pub fn reload(&self) {
            self.calls.borrow_mut().push("reload".into());
        }

        pub fn stop(&self) {
            self.calls.borrow_mut().push("stop".into());
        }

        pub fn snapshot(&self) -> PageSnapshot {
            self.page.borrow().clone()
        }

        pub fn debug_state(&self) -> String {
            "placeholder".into()
        }
    }
}
