//! A pane's I/O: what pane-controller.ts asks the backend for (input,
//! resize, scrollback pages, uploads, file stats, drops), behind
//! [`PaneIo`] so views can be tested with [`RecordingIo`]. [`ClientPane`]
//! is the real one, over civet-client's `HostManager` on its tokio runtime.
//!
//! Async calls return a [`IoFuture`]: the work runs on the client's runtime,
//! the future is awaited on the GPUI thread. Errors are the backend's
//! message (`CmdError`'s display), as the TS's `reportError` shows them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use civet_client::events::ScrollbackPageView;
use civet_client::hosts::{DroppedFile, HostFile};
use civet_proto::{PaneId, ScrollbackQuery, TermSize};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;

use crate::client::Client;

/// A backend call in flight.
pub type IoFuture<T> = LocalBoxFuture<'static, Result<T, String>>;

/// Where a pane's input and requests go: the daemon (through civet-client's
/// `HostManager`) or a test double.
pub trait PaneIo: 'static {
    /// Send input bytes; returns the input seq (0 if nothing was sent).
    /// Synchronous: seq order is call order, so keystrokes stay in order
    /// (input-queue.ts's job in the Tauri app).
    fn write(&self, data: Vec<u8>) -> Result<u64, String>;
    /// Ask the daemon for this size (the daemon's record carries the
    /// answer).
    fn resize(&self, size: TermSize) -> IoFuture<()>;
    /// `fetch_scrollback`: older history (scrollback-pager.ts).
    fn fetch_scrollback(&self, query: ScrollbackQuery) -> IoFuture<ScrollbackPageView>;
    /// `upload_file`: store `data` as `name` in a fresh temp directory on
    /// the pane's host; its path there.
    fn upload_file(&self, name: String, data: Vec<u8>) -> IoFuture<String>;
    /// `stat_host_file`: the regular file at `path` (absolute, `~/…` or
    /// relative to `cwd`) on the pane's host.
    fn stat_host_file(&self, path: String, cwd: Option<String>) -> IoFuture<HostFile>;
    /// `prepare_file_drop`: local files made usable on the pane's host
    /// (uploaded to a remote one), one result per path.
    fn prepare_file_drop(&self, paths: Vec<String>) -> IoFuture<Vec<DroppedFile>>;
}

/// A pane's I/O through the `HostManager`.
#[derive(Debug)]
pub struct ClientPane {
    client: Client,
    host: String,
    pane: PaneId,
}

impl ClientPane {
    pub fn new(client: Client, host: String, pane: PaneId) -> Self {
        Self { client, host, pane }
    }

    /// Runs `f` on the client's runtime; the result on the GPUI thread.
    fn run<T, F, Fut>(&self, f: F) -> IoFuture<T>
    where
        T: Send + 'static,
        F: FnOnce(Client, String, PaneId) -> Fut,
        Fut: Future<Output = Result<T, civet_client::error::CmdError>> + Send + 'static,
    {
        let handle = self
            .client
            .rt
            .spawn(f(self.client.clone(), self.host.clone(), self.pane));
        async move {
            match handle.await {
                Ok(r) => r.map_err(|e| e.message),
                Err(e) => Err(e.to_string()),
            }
        }
        .boxed_local()
    }
}

impl PaneIo for ClientPane {
    fn write(&self, data: Vec<u8>) -> Result<u64, String> {
        self.client
            .hosts
            .write_input(&self.host, self.pane, data)
            .map_err(|e| e.message)
    }

    fn resize(&self, size: TermSize) -> IoFuture<()> {
        self.run(move |c, host, pane| async move { c.hosts.resize_pane(&host, pane, size).await })
    }

    fn fetch_scrollback(&self, query: ScrollbackQuery) -> IoFuture<ScrollbackPageView> {
        self.run(
            move |c, host, pane| async move { c.hosts.fetch_scrollback(&host, pane, query).await },
        )
    }

    fn upload_file(&self, name: String, data: Vec<u8>) -> IoFuture<String> {
        self.run(move |c, host, _| async move { c.hosts.upload_file(&host, name, data).await })
    }

    fn stat_host_file(&self, path: String, cwd: Option<String>) -> IoFuture<HostFile> {
        self.run(move |c, host, _| async move { c.hosts.stat_host_file(&host, path, cwd).await })
    }

    fn prepare_file_drop(&self, paths: Vec<String>) -> IoFuture<Vec<DroppedFile>> {
        self.run(move |c, host, _| async move { c.hosts.prepare_file_drop(&host, paths).await })
    }
}

/// Answers [`RecordingIo`] gives to `fetch_scrollback`.
pub type ScrollbackFn = Box<dyn Fn(&ScrollbackQuery) -> Result<ScrollbackPageView, String>>;

/// A [`PaneIo`] for tests: records what was sent and answers from canned
/// data.
#[derive(Default)]
pub struct RecordingIo {
    pub sent: RefCell<Vec<Vec<u8>>>,
    pub resizes: RefCell<Vec<TermSize>>,
    /// `fetch_scrollback` queries, in order.
    pub queries: RefCell<Vec<ScrollbackQuery>>,
    pub scrollback: RefCell<Option<ScrollbackFn>>,
    /// `upload_file` calls: (name, data). Uploads land in `/tmp/up/<name>`.
    pub uploads: RefCell<Vec<(String, Vec<u8>)>>,
    /// `stat_host_file` answers by path (anything else: `notFound`).
    pub files: RefCell<HashMap<String, HostFile>>,
    /// `stat_host_file` calls: (path, cwd).
    pub stats: RefCell<Vec<(String, Option<String>)>>,
    /// `prepare_file_drop` calls; local paths come back as they are.
    pub drops: RefCell<Vec<Vec<String>>>,
    /// Make `write` fail with this.
    pub write_error: RefCell<Option<String>>,
    /// Make `upload_file` fail with this.
    pub upload_error: RefCell<Option<String>>,
    /// Make `resize` fail with this.
    pub resize_error: RefCell<Option<String>>,
    pub writes_failed: Cell<usize>,
}

impl std::fmt::Debug for RecordingIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingIo")
            .field("sent", &self.sent.borrow().len())
            .finish_non_exhaustive()
    }
}

impl RecordingIo {
    /// Everything written, concatenated, as text.
    pub fn sent_text(&self) -> String {
        String::from_utf8_lossy(&self.sent.borrow().concat()).into_owned()
    }
}

impl PaneIo for RecordingIo {
    fn write(&self, data: Vec<u8>) -> Result<u64, String> {
        if let Some(e) = self.write_error.borrow().clone() {
            self.writes_failed.set(self.writes_failed.get() + 1);
            return Err(e);
        }
        let mut sent = self.sent.borrow_mut();
        sent.push(data);
        Ok(sent.len() as u64)
    }

    fn resize(&self, size: TermSize) -> IoFuture<()> {
        self.resizes.borrow_mut().push(size);
        let r = match self.resize_error.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        };
        async move { r }.boxed_local()
    }

    fn fetch_scrollback(&self, query: ScrollbackQuery) -> IoFuture<ScrollbackPageView> {
        let r = match &*self.scrollback.borrow() {
            Some(f) => f(&query),
            None => Err("no scrollback".into()),
        };
        self.queries.borrow_mut().push(query);
        async move { r }.boxed_local()
    }

    fn upload_file(&self, name: String, data: Vec<u8>) -> IoFuture<String> {
        let r = match self.upload_error.borrow().clone() {
            Some(e) => Err(e),
            None => Ok(format!("/tmp/up/{name}")),
        };
        self.uploads.borrow_mut().push((name, data));
        async move { r }.boxed_local()
    }

    fn stat_host_file(&self, path: String, cwd: Option<String>) -> IoFuture<HostFile> {
        let r = self
            .files
            .borrow()
            .get(&path)
            .cloned()
            .ok_or_else(|| format!("{path}: not found"));
        self.stats.borrow_mut().push((path, cwd));
        async move { r }.boxed_local()
    }

    fn prepare_file_drop(&self, paths: Vec<String>) -> IoFuture<Vec<DroppedFile>> {
        self.drops.borrow_mut().push(paths.clone());
        let files = paths
            .into_iter()
            .map(|p| DroppedFile {
                source: p.clone(),
                path: Some(p),
                error: None,
            })
            .collect();
        async move { Ok(files) }.boxed_local()
    }
}
