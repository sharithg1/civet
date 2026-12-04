//! Civet's side of the in-app updater (the Tauri app's `src/updater.rs` and
//! `ui/src/updates.ts`). [`kit::updater`] does the work: the `latest.json`
//! feed, the minisign check, the `.app` swap and the check → download →
//! ready state machine. This module holds what is Civet's:
//!
//! - the feed ([`UPDATE_ENDPOINT`], `CIVET_UPDATE_ENDPOINT` replaces it), the
//!   key updates must be signed with ([`embedded_pubkey`], the Tauri app's
//!   `plugins.updater.pubkey`), Civet's name in messages and the User-Agent
//!   ([`CIVET`]), the check schedule ([`FIRST_CHECK_MS`], [`CHECK_EVERY_MS`]);
//! - the texts of the About window and the status bar pill
//!   ([`about_status_line`], [`update_pill_label`], …) and the version info
//!   ([`AppInfo`], [`version_info_text`]);
//! - [`init`]: creates the [`Updates`] model, keeps it in a global
//!   ([`updates`]) and starts the periodic checks;
//! - the update rehearsal hook ([`dev`], feature `dev-hooks`).
//!
//! The GPUI model (check, download, "Restart to update") is
//! [`crate::models::updates`].

#[cfg(feature = "dev-hooks")]
pub mod dev;

#[cfg(test)]
mod tests;

use gpui::{App, AppContext as _, Entity, Global};
use kit::updater::{UpdateEvent, UpdatePhase, UpdaterConfig, arch_label, release_date_label};

pub use crate::models::updates::Updates;

/// Civet for [`kit::updater`]: "Civet can't replace …",
/// `Civet/<version> (updater)`, and every `CIVET_*` variable is passed on to
/// the relaunched app (so a dev run's `CIVET_STATE_DIR` survives the restart).
pub const CIVET: UpdaterConfig = UpdaterConfig {
    name: "Civet",
    user_agent: concat!("Civet/", env!("CARGO_PKG_VERSION"), " (updater)"),
    env_prefix: "CIVET_",
};

/// The feed: `latest.json` of the newest published, non-prerelease GitHub
/// release (`plugins.updater.endpoints` in the Tauri app's tauri.conf.json).
pub const UPDATE_ENDPOINT: &str =
    "https://github.com/sharithg1/civet/releases/latest/download/latest.json";

/// Set to another `latest.json` URL to check there instead (local
/// rehearsals, staging feeds). Downloads are still verified against the
/// embedded key, and plain `http` is accepted only for loopback hosts.
pub const ENDPOINT_ENV: &str = "CIVET_UPDATE_ENDPOINT";

/// First automatic check after launch (the Tauri app's `FIRST_CHECK`).
pub const FIRST_CHECK_MS: u64 = 20_000;
/// Between automatic checks (`CHECK_EVERY`, 6 hours).
pub const CHECK_EVERY_MS: u64 = 6 * 60 * 60 * 1000;
/// Set (to anything) to turn the periodic checks off, as in the Tauri app.
pub const NO_UPDATE_CHECK_ENV: &str = "CIVET_NO_UPDATE_CHECK";

/// Periodic checks run in release builds unless [`NO_UPDATE_CHECK_ENV`] is
/// set. Manual checks ("Check for Updates…") always run.
pub fn periodic_checks_enabled(debug_build: bool, no_update_check_env: bool) -> bool {
    !debug_build && !no_update_check_env
}

/// The running app's version (the workspace version).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

// ── The key ───────────────────────────────────────────────────────────────

/// The Tauri app's updater public key (`plugins.updater.pubkey` in
/// `crates/civet-desktop/tauri.conf.json`, minisign key id
/// 44AE40B86E006ADB). Installed apps, Tauri and GPUI alike, accept only
/// updates signed with its private key (`TAURI_SIGNING_PRIVATE_KEY`).
pub const PRODUCTION_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDQ0QUU0MEI4NkUwMDZBREIKUldUYmFnQnV1RUN1Uk9DZThNT09WbUNmc0JmbFhmSmpmOGt2VnZnM2Roa1VkMTJPR2hPdElNZWsK";

/// The key this build trusts: [`PRODUCTION_PUBKEY`], unless the build was
/// made with `CIVET_UPDATER_PUBKEY=<base64 public key>` in the environment
/// (local update rehearsals with a throwaway key only; `scripts/bundle.sh`
/// says so loudly and the release workflow refuses it).
pub fn embedded_pubkey() -> &'static str {
    match option_env!("CIVET_UPDATER_PUBKEY") {
        Some(key) if !key.trim().is_empty() => key,
        _ => PRODUCTION_PUBKEY,
    }
}

/// This build trusts the production key.
pub fn pubkey_is_production() -> bool {
    embedded_pubkey() == PRODUCTION_PUBKEY
}

// ── The model, app-wide ───────────────────────────────────────────────────

struct GlobalUpdates(Entity<Updates>);

impl Global for GlobalUpdates {}

/// Creates the [`Updates`] model (this build's feed and key), keeps it as a
/// global for [`updates`], and starts the periodic checks (release builds,
/// unless `CIVET_NO_UPDATE_CHECK` is set). With feature `dev-hooks`,
/// `CIVET_DEV_UPDATE` starts the rehearsal driver ([`dev::apply`]). Call
/// once at launch; later calls return the same model.
pub fn init(cx: &mut App) -> Entity<Updates> {
    if let Some(existing) = updates(cx) {
        return existing;
    }
    let entity = cx.new(|_| Updates::new());
    cx.set_global(GlobalUpdates(entity.clone()));
    entity.update(cx, |u, cx| u.start_periodic_checks(cx));
    #[cfg(feature = "dev-hooks")]
    dev::apply(&entity, cx);
    entity
}

/// The model [`init`] created.
pub fn updates(cx: &App) -> Option<Entity<Updates>> {
    cx.try_global::<GlobalUpdates>().map(|g| g.0.clone())
}

/// "Check for Updates…" (menu, About window): a manual check, whose result
/// the About window shows.
pub fn check_now(cx: &mut App) {
    if let Some(updates) = updates(cx) {
        updates.update(cx, |u, cx| u.check(true, cx));
    }
}

// ── Texts ─────────────────────────────────────────────────────────────────

/// The title of the error toast when "Restart to update" fails
/// (StatusBar.tsx `reportError`), and the About window's prefix.
pub const INSTALL_FAILED_TITLE: &str = "Could not install the update";

/// The status bar pill (shown only in phase `ready`): StatusBar.tsx.
pub fn update_pill_label(version: &str, installing: bool) -> String {
    if installing {
        "Restarting…".into()
    } else {
        format!("Restart to update to {version}")
    }
}

/// The pill's tooltip.
pub fn update_pill_title(version: &str) -> String {
    format!(
        "Civet {version} is downloaded. Restart to install it; sessions keep running and reattach."
    )
}

/// The About window's status line under its buttons (AboutWindow.tsx
/// `line`): a failed install first, then the update phase.
pub fn about_status_line(
    status: Option<&UpdateEvent>,
    install_error: Option<&str>,
) -> Option<String> {
    if let Some(err) = install_error {
        return Some(format!("{INSTALL_FAILED_TITLE}: {err}"));
    }
    let s = status?;
    let v = s.version.as_deref().unwrap_or("");
    Some(match s.phase {
        UpdatePhase::Checking => "Checking for updates…".into(),
        UpdatePhase::Downloading => format!("Downloading Civet {v}…"),
        UpdatePhase::Ready => format!("Civet {v} is ready to install."),
        UpdatePhase::UpToDate => "Civet is up to date.".into(),
        UpdatePhase::Error => format!(
            "Update check failed: {}",
            s.message.as_deref().unwrap_or("")
        ),
    })
}

/// The About window's main button: "Restart to Update" once an update is
/// ready, else "Check for Updates…" (disabled while busy).
pub fn about_button_label(status: Option<&UpdateEvent>) -> &'static str {
    if status.is_some_and(|s| s.phase == UpdatePhase::Ready) {
        "Restart to Update"
    } else {
        "Check for Updates…"
    }
}

// ── Version info ──────────────────────────────────────────────────────────

/// Version details for the About window and "Copy version info" (the Tauri
/// app's `AppInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub version: String,
    /// `aarch64` / `x86_64`.
    pub arch: String,
    /// The commit the app was built from; empty when unknown.
    pub commit: String,
    /// That commit's date, RFC 3339; empty when unknown.
    pub commit_date: String,
    /// e.g. `macOS 15.4.1`.
    pub os: String,
}

/// The commit this build was made from: `CIVET_COMMIT` at build time
/// (`scripts/bundle.sh` and the release workflow set it); empty otherwise.
pub const BUILD_COMMIT: &str = match option_env!("CIVET_COMMIT") {
    Some(c) => c,
    None => "",
};

/// That commit's date (RFC 3339): `CIVET_COMMIT_DATE` at build time.
pub const BUILD_COMMIT_DATE: &str = match option_env!("CIVET_COMMIT_DATE") {
    Some(d) => d,
    None => "",
};

/// This app's [`AppInfo`]. Runs `sw_vers` (blocking, a few ms): call it
/// once, e.g. when the About window opens.
pub fn app_info() -> AppInfo {
    AppInfo {
        version: current_version().to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        commit: BUILD_COMMIT.to_owned(),
        commit_date: BUILD_COMMIT_DATE.to_owned(),
        os: os_version(),
    }
}

fn os_version() -> String {
    std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| format!("macOS {}", String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| std::env::consts::OS.to_string())
}

/// The About window's version line: "Version 0.8.2 (Apple Silicon)".
pub fn about_version_line(info: &AppInfo) -> String {
    format!("Version {} ({})", info.version, arch_label(&info.arch))
}

/// The About window's date line: "Oct 14, 2026 (2 days ago)", empty when
/// the commit date is unknown. `now_ms`: ms since the epoch.
pub fn about_date_line(info: &AppInfo, now_ms: i64) -> String {
    release_date_label(&info.commit_date, now_ms)
}

/// "Civet 0.8.2 (Apple Silicon)" plus commit, date and OS, for bug reports
/// (updates.ts `versionInfoText`).
pub fn version_info_text(info: &AppInfo) -> String {
    let mut lines = vec![format!(
        "Civet {} ({})",
        info.version,
        arch_label(&info.arch)
    )];
    if !info.commit.is_empty() {
        lines.push(format!("Commit: {}", info.commit));
    }
    if !info.commit_date.is_empty() {
        lines.push(format!("Date: {}", info.commit_date));
    }
    lines.push(format!("OS: {}", info.os));
    lines.join("\n")
}
