//! The `civet-update-signer` binary as scripts/bundle.sh runs it: the key and
//! password from the Tauri CLI's environment variables, stdin not a terminal.

use std::path::Path;
use std::process::{Command, Output, Stdio};

const TAURI_KEY: &str = include_str!("fixtures/tauri.key");
const TAURI_PUB: &str = include_str!("fixtures/tauri.key.pub");
const TAURI_NOPW_KEY: &str = include_str!("fixtures/tauri-nopw.key");
const TAURI_NOPW_PUB: &str = include_str!("fixtures/tauri-nopw.key.pub");
const PAYLOAD: &[u8] = include_bytes!("fixtures/payload.bin");

fn signer(env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_civet-update-signer"));
    for var in [
        "TAURI_SIGNING_PRIVATE_KEY",
        "TAURI_SIGNING_PRIVATE_KEY_PATH",
        "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
    ] {
        cmd.env_remove(var);
    }
    cmd.envs(env.iter().copied())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn tarball(dir: &Path) -> String {
    let file = dir.join("Civet_1.2.3_macos-aarch64.app.tar.gz");
    std::fs::write(&file, PAYLOAD).unwrap();
    file.to_str().unwrap().to_owned()
}

#[test]
fn signs_with_the_key_from_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let file = tarball(dir.path());
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY", TAURI_KEY),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "throwaway"),
    ];
    let out = signer(
        &env,
        &[
            "sign",
            "--app-version",
            "1.2.3",
            "--pubkey",
            TAURI_PUB,
            &file,
        ],
    );
    ok(&out);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("{file}.sig")
    );
    ok(&signer(
        &[],
        &[
            "verify",
            "--pubkey",
            TAURI_PUB,
            "--app-version",
            "1.2.3",
            &file,
        ],
    ));
    // As installed apps: another version, another key.
    assert!(
        !signer(
            &[],
            &[
                "verify",
                "--pubkey",
                TAURI_PUB,
                "--app-version",
                "1.2.4",
                &file
            ]
        )
        .status
        .success()
    );
    assert!(
        !signer(
            &[],
            &[
                "verify",
                "--pubkey",
                TAURI_NOPW_PUB,
                "--app-version",
                "1.2.3",
                &file
            ]
        )
        .status
        .success()
    );
}

#[test]
fn reads_a_key_file_and_a_passwordless_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = tarball(dir.path());
    let key_path = dir.path().join("nopw.key");
    std::fs::write(&key_path, TAURI_NOPW_KEY).unwrap();
    // No password set and no terminal: the empty password, as the Tauri CLI.
    let env = [("TAURI_SIGNING_PRIVATE_KEY_PATH", key_path.to_str().unwrap())];
    ok(&signer(&env, &["sign", "--app-version", "1.2.3", &file]));
    ok(&signer(
        &[],
        &[
            "verify",
            "--pubkey",
            TAURI_NOPW_PUB,
            "--app-version",
            "1.2.3",
            &file,
        ],
    ));
    // TAURI_SIGNING_PRIVATE_KEY naming the file works too (as `tauri build`).
    std::fs::remove_file(format!("{file}.sig")).unwrap();
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY", key_path.to_str().unwrap()),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", ""),
    ];
    ok(&signer(&env, &["sign", "--app-version", "1.2.3", &file]));
    ok(&signer(
        &[],
        &[
            "verify",
            "--pubkey",
            TAURI_NOPW_PUB,
            "--app-version",
            "1.2.3",
            &file,
        ],
    ));
}

#[test]
fn an_empty_key_path_is_unset() {
    // As CI passes an unset secret: TAURI_SIGNING_PRIVATE_KEY_PATH="".
    let dir = tempfile::tempdir().unwrap();
    let file = tarball(dir.path());
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY", TAURI_KEY),
        ("TAURI_SIGNING_PRIVATE_KEY_PATH", ""),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "throwaway"),
    ];
    ok(&signer(
        &env,
        &[
            "sign",
            "--app-version",
            "1.2.3",
            "--pubkey",
            TAURI_PUB,
            &file,
        ],
    ));
    ok(&signer(
        &[],
        &[
            "verify",
            "--pubkey",
            TAURI_PUB,
            "--app-version",
            "1.2.3",
            &file,
        ],
    ));
}

#[test]
fn refuses_a_key_the_app_does_not_trust() {
    let dir = tempfile::tempdir().unwrap();
    let file = tarball(dir.path());
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY", TAURI_KEY),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "throwaway"),
    ];
    let out = signer(
        &env,
        &[
            "sign",
            "--app-version",
            "1.2.3",
            "--pubkey",
            TAURI_NOPW_PUB,
            &file,
        ],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("key id 1EB3C18F2A60FAE9") && err.contains("key id 01BC1B8783BCAF39"),
        "{err}"
    );
    assert!(!Path::new(&format!("{file}.sig")).exists());
    // A wrong password, no key at all.
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY", TAURI_KEY),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "wrong"),
    ];
    assert!(
        !signer(&env, &["sign", "--app-version", "1.2.3", &file])
            .status
            .success()
    );
    assert!(
        !signer(&[], &["sign", "--app-version", "1.2.3", &file])
            .status
            .success()
    );
    // --app-version is required: installed apps refuse unversioned signatures.
    assert!(!signer(&env[..1], &["sign", &file]).status.success());
}

#[test]
fn generates_keys_it_signs_with() {
    let dir = tempfile::tempdir().unwrap();
    let file = tarball(dir.path());
    let key = dir.path().join("k/rehearsal.key");
    let key = key.to_str().unwrap();
    ok(&signer(&[], &["generate", "-p", "throwaway", "-w", key]));
    // Not again without --force.
    assert!(
        !signer(&[], &["generate", "-p", "throwaway", "-w", key])
            .status
            .success()
    );
    ok(&signer(
        &[],
        &["generate", "--force", "-p", "throwaway", "-w", key],
    ));
    let public = std::fs::read_to_string(format!("{key}.pub")).unwrap();
    // An existing .pub alone is refused too, before the password prompt.
    let other = dir.path().join("other.key");
    std::fs::write(dir.path().join("other.key.pub"), &public).unwrap();
    let out = signer(&[], &["generate", "-w", other.to_str().unwrap()]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("other.key.pub already exists"), "{err}");
    assert!(!other.exists());
    let env = [
        ("TAURI_SIGNING_PRIVATE_KEY_PATH", key),
        ("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", "throwaway"),
    ];
    ok(&signer(
        &env,
        &["sign", "--app-version", "1.2.3", "--pubkey", &public, &file],
    ));
    ok(&signer(
        &[],
        &[
            "verify",
            "--pubkey",
            &public,
            "--app-version",
            "1.2.3",
            &file,
        ],
    ));
}
