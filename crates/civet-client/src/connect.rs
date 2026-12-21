//! The app's [`Connector`]: bootstrap over SSH (or a local `civetd`), then
//! QUIC with a 3 s connect timeout, falling back to the stdio tunnel when
//! UDP is blocked or when forced (docs/INTERFACES.md §6.5). With `Auto` the
//! session uses a [`FailoverDialer`], so it also fails over when UDP gets
//! blocked mid-session and moves back to QUIC once it works again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use civet_proto::{CertFingerprint, ClientId, SessionKey};
use civet_transport::{
    ClientSession, ClientSessionConfig, Dialer, FailoverConfig, FailoverDialer, LinkState,
    QuicClient, QuicClientConfig, QuicDialer, StreamDialer, TransportKind,
};
use civetd::bootstrap::{
    BUNDLED_DIST_DIR, BinarySource, BootstrapError, BootstrapOptions, BootstrapStep, Bootstrapped,
    SshTarget, attach_ssh, bootstrap_local_with, bootstrap_ssh, check_binary, open_local_tunnel,
    open_ssh_tunnel, sibling_civetd,
};
use civetd::paths::StatePaths;
use futures::future::BoxFuture;

use crate::error::CmdError;
use crate::events::{DaemonUpgrade, HostTarget, ProgressStep, TransportChoice};
use crate::hosts::{Connector, Established, Progress};

/// QUIC connect timeout before falling back to the tunnel.
pub const QUIC_DIAL_TIMEOUT: Duration = Duration::from_secs(3);

/// Client name in the hello.
pub const CLIENT_NAME: &str = "civet-desktop";

/// Bootstraps with `civetd::bootstrap` and dials.
#[derive(Debug, Clone)]
pub struct SshConnector {
    /// Stable per installation (`~/.civet/client-id-desktop`).
    pub client_id: ClientId,
    /// `civetd` for the local host; None = search (see [`find_local_civetd`]).
    pub local_civetd: Option<PathBuf>,
    /// State dir of the local daemon; None = its default (`~/.civet`).
    pub local_state_dir: Option<PathBuf>,
    /// State dir on remotes; None = the remote default (`~/.civet`).
    pub remote_state_dir: Option<String>,
    /// The app's bundled `civet-dist` resource dir (`civetd-<triple>` for
    /// Linux remotes and this Mac), searched first; None in tests / when the
    /// app has no resources (dev builds fall back to `$CIVET_DIST_DIR`,
    /// `~/.civet/dist` and the workspace `civetd`).
    pub bundled_dist: Option<PathBuf>,
    /// Dev builds: the workspace checkout the app was built from. Its
    /// `target/civet-dist` is searched last, and when no `civetd-<triple>` of
    /// this version is found for a remote, `scripts/build-remote.sh` builds
    /// one there and the bootstrap is retried. None = never build.
    pub dev_workspace: Option<PathBuf>,
    /// Attach only to a daemon that is already running (dev builds sharing
    /// the installed app's daemons, `CIVET_DEV_SHARED_DAEMONS`): read its
    /// `daemon.json` (locally, or with one read-only ssh call) and dial it.
    /// Never bootstraps, uploads, starts, upgrades or replaces a daemon, so
    /// `restart_daemon` (`replace`) is refused and no upgrade is offered.
    pub attach_only: bool,
    /// Attach-only: how long to wait for a running daemon to appear before
    /// failing (a daemon the installed app is restarting is briefly gone:
    /// a replace stops the old one, then starts the new one). A failed
    /// re-bootstrap is final, so this is what keeps the host connected
    /// across such a restart.
    pub attach_wait: Duration,
}

/// [`SshConnector::attach_wait`]'s default: a replace's stop and start
/// timeouts (5 s each, `civetd::daemon::bootstrap`).
pub const ATTACH_WAIT: Duration = Duration::from_secs(10);

/// How often an attach looks again while it waits: locally a file read,
/// remotely one more ssh call (over the shared ControlMaster).
const ATTACH_RETRY: Duration = Duration::from_millis(250);
const ATTACH_RETRY_REMOTE: Duration = Duration::from_secs(1);

impl SshConnector {
    /// A connector for the app: `bundled_dist` = `<resources>/civet-dist`.
    pub fn new(client_id: ClientId, resource_dir: Option<&Path>) -> Self {
        Self {
            client_id,
            local_civetd: None,
            local_state_dir: None,
            remote_state_dir: None,
            bundled_dist: resource_dir.map(|d| d.join(BUNDLED_DIST_DIR)),
            dev_workspace: None,
            attach_only: false,
            attach_wait: ATTACH_WAIT,
        }
    }

    /// Where to look for `civetd-<triple>` to upload: the bundled dir and the
    /// usual dev dirs ([`BinarySource::with_bundled`]), then the dev
    /// workspace's `target/civet-dist`.
    fn binary_source(&self) -> BinarySource {
        let chain = BinarySource::with_bundled(self.bundled_dist.clone());
        match &self.dev_workspace {
            Some(ws) => BinarySource::Search(vec![chain, BinarySource::Dir(dev_dist_dir(ws))]),
            None => chain,
        }
    }
}

/// `<workspace>/target/civet-dist`, where [`build_dev_daemon`] puts its
/// builds (`scripts/build-remote.sh`'s default output).
pub fn dev_dist_dir(workspace: &Path) -> PathBuf {
    workspace.join("target").join("civet-dist")
}

/// Lines of the build's output kept for the error message.
const BUILD_TAIL_LINES: usize = 12;

/// Dev builds: build `civetd-<triple>` of this version into
/// [`dev_dist_dir`] with `<workspace>/scripts/build-remote.sh` (cargo
/// zigbuild for Linux; needs zig and cargo-zigbuild). One build at a time;
/// a host that waited for another's build of the same triple reuses it.
/// The output goes to the log; the error carries its last lines.
pub async fn build_dev_daemon(workspace: &Path, triple: &str) -> Result<PathBuf, String> {
    use tokio::io::AsyncBufReadExt;

    static BUILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one_at_a_time = BUILD.lock().await;
    let out = dev_dist_dir(workspace);
    let built = out.join(format!("civetd-{triple}"));
    let current = |p: &Path| std::fs::read(p).is_ok_and(|d| check_binary(p, &d, triple).is_ok());
    if current(&built) {
        return Ok(built);
    }
    let script = workspace.join("scripts").join("build-remote.sh");
    tracing::info!(
        "building civetd {} for {triple} with {} (dev build)",
        civetd::VERSION,
        script.display()
    );
    let started = std::time::Instant::now();
    // `2>&1` through bash so the log keeps cargo's progress in order.
    let mut child = tokio::process::Command::new("bash")
        .arg("-c")
        .arg(r#""$0" "$@" 2>&1"#)
        .arg(&script)
        .arg("--out")
        .arg(&out)
        .arg(triple)
        .current_dir(workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", script.display()))?;
    let mut tail = std::collections::VecDeque::with_capacity(BUILD_TAIL_LINES);
    if let Some(stdout) = child.stdout.take() {
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::info!(target: "civet::dev_build", "{line}");
            if tail.len() == BUILD_TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("{}: {e}", script.display()))?;
    let tail = Vec::from(tail).join("\n");
    if !status.success() {
        return Err(format!(
            "building civetd for {triple} failed ({status}):\n{tail}"
        ));
    }
    if !current(&built) {
        return Err(format!(
            "{} built, but {} is not civetd {} for {triple}",
            script.display(),
            built.display(),
            civetd::VERSION
        ));
    }
    tracing::info!("built {} in {:.0?}", built.display(), started.elapsed());
    Ok(built)
}

fn step(s: BootstrapStep) -> ProgressStep {
    match s {
        BootstrapStep::Probe => ProgressStep::Probe,
        BootstrapStep::Upload => ProgressStep::Upload,
        BootstrapStep::Start => ProgressStep::Start,
        BootstrapStep::Resolve => ProgressStep::Resolve,
    }
}

/// `daemonBusy` for an incompatible daemon with live panes (the UI offers
/// "Restart daemon" = `restart_daemon`), else `bootstrap`.
fn bootstrap_err(e: BootstrapError) -> CmdError {
    match e {
        BootstrapError::IncompatibleDaemonBusy => CmdError::new(
            "daemonBusy",
            "the running civetd is incompatible with this app and has live panes; \
             restart the daemon to upgrade it (closes its panes)",
        ),
        BootstrapError::NoRunningDaemon(_) => {
            CmdError::bootstrap(format!("{e}; {ATTACH_ONLY_HINT}"))
        }
        other => CmdError::bootstrap(other.to_string()),
    }
}

/// Why an attach-only connector refuses `replace` (`restart_daemon`).
pub const ATTACH_ONLY_NO_RESTART: &str = "this dev build shares the installed Civet's daemons and \
     never restarts them (that would close their panes); restart the daemon from the installed \
     Civet, or run the dev build with CIVET_DEV_SHARED_DAEMONS=0 for its own daemons";

/// The error code of an attach that refused the daemon it found (another
/// protocol): final, never retried.
pub const ATTACH_REFUSED: &str = "attachRefused";

/// What to do when an attach finds no running daemon.
pub const ATTACH_ONLY_HINT: &str = "attach-only never starts a daemon: open the installed Civet \
     and connect this host there, or run the dev build with CIVET_DEV_SHARED_DAEMONS=0 for its \
     own daemons";

/// Checks a daemon found by an attach: its protocol must be one this build
/// speaks (an incompatible one is left alone, never replaced). A different
/// daemon version is fine: requests newer than the daemon are gated by
/// their `*_MIN_DAEMON_VERSION` as for any older daemon. Returns a note
/// for the progress line when the versions differ.
pub fn check_attached(info: &civet_proto::BootstrapInfo) -> Result<Option<String>, CmdError> {
    if !civet_proto::is_compatible(info.proto_version) {
        return Err(CmdError::new(
            ATTACH_REFUSED,
            format!(
                "the running civetd {} speaks protocol {}, which this build ({}) does not; \
             attach-only never replaces it",
                info.daemon_version,
                info.proto_version,
                civetd::VERSION
            ),
        ));
    }
    Ok((info.daemon_version != civetd::VERSION).then(|| {
        format!(
            "attached to civetd {} (this build is {}); left as it is",
            info.daemon_version,
            civetd::VERSION
        )
    }))
}

fn io_err(e: BootstrapError) -> std::io::Error {
    match e {
        BootstrapError::Io(e) => e,
        other => std::io::Error::other(other.to_string()),
    }
}

/// The bundled `civetd-<this triple>` in `dist`, if it is a binary of this
/// app's version for this platform.
pub fn bundled_local_civetd(dist: &Path) -> Option<PathBuf> {
    let p = dist.join(format!("civetd-{}", civetd::TARGET));
    let data = std::fs::read(&p).ok()?;
    match check_binary(&p, &data, civetd::TARGET) {
        Ok(()) => Some(p),
        Err(e) => {
            tracing::warn!("skipping bundled {}: {e}", p.display());
            None
        }
    }
}

/// Locate `civetd` for the local host: `$CIVET_CIVETD`, the app bundle's
/// `civet-dist/civetd-<triple>` (packaged app), next to this executable
/// (dev builds: the workspace `target/<profile>/civetd`), on `$PATH`, or
/// `~/.civet/bin/civetd`.
pub fn find_local_civetd(bundled_dist: Option<&Path>) -> Option<PathBuf> {
    let is_file = |p: &Path| p.is_file();
    if let Some(p) = std::env::var_os("CIVET_CIVETD").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = bundled_dist.and_then(bundled_local_civetd) {
        return Some(p);
    }
    if let Ok(p) = sibling_civetd()
        && is_file(&p)
    {
        return Some(p);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("civetd");
            if is_file(&p) {
                return Some(p);
            }
        }
    }
    let p = civetd::paths::StatePaths::new(civetd::paths::default_state_dir())
        .bin_dir()
        .join("civetd");
    is_file(&p).then_some(p)
}

/// Session config for this app.
pub fn session_config(key: SessionKey, client_id: ClientId) -> ClientSessionConfig {
    ClientSessionConfig::new(key, client_id, CLIENT_NAME, env!("CARGO_PKG_VERSION"))
}

/// Dial according to `choice`: `Quic` = QUIC only, `Ssh` = the tunnel only,
/// `Auto` = a [`FailoverDialer`] (QUIC first; the tunnel when UDP is blocked
/// at connect time or later; back to QUIC when it works again).
pub async fn dial(
    config: ClientSessionConfig,
    choice: TransportChoice,
    quic: Option<(std::net::SocketAddr, CertFingerprint)>,
    tunnel: Arc<dyn Dialer>,
    daemon_version: String,
    upgrade: Option<DaemonUpgrade>,
    progress: &Progress,
) -> Result<Established, CmdError> {
    let quic = match quic {
        Some((addr, fingerprint)) if choice != TransportChoice::Ssh => {
            progress(ProgressStep::Dial, Some(format!("QUIC {addr}")));
            let client = Arc::new(QuicClient::new(addr.is_ipv6())?);
            let mut cfg = QuicClientConfig::new(addr, fingerprint);
            cfg.connect_timeout = QUIC_DIAL_TIMEOUT;
            let dialer: Arc<dyn Dialer> = Arc::new(QuicDialer {
                client,
                config: cfg,
            });
            Some((addr, dialer))
        }
        _ => None,
    };
    let (dialer, what): (Arc<dyn Dialer>, String) = match (choice, quic) {
        (TransportChoice::Quic, Some((addr, q))) => (q, format!("QUIC to {addr}")),
        (TransportChoice::Auto, Some((addr, q))) => {
            let failover = FailoverConfig {
                primary_timeout: QUIC_DIAL_TIMEOUT,
                ..FailoverConfig::default()
            };
            (
                Arc::new(FailoverDialer::new(q, tunnel, failover)),
                format!("QUIC to {addr} (or the stdio tunnel)"),
            )
        }
        _ => (tunnel, "stdio tunnel".to_string()),
    };
    let (session, events) = ClientSession::connect(config, dialer)
        .await
        .map_err(|e| CmdError::transport(format!("{what}: {e}")))?;
    let transport = match &*session.link_state().borrow() {
        LinkState::Connected { transport, .. } => *transport,
        _ => TransportKind::Stream,
    };
    if choice == TransportChoice::Auto && transport == TransportKind::Stream {
        tracing::info!("QUIC unreachable; connected over the stdio tunnel");
        progress(
            ProgressStep::Fallback,
            Some("UDP unreachable; using the SSH tunnel".into()),
        );
    }
    Ok(Established {
        session,
        events,
        transport,
        daemon_version,
        // The failover dialer handles fallback and recovery itself, so the
        // choice is kept for re-bootstraps.
        choice,
        upgrade,
    })
}

impl SshConnector {
    /// Attach-only, SSH: [`attach_ssh`] (one read-only ssh call), then dial
    /// with the running daemon's own binary for the stdio tunnel. Within
    /// [`SshConnector::attach_wait`] it looks again when no daemon runs or
    /// the dial fails (a daemon being replaced still advertises the old one).
    async fn attach_remote(
        &self,
        target: SshTarget,
        choice: TransportChoice,
        progress: Progress,
    ) -> Result<Established, CmdError> {
        let mut opts = BootstrapOptions::new(target);
        opts.remote_state_dir = self.remote_state_dir.clone();
        let p = progress.clone();
        let on_step = move |s| p(step(s), None);
        let deadline = tokio::time::Instant::now() + self.attach_wait;
        let waiting = || tokio::time::Instant::now() < deadline;
        loop {
            let b = match attach_ssh(&opts, &on_step).await {
                Err(BootstrapError::NoRunningDaemon(_)) if waiting() => {
                    tokio::time::sleep(ATTACH_RETRY_REMOTE).await;
                    continue;
                }
                r => r.map_err(bootstrap_err)?,
            };
            let opts = opts.clone();
            let remote_binary = b.remote_binary.clone();
            let tunnel: Arc<dyn Dialer> = Arc::new(StreamDialer {
                factory: move || {
                    let opts = opts.clone();
                    let remote_binary = remote_binary.clone();
                    async move { open_ssh_tunnel(&opts, &remote_binary).await.map_err(io_err) }
                },
            });
            match self.dial_attached(b, choice, &progress, tunnel).await {
                Err(e) if e.code != ATTACH_REFUSED && waiting() => {
                    tracing::info!("attach failed ({}); looking again", e.message);
                    tokio::time::sleep(ATTACH_RETRY_REMOTE).await;
                }
                r => return r,
            }
        }
    }

    /// Attach-only, this Mac: the `daemon.json` of `local_state_dir` (default
    /// `~/.civet`); the stream link is its unix socket (what `civetd
    /// stdio-tunnel` relays to), so no `civetd` binary runs at all. Within
    /// [`SshConnector::attach_wait`] it waits for a `daemon.json` and looks
    /// again when the dial fails (a daemon being replaced still advertises
    /// the old one for a moment).
    async fn attach_local(
        &self,
        choice: TransportChoice,
        progress: Progress,
    ) -> Result<Established, CmdError> {
        let dir = self
            .local_state_dir
            .clone()
            .unwrap_or_else(civetd::paths::default_state_dir);
        let paths = StatePaths::new(&dir);
        progress(ProgressStep::Probe, Some(dir.display().to_string()));
        let read = || {
            std::fs::read_to_string(paths.daemon_json())
                .ok()
                .and_then(|s| civet_proto::BootstrapInfo::from_json_line(&s).ok())
        };
        let deadline = tokio::time::Instant::now() + self.attach_wait;
        let waiting = || tokio::time::Instant::now() < deadline;
        loop {
            let Some(info) = read() else {
                if waiting() {
                    tokio::time::sleep(ATTACH_RETRY).await;
                    continue;
                }
                return Err(bootstrap_err(BootstrapError::NoRunningDaemon(format!(
                    "{}: no daemon.json (is the installed Civet running?)",
                    dir.display()
                ))));
            };
            let b = Bootstrapped {
                dial_addr: std::net::SocketAddr::from(([127, 0, 0, 1], info.udp_port)),
                info,
                remote_binary: String::new(),
                installed: false,
            };
            let sock = paths.socket();
            let tunnel: Arc<dyn Dialer> = Arc::new(StreamDialer {
                factory: move || tokio::net::UnixStream::connect(sock.clone()),
            });
            match self.dial_attached(b, choice, &progress, tunnel).await {
                Err(e) if e.code != ATTACH_REFUSED && waiting() => {
                    tracing::info!("attach failed ({}); looking again", e.message);
                    tokio::time::sleep(ATTACH_RETRY).await;
                }
                r => return r,
            }
        }
    }

    /// Dial a daemon found by an attach: never with an upgrade offer. A
    /// daemon of another protocol is refused ([`ATTACH_REFUSED`], never
    /// retried).
    async fn dial_attached(
        &self,
        b: Bootstrapped,
        choice: TransportChoice,
        progress: &Progress,
        tunnel: Arc<dyn Dialer>,
    ) -> Result<Established, CmdError> {
        if let Some(note) = check_attached(&b.info)? {
            tracing::warn!("{note}");
            progress(ProgressStep::Probe, Some(note));
        }
        dial(
            session_config(b.info.session_key.clone(), self.client_id),
            choice,
            Some((b.dial_addr, b.info.cert_fingerprint)),
            tunnel,
            b.info.daemon_version.clone(),
            None,
            progress,
        )
        .await
        .map_err(|e| {
            CmdError::new(
                e.code,
                format!(
                    "{} (attaching to the running civetd {}; if it has stopped, {ATTACH_ONLY_HINT})",
                    e.message, b.info.pid
                ),
            )
        })
    }

    async fn connect_ssh(
        &self,
        target: SshTarget,
        choice: TransportChoice,
        replace: bool,
        progress: Progress,
    ) -> Result<Established, CmdError> {
        let mut opts = BootstrapOptions::new(target);
        opts.binary = self.binary_source();
        opts.replace = replace;
        opts.remote_state_dir = self.remote_state_dir.clone();
        let p = progress.clone();
        let on_step = move |s| p(step(s), None);
        let b: Bootstrapped = match bootstrap_ssh(&opts, &on_step).await {
            Err(e) => {
                // A dev build has no civetd of its version for the remote
                // (stale `~/.civet/dist` after a version bump, or none
                // built yet): build it from the workspace and retry.
                let (Some(ws), Some(triple)) = (&self.dev_workspace, e.missing_binary_triple())
                else {
                    return Err(bootstrap_err(e));
                };
                tracing::warn!("{e}; building it from the workspace");
                progress(
                    ProgressStep::Upload,
                    Some(format!(
                        "Building civetd {} for {triple} (dev build; the first build takes a few minutes)",
                        civetd::VERSION
                    )),
                );
                build_dev_daemon(ws, triple)
                    .await
                    .map_err(|why| CmdError::bootstrap(format!("{e}\n\n{why}")))?;
                bootstrap_ssh(&opts, &on_step).await
            }
            ok => ok,
        }
        .map_err(bootstrap_err)?;
        let remote_binary = b.remote_binary.clone();
        let tunnel = Arc::new(StreamDialer {
            factory: move || {
                let opts = opts.clone();
                let remote_binary = remote_binary.clone();
                async move { open_ssh_tunnel(&opts, &remote_binary).await.map_err(io_err) }
            },
        });
        dial(
            session_config(b.info.session_key.clone(), self.client_id),
            choice,
            Some((b.dial_addr, b.info.cert_fingerprint)),
            tunnel,
            b.info.daemon_version.clone(),
            DaemonUpgrade::from_bootstrap(&b.info),
            &progress,
        )
        .await
    }

    async fn connect_local(
        &self,
        choice: TransportChoice,
        replace: bool,
        progress: Progress,
    ) -> Result<Established, CmdError> {
        let civetd = self
            .local_civetd
            .clone()
            .or_else(|| find_local_civetd(self.bundled_dist.as_deref()))
            .ok_or_else(|| {
                CmdError::bootstrap(
                    "civetd not found: set CIVET_CIVETD, put civetd next to the app or on PATH",
                )
            })?;
        progress(ProgressStep::Start, Some(civetd.display().to_string()));
        let state_dir = self.local_state_dir.clone();
        let b = bootstrap_local_with(&civetd, state_dir.as_deref(), replace)
            .await
            .map_err(bootstrap_err)?;
        let tunnel = Arc::new(StreamDialer {
            factory: move || {
                let civetd = civetd.clone();
                let state_dir = state_dir.clone();
                async move {
                    open_local_tunnel(&civetd, state_dir.as_deref())
                        .await
                        .map_err(io_err)
                }
            },
        });
        dial(
            session_config(b.info.session_key.clone(), self.client_id),
            choice,
            Some((b.dial_addr, b.info.cert_fingerprint)),
            tunnel,
            b.info.daemon_version.clone(),
            DaemonUpgrade::from_bootstrap(&b.info),
            &progress,
        )
        .await
    }
}

impl Connector for SshConnector {
    fn connect<'a>(
        &'a self,
        target: &'a HostTarget,
        choice: TransportChoice,
        replace: bool,
        progress: Progress,
    ) -> BoxFuture<'a, Result<Established, CmdError>> {
        Box::pin(async move {
            if self.attach_only {
                if replace {
                    return Err(CmdError::bootstrap(ATTACH_ONLY_NO_RESTART));
                }
                return match target {
                    HostTarget::Ssh {
                        destination,
                        port,
                        extra_args,
                    } => {
                        let t = SshTarget {
                            destination: destination.trim().to_string(),
                            port: *port,
                            extra_args: extra_args.clone(),
                        };
                        self.attach_remote(t, choice, progress).await
                    }
                    HostTarget::Local => self.attach_local(choice, progress).await,
                };
            }
            match target {
                HostTarget::Ssh {
                    destination,
                    port,
                    extra_args,
                } => {
                    let t = SshTarget {
                        destination: destination.trim().to_string(),
                        port: *port,
                        extra_args: extra_args.clone(),
                    };
                    self.connect_ssh(t, choice, replace, progress).await
                }
                HostTarget::Local => self.connect_local(choice, replace, progress).await,
            }
        })
    }

    fn refuses_replace(&self) -> Option<&'static str> {
        self.attach_only.then_some(ATTACH_ONLY_NO_RESTART)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str, proto: u32) -> civet_proto::BootstrapInfo {
        civet_proto::BootstrapInfo::from_json_line(&format!(
            "{{\"civet_bootstrap\":1,\"daemon_version\":\"{version}\",\"proto_version\":{proto},\
             \"udp_port\":60001,\"session_key\":\"{k}\",\"cert_fingerprint\":\"{k}\",\"pid\":1}}",
            k = "ab".repeat(32)
        ))
        .unwrap()
    }

    /// An attach takes any daemon of a protocol this build speaks (noting a
    /// different version) and refuses, never replaces, any other.
    #[test]
    fn attached_daemon_checks() {
        let proto = civet_proto::PROTOCOL_VERSION;
        assert_eq!(check_attached(&info(civetd::VERSION, proto)).unwrap(), None);
        let note = check_attached(&info("0.0.1", proto)).unwrap().unwrap();
        assert!(
            note.contains("civetd 0.0.1") && note.contains(civetd::VERSION),
            "{note}"
        );
        let err = check_attached(&info(civetd::VERSION, proto + 1)).unwrap_err();
        assert!(err.message.contains("never replaces"), "{}", err.message);
    }

    /// Attach-only refuses `replace` up front, and a normal connector never.
    #[test]
    fn attach_only_refuses_replace() {
        use crate::hosts::Connector as _;
        let mut c = SshConnector::new(ClientId::generate().unwrap(), None);
        assert_eq!(c.refuses_replace(), None);
        c.attach_only = true;
        assert_eq!(c.refuses_replace(), Some(ATTACH_ONLY_NO_RESTART));
        let err = futures::executor::block_on(c.connect(
            &HostTarget::Local,
            TransportChoice::Auto,
            true,
            Arc::new(|_, _| {}),
        ))
        .err()
        .unwrap();
        assert_eq!(err.message, ATTACH_ONLY_NO_RESTART);
    }

    #[test]
    fn busy_daemon_maps_to_daemon_busy() {
        assert_eq!(
            bootstrap_err(BootstrapError::IncompatibleDaemonBusy).code,
            "daemonBusy"
        );
        assert_eq!(
            bootstrap_err(BootstrapError::Timeout("ssh probe")).code,
            "bootstrap"
        );
    }

    #[test]
    fn bundled_local_civetd_requires_a_matching_binary() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(bundled_local_civetd(dir.path()), None, "missing");
        let p = dir.path().join(format!("civetd-{}", civetd::TARGET));
        std::fs::write(&p, b"not a binary").unwrap();
        assert_eq!(bundled_local_civetd(dir.path()), None, "wrong file");
        let c = SshConnector::new(ClientId::generate().unwrap(), Some(Path::new("/res")));
        assert_eq!(c.bundled_dist, Some(PathBuf::from("/res/civet-dist")));
    }

    /// A dev build searches the workspace's `target/civet-dist` last.
    #[test]
    fn dev_workspace_dist_is_searched_last() {
        let mut c = SshConnector::new(ClientId::generate().unwrap(), None);
        assert!(!c.binary_source().describe().contains("/ws/"));
        c.dev_workspace = Some(PathBuf::from("/ws"));
        let described = c.binary_source().describe();
        assert!(
            described.ends_with(", then dir /ws/target/civet-dist"),
            "{described}"
        );
    }

    fn fake_workspace(script: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let ws = tempfile::tempdir().unwrap();
        let path = ws.path().join("scripts/build-remote.sh");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        ws
    }

    /// A failed build's error ends with the script's last output lines
    /// (stderr included), and the script gets `--out <dist> <triple>`.
    #[tokio::test]
    async fn dev_build_failure_reports_the_output() {
        let ws = fake_workspace(r#"echo "args: $*"; echo "zig not found" >&2; exit 3"#);
        let err = build_dev_daemon(ws.path(), "aarch64-unknown-linux-musl")
            .await
            .unwrap_err();
        let dist = dev_dist_dir(ws.path());
        assert!(
            err.contains(&format!(
                "args: --out {} aarch64-unknown-linux-musl",
                dist.display()
            )),
            "{err}"
        );
        assert!(err.ends_with("zig not found"), "{err}");
    }

    /// A build that leaves no binary of this version is an error, too.
    #[tokio::test]
    async fn dev_build_must_produce_a_current_binary() {
        let ws = fake_workspace(r#"mkdir -p "$2" && echo junk > "$2/civetd-$3""#);
        let err = build_dev_daemon(ws.path(), "x86_64-unknown-linux-musl")
            .await
            .unwrap_err();
        assert!(err.contains("is not civetd"), "{err}");
    }
}
