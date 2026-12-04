//! `CIVET_DEV_UPDATE` (feature `dev-hooks`): drive the updater without the
//! UI.
//!
//! - `CIVET_DEV_UPDATE=1`: the update rehearsal driver
//!   (`scripts/rehearse-update.sh`, `scripts/rehearse-bridge.sh`). At launch
//!   the [`Updates`] model checks its endpoint (point
//!   `CIVET_UPDATE_ENDPOINT` at a local server); when a newer version is
//!   offered it downloads and verifies it, then runs "Restart to update"
//!   itself ([`Updates::restart_to_update`]: the install over the running
//!   bundle, the relaunch, the quit), the path of the status bar pill without
//!   the click. With nothing newer (or on any error) it logs and quits.
//!   `CIVET_DEV_UPDATE_LOG=/abs/file` appends one line per step there.
//!
//!   The relaunch differs from a release build's on purpose: instead of
//!   kit's helper (`open -n`, which goes through LaunchServices and may
//!   activate the app), a hidden helper waits for this process to exit and
//!   starts the swapped bundle's executable directly, with this process's
//!   environment (so `CIVET_DEV_BACKGROUND`, `CIVET_STATE_DIR`, … carry over
//!   and the new instance stays off the screen).
//! - `CIVET_DEV_UPDATE=ready[:<version>]`: a pretend download, so the
//!   status bar pill and the About window show "ready" (screenshots).
//!   Nothing is fetched or installed.
//!
//! [`Updates`]: crate::models::updates::Updates
//! [`Updates::restart_to_update`]: crate::models::updates::Updates::restart_to_update

use std::cell::Cell;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Entity};
use kit::updater::{UpdatePhase, VerifiedUpdate};

use super::CIVET;
use crate::models::updates::Updates;

/// The variable that turns the driver on.
pub const DEV_UPDATE_ENV: &str = "CIVET_DEV_UPDATE";
/// Where the driver appends its log lines.
pub const DEV_UPDATE_LOG_ENV: &str = "CIVET_DEV_UPDATE_LOG";

/// What `CIVET_DEV_UPDATE` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Unset, empty or `0`.
    Off,
    /// Check, download, install, relaunch, quit.
    Rehearse,
    /// Pretend this version (default: the next patch version) is ready.
    Ready(String),
}

/// Parses `CIVET_DEV_UPDATE` (`current`: this build's version).
pub fn mode(value: Option<&str>, current: &str) -> Mode {
    match value.map(str::trim) {
        None | Some("") | Some("0") => Mode::Off,
        Some("ready") => Mode::Ready(next_patch(current)),
        Some(v) => match v.strip_prefix("ready:") {
            Some(version) if !version.trim().is_empty() => Mode::Ready(version.trim().to_owned()),
            Some(_) => Mode::Ready(next_patch(current)),
            None => Mode::Rehearse,
        },
    }
}

/// `0.8.2` → `0.8.3` (pre-release and build parts dropped).
fn next_patch(version: &str) -> String {
    match kit::updater::Version::parse(version) {
        Ok(v) => format!("{}.{}.{}", v.major, v.minor, v.patch + 1),
        Err(_) => "9.9.9".into(),
    }
}

fn log_line(msg: &str) {
    tracing::info!(target: "civet_app::updater", "{msg}");
    if let Some(path) = std::env::var_os(DEV_UPDATE_LOG_ENV) {
        let line = format!(
            "[pid {} v{}] {msg}\n",
            std::process::id(),
            super::current_version()
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Waits for `pid` to exit (at most 60 s), then runs `exe`.
const RELAUNCH_SCRIPT: &str = r#"pid=$1; exe=$2
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 600 ]; do sleep 0.1; i=$((i+1)); done
exec "$exe""#;

/// Starts `app`'s executable (this process's file name inside
/// `Contents/MacOS`) once this process has exited, without LaunchServices.
fn relaunch_hidden(app: &Path) -> std::io::Result<()> {
    let current = std::env::current_exe()?;
    let name = current
        .file_name()
        .ok_or_else(|| std::io::Error::other("no executable name"))?;
    let exe = app.join("Contents/MacOS").join(name);
    Command::new("/bin/sh")
        .arg("-c")
        .arg(RELAUNCH_SCRIPT)
        .arg("civet-relaunch")
        .arg(std::process::id().to_string())
        .arg(&exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

/// The rehearsal's install step: the real install, logged, then the hidden
/// relaunch.
fn install_logged(verified: &VerifiedUpdate) -> Result<(), String> {
    log_line(&format!(
        "installing the verified {} ({} bytes)",
        verified.version(),
        verified.bytes().len()
    ));
    let fail = |e: String| {
        log_line(&format!("install failed: {e}"));
        e
    };
    let app = CIVET.current_bundle().map_err(|e| fail(e.to_string()))?;
    CIVET
        .install(verified, &app)
        .map_err(|e| fail(e.to_string()))?;
    log_line(&format!(
        "installed {} at {}",
        verified.version(),
        app.display()
    ));
    relaunch_hidden(&app).map_err(|e| fail(format!("relaunch failed: {e}")))?;
    log_line("relaunch scheduled; quitting");
    Ok(())
}

/// Starts what `CIVET_DEV_UPDATE` asks for (called by
/// [`super::init`]).
pub fn apply(updates: &Entity<Updates>, cx: &mut App) {
    match mode(
        std::env::var(DEV_UPDATE_ENV).ok().as_deref(),
        super::current_version(),
    ) {
        Mode::Off => {}
        Mode::Ready(version) => pretend_ready(updates, version, cx),
        Mode::Rehearse => rehearse(updates, cx),
    }
}

/// A feed-less "ready" for screenshots of the pill and the About window.
fn pretend_ready(updates: &Entity<Updates>, version: String, cx: &mut App) {
    tracing::info!(%version, "CIVET_DEV_UPDATE=ready: pretending an update is downloaded");
    updates.update(cx, |u, cx| u.pretend_ready(&version, cx));
}

fn rehearse(updates: &Entity<Updates>, cx: &mut App) {
    log_line(&format!(
        "running {} from {}; state dir {}; key {}; checking {}",
        super::current_version(),
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        crate::client::state_dir().display(),
        if super::pubkey_is_production() {
            "production"
        } else {
            "OVERRIDDEN (CIVET_UPDATER_PUBKEY)"
        },
        updates.read(cx).endpoint().unwrap_or("nothing"),
    ));
    updates.update(cx, |u, _| u.set_installer(Some(Arc::new(install_logged))));
    let downloading = Rc::new(Cell::new(false));
    let restarted = Rc::new(Cell::new(false));
    cx.observe(updates, move |updates, cx| {
        let u = updates.read(cx);
        let Some(status) = u.status().cloned() else {
            return;
        };
        let version = status.version.clone().unwrap_or_default();
        match status.phase {
            UpdatePhase::Checking => {}
            UpdatePhase::Downloading => {
                if !downloading.replace(true) {
                    log_line(&format!("update {version} available; downloading"));
                }
            }
            UpdatePhase::Ready if !restarted.get() => {
                restarted.set(true);
                log_line(&format!(
                    "update {version} downloaded and verified; restarting to update"
                ));
                updates.update(cx, |u, cx| u.restart_to_update(cx));
            }
            UpdatePhase::Ready => {
                if !u.installing() {
                    // The install failed (logged by install_logged).
                    cx.quit();
                }
            }
            UpdatePhase::UpToDate => {
                log_line("up to date");
                cx.quit();
            }
            UpdatePhase::Error => {
                let message = status.message.unwrap_or_default();
                if downloading.get() {
                    log_line(&format!("download rejected: {message}"));
                } else {
                    log_line(&format!("check failed: {message}"));
                }
                cx.quit();
            }
        }
    })
    .detach();
    updates.update(cx, |u, cx| u.check(true, cx));
}
