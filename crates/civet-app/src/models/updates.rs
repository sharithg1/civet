//! [`Updates`]: update checks, the download and "Restart to update" (the
//! Tauri app's `src/updater.rs` and `ui/src/updates.ts`) on
//! [`kit::updater`] (the [`Updater`] state machine and the I/O), with
//! Civet's settings from [`crate::updater`].
//!
//! - **Check** ([`Updates::check`]): GET `latest.json` and pick this Mac's
//!   download ([`UpdaterConfig::check`]); a newer release is then
//!   **downloaded** and **verified** against the embedded public key
//!   ([`UpdaterConfig::download`], progress in [`Updates::download_progress`]).
//!   Only a verified download becomes "ready": the About window and the
//!   status bar pill offer "Restart to update".
//! - **Restart** ([`Updates::restart_to_update`]): swaps the `.app` bundle
//!   ([`UpdaterConfig::install`]), starts the relaunch helper
//!   ([`UpdaterConfig::schedule_relaunch`]) and quits (the app's quit hook
//!   detaches from the daemons; their panes keep running and reattach). A
//!   failed install is kept in [`Updates::install_error`], emitted as
//!   [`UpdatesEvent::InstallFailed`] ("Could not install the update" toast)
//!   and can be retried: the download is kept.
//!
//! **Where it looks** ([`endpoint_for`]): `CIVET_UPDATE_ENDPOINT` if set,
//! else the release feed ([`UPDATE_ENDPOINT`]) in release builds. Debug
//! builds without `CIVET_UPDATE_ENDPOINT` never touch the network: a check
//! reports [`NOT_AVAILABLE`]. Periodic checks
//! ([`Updates::start_periodic_checks`]) run in release builds only, unless
//! `CIVET_NO_UPDATE_CHECK` is set.
//!
//! **What views read** (all on `Entity<Updates>`, observe it to re-render):
//! [`status`](Updates::status) (the last [`UpdateEvent`], `None` before any
//! check), [`ready_version`](Updates::ready_version),
//! [`is_busy`](Updates::is_busy), [`installing`](Updates::installing),
//! [`install_error`](Updates::install_error) and
//! [`download_progress`](Updates::download_progress); the texts are in
//! [`crate::updater`] ([`about_status_line`](crate::updater::about_status_line),
//! [`update_pill_label`](crate::updater::update_pill_label), …).
//!
//! [`Updater`]: kit::updater::Updater
//! [`UpdaterConfig::check`]: kit::updater::UpdaterConfig::check
//! [`UpdaterConfig::download`]: kit::updater::UpdaterConfig::download
//! [`UpdaterConfig::install`]: kit::updater::UpdaterConfig::install
//! [`UpdaterConfig::schedule_relaunch`]: kit::updater::UpdaterConfig::schedule_relaunch

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{AppContext as _, Context, EventEmitter, Task};
use kit::updater::{
    AvailableUpdate, CheckStart, UpdateEvent, UpdatePhase, Updater, VerifiedUpdate, current_arch,
};

use crate::updater::{self, CIVET, UPDATE_ENDPOINT};

pub use crate::updater::ENDPOINT_ENV;

/// What a check reports in a debug build without [`ENDPOINT_ENV`].
pub const NOT_AVAILABLE: &str =
    "update checks are off in development builds (set CIVET_UPDATE_ENDPOINT)";

/// Installs a verified update over the running bundle and starts the
/// relaunch helper (blocking; runs on a background thread). The app quits
/// once it returns `Ok`. Default: [`install_and_schedule_relaunch`].
pub type Installer = Arc<dyn Fn(&VerifiedUpdate) -> Result<(), String> + Send + Sync>;

/// A pretend download (tests, `CIVET_DEV_UPDATE=ready`): "ready" without
/// anything to install.
#[cfg(any(test, feature = "dev-hooks"))]
pub type Downloader =
    std::rc::Rc<dyn Fn(&AvailableUpdate, &mut gpui::App) -> Task<Result<(), String>>>;

/// What [`Updates`] emits besides `cx.notify()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatesEvent {
    /// "Restart to update" failed: show an error toast titled
    /// [`INSTALL_FAILED_TITLE`](crate::updater::INSTALL_FAILED_TITLE) with
    /// this message (the status bar pill's `reportError`).
    InstallFailed(String),
}

/// The feed to check: `env` (`CIVET_UPDATE_ENDPOINT`) when set and not
/// blank; else the release feed in release builds and nothing in debug
/// builds.
pub fn endpoint_for(debug_build: bool, env: Option<String>) -> Option<String> {
    env.map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| (!debug_build).then(|| UPDATE_ENDPOINT.to_owned()))
}

/// This build's feed ([`endpoint_for`] with this process's environment).
pub fn default_endpoint() -> Option<String> {
    endpoint_for(cfg!(debug_assertions), std::env::var(ENDPOINT_ENV).ok())
}

/// The real install: [`CIVET`]'s
/// [`install`](kit::updater::UpdaterConfig::install) over its
/// [`current_bundle`](kit::updater::UpdaterConfig::current_bundle), then
/// [`schedule_relaunch`](kit::updater::UpdaterConfig::schedule_relaunch).
/// Errors read like the Tauri app's (`install failed: …`).
pub fn install_and_schedule_relaunch(update: &VerifiedUpdate) -> Result<(), String> {
    let app = CIVET
        .current_bundle()
        .map_err(|e| format!("install failed: {e}"))?;
    CIVET
        .install(update, &app)
        .map_err(|e| format!("install failed: {e}"))?;
    CIVET
        .schedule_relaunch(&app)
        .map_err(|e| format!("the update is installed, but Civet could not relaunch: {e}"))
}

/// The updater entity. Create it with [`crate::updater::init`].
pub struct Updates {
    updater: Updater,
    version: String,
    endpoint: Option<String>,
    arch: String,
    pubkey: String,
    /// Bytes received and the expected total, while downloading.
    progress: Option<(u64, Option<u64>)>,
    /// The verified download "Restart to update" installs.
    verified: Option<Arc<VerifiedUpdate>>,
    installer: Installer,
    /// "Restart to update" is installing / quitting.
    installing: bool,
    /// Why the last "Restart to update" failed.
    install_error: Option<String>,
    #[cfg(any(test, feature = "dev-hooks"))]
    downloader: Option<Downloader>,
    check: Option<Task<()>>,
    restart: Option<Task<()>>,
    periodic: Option<Task<()>>,
}

impl EventEmitter<UpdatesEvent> for Updates {}

impl std::fmt::Debug for Updates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updates")
            .field("status", &self.status())
            .field("endpoint", &self.endpoint)
            .field("progress", &self.progress)
            .field("installing", &self.installing)
            .field("install_error", &self.install_error)
            .finish_non_exhaustive()
    }
}

impl Default for Updates {
    fn default() -> Self {
        Self::new()
    }
}

impl Updates {
    /// This build's updater ([`default_endpoint`], the embedded key).
    pub fn new() -> Self {
        Self::with(updater::current_version(), default_endpoint())
    }

    /// An updater for `version` checking `endpoint` (tests).
    pub fn with(version: &str, endpoint: Option<String>) -> Self {
        Self {
            updater: Updater::new(version),
            version: version.to_owned(),
            endpoint,
            arch: current_arch().to_owned(),
            pubkey: updater::embedded_pubkey().to_owned(),
            progress: None,
            verified: None,
            installer: Arc::new(install_and_schedule_relaunch),
            installing: false,
            install_error: None,
            #[cfg(any(test, feature = "dev-hooks"))]
            downloader: None,
            check: None,
            restart: None,
            periodic: None,
        }
    }

    /// The last update event (`update_status` / `useUpdateStatus`), if a
    /// check ran.
    pub fn status(&self) -> Option<&UpdateEvent> {
        self.updater.last()
    }

    /// The downloaded version waiting for "Restart to update" (the pill
    /// shows while this is `Some`).
    pub fn ready_version(&self) -> Option<&str> {
        self.updater.ready()
    }

    /// A check or download is running ("Check for Updates…" is disabled and
    /// spins meanwhile).
    pub fn is_busy(&self) -> bool {
        kit::updater::is_busy(self.status())
    }

    /// Bytes received and the expected total (when the server sent one)
    /// while an update downloads.
    pub fn download_progress(&self) -> Option<(u64, Option<u64>)> {
        self.progress
    }

    /// "Restart to update" is under way: the pill says "Restarting…", the
    /// About window's button is disabled and spins.
    pub fn installing(&self) -> bool {
        self.installing
    }

    /// Why the last "Restart to update" failed (the About window's line).
    pub fn install_error(&self) -> Option<&str> {
        self.install_error.as_deref()
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    pub fn set_endpoint(&mut self, endpoint: Option<String>) {
        self.endpoint = endpoint;
    }

    /// The architecture whose download is picked (default: this Mac's).
    pub fn set_arch(&mut self, arch: impl Into<String>) {
        self.arch = arch.into();
    }

    /// The minisign public key downloads must be signed with (default:
    /// [`updater::embedded_pubkey`]; tests use a throwaway key).
    pub fn set_pubkey(&mut self, pubkey: impl Into<String>) {
        self.pubkey = pubkey.into();
    }

    /// Replaces the install step (tests, the dev rehearsal).
    pub fn set_installer(&mut self, installer: Option<Installer>) {
        self.installer = installer.unwrap_or_else(|| Arc::new(install_and_schedule_relaunch));
    }

    /// Plugs in a pretend download (tests, `CIVET_DEV_UPDATE=ready`).
    #[cfg(any(test, feature = "dev-hooks"))]
    pub fn set_downloader(&mut self, downloader: Option<Downloader>) {
        self.downloader = downloader;
    }

    /// Puts the model in phase `ready` for `version` without fetching
    /// anything (`CIVET_DEV_UPDATE=ready`, view tests): the pill and the
    /// About window show it; "Restart to update" then fails with "no update
    /// has been downloaded".
    #[cfg(any(test, feature = "dev-hooks"))]
    pub fn pretend_ready(&mut self, version: &str, cx: &mut Context<Self>) {
        if !matches!(self.updater.begin_check(false), CheckStart::Check(_)) {
            return;
        }
        let update = AvailableUpdate {
            version: version.to_owned(),
            url: String::new(),
            signature: String::new(),
            target: String::new(),
            notes: None,
            pub_date: None,
        };
        self.updater.checked(Ok(Some(&update)));
        self.updater.downloaded(version, Ok(()));
        self.verified = None;
        cx.notify();
    }

    /// Checks for a newer release and downloads it (`check_and_download`;
    /// `manual`: from the menu or the About window). A check or download
    /// already running is left to finish; an update already downloaded is
    /// reported again.
    pub fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        match self.updater.begin_check(manual) {
            CheckStart::Busy => return,
            CheckStart::Ready(_) => {
                cx.notify();
                return;
            }
            CheckStart::Check(_) => cx.notify(),
        }
        let Some(endpoint) = self.endpoint.clone() else {
            self.updater.checked(Err(NOT_AVAILABLE.into()));
            cx.notify();
            return;
        };
        let (version, arch) = (self.version.clone(), self.arch.clone());
        let fetch = cx.background_spawn(async move { CIVET.check(&endpoint, &version, &arch) });
        self.check = Some(cx.spawn(async move |this, cx| {
            let result = fetch.await;
            this.update(cx, |this, cx| this.checked(result, cx)).ok();
        }));
    }

    /// The check's outcome: up to date, an error, or a download to start.
    fn checked(
        &mut self,
        result: Result<Option<AvailableUpdate>, kit::updater::Error>,
        cx: &mut Context<Self>,
    ) {
        self.check = None;
        let update = match result {
            Ok(Some(update)) => update,
            Ok(None) => {
                self.updater.checked(Ok(None));
                cx.notify();
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, "update check failed");
                self.updater.checked(Err(e.to_string()));
                cx.notify();
                return;
            }
        };
        tracing::info!(version = %update.version, url = %update.url, "update available; downloading");
        self.updater.checked(Ok(Some(&update)));
        self.progress = Some((0, None));
        cx.notify();
        let version = update.version.clone();
        #[cfg(any(test, feature = "dev-hooks"))]
        if let Some(download) = self.downloader.clone() {
            let download = download(&update, cx);
            self.check = Some(cx.spawn(async move |this, cx| {
                let result = download.await;
                this.update(cx, |this, cx| {
                    this.downloaded(&version, result.map(|()| None), cx)
                })
                .ok();
            }));
            return;
        }
        let (progress_tx, mut progress_rx) = futures::channel::mpsc::unbounded();
        let pubkey = self.pubkey.clone();
        let download = cx.background_spawn(async move {
            CIVET.download(&update, &pubkey, |received, total| {
                let _ = progress_tx.unbounded_send((received, total));
            })
        });
        self.check = Some(cx.spawn(async move |this, cx| {
            while let Some(progress) = progress_rx.next().await {
                let alive = this.update(cx, |this, cx| this.set_progress(progress, cx));
                if alive.is_err() {
                    return;
                }
            }
            let result = download
                .await
                .map(|verified| Some(Arc::new(verified)))
                .map_err(|e| e.to_string());
            this.update(cx, |this, cx| this.downloaded(&version, result, cx))
                .ok();
        }));
    }

    fn set_progress(&mut self, progress: (u64, Option<u64>), cx: &mut Context<Self>) {
        let percent = |p: Option<(u64, Option<u64>)>| {
            p.and_then(|(got, total)| total.filter(|t| *t > 0).map(|t| got * 100 / t))
        };
        let changed = percent(self.progress) != percent(Some(progress));
        self.progress = Some(progress);
        if changed {
            cx.notify();
        }
    }

    /// The download's outcome: verified (`Some`; `None`: a pretend
    /// download), or why not (a bad signature, a network error…).
    fn downloaded(
        &mut self,
        version: &str,
        result: Result<Option<Arc<VerifiedUpdate>>, String>,
        cx: &mut Context<Self>,
    ) {
        self.check = None;
        self.progress = None;
        match result {
            Ok(verified) => {
                tracing::info!(%version, "update downloaded and verified");
                self.verified = verified;
                self.updater.downloaded(version, Ok(()));
            }
            Err(message) => {
                tracing::warn!(%version, error = %message, "update download failed");
                self.updater.downloaded(version, Err(message));
            }
        }
        cx.notify();
    }

    /// Release builds: a first check after [`updater::FIRST_CHECK_MS`], then
    /// every [`updater::CHECK_EVERY_MS`] (`spawn_periodic_checks`). Nothing
    /// in debug builds or with `CIVET_NO_UPDATE_CHECK` set.
    pub fn start_periodic_checks(&mut self, cx: &mut Context<Self>) {
        let enabled = updater::periodic_checks_enabled(
            cfg!(debug_assertions),
            std::env::var_os(updater::NO_UPDATE_CHECK_ENV).is_some(),
        );
        if !enabled || self.endpoint.is_none() || self.periodic.is_some() {
            return;
        }
        self.periodic = Some(cx.spawn(async move |this, cx| {
            let mut wait = Duration::from_millis(updater::FIRST_CHECK_MS);
            loop {
                cx.background_executor().timer(wait).await;
                if this.update(cx, |this, cx| this.check(false, cx)).is_err() {
                    return;
                }
                wait = Duration::from_millis(updater::CHECK_EVERY_MS);
            }
        }));
    }

    /// "Restart to update" (the status bar pill or the About window's
    /// "Restart to Update"): installs the download over the running bundle,
    /// starts the relaunch helper and quits. A failed install sets
    /// [`install_error`](Self::install_error), emits
    /// [`UpdatesEvent::InstallFailed`] and keeps the download for another
    /// try. Does nothing without a ready update or while installing.
    pub fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        if self.installing || self.ready_version().is_none() {
            return;
        }
        self.installing = true;
        self.install_error = None;
        cx.notify();
        let verified = self.verified.clone();
        let installer = self.installer.clone();
        let version = self.ready_version().map(str::to_owned);
        self.restart = Some(cx.spawn(async move |this, cx| {
            let result = match verified {
                Some(verified) => {
                    tracing::info!(version = verified.version(), "installing update");
                    cx.background_spawn(async move { installer(&verified) })
                        .await
                }
                None => Err("no update has been downloaded".to_owned()),
            };
            match result {
                Ok(()) => {
                    tracing::info!(?version, "update installed; quitting to relaunch");
                    cx.update(|cx| cx.quit());
                }
                Err(message) => {
                    tracing::warn!(error = %message, "update install failed");
                    this.update(cx, |this, cx| this.install_failed(message, cx))
                        .ok();
                }
            }
        }));
    }

    fn install_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.installing = false;
        self.restart = None;
        self.install_error = Some(message.clone());
        cx.emit(UpdatesEvent::InstallFailed(message));
        cx.notify();
    }
}

/// An update is downloaded and verified: the pill shows, the About
/// window's button says "Restart to Update".
pub fn is_ready(status: Option<&UpdateEvent>) -> bool {
    status.is_some_and(|s| s.phase == UpdatePhase::Ready)
}

#[cfg(test)]
mod tests;
