//! `civet-update-signer`: signs the app's update bundles for
//! scripts/bundle.sh, in place of `tauri signer sign` (same keys, same
//! environment variables, same `.sig` format). See docs/RELEASING.md.
//!
//!   civet-update-signer sign --app-version 0.12.0 Civet_0.12.0_macos-aarch64.app.tar.gz
//!   civet-update-signer verify --pubkey <base64> --app-version 0.12.0 <file>
//!   civet-update-signer generate -w ~/.tauri/civet-updater.key

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Signs Civet's update bundles (the Tauri updater's minisign format)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign FILE into FILE.sig, binding it to --app-version.
    Sign {
        /// The private key: base64 of the minisign secret key file (as
        /// `tauri signer generate` writes it), or a path to that file.
        #[arg(
            short = 'k',
            long,
            env = "TAURI_SIGNING_PRIVATE_KEY",
            hide_env_values = true
        )]
        private_key: Option<String>,
        /// A file holding the private key (wins over --private-key).
        #[arg(short = 'f', long, env = "TAURI_SIGNING_PRIVATE_KEY_PATH")]
        private_key_path: Option<PathBuf>,
        /// The private key's password (unset: asked for on a terminal, else
        /// the empty password).
        #[arg(
            short,
            long,
            env = "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
            hide_env_values = true
        )]
        password: Option<String>,
        /// The version the bundle installs, signed into the trusted comment
        /// (installed apps refuse a bundle announced under another version).
        #[arg(long)]
        app_version: String,
        /// Also require the signature to verify with this public key (base64
        /// of the key file): the one the bundled app trusts.
        #[arg(long)]
        pubkey: Option<String>,
        /// The file to sign (the .app.tar.gz).
        file: PathBuf,
    },
    /// Check FILE against FILE.sig as installed apps do.
    Verify {
        /// The public key (base64 of the key file).
        #[arg(long)]
        pubkey: String,
        /// The version the signature must name.
        #[arg(long)]
        app_version: String,
        file: PathBuf,
    },
    /// Generate a key pair: PATH (the private key, for
    /// TAURI_SIGNING_PRIVATE_KEY) and PATH.pub (the public key).
    Generate {
        /// Where to write the private key.
        #[arg(short, long)]
        write_keys: PathBuf,
        /// The private key's password; asked for when unset, `-p ''` for none.
        #[arg(short, long)]
        password: Option<String>,
        /// Replace existing key files.
        #[arg(short, long)]
        force: bool,
    },
}

fn private_key(key: Option<String>, path: Option<PathBuf>) -> Result<String> {
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p)
            .with_context(|| format!("could not read the private key file {}", p.display()))
    };
    if let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) {
        return read(&path);
    }
    match key.filter(|k| !k.trim().is_empty()) {
        // `tauri build` also took a path here (`tauri signer sign` did not).
        Some(key) if std::path::Path::new(&key).is_file() => read(std::path::Path::new(&key)),
        Some(key) => Ok(key),
        None => {
            bail!("no private key: set TAURI_SIGNING_PRIVATE_KEY or TAURI_SIGNING_PRIVATE_KEY_PATH")
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Sign {
            private_key: key,
            private_key_path,
            password,
            app_version,
            pubkey,
            file,
        } => {
            let sk =
                civet_update_signer::secret_key(&private_key(key, private_key_path)?, password)?;
            let own = civet_update_signer::public_key_of(&sk)?;
            if let Some(trusted) = &pubkey {
                let (own_id, trusted_id) = (
                    civet_update_signer::key_id(&own)?,
                    civet_update_signer::key_id(trusted)?,
                );
                if own_id != trusted_id {
                    bail!(
                        "the private key (key id {own_id}) is not the one the app trusts (key id {trusted_id}): \
                         installed apps would refuse this update"
                    );
                }
            }
            let sig = civet_update_signer::sign_file(&sk, &file, &app_version)
                .with_context(|| format!("could not sign {}", file.display()))?;
            if let Some(trusted) = &pubkey {
                civet_update_signer::verify_file(&file, trusted, &app_version)
                    .context("the signature does not verify with the trusted public key")?;
            }
            println!("{}", sig.display());
        }
        Command::Verify {
            pubkey,
            app_version,
            file,
        } => {
            civet_update_signer::verify_file(&file, &pubkey, &app_version)
                .with_context(|| format!("{} does not verify", file.display()))?;
            println!(
                "{}: valid signature for version {app_version} (key id {})",
                file.display(),
                civet_update_signer::key_id(&pubkey)?
            );
        }
        Command::Generate {
            write_keys,
            password,
            force,
        } => {
            if !force && write_keys.exists() {
                bail!(
                    "{} already exists (--force replaces it)",
                    write_keys.display()
                );
            }
            let key = civet_update_signer::generate(password)?;
            let pub_path = civet_update_signer::save_key(&key, &write_keys, force)?;
            println!(
                "private key: {} (keep it secret, and a backup)",
                write_keys.display()
            );
            println!(
                "public key:  {} (key id {})",
                pub_path.display(),
                civet_update_signer::key_id(&key.public)?
            );
            println!("{}", key.public);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("civet-update-signer: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
