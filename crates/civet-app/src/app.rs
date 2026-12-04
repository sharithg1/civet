//! Application setup: logging, the client core's runtime, platform hooks,
//! the main window, and the dev hooks (background mode, command-file input,
//! screenshot).

use std::sync::Arc;

use futures::StreamExt as _;
use gpui::{
    ActivationPolicy, App, AppContext as _, Bounds, Menu, MenuItem, TitlebarOptions, Window,
    WindowBounds, WindowHandle, WindowOptions, point, px, size,
};
use gpui_component::Root;

use crate::actions::Quit;
use crate::assets::Assets;
use crate::client::{self, Client};
use crate::spike::SpikeView;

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

/// Log to stderr and to `<state_dir>/logs/civet-app.log`. `CIVET_LOG`
/// filters both (default `info`).
fn init_logging(state_dir: &std::path::Path) {
    use tracing_subscriber::prelude::*;

    let filter = tracing_subscriber::EnvFilter::try_from_env("CIVET_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let file = civet_client::logfile::CappedLog::open_named(
        state_dir,
        "civet-app.log",
        civet_client::logfile::MAX_LOG_BYTES,
    )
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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("civet-rt")
        .build()
        .expect("tokio runtime");
    let handle = rt.handle().clone();

    gpui_platform::application()
        .with_assets(Assets::default())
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
            ));
            let (client, events) = Client::new(handle.clone(), connector, Default::default());
            watch_platform(&client, cx);
            let window = match open_main_window(client.clone(), cx) {
                Ok(w) => w,
                Err(err) => {
                    tracing::error!("failed to open the main window: {err:#}");
                    cx.quit();
                    return;
                }
            };
            spawn_event_loop(window, events, cx);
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
                let terminal = window
                    .read(cx)
                    .ok()
                    .and_then(|root| root.view().clone().downcast::<SpikeView>().ok())
                    .map(|spike| spike.read(cx).terminal().clone());
                if let Some(terminal) = terminal {
                    crate::bench::run(terminal, window.into(), out.into(), cx);
                }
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
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.set_menus(vec![
        Menu::new(APP_NAME).items([MenuItem::action("Quit Civet", Quit)]),
    ]);
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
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
    window: WindowHandle<Root>,
    mut events: futures::channel::mpsc::UnboundedReceiver<client::UiEvent>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            cx.update(|cx| crate::spike::on_ui_event(window, event, cx));
        }
    })
    .detach();
}

/// Window options for the main window: 1280×820, min 720×480, transparent
/// title bar with the traffic lights at Tauri's place; the app draws the
/// title row and moves the window from it (`kit::chrome::WindowDrag`).
pub fn main_window_options(cx: &App) -> WindowOptions {
    let (w, h) = WINDOW_SIZE;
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

/// Opens the main window: gpui-component's [`Root`] around the Phase 0
/// spike view.
pub fn open_main_window(client: Client, cx: &mut App) -> anyhow::Result<WindowHandle<Root>> {
    let options = main_window_options(cx);
    let handle = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| SpikeView::new(client, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    })?;
    Ok(handle)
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
}
