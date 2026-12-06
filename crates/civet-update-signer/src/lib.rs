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

/// Fails unless `sk`'s public key has the key id of `trusted` (base64 of
/// a public key file): the cheap check, with a message naming both ids.
/// [`sign_file`] also verifies the signature itself with `trusted`.
pub fn ensure_trusted(sk: &SecretKey, trusted: &str) -> Result<()> {
    let (own_id, trusted_id) = (key_id(&public_key_of(sk)?)?, key_id(trusted)?);
    ensure!(
        own_id == trusted_id,
        "the private key (key id {own_id}) is not the one the app trusts (key id {trusted_id}): \
         installed apps would refuse this update"
    );
    Ok(())
}

/// Signs `file` for `version` into `<file>.sig`; returns that path.
///
/// With `trusted` (base64 of the public key file the app trusts), the key
/// must be that key ([`ensure_trusted`]) and the signature must verify with
/// it. The `.sig` is written (through a temporary file) only once every
/// check passed, and an older `.sig` is removed first, so a failed run
/// leaves none behind.
pub fn sign_file(
    sk: &SecretKey,
    file: &Path,
    version: &str,
    trusted: Option<&str>,
) -> Result<PathBuf> {
    let out = signature_path(file);
    match fs::remove_file(&out) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("could not remove {}", out.display())),
    }
    if let Some(trusted) = trusted {
        ensure_trusted(sk, trusted)?;
    }
    let file_name = file
        .file_name()
        .with_context(|| format!("{} is not a file path", file.display()))?
        .to_string_lossy()
        .into_owned();
    let data = read(file)?;
    let sig = sign(sk, &data, &file_name, version)?;
    if let Some(trusted) = trusted {
        verify(&data, &sig, trusted, version)
            .context("the signature does not verify with the trusted public key")?;
    }
    write_replacing(&out, sig.as_bytes(), false)?;
    Ok(out)
}

/// `<path>.tmp-<pid>`, next to `path` (so a rename moves it into place).
fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp-{}", std::process::id()));
    PathBuf::from(name)
}

/// Writes `contents` to a temporary file next to `path` (owner-only when
/// `private`); returns its path, or removes it on failure.
fn write_temp(path: &Path, contents: &[u8], private: bool) -> Result<PathBuf> {
    use std::io::Write as _;
    #[cfg(not(unix))]
    let _ = private;
    let tmp = temp_path(path);
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        let mut f = options.open(&tmp)?;
        // The mode above only applies to a new file (a leftover temp file).
        #[cfg(unix)]
        if private {
            f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        }
        f.write_all(contents)?;
        f.sync_all()
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e).with_context(|| format!("could not write {}", tmp.display()))
        }
    }
}

/// Moves `tmp` over `path`, or removes it on failure.
fn rename_into_place(tmp: &Path, path: &Path) -> Result<()> {
    fs::rename(tmp, path).or_else(|e| {
        let _ = fs::remove_file(tmp);
        Err(e).with_context(|| format!("could not write {}", path.display()))
    })
}

/// Replaces `path` with `contents` all at once (temporary file + rename).
fn write_replacing(path: &Path, contents: &[u8], private: bool) -> Result<()> {
    let tmp = write_temp(path, contents, private)?;
    rename_into_place(&tmp, path)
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
pub struct GeneratedKey {
    /// For `TAURI_SIGNING_PRIVATE_KEY`.
    pub secret: String,
    /// For `updater::PRODUCTION_PUBKEY` / `CIVET_UPDATER_PUBKEY`.
    pub public: String,
}

impl std::fmt::Debug for GeneratedKey {
    // Never the secret key: an empty-password key can be used as it is.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedKey")
            .field("secret", &"<redacted>")
            .field("public", &self.public)
            .finish()
    }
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

/// `<path>.pub`, where [`save_key`] writes the public key.
pub fn public_key_path(path: &Path) -> PathBuf {
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    PathBuf::from(pub_path)
}

/// Fails if [`save_key`] would refuse to write `path` / `<path>.pub`
/// (either exists, without `force`), so callers can check before asking
/// for a password.
pub fn check_key_paths(path: &Path, force: bool) -> Result<()> {
    if !force {
        for p in [path, public_key_path(path).as_path()] {
            ensure!(
                !p.exists(),
                "{} already exists (--force replaces it)",
                p.display()
            );
        }
    }
    Ok(())
}

/// Writes `key` to `path` (owner-only) and `<path>.pub`, refusing to
/// replace either unless `force`. Both are written to temporary files
/// first and then renamed into place, so a failed write leaves the old pair.
pub fn save_key(key: &GeneratedKey, path: &Path, force: bool) -> Result<PathBuf> {
    let pub_path = public_key_path(path);
    check_key_paths(path, force)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    let secret_tmp = write_temp(path, key.secret.as_bytes(), true)?;
    let public_tmp = match write_temp(&pub_path, key.public.as_bytes(), false) {
        Ok(tmp) => tmp,
        Err(e) => {
            let _ = fs::remove_file(&secret_tmp);
            return Err(e);
        }
    };
    if let Err(e) = rename_into_place(&secret_tmp, path) {
        let _ = fs::remove_file(&public_tmp);
        return Err(e);
    }
    rename_into_place(&public_tmp, &pub_path)?;
    Ok(pub_path)
}

#[cfg(test)]
mod tests;
