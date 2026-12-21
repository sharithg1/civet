//! Application setup: logging, the client core's runtime, platform hooks,
//! the main window, and the dev hooks (background mode, command-file input,
//! screenshot).

use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{
    ActivationPolicy, App, AppContext as _, Bounds, Menu, MenuItem, OsAction, SystemMenuType,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, point, px, size,
};
use gpui_component::Root;

use crate::actions::{About, CheckForUpdates, OpenColorTheme, OpenSettings, PasteAsFile, Quit};
use crate::app_state::AppState;
use crate::assets::Assets;
use crate::client::{self, Client};
use crate::views::RootView;

pub const APP_NAME: &str = "Civet";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Main window size (tauri.conf.json: 1280×820, min 720×480 as Boa).
pub const WINDOW_SIZE: (f32, f32) = (1280., 820.);
pub const WINDOW_MIN_SIZE: (f32, f32) = (720., 480.);
/// Traffic lights at Tauri's place, in GPUI's terms (see Boa's app.rs: tao's
/// (14, 22) puts the buttons' top at 16).
pub const TRAFFIC_LIGHTS: (f32, f32) = (14., 16.);

/// The variable for [`background`].
pub const BACKGROUND_ENV: &str = "CIVET_DEV_BACKGROUND";

/// The main window's size: [`WINDOW_SIZE`], or `CIVET_DEV_WINDOW_SIZE=WxH`
/// (feature `dev-hooks`; the review shots are 1400×900 and 1000×700).
pub fn window_size() -> (f32, f32) {
    #[cfg(feature = "dev-hooks")]
    if let Some(size) = std::env::var("CIVET_DEV_WINDOW_SIZE")
        .ok()
        .and_then(|v| parse_size(&v))
    {
        return size;
    }
    WINDOW_SIZE
}

/// `"1400x900"` → (1400, 900).
pub fn parse_size(v: &str) -> Option<(f32, f32)> {
    let (w, h) = v.trim().split_once('x')?;
    let (w, h) = (w.parse::<f32>().ok()?, h.parse::<f32>().ok()?);
    (w >= WINDOW_MIN_SIZE.0 && h >= WINDOW_MIN_SIZE.1).then_some((w, h))
}

/// `CIVET_DEV_BACKGROUND=1` (feature `dev-hooks`): the app stays off the
/// screen of whoever uses this Mac: an accessory app (no Dock icon, no menu
/// bar) that never activates and opens its windows hidden. Drive it with
/// `CIVET_DEV_INPUT`, capture with `shot` / `CIVET_SCREENSHOT` (offscreen).
/// Always false without `dev-hooks`.
pub fn background() -> bool {
    #[cfg(feature = "dev-hooks")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            std::env::var_os(BACKGROUND_ENV).is_some_and(|v| !v.is_empty() && v != "0")
        })
    }
    #[cfg(not(feature = "dev-hooks"))]
    {
        false
    }
}

/// Brings `window` to the front, except in [`background`] mode.
pub fn activate_window(window: &mut Window) {
    if !background() {
        window.activate_window();
    }
}

/// Log to stderr and to `<state_dir>/logs/civet-desktop.log` (the file the
/// Tauri app wrote). `CIVET_LOG`
/// filters both (default `info`).
fn init_logging(state_dir: &std::path::Path) {
    use tracing_subscriber::prelude::*;

    let filter = tracing_subscriber::EnvFilter::try_from_env("CIVET_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let file =
        civet_client::logfile::CappedLog::open(state_dir, civet_client::logfile::MAX_LOG_BYTES)
            .ok();
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_target(false)
            .with_writer(std::sync::Mutex::new(f))
    });
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_writer(std::io::stderr),
        )
        .with(file_layer)
        .try_init();
}

/// Starts the app. Never returns until the app quits.
///
/// # Panics
/// If the tokio runtime cannot be created.
pub fn run() {
    let started = std::time::Instant::now();
    let state_dir = client::state_dir();
    init_logging(&state_dir);
    tracing::info!(version = VERSION, state_dir = %state_dir.display(), "civet-app starting");
    let shared = match client::shared_daemons(&state_dir) {
        Ok(shared) => shared,
        Err(why) => {
            // Never fall back to the normal connector on that dir: it would
            // run as the installed app's client, with its prefs.
            tracing::error!("{}: {why}; not starting", client::SHARED_DAEMONS_ENV);
            eprintln!("civet-app: {}: {why}", client::SHARED_DAEMONS_ENV);
            std::process::exit(2);
        }
    };
    if let Some(s) = &shared {
        tracing::warn!(
            local = %s.local_state_dir.display(),
            "{}: attached to the installed Civet's daemons (attach-only: never started, \
             upgraded or restarted here; shared panes are not resized; \
             CIVET_DEV_SHARED_DAEMONS=0 for the dev build's own)",
            client::SHARED_DAEMONS_ENV
        );
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("civet-rt")
        .build()
        .expect("tokio runtime");
    let handle = rt.handle().clone();

    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            init(cx);
            crate::notifications::init(cx);
            crate::updater::init(cx);
            if background() {
                cx.set_activation_policy(ActivationPolicy::Accessory);
            }
            // Bundled daemons sit in the .app's Resources (Phase 7); dev
            // builds search $CIVET_DIST_DIR, ~/.civet/dist and the workspace
            // target dir, as the Tauri app does.
            let connector = Arc::new(Client::ssh_connector(
                &state_dir,
                crate::bundle::resource_dir().as_deref(),
                shared.as_ref(),
            ));
            let (client, events) = Client::new(
                handle.clone(),
                connector,
                client::manager_config(shared.as_ref()),
            );
            watch_platform(&client, cx);
            let state = AppState::init(client.clone(), &state_dir, window_size().0, cx);
            if let Some(s) = &shared {
                // The threads view's pins, archive, snoozes… start as the
                // installed app's (copied once, read-only), then stay the
                // dev build's own.
                crate::models::shared_prefs::import_once(
                    &state.prefs,
                    &s.local_state_dir.join(crate::app_state::DESKTOP_DIR),
                    cx,
                );
            }
            let init_store = state.store.update(cx, |s, cx| s.init_app(cx));
            init_store.detach();
            let window = match open_main_window(cx) {
                Ok(w) => w,
                Err(err) => {
                    tracing::error!("failed to open the main window: {err:#}");
                    cx.quit();
                    return;
                }
            };
            spawn_event_loop(events, cx);
            if !background() {
                cx.activate(true);
            }
            let _ = window.update(cx, |_, window, _| {
                window.on_next_frame(move |_, _| {
                    tracing::info!("first frame after {} ms", started.elapsed().as_millis());
                });
            });
            // Shut the sessions down cleanly (Goodbye) on the way out.
            let shutdown = client.clone();
            cx.on_app_quit(move |_| {
                let c = shutdown.clone();
                let done = c.rt.spawn(async move { c.hosts.shutdown().await });
                async move {
                    let _ = done.await;
                }
            })
            .detach();
            #[cfg(feature = "dev-hooks")]
            if let Some(path) = std::env::var_os("CIVET_DEV_INPUT") {
                kit::dev::input::start(
                    std::path::PathBuf::from(path),
                    window.into(),
                    background(),
                    cx,
                );
            }
            #[cfg(feature = "screenshot")]
            if let Some(out) = std::env::var_os("CIVET_DEV_BENCH") {
                dev::bench(window, out.into(), cx);
            }
            if std::env::var_os("CIVET_DEV_STATS").is_some() {
                dev::log_stats(window, cx);
            }
            #[cfg(feature = "screenshot")]
            if let Some(path) = std::env::var_os("CIVET_DEV_ABOUT_SHOT") {
                screenshot::about(path.into(), cx);
            }
            #[cfg(feature = "screenshot")]
            if let Some(path) = std::env::var_os("CIVET_SCREENSHOT") {
                screenshot::capture_and_quit(window, path.into(), cx);
            }
        });
    drop(rt);
}

/// Registers everything app-wide: components, fonts, theme, keys, menus.
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    if let Err(err) = kit::assets::load_fonts(cx) {
        tracing::warn!("bundled fonts unavailable, using system fonts: {err:#}");
    }
    crate::theme::init(cx);
    crate::keymap::init(cx);
    cx.on_action(|_: &Quit, cx| quit(cx));
    cx.on_action(|_: &About, cx| crate::views::about::open(cx));
    cx.on_action(|_: &CheckForUpdates, cx| {
        crate::views::about::open(cx);
        crate::updater::check_now(cx);
    });
    cx.set_menus(menus());
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
}

/// ⌘Q: quits, asking first while file tabs have unsaved edits.
fn quit(cx: &mut App) {
    let asked = ask_before_discarding(
        "Quit with unsaved changes?",
        "Quitting",
        "Quit",
        std::rc::Rc::new(|_, cx| cx.quit()),
        cx,
    );
    if !asked {
        cx.quit();
    }
}

/// The main window's close button: closing it quits (the last window), so
/// it asks first, like ⌘Q, while file tabs have unsaved edits.
pub fn guard_window_close(window: &mut Window, cx: &App) {
    window.on_window_should_close(cx, |_, cx| {
        !ask_before_discarding(
            "Close with unsaved changes?",
            "Closing the window",
            "Close",
            std::rc::Rc::new(|window, _| window.remove_window()),
            cx,
        )
    });
}

/// "Restart to Update" (the status bar's pill, About): installs the update
/// and relaunches, which quits, so it asks first while file tabs have
/// unsaved edits. The question shows in the main window, brought forward.
pub fn restart_to_update(updates: &gpui::Entity<crate::models::updates::Updates>, cx: &mut App) {
    let u = updates.clone();
    let asked = ask_before_discarding(
        "Restart with unsaved changes?",
        "Restarting to update",
        "Restart",
        std::rc::Rc::new(move |_, cx| u.update(cx, |u, cx| u.restart_to_update(cx))),
        cx,
    );
    if !asked {
        updates.update(cx, |u, cx| u.restart_to_update(cx));
        return;
    }
    let main = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Root>())
        .find(|w| root_view(*w, cx).is_some());
    if let Some(main) = main {
        let _ = main.update(cx, |_, window, _| activate_window(window));
    }
}

/// While file tabs have unsaved edits, asks whether `doing` (e.g.
/// "Quitting") may discard them, with `then` behind the `label` button;
/// returns whether it asked (false: nothing to lose, go ahead).
fn ask_before_discarding(
    title: &str,
    doing: &str,
    label: &str,
    then: crate::models::layout::ConfirmCallback,
    cx: &mut App,
) -> bool {
    let Some(state) = crate::app_state::AppState::try_global(cx).cloned() else {
        return false;
    };
    let n = state.store.read(cx).dirty_files.len();
    if n == 0 {
        return false;
    }
    let what = if n == 1 {
        "A file has".to_owned()
    } else {
        format!("{n} files have")
    };
    let req = crate::models::layout::ConfirmRequest {
        title: title.into(),
        body: format!("{what} changes that are not saved. {doing} discards them."),
        confirm_label: label.into(),
        on_confirm: then,
        focus_cancel: true,
        safe: false,
    };
    state
        .layout
        .update(cx, |l, cx| l.set_confirm(Some(req), cx));
    true
}

/// The menu bar: Tauri's default menu with About / Check for Updates… at
/// the top of the app menu (updater.rs `menu`), Settings… (⌘,) and Paste as
/// File (⇧⌘V) under Edit → Paste.
pub fn menus() -> Vec<Menu> {
    use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
    vec![
        Menu::new(APP_NAME).items([
            MenuItem::action("About Civet", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Color Theme…", OpenColorTheme),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Civet", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::action("Paste as File", PasteAsFile),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
    ]
}

/// Wake-ups and network changes: rebind and ping every session at once
/// (the Tauri app's `wake::spawn` poller plus the OS notifications, here
/// from `kit::platform::watch`).
fn watch_platform(client: &Client, cx: &mut App) {
    let poll = client.hosts.clone();
    if let Err(e) = civet_client::wake::spawn(move |reason| {
        tracing::debug!(?reason, "notify_network_change");
        poll.notify_network_change();
    }) {
        tracing::warn!(error = %e, "wake detector not started");
    }
    let (monitor, mut rx) = kit::platform::watch();
    let hosts = client.hosts.clone();
    cx.spawn(async move |_| {
        let _monitor = monitor;
        while let Some(event) = rx.next().await {
            tracing::info!(?event, "platform event");
            hosts.notify_network_change();
        }
    })
    .detach();
}

/// The client core's events → the views.
fn spawn_event_loop(
    mut events: futures::channel::mpsc::UnboundedReceiver<client::UiEvent>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            cx.update(|cx| {
                if let Some(state) = AppState::try_global(cx).cloned() {
                    state.on_ui_event(event, cx);
                }
            });
        }
    })
    .detach();
}

/// Window options for the main window: 1280×820, min 720×480, transparent
/// title bar with the traffic lights at Tauri's place; the app draws the
/// title row and moves the window from it (`kit::chrome::WindowDrag`).
pub fn main_window_options(cx: &App) -> WindowOptions {
    let (w, h) = window_size();
    let (min_w, min_h) = WINDOW_MIN_SIZE;
    let (lx, ly) = TRAFFIC_LIGHTS;
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(w), px(h)),
            cx,
        ))),
        window_min_size: Some(size(px(min_w), px(min_h))),
        titlebar: Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(lx), px(ly))),
        }),
        app_owns_titlebar_drag: true,
        app_id: Some("dev.civet.desktop".into()),
        focus: !background(),
        show: !background(),
        ..Default::default()
    }
}

/// Opens the main window: gpui-component's [`Root`] around [`RootView`].
/// Needs the [`AppState`] global.
pub fn open_main_window(cx: &mut App) -> anyhow::Result<WindowHandle<Root>> {
    let options = main_window_options(cx);
    let handle = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| RootView::new(window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })?;
    Ok(handle)
}

/// The main window's [`RootView`].
pub fn root_view(window: WindowHandle<Root>, cx: &App) -> Option<gpui::Entity<RootView>> {
    window
        .read(cx)
        .ok()
        .and_then(|root| root.view().clone().downcast::<RootView>().ok())
}

/// The dev hooks that measure the terminal.
mod dev {
    use std::time::Duration;

    use gpui::{App, Entity, WindowHandle};
    use gpui_component::Root;

    use crate::terminal::TerminalView;

    /// The focused pane's terminal in the main window.
    fn focused_terminal(window: WindowHandle<Root>, cx: &App) -> Option<Entity<TerminalView>> {
        let root = super::root_view(window, cx)?;
        let ws = root.read(cx).workspace().read(cx);
        let store = crate::app_state::AppState::try_store(cx)?;
        let (host, pane) = store.read(cx).focused_pane()?;
        Some(ws.pane_view(&host, pane)?.read(cx).terminal().clone())
    }

    /// `CIVET_DEV_STATS=1`: every 5 s, log the focused pane's frame /
    /// latency numbers (and reset them).
    pub fn log_stats(window: WindowHandle<Root>, cx: &mut App) {
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                cx.update(|cx| {
                    let Some(terminal) = focused_terminal(window, cx) else {
                        return;
                    };
                    let t = terminal.read(cx);
                    let [prepaint, input, record, applied] = t.stats.summary();
                    tracing::info!(
                        "stats: prepaint p50 {} µs p95 {} µs max {} µs (n {}); \
                         input→frame p50 {} µs p95 {} µs max {} µs (n {}); \
                         record→frame p50 {} µs p95 {} µs max {} µs (n {}); \
                         input→echo applied p50 {} µs p95 {} µs max {} µs (n {})",
                        prepaint.0,
                        prepaint.1,
                        prepaint.2,
                        prepaint.3,
                        input.0,
                        input.1,
                        input.2,
                        input.3,
                        record.0,
                        record.1,
                        record.2,
                        record.3,
                        applied.0,
                        applied.1,
                        applied.2,
                        applied.3,
                    );
                    t.stats.reset();
                });
            }
        })
        .detach();
    }

    /// `CIVET_DEV_BENCH=out.md`: once a pane is focused (run it with a
    /// selected worktree that has a terminal tab, e.g. the dev fixtures),
    /// the renderer benchmark feeds that pane's terminal.
    #[cfg(feature = "screenshot")]
    pub fn bench(window: WindowHandle<Root>, out: std::path::PathBuf, cx: &mut App) {
        cx.spawn(async move |cx| {
            for _ in 0..600 {
                let found = cx.update(|cx| focused_terminal(window, cx));
                if let Some(terminal) = found {
                    cx.update(|cx| crate::bench::run(terminal, window.into(), out, cx));
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
            tracing::error!("CIVET_DEV_BENCH: no focused pane after 60 s");
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}

#[cfg(feature = "screenshot")]
mod screenshot {
    use std::path::PathBuf;
    use std::time::Duration;

    use gpui::{App, AppContext as _, WindowHandle};
    use gpui_component::Root;

    /// Waits (`CIVET_SCREENSHOT_DELAY_MS`, default 1500), writes the
    /// window's frame to `path`, quits.
    pub fn capture_and_quit(window: WindowHandle<Root>, path: PathBuf, cx: &mut App) {
        let delay = std::env::var("CIVET_SCREENSHOT_DELAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1500);
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let result = cx.update_window(window.into(), |_, window, cx| {
                kit::dev::save_frame(window, cx, &path)
            });
            match result {
                Ok(Ok(())) => tracing::info!("screenshot written to {}", path.display()),
                Ok(Err(err)) => tracing::error!("screenshot: {err:#}"),
                Err(err) => tracing::error!("window gone: {err:#}"),
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// `CIVET_DEV_ABOUT_SHOT=path`: opens the About window and, a second
    /// later, writes its frame to `path` (the app keeps running).
    pub fn about(path: PathBuf, cx: &mut App) {
        crate::views::about::open(cx);
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1000))
                .await;
            let Some(window) = cx.update(|cx| crate::views::about::window(cx)) else {
                return tracing::error!("about shot: no About window");
            };
            let result = cx.update_window(window.into(), |_, window, cx| {
                kit::dev::save_frame(window, cx, &path)
            });
            match result {
                Ok(Ok(())) => tracing::info!("about shot written to {}", path.display()),
                Ok(Err(err)) => tracing::error!("about shot: {err:#}"),
                Err(err) => tracing::error!("about window gone: {err:#}"),
            }
        })
        .detach();
    }
}
