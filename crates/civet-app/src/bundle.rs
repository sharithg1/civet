//! The `.app` bundle the app runs from (`scripts/bundle.sh` builds it;
//! `crates/civet-app/bundle/Info.plist`): its identity and its Resources.
//!
//! The bundle keeps the Tauri app's identity, so installed Tauri builds
//! update into it in place and macOS sees the same app (notification
//! settings, LaunchServices, the WebKit data the prefs import reads): bundle
//! `Civet.app`, identifier [`BUNDLE_ID`], executable [`EXECUTABLE`].
//!
//! [`resource_dir`] is what the Tauri app passed to the ssh connector
//! (`app.path().resource_dir()`): the connector looks for the bundled
//! daemons in `<resources>/civet-dist` (`civetd-<triple>` for Linux remotes
//! and this Mac's Local host).

use std::path::{Path, PathBuf};

/// The app's name (`CFBundleName`, the `.app` folder's name).
pub const APP_NAME: &str = "Civet";

/// `CFBundleIdentifier`, the Tauri app's `identifier`.
pub const BUNDLE_ID: &str = "dev.civet.desktop";

/// `CFBundleExecutable`: the Tauri app's binary name, kept so an update
/// from a Tauri build (which relaunches by bundle path) and anything that
/// looked for the old path still find it. `scripts/bundle.sh` copies the
/// `civet-app` binary there.
pub const EXECUTABLE: &str = "civet-desktop";

/// `…/Civet.app/Contents/MacOS/<exe>` → `…/Civet.app/Contents/Resources`;
/// `None` for an executable outside a bundle (`cargo run`, tests).
pub fn resource_dir_of(exe: &Path) -> Option<PathBuf> {
    kit::updater::bundle_of_executable(exe).map(|b| b.join("Contents").join("Resources"))
}

/// The bundle this process runs from, if any.
pub fn bundle_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| kit::updater::bundle_of_executable(&exe))
}

/// The running bundle's `Contents/Resources` (holding `civet-dist/`), or
/// `None` outside a bundle; dev builds then find daemons through
/// `$CIVET_DIST_DIR`, `~/.civet/dist` and the workspace target dir.
pub fn resource_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| resource_dir_of(&exe))
        .filter(|dir| dir.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_resources_of_a_bundled_executable() {
        assert_eq!(
            resource_dir_of(Path::new(
                "/Applications/Civet.app/Contents/MacOS/civet-desktop"
            )),
            Some(PathBuf::from("/Applications/Civet.app/Contents/Resources"))
        );
        assert_eq!(
            resource_dir_of(Path::new("/repo/target/release/civet-app")),
            None
        );
        assert_eq!(resource_dir_of(Path::new("civet-desktop")), None);
    }

    #[test]
    fn a_test_binary_is_not_bundled() {
        assert_eq!(bundle_path(), None);
        assert_eq!(resource_dir(), None);
    }

    #[test]
    fn may_ask_for_the_microphone_and_camera() {
        // A browser tab's getUserMedia: macOS kills an app that uses a
        // device without its usage description, and the hardened runtime
        // blocks it without the entitlement.
        let plist = include_str!("../bundle/Info.plist");
        for key in ["NSMicrophoneUsageDescription", "NSCameraUsageDescription"] {
            assert!(
                plist.contains(&format!("<key>{key}</key>\n\t<string>")),
                "Info.plist has {key}"
            );
        }
        let ent = include_str!("../bundle/Civet.entitlements");
        for key in [
            "com.apple.security.device.audio-input",
            "com.apple.security.device.camera",
        ] {
            assert!(
                ent.contains(&format!("<key>{key}</key>\n\t<true/>")),
                "{key} is granted"
            );
        }
        let bundle = include_str!("../../../scripts/bundle.sh");
        assert!(bundle.contains("--entitlements \"$entitlements\""));
    }

    #[test]
    fn keeps_the_tauri_apps_identity() {
        let plist = include_str!("../bundle/Info.plist");
        for (key, value) in [
            ("CFBundleIdentifier", BUNDLE_ID),
            ("CFBundleExecutable", EXECUTABLE),
            ("CFBundleName", APP_NAME),
        ] {
            assert!(
                plist.contains(&format!("<key>{key}</key>\n\t<string>{value}</string>")),
                "Info.plist {key} should be {value}"
            );
        }
    }
}
