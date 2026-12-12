//! Collab protocol engine, rate/reset guards, coalesced audit trail, and live
//! WebSocket adapter runtime for `editxr-web` (`F-060`, `ADR-043`).

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use editxr_core::client_text::{
    same_change, utf16_to_byte, ClientChange, ClientText, OffsetError, MAX_WEB_DOC_BYTES,
};
use editxr_core::command::{RpcRequest, WebCommandName};
use editxr_core::state::DocumentKey;
use editxr_core::text_feed::{FeedBatch, FeedEntry, FeedOrigin, FeedRing, ResetReason, RingRead};
use editxr_core::web_capability::WebWriteCapability;
use editxr_document::{BufferRevision, ClientId};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::IpcRequest;

use crate::http::{
    ConnectionLease, ConnectionTracker, HttpTimeouts, UpgradedConnection, WebHttpServer,
};
use crate::protocol::{
    compute_editable, parse_client_message, serialize_server_message, ClientMessage, ProtocolError,
    ServerMessage, SnapshotPayload, ERR_CAPABILITY_DENIED, ERR_LIMIT_EXCEEDED,
    ERR_REVISION_CONFLICT, ERR_WRONG_DOCUMENT, JSON_RPC_INVALID_PARAMS, JSON_RPC_SERVER_ERROR,
    REASON_DOC_OVER_1MIB, REASON_EDITOR_BUSY, REASON_UNSTABLE_SESSION,
};
use crate::session::{
    AuthSuccess, Clock, ClockSample, OsRandom, RandomSource, SessionService, SocketId, SystemClock,
    WS_CLOSE_ENDED_BY_USER, WS_CLOSE_REPLACED, WS_CLOSE_UNAUTHORIZED,
};
use crate::ws::{RawWebSocket, WsCloseError, WsConfig, WsEvent, WS_CLOSE_POLICY_VIOLATION};

/// Default timeout waiting for the editor reducer to answer one request (`2 s`, `F-060-UNW-36`).
pub const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum incoming messages + client control frames per second (`F-060-UNW-28`, `A-22`).
pub const MAX_MESSAGES_PER_SEC: usize = 50;

/// Maximum client-requested snapshots (`pull { snapshot: true }`) per second (`F-060-UNW-45`, `A-06`).
pub const MAX_SNAPSHOTS_PER_SEC: usize = 2;

/// Number of server resets within [`RESET_BREAKER_WINDOW`] that triggers `closed: unstable session` (`F-060-UNW-52`, `A-06`).
pub const MAX_RESETS_PER_WINDOW: usize = 3;

/// Sliding window for the 3-reset circuit breaker (`10 s`, `F-060-UNW-52`).
pub const RESET_BREAKER_WINDOW: Duration = Duration::from_secs(10);

/// Sliding window for coalescing web audit entries (`10 s`, `F-060-UNW-34`, `F-060-EVT-34`).
pub const AUDIT_COALESCE_WINDOW: Duration = Duration::from_secs(10);

/// Sliding rate-limit window (`1 s`).
const RATE_WINDOW: Duration = Duration::from_secs(1);

/// Maximum bounded coalesced audit records retained in memory.
const MAX_AUDIT_ENTRIES: usize = 256;

/// Poll tick for the live coordinator loop (keeps feed delivery well under `250 ms`, `EVT-10`).
const COORDINATOR_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Kind of secret-free web audit event (`F-060-EVT-25`, `F-060-EVT-34`, `F-060-UNW-34`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebAuditKind {
    /// Authenticated browser WebSocket session established.
    SessionStarted,
    /// Authenticated browser WebSocket session closed.
    SessionEnded,
    /// Authenticated browser `undo`, `redo`, or `save` command accepted.
    BrowserCommand(WebCommandName),
    /// Browser write or command refused with the given numeric error code.
    WriteRefused(i64),
}

impl Hash for WebAuditKind {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::SessionStarted => 0u8.hash(state),
            Self::SessionEnded => 1u8.hash(state),
            Self::BrowserCommand(WebCommandName::Undo) => 2u8.hash(state),
            Self::BrowserCommand(WebCommandName::Redo) => 3u8.hash(state),
            Self::BrowserCommand(WebCommandName::Save) => 4u8.hash(state),
            Self::WriteRefused(code) => {
                5u8.hash(state);
                code.hash(state);
            }
        }
    }
}

/// One secret-free, coalesced audit record for `Help: Audit Trail` (`F-060-UBI-11`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebAuditEntry {
    /// Event kind (and numeric refusal code for `WriteRefused`).
    pub kind: WebAuditKind,
    /// Monotonic 10 s coalescing bucket identifier for in-place upsert.
    pub window_id: u64,
    /// Coalesced event count within this 10 s window (`>= 1`).
    pub count: u64,
    /// Unix timestamp (seconds) when this coalescing window opened.
    pub timestamp_secs: u64,
}

impl WebAuditEntry {
    /// Stable secret-free action identifier for `Help: Audit Trail`.
    pub const fn action(&self) -> &'static str {
        match self.kind {
            WebAuditKind::SessionStarted => "web:session_started",
            WebAuditKind::SessionEnded => "web:session_ended",
            WebAuditKind::BrowserCommand(WebCommandName::Undo) => "web:command_undo",
            WebAuditKind::BrowserCommand(WebCommandName::Redo) => "web:command_redo",
            WebAuditKind::BrowserCommand(WebCommandName::Save) => "web:command_save",
            WebAuditKind::WriteRefused(_) => "web:write_refused",
        }
    }

    /// Secret-free details text for `Help: Audit Trail` (no token, secret, or document text).
    pub fn details(&self) -> String {
        match self.kind {
            WebAuditKind::WriteRefused(code) => format!("code={code} count={}", self.count),
            _ => format!("count={}", self.count),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveBucket {
    window_id: u64,
    started_at: ClockSample,
}

fn elapsed_clock(start: ClockSample, now: ClockSample) -> Duration {
    let mono = now.mono.saturating_duration_since(start.mono);
    let wall = now
        .wall
        .duration_since(start.wall)
        .unwrap_or(Duration::ZERO);
    mono.max(wall)
}

/// Bounded 10 s coalescing audit accumulator (`F-060-UNW-34`, `F-060-EVT-34`).
#[derive(Debug, Default)]
pub struct AuditCoalescer {
    entries: VecDeque<WebAuditEntry>,
    active: HashMap<WebAuditKind, ActiveBucket>,
    next_window_id: u64,
}

impl AuditCoalescer {
    /// Creates an empty [`AuditCoalescer`].
    pub fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(32),
            active: HashMap::new(),
            next_window_id: 1,
        }
    }

    /// Records one occurrence of `kind` at `now`, coalescing within [`AUDIT_COALESCE_WINDOW`].
    pub fn record(&mut self, kind: WebAuditKind, now: ClockSample) -> WebAuditEntry {
        if let Some(&bucket) = self.active.get(&kind) {
            if elapsed_clock(bucket.started_at, now) < AUDIT_COALESCE_WINDOW {
                if let Some(entry) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| e.window_id == bucket.window_id)
                {
                    entry.count = entry.count.saturating_add(1);
                    return entry.clone();
                }
            }
        }

        let window_id = self.next_window_id;
        self.next_window_id = self.next_window_id.saturating_add(1);
        let timestamp_secs = now
            .wall
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let entry = WebAuditEntry {
            kind,
            window_id,
            count: 1,
            timestamp_secs,
        };
        if self.entries.len() >= MAX_AUDIT_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        self.active.insert(
            kind,
            ActiveBucket {
                window_id,
                started_at: now,
            },
        );
        entry
    }

    /// Returns a snapshot of all coalesced audit entries retained in the bounded ring.
    pub fn snapshot(&self) -> Vec<WebAuditEntry> {
        self.entries.iter().cloned().collect()
    }
}

/// Immutable startup configuration for [`ProtocolEngine`] and [`WebAdapter`].
#[derive(Debug, Clone)]
pub struct AdapterConfig {
    /// Startup-only CLI `--trust` flag (`F-060-STA-02`, `A-19`). Never mutated after construction.
    pub cli_trust: bool,
    /// Unforgeable write capability minted by `EditorState::enable_web_session()` (`A-05`).
    pub capability: WebWriteCapability,
    /// Identity of the bound document opened with `--web` (`A-17`).
    pub document_key: DocumentKey,
    /// Maximum wait for one reducer RPC reply before triggering `reset` (default `2 s`).
    pub reply_timeout: Duration,
    /// Bounded HTTP/1.1 transport timeouts.
    pub http_timeouts: HttpTimeouts,
    /// Bounded raw-frame WebSocket configuration.
    pub ws_config: WsConfig,
}

impl AdapterConfig {
    /// Creates an [`AdapterConfig`] with default F-060 timeouts and limits.
    pub fn new(cli_trust: bool, capability: WebWriteCapability, document_key: DocumentKey) -> Self {
        Self {
            cli_trust,
            capability,
            document_key,
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
            http_timeouts: HttpTimeouts::default(),
            ws_config: WsConfig::default(),
        }
    }
}

/// Abstraction over a raw-frame WebSocket connection for deterministic testing and live runtime.
pub trait WsTransport {
    /// Reads the next WebSocket event within `poll_timeout`.
    ///
    /// # Errors
    /// Returns [`WsCloseError`] on framing/UTF-8/keepalive/write/IO failure.
    fn read_next_event(&mut self, poll_timeout: Duration) -> Result<WsEvent, WsCloseError>;
    /// Sends one UTF-8 text frame.
    ///
    /// # Errors
    /// Returns [`WsCloseError`] if the frame exceeds limits or the peer is too slow.
    fn send_text(&mut self, text: &str) -> Result<(), WsCloseError>;
    /// Sends a WebSocket Close frame with `code` and static `reason` and shuts down the socket.
    fn send_close(&mut self, code: u16, reason: &'static str);
}

impl WsTransport for RawWebSocket {
    fn read_next_event(&mut self, poll_timeout: Duration) -> Result<WsEvent, WsCloseError> {
        RawWebSocket::read_next_event(self, poll_timeout)
    }

    fn send_text(&mut self, text: &str) -> Result<(), WsCloseError> {
        RawWebSocket::send_text(self, text)
    }

    fn send_close(&mut self, code: u16, reason: &'static str) {
        RawWebSocket::send_close(self, code, reason);
    }
}

/// Action returned by [`ProtocolEngine`] after processing a socket event or feed batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAction {
    /// Keep the active WebSocket connection open.
    KeepOpen,
    /// Close the active WebSocket connection with the given RFC 6455 / application close code.
    Close {
        /// WebSocket close code.
        code: u16,
        /// Static close reason.
        reason: &'static str,
    },
}

#[derive(Debug, Clone)]
struct PendingPush {
    expected_revision: u64,
    client_id: String,
    pushed_changes: Vec<ClientChange>,
}

enum ReducerReply {
    Success,
    Committed {
        revision: u64,
    },
    Error {
        code: i64,
        message: String,
        actual_revision: Option<u64>,
    },
}

enum SnapshotFetchError {
    EditorBusy,
    Timeout,
    Closed(String),
    ReducerError(i64, String),
}

fn parse_reducer_reply(raw: &str) -> Result<ReducerReply, String> {
    let val = JsonValue::parse_with_limits(raw, &Limits::default())
        .map_err(|_| "invalid reducer reply JSON".to_owned())?;
    if let Some(err_obj) = val.get("error") {
        let code = err_obj
            .get("code")
            .and_then(JsonValue::as_i64)
            .unwrap_or(JSON_RPC_SERVER_ERROR);
        let message = err_obj
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("editor refused request")
            .to_owned();
        let actual_revision = err_obj.get("actual_revision").and_then(JsonValue::as_u64);
        return Ok(ReducerReply::Error {
            code,
            message,
            actual_revision,
        });
    }
    if val.get("previous_revision").is_some() {
        if let Some(rev) = val.get("revision").and_then(JsonValue::as_u64) {
            return Ok(ReducerReply::Committed { revision: rev });
        }
    }
    Ok(ReducerReply::Success)
}

/// Detects committed changes that cannot apply cleanly to `client_text` or that form/split
/// a CRLF pair across a lone CR boundary (`F-060-EVT-28`, `S-WEB-79`).
fn entry_diverges_on_crlf(client_text: &str, changes: &[ClientChange]) -> bool {
    let bytes = client_text.as_bytes();
    for ch in changes {
        if ch.from > ch.to {
            return true;
        }
        let Ok(start) = utf16_to_byte(client_text, ch.from) else {
            return true;
        };
        let Ok(end) = utf16_to_byte(client_text, ch.to) else {
            return true;
        };
        if start > end || end > client_text.len() {
            return true;
        }
        let deleted = &client_text[start..end];
        let before = start.checked_sub(1).and_then(|i| bytes.get(i).copied());
        let after = bytes.get(end).copied();
        if deleted.contains('\r')
            || ch.insert.contains('\r')
            || (deleted == "\n" && ch.insert == "\n")
            || (before == Some(b'\r') && ch.insert.starts_with('\n'))
            || (ch.insert.ends_with('\r') && after == Some(b'\n'))
        {
            return true;
        }
    }
    false
}

fn sliding_window_allow(
    window: &mut VecDeque<Instant>,
    now: Instant,
    span: Duration,
    max_events: usize,
) -> bool {
    while let Some(&oldest) = window.front() {
        if now.saturating_duration_since(oldest) >= span {
            window.pop_front();
        } else {
            break;
        }
    }
    if window.len() >= max_events {
        return false;
    }
    window.push_back(now);
    true
}

fn close_reason_for_code(code: u16) -> &'static str {
    match code {
        WS_CLOSE_REPLACED => "replaced",
        WS_CLOSE_ENDED_BY_USER => "session ended",
        WS_CLOSE_UNAUTHORIZED => "session expired",
        _ => "closed",
    }
}

/// Stateful collab protocol engine enforcing F-060 wire semantics, rate limits,
/// reset circuit breaker, CRLF divergence detection, and audit coalescing.
pub struct ProtocolEngine<R = OsRandom, C = SystemClock> {
    config: AdapterConfig,
    session: Arc<SessionService<R, C>>,
    ipc_tx: SyncSender<IpcRequest>,
    feed_rx: Receiver<FeedBatch>,
    audit_tx: Option<SyncSender<WebAuditEntry>>,
    rng: R,
    clock: C,
    feed_ring: FeedRing,
    ring_generation: Option<u64>,
    client_text: Option<ClientText>,
    snapshot_rev: u64,
    doc_read_only: bool,
    active_client_id: Option<String>,
    pending_push: Option<PendingPush>,
    msg_timestamps: VecDeque<Instant>,
    snapshot_timestamps: VecDeque<Instant>,
    reset_timestamps: VecDeque<Instant>,
    audit: Arc<Mutex<AuditCoalescer>>,
    permanently_closed: Option<String>,
    next_req_seq: u64,
}

impl<R: RandomSource, C: Clock> ProtocolEngine<R, C> {
    /// Constructs a new [`ProtocolEngine`] backed by the given channels, RNG, and clock.
    pub fn new(
        config: AdapterConfig,
        session: Arc<SessionService<R, C>>,
        ipc_tx: SyncSender<IpcRequest>,
        feed_rx: Receiver<FeedBatch>,
        audit_tx: Option<SyncSender<WebAuditEntry>>,
        rng: R,
        clock: C,
    ) -> Self {
        Self::with_shared_audit(
            config,
            session,
            ipc_tx,
            feed_rx,
            audit_tx,
            Arc::new(Mutex::new(AuditCoalescer::new())),
            rng,
            clock,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_shared_audit(
        config: AdapterConfig,
        session: Arc<SessionService<R, C>>,
        ipc_tx: SyncSender<IpcRequest>,
        feed_rx: Receiver<FeedBatch>,
        audit_tx: Option<SyncSender<WebAuditEntry>>,
        audit: Arc<Mutex<AuditCoalescer>>,
        rng: R,
        clock: C,
    ) -> Self {
        Self {
            config,
            session,
            ipc_tx,
            feed_rx,
            audit_tx,
            rng,
            clock,
            feed_ring: FeedRing::new(),
            ring_generation: None,
            client_text: None,
            snapshot_rev: 0,
            doc_read_only: false,
            active_client_id: None,
            pending_push: None,
            msg_timestamps: VecDeque::with_capacity(MAX_MESSAGES_PER_SEC + 1),
            snapshot_timestamps: VecDeque::with_capacity(MAX_SNAPSHOTS_PER_SEC + 1),
            reset_timestamps: VecDeque::with_capacity(MAX_RESETS_PER_WINDOW + 1),
            audit,
            permanently_closed: None,
            next_req_seq: 1,
        }
    }

    fn next_request_id(&mut self) -> String {
        let id = self.next_req_seq;
        self.next_req_seq = self.next_req_seq.saturating_add(1);
        format!("web-req-{id}")
    }

    fn reply_deadline(&self) -> Instant {
        self.clock.now().mono + self.config.reply_timeout
    }

    fn mint_client_id(&mut self) -> String {
        let mut bytes = [0u8; 12];
        if self.rng.fill_bytes(&mut bytes).is_ok() {
            format!("web-{}", URL_SAFE_NO_PAD.encode(bytes))
        } else {
            let id = self.next_req_seq;
            self.next_req_seq = self.next_req_seq.saturating_add(1);
            format!("web-cid-{id}")
        }
    }

    fn record_audit(&self, kind: WebAuditKind) {
        let now = self.clock.now();
        let entry = self
            .audit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(kind, now);
        if let Some(ref tx) = self.audit_tx {
            let _ = tx.try_send(entry);
        }
    }

    fn send_msg<T: WsTransport>(transport: &mut T, msg: &ServerMessage) -> SessionAction {
        let json = serialize_server_message(msg);
        match transport.send_text(&json) {
            Ok(()) => SessionAction::KeepOpen,
            Err(err) => SessionAction::Close {
                code: err.close_code(),
                reason: "write failed",
            },
        }
    }

    fn send_error<T: WsTransport>(
        &self,
        transport: &mut T,
        code: i64,
        reason: impl Into<String>,
        actual_revision: Option<u64>,
        audit_refusal: bool,
    ) -> SessionAction {
        if audit_refusal {
            self.record_audit(WebAuditKind::WriteRefused(code));
        }
        Self::send_msg(
            transport,
            &ServerMessage::Error {
                code,
                reason: reason.into(),
                actual_revision,
            },
        )
    }

    fn send_closed<T: WsTransport>(
        &mut self,
        transport: &mut T,
        reason: String,
        permanent: bool,
    ) -> SessionAction {
        if permanent {
            self.permanently_closed = Some(reason.clone());
        }
        let _ = Self::send_msg(transport, &ServerMessage::Closed { reason });
        SessionAction::Close {
            code: 1000,
            reason: "session closed",
        }
    }

    fn fetch_snapshot(&mut self) -> Result<SnapshotPayload, SnapshotFetchError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
        let req = IpcRequest {
            client_id: ClientId("web:adapter".into()),
            request_id: self.next_request_id(),
            request: RpcRequest::WebSnapshot {
                capability: self.config.capability,
                expected_document_key: self.config.document_key,
                expected_generation: None,
            },
            reply: reply_tx,
        };
        let reply_deadline = self.reply_deadline();
        match self.ipc_tx.try_send(req) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(SnapshotFetchError::EditorBusy),
            Err(TrySendError::Disconnected(_)) => {
                return Err(SnapshotFetchError::Closed("editor stopped".into()));
            }
        }
        let raw_reply = match self.clock.recv_until(&reply_rx, reply_deadline) {
            Ok(body) => body,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return Err(SnapshotFetchError::Timeout);
            }
        };
        let val = JsonValue::parse_with_limits(&raw_reply, &Limits::default()).map_err(|_| {
            SnapshotFetchError::ReducerError(JSON_RPC_SERVER_ERROR, "bad reply".into())
        })?;
        if let Some(err_obj) = val.get("error") {
            let code = err_obj
                .get("code")
                .and_then(JsonValue::as_i64)
                .unwrap_or(JSON_RPC_SERVER_ERROR);
            let message = err_obj
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("snapshot refused")
                .to_owned();
            if code == ERR_LIMIT_EXCEEDED && message.contains("1 MiB") {
                return Err(SnapshotFetchError::Closed(REASON_DOC_OVER_1MIB.into()));
            }
            if code == ERR_WRONG_DOCUMENT {
                return Err(SnapshotFetchError::Closed(message));
            }
            return Err(SnapshotFetchError::ReducerError(code, message));
        }

        let generation = val
            .get("generation")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| {
                SnapshotFetchError::ReducerError(JSON_RPC_SERVER_ERROR, "missing generation".into())
            })?;
        let revision = val
            .get("revision")
            .and_then(JsonValue::as_u64)
            .ok_or_else(|| {
                SnapshotFetchError::ReducerError(JSON_RPC_SERVER_ERROR, "missing revision".into())
            })?;
        let doc_read_only = val
            .get("doc_read_only")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let text = val
            .get("text")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                SnapshotFetchError::ReducerError(JSON_RPC_SERVER_ERROR, "missing text".into())
            })?
            .to_owned();

        let client_text = ClientText::from_snapshot(text.clone(), revision, generation)
            .map_err(|_| SnapshotFetchError::Closed(REASON_DOC_OVER_1MIB.into()))?;
        if self.ring_generation != Some(generation) {
            self.feed_ring.clear();
            self.ring_generation = Some(generation);
        }
        self.client_text = Some(client_text);
        self.snapshot_rev = revision;
        self.doc_read_only = doc_read_only;
        self.pending_push = None;

        let client_id = self.mint_client_id();
        self.active_client_id = Some(client_id.clone());
        let (editable, reason) = compute_editable(self.config.cli_trust, doc_read_only);
        Ok(SnapshotPayload {
            generation,
            revision,
            editable,
            reason,
            client_id,
            text,
        })
    }

    /// Triggers a server `reset`, enforcing the 3-resets / 10 s circuit breaker (`F-060-UNW-52`, `A-06`).
    fn trigger_reset<T: WsTransport>(
        &mut self,
        transport: &mut T,
        reason: ResetReason,
    ) -> SessionAction {
        let now = self.clock.now().mono;
        while let Some(&oldest) = self.reset_timestamps.front() {
            if now.saturating_duration_since(oldest) >= RESET_BREAKER_WINDOW {
                self.reset_timestamps.pop_front();
            } else {
                break;
            }
        }
        self.reset_timestamps.push_back(now);
        if self.reset_timestamps.len() >= MAX_RESETS_PER_WINDOW {
            return self.send_closed(transport, REASON_UNSTABLE_SESSION.into(), false);
        }

        match self.fetch_snapshot() {
            Ok(snapshot) => Self::send_msg(transport, &ServerMessage::Reset { reason, snapshot }),
            Err(SnapshotFetchError::Closed(close_reason)) => {
                self.send_closed(transport, close_reason, true)
            }
            Err(
                SnapshotFetchError::EditorBusy
                | SnapshotFetchError::Timeout
                | SnapshotFetchError::ReducerError(..),
            ) => self.send_closed(transport, "editor unavailable".into(), false),
        }
    }

    /// Authenticates a newly upgraded connection's first text frame and sends the initial snapshot.
    ///
    /// Pre-authentication refusals NEVER record audit entries (`F-060-UNW-40`).
    ///
    /// # Errors
    /// Returns the WebSocket close code (`4401` or `4429`) if authentication fails or the session cannot attach.
    pub fn authenticate_and_attach<T: WsTransport>(
        &mut self,
        transport: &mut T,
        raw_first_text: &str,
        upgraded_at: ClockSample,
    ) -> Result<SocketId, u16> {
        let Ok(ClientMessage::Auth { secret }) = parse_client_message(raw_first_text, true) else {
            transport.send_close(WS_CLOSE_UNAUTHORIZED, "auth required");
            return Err(WS_CLOSE_UNAUTHORIZED);
        };
        let auth = match self.session.authenticate_socket(&secret, upgraded_at) {
            Ok(auth) => auth,
            Err(err) => {
                let code = err.close_code();
                transport.send_close(code, "unauthorized");
                return Err(code);
            }
        };
        match self.attach_authenticated(transport, auth.socket_id) {
            SessionAction::KeepOpen => Ok(auth.socket_id),
            SessionAction::Close { code, reason } => {
                self.session.disconnect_socket(auth.socket_id);
                transport.send_close(code, reason);
                Err(code)
            }
        }
    }

    /// Attaches an already-authenticated socket, emits `SessionStarted` audit, and sends the initial snapshot.
    pub fn attach_authenticated<T: WsTransport>(
        &mut self,
        transport: &mut T,
        _socket_id: SocketId,
    ) -> SessionAction {
        let _ = self.poll_feed::<T>(None);
        self.record_audit(WebAuditKind::SessionStarted);
        if let Some(reason) = self.permanently_closed.clone() {
            return self.send_closed(transport, reason, true);
        }
        match self.fetch_snapshot() {
            Ok(snapshot) => Self::send_msg(transport, &ServerMessage::Snapshot(snapshot)),
            Err(SnapshotFetchError::Closed(reason)) => self.send_closed(transport, reason, true),
            Err(SnapshotFetchError::EditorBusy) => {
                self.send_closed(transport, REASON_EDITOR_BUSY.into(), false)
            }
            Err(SnapshotFetchError::Timeout | SnapshotFetchError::ReducerError(..)) => {
                self.send_closed(transport, "editor unavailable".into(), false)
            }
        }
    }

    /// Processes one incoming [`WsEvent`] for an authenticated socket.
    pub fn handle_ws_event<T: WsTransport>(
        &mut self,
        transport: &mut T,
        socket_id: SocketId,
        event: WsEvent,
    ) -> SessionAction {
        if let Err(code) = self.session.check_active_socket(socket_id) {
            return SessionAction::Close {
                code,
                reason: close_reason_for_code(code),
            };
        }

        match event {
            WsEvent::Idle => self.poll_feed(Some(transport)),
            WsEvent::Closed(_) => SessionAction::Close {
                code: 1000,
                reason: "peer closed",
            },
            WsEvent::ControlPing | WsEvent::ControlPong => {
                let now = self.clock.now().mono;
                if !sliding_window_allow(
                    &mut self.msg_timestamps,
                    now,
                    RATE_WINDOW,
                    MAX_MESSAGES_PER_SEC,
                ) {
                    return self.send_error(
                        transport,
                        ERR_LIMIT_EXCEEDED,
                        "rate limit exceeded",
                        None,
                        true,
                    );
                }
                SessionAction::KeepOpen
            }
            WsEvent::Text(raw) => self.handle_authenticated_text(transport, &raw),
        }
    }

    fn handle_authenticated_text<T: WsTransport>(
        &mut self,
        transport: &mut T,
        raw: &str,
    ) -> SessionAction {
        let now = self.clock.now().mono;
        if !sliding_window_allow(
            &mut self.msg_timestamps,
            now,
            RATE_WINDOW,
            MAX_MESSAGES_PER_SEC,
        ) {
            return self.send_error(
                transport,
                ERR_LIMIT_EXCEEDED,
                "rate limit exceeded",
                None,
                true,
            );
        }

        let msg = match parse_client_message(raw, self.config.cli_trust) {
            Ok(msg) => msg,
            Err(ProtocolError { code, reason }) => {
                let audit = code == ERR_CAPABILITY_DENIED
                    || code == ERR_LIMIT_EXCEEDED
                    || code == JSON_RPC_INVALID_PARAMS;
                return self.send_error(transport, code, reason, None, audit);
            }
        };

        // Drain pending feed batches first so revision checks and ring reads are current.
        let feed_action = self.poll_feed(Some(transport));
        if feed_action != SessionAction::KeepOpen {
            return feed_action;
        }

        match msg {
            ClientMessage::Auth { .. } => self.send_error(
                transport,
                JSON_RPC_INVALID_PARAMS,
                "already authenticated",
                None,
                false,
            ),
            ClientMessage::Pull { revision, snapshot } => {
                self.handle_pull(transport, revision, snapshot)
            }
            ClientMessage::Push {
                base_revision,
                client_id,
                changes,
            } => self.handle_push(transport, base_revision, client_id, changes),
            ClientMessage::Command {
                name,
                base_revision,
            } => self.handle_command(transport, name, base_revision),
        }
    }

    fn send_updates_since<T: WsTransport>(
        &mut self,
        transport: &mut T,
        since_rev: u64,
    ) -> SessionAction {
        let current_rev = self.client_text.as_ref().map_or(0, ClientText::revision);
        if since_rev == current_rev {
            return Self::send_msg(
                transport,
                &ServerMessage::Updates {
                    revision: current_rev,
                    entries: Vec::new(),
                },
            );
        }
        if self.feed_ring.newest_revision().is_none() {
            return self.trigger_reset(transport, ResetReason::Behind);
        }
        match self.feed_ring.since(since_rev) {
            RingRead::Entries(entries) => {
                let last_rev = entries.last().map_or(current_rev, |e| e.revision);
                Self::send_msg(
                    transport,
                    &ServerMessage::Updates {
                        revision: last_rev,
                        entries,
                    },
                )
            }
            RingRead::UpToDate if since_rev == current_rev => Self::send_msg(
                transport,
                &ServerMessage::Updates {
                    revision: current_rev,
                    entries: Vec::new(),
                },
            ),
            RingRead::UpToDate | RingRead::Behind => {
                self.trigger_reset(transport, ResetReason::Behind)
            }
        }
    }

    fn handle_pull<T: WsTransport>(
        &mut self,
        transport: &mut T,
        revision: Option<u64>,
        snapshot: bool,
    ) -> SessionAction {
        if snapshot {
            let now = self.clock.now().mono;
            if !sliding_window_allow(
                &mut self.snapshot_timestamps,
                now,
                RATE_WINDOW,
                MAX_SNAPSHOTS_PER_SEC,
            ) {
                return self.send_error(
                    transport,
                    ERR_LIMIT_EXCEEDED,
                    "snapshot rate limit exceeded",
                    None,
                    true,
                );
            }
            return match self.fetch_snapshot() {
                Ok(snap) => Self::send_msg(transport, &ServerMessage::Snapshot(snap)),
                Err(SnapshotFetchError::EditorBusy) => self.send_error(
                    transport,
                    JSON_RPC_SERVER_ERROR,
                    REASON_EDITOR_BUSY,
                    None,
                    false,
                ),
                Err(SnapshotFetchError::Closed(reason)) => {
                    self.send_closed(transport, reason, true)
                }
                Err(SnapshotFetchError::Timeout) => {
                    self.send_closed(transport, "editor unavailable".into(), false)
                }
                Err(SnapshotFetchError::ReducerError(code, msg)) => {
                    self.send_error(transport, code, msg, None, false)
                }
            };
        }

        let Some(rev) = revision else {
            return self.send_error(
                transport,
                JSON_RPC_INVALID_PARAMS,
                "missing pull revision",
                None,
                false,
            );
        };
        self.send_updates_since(transport, rev)
    }

    fn handle_push<T: WsTransport>(
        &mut self,
        transport: &mut T,
        base_revision: u64,
        client_id: String,
        changes: Vec<ClientChange>,
    ) -> SessionAction {
        let Some(ref ct) = self.client_text else {
            return self.trigger_reset(transport, ResetReason::Behind);
        };
        let current_rev = ct.revision();
        let current_gen = ct.generation();
        if base_revision != current_rev {
            let act = self.send_error(
                transport,
                ERR_REVISION_CONFLICT,
                "revision mismatch",
                Some(current_rev),
                false,
            );
            if act != SessionAction::KeepOpen {
                return act;
            }
            return self.send_updates_since(transport, base_revision);
        }

        let planned = match ct.plan(&changes) {
            Ok(planned) => planned,
            Err(err) => {
                let code = match err {
                    OffsetError::OutOfBounds
                    | OffsetError::Overlap
                    | OffsetError::SplitsSurrogatePair => JSON_RPC_INVALID_PARAMS,
                    OffsetError::TooManyRanges
                    | OffsetError::InsertTooLarge
                    | OffsetError::DocTooLarge => ERR_LIMIT_EXCEEDED,
                };
                return self.send_error(transport, code, err.to_string(), None, true);
            }
        };

        let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
        let req = IpcRequest {
            client_id: ClientId(client_id.clone()),
            request_id: self.next_request_id(),
            request: RpcRequest::WebOffsetEdit {
                capability: self.config.capability,
                expected_document_key: self.config.document_key,
                expected_generation: current_gen,
                base_revision: BufferRevision::from_u64(base_revision),
                changes: planned,
                label: "browser edit".to_owned(),
            },
            reply: reply_tx,
        };
        let reply_deadline = self.reply_deadline();
        match self.ipc_tx.try_send(req) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return self.send_error(
                    transport,
                    JSON_RPC_SERVER_ERROR,
                    REASON_EDITOR_BUSY,
                    None,
                    true,
                );
            }
            Err(TrySendError::Disconnected(_)) => {
                return self.send_closed(transport, "editor stopped".into(), true);
            }
        }

        let raw_reply = match self.clock.recv_until(&reply_rx, reply_deadline) {
            Ok(body) => body,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return self.trigger_reset(transport, ResetReason::ReplyTimeout);
            }
        };

        self.handle_push_reply(transport, base_revision, client_id, changes, &raw_reply)
    }

    fn handle_reducer_conflict<T: WsTransport>(
        &mut self,
        transport: &mut T,
        base_revision: u64,
        message: String,
        actual_revision: Option<u64>,
    ) -> SessionAction {
        // Silently ingest queued feed batches first so updates are emitted ONCE right after error 1001.
        let _ = self.poll_feed::<T>(None);
        if let Some(reason) = self.permanently_closed.clone() {
            return self.send_closed(transport, reason, true);
        }
        if self.client_text.is_none() {
            return self.trigger_reset(transport, ResetReason::Reload);
        }
        let actual =
            actual_revision.or_else(|| self.client_text.as_ref().map(ClientText::revision));
        let err_act = self.send_error(transport, ERR_REVISION_CONFLICT, message, actual, false);
        if err_act != SessionAction::KeepOpen {
            return err_act;
        }
        self.send_updates_since(transport, base_revision)
    }

    fn handle_push_reply<T: WsTransport>(
        &mut self,
        transport: &mut T,
        base_revision: u64,
        client_id: String,
        changes: Vec<ClientChange>,
        raw_reply: &str,
    ) -> SessionAction {
        match parse_reducer_reply(raw_reply) {
            Ok(ReducerReply::Committed { revision }) => {
                self.pending_push = Some(PendingPush {
                    expected_revision: revision,
                    client_id,
                    pushed_changes: changes,
                });
                self.poll_feed(Some(transport))
            }
            Ok(ReducerReply::Success) => self.poll_feed(Some(transport)),
            Ok(ReducerReply::Error {
                code: ERR_REVISION_CONFLICT,
                message,
                actual_revision,
            }) => self.handle_reducer_conflict(transport, base_revision, message, actual_revision),
            Ok(ReducerReply::Error { code, message, .. }) => {
                self.send_error(transport, code, message, None, true)
            }
            Err(reason) => self.send_error(transport, JSON_RPC_SERVER_ERROR, reason, None, true),
        }
    }

    fn handle_command<T: WsTransport>(
        &mut self,
        transport: &mut T,
        name: WebCommandName,
        base_revision: u64,
    ) -> SessionAction {
        let Some(ref ct) = self.client_text else {
            return self.trigger_reset(transport, ResetReason::Behind);
        };
        let current_rev = ct.revision();
        let current_gen = ct.generation();
        if base_revision != current_rev {
            let act = self.send_error(
                transport,
                ERR_REVISION_CONFLICT,
                "revision mismatch",
                Some(current_rev),
                false,
            );
            if act != SessionAction::KeepOpen {
                return act;
            }
            return self.send_updates_since(transport, base_revision);
        }

        let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
        let req = IpcRequest {
            client_id: ClientId(
                self.active_client_id
                    .clone()
                    .unwrap_or_else(|| "web:adapter".to_owned()),
            ),
            request_id: self.next_request_id(),
            request: RpcRequest::WebCommand {
                capability: self.config.capability,
                expected_document_key: self.config.document_key,
                expected_generation: current_gen,
                base_revision: BufferRevision::from_u64(base_revision),
                name,
            },
            reply: reply_tx,
        };
        let reply_deadline = self.reply_deadline();
        match self.ipc_tx.try_send(req) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return self.send_error(
                    transport,
                    JSON_RPC_SERVER_ERROR,
                    REASON_EDITOR_BUSY,
                    None,
                    true,
                );
            }
            Err(TrySendError::Disconnected(_)) => {
                return self.send_closed(transport, "editor stopped".into(), true);
            }
        }

        let raw_reply = match self.clock.recv_until(&reply_rx, reply_deadline) {
            Ok(body) => body,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                return self.trigger_reset(transport, ResetReason::ReplyTimeout);
            }
        };

        match parse_reducer_reply(&raw_reply) {
            Ok(ReducerReply::Committed { .. } | ReducerReply::Success) => {
                self.record_audit(WebAuditKind::BrowserCommand(name));
                self.poll_feed(Some(transport))
            }
            Ok(ReducerReply::Error {
                code: ERR_REVISION_CONFLICT,
                message,
                actual_revision,
            }) => self.handle_reducer_conflict(transport, base_revision, message, actual_revision),
            Ok(ReducerReply::Error { code, message, .. }) => {
                self.send_error(transport, code, message, None, true)
            }
            Err(reason) => self.send_error(transport, JSON_RPC_SERVER_ERROR, reason, None, true),
        }
    }

    /// Drains pending [`FeedBatch`] items from the editor thread and pushes live updates/resets/close.
    pub fn poll_feed<T: WsTransport>(&mut self, mut transport: Option<&mut T>) -> SessionAction {
        loop {
            match self.feed_rx.try_recv() {
                Ok(batch) => {
                    let action = self.apply_feed_batch(batch, transport.as_deref_mut());
                    if action != SessionAction::KeepOpen {
                        return action;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {
                    return SessionAction::KeepOpen;
                }
            }
        }
    }

    fn apply_feed_batch<T: WsTransport>(
        &mut self,
        batch: FeedBatch,
        transport: Option<&mut T>,
    ) -> SessionAction {
        match batch {
            FeedBatch::Closed { reason } => {
                self.feed_ring.clear();
                self.pending_push = None;
                self.permanently_closed = Some(reason.clone());
                if let Some(ws) = transport {
                    return self.send_closed(ws, reason, true);
                }
                SessionAction::KeepOpen
            }
            FeedBatch::Reset { reason, .. } => {
                self.feed_ring.clear();
                self.pending_push = None;
                if let Some(ws) = transport {
                    return self.trigger_reset(ws, reason);
                }
                self.client_text = None;
                SessionAction::KeepOpen
            }
            FeedBatch::Entries {
                generation,
                entries,
            } => self.apply_feed_entries(generation, entries, transport),
        }
    }

    fn apply_feed_entries<T: WsTransport>(
        &mut self,
        generation: u64,
        entries: Vec<FeedEntry>,
        transport: Option<&mut T>,
    ) -> SessionAction {
        let Some(ct) = self.client_text.as_mut() else {
            if self.ring_generation != Some(generation) {
                self.feed_ring.clear();
                self.ring_generation = Some(generation);
            }
            for entry in entries {
                self.feed_ring.push(entry);
            }
            return SessionAction::KeepOpen;
        };

        if generation != ct.generation() {
            self.feed_ring.clear();
            self.pending_push = None;
            if let Some(ws) = transport {
                return self.trigger_reset(ws, ResetReason::Replaced);
            }
            self.client_text = None;
            return SessionAction::KeepOpen;
        }

        let mut to_send = Vec::new();
        let mut trigger_divergence = false;
        let mut exceeded_1mib = false;

        for mut entry in entries {
            // Snapshot/feed consistency rule (D-INTERFACES.md §5): discard <= snapshot_rev / current_rev.
            if entry.revision <= self.snapshot_rev || entry.revision <= ct.revision() {
                continue;
            }
            if entry.revision != ct.revision().saturating_add(1) {
                trigger_divergence = true;
                break;
            }

            if let Some(pending) = self.pending_push.take() {
                if pending.expected_revision == entry.revision {
                    if !same_change(&entry.changes, &pending.pushed_changes) {
                        trigger_divergence = true;
                        break;
                    }
                    entry.origin = FeedOrigin::Web(ClientId(pending.client_id));
                } else if pending.expected_revision > entry.revision {
                    self.pending_push = Some(pending);
                }
            }

            if entry_diverges_on_crlf(ct.client_text(), &entry.changes) {
                trigger_divergence = true;
                break;
            }

            ct.apply_client_changes(entry.revision, &entry.changes);
            if ct.client_text().len() > MAX_WEB_DOC_BYTES {
                exceeded_1mib = true;
                break;
            }
            self.feed_ring.push(entry.clone());
            to_send.push(entry);
        }

        if exceeded_1mib {
            self.feed_ring.clear();
            self.pending_push = None;
            if let Some(ws) = transport {
                return self.send_closed(ws, REASON_DOC_OVER_1MIB.into(), true);
            }
            self.permanently_closed = Some(REASON_DOC_OVER_1MIB.into());
            return SessionAction::KeepOpen;
        }

        if trigger_divergence {
            self.pending_push = None;
            if let Some(ws) = transport {
                return self.trigger_reset(ws, ResetReason::Divergence);
            }
            self.client_text = None;
            return SessionAction::KeepOpen;
        }

        if let Some(ws) = transport {
            if let Some(last) = to_send.last() {
                let last_rev = last.revision;
                return Self::send_msg(
                    ws,
                    &ServerMessage::Updates {
                        revision: last_rev,
                        entries: to_send,
                    },
                );
            }
        }
        SessionAction::KeepOpen
    }

    /// Records disconnection of `socket_id` (keeps `FeedRing` and session secret intact for reconnect).
    pub fn disconnect_active(&mut self, socket_id: SocketId) {
        self.session.disconnect_socket(socket_id);
        self.pending_push = None;
        self.record_audit(WebAuditKind::SessionEnded);
    }

    /// Returns the current coalesced audit entries.
    pub fn audit_snapshot(&self) -> Vec<WebAuditEntry> {
        self.audit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// Returns the mirrored client LF text if initialized.
    pub const fn client_text(&self) -> Option<&ClientText> {
        self.client_text.as_ref()
    }

    /// Returns the persistent [`FeedRing`].
    pub const fn feed_ring(&self) -> &FeedRing {
        &self.feed_ring
    }

    /// Returns the active server-assigned `client_id`, if attached.
    pub fn active_client_id(&self) -> Option<&str> {
        self.active_client_id.as_deref()
    }

    /// Returns whether the bound document session has permanently closed.
    pub const fn is_permanently_closed(&self) -> bool {
        self.permanently_closed.is_some()
    }
}

struct AuthenticatedConn {
    ws: RawWebSocket,
    _lease: ConnectionLease,
    auth: AuthSuccess,
}

fn run_pre_auth_handshake(
    mut conn: UpgradedConnection,
    session: &SessionService<OsRandom, SystemClock>,
    stop: &AtomicBool,
    auth_deadline: Duration,
    auth_tx: &SyncSender<AuthenticatedConn>,
) {
    let mut control_window: VecDeque<Instant> = VecDeque::with_capacity(MAX_MESSAGES_PER_SEC + 1);
    while !stop.load(Ordering::SeqCst) {
        let now = SystemClock.now();
        if elapsed_clock(conn.upgraded_at, now) > auth_deadline {
            conn.ws.send_close(WS_CLOSE_UNAUTHORIZED, "auth timeout");
            return;
        }
        match conn.ws.read_next_event(COORDINATOR_POLL_INTERVAL) {
            Ok(WsEvent::Idle) => {}
            Ok(WsEvent::Closed(_)) | Err(_) => return,
            Ok(WsEvent::ControlPing | WsEvent::ControlPong) => {
                if !sliding_window_allow(
                    &mut control_window,
                    Instant::now(),
                    RATE_WINDOW,
                    MAX_MESSAGES_PER_SEC,
                ) {
                    conn.ws
                        .send_close(WS_CLOSE_POLICY_VIOLATION, "rate limit exceeded");
                    return;
                }
            }
            Ok(WsEvent::Text(raw)) => {
                let Ok(ClientMessage::Auth { secret }) = parse_client_message(&raw, true) else {
                    conn.ws.send_close(WS_CLOSE_UNAUTHORIZED, "auth required");
                    return;
                };
                match session.authenticate_socket(&secret, conn.upgraded_at) {
                    Ok(auth) => {
                        conn.lease.promote_to_authenticated();
                        let handed = AuthenticatedConn {
                            ws: conn.ws,
                            _lease: conn.lease,
                            auth,
                        };
                        if let Err(mpsc::SendError(mut returned)) = auth_tx.send(handed) {
                            session.disconnect_socket(returned.auth.socket_id);
                            returned.ws.send_close(1001, "server shutting down");
                        }
                        return;
                    }
                    Err(err) => {
                        conn.ws.send_close(err.close_code(), "unauthorized");
                        return;
                    }
                }
            }
        }
    }
    conn.ws.send_close(1001, "server shutting down");
}

fn close_active_conn(
    engine: &mut ProtocolEngine<OsRandom, SystemClock>,
    mut conn: AuthenticatedConn,
    code: u16,
    reason: &'static str,
) {
    conn.ws.send_close(code, reason);
    engine.disconnect_active(conn.auth.socket_id);
}

fn coordinator_loop(
    mut engine: ProtocolEngine<OsRandom, SystemClock>,
    auth_rx: &Receiver<AuthenticatedConn>,
    stop: &AtomicBool,
    running: &AtomicBool,
) {
    let mut active: Option<AuthenticatedConn> = None;

    while !stop.load(Ordering::SeqCst) {
        // Accept newly authenticated sockets, displacing any existing socket with 4000.
        while let Ok(mut incoming) = auth_rx.try_recv() {
            if let Some(old) = active.take() {
                let code = engine
                    .session
                    .check_active_socket(old.auth.socket_id)
                    .err()
                    .unwrap_or(WS_CLOSE_REPLACED);
                close_active_conn(&mut engine, old, code, close_reason_for_code(code));
            }
            match engine.attach_authenticated(&mut incoming.ws, incoming.auth.socket_id) {
                SessionAction::KeepOpen => active = Some(incoming),
                SessionAction::Close { code, reason } => {
                    close_active_conn(&mut engine, incoming, code, reason);
                }
            }
        }

        if let Some(mut conn) = active.take() {
            if let Err(code) = engine.session.check_active_socket(conn.auth.socket_id) {
                close_active_conn(&mut engine, conn, code, close_reason_for_code(code));
                continue;
            }
            let feed_act = engine.poll_feed(Some(&mut conn.ws));
            if let SessionAction::Close { code, reason } = feed_act {
                close_active_conn(&mut engine, conn, code, reason);
                continue;
            }
            match conn.ws.read_next_event(COORDINATOR_POLL_INTERVAL) {
                Ok(event) => {
                    match engine.handle_ws_event(&mut conn.ws, conn.auth.socket_id, event) {
                        SessionAction::KeepOpen => active = Some(conn),
                        SessionAction::Close { code, reason } => {
                            close_active_conn(&mut engine, conn, code, reason);
                        }
                    }
                }
                Err(err) => {
                    close_active_conn(&mut engine, conn, err.close_code(), "transport closed");
                }
            }
        } else {
            let _ = engine.poll_feed::<RawWebSocket>(None);
            match auth_rx.recv_timeout(COORDINATOR_POLL_INTERVAL) {
                Ok(mut incoming) => {
                    match engine.attach_authenticated(&mut incoming.ws, incoming.auth.socket_id) {
                        SessionAction::KeepOpen => active = Some(incoming),
                        SessionAction::Close { code, reason } => {
                            close_active_conn(&mut engine, incoming, code, reason);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    if let Some(conn) = active.take() {
        close_active_conn(&mut engine, conn, 1001, "server shutting down");
    }
    running.store(false, Ordering::SeqCst);
}

/// Live loopback HTTP + raw-frame WebSocket + collab protocol adapter server handle.
pub struct WebAdapter {
    addr: SocketAddr,
    session: Arc<SessionService<OsRandom, SystemClock>>,
    audit: Arc<Mutex<AuditCoalescer>>,
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    http_server: Option<WebHttpServer>,
    coordinator: Option<JoinHandle<()>>,
}

impl WebAdapter {
    /// Starts the loopback HTTP/WebSocket server and background collab coordinator thread.
    ///
    /// # Errors
    /// Returns [`io::Error`] if querying the listener address or spawning background threads fails.
    pub fn start(
        listener: TcpListener,
        config: AdapterConfig,
        session: Arc<SessionService<OsRandom, SystemClock>>,
        tracker: Arc<ConnectionTracker>,
        ipc_tx: SyncSender<IpcRequest>,
        feed_rx: Receiver<FeedBatch>,
        audit_tx: Option<SyncSender<WebAuditEntry>>,
    ) -> io::Result<Self> {
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let audit = Arc::new(Mutex::new(AuditCoalescer::new()));
        let (auth_tx, auth_rx) = mpsc::sync_channel::<AuthenticatedConn>(4);

        let http_timeouts = config.http_timeouts;
        let ws_config = config.ws_config;
        let auth_deadline = ws_config.auth_deadline;

        let engine = ProtocolEngine::with_shared_audit(
            config,
            Arc::clone(&session),
            ipc_tx,
            feed_rx,
            audit_tx,
            Arc::clone(&audit),
            OsRandom,
            SystemClock,
        );

        let stop_coord = Arc::clone(&stop);
        let running_coord = Arc::clone(&running);
        let coordinator = thread::Builder::new()
            .name("editxr-web-coord".to_string())
            .spawn(move || {
                coordinator_loop(engine, &auth_rx, &stop_coord, &running_coord);
            })?;

        let session_upgrade = Arc::clone(&session);
        let stop_upgrade = Arc::clone(&stop);
        let http_server = WebHttpServer::start(
            listener,
            Arc::clone(&session),
            tracker,
            http_timeouts,
            ws_config,
            move |conn| {
                run_pre_auth_handshake(
                    conn,
                    &session_upgrade,
                    &stop_upgrade,
                    auth_deadline,
                    &auth_tx,
                );
            },
        )?;

        Ok(Self {
            addr,
            session,
            audit,
            stop,
            running,
            http_server: Some(http_server),
            coordinator: Some(coordinator),
        })
    }

    /// Returns the bound `127.0.0.1:<port>` address.
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the shared [`SessionService`] handle.
    pub const fn session(&self) -> &Arc<SessionService<OsRandom, SystemClock>> {
        &self.session
    }

    /// Returns whether the coordinator thread is still running (`F-060-UNW-35`).
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Returns a snapshot of the coalesced web audit entries.
    pub fn audit_snapshot(&self) -> Vec<WebAuditEntry> {
        self.audit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    fn stop_internal(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(http) = self.http_server.take() {
            http.shutdown();
        }
        if let Some(handle) = self.coordinator.take() {
            let _ = handle.join();
        }
    }

    /// Cleanly shuts down the HTTP server and coordinator thread within 2 s (`F-060-EVT-26`).
    pub fn shutdown(mut self) {
        self.stop_internal();
    }
}

impl Drop for WebAdapter {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::{mpsc, Mutex};
    use std::thread;
    use std::time::{Instant, SystemTime};

    use editxr_core::client_text::{ClientChange, TextMirror};
    use editxr_core::command::{AppCommand, RpcEnvelope};
    use editxr_core::effect::Effect;
    use editxr_core::reducer::reduce;
    use editxr_core::state::{DiskIdentity, EditorState, PathKey};
    use editxr_core::text_feed::{FeedEntry, FeedOrigin, ResetReason};
    use editxr_document::{ClientId, DocumentRope, DocumentState};
    use editxr_ipc::json::JsonValue;

    use crate::protocol::{
        ERR_CAPABILITY_DENIED, ERR_LIMIT_EXCEEDED, ERR_REVISION_CONFLICT,
        JSON_RPC_METHOD_NOT_FOUND, JSON_RPC_SERVER_ERROR, REASON_DOC_OVER_1MIB, REASON_EDITOR_BUSY,
        REASON_NO_TRUST, REASON_UNSTABLE_SESSION,
    };
    use crate::session::{WS_CLOSE_ENDED_BY_USER, WS_CLOSE_UNAUTHORIZED};

    struct MockClock {
        sample: Mutex<ClockSample>,
    }

    impl MockClock {
        fn new() -> Self {
            Self {
                sample: Mutex::new(ClockSample {
                    mono: Instant::now(),
                    wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                }),
            }
        }

        fn now(&self) -> ClockSample {
            *self.sample.lock().expect("clock lock")
        }

        fn advance(&self, delta: Duration) {
            let mut g = self.sample.lock().expect("clock lock");
            g.mono += delta;
            g.wall += delta;
        }
    }

    #[derive(Clone)]
    struct SharedClock(Arc<MockClock>);

    impl Clock for SharedClock {
        fn now(&self) -> ClockSample {
            *self.0.sample.lock().expect("clock lock")
        }

        fn recv_until<T>(
            &self,
            rx: &Receiver<T>,
            deadline: Instant,
        ) -> Result<T, RecvTimeoutError> {
            let real_guard_start = Instant::now();
            loop {
                if self.now().mono >= deadline {
                    return Err(RecvTimeoutError::Timeout);
                }
                match rx.recv_timeout(Duration::from_millis(1)) {
                    Ok(msg) => {
                        if self.now().mono >= deadline {
                            return Err(RecvTimeoutError::Timeout);
                        }
                        return Ok(msg);
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        if self.now().mono >= deadline {
                            return Err(RecvTimeoutError::Timeout);
                        }
                        return Err(RecvTimeoutError::Disconnected);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        assert!(
                            real_guard_start.elapsed() < Duration::from_secs(30),
                            "SharedClock::recv_until stalled for 30 s without reply, disconnect, or clock.advance"
                        );
                    }
                }
            }
        }
    }

    #[derive(Default)]
    struct MockTransport {
        sent: Vec<String>,
        closed: Option<(u16, &'static str)>,
        incoming: VecDeque<Result<WsEvent, WsCloseError>>,
    }

    impl MockTransport {
        fn take_sent_json(&mut self) -> Vec<JsonValue> {
            self.sent
                .drain(..)
                .map(|s| JsonValue::parse(&s).expect("server must emit valid JSON"))
                .collect()
        }
    }

    impl WsTransport for MockTransport {
        fn read_next_event(&mut self, _poll_timeout: Duration) -> Result<WsEvent, WsCloseError> {
            self.incoming.pop_front().unwrap_or(Ok(WsEvent::Idle))
        }

        fn send_text(&mut self, text: &str) -> Result<(), WsCloseError> {
            self.sent.push(text.to_owned());
            Ok(())
        }

        fn send_close(&mut self, code: u16, reason: &'static str) {
            self.closed = Some((code, reason));
        }
    }

    fn make_editor(content: &str) -> (EditorState, DocumentKey, WebWriteCapability) {
        let key = DocumentKey {
            editor_instance_id: 7,
            open_generation: 1,
        };
        let path_key = PathKey {
            canonical_path: PathBuf::from("/tmp/test.md"),
            path_generation: 1,
        };
        let mut state = EditorState {
            document: DocumentState::new(
                DocumentRope::from_bytes(content.as_bytes()).expect("valid utf-8"),
            ),
            editor_instance_id: Some(7),
            last_open_generation: 1,
            document_key: Some(key),
            path_key: Some(path_key),
            disk_identity: Some(DiskIdentity {
                len: content.len() as u64,
                modified: None,
                unix_ids: Some((1, 42)),
                content_sha256: None,
            }),
            path_verified: true,
            ..EditorState::default()
        };
        state.document.set_commit_recording(true);
        let cap = state.enable_web_session();
        (state, key, cap)
    }

    fn spawn_real_reducer(
        mut state: EditorState,
        ipc_rx: Receiver<IpcRequest>,
        feed_tx: SyncSender<FeedBatch>,
    ) -> thread::JoinHandle<EditorState> {
        let mut mirror = TextMirror::from_document(&state.document).expect("mirror");
        thread::spawn(move || {
            while let Ok(req) = ipc_rx.recv() {
                let is_web_edit = matches!(
                    req.request,
                    editxr_core::command::RpcRequest::WebOffsetEdit { .. }
                );
                let client_id = req.client_id.clone();
                let effects = reduce(
                    &mut state,
                    AppCommand::Rpc(RpcEnvelope {
                        client_id: req.client_id,
                        request_id: req.request_id,
                        request: req.request,
                    }),
                );
                let drained = state.document.take_commit_records();
                if !drained.records.is_empty() {
                    let mut entries = Vec::new();
                    for rec in &drained.records {
                        let changes = mirror.apply_record(rec);
                        let origin = if is_web_edit {
                            FeedOrigin::Web(client_id.clone())
                        } else {
                            FeedOrigin::Terminal
                        };
                        entries.push(FeedEntry {
                            revision: rec.revision.get(),
                            origin,
                            changes,
                        });
                    }
                    let _ = feed_tx.try_send(FeedBatch::Entries {
                        generation: drained.generation,
                        entries,
                    });
                }
                for eff in effects {
                    if let Effect::SendRpc { body, .. } = eff {
                        let _ = req.reply.send(body);
                    }
                }
            }
            state
        })
    }

    struct EngineHarness {
        engine: ProtocolEngine<OsRandom, SharedClock>,
        clock: Arc<MockClock>,
        session: Arc<SessionService<OsRandom, SharedClock>>,
        secret: String,
        ipc_rx: Receiver<IpcRequest>,
        feed_tx: SyncSender<FeedBatch>,
        state: EditorState,
    }

    fn setup_engine(
        content: &str,
        cli_trust: bool,
        ipc_cap: usize,
        reply_timeout: Duration,
    ) -> EngineHarness {
        let (state, key, cap) = make_editor(content);
        let clock = Arc::new(MockClock::new());
        let session = Arc::new(SessionService::with_rng_and_clock(
            OsRandom,
            SharedClock(Arc::clone(&clock)),
        ));
        let token = session.mint_token().expect("mint token");
        let secret = session.exchange(&token).expect("exchange");
        let (ipc_tx, ipc_rx) = mpsc::sync_channel::<IpcRequest>(ipc_cap);
        let (feed_tx, feed_rx) = mpsc::sync_channel::<FeedBatch>(64);
        let mut cfg = AdapterConfig::new(cli_trust, cap, key);
        cfg.reply_timeout = reply_timeout;
        let engine = ProtocolEngine::new(
            cfg,
            Arc::clone(&session),
            ipc_tx,
            feed_rx,
            None,
            OsRandom,
            SharedClock(Arc::clone(&clock)),
        );
        EngineHarness {
            engine,
            clock,
            session,
            secret: secret.as_str().to_owned(),
            ipc_rx,
            feed_tx,
            state,
        }
    }

    // traceability: F-060 - F-060-EVT-07/EVT-08/EVT-11/UBI-22/UNW-40 pre-auth zero audit, snapshot, push echo client_id, and 1001 conflict updates
    // mutant: fail to stamp origin_client_id on own push echo or audit pre-auth refusal
    #[test]
    fn auth_push_echo_and_stale_conflict_updates() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            feed_tx,
            state,
            ..
        } = setup_engine("hello world", true, 8, DEFAULT_REPLY_TIMEOUT);
        let reducer_handle = spawn_real_reducer(state, ipc_rx, feed_tx.clone());
        let mut ws = MockTransport::default();

        assert_eq!(
            engine.authenticate_and_attach(&mut ws, r#"{"type":"pull","revision":0}"#, clock.now()),
            Err(WS_CLOSE_UNAUTHORIZED)
        );
        assert!(engine.audit_snapshot().is_empty());

        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth succeeds");
        let msgs = ws.take_sent_json();
        assert_eq!(
            msgs[0].get("type").and_then(JsonValue::as_str),
            Some("snapshot")
        );
        assert_eq!(
            msgs[0].get("editable").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            msgs[0].get("text").and_then(JsonValue::as_str),
            Some("hello world")
        );
        let client_id = msgs[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        let push_msg = format!(
            r#"{{"type":"push","base_revision":0,"client_id":"{client_id}","changes":[{{"from":5,"to":5,"insert":"!"}}]}}"#
        );
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push_msg)),
            SessionAction::KeepOpen
        );
        let _ = engine.poll_feed(Some(&mut ws));
        let updates = ws.take_sent_json();
        let entry0 = &updates[0]
            .get("entries")
            .and_then(JsonValue::as_array)
            .unwrap()[0];
        assert_eq!(entry0.get("revision").and_then(JsonValue::as_u64), Some(1));
        assert_eq!(
            entry0.get("origin_client_id").and_then(JsonValue::as_str),
            Some(client_id.as_str())
        );

        let stale_push = format!(
            r#"{{"type":"push","base_revision":0,"client_id":"{client_id}","changes":[{{"from":0,"to":0,"insert":"X"}}]}}"#
        );
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(stale_push)),
            SessionAction::KeepOpen
        );
        let conflict_msgs = ws.take_sent_json();
        assert_eq!(conflict_msgs.len(), 2);
        assert_eq!(
            conflict_msgs[0].get("code").and_then(JsonValue::as_i64),
            Some(ERR_REVISION_CONFLICT)
        );
        assert_eq!(
            conflict_msgs[0]
                .get("actual_revision")
                .and_then(JsonValue::as_u64),
            Some(1)
        );
        assert_eq!(
            conflict_msgs[1].get("type").and_then(JsonValue::as_str),
            Some("updates")
        );

        drop(engine);
        drop(feed_tx);
        let _final_state = reducer_handle.join().expect("reducer exit");
    }

    // traceability: F-060 - F-060-EVT-09/EVT-22/EVT-23/EVT-34/UNW-30 command quit refusal, undo audit, and reconnect pull catch-up without secret leak
    // mutant: M4 allow command "quit" or drop FeedRing on disconnect
    #[test]
    fn command_quit_refusal_undo_audit_and_reconnect_pull() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            feed_tx,
            state,
            ..
        } = setup_engine("hello world", true, 8, DEFAULT_REPLY_TIMEOUT);
        let reducer_handle = spawn_real_reducer(state, ipc_rx, feed_tx.clone());
        let mut ws = MockTransport::default();

        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        let cid = ws.take_sent_json()[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();
        engine.handle_ws_event(
            &mut ws,
            sock_id,
            WsEvent::Text(format!(
                r#"{{"type":"push","base_revision":0,"client_id":"{cid}","changes":[{{"from":5,"to":5,"insert":"!"}}]}}"#
            )),
        );
        let _ = engine.poll_feed(Some(&mut ws));
        let _ = ws.take_sent_json();

        engine.handle_ws_event(
            &mut ws,
            sock_id,
            WsEvent::Text(r#"{"type":"command","name":"quit","base_revision":1}"#.into()),
        );
        assert_eq!(
            ws.take_sent_json()[0]
                .get("code")
                .and_then(JsonValue::as_i64),
            Some(JSON_RPC_METHOD_NOT_FOUND)
        );

        engine.handle_ws_event(
            &mut ws,
            sock_id,
            WsEvent::Text(r#"{"type":"command","name":"undo","base_revision":1}"#.into()),
        );
        let _ = engine.poll_feed(Some(&mut ws));
        assert_eq!(
            ws.take_sent_json()[0]
                .get("type")
                .and_then(JsonValue::as_str),
            Some("updates")
        );

        engine.disconnect_active(sock_id);
        let sock_id2 = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("reconnect auth");
        let _ = ws.take_sent_json();
        engine.handle_ws_event(
            &mut ws,
            sock_id2,
            WsEvent::Text(r#"{"type":"pull","revision":0}"#.into()),
        );
        let pulled = ws.take_sent_json();
        assert_eq!(
            pulled[0]
                .get("entries")
                .and_then(JsonValue::as_array)
                .unwrap()
                .len(),
            2
        );

        let audit = engine.audit_snapshot();
        assert!(audit.iter().any(|e| e.kind == WebAuditKind::SessionStarted));
        assert!(audit
            .iter()
            .any(|e| e.kind == WebAuditKind::BrowserCommand(WebCommandName::Undo)));
        assert!(audit.iter().any(|e| e.kind == WebAuditKind::SessionEnded));
        for e in &audit {
            assert!(!e.details().contains(&secret));
        }

        drop(engine);
        drop(feed_tx);
        let _final_state = reducer_handle.join().expect("reducer exit");
    }

    fn assert_reply_timeout_reset<'a>(out: &'a [JsonValue], prev_cid: &str) -> &'a JsonValue {
        assert_eq!(out.len(), 1, "expected reset, got: {out:?}");
        assert_eq!(
            out[0].get("type").and_then(JsonValue::as_str),
            Some("reset")
        );
        assert_eq!(
            out[0].get("reason").and_then(JsonValue::as_str),
            Some("reply_timeout")
        );
        let reset_snap = out[0].get("snapshot").expect("reset snapshot");
        let new_cid = reset_snap
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap();
        assert_ne!(prev_cid, new_cid, "reset must mint a fresh client_id");
        reset_snap
    }

    // traceability: F-060 - F-060-UNW-36 U2 reply timeout sends reset with fresh snapshot and new client_id instead of error
    // mutant: M1 answer reply timeout as error instead of reset with fresh snapshot, or measure reply_timeout on uninjected wall clock instead of ProtocolEngine clock
    #[test]
    fn u2_reply_timeout_triggers_reset_with_fresh_snapshot_not_error() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            feed_tx,
            ..
        } = setup_engine("initial", true, 8, DEFAULT_REPLY_TIMEOUT);

        let stub_clock = Arc::clone(&clock);
        let stub = thread::spawn(move || {
            let mut snap_count = 0u64;
            while let Ok(req) = ipc_rx.recv() {
                match req.request {
                    RpcRequest::WebSnapshot { .. } => {
                        snap_count += 1;
                        let body = format!(
                            r#"{{"document_key":{{"editor_instance_id":7,"open_generation":1}},"generation":1,"revision":{snap_count},"doc_read_only":false,"text":"snap-{snap_count}"}}"#
                        );
                        let _ = req.reply.send(body);
                    }
                    RpcRequest::WebOffsetEdit { .. } => {
                        // Hold the reducer for 3 s (> 2 s DEFAULT_REPLY_TIMEOUT) on the injected clock,
                        // then deliver the late reply immediately in real time (forcing the CI slow-path race).
                        stub_clock.advance(Duration::from_secs(3));
                        let _ = req
                            .reply
                            .send(r#"{"previous_revision":1,"revision":2}"#.into());
                    }
                    _ => {}
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        let snap1 = ws.take_sent_json();
        let cid1 = snap1[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        let push = format!(
            r#"{{"type":"push","base_revision":1,"client_id":"{cid1}","changes":[{{"from":0,"to":0,"insert":"x"}}]}}"#
        );
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push)),
            SessionAction::KeepOpen
        );
        let out = ws.take_sent_json();
        let reset_snap = assert_reply_timeout_reset(&out, &cid1);
        assert_eq!(
            reset_snap.get("revision").and_then(JsonValue::as_u64),
            Some(2)
        );
        assert_eq!(
            reset_snap.get("text").and_then(JsonValue::as_str),
            Some("snap-2")
        );

        // Any subsequent commit after the reset snapshot (revision 3) arrives cleanly as a later entry.
        feed_tx
            .try_send(FeedBatch::Entries {
                generation: 1,
                entries: vec![FeedEntry {
                    revision: 3,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 6,
                        to: 6,
                        insert: "!".into(),
                    }],
                }],
            })
            .expect("queue post-reset entry");
        assert_eq!(engine.poll_feed(Some(&mut ws)), SessionAction::KeepOpen);
        let post_reset = ws.take_sent_json();
        assert_eq!(
            post_reset[0].get("type").and_then(JsonValue::as_str),
            Some("updates")
        );
        assert_eq!(
            post_reset[0].get("revision").and_then(JsonValue::as_u64),
            Some(3)
        );

        drop(engine);
        let _ = stub.join();
    }

    // traceability: untraced - K3 deterministic reply_timeout clock boundary, wall-clock jitter immunity, and WebCommand reply_timeout reset
    // mutant: leave fetch_snapshot or handle_command on OS wall-clock recv_timeout, or use > instead of >= at reply_timeout deadline
    #[test]
    fn u2_reply_timeout_ignores_wall_clock_jitter_and_resets_timed_out_command() {
        let budget = Duration::from_millis(5);
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            ..
        } = setup_engine("initial", true, 8, budget);

        let stub_clock = Arc::clone(&clock);
        let stub = thread::spawn(move || {
            let mut snap_count = 0u64;
            let mut cmd_count = 0u64;
            while let Ok(req) = ipc_rx.recv() {
                match req.request {
                    RpcRequest::WebSnapshot { .. } => {
                        if snap_count == 0 {
                            // Force real wall-clock slowness (25 ms > 5 ms budget) while simulated
                            // clock does NOT advance: must NOT spuriously time out on loaded runners.
                            thread::sleep(Duration::from_millis(25));
                        }
                        snap_count += 1;
                        let body = format!(
                            r#"{{"document_key":{{"editor_instance_id":7,"open_generation":1}},"generation":1,"revision":{snap_count},"doc_read_only":false,"text":"snap-{snap_count}"}}"#
                        );
                        let _ = req.reply.send(body);
                    }
                    RpcRequest::WebCommand { .. } => {
                        cmd_count += 1;
                        if cmd_count == 1 {
                            // 4 ms < 5 ms budget: within deadline, command succeeds.
                            stub_clock.advance(Duration::from_millis(4));
                            let _ = req.reply.send(r#"{"ok":true}"#.into());
                        } else {
                            // Exact 5 ms >= 5 ms budget before late reply: times out deterministically.
                            stub_clock.advance(budget);
                            let _ = req.reply.send(r#"{"ok":true}"#.into());
                        }
                    }
                    _ => {}
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect(
                "slow wall-clock snapshot must still attach when injected clock has not advanced",
            );
        let cid1 = ws.take_sent_json()[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        // 1. Command within 4 ms (< 5 ms budget) succeeds without reset and records audit.
        let save_cmd = r#"{"type":"command","name":"save","base_revision":1}"#.to_owned();
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(save_cmd)),
            SessionAction::KeepOpen
        );
        assert!(
            ws.take_sent_json().is_empty(),
            "in-budget save command must not emit reset or error"
        );
        assert!(engine
            .audit_snapshot()
            .iter()
            .any(|e| e.kind == WebAuditKind::BrowserCommand(WebCommandName::Save)));

        // 2. Command reaching 5 ms (>= 5 ms budget) triggers reply_timeout reset with new client_id.
        let undo_cmd = r#"{"type":"command","name":"undo","base_revision":1}"#.to_owned();
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(undo_cmd)),
            SessionAction::KeepOpen
        );
        let out = ws.take_sent_json();
        let _ = assert_reply_timeout_reset(&out, &cid1);

        drop(engine);
        let _ = stub.join();
    }

    // traceability: F-060 - F-060-UNW-41/UNW-33 U2 full writer queue returns -32000 "editor busy" and reducer -32000 passes exact reason
    // mutant: block on full ipc channel or overwrite reducer -32000 reason string
    #[test]
    fn u2_full_writer_queue_and_reducer_server_error_passthrough() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            ..
        } = setup_engine("hello", true, 1, Duration::from_millis(50));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (hold_tx, hold_rx) = mpsc::channel::<()>();
        let ipc_tx_fill = engine.ipc_tx.clone();
        let key = DocumentKey {
            editor_instance_id: 7,
            open_generation: 1,
        };
        let cap = engine.config.capability;
        let reader = thread::spawn(move || {
            let snap_req = ipc_rx.recv().expect("snapshot req");
            let _ = snap_req.reply.send(
                r#"{"document_key":{"editor_instance_id":7,"open_generation":1},"generation":1,"revision":0,"doc_read_only":false,"text":"hello"}"#
                    .into(),
            );
            let _ = ready_tx.send(());
            let _ = hold_rx.recv();
            while let Ok(req) = ipc_rx.recv() {
                if matches!(req.request, RpcRequest::WebOffsetEdit { .. }) {
                    let _ = req.reply.send(
                        r#"{"error":{"code":-32000,"message":"document has a live selection; apply_transaction over IPC is unavailable"}}"#
                            .into(),
                    );
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        ready_rx.recv().unwrap();
        let cid = ws.take_sent_json()[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        let (dummy_reply, dummy_rx) = mpsc::sync_channel(1);
        ipc_tx_fill
            .try_send(IpcRequest {
                client_id: ClientId("blocker".into()),
                request_id: "blk".into(),
                request: RpcRequest::WebSnapshot {
                    capability: cap,
                    expected_document_key: key,
                    expected_generation: None,
                },
                reply: dummy_reply,
            })
            .expect("fill queue");

        let push = format!(
            r#"{{"type":"push","base_revision":0,"client_id":"{cid}","changes":[{{"from":0,"to":0,"insert":"a"}}]}}"#
        );
        engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push.clone()));
        let busy = ws.take_sent_json();
        assert_eq!(
            busy[0].get("code").and_then(JsonValue::as_i64),
            Some(JSON_RPC_SERVER_ERROR)
        );
        assert_eq!(
            busy[0].get("reason").and_then(JsonValue::as_str),
            Some(REASON_EDITOR_BUSY)
        );

        let _ = hold_tx.send(());
        let _ = dummy_rx.recv();
        engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push));
        let sel_err = ws.take_sent_json();
        assert_eq!(
            sel_err[0].get("code").and_then(JsonValue::as_i64),
            Some(JSON_RPC_SERVER_ERROR)
        );
        assert_eq!(
            sel_err[0].get("reason").and_then(JsonValue::as_str),
            Some("document has a live selection; apply_transaction over IPC is unavailable")
        );

        drop(ipc_tx_fill);
        drop(engine);
        let _ = reader.join();
    }

    // traceability: F-060 - F-060-EVT-28 U2 CRLF divergence on both browser echo and terminal lone-CR commit triggers reset with fresh snapshot
    // mutant: M2 skip same_change or CRLF divergence check on browser echo or terminal commit
    #[test]
    fn u2_crlf_divergence_on_browser_echo_and_terminal_commit_triggers_reset() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            feed_tx,
            ..
        } = setup_engine("a\r", true, 8, DEFAULT_REPLY_TIMEOUT);

        let stub = thread::spawn(move || {
            let mut rev = 0u64;
            while let Ok(req) = ipc_rx.recv() {
                match req.request {
                    RpcRequest::WebSnapshot { .. } => {
                        let text = if rev == 0 { "a\\r" } else { "a\\n" };
                        let _ = req.reply.send(format!(
                            r#"{{"document_key":{{"editor_instance_id":7,"open_generation":1}},"generation":1,"revision":{rev},"doc_read_only":false,"text":"{text}"}}"#
                        ));
                    }
                    RpcRequest::WebOffsetEdit { .. } => {
                        rev += 1;
                        let _ = req
                            .reply
                            .send(format!(r#"{{"previous_revision":0,"revision":{rev}}}"#));
                    }
                    _ => {}
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        let cid = ws.take_sent_json()[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        // 1. Browser push whose committed echo differs without touching CR (!same_change, M2a) -> reset.
        let push = format!(
            r#"{{"type":"push","base_revision":0,"client_id":"{cid}","changes":[{{"from":0,"to":0,"insert":"x"}}]}}"#
        );
        engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push));
        feed_tx
            .try_send(FeedBatch::Entries {
                generation: 1,
                entries: vec![FeedEntry {
                    revision: 1,
                    origin: FeedOrigin::Web(ClientId(cid)),
                    changes: vec![ClientChange {
                        from: 0,
                        to: 1,
                        insert: "X".into(),
                    }],
                }],
            })
            .unwrap();
        assert_eq!(engine.poll_feed(Some(&mut ws)), SessionAction::KeepOpen);
        let out = ws.take_sent_json();
        assert_eq!(
            out[0].get("type").and_then(JsonValue::as_str),
            Some("reset")
        );
        assert_eq!(
            out[0].get("reason").and_then(JsonValue::as_str),
            Some("divergence")
        );

        // 2. Terminal commit touching lone CR (S-WEB-79 row 2, M2b) -> reset.
        feed_tx
            .try_send(FeedBatch::Entries {
                generation: 1,
                entries: vec![FeedEntry {
                    revision: 2,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 1,
                        to: 2,
                        insert: "\r".into(),
                    }],
                }],
            })
            .unwrap();
        assert_eq!(engine.poll_feed(Some(&mut ws)), SessionAction::KeepOpen);
        let term_out = ws.take_sent_json();
        assert_eq!(
            term_out[0].get("type").and_then(JsonValue::as_str),
            Some("reset")
        );
        assert_eq!(
            term_out[0].get("reason").and_then(JsonValue::as_str),
            Some("divergence")
        );

        drop(engine);
        let _ = stub.join();
    }

    // traceability: F-060 - F-060-UNW-28/UNW-45/UNW-52/EVT-31 U2 50/s message+ping rate limit, 2/s snapshot rate limit, and 3-reset/10s circuit breaker
    // mutant: M3 remove 3-reset/10s circuit breaker; or omit ControlPing from 50/s cap
    #[test]
    fn u2_rate_limits_and_three_reset_circuit_breaker() {
        let EngineHarness {
            mut engine,
            clock,
            secret,
            ipc_rx,
            feed_tx,
            ..
        } = setup_engine("hello", true, 8, DEFAULT_REPLY_TIMEOUT);

        let stub = thread::spawn(move || {
            while let Ok(req) = ipc_rx.recv() {
                if matches!(req.request, RpcRequest::WebSnapshot { .. }) {
                    let _ = req.reply.send(
                        r#"{"document_key":{"editor_instance_id":7,"open_generation":1},"generation":1,"revision":0,"doc_read_only":false,"text":"hello"}"#
                            .into(),
                    );
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        let _ = ws.take_sent_json();

        // 1. 2/s snapshot rate limit on pull { snapshot: true } (EVT-31, UNW-45, A-06).
        for _ in 0..2 {
            engine.handle_ws_event(
                &mut ws,
                sock_id,
                WsEvent::Text(r#"{"type":"pull","revision":0,"snapshot":true}"#.into()),
            );
            let m = ws.take_sent_json();
            assert_eq!(
                m[0].get("type").and_then(JsonValue::as_str),
                Some("snapshot")
            );
        }
        engine.handle_ws_event(
            &mut ws,
            sock_id,
            WsEvent::Text(r#"{"type":"pull","revision":0,"snapshot":true}"#.into()),
        );
        let snap_limited = ws.take_sent_json();
        assert_eq!(
            snap_limited[0].get("code").and_then(JsonValue::as_i64),
            Some(ERR_LIMIT_EXCEEDED)
        );

        // Advance past 1 s window, then test 50/s message + ControlPing flood (UNW-28, A-22, S-WEB-64).
        clock.advance(Duration::from_secs(2));
        for _ in 0..30 {
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::ControlPing);
        }
        for _ in 0..20 {
            engine.handle_ws_event(
                &mut ws,
                sock_id,
                WsEvent::Text(r#"{"type":"pull","revision":0}"#.into()),
            );
        }
        let ok_batch = ws.take_sent_json();
        assert_eq!(ok_batch.len(), 20);
        assert!(ok_batch
            .iter()
            .all(|m| m.get("type").and_then(JsonValue::as_str) == Some("updates")));

        // 51st message within same 1 s window gets 1006.
        engine.handle_ws_event(
            &mut ws,
            sock_id,
            WsEvent::Text(r#"{"type":"pull","revision":0}"#.into()),
        );
        let flood_err = ws.take_sent_json();
        assert_eq!(
            flood_err[0].get("code").and_then(JsonValue::as_i64),
            Some(ERR_LIMIT_EXCEEDED)
        );

        // 2. 3 server resets within 10 s -> closed: "unstable session" (UNW-52, S-WEB-110, M3).
        clock.advance(Duration::from_secs(2));
        for idx in 1..=3 {
            feed_tx
                .try_send(FeedBatch::Reset {
                    generation: 1,
                    revision: 0,
                    reason: ResetReason::Reload,
                })
                .unwrap();
            let action = engine.poll_feed(Some(&mut ws));
            let m = ws.take_sent_json();
            if idx < 3 {
                assert_eq!(action, SessionAction::KeepOpen);
                assert_eq!(m[0].get("type").and_then(JsonValue::as_str), Some("reset"));
            } else {
                assert!(matches!(action, SessionAction::Close { .. }));
                assert_eq!(m[0].get("type").and_then(JsonValue::as_str), Some("closed"));
                assert_eq!(
                    m[0].get("reason").and_then(JsonValue::as_str),
                    Some(REASON_UNSTABLE_SESSION)
                );
            }
        }

        drop(engine);
        let _ = stub.join();
    }

    // traceability: F-060 - F-060-STA-02/STA-07/EVT-25/UNW-34/EVT-17/EVT-18/EVT-19/EVT-24 U2 100 refused pushes coalesce into 1 audit entry with count 100, and FeedBatch::Closed/Behind/EndSession
    // mutant: emit 100 separate audit entries instead of coalescing within 10s, or omit Read-only notice
    #[test]
    fn u2_audit_coalesces_hundred_refusals_and_handles_closed_and_end_session() {
        let EngineHarness {
            mut engine,
            clock,
            session,
            secret,
            ipc_rx,
            feed_tx,
            ..
        } = setup_engine("hello", false, 8, DEFAULT_REPLY_TIMEOUT);

        let stub = thread::spawn(move || {
            while let Ok(req) = ipc_rx.recv() {
                if matches!(req.request, RpcRequest::WebSnapshot { .. }) {
                    let _ = req.reply.send(
                        r#"{"document_key":{"editor_instance_id":7,"open_generation":1},"generation":1,"revision":0,"doc_read_only":false,"text":"hello"}"#
                            .into(),
                    );
                }
            }
        });

        let mut ws = MockTransport::default();
        let sock_id = engine
            .authenticate_and_attach(
                &mut ws,
                &format!(r#"{{"type":"auth","secret":"{secret}"}}"#),
                clock.now(),
            )
            .expect("auth");
        let snap = ws.take_sent_json();
        assert_eq!(
            snap[0].get("editable").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            snap[0].get("reason").and_then(JsonValue::as_str),
            Some(REASON_NO_TRUST)
        );
        let cid = snap[0]
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap()
            .to_owned();

        // 100 refused pushes over 5 s (20/s, under 50/s rate limit) -> ONE coalesced audit entry count=100 (S-WEB-87).
        for _ in 0..100 {
            clock.advance(Duration::from_millis(50));
            let push = format!(
                r#"{{"type":"push","base_revision":0,"client_id":"{cid}","changes":[{{"from":0,"to":0,"insert":"x"}}]}}"#
            );
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Text(push));
            let resp = ws.take_sent_json();
            assert_eq!(
                resp[0].get("code").and_then(JsonValue::as_i64),
                Some(ERR_CAPABILITY_DENIED)
            );
        }
        let refusals: Vec<_> = engine
            .audit_snapshot()
            .into_iter()
            .filter(|e| e.kind == WebAuditKind::WriteRefused(ERR_CAPABILITY_DENIED))
            .collect();
        assert_eq!(
            refusals.len(),
            1,
            "100 refusals in 5 s must coalesce to 1 entry"
        );
        assert_eq!(refusals[0].count, 100);
        assert!(!refusals[0].details().contains(&secret));

        // FeedBatch::Closed("document over 1 MiB") sends closed and terminates socket (EVT-19).
        feed_tx
            .try_send(FeedBatch::Closed {
                reason: REASON_DOC_OVER_1MIB.into(),
            })
            .unwrap();
        let action = engine.poll_feed(Some(&mut ws));
        assert!(matches!(action, SessionAction::Close { .. }));
        let closed = ws.take_sent_json();
        assert_eq!(
            closed[0].get("type").and_then(JsonValue::as_str),
            Some("closed")
        );
        assert_eq!(
            closed[0].get("reason").and_then(JsonValue::as_str),
            Some(REASON_DOC_OVER_1MIB)
        );
        assert!(engine.is_permanently_closed());

        // session.end_session() surfaces WS_CLOSE_ENDED_BY_USER (4002) on Idle poll.
        session.end_session();
        assert_eq!(
            engine.handle_ws_event(&mut ws, sock_id, WsEvent::Idle),
            SessionAction::Close {
                code: WS_CLOSE_ENDED_BY_USER,
                reason: "session ended",
            }
        );

        drop(engine);
        let _ = stub.join();
    }
}
