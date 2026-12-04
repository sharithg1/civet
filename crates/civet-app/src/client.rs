//! The bridge to civet-client: the tokio runtime that runs the
//! `HostManager` (every host session, pane view and port forward), its
//! [`UiEvents`] delivered to the GPUI thread as [`UiEvent`]s, and the pane
//! I/O used by [`crate::terminal::TerminalView`].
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
use civet_client::events::{
    AgentAttentionEvent, BootstrapProgressEvent, ClipboardWrite, DaemonEventPayload, ForwardsEvent,
    HostStateEvent, PortsEvent, UiEvents,
};
use civet_client::hosts::{Connector, HostManager, ManagerConfig};
use civet_proto::{PaneId, TermSize};
use futures::channel::mpsc;

use crate::terminal::view::PaneIo;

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
    /// civetd), as the Tauri app builds it.
    pub fn ssh_connector(state_dir: &Path, resource_dir: Option<&Path>) -> SshConnector {
        let client_id = civetd::paths::load_or_create_client_id_file(
            state_dir,
            civetd::paths::GPUI_CLIENT_ID_FILE,
        )
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "client id not persisted; using an ephemeral one");
            civet_proto::ClientId::generate().expect("random client id")
        });
        let mut connector = SshConnector::new(client_id, resource_dir);
        if cfg!(debug_assertions) {
            connector.local_state_dir = Some(state_dir.to_path_buf());
            connector.remote_state_dir = Some(format!("~/{DEV_STATE_DIR_NAME}"));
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
        Rc::new(ClientPane {
            client: self.clone(),
            host: host.to_owned(),
            pane,
        })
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

/// A pane's input and resizes through the `HostManager`.
#[derive(Debug)]
struct ClientPane {
    client: Client,
    host: String,
    pane: PaneId,
}

impl PaneIo for ClientPane {
    fn write(&self, data: Vec<u8>) -> Result<u64, String> {
        // Synchronous: seq order is call order, so keystroke order holds
        // without the Tauri app's one-invoke-in-flight queue.
        self.client
            .hosts
            .write_input(&self.host, self.pane, data)
            .map_err(|e| e.to_string())
    }

    fn resize(&self, size: TermSize) {
        let client = self.client.clone();
        let (host, pane) = (self.host.clone(), self.pane);
        self.client.rt.spawn(async move {
            if let Err(e) = client.hosts.resize_pane(&host, pane, size).await {
                tracing::warn!(error = %e, "resize_pane failed");
            }
        });
    }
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
