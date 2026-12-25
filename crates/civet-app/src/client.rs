//! The bridge to civet-client: the tokio runtime that runs the
//! `HostManager` (every host session, pane view and port forward), its
//! [`UiEvents`] delivered to the GPUI thread as [`UiEvent`]s, and the pane
//! I/O used by [`crate::terminal::TerminalView`] (`terminal::io`).
//!
//! This is what the Tauri app's `lib.rs` (`TauriUi`, `run`) and
//! `commands.rs` do, minus the IPC: views call `HostManager` methods
//! directly (async ones on [`Client::rt`]).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use civet_client::batch::RecordSink;
use civet_client::connect::SshConnector;
use civet_client::error::CmdError;
use civet_client::events::{
    AgentAttentionEvent, BootstrapProgressEvent, ClipboardWrite, DaemonEventPayload, ForwardsEvent,
    HostStateEvent, PortsEvent, UiEvents,
};
use civet_client::hosts::{Connector, HostManager, ManagerConfig};
use civet_proto::PaneId;
use futures::channel::mpsc;

use crate::logic::attachments::{Attachment, AttachmentSource};
use crate::terminal::io::{ClientPane, PaneIo};

/// What the client core reports, on the GPUI thread.
#[derive(Debug)]
pub enum UiEvent {
    HostState(HostStateEvent),
    BootstrapProgress(BootstrapProgressEvent),
    Daemon(DaemonEventPayload),
    AgentAttention(AgentAttentionEvent),
    Clipboard(ClipboardWrite),
    Ports(PortsEvent),
    Forwards(ForwardsEvent),
    Notify { title: String, body: String },
}

/// [`UiEvents`] → a channel the GPUI thread reads.
#[derive(Debug)]
struct ChannelUi {
    tx: mpsc::UnboundedSender<UiEvent>,
    focused: Arc<AtomicBool>,
}

impl ChannelUi {
    fn send(&self, e: UiEvent) {
        let _ = self.tx.unbounded_send(e);
    }
}

impl UiEvents for ChannelUi {
    fn host_state(&self, e: HostStateEvent) {
        self.send(UiEvent::HostState(e));
    }
    fn bootstrap_progress(&self, e: BootstrapProgressEvent) {
        self.send(UiEvent::BootstrapProgress(e));
    }
    fn daemon_event(&self, e: DaemonEventPayload) {
        self.send(UiEvent::Daemon(e));
    }
    fn agent_attention(&self, e: AgentAttentionEvent) {
        self.send(UiEvent::AgentAttention(e));
    }
    fn window_focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }
    fn notify(&self, title: &str, body: &str) {
        self.send(UiEvent::Notify {
            title: title.to_owned(),
            body: body.to_owned(),
        });
    }
    fn clipboard(&self, write: ClipboardWrite) {
        self.send(UiEvent::Clipboard(write));
    }
    fn ports(&self, e: PortsEvent) {
        self.send(UiEvent::Ports(e));
    }
    fn forwards(&self, e: ForwardsEvent) {
        self.send(UiEvent::Forwards(e));
    }
}

/// The client core and its runtime.
#[derive(Clone)]
pub struct Client {
    pub hosts: HostManager,
    pub rt: tokio::runtime::Handle,
    /// Whether a window of the app is focused (no native notification then).
    pub focused: Arc<AtomicBool>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    /// A client on `rt` with `connector`; events arrive on the receiver.
    pub fn new(
        rt: tokio::runtime::Handle,
        connector: Arc<dyn Connector>,
        config: ManagerConfig,
    ) -> (Self, mpsc::UnboundedReceiver<UiEvent>) {
        let (tx, rx) = mpsc::unbounded();
        let focused = Arc::new(AtomicBool::new(false));
        let ui = Arc::new(ChannelUi {
            tx,
            focused: focused.clone(),
        });
        let hosts = HostManager::new(config, ui, connector, rt.clone());
        (Self { hosts, rt, focused }, rx)
    }

    /// The production connector (ssh bootstrap, QUIC / stdio tunnel, local
    /// civetd), with the desktop client id the Tauri app persisted
    /// (`client-id-desktop`), so the daemons see the same client.
    ///
    /// `shared` (debug builds, [`shared_daemons`]): attach only to the
    /// installed app's running daemons instead of the dev ones. The client
    /// id still comes from `state_dir` (the dev one), so the daemons see a
    /// second client next to the installed app, never the same one.
    pub fn ssh_connector(
        state_dir: &Path,
        resource_dir: Option<&Path>,
        shared: Option<&SharedDaemons>,
    ) -> SshConnector {
        let client_id = civetd::paths::load_or_create_client_id_file(
            state_dir,
            civetd::paths::DESKTOP_CLIENT_ID_FILE,
        )
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "client id not persisted; using an ephemeral one");
            civet_proto::ClientId::generate().expect("random client id")
        });
        let mut connector = SshConnector::new(client_id, resource_dir);
        if cfg!(debug_assertions) {
            apply_dev_settings(&mut connector, state_dir, shared);
        }
        connector
    }

    /// Runs `f(hosts)` (a `HostManager` call) on the client runtime and
    /// returns its result as a future any executor can await (GPUI's
    /// `cx.spawn`). A panicked or cancelled call becomes an `internal` error.
    ///
    /// ```ignore
    /// let host = host_id.to_owned();
    /// let list = client.call(move |h| async move { h.list_repos(&host).await });
    /// cx.spawn(async move |this, cx| { let repos = list.await; /* … */ })
    /// ```
    pub fn call<T, F, Fut>(
        &self,
        f: F,
    ) -> impl std::future::Future<Output = Result<T, civet_client::error::CmdError>>
    + 'static
    + use<T, F, Fut>
    where
        F: FnOnce(HostManager) -> Fut,
        Fut:
            std::future::Future<Output = Result<T, civet_client::error::CmdError>> + Send + 'static,
        T: Send + 'static,
    {
        let handle = self.rt.spawn(f(self.hosts.clone()));
        async move {
            handle.await.unwrap_or_else(|e| {
                Err(civet_client::error::CmdError::new(
                    "internal",
                    e.to_string(),
                ))
            })
        }
    }

    /// Makes `files` readable on `host` and returns their paths there, in
    /// order: a file on This Mac is used where it is, others (and pasted
    /// data) are uploaded. The first failure ends it, naming its file.
    pub fn upload_attachments(
        &self,
        host: &str,
        files: Vec<Attachment>,
    ) -> impl std::future::Future<Output = Result<Vec<String>, CmdError>> + 'static + use<> {
        let host = host.to_owned();
        self.call(move |h| async move {
            let mut out = Vec::with_capacity(files.len());
            for f in files {
                let sent = match f.source {
                    AttachmentSource::Local(path) => h
                        .prepare_file_drop(&host, vec![path.clone()])
                        .await
                        .and_then(|dropped| match dropped.into_iter().next() {
                            Some(d) if d.path.is_some() => Ok(d.path.unwrap_or_default()),
                            d => Err(CmdError::new(
                                "io",
                                d.and_then(|d| d.error)
                                    .unwrap_or_else(|| format!("could not read {path}")),
                            )),
                        }),
                    AttachmentSource::Bytes(data) => {
                        h.upload_file(&host, f.name.clone(), data.to_vec()).await
                    }
                };
                match sent {
                    Ok(path) => out.push(path),
                    Err(e) if e.message.starts_with(&f.name) => return Err(e),
                    Err(e) => {
                        return Err(CmdError::new(e.code, format!("{}: {}", f.name, e.message)));
                    }
                }
            }
            Ok(out)
        })
    }

    /// Attach `pane` on `host`: the returned receiver gets its channel
    /// messages (the first is a Full).
    pub async fn attach(
        &self,
        host: &str,
        pane: PaneId,
    ) -> Result<mpsc::UnboundedReceiver<Vec<u8>>, civet_client::error::CmdError> {
        let (tx, rx) = mpsc::unbounded();
        let sink: Arc<dyn RecordSink> = Arc::new(ChannelSink(tx));
        self.hosts.attach_pane(host, pane, sink).await?;
        Ok(rx)
    }

    /// The [`PaneIo`] of an attached pane.
    pub fn pane_io(&self, host: &str, pane: PaneId) -> Rc<dyn PaneIo> {
        Rc::new(ClientPane::new(self.clone(), host.to_owned(), pane))
    }
}

/// Channel messages of one pane → the view's receiver.
#[derive(Debug)]
struct ChannelSink(mpsc::UnboundedSender<Vec<u8>>);

impl RecordSink for ChannelSink {
    fn send(&self, message: Vec<u8>) -> bool {
        self.0.unbounded_send(message).is_ok()
    }
}

/// Debug builds' connector: the dev daemons (`state_dir` here, `~/.civet-dev`
/// on remotes, built from the workspace when missing), or with `shared` the
/// installed app's daemons, attach-only.
fn apply_dev_settings(c: &mut SshConnector, state_dir: &Path, shared: Option<&SharedDaemons>) {
    match shared {
        Some(s) => {
            c.local_state_dir = Some(s.local_state_dir.clone());
            c.remote_state_dir = None;
            c.dev_workspace = None;
            c.attach_only = true;
        }
        None => {
            c.local_state_dir = Some(state_dir.to_path_buf());
            c.remote_state_dir = Some(format!("~/{DEV_STATE_DIR_NAME}"));
            c.dev_workspace = dev_workspace();
        }
    }
}

/// `CIVET_DEV_SHARED_DAEMONS`: whether a debug build attaches to the daemons
/// the installed app uses (here and on SSH hosts) instead of running its
/// own, so it shows the same panes and threads. On by default in debug
/// builds without `CIVET_STATE_DIR`; `0` runs the dev build's own daemons.
/// Its desktop state (prefs, saved hosts, client id, logs) stays its own;
/// the thread metadata is copied from the installed app's once, at the
/// first start that shares, and never synced again (`models::shared_prefs`).
pub const SHARED_DAEMONS_ENV: &str = "CIVET_DEV_SHARED_DAEMONS";

/// The daemons a dev build shares ([`SHARED_DAEMONS_ENV`]). Remote hosts
/// always use their default `~/.civet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDaemons {
    /// The local daemon's state dir: `~/.civet`, or the absolute path the
    /// variable gives (e.g. a fixture's state dir, to try the mode in
    /// isolation).
    pub local_state_dir: PathBuf,
}

/// [`shared_daemons_from`] for this process. An error is a configuration
/// the app must not start with (see [`shared_daemons_from`]); without
/// `$HOME` there are no installed daemons to share.
pub fn shared_daemons(desktop_state_dir: &Path) -> Result<Option<SharedDaemons>, String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(None);
    };
    let scratch = std::env::var_os(civet_proto::ENV_STATE_DIR).is_some_and(|d| !d.is_empty());
    shared_daemons_from(
        cfg!(debug_assertions),
        std::env::var_os(SHARED_DAEMONS_ENV).as_deref(),
        scratch,
        &home,
        desktop_state_dir,
    )
}

/// Decides [`SHARED_DAEMONS_ENV`]. Release builds: always off (they are the
/// installed app). Debug builds: `0` = off (the dev build's own daemons);
/// an absolute path = that local state dir; any other value = `~/.civet`;
/// unset or empty = `~/.civet`, unless `scratch` (`CIVET_STATE_DIR` set:
/// scratch and fixture runs keep their own daemons unless asked).
/// An error when the desktop state dir is the daemons' dir: the dev build
/// would then use the installed app's client id (and take over its
/// connections) and write its prefs. The app then does not start at all
/// (falling back to its own daemons on that dir would be the same takeover).
pub fn shared_daemons_from(
    debug: bool,
    value: Option<&std::ffi::OsStr>,
    scratch: bool,
    home: &Path,
    desktop_state_dir: &Path,
) -> Result<Option<SharedDaemons>, String> {
    if !debug {
        return Ok(None);
    }
    let value = value.filter(|v| !v.is_empty());
    let local_state_dir = match value {
        Some(v) if v == "0" => return Ok(None),
        Some(v) if Path::new(v).is_absolute() => PathBuf::from(v),
        Some(_) => home.join(civet_proto::STATE_DIR_NAME),
        None if scratch => return Ok(None),
        None => home.join(civet_proto::STATE_DIR_NAME),
    };
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    if same(&local_state_dir, desktop_state_dir) {
        return Err(format!(
            "the desktop state dir {} is the shared daemons' dir; use a separate \
             CIVET_STATE_DIR (or none) so the installed app's client id and prefs stay its own",
            desktop_state_dir.display()
        ));
    }
    Ok(Some(SharedDaemons { local_state_dir }))
}

/// Debug builds: the checkout this binary was built from, where the
/// connector builds the remote daemons it lacks (`scripts/build-remote.sh`),
/// unless `CIVET_DEV_BUILD_DAEMONS=0` or the checkout is gone.
fn dev_workspace() -> Option<PathBuf> {
    if std::env::var_os("CIVET_DEV_BUILD_DAEMONS").is_some_and(|v| v == "0") {
        return None;
    }
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ws = ws.canonicalize().unwrap_or(ws);
    ws.join("scripts/build-remote.sh").is_file().then_some(ws)
}

/// State dir of debug builds (`~/.civet-dev`), as the Tauri app: a dev
/// build runs its own daemons next to the installed app.
pub const DEV_STATE_DIR_NAME: &str = ".civet-dev";

/// `$CIVET_STATE_DIR` if set, else `~/.civet-dev` in debug builds and
/// `~/.civet` in release builds (the Tauri app's `desktop_state_dir`).
pub fn state_dir() -> PathBuf {
    if !cfg!(debug_assertions)
        || std::env::var_os(civet_proto::ENV_STATE_DIR).is_some_and(|d| !d.is_empty())
    {
        return civetd::paths::default_state_dir();
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(DEV_STATE_DIR_NAME)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    fn parse_in(
        debug: bool,
        v: Option<&str>,
        scratch: bool,
        desktop: &str,
    ) -> Result<Option<SharedDaemons>, String> {
        shared_daemons_from(
            debug,
            v.map(OsStr::new),
            scratch,
            Path::new("/home/u"),
            Path::new(desktop),
        )
    }

    fn parse(debug: bool, v: Option<&str>, desktop: &str) -> Result<Option<SharedDaemons>, String> {
        parse_in(debug, v, false, desktop)
    }

    #[test]
    fn debug_builds_share_the_installed_daemons_by_default() {
        let dev = "/home/u/.civet-dev";
        let installed = Some(SharedDaemons {
            local_state_dir: PathBuf::from("/home/u/.civet"),
        });
        for v in [None, Some(""), Some("1"), Some("yes")] {
            assert_eq!(parse(true, v, dev), Ok(installed.clone()), "{v:?}");
        }
        // The isolated override.
        assert_eq!(parse(true, Some("0"), dev), Ok(None));
        // A given local dir (a fixture's), e.g. to try the mode in isolation.
        assert_eq!(
            parse(true, Some("/tmp/scratch/state"), dev),
            Ok(Some(SharedDaemons {
                local_state_dir: PathBuf::from("/tmp/scratch/state"),
            }))
        );
        // Release builds never: they are the installed app.
        for v in [None, Some("1"), Some("/tmp/x")] {
            assert_eq!(parse(false, v, "/home/u/.civet"), Ok(None), "{v:?}");
        }
    }

    /// Scratch and fixture runs (`CIVET_STATE_DIR`) keep their own daemons
    /// unless the variable asks for shared ones.
    #[test]
    fn scratch_runs_stay_isolated_unless_asked() {
        let s = "/tmp/s/state";
        assert_eq!(parse_in(true, None, true, s), Ok(None));
        assert_eq!(parse_in(true, Some(""), true, s), Ok(None));
        assert_eq!(parse_in(true, Some("0"), true, s), Ok(None));
        assert_eq!(
            parse_in(true, Some("/tmp/fixture/state"), true, s),
            Ok(Some(SharedDaemons {
                local_state_dir: PathBuf::from("/tmp/fixture/state"),
            }))
        );
    }

    /// Sharing the daemons' dir as the desktop state dir would share the
    /// installed app's client id and prefs: refused.
    #[test]
    fn shared_daemons_refuses_the_installed_desktop_state() {
        let err = parse(true, Some("1"), "/home/u/.civet").unwrap_err();
        assert!(err.contains("separate"), "{err}");
        assert!(parse(true, Some("/s/state"), "/s/state").is_err());
    }

    #[test]
    fn dev_settings_attach_to_the_installed_daemons_only_when_shared() {
        let fresh = || SshConnector::new(civet_proto::ClientId::generate().unwrap(), None);
        let dev_dir = Path::new("/home/u/.civet-dev");

        let mut own = fresh();
        apply_dev_settings(&mut own, dev_dir, None);
        assert_eq!(own.local_state_dir.as_deref(), Some(dev_dir));
        assert_eq!(own.remote_state_dir.as_deref(), Some("~/.civet-dev"));
        assert!(!own.attach_only);

        let shared = SharedDaemons {
            local_state_dir: PathBuf::from("/home/u/.civet"),
        };
        let mut c = fresh();
        apply_dev_settings(&mut c, dev_dir, Some(&shared));
        assert_eq!(c.local_state_dir, Some(shared.local_state_dir.clone()));
        assert_eq!(c.remote_state_dir, None, "the remote default, ~/.civet");
        assert_eq!(c.dev_workspace, None, "never builds or uploads a daemon");
        assert!(c.attach_only);
    }

    /// The client id comes from the desktop state dir, so a shared dev
    /// build is a second client of the daemons, never the installed app.
    #[test]
    fn shared_dev_build_keeps_its_own_client_id() {
        let installed = tempfile::tempdir().unwrap();
        let dev = tempfile::tempdir().unwrap();
        let shared = SharedDaemons {
            local_state_dir: installed.path().to_path_buf(),
        };
        let theirs = civetd::paths::load_or_create_client_id_file(
            installed.path(),
            civetd::paths::DESKTOP_CLIENT_ID_FILE,
        )
        .unwrap();
        let c = Client::ssh_connector(dev.path(), None, Some(&shared));
        assert_ne!(c.client_id, theirs);
        assert!(
            dev.path()
                .join(civetd::paths::DESKTOP_CLIENT_ID_FILE)
                .is_file()
        );
    }
}
