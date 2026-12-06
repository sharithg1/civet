//! The fixtures (tests/fixtures) were made with tauri-cli 2.12.3, the signer
//! scripts/bundle.sh used before this crate (THROWAWAY keys that sign
//! nothing else):
//!
//!   npx --yes @tauri-apps/cli@2.12.3 signer generate --ci -p throwaway -w tauri.key
//!   npx --yes @tauri-apps/cli@2.12.3 signer generate --ci -w tauri-nopw.key       # no password
//!   npx --yes @tauri-apps/cli@2.12.3 signer sign -f tauri.key -p throwaway --app-version 1.2.3 payload.bin
//!   npx --yes @tauri-apps/cli@2.12.3 signer sign -f tauri.key -p throwaway payload-noversion.bin

use super::*;

const TAURI_KEY: &str = include_str!("../tests/fixtures/tauri.key");
const TAURI_PUB: &str = include_str!("../tests/fixtures/tauri.key.pub");
const TAURI_NOPW_KEY: &str = include_str!("../tests/fixtures/tauri-nopw.key");
const TAURI_NOPW_PUB: &str = include_str!("../tests/fixtures/tauri-nopw.key.pub");
const PAYLOAD: &[u8] = include_bytes!("../tests/fixtures/payload.bin");
/// PAYLOAD signed by the Tauri CLI with `--app-version 1.2.3`.
const TAURI_SIG: &str = include_str!("../tests/fixtures/payload.bin.sig");
/// PAYLOAD signed by the Tauri CLI without a version.
const TAURI_SIG_NO_VERSION: &str = include_str!("../tests/fixtures/payload-noversion.sig");

fn tauri_key() -> SecretKey {
    secret_key(TAURI_KEY, Some("throwaway".into())).unwrap()
}

/// The decoded signature file's lines.
fn sig_lines(sig: &str) -> Vec<String> {
    let text = decode_box("sig", sig).unwrap();
    assert!(text.ends_with('\n'), "{text:?}");
    text.lines().map(str::to_owned).collect()
}

/// The trusted comment with its timestamp blanked out.
fn without_timestamp(comment: &str) -> String {
    let rest = comment
        .strip_prefix("trusted comment: timestamp:")
        .unwrap_or_else(|| panic!("{comment:?}"));
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    assert!(digits > 0, "{comment:?}");
    format!("trusted comment: timestamp:N{}", &rest[digits..])
}

#[test]
fn the_tauri_signature_verifies_as_installed_apps_check_it() {
    verify(PAYLOAD, TAURI_SIG, TAURI_PUB, "1.2.3").unwrap();
    // Another announced version, other bytes, another key, no version.
    let err = verify(PAYLOAD, TAURI_SIG, TAURI_PUB, "1.2.4").unwrap_err();
    assert!(
        err.to_string().contains("version 1.2.3, not 1.2.4"),
        "{err:#}"
    );
    let mut tampered = PAYLOAD.to_vec();
    tampered[0] ^= 1;
    assert!(verify(&tampered, TAURI_SIG, TAURI_PUB, "1.2.3").is_err());
    assert!(verify(PAYLOAD, TAURI_SIG, TAURI_NOPW_PUB, "1.2.3").is_err());
    let err = verify(PAYLOAD, TAURI_SIG_NO_VERSION, TAURI_PUB, "1.2.3").unwrap_err();
    assert!(err.to_string().contains("names no version"), "{err:#}");
}

#[test]
fn reads_tauri_keys() {
    // The public key derived from the Tauri secret key is the Tauri .pub file.
    assert_eq!(public_key_of(&tauri_key()).unwrap(), TAURI_PUB);
    assert_eq!(key_id(TAURI_PUB).unwrap(), "1EB3C18F2A60FAE9");
    // `signer generate --ci` without a password: the empty one.
    let sk = secret_key(TAURI_NOPW_KEY, Some(String::new())).unwrap();
    assert_eq!(public_key_of(&sk).unwrap(), TAURI_NOPW_PUB);
    // A trailing newline (a key pasted into a file or a secret) is fine.
    secret_key(&format!("{TAURI_NOPW_KEY}\n"), Some(String::new())).unwrap();
    let err = secret_key(TAURI_KEY, Some("wrong".into())).unwrap_err();
    assert!(format!("{err:#}").contains("PASSWORD"), "{err:#}");
    assert!(secret_key("not base64!", Some(String::new())).is_err());
}

#[test]
fn signs_in_the_tauri_cli_format() {
    let ours = sign(&tauri_key(), PAYLOAD, "payload.bin", "1.2.3").unwrap();
    verify(PAYLOAD, &ours, TAURI_PUB, "1.2.3").unwrap();
    assert!(verify(PAYLOAD, &ours, TAURI_PUB, "1.2.2").is_err());

    // Base64 of the signature file, no trailing newline, as the Tauri .sig.
    assert!(!ours.ends_with('\n'));
    let (ours, tauri) = (sig_lines(&ours), sig_lines(TAURI_SIG));
    assert_eq!(ours.len(), 4);
    assert_eq!(tauri.len(), 4);
    assert_eq!(
        ours[0],
        "untrusted comment: signature from tauri secret key"
    );
    assert_eq!(ours[0], tauri[0]);
    // Algorithm (ED: prehashed, as the Tauri CLI signs) and key id.
    let raw = |line: &str| STANDARD.decode(line).unwrap();
    let (our_sig, tauri_sig) = (raw(&ours[1]), raw(&tauri[1]));
    assert_eq!(our_sig.len(), 2 + 8 + 64);
    assert_eq!(&our_sig[..2], b"ED");
    assert_eq!(our_sig[..10], tauri_sig[..10]);
    // Same trusted comment but for the time.
    assert_eq!(
        without_timestamp(&ours[2]),
        "trusted comment: timestamp:N\tfile:payload.bin\tversion:1.2.3"
    );
    assert_eq!(without_timestamp(&ours[2]), without_timestamp(&tauri[2]));
    assert_eq!(raw(&ours[3]).len(), 64);
}

#[test]
fn checks_the_signed_version_like_kit() {
    let sk = tauri_key();
    for version in ["0.12.0", "1.0.0-beta.1"] {
        let sig = sign(&sk, PAYLOAD, "Civet.app.tar.gz", version).unwrap();
        verify(PAYLOAD, &sig, TAURI_PUB, version).unwrap();
        // kit reads the field this way.
        let text = decode_box("sig", &sig).unwrap();
        let comment = text.lines().nth(2).unwrap();
        assert_eq!(signed_version(comment), Some(version));
    }
    assert_eq!(signed_version("timestamp:1\tfile:x"), None);
}

#[test]
fn refuses_what_would_break_the_trusted_comment() {
    let sk = tauri_key();
    for (file, version) in [
        ("a.tar.gz", "1.0.0\tversion:9.9.9"),
        ("a.tar.gz", "1.0.0\n"),
        ("a\tfile:b", "1.0.0"),
        ("a.tar.gz", ""),
    ] {
        assert!(
            sign(&sk, PAYLOAD, file, version).is_err(),
            "{file:?} {version:?}"
        );
    }
}

#[test]
fn generated_keys_are_tauri_keys() {
    for password in ["pw", ""] {
        let key = generate(Some(password.into())).unwrap();
        let secret = decode_box("secret", &key.secret).unwrap();
        assert!(
            secret.starts_with("untrusted comment: rsign encrypted secret key\n"),
            "{secret}"
        );
        let id = key_id(&key.public).unwrap();
        let public = decode_box("public", &key.public).unwrap();
        assert!(
            public.starts_with(&format!("untrusted comment: minisign public key: {id}\n")),
            "{public}"
        );
        let sk = secret_key(&key.secret, Some(password.into())).unwrap();
        assert_eq!(public_key_of(&sk).unwrap(), key.public);
        let sig = sign(&sk, PAYLOAD, "payload.bin", "2.0.0").unwrap();
        verify(PAYLOAD, &sig, &key.public, "2.0.0").unwrap();
        // Not with the Tauri fixture's key, nor it with this one.
        assert!(verify(PAYLOAD, &sig, TAURI_PUB, "2.0.0").is_err());
        assert!(verify(PAYLOAD, TAURI_SIG, &key.public, "1.2.3").is_err());
    }
}

#[test]
fn signs_and_verifies_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Civet_1.2.3_macos-aarch64.app.tar.gz");
    fs::write(&file, PAYLOAD).unwrap();
    let sig = sign_file(&tauri_key(), &file, "1.2.3", Some(TAURI_PUB)).unwrap();
    assert_eq!(
        sig,
        dir.path().join("Civet_1.2.3_macos-aarch64.app.tar.gz.sig")
    );
    verify_file(&file, TAURI_PUB, "1.2.3").unwrap();
    let text = decode_box("sig", &fs::read_to_string(&sig).unwrap()).unwrap();
    assert!(
        text.contains("\tfile:Civet_1.2.3_macos-aarch64.app.tar.gz\tversion:1.2.3\n"),
        "{text}"
    );
    fs::write(&file, b"other").unwrap();
    assert!(verify_file(&file, TAURI_PUB, "1.2.3").is_err());
}

#[test]
fn saves_keys_like_the_tauri_cli() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys/updater.key");
    let key = generate(Some(String::new())).unwrap();
    let pub_path = save_key(&key, &path, false).unwrap();
    assert_eq!(pub_path, dir.path().join("keys/updater.key.pub"));
    assert_eq!(fs::read_to_string(&path).unwrap(), key.secret);
    assert_eq!(fs::read_to_string(&pub_path).unwrap(), key.public);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let other = generate(Some(String::new())).unwrap();
    assert!(save_key(&other, &path, false).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), key.secret);
    save_key(&other, &path, true).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), other.secret);
    assert_eq!(fs::read_to_string(&pub_path).unwrap(), other.public);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // Written through temporary files, none left over.
    assert_eq!(fs::read_dir(dir.path().join("keys")).unwrap().count(), 2);
    // Either file existing is enough to refuse, before anything is written.
    fs::remove_file(&path).unwrap();
    assert!(check_key_paths(&path, false).is_err());
    assert!(save_key(&key, &path, false).is_err());
    assert!(!path.exists());
    check_key_paths(&path, true).unwrap();
}

#[test]
fn debug_hides_the_secret_key() {
    let key = generate(Some(String::new())).unwrap();
    let shown = format!("{key:?}");
    assert!(!shown.contains(&key.secret), "{shown}");
    assert!(shown.contains(&key.public), "{shown}");
}

/// TAURI_PUB with the same key id but other key bytes.
fn lookalike_public_key() -> String {
    let text = decode_box("pub", TAURI_PUB).unwrap();
    let (comment, b64) = text.split_once('\n').unwrap();
    let mut bytes = STANDARD.decode(b64.trim()).unwrap();
    // "Ed", the 8-byte key id, then the 32-byte key.
    assert_eq!(bytes.len(), 42);
    bytes[20] ^= 0xff;
    let text = format!("{comment}\n{}\n", STANDARD.encode(bytes));
    STANDARD.encode(text)
}

#[test]
fn writes_no_signature_the_trusted_key_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("Civet_1.2.3_macos-aarch64.app.tar.gz");
    fs::write(&file, PAYLOAD).unwrap();
    let sig = signature_path(&file);
    let lookalike = lookalike_public_key();
    assert_eq!(key_id(&lookalike).unwrap(), key_id(TAURI_PUB).unwrap());
    // An older run's .sig goes too: it is not for this file.
    fs::write(&sig, "stale").unwrap();
    let err = sign_file(&tauri_key(), &file, "1.2.3", Some(&lookalike)).unwrap_err();
    assert!(
        format!("{err:#}").contains("does not verify with the trusted public key"),
        "{err:#}"
    );
    assert!(!sig.exists());
    // Another key id: refused before signing.
    fs::write(&sig, "stale").unwrap();
    let err = sign_file(&tauri_key(), &file, "1.2.3", Some(TAURI_NOPW_PUB)).unwrap_err();
    assert!(
        format!("{err:#}").contains("not the one the app trusts"),
        "{err:#}"
    );
    assert!(!sig.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    // Without a trusted key, only the key's own check.
    sign_file(&tauri_key(), &file, "1.2.3", None).unwrap();
    verify_file(&file, TAURI_PUB, "1.2.3").unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn the_production_key_id() {
    // What bundle.sh passes as --pubkey for a release build (it reads the
    // constant with the same pattern).
    let src = include_str!("../../civet-app/src/updater/mod.rs");
    let line = src
        .lines()
        .find_map(|l| l.strip_prefix("pub const PRODUCTION_PUBKEY: &str = \""))
        .expect("PRODUCTION_PUBKEY");
    let pubkey = line.strip_suffix("\";").unwrap();
    assert_eq!(key_id(pubkey).unwrap(), "44AE40B86E006ADB");
}
