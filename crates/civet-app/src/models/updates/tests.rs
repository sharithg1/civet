//! The updates model end to end against a local feed and a THROWAWAY key
//! (`kit::updater::test_support`): check → download → verify → ready →
//! "Restart to update" → install; tampered downloads, other keys, broken
//! feeds, failed installs, and no network without an endpoint in debug
//! builds.

use std::sync::Mutex;

use gpui::{Entity, TestAppContext};
use kit::updater::test_support::{OTHER_PUBKEY, PAYLOAD, SIG_V, TEST_PUBKEY, manifest, serve};

use super::*;
use crate::updater::about_status_line;

/// The version SIG_V was signed for.
const SIGNED: &str = "1.2.3";
/// The running version in these tests (older than SIGNED).
const RUNNING: &str = "0.8.2";

/// A feed announcing `version` with `payload` as its download.
fn feed_for(version: &str, payload: Vec<u8>) -> String {
    let files = serve(vec![("/Civet.app.tar.gz", 200, payload)]);
    let feed = serve(vec![(
        "/latest.json",
        200,
        manifest(&files.base, version, "Civet.app.tar.gz", SIG_V),
    )]);
    format!("{}/latest.json", feed.base)
}

fn feed(payload: Vec<u8>) -> String {
    feed_for(SIGNED, payload)
}

fn updates(cx: &mut TestAppContext, endpoint: Option<String>) -> Entity<Updates> {
    cx.update(|cx| {
        cx.new(|_| {
            let mut u = Updates::with(RUNNING, endpoint);
            u.set_pubkey(TEST_PUBKEY);
            u
        })
    })
}

fn check(cx: &mut TestAppContext, updates: &Entity<Updates>) -> Option<String> {
    updates.update(cx, |u, cx| u.check(true, cx));
    cx.run_until_parked();
    updates.read_with(cx, |u, _| about_status_line(u.status(), u.install_error()))
}

/// What the installer was given (version, bytes).
type Installed = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn fake_installer(
    updates: &Entity<Updates>,
    result: Result<(), String>,
    cx: &mut TestAppContext,
) -> Installed {
    let seen: Installed = Arc::default();
    let log = seen.clone();
    updates.update(cx, |u, _| {
        u.set_installer(Some(Arc::new(move |v: &VerifiedUpdate| {
            log.lock()
                .unwrap()
                .push((v.version().to_owned(), v.bytes().to_vec()));
            result.clone()
        })))
    });
    seen
}

fn events(updates: &Entity<Updates>, cx: &mut TestAppContext) -> Arc<Mutex<Vec<UpdatesEvent>>> {
    let seen: Arc<Mutex<Vec<UpdatesEvent>>> = Arc::default();
    let log = seen.clone();
    cx.update(|cx| {
        cx.subscribe(updates, move |_, e: &UpdatesEvent, _| {
            log.lock().unwrap().push(e.clone());
        })
        .detach();
    });
    seen
}

#[test]
fn the_release_feed_is_the_default_only_in_release_builds() {
    assert_eq!(endpoint_for(false, None).as_deref(), Some(UPDATE_ENDPOINT));
    assert_eq!(endpoint_for(true, None), None, "no network in debug builds");
    let local = Some("http://127.0.0.1:8765/latest.json".to_owned());
    assert_eq!(endpoint_for(true, local.clone()), local);
    assert_eq!(endpoint_for(false, local.clone()), local);
    // Blank means unset.
    assert_eq!(endpoint_for(true, Some("  ".into())), None);
    assert_eq!(
        endpoint_for(false, Some(String::new())).as_deref(),
        Some(UPDATE_ENDPOINT)
    );
}

#[gpui::test]
fn without_an_endpoint_a_check_reports_and_fetches_nothing(cx: &mut TestAppContext) {
    let updates = updates(cx, None);
    updates.update(cx, |u, cx| u.check(true, cx));
    // Answered at once: nothing was spawned.
    let (line, busy) = updates.read_with(cx, |u, _| {
        (
            about_status_line(u.status(), None),
            u.check.is_some() || u.is_busy(),
        )
    });
    assert_eq!(line, Some(format!("Update check failed: {NOT_AVAILABLE}")));
    assert!(!busy);
}

#[gpui::test]
fn a_newer_release_is_downloaded_verified_and_offered(cx: &mut TestAppContext) {
    let updates = updates(cx, Some(feed(PAYLOAD.to_vec())));
    // Progress is reported while it downloads.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let _watch = cx.update(|cx| {
        let seen = seen.clone();
        cx.observe(&updates, move |u, cx| {
            let u = u.read(cx);
            seen.lock()
                .unwrap()
                .push((u.status().map(|s| s.phase), u.download_progress()));
        })
    });
    assert_eq!(
        check(cx, &updates).as_deref(),
        Some("Civet 1.2.3 is ready to install.")
    );
    let len = PAYLOAD.len() as u64;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.first().map(|s| s.0), Some(Some(UpdatePhase::Checking)));
    assert!(
        seen.contains(&(Some(UpdatePhase::Downloading), Some((len, Some(len))))),
        "{seen:?}"
    );
    let (ready, status, progress, busy) = updates.read_with(cx, |u, _| {
        (
            u.ready_version().map(str::to_owned),
            u.status().cloned().unwrap(),
            u.download_progress(),
            u.is_busy(),
        )
    });
    assert_eq!(ready.as_deref(), Some(SIGNED));
    assert!(status.manual);
    assert_eq!(status.current, RUNNING);
    assert_eq!(progress, None, "done downloading");
    assert!(!busy);
    assert!(is_ready(Some(&status)));
    // A later check reports it again without fetching.
    updates.update(cx, |u, _| {
        u.set_endpoint(Some("http://127.0.0.1:9/nothing".into()))
    });
    assert_eq!(
        check(cx, &updates).as_deref(),
        Some("Civet 1.2.3 is ready to install.")
    );
}

#[gpui::test]
fn the_same_version_is_up_to_date(cx: &mut TestAppContext) {
    let updates = cx.update(|cx| {
        cx.new(|_| {
            let mut u = Updates::with(SIGNED, Some(feed(PAYLOAD.to_vec())));
            u.set_pubkey(TEST_PUBKEY);
            u
        })
    });
    assert_eq!(check(cx, &updates).as_deref(), Some("Civet is up to date."));
    assert!(updates.read_with(cx, |u, _| u.ready_version().is_none()));
}

#[gpui::test]
fn a_tampered_download_or_another_key_is_rejected(cx: &mut TestAppContext) {
    let mut tampered = PAYLOAD.to_vec();
    tampered[3] ^= 1;
    let updates = updates(cx, Some(feed(tampered)));
    let line = check(cx, &updates).unwrap();
    assert!(
        line.starts_with("Update check failed: the update's signature is not valid"),
        "{line}"
    );
    assert!(updates.read_with(cx, |u, _| u.ready_version().is_none()));
    // Signed with another key than the trusted one: rejected too.
    updates.update(cx, |u, _| {
        u.set_endpoint(Some(feed(PAYLOAD.to_vec())));
        u.set_pubkey(OTHER_PUBKEY);
    });
    let line = check(cx, &updates).unwrap();
    assert!(
        line.starts_with("Update check failed: the update's signature is not valid"),
        "{line}"
    );
    // The production key does not accept the throwaway key's signature.
    updates.update(cx, |u, _| u.set_pubkey(crate::updater::PRODUCTION_PUBKEY));
    let line = check(cx, &updates).unwrap();
    assert!(line.contains("signature is not valid"), "{line}");
    // Announced as another version than the signed one.
    updates.update(cx, |u, _| {
        u.set_pubkey(TEST_PUBKEY);
        u.set_endpoint(Some(feed_for("1.2.4", PAYLOAD.to_vec())));
    });
    let line = check(cx, &updates).unwrap();
    assert_eq!(
        line,
        "Update check failed: the update is signed for version 1.2.3, but 1.2.4 was announced"
    );
}

#[gpui::test]
fn a_broken_feed_is_an_error(cx: &mut TestAppContext) {
    let missing = serve(vec![]);
    let updates = updates(cx, Some(format!("{}/latest.json", missing.base)));
    let line = check(cx, &updates).unwrap();
    assert!(line.ends_with("/latest.json answered HTTP 404"), "{line}");
    let html = serve(vec![("/latest.json", 200, b"<html>".to_vec())]);
    updates.update(cx, |u, _| {
        u.set_endpoint(Some(format!("{}/latest.json", html.base)))
    });
    let line = check(cx, &updates).unwrap();
    assert!(
        line.starts_with("Update check failed: invalid update manifest"),
        "{line}"
    );
    // Plain http only to this Mac.
    updates.update(cx, |u, _| {
        u.set_endpoint(Some("http://example.com/latest.json".into()))
    });
    let line = check(cx, &updates).unwrap();
    assert_eq!(
        line,
        "Update check failed: refusing to update over plain HTTP: http://example.com/latest.json"
    );
}

#[gpui::test]
fn restart_to_update_installs_the_verified_download(cx: &mut TestAppContext) {
    let updates = updates(cx, Some(feed(PAYLOAD.to_vec())));
    // Nothing ready: nothing happens.
    updates.update(cx, |u, cx| u.restart_to_update(cx));
    assert!(!updates.read_with(cx, |u, _| u.installing()));
    check(cx, &updates);
    let installed = fake_installer(&updates, Ok(()), cx);
    let events = events(&updates, cx);
    updates.update(cx, |u, cx| u.restart_to_update(cx));
    assert!(updates.read_with(cx, |u, _| u.installing()));
    cx.run_until_parked();
    assert_eq!(
        *installed.lock().unwrap(),
        vec![(SIGNED.to_owned(), PAYLOAD.to_vec())]
    );
    // The app quits next (the relaunch helper starts the new bundle); still
    // "Restarting…" meanwhile.
    assert!(updates.read_with(cx, |u, _| u.installing() && u.install_error().is_none()));
    assert!(events.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_failed_install_is_reported_and_can_be_retried(cx: &mut TestAppContext) {
    let updates = updates(cx, Some(feed(PAYLOAD.to_vec())));
    check(cx, &updates);
    let installed = fake_installer(
        &updates,
        Err(
            "install failed: Civet can't replace /Applications/Civet.app (permission denied)"
                .into(),
        ),
        cx,
    );
    let events = events(&updates, cx);
    updates.update(cx, |u, cx| u.restart_to_update(cx));
    cx.run_until_parked();
    let message = "install failed: Civet can't replace /Applications/Civet.app (permission denied)";
    assert_eq!(
        *events.lock().unwrap(),
        vec![UpdatesEvent::InstallFailed(message.into())]
    );
    let (installing, line, ready) = updates.read_with(cx, |u, _| {
        (
            u.installing(),
            about_status_line(u.status(), u.install_error()),
            u.ready_version().map(str::to_owned),
        )
    });
    assert!(!installing);
    assert_eq!(
        line,
        Some(format!("Could not install the update: {message}"))
    );
    assert_eq!(ready.as_deref(), Some(SIGNED), "the download is kept");
    // Again: the same download is installed, and the old error is cleared
    // while it runs.
    updates.update(cx, |u, cx| u.restart_to_update(cx));
    assert!(updates.read_with(cx, |u, _| u.install_error().is_none() && u.installing()));
    cx.run_until_parked();
    assert_eq!(installed.lock().unwrap().len(), 2);
}

#[gpui::test]
fn a_pretend_download_shows_ready_but_installs_nothing(cx: &mut TestAppContext) {
    let updates = updates(cx, None);
    updates.update(cx, |u, cx| u.pretend_ready("0.9.0", cx));
    let line = updates.read_with(cx, |u, _| about_status_line(u.status(), None));
    assert_eq!(line.as_deref(), Some("Civet 0.9.0 is ready to install."));
    let installed = fake_installer(&updates, Ok(()), cx);
    updates.update(cx, |u, cx| u.restart_to_update(cx));
    cx.run_until_parked();
    assert!(installed.lock().unwrap().is_empty());
    assert_eq!(
        updates.read_with(cx, |u, _| u.install_error().map(str::to_owned)),
        Some("no update has been downloaded".into())
    );
}

#[gpui::test]
fn init_keeps_one_model_app_wide(cx: &mut TestAppContext) {
    let (a, b) = cx.update(|cx| (crate::updater::init(cx), crate::updater::init(cx)));
    assert_eq!(a.entity_id(), b.entity_id());
    let found = cx.update(|cx| crate::updater::updates(cx).map(|e| e.entity_id()));
    assert_eq!(found, Some(a.entity_id()));
    // A debug test build has no feed: "Check for Updates…" says so.
    cx.update(crate::updater::check_now);
    let line = a.read_with(cx, |u, _| about_status_line(u.status(), None));
    assert_eq!(line, Some(format!("Update check failed: {NOT_AVAILABLE}")));
}
