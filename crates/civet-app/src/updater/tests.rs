//! Civet's updater settings and texts. The updater itself is tested in kit
//! (`kit::updater`); the model end to end in `models/updates/tests.rs`.

use std::path::Path;

use kit::updater::test_support::{PAYLOAD, SIG_V};
use kit::updater::{
    Error, ReleaseManifest, resolve_endpoint, select_update, signed_version, unpack,
    verify_signature,
};

use super::*;

// ── The key and the feed ─────────────────────────────────────────────────

#[test]
fn the_production_key_is_the_tauri_apps() {
    // The Tauri app's key (tauri.conf.json `plugins.updater.pubkey` at
    // af24f8f): minisign key id 44AE40B86E006ADB, and its feed.
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD
        .decode(PRODUCTION_PUBKEY)
        .unwrap();
    let key = String::from_utf8(key).unwrap();
    assert!(
        key.starts_with("untrusted comment: minisign public key: 44AE40B86E006ADB\n"),
        "{key}"
    );
    assert_eq!(
        UPDATE_ENDPOINT,
        "https://github.com/sharithg1/civet/releases/latest/download/latest.json"
    );
    // It decodes as a minisign key: checking a signature made with another
    // key fails on the signature, not on the key.
    let err = verify_signature(PAYLOAD, SIG_V, PRODUCTION_PUBKEY, "1.2.3", true).unwrap_err();
    match err {
        Error::Signature(msg) => assert!(!msg.contains("public key"), "{msg}"),
        other => panic!("{other}"),
    }
    // Test builds are made without CIVET_UPDATER_PUBKEY.
    assert!(pubkey_is_production());
    assert_eq!(embedded_pubkey(), PRODUCTION_PUBKEY);
}

#[test]
fn the_release_feed_has_no_url_variables() {
    assert_eq!(
        resolve_endpoint(UPDATE_ENDPOINT, "0.8.2", "x86_64"),
        UPDATE_ENDPOINT
    );
    assert_eq!(
        UPDATE_ENDPOINT,
        "https://github.com/sharithg1/civet/releases/latest/download/latest.json"
    );
}

/// `latest.json` of Civet v0.8.2 as published (the Tauri release workflow's
/// jq output; signatures by the production key).
const LATEST_0_8_2: &str = r#"{
  "version": "0.8.2",
  "notes": "https://github.com/sharithg1/civet/releases/tag/v0.8.2",
  "pub_date": "2026-12-02T16:21:14Z",
  "platforms": {
    "darwin-aarch64": {
      "url": "https://github.com/sharithg1/civet/releases/download/v0.8.2/Civet_0.8.2_macos-aarch64.app.tar.gz",
      "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUYmFnQnV1RUN1UkdrcU1RZ0JIcXRRYmRpajJ5SG1FZGVtc2RwWUVjMFB5T2FJcitZblptalpvODBZVWJ6VkFrM1l1NS9nWGZkcnpReWdvZnFrTkhLUEtFbGR1ZEpDa2dJPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2MjI4Mzk3CWZpbGU6Q2l2ZXQuYXBwLnRhci5negl2ZXJzaW9uOjAuOC4yCmE0bXJYaDcwOVBXRkxJeU1QUXpaallNbi96R3lBdEZabkdGb1A5aGN1aHFpTXhVWTRnTHZDNzIvRWtYZlF5bHNpZlhKcWJkZS8xL2gvSE5adXJ5ckJBPT0K"
    },
    "darwin-x86_64": {
      "url": "https://github.com/sharithg1/civet/releases/download/v0.8.2/Civet_0.8.2_macos-x86_64.app.tar.gz",
      "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUYmFnQnV1RUN1UktaRUhHSmsyWWxCK1I5WDRPeVRKTmtBcnhBcmlPYndkNDYyYUJQTmdlVkxoL1BuLzNkYU5vSVV0UmVlR2htdXVaVWVPRVdhcGU0YmVpMVQ4UkIxaUF3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2MjI4MTgzCWZpbGU6Q2l2ZXQuYXBwLnRhci5negl2ZXJzaW9uOjAuOC4yCmp1YU9peVdsc1hORkNVUklMV3BRZzlnd2N5NktXS2hsTU9IUTdoTmk2WndQZXRRR1RQaW5rZlk3M3RWYkdXaFdwZVFpZlJzK1JXNmx6aWhKaVZkVEJnPT0K"
    }
  }
}"#;

#[test]
fn reads_the_published_tauri_feed() {
    let m = ReleaseManifest::from_json(LATEST_0_8_2).unwrap();
    for arch in ["aarch64", "x86_64"] {
        let u = select_update(&m, "0.8.1", arch).unwrap().unwrap();
        assert_eq!(u.version, "0.8.2");
        assert_eq!(u.target, format!("darwin-{arch}"));
        assert_eq!(
            u.url,
            format!(
                "https://github.com/sharithg1/civet/releases/download/v0.8.2/Civet_0.8.2_macos-{arch}.app.tar.gz"
            )
        );
        // The signature names its version (`tauri build` signs with it),
        // which the GPUI updater requires.
        use base64::Engine as _;
        let sig = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(u.signature.trim())
                .unwrap(),
        )
        .unwrap();
        let trusted = sig
            .lines()
            .find_map(|l| l.strip_prefix("trusted comment: "))
            .unwrap();
        assert_eq!(signed_version(trusted), Some("0.8.2"));
        assert!(
            sig.starts_with("untrusted comment: signature from tauri secret key\nRUTbagBuuECuR")
        );
    }
    // Not newer: no update (the first GPUI release must be > 0.8.2).
    assert_eq!(select_update(&m, "0.8.2", "aarch64").unwrap(), None);
    assert!(select_update(&m, "0.9.0", "aarch64").unwrap().is_none());
}

/// A real Tauri update bundle and its .sig (e.g. a release's
/// `Civet_<v>_macos-<arch>.app.tar.gz`, with the signature from its
/// `latest.json` saved next to it as `….app.tar.gz.sig`), checked against
/// the production key and unpacked. Opt-in:
/// `CIVET_TEST_TAURI_BUNDLE=<path to .app.tar.gz> CIVET_TEST_TAURI_BUNDLE_VERSION=<v>`.
#[test]
fn verifies_a_real_tauri_bundle_when_given_one() {
    let (Some(tgz), Some(version)) = (
        std::env::var_os("CIVET_TEST_TAURI_BUNDLE"),
        std::env::var("CIVET_TEST_TAURI_BUNDLE_VERSION").ok(),
    ) else {
        return;
    };
    let tgz = Path::new(&tgz);
    let data = std::fs::read(tgz).unwrap();
    let mut sig_path = tgz.as_os_str().to_owned();
    sig_path.push(".sig");
    let sig = std::fs::read_to_string(sig_path).unwrap();
    verify_signature(&data, &sig, PRODUCTION_PUBKEY, &version, true).unwrap();
    // Announced as another version: refused.
    let err = verify_signature(&data, &sig, PRODUCTION_PUBKEY, "99.0.0", true).unwrap_err();
    assert!(matches!(err, Error::SignedVersion { .. }), "{err}");
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("Civet.app");
    unpack(&data, &app).unwrap();
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
    assert!(plist.contains("<string>dev.civet.desktop</string>"));
    assert!(app.join("Contents/MacOS/civet-desktop").is_file());
}

// ── Texts ────────────────────────────────────────────────────────────────

fn info() -> AppInfo {
    AppInfo {
        version: "0.1.12".into(),
        arch: "aarch64".into(),
        commit: "abc123".into(),
        commit_date: String::new(),
        os: "macOS 15.4".into(),
    }
}

#[test]
fn version_info_lists_version_arch_commit_and_os_skipping_unknowns() {
    // updates.test.ts
    assert_eq!(
        version_info_text(&info()),
        "Civet 0.1.12 (Apple Silicon)\nCommit: abc123\nOS: macOS 15.4"
    );
    let full = AppInfo {
        commit_date: "2026-11-10T12:00:00Z".into(),
        arch: "x86_64".into(),
        ..info()
    };
    assert_eq!(
        version_info_text(&full),
        "Civet 0.1.12 (Intel)\nCommit: abc123\nDate: 2026-11-10T12:00:00Z\nOS: macOS 15.4"
    );
    let none = AppInfo {
        commit: String::new(),
        ..info()
    };
    assert_eq!(
        version_info_text(&none),
        "Civet 0.1.12 (Apple Silicon)\nOS: macOS 15.4"
    );
    assert_eq!(
        about_version_line(&info()),
        "Version 0.1.12 (Apple Silicon)"
    );
}

#[test]
fn release_date_line() {
    // updates.test.ts releaseDateLabel
    let now = kit::updater::parse_rfc3339_ms("2026-10-16T12:00:00Z").unwrap();
    let at = |d: &str| {
        about_date_line(
            &AppInfo {
                commit_date: d.into(),
                ..info()
            },
            now,
        )
    };
    assert_eq!(at("2026-10-14T18:46:00Z"), "Oct 14, 2026 (1 day ago)");
    assert_eq!(at("2026-10-10T12:00:00Z"), "Oct 10, 2026 (6 days ago)");
    assert!(at("2026-10-16T09:00:00Z").ends_with("(today)"));
    assert_eq!(at(""), "");
    assert_eq!(at("not a date"), "");
}

#[test]
fn app_info_is_this_build() {
    let i = app_info();
    assert_eq!(i.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(i.arch, std::env::consts::ARCH);
    assert!(i.os.starts_with("macOS ") || i.os == std::env::consts::OS);
}

#[test]
fn about_window_and_pill_texts() {
    let ev = |phase, version: Option<&str>, message: Option<&str>| UpdateEvent {
        phase,
        current: "0.8.2".into(),
        version: version.map(Into::into),
        manual: true,
        message: message.map(Into::into),
    };
    let line = |e: &UpdateEvent| about_status_line(Some(e), None).unwrap();
    assert_eq!(about_status_line(None, None), None);
    assert_eq!(
        line(&ev(UpdatePhase::Checking, None, None)),
        "Checking for updates…"
    );
    assert_eq!(
        line(&ev(UpdatePhase::Downloading, Some("0.9.0"), None)),
        "Downloading Civet 0.9.0…"
    );
    assert_eq!(
        line(&ev(UpdatePhase::Ready, Some("0.9.0"), None)),
        "Civet 0.9.0 is ready to install."
    );
    assert_eq!(
        line(&ev(UpdatePhase::UpToDate, None, None)),
        "Civet is up to date."
    );
    assert_eq!(
        line(&ev(UpdatePhase::Error, None, Some("offline"))),
        "Update check failed: offline"
    );
    // An install error wins over the phase.
    assert_eq!(
        about_status_line(
            Some(&ev(UpdatePhase::Ready, Some("0.9.0"), None)),
            Some("install failed: permission denied")
        )
        .as_deref(),
        Some("Could not install the update: install failed: permission denied")
    );
    assert_eq!(
        about_status_line(None, Some("x")).as_deref(),
        Some("Could not install the update: x")
    );
    assert_eq!(
        about_button_label(Some(&ev(UpdatePhase::Ready, Some("0.9.0"), None))),
        "Restart to Update"
    );
    assert_eq!(about_button_label(None), "Check for Updates…");
    assert_eq!(
        update_pill_label("0.9.0", false),
        "Restart to update to 0.9.0"
    );
    assert_eq!(update_pill_label("0.9.0", true), "Restarting…");
    assert_eq!(
        update_pill_title("0.9.0"),
        "Civet 0.9.0 is downloaded. Restart to install it; sessions keep running and reattach."
    );
    assert!(periodic_checks_enabled(false, false));
    assert!(!periodic_checks_enabled(true, false));
    assert!(!periodic_checks_enabled(false, true));
    assert_eq!(
        (FIRST_CHECK_MS, CHECK_EVERY_MS),
        (20_000, 6 * 60 * 60 * 1000)
    );
}

#[cfg(feature = "dev-hooks")]
#[test]
fn dev_update_modes() {
    use super::dev::{Mode, mode};
    assert_eq!(mode(None, "0.8.2"), Mode::Off);
    assert_eq!(mode(Some(""), "0.8.2"), Mode::Off);
    assert_eq!(mode(Some("0"), "0.8.2"), Mode::Off);
    assert_eq!(mode(Some("1"), "0.8.2"), Mode::Rehearse);
    assert_eq!(mode(Some("ready"), "0.8.2"), Mode::Ready("0.8.3".into()));
    assert_eq!(
        mode(Some("ready:1.0.0"), "0.8.2"),
        Mode::Ready("1.0.0".into())
    );
    assert_eq!(
        mode(Some("ready:"), "0.9.0-rc.1"),
        Mode::Ready("0.9.1".into())
    );
}
