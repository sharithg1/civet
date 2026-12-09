//! A browser tab: a web page in the system WKWebView, inside the tab's
//! bounds. **A prototype** to de-risk the embedded browser (no URL bar,
//! back / forward or persistence yet).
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
//!   view or a closed window leave no ghost on screen.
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
//! - [`RESERVED`]: the app's own ⌘ shortcuts (⌘T, ⌘W, ⌘K, ⌘D, ⌘,…) and
//!   ⌥↑ / ⌥↓ are reserved with [`NativeView::reserve_action`], so they reach
//!   GPUI before the page and a page can't swallow them (as Chrome reserves
//!   ⌘T / ⌘W). Other keys go to the page first; the ⌥ shortcuts (⌥1…⌥9, ⌥T…)
//!   still work when the page leaves them (no text field focused) and type
//!   their character in a page field, like the ⌥ rule in `keymap`.
//! - Focus back to GPUI: a press outside the tab's bounds moves GPUI's focus
//!   from the page to the tab's own handle (still under the `Workspace` key
//!   context), before the pressed element takes it if it wants it;
//!   `RootView` does the same while a dialog is open, so the page never
//!   keeps the keys under an overlay. A newly shown tab focuses its page.
//! - A non-persistent `WKWebsiteDataStore` (no cookies or storage outlive
//!   the tab, nothing is written under ~/Library or the real state), and
//!   `inspectable` for Safari's Web Inspector (macOS 13.3+).
//!
//! The URL is `$CIVET_BROWSER_URL`, else `http://localhost:3000`
//! ([`default_url`]); ⇧⌘O ([`crate::actions::NewBrowserTab`]) opens one in
//! the active worktree.
//!
//! # Status (Dec 2026)
//!
//! Verified: the tab model; that only the shown tab paints its page, at
//! the tab's bounds, following resizes, tab / worktree / stats switches;
//! that pages survive being hidden and drop when their tab closes; focus
//! moves into a shown page and out on a press elsewhere, a dialog, or the
//! tab hiding; the Workspace shortcuts dispatch from the page's focus
//! (`views::browser_tests`). A hidden dev run (`CIVET_DEV_BACKGROUND`)
//! made a real WKWebView, attached it and loaded a localhost page.
//! Not yet seen on screen: AppKit placement, overlays drawn over the page,
//! the key-equivalent round trip (reserved keys, ⌘C / ⌘V / ⌘A in page
//! fields). Those need a visible run; `CIVET_LOG=civet_app::views::workspace=debug`
//! logs each web view's AppKit frame after every frame.
//!
//! # Estimate for the full feature
//!
//! About 2–3 weeks, mostly UI and WebKit delegates rather than embedding:
//! URL bar + back / forward / reload / loading state (a `WKNavigationDelegate`
//! and KVO on `URL` / `title` / `isLoading` / `canGoBack`): 3–4 days;
//! "Open in Civet" from the Ports tab (open the forward, then a tab on its
//! local port): 1 day; ⌘-click on localhost links in terminals (route
//! `TerminalEvent::OpenUrl` for localhost / forwarded ports): 1 day;
//! persistent cookies (`WKWebsiteDataStore::dataStoreForIdentifier`, macOS
//! 14+, one store per host, cleared with the host): 1–2 days; microphone /
//! camera for getUserMedia (`WKUIDelegate`'s media-capture decision, an
//! `NSMicrophoneUsageDescription` in the bundle's Info.plist, the TCC
//! prompt): 2 days; tabs restored across launches, new-window / popup
//! handling (`createWebView…` → a new tab), downloads, find-in-page, zoom:
//! 3–5 days; hardening the visible-run cases above: 2 days.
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
//! - A page's own ⌘K / ⌘D / ⌘, never fires (reserved for the app).
//!
//! `#[gpui::test]`s can't show a WKWebView (offscreen windows), but the test
//! platform attaches any pointer as a native view, so the tests use a
//! placeholder ([`platform::WebView`] under `cfg(test)`) and check GPUI's
//! side: what is painted, focus, reserved keys.

use gpui::prelude::*;
use gpui::{App, Context, FocusHandle, Focusable, NativeView, Window, div, px};

use crate::actions::*;
use crate::theme::ActivePalette as _;

/// The env var naming the URL a new browser tab opens.
pub const URL_ENV: &str = "CIVET_BROWSER_URL";

/// What a new browser tab opens: `$CIVET_BROWSER_URL`, else a dev server
/// on `localhost:3000` (a forwarded port; see `civet_client::forwards`).
pub fn default_url() -> String {
    std::env::var(URL_ENV)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "http://localhost:3000".into())
}

/// The actions whose bindings apply before the page sees the key: the
/// app's own ⌘ shortcuts and the worktree arrows (which a page would take
/// to scroll). Their handlers decline (`cx.propagate()`) when they don't
/// apply, and the key is then gone, not given to the page.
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
}

/// The shortcuts [`reserve_app_shortcuts`] keeps from the page (docs).
pub const RESERVED: &[&str] = &[
    "⌘Q", "⌘,", "⇧⌘T", "⌘K", "⌘P", "⇧⌘B", "⌘O", "⌘T", "⇧⌘O", "⌘D", "⇧⌘D", "⌘W", "⌥↑", "⌥↓",
];

/// One browser tab's page.
pub struct BrowserView {
    url: String,
    /// The web view, and GPUI's handle on it; `Err` when it couldn't be made
    /// (shown in its place).
    native: Result<(platform::WebView, NativeView), String>,
    /// The tab's own focus: where a press outside the page moves it (the
    /// `Workspace` bindings stay on its path).
    focus: FocusHandle,
}

impl std::fmt::Debug for BrowserView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserView")
            .field("url", &self.url)
            .field("native", &self.native.is_ok())
            .finish_non_exhaustive()
    }
}

impl BrowserView {
    #[allow(unsafe_code)]
    pub fn new(url: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let native = platform::WebView::new(url).and_then(|web| {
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
        Self {
            url: url.to_owned(),
            native,
            focus: cx.focus_handle(),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the page has a web view (not the error text).
    pub fn has_web_view(&self) -> bool {
        self.native.is_ok()
    }

    /// The page's focus handle (focused: the web view has the keys).
    pub fn page_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.native.as_ref().ok().map(|(_, v)| v.focus_handle(cx))
    }

    /// Whether the page has GPUI's focus.
    pub fn page_focused(&self, window: &Window, cx: &App) -> bool {
        self.page_focus(cx).is_some_and(|h| h.is_focused(window))
    }

    /// Whether the page or the tab's own handle has the focus.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Gives the page the keys (a newly shown tab).
    pub fn focus_page(&self, window: &mut Window, cx: &mut App) {
        match self.page_focus(cx) {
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

    /// Where the web view is and what it shows (dev logs).
    pub fn debug_state(&self) -> String {
        match &self.native {
            Ok((web, _)) => web.debug_state(),
            Err(e) => format!("no web view: {e}"),
        }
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
        let outer = div()
            .id("browser-tab")
            // Tests: where the page (the web view's opening) was painted.
            .debug_selector(|| "browser-page".into())
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(p.background)
            // A press anywhere else (sidebar, tab strip, right panel…) takes
            // the keys from the page. GPUI's click-to-focus already gives
            // them to the nearest focusable ancestor (often the root), but
            // not when a handler stops the press (the tab strip does).
            // Capture phase: the pressed element can still focus itself.
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.release_page_focus(window, cx);
            }));
        match &self.native {
            Ok((_, view)) => outer.child(view.clone()),
            Err(err) => outer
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
        }
    }
}

/// The platform web view behind a [`BrowserView`].
#[cfg(all(target_os = "macos", not(test)))]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol as _;
    use objc2::{MainThreadMarker, MainThreadOnly as _, sel};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};

    /// A WKWebView loading a URL.
    pub struct WebView(Retained<WKWebView>);

    impl WebView {
        pub fn new(url: &str) -> Result<Self, String> {
            let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
            let ns_url = NSURL::URLWithString(&NSString::from_str(url))
                .ok_or_else(|| format!("not a URL: {url}"))?;
            // SAFETY: plain WebKit calls on the main thread (`mtm`), with
            // objects made here.
            unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                // Nothing (cookies, storage, cache) outlives the tab or
                // touches the user's state.
                config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
                // GPUI sets the frame on the first frame that paints it.
                let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(640., 480.));
                let view =
                    WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
                // Safari's Develop menu can attach (macOS 13.3+).
                if view.respondsToSelector(sel!(setInspectable:)) {
                    view.setInspectable(true);
                }
                view.loadRequest(&NSURLRequest::requestWithURL(&ns_url));
                Ok(Self(view))
            }
        }

        pub fn ptr(&self) -> NonNull<c_void> {
            NonNull::from(&*self.0).cast()
        }

        /// Frame in window points (AppKit's bottom-left origin), whether
        /// hidden, URL, title, loading.
        pub fn debug_state(&self) -> String {
            // SAFETY: getters on the main thread (the view is MainThreadOnly
            // and lives in a GPUI entity).
            unsafe {
                let v = &self.0;
                let in_window = v.convertRect_toView(v.bounds(), None);
                let url = v.URL().map(|u| u.absoluteString().map(|s| s.to_string()));
                format!(
                    "frame={:?} hidden={} in_window={} url={:?} title={:?} loading={}",
                    (
                        in_window.origin.x,
                        in_window.origin.y,
                        in_window.size.width,
                        in_window.size.height
                    ),
                    v.isHiddenOrHasHiddenAncestor(),
                    v.window().is_some(),
                    url.flatten(),
                    v.title().map(|t| t.to_string()),
                    v.isLoading(),
                )
            }
        }
    }
}

/// Tests: a placeholder the test platform attaches without touching it.
/// Elsewhere (not macOS): none.
#[cfg(any(test, not(target_os = "macos")))]
mod platform {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    pub struct WebView;

    impl WebView {
        pub fn new(_url: &str) -> Result<Self, String> {
            if cfg!(test) {
                Ok(Self)
            } else {
                Err("browser tabs need macOS".into())
            }
        }

        pub fn ptr(&self) -> NonNull<c_void> {
            NonNull::dangling()
        }

        pub fn debug_state(&self) -> String {
            "placeholder".into()
        }
    }
}
