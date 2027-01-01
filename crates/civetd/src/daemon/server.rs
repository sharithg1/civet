//! Per-connection wiring: hello / resume, control RPC → `SessionManager`,
//! screen streams per subscription, input, acks, scrollback, events.
//!
//! The same code serves QUIC connections and stream links (unix socket /
//! `civetd stdio-tunnel`); only `civet-transport` knows the difference.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use civet_proto::{
    ClientId, ClientMessage, ControlRequest, ControlResponse, DaemonInfo, ErrorCode, Event,
    HelloReject, InputMessage, PROTOCOL_VERSION, PaneId, RejectReason, Request, Response,
    ResumeToken, RpcError, ScreenAck, ServerHello, ServerMessage, SessionKey, now_ms,
};
use civet_session::{InputOutcome, PaneOutput, SessionManager, Subscription};
use civet_transport::{ServerConnection, ServerIncoming, ServerSender, close_code};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

/// How long a disconnected client's resume state (subscriptions, retained
/// snapshots, applied input seqs) is kept.
pub const RESUME_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Pause between attempts when screen updates for a pane keep failing to
/// encode (multiplied by the number of consecutive failures, capped).
const ENCODE_RETRY_PAUSE: Duration = Duration::from_millis(100);

/// How long shutdown waits for a client to take its `Goodbye` before it
/// closes the connection anyway.
const GOODBYE_WAIT: Duration = Duration::from_millis(1500);

/// The whole of `Server::goodbye_all` (goodbyes to installed connections,
/// and to connections still in their hello) ends this long after it starts.
const SHUTDOWN_GOODBYE_DEADLINE: Duration = Duration::from_secs(3);

/// Extra time `goodbye_all` gives a connection whose hello finished just
/// before the deadline to close after its own goodbye ran out of time.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(100);

// The supervisor SIGKILLs a daemon that has not exited within STOP_TIMEOUT,
// skipping pane shutdown and the daemon.json / socket cleanup: leave it room.
const _: () = assert!(
    SHUTDOWN_GOODBYE_DEADLINE.as_millis() + SHUTDOWN_GRACE.as_millis() + 1000
        <= super::bootstrap::STOP_TIMEOUT.as_millis(),
    "goodbye_all must end well within the supervisor's STOP_TIMEOUT"
);

/// Daemon-wide state shared by every connection.
pub(crate) struct Server {
    pub sessions: SessionManager,
    pub key: SessionKey,
    pub instance_id: u64,
    pub started_at_ms: u64,
    pub hostname: String,
    pub resume_ttl: Duration,
    clients: Mutex<HashMap<ClientId, ClientState>>,
    ports: Arc<super::ports::PortWatcher>,
    stats: Arc<super::stats::StatsSampler>,
    usage: Arc<super::usage::UsageScanner>,
    /// Set once when shutdown begins (under the clients lock).
    shutdown: OnceLock<Shutdown>,
    /// Connections past the shutting-down check but not installed yet.
    hellos_in_flight: watch::Sender<usize>,
    next_conn: AtomicU64,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("instance_id", &self.instance_id)
            .field("clients", &self.lock().len())
            .finish_non_exhaustive()
    }
}

/// Per-client state; survives disconnects for `resume_ttl`.
struct ClientState {
    token: ResumeToken,
    prev_token: Option<ResumeToken>,
    /// Id of the newest connection that was granted this state.
    conn_id: u64,
    subs: HashMap<PaneId, Subscription>,
    conn: Option<ConnSlot>,
    disconnected_at: Option<Instant>,
}

/// The live connection of a client.
struct ConnSlot {
    id: u64,
    sender: ServerSender,
    /// Dropping a stop sender ends that pane's screen task.
    screen_tasks: HashMap<PaneId, oneshot::Sender<()>>,
    event_task: AbortHandle,
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.event_task.abort();
    }
}

/// What a request handler needs to know about its connection.
#[derive(Clone)]
struct ConnCtx {
    client: ClientId,
    conn_id: u64,
    sender: ServerSender,
    /// The client knows chats ([`civet_proto::CHAT_MIN_CLIENT_VERSION`]).
    chats_ok: bool,
    /// Messages and other commands for chats: they take effect in the order
    /// the client sent them ([`Server::chat_commands`]).
    chat_commands: mpsc::UnboundedSender<ControlRequest>,
}

impl Server {
    pub fn new(
        sessions: SessionManager,
        key: SessionKey,
        instance_id: u64,
        hostname: String,
    ) -> Self {
        Self {
            ports: super::ports::PortWatcher::new(sessions.clone()),
            stats: super::stats::StatsSampler::new(sessions.clone()),
            usage: super::usage::UsageScanner::new(sessions.clone()),
            sessions,
            key,
            instance_id,
            started_at_ms: now_ms(),
            hostname,
            resume_ttl: RESUME_TTL,
            clients: Mutex::new(HashMap::new()),
            shutdown: OnceLock::new(),
            hellos_in_flight: watch::channel(0).0,
            next_conn: AtomicU64::new(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<ClientId, ClientState>> {
        self.clients.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.get().is_some()
    }

    /// Count a new connection as in flight unless shutdown began. Checked
    /// under the clients lock, which `goodbye_all` flags shutdown under, so
    /// every connection that gets past here is either seen by `goodbye_all`
    /// or waited for by it.
    fn begin_hello(&self) -> Option<HelloGuard<'_>> {
        let _clients = self.lock();
        if self.is_shutting_down() {
            return None;
        }
        self.hellos_in_flight.send_modify(|n| *n += 1);
        Some(HelloGuard(&self.hellos_in_flight))
    }

    pub fn daemon_info(&self) -> DaemonInfo {
        DaemonInfo {
            daemon_version: crate::VERSION.into(),
            proto_version: PROTOCOL_VERSION,
            pid: std::process::id(),
            instance_id: self.instance_id,
            started_at_ms: self.started_at_ms,
            hostname: self.hostname.clone(),
        }
    }

    /// Serve one authenticated connection until it ends.
    pub async fn handle_connection(self: Arc<Self>, sc: ServerConnection) {
        let hello = sc.hello().clone();
        let client = hello.client_id;
        let Some(in_flight) = self.begin_hello() else {
            sc.reject(HelloReject::new(
                RejectReason::ShuttingDown,
                "daemon is shutting down",
            ))
            .await;
            return;
        };
        let token = match ResumeToken::generate() {
            Ok(t) => t,
            Err(e) => {
                tracing::error!(error = %e, "cannot generate resume token");
                return;
            }
        };
        // Subscribe before the hello goes out so no event is missed.
        let events = self.sessions.subscribe_events();
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let kind = sc.kind();
        let remote = sc.remote_addr();

        let (resumed, resumed_subscriptions, old_conn) = {
            let mut clients = self.lock();
            let resumable = match (clients.get(&client), &hello.resume) {
                (Some(st), Some(tok)) => {
                    st.token.ct_eq(tok) || st.prev_token.as_ref().is_some_and(|p| p.ct_eq(tok))
                }
                _ => false,
            };
            if resumable {
                let st = clients.get_mut(&client).expect("checked above");
                let old = st.conn.take();
                st.prev_token = Some(std::mem::replace(&mut st.token, token.clone()));
                st.conn_id = conn_id;
                st.disconnected_at = None;
                // Drop subscriptions of panes that are gone meanwhile.
                st.subs
                    .retain(|pane, _| self.sessions.pane_info(*pane).is_ok());
                let mut infos: Vec<_> = st.subs.values().map(Subscription::info).collect();
                infos.sort_by_key(|i| i.pane);
                (true, infos, old)
            } else {
                let old = clients.remove(&client).and_then(|mut st| st.conn.take());
                self.sessions.reset_client(client);
                clients.insert(
                    client,
                    ClientState {
                        token: token.clone(),
                        prev_token: None,
                        conn_id,
                        subs: HashMap::new(),
                        conn: None,
                        disconnected_at: None,
                    },
                );
                (false, Vec::new(), old)
            }
        };
        if let Some(old) = old_conn {
            // A resumed hello can only come from the session that owned
            // `old` (nobody else has its token): tell it so, and it will
            // not mistake a dial of its own for another client.
            let reason = if resumed {
                civet_transport::REPLACED_BY_RESUME
            } else {
                "replaced by a newer connection"
            };
            old.sender.close(close_code::REPLACED, reason);
        }
        tracing::info!(
            client = %client.to_hex(),
            name = %hello.client_name,
            version = %hello.client_version,
            ?kind,
            ?remote,
            resumed,
            subs = resumed_subscriptions.len(),
            "client connected"
        );

        let server_hello = ServerHello {
            proto_version: PROTOCOL_VERSION,
            daemon_version: crate::VERSION.into(),
            instance_id: self.instance_id,
            resumed,
            server_time_ms: now_ms(),
            resume_token: token,
            resumed_subscriptions,
        };
        let (sender, mut receiver) = match sc.accept(server_hello).await {
            Ok(x) => x,
            Err(e) => {
                tracing::info!(error = %e, "connection lost during hello");
                self.mark_disconnected(client, conn_id);
                return;
            }
        };

        let clipboard_ok = !super::bootstrap::version_newer(
            civet_proto::CLIPBOARD_EVENT_MIN_CLIENT_VERSION,
            &hello.client_version,
        );
        let prompts_ok = !super::bootstrap::version_newer(
            civet_proto::PROMPT_QUEUE_EVENT_MIN_CLIENT_VERSION,
            &hello.client_version,
        );
        let chats_ok = !super::bootstrap::version_newer(
            civet_proto::CHAT_MIN_CLIENT_VERSION,
            &hello.client_version,
        );
        let event_task = tokio::spawn(forward_events(
            events,
            sender.clone(),
            Arc::downgrade(&self),
            client,
            EventFilter {
                clipboard_ok,
                prompts_ok,
                chats_ok,
            },
        ))
        .abort_handle();
        // Install the connection unless a newer one took over meanwhile or
        // shutdown began: `goodbye_all` says goodbye to the connections
        // installed when it looks, so one that comes later says it itself.
        enum Install<'a> {
            Done,
            Replaced,
            ShuttingDown(&'a Shutdown),
        }
        let install = {
            let mut clients = self.lock();
            match (clients.get_mut(&client), self.shutdown.get()) {
                (Some(st), None) if st.conn_id == conn_id => {
                    st.conn = Some(ConnSlot {
                        id: conn_id,
                        sender: sender.clone(),
                        screen_tasks: HashMap::new(),
                        event_task,
                    });
                    Install::Done
                }
                (_, shutdown) => {
                    event_task.abort();
                    shutdown.map_or(Install::Replaced, Install::ShuttingDown)
                }
            }
        };
        match install {
            Install::Done => drop(in_flight),
            Install::Replaced => {
                sender.close(close_code::REPLACED, "replaced by a newer connection");
                return;
            }
            Install::ShuttingDown(shutdown) => {
                // Still counted in flight, so `goodbye_all` waits for this
                // (within its deadline, which bounds this goodbye too).
                say_goodbye(&sender, &shutdown.reason, shutdown.deadline).await;
                drop(in_flight);
                return;
            }
        }

        let (chat_commands, commands) = mpsc::unbounded_channel();
        let ctx = ConnCtx {
            client,
            conn_id,
            sender: sender.clone(),
            chats_ok,
            chat_commands,
        };
        tokio::spawn(self.clone().chat_commands(ctx.clone(), commands));
        loop {
            match receiver.recv().await {
                Ok(Some(ServerIncoming::Message(msg))) => match msg {
                    ClientMessage::Request(req) => self.handle_request(&ctx, req).await,
                    ClientMessage::Input(msg) => self.handle_input(&ctx, &msg).await,
                    ClientMessage::Ack(ScreenAck { pane, state }) => {
                        if let Some(sub) = self.subscription(client, pane) {
                            sub.ack(state);
                        }
                    }
                    ClientMessage::Goodbye => {
                        tracing::info!(client = %client.to_hex(), "client said goodbye");
                        self.forget_client(client, conn_id);
                        return;
                    }
                },
                Ok(Some(ServerIncoming::Scrollback { request, responder })) => {
                    let result = self
                        .sessions
                        .fetch_scrollback(&request)
                        .map_err(RpcError::from);
                    tokio::spawn(async move {
                        if let Err(e) = responder.respond(result).await {
                            tracing::debug!(error = %e, "scrollback reply failed");
                        }
                    });
                }
                Ok(Some(ServerIncoming::Ports(sink))) => {
                    tokio::spawn(self.ports.clone().serve(sink));
                }
                Ok(Some(ServerIncoming::Forward(req))) => {
                    tokio::spawn(super::ports::forward(req));
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!(error = %e, "connection receive failed");
                    break;
                }
            }
        }
        tracing::info!(client = %client.to_hex(), conn_id, "client disconnected");
        self.mark_disconnected(client, conn_id);
    }

    /// The connection `conn_id` ended: stop its tasks, keep resume state.
    fn mark_disconnected(&self, client: ClientId, conn_id: u64) {
        let slot = {
            let mut clients = self.lock();
            match clients.get_mut(&client) {
                Some(st) if st.conn_id == conn_id => {
                    st.disconnected_at = Some(Instant::now());
                    st.conn.take()
                }
                _ => None,
            }
        };
        drop(slot);
    }

    /// Client said Goodbye: drop all of its state now.
    fn forget_client(&self, client: ClientId, conn_id: u64) {
        let removed = {
            let mut clients = self.lock();
            let removed = match clients.get(&client) {
                Some(st) if st.conn_id == conn_id => clients.remove(&client),
                _ => None,
            };
            if removed.is_some() {
                // Under the lock, so a reconnect cannot slip in between.
                self.sessions.reset_client(client);
            }
            removed
        };
        drop(removed);
    }

    fn subscription(&self, client: ClientId, pane: PaneId) -> Option<Subscription> {
        self.lock()
            .get(&client)
            .and_then(|st| st.subs.get(&pane).cloned())
    }

    /// Drop expired resume state. Returns how many clients were removed.
    pub fn reap_expired(&self) -> usize {
        let now = Instant::now();
        let ttl = self.resume_ttl;
        let expired = |st: &ClientState| {
            st.conn.is_none()
                && st
                    .disconnected_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= ttl)
        };
        // Check and remove under one lock: a client that reconnects between
        // a check and the removal must keep its (now live) state. Its
        // session-side state is reset under the same lock, like
        // `handle_connection` does, so a new connection cannot interleave.
        let mut clients = self.lock();
        let ids: Vec<ClientId> = clients
            .iter()
            .filter(|(_, st)| expired(st))
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            clients.remove(id);
            self.sessions.reset_client(*id);
            tracing::info!(client = %id.to_hex(), "resume state expired");
        }
        ids.len()
    }

    /// Forget subscriptions of panes that no longer exist (after missed
    /// `PaneClosed` events).
    pub fn prune_closed_panes(&self) {
        let mut panes: Vec<PaneId> = self
            .lock()
            .values()
            .flat_map(|st| st.subs.keys().copied())
            .collect();
        panes.sort();
        panes.dedup();
        for pane in panes {
            if self.sessions.pane_info(pane).is_err() {
                self.pane_closed(pane);
            }
        }
    }

    /// A pane closed: forget every subscription to it.
    pub fn pane_closed(&self, pane: PaneId) {
        let mut clients = self.lock();
        for st in clients.values_mut() {
            st.subs.remove(&pane);
            if let Some(slot) = st.conn.as_mut() {
                slot.screen_tasks.remove(&pane);
            }
        }
    }

    async fn reply(&self, ctx: &ConnCtx, id: u64, result: Result<Response, RpcError>) {
        let msg = ServerMessage::Response(ControlResponse { id, result });
        if let Err(e) = ctx.sender.send(msg).await {
            tracing::debug!(error = %e, id, "response not sent");
        }
    }

    async fn handle_input(&self, ctx: &ConnCtx, msg: &InputMessage) {
        match self.sessions.write_input(ctx.client, msg) {
            Ok(InputOutcome::Applied) => {}
            Ok(InputOutcome::Duplicate) => {
                tracing::debug!(pane = %msg.pane, seq = msg.seq, "duplicate input ignored");
                // Tell the client what is already applied so it can retire
                // its buffer even without a screen subscription.
                let seq = self.sessions.last_input_seq(ctx.client, msg.pane);
                let _ = ctx
                    .sender
                    .send(ServerMessage::InputAck {
                        pane: msg.pane,
                        seq,
                    })
                    .await;
            }
            Err(civet_session::SessionError::Busy(_)) => {
                // PTY write backlog full: neither applied nor acked. The
                // client keeps it unacked and retransmits (same seq) until
                // it is applied, so the backlog cannot grow without bound.
                tracing::debug!(pane = %msg.pane, seq = msg.seq, len = msg.data.len(), "input refused: pty backlog full");
            }
            Err(e) => {
                tracing::debug!(pane = %msg.pane, seq = msg.seq, len = msg.data.len(), error = %e, "input dropped");
            }
        }
    }

    async fn handle_request(self: &Arc<Self>, ctx: &ConnCtx, req: ControlRequest) {
        let ControlRequest { id, request } = req;
        let sessions = &self.sessions;
        let result = match request {
            Request::Ping { nonce } => Ok(Response::Pong {
                nonce,
                server_time_ms: now_ms(),
            }),
            Request::GetDaemonInfo => Ok(Response::DaemonInfo(self.daemon_info())),
            Request::ListPanes => Ok(Response::Panes(panes_for(sessions, ctx.chats_ok))),
            Request::SubscribePane { pane, known_state } => self
                .subscribe(ctx, pane, known_state)
                .map(Response::Subscribed),
            Request::UnsubscribePane { pane } => {
                self.unsubscribe(ctx.client, pane);
                Ok(Response::Ok)
            }
            Request::ResizePane { pane, size } => sessions
                .resize_pane(pane, clamp_size(size))
                .map(|()| Response::Ok)
                .map_err(RpcError::from),
            Request::KillPane { pane, signal } => sessions
                .kill_pane(pane, signal)
                .map(|()| Response::Ok)
                .map_err(RpcError::from),
            Request::SetAgentStatus { pane, status } => sessions
                .set_agent_status(pane, status)
                .map(|()| Response::Ok)
                .map_err(RpcError::from),
            Request::FetchScrollback(req) => sessions
                .fetch_scrollback(&req)
                .map(Response::Scrollback)
                .map_err(RpcError::from),
            Request::SendPrompt { pane, text } => sessions
                .send_prompt(pane, &text)
                .map(|()| Response::Ok)
                .map_err(RpcError::from),
            Request::QueuePrompt {
                pane,
                text,
                trigger,
            } => sessions
                .queue_prompt(pane, &text, trigger)
                .map(Response::QueuedPrompt)
                .map_err(RpcError::from),
            Request::EditQueuedPrompt { id, text, trigger } => sessions
                .edit_queued_prompt(id, &text, trigger)
                .map(Response::QueuedPrompt)
                .map_err(RpcError::from),
            Request::CancelQueuedPrompt { id } => sessions
                .cancel_queued_prompt(id)
                .map(|()| Response::Ok)
                .map_err(RpcError::from),
            Request::ListQueuedPrompts => {
                let mut prompts = sessions.queued_prompts();
                prompts.retain(|p| ctx.chats_ok || !sessions.is_chat(p.pane));
                Ok(Response::QueuedPrompts(prompts))
            }
            request @ (Request::SendChat { .. }
            | Request::InterruptChat { .. }
            | Request::AnswerChat { .. }
            | Request::SetChatOption { .. }
            | Request::StopChat { .. }) => {
                let _ = ctx.chat_commands.send(ControlRequest { id, request });
                return;
            }
            // Waits for news; for nobody once the connection is gone.
            Request::ReadChat {
                pane,
                epoch,
                since,
                wait_ms,
            } => {
                let this = self.clone();
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        page = this.sessions.read_chat(pane, epoch, since, wait_ms) => {
                            let page = page
                                .map(|p| Response::Chat(Box::new(p)))
                                .map_err(RpcError::from);
                            this.reply(&ctx, id, page).await;
                        }
                        _ = ctx.sender.closed() => {}
                    }
                });
                return;
            }
            // Slow ones (git, fork/exec) run in their own task so input and
            // acks are never stuck behind them.
            slow => {
                let this = self.clone();
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let mut result = this.slow_request(slow).await;
                    if let Ok(r) = &mut result
                        && !ctx.chats_ok
                    {
                        without_failed(r);
                    }
                    this.reply(&ctx, id, result).await;
                });
                return;
            }
        };
        self.reply(ctx, id, result).await;
    }

    /// Carry out a connection's chat commands one after the other, until it
    /// is gone (what it sent before that still counts).
    async fn chat_commands(
        self: Arc<Self>,
        ctx: ConnCtx,
        mut commands: mpsc::UnboundedReceiver<ControlRequest>,
    ) {
        loop {
            let next = tokio::select! {
                biased;
                c = commands.recv() => c,
                _ = ctx.sender.closed() => commands.try_recv().ok(),
            };
            let Some(ControlRequest { id, request }) = next else {
                return;
            };
            let s = &self.sessions;
            let done = match request {
                Request::SendChat { pane, input } => s.send_chat(pane, input).await,
                Request::InterruptChat { pane } => s.interrupt_chat(pane),
                Request::AnswerChat { pane, ask, answer } => s.answer_chat(pane, &ask, &answer),
                Request::SetChatOption { pane, setting } => s.set_chat_option(pane, setting),
                Request::StopChat { pane } => s.stop_chat(pane),
                _ => Ok(()),
            };
            let result = done.map(|()| Response::Ok).map_err(RpcError::from);
            self.reply(&ctx, id, result).await;
        }
    }

    async fn slow_request(&self, request: Request) -> Result<Response, RpcError> {
        let s = &self.sessions;
        let r = match request {
            Request::ListRepos => s.list_repos().await.map(Response::Repos),
            Request::AddRepo { path } => s.add_repo(&path).await.map(Response::Repo),
            Request::ListProjects => s.list_projects().await.map(Response::Projects),
            Request::AddProject { path } => s.add_project(&path).await.map(Response::Project),
            Request::RemoveRepo { repo } => s.remove_repo(&repo).await.map(|()| Response::Ok),
            Request::UploadFile { name, data } => {
                return super::uploads::store(&super::uploads::default_root(), &name, &data)
                    .await
                    .map(|p| Response::FileUploaded {
                        path: p.to_string_lossy().into_owned(),
                    });
            }
            Request::ListWorktrees { repo } => {
                s.list_worktrees(&repo).await.map(Response::Worktrees)
            }
            Request::ListPullRequests { repo } => s
                .list_pull_requests(&repo)
                .await
                .map(Response::PullRequests),
            Request::PullRequestDetail { worktree, threads } => s
                .pull_request_detail(&worktree, threads)
                .await
                .map(Response::PullRequestDetail),
            Request::CreatePullRequest(req) => s
                .create_pull_request(req)
                .await
                .map(Response::PullRequestCreated),
            Request::ListFiles {
                worktree,
                dir,
                include_ignored,
            } => s
                .list_files(&worktree, &dir, include_ignored)
                .await
                .map(Response::Files),
            Request::ReadFile {
                worktree,
                path,
                max_bytes,
            } => s
                .read_file(&worktree, &path, max_bytes)
                .await
                .map(Response::FilePreview),
            Request::ListAllFiles { worktree } => {
                s.list_all_files(&worktree).await.map(Response::AllFiles)
            }
            Request::GitStatus { worktree } => {
                s.git_status(&worktree).await.map(Response::GitStatus)
            }
            Request::GitDiff {
                worktree,
                path,
                old_path,
                staged,
                context_lines,
            } => s
                .git_diff(&worktree, &path, old_path.as_deref(), staged, context_lines)
                .await
                .map(Response::GitDiff),
            Request::GitBranch { worktree } => {
                s.git_branch(&worktree).await.map(Response::GitBranch)
            }
            Request::AgentActivity { worktree } => s
                .agent_activity(&worktree)
                .await
                .map(Response::AgentActivity),
            Request::TurnDiff {
                worktree,
                from,
                to,
                path,
                old_path,
                context_lines,
            } => s
                .turn_diff(
                    &worktree,
                    &from,
                    &to,
                    &path,
                    old_path.as_deref(),
                    context_lines,
                )
                .await
                .map(Response::GitDiff),
            Request::GitAction { worktree, action } => s
                .git_action(&worktree, action)
                .await
                .map(|snapshot| snapshot.map_or(Response::Ok, Response::GitDiscarded)),
            Request::FileOp { worktree, op } => {
                s.file_op(&worktree, op).await.map(Response::FileOpDone)
            }
            Request::SaveFile {
                worktree,
                path,
                data,
                expected,
            } => s
                .save_file(&worktree, &path, data, expected)
                .await
                .map(Response::FileSaved),
            Request::ReadFileChunk {
                worktree,
                path,
                offset,
                len,
            } => s
                .read_file_chunk(&worktree, &path, offset, len)
                .await
                .map(Response::FileChunk),
            Request::ReadHostFile {
                path,
                cwd,
                offset,
                len,
            } => s
                .read_host_file(&path, cwd.as_deref(), offset, len)
                .await
                .map(Response::HostFileChunk),
            Request::ListDirs { path } => s.list_dirs(&path).await.map(Response::Dirs),
            Request::ListWorkspaces => Ok(Response::Workspaces(s.list_workspaces().await)),
            Request::CreateWorkspace { name, roots } => s
                .create_workspace(&name, &roots)
                .await
                .map(Response::Workspace),
            Request::SetWorkspaceRoots { workspace, roots } => s
                .set_workspace_roots(&workspace, &roots)
                .await
                .map(Response::Workspace),
            Request::HostStats { since, processes } => {
                return Ok(Response::HostStats(
                    self.stats.request(since, processes).await,
                ));
            }
            Request::WorktreeLifecycle {
                repo,
                fetch,
                review,
            } => s
                .worktree_lifecycle(&repo, fetch, review)
                .await
                .map(Response::WorktreeLifecycle),
            Request::UpdateWorktree { worktree, strategy } => s
                .update_worktree(&worktree, strategy)
                .await
                .map(Response::WorktreeUpdated),
            Request::GetWorktreeTemplate { repo } => s
                .worktree_template(&repo)
                .await
                .map(Response::WorktreeTemplate),
            Request::SetWorktreeTemplate { repo, template } => s
                .set_worktree_template(&repo, template)
                .await
                .map(Response::WorktreeTemplate),
            Request::SetupWorktree { worktree, size } => s
                .setup_worktree(&worktree, clamp_size(size))
                .await
                .map(Response::WorktreeSetUp),
            Request::AgentUsage { since_ms } => {
                return Ok(Response::AgentUsage(self.usage.request(since_ms).await));
            }
            Request::CreateWorktree {
                repo,
                branch,
                base,
                path,
            } => s
                .create_worktree(&repo, &branch, base.as_deref(), path.as_deref())
                .await
                .map(Response::Worktree),
            Request::RemoveWorktree { worktree, force } => s
                .remove_worktree(&worktree, force)
                .await
                .map(|()| Response::Ok),
            Request::SpawnPane(mut req) => {
                req.size = clamp_size(req.size);
                s.spawn_pane(req).await.map(Response::PaneSpawned)
            }
            Request::LaunchAgent(mut req) => {
                req.size = clamp_size(req.size);
                s.launch_agent(req)
                    .await
                    .map(|(worktree, pane)| Response::AgentLaunched { worktree, pane })
            }
            Request::StartChat(req) => s.start_chat(*req).await.map(Response::PaneSpawned),
            Request::ReadChatBefore { pane, before } => s
                .read_chat_before(pane, before)
                .map(|p| Response::Chat(Box::new(p))),
            Request::ListChatSessions { worktree, env } => s
                .list_chat_sessions(&worktree, &env)
                .await
                .map(Response::ChatSessions),
            Request::OpenChatInTerminal { pane, size } => s
                .open_chat_in_terminal(pane, clamp_size(size))
                .await
                .map(Response::PaneSpawned),
            other => {
                return Err(RpcError::new(
                    ErrorCode::Internal,
                    format!("request not routed: {other:?}"),
                ));
            }
        };
        r.map_err(RpcError::from)
    }

    /// Get or create the subscription, reset its baseline to `known_state`
    /// (Diff if still held, else Full) and make sure a screen task runs for
    /// it on the current connection.
    fn subscribe(
        self: &Arc<Self>,
        ctx: &ConnCtx,
        pane: PaneId,
        known_state: Option<u64>,
    ) -> Result<civet_proto::SubscribeInfo, RpcError> {
        let mut clients = self.lock();
        let st = clients
            .get_mut(&ctx.client)
            .filter(|st| st.conn_id == ctx.conn_id)
            .ok_or_else(|| RpcError::new(ErrorCode::Internal, "connection was replaced"))?;
        let sub = match st.subs.get(&pane) {
            Some(sub) => sub.clone(),
            None => {
                let sub = self
                    .sessions
                    .subscribe(ctx.client, pane)
                    .map_err(RpcError::from)?;
                st.subs.insert(pane, sub.clone());
                sub
            }
        };
        sub.reset_baseline(known_state);
        if let Some(slot) = st.conn.as_mut().filter(|s| s.id == ctx.conn_id) {
            let running = slot
                .screen_tasks
                .get(&pane)
                .is_some_and(|stop| !stop.is_closed());
            if !running {
                let (stop_tx, stop_rx) = oneshot::channel();
                slot.screen_tasks.insert(pane, stop_tx);
                tokio::spawn(screen_task(
                    Arc::downgrade(self),
                    ctx.client,
                    sub.clone(),
                    slot.sender.clone(),
                    stop_rx,
                ));
            }
        }
        Ok(sub.info())
    }

    fn unsubscribe(&self, client: ClientId, pane: PaneId) {
        let mut clients = self.lock();
        if let Some(st) = clients.get_mut(&client) {
            st.subs.remove(&pane);
            if let Some(slot) = st.conn.as_mut() {
                slot.screen_tasks.remove(&pane);
            }
        }
    }

    /// Graceful shutdown of all connections: Goodbye, then close (code 4),
    /// then wait briefly until the frames left. Connections still in their
    /// hello say goodbye themselves once installed; this waits for them too.
    /// Everything ends by [`SHUTDOWN_GOODBYE_DEADLINE`] (plus
    /// [`SHUTDOWN_GRACE`]) from the first call; a hello still unfinished
    /// then gets no Goodbye, only the transport's close. A later call keeps
    /// the first call's reason and deadline.
    pub async fn goodbye_all(&self, reason: &str) {
        let (shutdown, senders) = {
            let clients = self.lock();
            let shutdown = self.shutdown.get_or_init(|| Shutdown {
                reason: reason.to_string(),
                deadline: tokio::time::Instant::now() + SHUTDOWN_GOODBYE_DEADLINE,
            });
            let senders: Vec<ServerSender> = clients
                .values()
                .filter_map(|st| st.conn.as_ref().map(|c| c.sender.clone()))
                .collect();
            (shutdown, senders)
        };
        tracing::info!(
            clients = senders.len(),
            reason = %shutdown.reason,
            "saying goodbye to clients"
        );
        let goodbyes = futures_join_all(senders.into_iter().map(|s| {
            let reason = shutdown.reason.clone();
            let deadline = shutdown.deadline;
            async move { say_goodbye(&s, &reason, deadline).await }
        }));
        let mut in_flight = self.hellos_in_flight.subscribe();
        let hellos = async {
            let until = shutdown.deadline + SHUTDOWN_GRACE;
            // Ok or the hellos still stuck: either way, done waiting.
            let _ = tokio::time::timeout_at(until, in_flight.wait_for(|n| *n == 0)).await;
        };
        tokio::join!(goodbyes, hellos);
        self.lock().clear();
    }
}

/// Cap a client-requested size at `MAX_TERM_COLS` x `MAX_TERM_ROWS` (a
/// 65535x65535 pane would allocate every cell and abort the daemon). The
/// lower bound is left to the session layer (0 is an error for resize).
fn clamp_size(size: civet_proto::TermSize) -> civet_proto::TermSize {
    civet_proto::TermSize {
        cols: size.cols.min(civet_proto::MAX_TERM_COLS),
        rows: size.rows.min(civet_proto::MAX_TERM_ROWS),
        ..size
    }
}

/// A connection between `Server::begin_hello` and being installed (or
/// refused); `goodbye_all` waits for these.
struct HelloGuard<'a>(&'a watch::Sender<usize>);

impl Drop for HelloGuard<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// What `Server::goodbye_all` set when shutdown began.
struct Shutdown {
    /// The Goodbye reason.
    reason: String,
    /// When every goodbye (and `goodbye_all`) must be over.
    deadline: tokio::time::Instant,
}

/// Goodbye, then close (code 4), then wait until the frames left; all by
/// `deadline`, with at most [`GOODBYE_WAIT`] of it spent on the Goodbye.
async fn say_goodbye(sender: &ServerSender, reason: &str, deadline: tokio::time::Instant) {
    let msg = ServerMessage::Goodbye {
        reason: reason.to_string(),
    };
    let send_by = deadline.min(tokio::time::Instant::now() + GOODBYE_WAIT);
    let _ = tokio::time::timeout_at(send_by, sender.send(msg)).await;
    sender.close(close_code::SHUTTING_DOWN, reason);
    let _ = tokio::time::timeout_at(deadline, sender.closed()).await;
}

/// Minimal join_all without pulling in the futures crate.
async fn futures_join_all<F: std::future::Future<Output = ()> + Send + 'static>(
    futs: impl Iterator<Item = F>,
) {
    let handles: Vec<_> = futs.map(tokio::spawn).collect();
    for h in handles {
        let _ = h.await;
    }
}

/// Which of the events appended within protocol 1 a client can decode
/// (from its hello's `client_version`).
#[derive(Debug, Clone, Copy)]
struct EventFilter {
    /// [`Event::Clipboard`].
    clipboard_ok: bool,
    /// [`Event::PromptQueue`].
    prompts_ok: bool,
    /// Anything about a chat.
    chats_ok: bool,
}

/// [`civet_proto::AgentStatus::Failed`], which chats' turns can end in, as a
/// status that clients which don't know chats can decode.
fn without_failed(response: &mut Response) {
    if let Response::AgentActivity(a) = response {
        for t in &mut a.turns {
            if t.status == civet_proto::AgentStatus::Failed {
                t.status = civet_proto::AgentStatus::Unknown;
            }
        }
    }
}

/// The panes a client is told about: no chats unless it knows them.
fn panes_for(sessions: &SessionManager, chats_ok: bool) -> Vec<civet_proto::PaneInfo> {
    let mut panes = sessions.list_panes();
    panes.retain(|p| chats_ok || !p.is_chat());
    panes
}

/// Push daemon events to one connection. Everything goes to every client
/// except [`Event::Clipboard`] (OSC 52), which only goes to clients that
/// can decode it and are subscribed to that pane,
/// [`Event::PromptQueue`], which only goes to clients that can decode it,
/// and events about chats, which only go to clients that know them.
///
/// If this connection falls behind the daemon's event broadcast (lagged
/// receiver), the missed events are replaced by a resync: `PaneClosed` for
/// every pane the client was told about that is gone, `PaneCreated` (full
/// current `PaneInfo`: title, size, status, exit) for every live pane, and
/// `ReposChanged` (and the prompt queue of every live pane). An event that cannot be encoded is logged and skipped;
/// only a closed connection ends the task.
async fn forward_events(
    mut events: broadcast::Receiver<Event>,
    sender: ServerSender,
    server: std::sync::Weak<Server>,
    client: ClientId,
    filter: EventFilter,
) {
    // Panes this client knows about (to tell it which ones vanished while
    // it lagged).
    let mut known: std::collections::HashSet<PaneId> = match server.upgrade() {
        Some(s) => panes_for(&s.sessions, filter.chats_ok)
            .iter()
            .map(|p| p.id)
            .collect(),
        None => return,
    };
    loop {
        let batch: Vec<Event> = match events.recv().await {
            Ok(ev) => {
                if let Event::Clipboard { pane, .. } = &ev {
                    let subscribed = filter.clipboard_ok
                        && server
                            .upgrade()
                            .is_some_and(|s| s.subscription(client, *pane).is_some());
                    if !subscribed {
                        continue;
                    }
                }
                if matches!(ev, Event::PromptQueue { .. }) && !filter.prompts_ok {
                    continue;
                }
                if !filter.chats_ok
                    && let Some(pane) = ev.pane()
                    && server.upgrade().is_none_or(|s| s.sessions.is_chat(pane))
                {
                    continue;
                }
                match &ev {
                    Event::PaneCreated(info) => {
                        known.insert(info.id);
                    }
                    Event::PaneClosed { pane } => {
                        known.remove(pane);
                    }
                    _ => {}
                }
                vec![ev]
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                let Some(server) = server.upgrade() else {
                    return;
                };
                tracing::warn!(client = %client.to_hex(), lost = n, "client lagging behind daemon events; resyncing");
                resync_events(&server, &mut known, filter)
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        for ev in batch {
            match sender.send(ServerMessage::Event(ev)).await {
                Ok(()) => {}
                Err(civet_transport::TransportError::Proto(e)) => {
                    tracing::warn!(client = %client.to_hex(), error = %e, "event not encodable; skipped");
                }
                Err(_) => return,
            }
        }
    }
}

/// Events that bring a client that missed some back in sync (see
/// [`forward_events`]). Updates `known` to the current pane set.
fn resync_events(
    server: &Server,
    known: &mut std::collections::HashSet<PaneId>,
    filter: EventFilter,
) -> Vec<Event> {
    let panes = panes_for(&server.sessions, filter.chats_ok);
    let live: std::collections::HashSet<PaneId> = panes.iter().map(|p| p.id).collect();
    let mut gone: Vec<PaneId> = known.difference(&live).copied().collect();
    gone.sort();
    let mut out: Vec<Event> = gone
        .into_iter()
        .map(|pane| Event::PaneClosed { pane })
        .collect();
    out.extend(panes.into_iter().map(Event::PaneCreated));
    if filter.prompts_ok {
        let mut live: Vec<PaneId> = live.iter().copied().collect();
        live.sort();
        out.extend(live.into_iter().map(|pane| Event::PromptQueue {
            pane,
            prompts: server.sessions.queued_prompts_of(pane),
            sent: None,
        }));
    }
    out.push(Event::ReposChanged);
    *known = live;
    out
}

/// Pump one subscription onto its screen stream until the pane closes, the
/// connection dies, or `stop` fires (unsubscribe / connection replaced).
async fn screen_task(
    server: std::sync::Weak<Server>,
    client: ClientId,
    sub: Subscription,
    sender: ServerSender,
    mut stop: oneshot::Receiver<()>,
) {
    let pane = sub.pane();
    let mut stream = tokio::select! {
        r = sender.open_screen_stream(pane) => match r {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(%pane, error = %e, "cannot open screen stream");
                return;
            }
        },
        _ = &mut stop => return,
    };
    let mut encode_failures: u32 = 0;
    loop {
        let out = tokio::select! {
            biased;
            _ = &mut stop => {
                stream.finish().await;
                return;
            }
            out = sub.next() => out,
        };
        match out {
            None => {
                // Pane closed.
                stream.finish().await;
                if let Some(server) = server.upgrade() {
                    let mut clients = server.lock();
                    if let Some(st) = clients.get_mut(&client) {
                        st.subs.remove(&pane);
                    }
                }
                return;
            }
            Some(PaneOutput::Screen(update)) => {
                let sent = tokio::select! {
                    r = stream.send(&update) => r,
                    _ = &mut stop => return,
                };
                match sent {
                    Ok(()) => encode_failures = 0,
                    // The update could not be framed (too large); nothing was
                    // written. Fall back to a Full (the encoder keeps those
                    // within the frame limit) instead of freezing the pane.
                    Err(civet_transport::TransportError::Proto(e)) => {
                        encode_failures += 1;
                        tracing::warn!(%pane, error = %e, kind = ?update.kind, len = update.payload.len(), "screen update not sendable; resending as Full");
                        sub.reset_baseline(None);
                        if encode_failures > 1 {
                            // Never spin: back off while it keeps failing.
                            let pause = ENCODE_RETRY_PAUSE * encode_failures.min(10);
                            tokio::select! {
                                () = tokio::time::sleep(pause) => {}
                                _ = &mut stop => return,
                            }
                        }
                    }
                    Err(e) => {
                        tracing::debug!(%pane, error = %e, "screen stream closed");
                        return;
                    }
                }
            }
            Some(PaneOutput::InputAck { pane, seq }) => {
                if sender
                    .send(ServerMessage::InputAck { pane, seq })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use civet_proto::frame::{encode_frame, read_raw_frame};
    use civet_proto::{ClientHello, HelloReply, StreamOpen, decode};
    use tokio::io::{AsyncWriteExt, DuplexStream};

    fn test_server(dir: &std::path::Path) -> (Arc<Server>, SessionKey) {
        let sessions = SessionManager::new(civet_session::SessionConfig::new(dir)).unwrap();
        let key = SessionKey::generate().unwrap();
        let server = Arc::new(Server::new(sessions, key.clone(), 1, "test".into()));
        (server, key)
    }

    /// Open a stream connection over a pipe of `pipe` bytes and send its
    /// hello; the daemon side runs `handle_connection` in the task.
    async fn connect(
        server: &Arc<Server>,
        key: &SessionKey,
        pipe: usize,
    ) -> (DuplexStream, ClientId, tokio::task::JoinHandle<()>) {
        let (mut client, daemon_io) = tokio::io::duplex(pipe);
        let srv = server.clone();
        let task = tokio::spawn(async move {
            let sc = civet_transport::accept_stream(daemon_io, &srv.key)
                .await
                .unwrap();
            srv.handle_connection(sc).await;
        });
        let client_id = ClientId::generate().unwrap();
        let mut hello = encode_frame(&StreamOpen::Control).unwrap();
        hello.extend(encode_frame(&ClientHello::new(key.clone(), client_id, "test", "0")).unwrap());
        client.write_all(&hello).await.unwrap();
        (client, client_id, task)
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A connection whose hello is answered while the daemon starts shutting
    /// down (after its shutting-down check, before it is installed, so
    /// `goodbye_all` does not see it) still gets the Goodbye, not a silent
    /// close.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connection_accepted_during_shutdown_gets_goodbye() {
        let dir = tempfile::tempdir().unwrap();
        let (server, key) = test_server(dir.path());

        // A pipe smaller than the hello reply: the daemon is stuck writing
        // the reply until the client reads, i.e. between its shutting-down
        // check and installing the connection.
        let (mut client, client_id, conn_task) = connect(&server, &key, 16).await;
        wait_until("the hello is handled", || {
            server.lock().contains_key(&client_id)
        })
        .await;

        // Shutdown begins while the connection is stuck there: goodbye_all
        // does not see it, and waits for it to say goodbye itself.
        let srv = server.clone();
        let shutdown = tokio::spawn(async move { srv.goodbye_all("upgrade in progress").await });
        wait_until("shutdown begins", || server.is_shutting_down()).await;

        let reply = read_raw_frame(&mut client).await.unwrap().unwrap();
        assert!(matches!(
            decode::<HelloReply>(&reply).unwrap(),
            HelloReply::Accepted(_)
        ));
        let goodbye = tokio::time::timeout(Duration::from_secs(10), async {
            while let Ok(Some(frame)) = read_raw_frame(&mut client).await {
                if let Ok(ServerMessage::Goodbye { reason }) = decode(&frame) {
                    return Some(reason);
                }
            }
            None
        })
        .await
        .expect("connection neither said goodbye nor closed");
        assert_eq!(goodbye.as_deref(), Some("upgrade in progress"));
        shutdown.await.unwrap();
        assert_eq!(*server.hellos_in_flight.borrow(), 0);
        tokio::time::timeout(Duration::from_secs(10), conn_task)
            .await
            .expect("connection handler did not end")
            .unwrap();
    }

    /// An installed client that never takes its Goodbye and a hello that
    /// never finishes share one deadline: `goodbye_all` ends in time for the
    /// supervisor's stop timeout instead of waiting for each in turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn goodbye_all_ends_by_one_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let (server, key) = test_server(dir.path());

        // Installed, then never read again: its Goodbye stalls in the pipe.
        let (mut slow, slow_id, slow_task) = connect(&server, &key, 16).await;
        let reply = read_raw_frame(&mut slow).await.unwrap().unwrap();
        assert!(matches!(
            decode::<HelloReply>(&reply).unwrap(),
            HelloReply::Accepted(_)
        ));
        wait_until("the connection is installed", || {
            server
                .lock()
                .get(&slow_id)
                .is_some_and(|st| st.conn.is_some())
        })
        .await;

        // Never reads its hello reply: stuck in flight for good.
        let (_stuck, stuck_id, stuck_task) = connect(&server, &key, 16).await;
        wait_until("the second hello is handled", || {
            server.lock().contains_key(&stuck_id)
        })
        .await;
        assert_eq!(*server.hellos_in_flight.borrow(), 1);

        let started = Instant::now();
        server.goodbye_all("upgrade in progress").await;
        let took = started.elapsed();
        let bound = SHUTDOWN_GOODBYE_DEADLINE + SHUTDOWN_GRACE + Duration::from_millis(500);
        assert!(took < bound, "goodbye_all took {took:?}, over {bound:?}");
        assert!(
            took >= SHUTDOWN_GOODBYE_DEADLINE,
            "returned before the deadline: {took:?}"
        );

        // A later call keeps the first reason and is already past the deadline.
        let started = Instant::now();
        server.goodbye_all("daemon shutting down").await;
        assert!(started.elapsed() < SHUTDOWN_GRACE + Duration::from_millis(500));
        assert_eq!(server.shutdown.get().unwrap().reason, "upgrade in progress");

        stuck_task.abort();
        slow_task.abort();
    }
}
