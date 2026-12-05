//! Signs Civet's update bundles the way `tauri signer sign` did, so the
//! installed apps (the Tauri builds' tauri-plugin-updater and the GPUI app's
//! `kit::updater`) keep accepting them.
//!
//! The format, as tauri-cli 2.12.3's `signer` writes it (same `minisign`
//! crate version, same calls):
//!
//! - keys: base64 of the minisign key *files*: the secret key box
//!   (`untrusted comment: rsign encrypted secret key`, scrypt-encrypted,
//!   possibly with an empty password) and the public key box
//!   (`untrusted comment: minisign public key: <KEY ID>`);
//! - the `.sig`: base64 (no trailing newline) of the minisign signature file
//!   with the untrusted comment `signature from tauri secret key`, a
//!   prehashed (`ED`, BLAKE2b-512) signature, and the trusted comment
//!   `timestamp:<unix secs>\tfile:<file name>\tversion:<app version>`.
//!
//! The trusted comment is covered by the global signature, and installed
//! GPUI apps refuse a bundle whose signed `version:` is not the one
//! `latest.json` announces (`kit::updater::verify_signature`,
//! `REQUIRE_SIGNED_VERSION`). [`verify`] makes the same checks, with
//! `minisign-verify` as kit does.

use std::fs;
use std::io::{IsTerminal as _, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minisign::{KeyPair, PublicKey, SecretKey, SecretKeyBox};

/// The signature file's untrusted comment, as the Tauri CLI writes it.
pub const UNTRUSTED_COMMENT: &str = "signature from tauri secret key";

/// Base64 of a minisign key or signature file → the file's text.
pub fn decode_box(what: &str, b64: &str) -> Result<String> {
    let bytes = STANDARD
        .decode(b64.trim())
        .with_context(|| format!("{what} is not base64"))?;
    String::from_utf8(bytes).with_context(|| format!("{what} is not text"))
}

/// The secret key from `private_key` (base64 of the secret key file, as
/// `TAURI_SIGNING_PRIVATE_KEY` holds it) and its password.
///
/// No password (`None`): asked for on a terminal, else the empty password,
/// as the Tauri CLI does (keys generated without a password are encrypted
/// with the empty one).
pub fn secret_key(private_key: &str, password: Option<String>) -> Result<SecretKey> {
    let text = decode_box("the private key", private_key)?;
    let sk_box = SecretKeyBox::from_string(&text).context("not a minisign secret key")?;
    let password = match password {
        Some(p) => Some(p),
        None if std::io::stdin().is_terminal() => None,
        None => Some(String::new()),
    };
    sk_box
        .into_secret_key(password)
        .context("could not decrypt the private key (wrong TAURI_SIGNING_PRIVATE_KEY_PASSWORD?)")
}

/// The public key of `sk`, as base64 of its key file (what
/// `updater::PRODUCTION_PUBKEY` and `CIVET_UPDATER_PUBKEY` hold).
pub fn public_key_of(sk: &SecretKey) -> Result<String> {
    let pk = PublicKey::from_secret_key(sk).context("could not derive the public key")?;
    encode_public_key(&pk)
}

fn encode_public_key(pk: &PublicKey) -> Result<String> {
    Ok(STANDARD.encode(
        pk.to_box()
            .context("could not encode the public key")?
            .to_string(),
    ))
}

/// The key id (`44AE40B86E006ADB` for the production key) of a public key
/// given as base64 of its key file.
pub fn key_id(public_key: &str) -> Result<String> {
    let text = decode_box("the public key", public_key)?;
    let pk = minisign::PublicKeyBox::from_string(&text)
        .and_then(|b| b.into_public_key())
        .context("not a minisign public key")?;
    Ok(pk
        .keynum()
        .iter()
        .rev()
        .map(|b| format!("{b:02X}"))
        .collect())
}

/// The trusted comment the Tauri CLI signs:
/// `timestamp:<secs>\tfile:<name>\tversion:<version>`.
pub fn trusted_comment(timestamp: u64, file_name: &str, version: &str) -> Result<String> {
    // One line of tab-separated fields: a value carrying a separator would
    // give a comment nothing can parse back.
    for (what, value) in [("file name", file_name), ("app version", version)] {
        ensure!(
            !value.contains(['\t', '\r', '\n']),
            "the {what} {value:?} contains a tab or newline"
        );
    }
    ensure!(!version.is_empty(), "the app version is empty");
    Ok(format!(
        "timestamp:{timestamp}\tfile:{file_name}\tversion:{version}"
    ))
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Signs `data` (the bundle `file_name`) for `version`: the `.sig` file's
/// contents. The signature is checked with the key's own public key, the way
/// installed apps check it ([`verify`]), before it is returned.
pub fn sign(sk: &SecretKey, data: &[u8], file_name: &str, version: &str) -> Result<String> {
    let comment = trusted_comment(unix_timestamp(), file_name, version)?;
    let pk = PublicKey::from_secret_key(sk).context("could not derive the public key")?;
    let sig_box = minisign::sign(Some(&pk), sk, data, Some(&comment), Some(UNTRUSTED_COMMENT))
        .context("signing failed")?;
    let sig = STANDARD.encode(sig_box.to_string());
    verify(data, &sig, &encode_public_key(&pk)?, version)
        .context("the new signature does not verify")?;
    Ok(sig)
}

/// `<file>.sig`, where the Tauri CLI (and scripts/latest-json.sh) put it.
pub fn signature_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".sig");
    PathBuf::from(name)
}

/// Signs `file` for `version` into `<file>.sig`; returns that path.
pub fn sign_file(sk: &SecretKey, file: &Path, version: &str) -> Result<PathBuf> {
    let file_name = file
        .file_name()
        .with_context(|| format!("{} is not a file path", file.display()))?
        .to_string_lossy()
        .into_owned();
    let data = read(file)?;
    let sig = sign(sk, &data, &file_name, version)?;
    let out = signature_path(file);
    fs::write(&out, sig).with_context(|| format!("could not write {}", out.display()))?;
    Ok(out)
}

fn read(file: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(file)
        .and_then(|mut f| f.read_to_end(&mut data))
        .with_context(|| format!("could not read {}", file.display()))?;
    Ok(data)
}

/// The `version:` field of a trusted comment.
pub fn signed_version(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .find_map(|field| field.strip_prefix("version:"))
}

/// Checks `data` against `signature` (the `.sig` text) and `public_key`
/// (base64 of the public key file) as installed GPUI apps do
/// (`kit::updater::verify_signature` with `REQUIRE_SIGNED_VERSION`): a
/// valid minisign signature (legacy ones allowed, as there) whose trusted
/// comment names `version`. Versions are compared as written (kit also
/// accepts a leading `v` and equal semver spellings).
pub fn verify(data: &[u8], signature: &str, public_key: &str, version: &str) -> Result<()> {
    let pk = minisign_verify::PublicKey::decode(&decode_box("the public key", public_key)?)
        .map_err(|e| anyhow::anyhow!("bad public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(&decode_box("the signature", signature)?)
        .map_err(|e| anyhow::anyhow!("bad signature: {e}"))?;
    pk.verify(data, &sig, true)
        .map_err(|e| anyhow::anyhow!("invalid signature: {e}"))?;
    match signed_version(sig.trusted_comment()) {
        Some(signed) if signed == version => Ok(()),
        Some(signed) => bail!("the signature is for version {signed}, not {version}"),
        None => bail!("the signature names no version (installed apps refuse it)"),
    }
}

/// Checks `file` against `<file>.sig` ([`verify`]).
pub fn verify_file(file: &Path, public_key: &str, version: &str) -> Result<()> {
    let sig_path = signature_path(file);
    let sig = fs::read_to_string(&sig_path)
        .with_context(|| format!("could not read {}", sig_path.display()))?;
    verify(&read(file)?, &sig, public_key, version)
}

/// A new key pair, as `tauri signer generate` makes it: the secret key
/// scrypt-encrypted with `password` (asked for on the terminal when
/// `None`; `Some("")` for no password), both base64 of their key files.
#[derive(Debug)]
pub struct GeneratedKey {
    /// For `TAURI_SIGNING_PRIVATE_KEY`.
    pub secret: String,
    /// For `updater::PRODUCTION_PUBKEY` / `CIVET_UPDATER_PUBKEY`.
    pub public: String,
}

pub fn generate(password: Option<String>) -> Result<GeneratedKey> {
    let KeyPair { pk, sk } =
        KeyPair::generate_encrypted_keypair(password).context("could not generate a key pair")?;
    let secret = STANDARD.encode(
        sk.to_box(None)
            .context("could not encode the secret key")?
            .to_string(),
    );
    Ok(GeneratedKey {
        secret,
        public: encode_public_key(&pk)?,
    })
}

/// Writes `key` to `path` (owner-only) and `<path>.pub`, refusing to
/// replace either unless `force`.
pub fn save_key(key: &GeneratedKey, path: &Path, force: bool) -> Result<PathBuf> {
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    let pub_path = PathBuf::from(pub_path);
    if !force {
        for p in [path, pub_path.as_path()] {
            ensure!(
                !p.exists(),
                "{} already exists (--force replaces it)",
                p.display()
            );
        }
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    write_private(path, &key.secret)?;
    fs::write(&pub_path, &key.public)
        .with_context(|| format!("could not write {}", pub_path.display()))?;
    Ok(pub_path)
}

fn write_private(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options
        .open(path)
        .with_context(|| format!("could not write {}", path.display()))?;
    // The mode above only applies to a new file.
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    f.write_all(contents.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests;
