//! Local JSON-RPC IPC listener (spec §19.1-§19.3, F-018).
//!
//! The IO loop [`crate::transport::LocalTransport`] leaves to its caller. One
//! acceptor thread and at most `max_connections` connection threads; none of
//! them holds editor state. A connection thread decodes, parses and validates
//! each frame, maps it to an [`RpcRequest`], and hands the editor an
//! [`IpcRequest`] through a bounded channel. The editor reduces it on its own
//! thread and answers through the request's capacity-1 reply channel.
//!
//! `editor.info`, `document.get_outline`, `document.get_block` and
//! `git.status` are admitted (all read-only). `document.apply_transaction` is
//! admitted only when the listener was started with a [`CapabilityPolicy`] that
//! grants `apply_transaction`; [`IpcListener::start`] grants nothing, so every
//! client is refused with `1003 CAPABILITY_DENIED`. `proposal.submit` and
//! `document.claim_intent` require proposal capability but do not grant writes.
//! The shipping host can additionally disable only Reviewer `proposal.submit`
//! admission; that host-owned setting is checked before request forwarding.
//! The local MCP tools cover bounded host operations; reducer-backed
//! requests are reduced there, while F-024 `changes_since` is projected from
//! reducer state by the app host. Unsupported methods are answered here, and
//! MCP tools/call arguments share direct-method validation and the process grant.
//!
//! The process grant is independent of per-connection authorization. The
//! shipping host uses `start_authenticated`: a first-request
//! `session.authenticate` with `{role, token}` binds a role once. Credentials
//! come from the mode-0600 `<pid>.tokens` file beside the socket. Missing or
//! invalid credentials, including an ordinary first request, bind Reviewer.
//! A distinct Proposer token binds the propose-only session role. A role claim
//! alone cannot grant writes. Legacy embedding constructors
//! accept an explicitly supplied transport policy without token issuance.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use editxr_core::command::RpcRequest;
use editxr_document::{
    Affinity, AnchorId, AnchorRange, AnchorRef, BufferRevision, ClientId, EditOp, MutationOrigin,
    Transaction, TransactionId, TransactionMetadata,
};

mod a2a_facade;

use self::a2a_facade::A2aFacade;
use crate::authentication::{Credentials, SessionTokens};
use crate::capability::{AgentRole, CapabilityPolicy};
use crate::frame::{self, FrameError};
use crate::json::JsonValue;
use crate::limits::Limits;
use crate::permission::{AgentPermissionProfile, CapabilityIntersection, ScopeRule};
use crate::protocol::{
    jsonrpc_error, jsonrpc_success, mcp_tool_result, ApplicationErrorCode, ErrorCode,
    MCP_PROTOCOL_VERSION,
};
use crate::protocol::{JsonRpcErrorCode, ProtocolError};
use crate::schema_registry::ProtocolSchemaRegistry;
use crate::socket::BoundSocket;
use crate::transport::{LocalTransport, McpHandler, McpTransport, TransportError};

/// How long a connection waits for the editor to answer one request.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a connection may send nothing, with no partial frame buffered,
/// before it is closed and its slot released (R7, #253). The listener pushes
/// no events (no subscription is served), so every connection is subject to
/// it; a future event subscription must exempt its connection.
pub const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one frame may take to arrive in full, from its first byte, before
/// the connection is closed and its slot released (R7, #253). A deadline for
/// the whole frame, so a peer that trickles bytes cannot hold a slot.
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// JSON-RPC implementation-defined server error.
pub const SERVER_ERROR: i64 = -32000;

const READ_CHUNK: usize = 64 * 1024;
const ACCEPTOR_JOIN: Duration = Duration::from_millis(250);
const CONNECTIONS_JOIN: Duration = Duration::from_millis(750);
/// Revisions travel through a JSON model whose numbers are stored as f64.
/// Restrict them to the largest integer that f64 can represent exactly.
const MAX_SAFE_JSON_INTEGER: u64 = 9_007_199_254_740_991;

/// One validated request for the editor thread.
#[derive(Debug)]
pub struct IpcRequest {
    /// The connection the request arrived on.
    pub client_id: ClientId,
    /// The request's `id`, as JSON text.
    pub request_id: String,
    /// The mapped request.
    pub request: RpcRequest,
    /// Where the reducer's response body goes. Capacity 1; the connection
    /// thread is waiting on the other end.
    pub reply: SyncSender<String>,
}

/// What [`IpcHandle::shutdown`] could not join within its bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShutdownReport {
    /// Threads still running past the bound, detached. They hold no state.
    pub detached: usize,
}

/// The reply timeout and the two read timeouts of every connection.
#[derive(Debug, Clone, Copy)]
struct Timeouts {
    reply: Duration,
    idle: Duration,
    frame: Duration,
}

impl Timeouts {
    fn with_reply(reply: Duration) -> Self {
        Self {
            reply,
            idle: IDLE_READ_TIMEOUT,
            frame: FRAME_READ_TIMEOUT,
        }
    }
}

#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    shutdown_requested: AtomicBool,
    shutdown_pending: AtomicBool,
    shutdown_admission: Mutex<()>,
    /// Set once by Global Stop Agents (F-027), with or without session tokens.
    agents_stopped: AtomicBool,
    /// Live A2A facade state (F-022): the Agent Card link and the retained task records.
    a2a: Mutex<A2aFacade>,
    write_grant: Arc<AtomicBool>,
    active: AtomicUsize,
    in_flight: AtomicUsize,
    permission_admission: Mutex<()>,
    agent_permissions: Mutex<HashMap<ClientId, CapabilityIntersection>>,
    registry: Mutex<HashMap<u64, UnixStream>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// Starts the listener.
#[derive(Debug)]
pub struct IpcListener;

impl IpcListener {
    /// Starts accepting on `bound` with the default [`REPLY_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// The listener could not be cloned or the acceptor thread not spawned.
    pub fn start(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
    ) -> io::Result<IpcHandle> {
        Self::start_with_timeout(bound, limits, sink, REPLY_TIMEOUT)
    }

    /// Starts accepting on `bound`, waiting at most `reply_timeout` for each
    /// answer.
    ///
    /// # Errors
    ///
    /// The listener could not be cloned or the acceptor thread not spawned.
    pub fn start_with_timeout(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
    ) -> io::Result<IpcHandle> {
        Self::start_with_policy(
            bound,
            limits,
            sink,
            reply_timeout,
            CapabilityPolicy::for_role(AgentRole::ReadOnly),
        )
    }

    /// Like [`Self::start_with_timeout`], also replacing [`IDLE_READ_TIMEOUT`]
    /// and [`FRAME_READ_TIMEOUT`]. A test seam: every other constructor uses
    /// the two constants.
    ///
    /// # Errors
    ///
    /// A zero read timeout (`InvalidInput`), or the listener could not be
    /// cloned or the acceptor thread not spawned.
    pub fn start_with_timeouts(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
        idle_timeout: Duration,
        frame_timeout: Duration,
    ) -> io::Result<IpcHandle> {
        if idle_timeout.is_zero() || frame_timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "read timeouts must be non-zero",
            ));
        }
        Self::start_inner(
            bound,
            limits,
            sink,
            Timeouts {
                reply: reply_timeout,
                idle: idle_timeout,
                frame: frame_timeout,
            },
            CapabilityPolicy::for_role(AgentRole::ReadOnly),
            Arc::new(AtomicBool::new(true)),
            AuthenticationConfig {
                tokens: None,
                reviewer_proposals_enabled: true,
            },
        )
    }

    /// Starts accepting on `bound` with an explicit transport policy for every
    /// connection. Its role remains a source-mutation ceiling even with an
    /// explicit mask. This embedding API does not issue session credentials;
    /// the shipping host uses [`Self::start_authenticated`]. [`Self::start`]
    /// and [`Self::start_with_timeout`] grant the read-only role.
    ///
    /// # Errors
    ///
    /// The listener could not be cloned or the acceptor thread not spawned.
    pub fn start_with_policy(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
        policy: CapabilityPolicy,
    ) -> io::Result<IpcHandle> {
        Self::start_with_policy_and_grant(
            bound,
            limits,
            sink,
            reply_timeout,
            policy,
            Arc::new(AtomicBool::new(true)),
        )
    }

    /// Starts with a revocable process-wide write grant. Existing connections
    /// observe the same atomic flag on every mutation request.
    ///
    /// # Errors
    /// The listener could not be cloned or the acceptor thread not spawned.
    pub fn start_with_policy_and_grant(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
        policy: CapabilityPolicy,
        write_grant: Arc<AtomicBool>,
    ) -> io::Result<IpcHandle> {
        Self::start_inner(
            bound,
            limits,
            sink,
            Timeouts::with_reply(reply_timeout),
            policy,
            write_grant,
            AuthenticationConfig {
                tokens: None,
                reviewer_proposals_enabled: true,
            },
        )
    }

    /// Starts a session-authenticated listener. The runtime token file is
    /// created exclusively, mode 0600, and removed on shutdown. Connections
    /// start as Reviewer; a matching Proposer role/token binds propose-only
    /// authority, and only a matching Editor role/token can gain the
    /// Editor ceiling, still intersected with `policy` and `write_grant`.
    /// A handshake must be the first request (before MCP initialize too).
    /// Tokens never appear in responses or diagnostics. [`IpcHandle::revoke_credentials`] ends them for good (F-027).
    ///
    /// # Errors
    /// Randomness, private token-file creation or listener startup failed.
    pub fn start_authenticated(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
        policy: CapabilityPolicy,
        write_grant: Arc<AtomicBool>,
    ) -> io::Result<IpcHandle> {
        Self::start_authenticated_with_reviewer_proposals(
            bound,
            limits,
            sink,
            reply_timeout,
            policy,
            write_grant,
            true,
        )
    }

    /// Starts the shipping authenticated listener with a host-owned Reviewer
    /// proposal policy. The setting is fixed for the listener lifetime and is
    /// checked before `proposal.submit` is forwarded to the reducer.
    pub fn start_authenticated_with_reviewer_proposals(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        reply_timeout: Duration,
        policy: CapabilityPolicy,
        write_grant: Arc<AtomicBool>,
        reviewer_proposals_enabled: bool,
    ) -> io::Result<IpcHandle> {
        let tokens = SessionTokens::create(bound.path())?;
        Self::start_inner(
            bound,
            limits,
            sink,
            Timeouts::with_reply(reply_timeout),
            policy,
            write_grant,
            AuthenticationConfig {
                tokens: Some(tokens),
                reviewer_proposals_enabled,
            },
        )
    }

    fn start_inner(
        bound: BoundSocket,
        limits: Limits,
        sink: SyncSender<IpcRequest>,
        timeouts: Timeouts,
        policy: CapabilityPolicy,
        write_grant: Arc<AtomicBool>,
        authentication: AuthenticationConfig,
    ) -> io::Result<IpcHandle> {
        let policy = ListenerPolicy {
            ceiling: policy,
            credentials: authentication
                .tokens
                .as_ref()
                .map(|tokens| Arc::clone(&tokens.credentials)),
            reviewer_proposals_enabled: authentication.reviewer_proposals_enabled,
        };
        let listener = bound.listener().try_clone()?;
        let shared = Arc::new(Shared {
            write_grant,
            ..Shared::default()
        });
        let acceptor_shared = Arc::clone(&shared);
        let acceptor = thread::Builder::new()
            .name("editxr-ipc-accept".to_owned())
            .spawn(move || {
                let mut next = 0_u64;
                for stream in listener.incoming() {
                    if acceptor_shared.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        // EMFILE and friends: back off rather than spin.
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    };
                    next += 1;
                    admit(
                        &acceptor_shared,
                        stream,
                        next,
                        limits,
                        &sink,
                        timeouts,
                        &policy,
                    );
                }
            })?;
        Ok(IpcHandle {
            bound: Some(bound),
            shared,
            acceptor: Some(acceptor),
            tokens: authentication.tokens,
        })
    }
}

/// The running listener. Dropping it shuts it down.
#[derive(Debug)]
pub struct IpcHandle {
    bound: Option<BoundSocket>,
    shared: Arc<Shared>,
    acceptor: Option<JoinHandle<()>>,
    tokens: Option<SessionTokens>,
}

impl IpcHandle {
    /// The socket path, while bound.
    #[must_use]
    pub fn path(&self) -> Option<&std::path::Path> {
        self.bound.as_ref().map(BoundSocket::path)
    }

    /// Returns the current effective permission profile for a connected agent.
    #[must_use]
    pub fn session_profile(&self, client_id: &ClientId) -> Option<AgentPermissionProfile> {
        lock(&self.shared.agent_permissions)
            .get(client_id)
            .map(CapabilityIntersection::compute_effective)
    }

    /// Requests handed to the editor and not yet answered or timed out.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.shared.in_flight.load(Ordering::SeqCst)
    }

    /// Open connections.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Global Stop Agents (F-027), for good: an apply on any open or later
    /// connection is refused with 1010, with or without session tokens. When
    /// the listener has tokens, the token file is also removed and no later
    /// handshake can bind Editor. Idempotent.
    pub fn revoke_credentials(&self) {
        let _admission = lock(&self.shared.shutdown_admission);
        self.shared.agents_stopped.store(true, Ordering::SeqCst);
        if let Some(tokens) = self.tokens.as_ref() {
            tokens.revoke();
        }
    }

    /// An accepted trusted shutdown connection has exited. Successful reply
    /// writes precede publication; transport errors still publish teardown.
    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        self.shared.shutdown_requested.load(Ordering::SeqCst)
    }

    /// Stops accepting new connections (§19A.9 step 1). Idempotent.
    pub fn stop_accepting(&mut self) -> ShutdownReport {
        let Some(acceptor) = self.acceptor.take() else {
            return ShutdownReport::default();
        };
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(path) = self.path() {
            // Wakes the blocking `accept`; it sees the flag and exits.
            let _ = UnixStream::connect(path);
        }
        ShutdownReport {
            detached: usize::from(!join_within(acceptor, Instant::now() + ACCEPTOR_JOIN)),
        }
    }

    /// Stops accepting, closes every connection, joins the threads within a
    /// bound and unlinks the socket (§19A.9 steps 1, 4 and 5). Idempotent.
    pub fn shutdown(&mut self) -> ShutdownReport {
        let mut report = self.stop_accepting();
        for stream in lock(&self.shared.registry).values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let threads: Vec<_> = lock(&self.shared.threads).drain(..).collect();
        let deadline = Instant::now() + CONNECTIONS_JOIN;
        for handle in threads {
            if !join_within(handle, deadline) {
                report.detached += 1;
            }
        }
        self.tokens = None;
        self.bound = None;
        report
    }
}

impl Drop for IpcHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Joins `handle` if it finishes before `deadline`; otherwise detaches it.
fn join_within(handle: JoinHandle<()>, deadline: Instant) -> bool {
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = handle.join();
    true
}

struct AuthenticationConfig {
    tokens: Option<SessionTokens>,
    reviewer_proposals_enabled: bool,
}

struct ListenerPolicy {
    ceiling: CapabilityPolicy,
    credentials: Option<Arc<Credentials>>,
    reviewer_proposals_enabled: bool,
}

fn admit(
    shared: &Arc<Shared>,
    mut stream: UnixStream,
    n: u64,
    limits: Limits,
    sink: &SyncSender<IpcRequest>,
    timeouts: Timeouts,
    policy: &ListenerPolicy,
) {
    lock(&shared.threads).retain(|handle| !handle.is_finished());
    if shared.active.load(Ordering::SeqCst) >= limits.max_connections {
        let error = ProtocolError::new(
            ErrorCode::Custom(SERVER_ERROR),
            format!("connection limit {} reached", limits.max_connections),
        );
        if let Ok(bytes) = frame::encode(&jsonrpc_error(None, &error), limits) {
            let _ = stream.write_all(&bytes);
        }
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let Ok(registered) = stream.try_clone() else {
        return;
    };
    shared.active.fetch_add(1, Ordering::SeqCst);
    lock(&shared.registry).insert(n, registered);
    let client_id = ClientId(format!("ipc_{n}"));
    let initial_role = if policy.credentials.is_some() {
        AgentRole::Reviewer
    } else {
        policy.ceiling.role
    };
    let base_profile = AgentPermissionProfile::from_role(policy.ceiling.role);
    let intersection = CapabilityIntersection::new(
        base_profile.clone(),
        base_profile,
        AgentPermissionProfile::from_role(initial_role),
    );
    lock(&shared.agent_permissions).insert(client_id.clone(), intersection);
    let slot = Slot {
        shared: Arc::clone(shared),
        n,
        client_id: client_id.clone(),
    };
    let close_after_reply = Arc::new(AtomicBool::new(false));
    let handler = ForwardingHandler {
        close_after_reply: Arc::clone(&close_after_reply),
        client_id,
        limits,
        sink: sink.clone(),
        reply_timeout: timeouts.reply,
        shared: Arc::clone(shared),
        policy: policy.ceiling.clone(),
        role: if policy.credentials.is_some() {
            AgentRole::Reviewer
        } else {
            policy.ceiling.role
        },
        authenticated_role: None,
        credentials: policy.credentials.clone(),
        role_bound: false,
        reviewer_proposals_enabled: policy.reviewer_proposals_enabled,
        write_grant: Arc::clone(&shared.write_grant),
        schema: ProtocolSchemaRegistry::new(),
    };
    let spawned = thread::Builder::new()
        .name(format!("editxr-ipc-conn-{n}"))
        .spawn(move || {
            serve(stream, handler, limits, timeouts, &slot, &close_after_reply);
        });
    if let Ok(handle) = spawned {
        lock(&shared.threads).push(handle);
    }
}

/// Releases a connection's slot, even if its thread panics.
struct Slot {
    shared: Arc<Shared>,
    n: u64,
    client_id: ClientId,
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.shared.agent_permissions).remove(&self.client_id);
        lock(&self.shared.registry).remove(&self.n);
        self.shared.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Publishes only the exiting connection's accepted shutdown. In particular,
/// another connection's global pending flag must not bypass its reply barrier.
struct ShutdownOnConnectionExit<'a> {
    shared: &'a Shared,
    accepted: &'a AtomicBool,
}

impl Drop for ShutdownOnConnectionExit<'_> {
    fn drop(&mut self) {
        if self.accepted.load(Ordering::SeqCst) {
            self.shared.shutdown_requested.store(true, Ordering::SeqCst);
        }
    }
}

fn serve(
    mut stream: UnixStream,
    handler: ForwardingHandler,
    limits: Limits,
    timeouts: Timeouts,
    slot: &Slot,
    close_after_reply: &AtomicBool,
) {
    let _shutdown_publication = ShutdownOnConnectionExit {
        shared: &slot.shared,
        accepted: close_after_reply,
    };
    let mut transport = LocalTransport::new(limits);
    if transport.start(handler).is_err() {
        return;
    }
    let mut buffer = vec![0_u8; READ_CHUNK];
    // R7 (#253): when the buffered partial frame's first byte arrived.
    let mut partial_since: Option<Instant> = None;
    loop {
        let Some(wait) = read_wait(timeouts, partial_since) else {
            // The partial frame's deadline has passed: close, releasing the slot.
            let _ = stream.shutdown(Shutdown::Both);
            return;
        };
        // Fails only on a socket already disconnected, whose read cannot block.
        let _ = stream.set_read_timeout(Some(wait));
        let read = match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // Idle, or stalled mid-frame: close, releasing the slot.
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            Err(_) => return,
        };
        let arrived = Instant::now();
        let held = transport.buffered();
        match transport.feed(&buffer[..read]) {
            Ok(frames) => {
                // Bytes leave the decoder only as whole frames, answered or not
                // (a notification has no reply), so a shortfall means one formed.
                let formed = transport.buffered() < held + read;
                partial_since =
                    next_partial_since(partial_since, formed, transport.buffered(), arrived);
                for bytes in frames {
                    if stream.write_all(&bytes).is_err() {
                        return;
                    }
                }
                if close_after_reply.load(Ordering::SeqCst) {
                    // Successful replies precede the exit guard's publication.
                    return;
                }
            }
            Err(TransportError::Frame(error)) => {
                // `feed`'s contract: a bad frame closes this connection only.
                if let Ok(bytes) = frame::encode(&jsonrpc_error(None, &frame_error(&error)), limits)
                {
                    let _ = stream.write_all(&bytes);
                }
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
            Err(_) => return,
        }
    }
}

/// The read timeout for the next read: the idle timeout with nothing buffered,
/// else what is left of the partial frame's deadline. `None` once it has passed.
fn read_wait(timeouts: Timeouts, partial_since: Option<Instant>) -> Option<Duration> {
    match partial_since {
        None => Some(timeouts.idle),
        Some(since) => timeouts
            .frame
            .checked_sub(since.elapsed())
            .filter(|left| !left.is_zero()),
    }
}

/// When the buffered partial frame began after a read that `arrived`: none
/// with nothing buffered; this read when it formed a frame or started the
/// partial one; otherwise unchanged, so a trickle does not extend the deadline.
fn next_partial_since(
    previous: Option<Instant>,
    formed_a_frame: bool,
    buffered: usize,
    arrived: Instant,
) -> Option<Instant> {
    if buffered == 0 {
        None
    } else if formed_a_frame {
        Some(arrived)
    } else {
        previous.or(Some(arrived))
    }
}

fn frame_error(error: &FrameError) -> ProtocolError {
    let code = match error {
        FrameError::DeclaredTooLarge { .. } | FrameError::ResponseTooLarge { .. } => {
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
        }
        _ => ErrorCode::JsonRpc(JsonRpcErrorCode::ParseError),
    };
    ProtocolError::new(code, error.to_string())
}

/// Parses and validates one frame on the connection thread and forwards the
/// admitted request to the editor.
struct ForwardingHandler {
    close_after_reply: Arc<AtomicBool>,
    client_id: ClientId,
    limits: Limits,
    sink: SyncSender<IpcRequest>,
    reply_timeout: Duration,
    shared: Arc<Shared>,
    policy: CapabilityPolicy,
    write_grant: Arc<AtomicBool>,
    schema: ProtocolSchemaRegistry,
    role: AgentRole,
    authenticated_role: Option<crate::capability::SessionRole>,
    credentials: Option<Arc<Credentials>>,
    role_bound: bool,
    reviewer_proposals_enabled: bool,
}

impl McpHandler for ForwardingHandler {
    fn handle(&mut self, request: &str) -> Option<String> {
        let value = match JsonValue::parse_with_limits(request, &self.limits) {
            Ok(value) => value,
            Err(error) => {
                return Some(jsonrpc_error(
                    None,
                    &ProtocolError::parse_error(error.to_string()),
                ))
            }
        };
        if value.as_object().is_none() {
            return Some(jsonrpc_error(
                None,
                &ProtocolError::invalid_request("request is not a JSON object"),
            ));
        }
        let id = match value.get("id") {
            None => None,
            Some(id @ (JsonValue::Number(_) | JsonValue::String(_))) => Some(id.clone()),
            Some(_) => {
                return Some(jsonrpc_error(
                    None,
                    &ProtocolError::invalid_request("id must be a number or a string"),
                ))
            }
        };
        if value.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            return Some(jsonrpc_error(
                id.as_ref(),
                &ProtocolError::invalid_request("jsonrpc must be \"2.0\""),
            ));
        }
        let Some(method) = value.get("method").and_then(JsonValue::as_str) else {
            return Some(jsonrpc_error(
                id.as_ref(),
                &ProtocolError::invalid_request("method must be a string"),
            ));
        };
        // Notifications never enqueue source-changing work. In particular an
        // id-less tools/call cannot gain a mutation merely by its MCP envelope.
        let id = id?;
        Some(self.dispatch(&id, method, value.get("params")))
    }
}

impl ForwardingHandler {
    fn dispatch(&mut self, id: &JsonValue, method: &str, params: Option<&JsonValue>) -> String {
        if self.close_after_reply.load(Ordering::SeqCst)
            || self.shared.shutdown_pending.load(Ordering::SeqCst)
        {
            return jsonrpc_error(Some(id), &ProtocolError::agent_mutations_stopped());
        }
        if self.credentials.is_some() {
            if method == "session.authenticate" {
                return self.authenticate(id, params);
            }
            // The first ordinary request locks in the anonymous Reviewer
            // ceiling; credentials cannot upgrade an already-used session.
            self.role_bound = true;
        }
        match method {
            "initialize" => jsonrpc_success(
                Some(id),
                &JsonValue::Object(vec![
                    (
                        "protocolVersion".into(),
                        JsonValue::String(MCP_PROTOCOL_VERSION.into()),
                    ),
                    (
                        "capabilities".into(),
                        JsonValue::Object(vec![
                            ("tools".into(), JsonValue::Object(Vec::new())),
                            ("resources".into(), JsonValue::Object(Vec::new())),
                            ("prompts".into(), JsonValue::Object(Vec::new())),
                        ]),
                    ),
                    (
                        "serverInfo".into(),
                        JsonValue::Object(vec![
                            ("name".into(), JsonValue::String("editxr".into())),
                            (
                                "version".into(),
                                JsonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
                        ]),
                    ),
                ]),
            ),
            "shutdown" => {
                let admission = lock(&self.shared.shutdown_admission);
                if self.credentials_revoked()
                    || self.role != AgentRole::Editor
                    || !profile_allows_method(&self.current_profile(), "document.apply_transaction")
                    || !self.write_grant.load(Ordering::SeqCst)
                    || self
                        .policy
                        .check_operation("document.apply_transaction")
                        .is_err()
                {
                    return jsonrpc_error(
                        Some(id),
                        &ProtocolError::capability_denied("shutdown", "trusted_writer"),
                    );
                }
                if params.is_some_and(|p| p.as_object().is_none_or(|fields| !fields.is_empty())) {
                    return jsonrpc_error(
                        Some(id),
                        &ProtocolError::invalid_params("shutdown accepts no arguments"),
                    );
                }
                if self.shared.shutdown_pending.swap(true, Ordering::SeqCst) {
                    return jsonrpc_error(Some(id), &ProtocolError::agent_mutations_stopped());
                }
                // Block queued writes before publishing the barrier, but defer irreversible
                // revocation until the inbox no longer reports full.
                if !self.write_grant.swap(false, Ordering::SeqCst) {
                    self.shared.shutdown_pending.store(false, Ordering::SeqCst);
                    return jsonrpc_error(
                        Some(id),
                        &ProtocolError::capability_denied("shutdown", "trusted_writer"),
                    );
                }
                let answer = match self.enqueue(id, RpcRequest::ShutdownService) {
                    Ok(answer) => Some(answer),
                    Err(TrySendError::Full(())) => {
                        self.write_grant.store(true, Ordering::SeqCst);
                        self.shared.shutdown_pending.store(false, Ordering::SeqCst);
                        return forward_refused(id, EDITOR_BUSY);
                    }
                    Err(TrySendError::Disconnected(())) => None,
                };
                self.shared.agents_stopped.store(true, Ordering::SeqCst);
                if let Some(credentials) = &self.credentials {
                    credentials.revoke();
                }
                drop(admission);
                let response = match answer {
                    Some(answer) => self.await_forward(id, &answer, false),
                    None => forward_refused(id, "editor closed the request without an answer"),
                };
                self.close_after_reply.store(true, Ordering::SeqCst);
                response
            }
            "agent.delegate" => self.update_agent_policy(id, params, true),
            "agent.policy.tighten" => self.update_agent_policy(id, params, false),
            "agent.identity" => self.agent_identity(id),
            "resources/list" => jsonrpc_success(Some(id), &surface_resources()),
            "resources/read" => self.read_resource(id, params),
            "prompts/list" => jsonrpc_success(Some(id), &surface_prompts()),
            "prompts/get" => surface_prompt(id, params),
            "a2a.agent_card" | "a2a.delegate_task" | "a2a.get_task" | "a2a.disconnect"
            | "a2a.reconnect" => self.a2a(id, method, params),
            "ping" => jsonrpc_success(Some(id), &JsonValue::Object(Vec::new())),
            "tools/list" => jsonrpc_success(Some(id), &local_tools()),
            "tools/call" => {
                let Some(name) = params
                    .and_then(|p| p.get("name"))
                    .and_then(JsonValue::as_str)
                else {
                    return jsonrpc_error(
                        Some(id),
                        &ProtocolError::invalid_params("missing or non-string tool 'name'"),
                    );
                };
                // Tool names are a closed namespace: a tool cannot recursively
                // invoke tools/call, initialize, or a future protocol method.
                if !LOCAL_TOOL_NAMES.contains(&name) {
                    return jsonrpc_error(Some(id), &ProtocolError::method_not_found(name));
                }
                self.invoke(id, name, params.and_then(|p| p.get("arguments")), true)
            }
            _ => self.invoke(id, method, params, false),
        }
    }

    fn read_resource(&self, id: &JsonValue, params: Option<&JsonValue>) -> String {
        let result = (|| {
            let params =
                params.ok_or_else(|| ProtocolError::invalid_params("missing resource params"))?;
            surface_keys(params, &["uri", "workspace_id", "expected_revision"])?;
            let uri = params
                .get("uri")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| ProtocolError::invalid_params("missing uri"))?;
            let mut fields = params
                .as_object()
                .expect("validated object")
                .iter()
                .filter(|(key, _)| key != "uri")
                .cloned()
                .collect::<Vec<_>>();
            let method = match uri {
                "editxr://editor" => "editor.info",
                "editxr://document" => "document.source",
                "editxr://document/outline" => "document.outline",
                "editxr://document/selection" => "document.selection",
                "editxr://git/status" => "git.status",
                "editxr://diagnostics" => "document.validate",
                _ => {
                    let block = crate::protocol::resources::parse_block_uri(uri)
                        .ok_or_else(|| ProtocolError::invalid_params("unknown resource uri"))?;
                    // Fixed cap: two validated context fields plus one block ID.
                    fields.push(("block_id".into(), JsonValue::String(block.into())));
                    "document.get_block"
                }
            };
            // Existing reads accept no context fields. Refuse rather than ignore them.
            let arguments = JsonValue::Object(fields);
            let wire = if method == "git.status" {
                self.policy.check_operation(method)?;
                CapabilityPolicy::for_role(self.role).check_operation(method)?;
                let request = surface_request(method, Some(&arguments), &self.schema)?;
                self.forward(id, request, false, method)
            } else {
                self.invoke(id, method, Some(&arguments), false)
            };
            let response = JsonValue::parse(&wire).expect("generated JSON-RPC response");
            if response.get("error").is_some() {
                return Ok(wire);
            }
            let value = response.get("result").expect("successful result");
            let contents = JsonValue::Object(vec![(
                "contents".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.into())),
                    (
                        "mimeType".into(),
                        JsonValue::String("application/json".into()),
                    ),
                    ("text".into(), JsonValue::String(value.serialize())),
                ])]),
            )]);
            Ok(jsonrpc_success(Some(id), &contents))
        })();
        result.unwrap_or_else(|error| jsonrpc_error(Some(id), &error))
    }

    fn authenticate(&mut self, id: &JsonValue, params: Option<&JsonValue>) -> String {
        if self.role_bound {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::capability_denied("session.authenticate", "fresh_connection"),
            );
        }
        self.role_bound = true;
        // Reject duplicate/unknown keys without echoing any untrusted field
        // (credentials must not be reflected in error messages).
        let pairs = params.and_then(JsonValue::as_object);
        if pairs.is_none_or(|pairs| {
            pairs.len() > 2
                || pairs.iter().any(|(key, value)| {
                    !matches!(key.as_str(), "role" | "token") || value.as_str().is_none()
                })
                || pairs.iter().filter(|(k, _)| k == "role").count() > 1
                || pairs.iter().filter(|(k, _)| k == "token").count() > 1
        }) {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::invalid_params(
                    "authentication requires unique string role/token fields",
                ),
            );
        }
        let claim = params
            .and_then(|p| p.get("role"))
            .and_then(JsonValue::as_str);
        let token = params
            .and_then(|p| p.get("token"))
            .and_then(JsonValue::as_str);
        let role = self
            .credentials
            .as_ref()
            .map_or(crate::capability::SessionRole::Reviewer, |c| {
                c.session_role(claim, token)
            });
        self.role = role.ceiling();
        self.authenticated_role = Some(role);
        if let Some(intersection) = lock(&self.shared.agent_permissions).get_mut(&self.client_id) {
            intersection.agent_adapter_capability = AgentPermissionProfile::from_session_role(role);
        }
        jsonrpc_success(
            Some(id),
            &JsonValue::Object(vec![("role".into(), JsonValue::String(role.name().into()))]),
        )
    }

    fn update_agent_policy(
        &self,
        id: &JsonValue,
        params: Option<&JsonValue>,
        delegation: bool,
    ) -> String {
        if self.credentials_revoked()
            || self.authenticated_role != Some(crate::capability::SessionRole::Editor)
            || !self.write_grant.load(Ordering::SeqCst)
            || self
                .policy
                .check_operation("document.apply_transaction")
                .is_err()
        {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::capability_denied(
                    if delegation {
                        "agent.delegate"
                    } else {
                        "agent.policy.tighten"
                    },
                    "trusted_editor",
                ),
            );
        }
        let (agent_id, profile) = match parse_agent_policy_params(params) {
            Ok(policy) => policy,
            Err(error) => return jsonrpc_error(Some(id), &error),
        };

        let _admission = lock(&self.shared.permission_admission);
        // Do not change policy while a previously admitted request is awaiting
        // the editor; later admissions recheck the new profile under this lock.
        if self.shared.in_flight.load(Ordering::SeqCst) != 0 {
            return forward_refused(id, EDITOR_BUSY);
        }
        let mut permissions = lock(&self.shared.agent_permissions);
        let Some(intersection) = permissions.get_mut(&agent_id) else {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::capability_denied(
                    if delegation {
                        "agent.delegate"
                    } else {
                        "agent.policy.tighten"
                    },
                    "connected_agent",
                ),
            );
        };
        if delegation {
            intersection.restrict_delegation(&profile);
        } else {
            intersection.tighten_user_policy(&profile);
        }
        jsonrpc_success(
            Some(id),
            &JsonValue::Object(vec![
                ("agent_id".into(), JsonValue::String(agent_id.0)),
                (
                    "status".into(),
                    JsonValue::String(if delegation { "delegated" } else { "tightened" }.into()),
                ),
            ]),
        )
    }

    fn agent_identity(&self, id: &JsonValue) -> String {
        if !self.role_bound || self.credentials_revoked() {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::capability_denied("agent.identity", "active_session"),
            );
        }
        let role = self
            .authenticated_role
            .map_or("reviewer", crate::capability::SessionRole::name);
        jsonrpc_success(
            Some(id),
            &JsonValue::Object(vec![
                (
                    "agent_id".into(),
                    JsonValue::String(self.client_id.0.clone()),
                ),
                ("role".into(), JsonValue::String(role.into())),
            ]),
        )
    }

    fn credentials_revoked(&self) -> bool {
        self.shared.agents_stopped.load(Ordering::SeqCst)
            || self.credentials.as_ref().is_some_and(|c| c.is_revoked())
    }

    fn current_profile(&self) -> AgentPermissionProfile {
        lock(&self.shared.agent_permissions)
            .get(&self.client_id)
            .map(CapabilityIntersection::compute_effective)
            .unwrap_or_else(|| {
                AgentPermissionProfile::from_role(self.policy.role).intersect(
                    &self.authenticated_role.map_or_else(
                        || AgentPermissionProfile::from_role(self.role),
                        AgentPermissionProfile::from_session_role,
                    ),
                )
            })
    }

    fn invoke(
        &self,
        id: &JsonValue,
        method: &str,
        params: Option<&JsonValue>,
        tool: bool,
    ) -> String {
        let (effective_role, authenticated_role) = if self.credentials_revoked() {
            (AgentRole::Reviewer, None)
        } else {
            (self.role, self.authenticated_role)
        };
        if reviewer_proposal_disabled(
            method,
            effective_role,
            authenticated_role,
            self.reviewer_proposals_enabled,
        ) {
            return jsonrpc_error(
                Some(id),
                &ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                    "REVIEWER_PROPOSALS_DISABLED",
                ),
            );
        }
        match self.decode_request(method, params, id) {
            Ok(request) => self.forward(id, request, tool, method),
            Err(error) => jsonrpc_error(Some(id), &error),
        }
    }

    fn decode_request(
        &self,
        method: &str,
        params: Option<&JsonValue>,
        id: &JsonValue,
    ) -> Result<RpcRequest, ProtocolError> {
        if !matches!(
            method,
            "editor.info"
                | "editor_info"
                | "document.get_outline"
                | "document.outline"
                | "document_outline"
                | "document.get_block"
                | "document_get_block"
                | "document.get_neighborhood"
                | "document_get_neighborhood"
                | "document.changes_since"
                | "document_changes_since"
                | "git.status"
                | "git_status"
                | "document.apply_transaction"
                | "document_apply_transaction"
                | "proposal.submit"
                | "document.claim_intent"
                | "document.get_range"
                | "document_get_range"
                | "document.validate"
                | "document_validate"
                | "editor.focus_block"
                | "editor_focus_block"
                | "editor.jump_to_heading"
                | "editor_jump_to_heading"
                | "document.source"
                | "document.selection"
        ) {
            return Err(ProtocolError::method_not_found(method));
        }
        if matches!(
            method,
            "document.apply_transaction" | "document_apply_transaction"
        ) {
            if self.credentials_revoked() {
                return Err(ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::AgentMutationsStopped),
                    "AGENT_MUTATIONS_STOPPED",
                ));
            }
            if !self.write_grant.load(Ordering::SeqCst) {
                return Err(ProtocolError::capability_denied(
                    method,
                    "apply_transaction",
                ));
            }
        }
        // The same capability check precedes argument validation for both
        // transports, including read policies with an explicit narrower mask.
        if method == "document.selection" {
            use crate::capability::EditorCapability;
            let capability = EditorCapability::READ_SELECTION;
            if !self.policy.allows(capability)
                || !CapabilityPolicy::for_role(self.role).allows(capability)
            {
                return Err(ProtocolError::capability_denied(method, "read_selection"));
            }
        } else {
            self.policy.check_operation(method)?;
            CapabilityPolicy::for_role(self.role).check_operation(method)?;
        }
        if is_surface_method(method) {
            return surface_request(method, params, &self.schema);
        }
        if matches!(method, "proposal.submit" | "document.claim_intent") {
            CapabilityPolicy::for_role(self.policy.role).check_operation(method)?;
            CapabilityPolicy::for_role(self.role).check_operation(method)?;
        }
        // A transport mask may narrow access, but cannot elevate the bound
        // role. Reuse the permission profile intersection without invoking
        // its legacy locked-service mutation adapter (the reducer stays the
        // sole writer). Workspace/revision/anchor checks remain in core.
        let effective = self.current_profile();
        if !profile_allows_method(&effective, method) {
            return Err(ProtocolError::capability_denied(
                method,
                "current_agent_policy",
            ));
        }
        if matches!(
            method,
            "document.apply_transaction" | "document_apply_transaction"
        ) && effective.propose_only
        {
            return Err(ProtocolError::capability_denied(
                method,
                "apply_transaction",
            ));
        }
        if params.is_some_and(|p| p.as_object().is_none()) {
            return Err(ProtocolError::invalid_params("arguments must be an object"));
        }
        if let Some(arguments) = params {
            match method {
                "document.get_block" | "document_get_block" => {
                    only_keys(arguments, &["block_id"], 0, "read arguments")?;
                }
                "document.changes_since" | "document_changes_since" => {
                    only_keys(arguments, &["since_revision"], 1, "read arguments")?;
                }
                "document.get_neighborhood" | "document_get_neighborhood" => {
                    only_keys(
                        arguments,
                        &["block_id", "radius", "byte_budget"],
                        1,
                        "read arguments",
                    )?;
                }
                "editor.info"
                | "editor_info"
                | "document.get_outline"
                | "document.outline"
                | "document_outline"
                | "git.status"
                | "git_status" => only_keys(arguments, &[], 0, "read arguments")?,
                _ => {}
            }
        }
        Ok(match method {
            "editor.info" | "editor_info" => RpcRequest::EditorInfo,
            "document.get_outline" | "document.outline" | "document_outline" => {
                RpcRequest::DocumentOutline
            }
            "document.get_block" | "document_get_block" => {
                let block_id = params
                    .and_then(|p| p.get("block_id"))
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| ProtocolError::invalid_params("missing 'block_id'"))?;
                self.schema.validate_block_id(block_id)?;
                RpcRequest::DocumentGetBlock {
                    block_id: block_id.to_owned(),
                }
            }
            "document.get_neighborhood" | "document_get_neighborhood" => {
                let params =
                    params.ok_or_else(|| ProtocolError::invalid_params("missing parameters"))?;
                let block_id = params
                    .get("block_id")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| ProtocolError::invalid_params("missing 'block_id'"))?;
                self.schema.validate_block_id(block_id)?;
                let radius = params
                    .get("radius")
                    .and_then(JsonValue::as_i64)
                    .filter(|value| (0..=128).contains(value))
                    .ok_or_else(|| {
                        ProtocolError::invalid_params("'radius' must be an integer in 0..=128")
                    })?;
                let radius = usize::try_from(radius)
                    .map_err(|_| ProtocolError::invalid_params("invalid 'radius'"))?;
                let byte_budget = params
                    .get("byte_budget")
                    .and_then(JsonValue::as_i64)
                    .filter(|value| (0..=65_536).contains(value))
                    .ok_or_else(|| {
                        ProtocolError::invalid_params(
                            "'byte_budget' must be an integer in 0..=65536",
                        )
                    })?;
                let byte_budget = usize::try_from(byte_budget)
                    .map_err(|_| ProtocolError::invalid_params("invalid 'byte_budget'"))?;
                RpcRequest::DocumentNeighborhood {
                    block_id: block_id.to_owned(),
                    radius,
                    byte_budget,
                }
            }
            "document.changes_since" | "document_changes_since" => {
                let since_revision = parse_brokerage_since_revision(params)?;
                RpcRequest::DocumentChangesSince { since_revision }
            }
            "git.status" | "git_status" => RpcRequest::GitStatus,
            "document.claim_intent" => claim_request(&self.schema, params)?,
            "proposal.submit" => {
                let RpcRequest::ApplyTransaction {
                    transaction,
                    workspace_id: Some(workspace_id),
                    ..
                } = apply_request(&self.schema, params, &self.client_id, Some(id))?
                else {
                    return Err(ProtocolError::invalid_params(
                        "proposal requires a workspace",
                    ));
                };
                RpcRequest::SubmitProposal {
                    transaction,
                    workspace_id,
                }
            }
            _ => return apply_request(&self.schema, params, &self.client_id, Some(id)),
        })
    }

    fn enqueue(
        &self,
        id: &JsonValue,
        request: RpcRequest,
    ) -> Result<Receiver<String>, TrySendError<()>> {
        let (reply, answer) = mpsc::sync_channel(1);
        let envelope = IpcRequest {
            client_id: self.client_id.clone(),
            request_id: id.serialize(),
            request,
            reply,
        };
        self.shared.in_flight.fetch_add(1, Ordering::SeqCst);
        match self.sink.try_send(envelope) {
            Ok(()) => Ok(answer),
            Err(error) => {
                self.shared.in_flight.fetch_sub(1, Ordering::SeqCst);
                Err(match error {
                    TrySendError::Full(_) => TrySendError::Full(()),
                    TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
                })
            }
        }
    }

    fn forward(&self, id: &JsonValue, request: RpcRequest, tool: bool, method: &str) -> String {
        let queued = {
            let _admission = lock(&self.shared.permission_admission);
            if !profile_allows_method(&self.current_profile(), method) {
                return jsonrpc_error(
                    Some(id),
                    &ProtocolError::capability_denied(method, "current_agent_policy"),
                );
            }
            self.enqueue(id, request)
        };
        match queued {
            Ok(answer) => self.await_forward(id, &answer, tool),
            Err(TrySendError::Full(())) => forward_refused(id, EDITOR_BUSY),
            Err(TrySendError::Disconnected(())) => {
                forward_refused(id, "editor closed the request without an answer")
            }
        }
    }

    fn await_forward(&self, id: &JsonValue, answer: &Receiver<String>, tool: bool) -> String {
        let outcome = answer.recv_timeout(self.reply_timeout);
        self.shared.in_flight.fetch_sub(1, Ordering::SeqCst);
        match outcome {
            Ok(body) => wrap(id, &body, tool),
            Err(RecvTimeoutError::Timeout) => forward_refused(
                id,
                &format!(
                    "editor did not answer within {} ms",
                    self.reply_timeout.as_millis()
                ),
            ),
            Err(RecvTimeoutError::Disconnected) => {
                forward_refused(id, "editor closed the request without an answer")
            }
        }
    }
}

const EDITOR_BUSY: &str = "editor busy";

fn forward_refused(id: &JsonValue, message: &str) -> String {
    jsonrpc_error(
        Some(id),
        &ProtocolError::new(ErrorCode::Custom(SERVER_ERROR), message.to_owned()),
    )
}

/// The policy applies to the effective ceiling. A Proposer session also has the Reviewer ceiling, so
/// it is the one session exempted; a client that never authenticated holds that ceiling too and is
/// refused like an authenticated Reviewer: fail closed.
fn reviewer_proposal_disabled(
    method: &str,
    effective_role: AgentRole,
    authenticated_role: Option<crate::capability::SessionRole>,
    reviewer_proposals_enabled: bool,
) -> bool {
    method == "proposal.submit"
        && effective_role == AgentRole::Reviewer
        && authenticated_role != Some(crate::capability::SessionRole::Proposer)
        && !reviewer_proposals_enabled
}

/// Strict, bounded ingress for advisory intents. No write grant is created.
fn claim_request(
    schema: &ProtocolSchemaRegistry,
    params: Option<&JsonValue>,
) -> Result<RpcRequest, ProtocolError> {
    let bad = || {
        ProtocolError::invalid_params(
            "intent requires workspace_id, 1..=256 anchor_ids and ttl_ms in 1..=60000",
        )
    };
    let params = params.ok_or_else(bad)?;
    only_keys(
        params,
        &["workspace_id", "anchor_ids", "ttl_ms"],
        0,
        "intent arguments",
    )?;
    let workspace_id = params
        .get("workspace_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(bad)?;
    schema.validate_workspace_id(workspace_id)?;
    let anchors = params
        .get("anchor_ids")
        .and_then(JsonValue::as_array)
        .ok_or_else(bad)?;
    if !(1..=256).contains(&anchors.len()) {
        return Err(bad());
    }
    let ttl_ms = params
        .get("ttl_ms")
        .and_then(JsonValue::as_u64)
        .ok_or_else(bad)?;
    if !(1..=60_000).contains(&ttl_ms) {
        return Err(bad());
    }
    let anchor_ids = anchors
        .iter()
        .map(|v| {
            let id = v.as_str().ok_or_else(bad)?;
            schema.validate_block_id(id)?;
            Ok(id.to_owned())
        })
        .collect::<Result<Vec<_>, ProtocolError>>()?;
    Ok(RpcRequest::ClaimIntent {
        workspace_id: workspace_id.to_owned(),
        anchor_ids,
        ttl_ms,
    })
}

fn parse_brokerage_since_revision(
    params: Option<&JsonValue>,
) -> Result<BufferRevision, ProtocolError> {
    let revision = params
        .and_then(|p| p.get("since_revision"))
        .and_then(JsonValue::as_u64)
        .filter(|revision| *revision <= MAX_SAFE_JSON_INTEGER)
        .ok_or_else(|| {
            ProtocolError::invalid_params(
                "'since_revision' must be a non-negative safe JSON integer",
            )
        })?;
    Ok(BufferRevision::from_u64(revision))
}

/// Maps `document.apply_transaction` params to the reducer request.
///
/// Strict on purpose: every anchor reference must name its anchor id and
/// affinity, nothing is defaulted, and only the anchored text operations are
/// accepted (the document engine does not yet compile structural operations).
fn apply_request(
    schema: &ProtocolSchemaRegistry,
    params: Option<&JsonValue>,
    client_id: &ClientId,
    id: Option<&JsonValue>,
) -> Result<RpcRequest, ProtocolError> {
    let params = params.ok_or_else(|| ProtocolError::invalid_params("missing 'params' object"))?;
    if params.as_object().is_none() {
        return Err(ProtocolError::invalid_params("'params' must be an object"));
    }
    let validated = schema.validate_mutation_request(params)?;
    let operations = params
        .get("operations")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| ProtocolError::invalid_params("'operations' must be an array"))?;
    let ops = operations
        .iter()
        .enumerate()
        .map(|(index, op)| wire_op(op, index))
        .collect::<Result<Vec<_>, _>>()?;
    let expected = BufferRevision::from_u64(validated.expected_revision);
    let transaction = Transaction {
        id: TransactionId(format!(
            "{}:{}",
            client_id.0,
            id.map_or_else(String::new, JsonValue::serialize)
        )),
        origin: MutationOrigin::Agent {
            client_id: client_id.clone(),
        },
        base_revision: expected,
        ops,
        metadata: TransactionMetadata::default(),
    };
    Ok(RpcRequest::ApplyTransaction {
        transaction: Box::new(transaction),
        workspace_id: Some(validated.workspace_id),
        expected_revision: Some(expected),
    })
}

fn only_keys(
    value: &JsonValue,
    allowed: &[&str],
    index: usize,
    what: &str,
) -> Result<(), ProtocolError> {
    let pairs = value.as_object().ok_or_else(|| {
        ProtocolError::invalid_params(format!("operation {index} {what} must be an object"))
    })?;
    match pairs
        .iter()
        .find(|(key, _)| !allowed.contains(&key.as_str()))
    {
        Some((key, _)) => Err(ProtocolError::invalid_params(format!(
            "operation {index} {what} has unexpected property {key:?}"
        ))),
        None => Ok(()),
    }
}

fn wire_op(op: &JsonValue, index: usize) -> Result<EditOp, ProtocolError> {
    let text = |key: &str| {
        op.get(key)
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                ProtocolError::invalid_params(format!("operation {index} missing string '{key}'"))
            })
    };
    let range = || -> Result<AnchorRange, ProtocolError> {
        Ok(AnchorRange {
            start: wire_anchor(op.get("start"), index, "start")?,
            end: wire_anchor(op.get("end"), index, "end")?,
        })
    };
    match op.get("op").and_then(JsonValue::as_str) {
        Some("insert_text") => Ok(EditOp::InsertText {
            at: wire_anchor(op.get("at"), index, "at")?,
            text: text("text")?,
        }),
        Some("delete_range") => Ok(EditOp::DeleteRange { range: range()? }),
        Some("replace_range") => Ok(EditOp::ReplaceRange {
            range: range()?,
            text: text("text")?,
        }),
        Some(other) => Err(ProtocolError::invalid_params(format!(
            "operation {index} ({other}) is not available over local IPC yet"
        ))),
        None => Err(ProtocolError::invalid_params(format!(
            "operation {index} missing 'op'"
        ))),
    }
}

fn wire_anchor(
    value: Option<&JsonValue>,
    index: usize,
    key: &str,
) -> Result<AnchorRef, ProtocolError> {
    let bad = |detail: &str| {
        ProtocolError::invalid_params(format!("operation {index} '{key}': {detail}"))
    };
    let value = value.ok_or_else(|| bad("missing anchor reference"))?;
    only_keys(value, &["anchor_id", "affinity"], index, key)?;
    let anchor_id = value
        .get("anchor_id")
        .and_then(JsonValue::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .ok_or_else(|| bad("'anchor_id' must be a string of 1..=128 bytes"))?;
    let affinity = match value.get("affinity").and_then(JsonValue::as_str) {
        Some("before") => Affinity::Before,
        Some("after") => Affinity::After,
        _ => return Err(bad("'affinity' must be \"before\" or \"after\"")),
    };
    Ok(AnchorRef {
        anchor_id: AnchorId(anchor_id.to_owned()),
        affinity,
    })
}

/// Wraps a reducer response body in a JSON-RPC envelope. A body shaped
/// `{"error":{...}}` becomes the error member as is.
fn wrap(id: &JsonValue, body: &str, tool: bool) -> String {
    let Ok(value) = JsonValue::parse(body) else {
        return jsonrpc_error(
            Some(id),
            &ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "editor produced a response that is not JSON",
            ),
        );
    };
    match value.get("error") {
        Some(error) => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{}}}",
            id.serialize(),
            error.serialize()
        ),
        None if tool => mcp_tool_result(Some(id), body, false),
        None => jsonrpc_success(Some(id), &value),
    }
}

// Advertise only operations backed by the shipping reducer and host.
const LOCAL_TOOL_NAMES: [&str; 11] = [
    "editor_info",
    "document_outline",
    "document_get_block",
    "document_get_neighborhood",
    "document_changes_since",
    "git_status",
    "document_apply_transaction",
    "document_get_range",
    "document_validate",
    "editor_focus_block",
    "editor_jump_to_heading",
];

fn local_tools() -> JsonValue {
    let tools = LOCAL_TOOL_NAMES.into_iter().map(|name| {
        let schema = match name {
            "document_validate" => JsonValue::parse(r#"{"type":"object","properties":{"workspace_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0,"maximum":9007199254740991}},"additionalProperties":false}"#).expect("constant validation schema"),
            "document_get_range" => JsonValue::parse(r#"{"type":"object","properties":{"start":{"type":"integer","minimum":0},"end":{"type":"integer","minimum":0},"workspace_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0,"maximum":9007199254740991}},"required":["start","end"],"additionalProperties":false}"#).expect("constant range schema"),
            "editor_focus_block" => JsonValue::parse(r#"{"type":"object","properties":{"block_id":{"type":"string","minLength":1,"maxLength":128},"workspace_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0,"maximum":9007199254740991}},"required":["block_id"],"additionalProperties":false}"#).expect("constant focus schema"),
            "editor_jump_to_heading" => JsonValue::parse(r#"{"type":"object","properties":{"heading":{"type":"string","maxLength":128},"workspace_id":{"type":"string"},"expected_revision":{"type":"integer","minimum":0,"maximum":9007199254740991}},"required":["heading"],"additionalProperties":false}"#).expect("constant heading schema"),
            "document_get_block" => JsonValue::parse(r#"{"type":"object","properties":{"block_id":{"type":"string","minLength":1,"maxLength":128}},"required":["block_id"],"additionalProperties":false}"#).expect("constant block schema"),
            "document_get_neighborhood" => JsonValue::parse(r#"{"type":"object","properties":{"block_id":{"type":"string","minLength":1,"maxLength":128},"radius":{"type":"integer","minimum":0,"maximum":128},"byte_budget":{"type":"integer","minimum":0,"maximum":65536}},"required":["block_id","radius","byte_budget"],"additionalProperties":false}"#).expect("constant neighborhood schema"),
            "document_changes_since" => JsonValue::parse(r#"{"type":"object","properties":{"since_revision":{"type":"integer","minimum":0,"maximum":9007199254740991}},"required":["since_revision"],"additionalProperties":false}"#).expect("constant changes-since schema"),
            "document_apply_transaction" => local_mutation_schema(),
            _ => JsonValue::parse(r#"{"type":"object","properties":{},"additionalProperties":false}"#).expect("constant empty schema"),
        };
        JsonValue::Object(vec![
            ("name".into(), JsonValue::String(name.into())),
            ("description".into(), JsonValue::String(match name {
                "editor_info" => "Read current editor identity, revision and dirty state",
                "document_outline" => "Read heading identifiers of the committed revision",
                "document_get_block" => "Read one heading block and issue a bounded session anchor",
                "document_get_neighborhood" => "Read bounded neighborhood context around a heading block with explicit truncation",
                "document_changes_since" => "Read bounded block-change metadata since a buffer revision",
                "git_status" => "Read the current reducer Git snapshot",
                "document_get_range" => "Read at most 65536 canonical UTF-8 bytes",
                "document_validate" => "Read Markdown validity and diagnostics",
                "editor_focus_block" | "editor_jump_to_heading" => "Navigate without changing source",
                _ => "Apply anchored text operations through the single writer; requires trusted explicit write grant",
            }.into())),
            ("inputSchema".into(), schema),
        ])
    }).collect();
    JsonValue::Object(vec![("tools".into(), JsonValue::Array(tools))])
}

fn local_mutation_schema() -> JsonValue {
    let registry = JsonValue::parse(include_str!(
        "../protocol/editor-control-service.schema.json"
    ))
    .expect("committed protocol schema is JSON");
    let defs = registry.get("$defs").expect("schema definitions");
    let operations = defs
        .get("EditOperation")
        .and_then(|d| d.get("oneOf"))
        .and_then(JsonValue::as_array)
        .expect("protocol operations");
    // Structural edits are not compiled by the local ingress. Export only
    // the anchored text operations its existing decoder can actually accept.
    let text_operations = operations
        .iter()
        .filter(|op| {
            op.get("properties")
                .and_then(|p| p.get("op"))
                .and_then(|p| p.get("const"))
                .and_then(JsonValue::as_str)
                .is_some_and(|name| {
                    matches!(name, "insert_text" | "delete_range" | "replace_range")
                })
        })
        .cloned()
        .collect();
    let definitions = ["WorkspaceId", "BufferRevision", "AnchorRef", "Affinity"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                defs.get(name).expect("protocol definition").clone(),
            )
        })
        .chain(std::iter::once((
            "EditOperation".into(),
            JsonValue::Object(vec![("oneOf".into(), JsonValue::Array(text_operations))]),
        )))
        .collect();
    let JsonValue::Object(fields) = defs
        .get("MutationRequest")
        .expect("mutation schema")
        .clone()
    else {
        unreachable!("committed MutationRequest is an object")
    };
    JsonValue::Object(
        fields
            .into_iter()
            .chain(std::iter::once((
                "$defs".into(),
                JsonValue::Object(definitions),
            )))
            .collect(),
    )
}

#[cfg(test)]
mod intent_tests {
    use super::*;
    use crate::capability::EditorCapability;

    // traceability: F-023-UNW-01 - transport masks and process ceilings cannot promote an authenticated Proposer.
    // mutant: bypass the session propose-only profile when the transport has an explicit ALL mask.
    #[test]
    fn proposer_session_intersects_transport_role_and_explicit_masks_before_dispatch() {
        for (ceiling, mask, proposal_code) in [
            (AgentRole::Editor, EditorCapability::ALL, -32602),
            (AgentRole::Admin, EditorCapability::ALL, -32602),
            (AgentRole::ReadOnly, EditorCapability::ALL, 1003),
            (AgentRole::Editor, EditorCapability::READ_DOCUMENT, 1003),
        ] {
            let (sink, inbox) = mpsc::sync_channel(1);
            let write_grant = Arc::new(AtomicBool::new(true));
            let shared = Arc::new(Shared {
                stop: AtomicBool::new(false),
                shutdown_requested: AtomicBool::new(false),
                shutdown_pending: AtomicBool::new(false),
                shutdown_admission: Mutex::new(()),
                agents_stopped: AtomicBool::new(false),
                a2a: Mutex::new(A2aFacade::default()),
                write_grant: Arc::clone(&write_grant),
                active: AtomicUsize::new(0),
                in_flight: AtomicUsize::new(0),
                permission_admission: Mutex::new(()),
                agent_permissions: Mutex::new(HashMap::new()),
                registry: Mutex::new(HashMap::new()),
                threads: Mutex::new(Vec::new()),
            });
            let mut policy = CapabilityPolicy::for_role(ceiling);
            policy.explicit_mask = Some(mask);
            let handler = ForwardingHandler {
                close_after_reply: Arc::new(AtomicBool::new(false)),
                client_id: ClientId("authenticated-proposer".into()),
                limits: Limits::default(),
                sink,
                reply_timeout: REPLY_TIMEOUT,
                shared,
                policy,
                write_grant,
                schema: ProtocolSchemaRegistry::new(),
                role: AgentRole::Reviewer,
                authenticated_role: Some(crate::capability::SessionRole::Proposer),
                credentials: None,
                role_bound: true,
                reviewer_proposals_enabled: true,
            };
            let id = JsonValue::Number(415.0);
            assert_eq!(
                handler
                    .decode_request("document.apply_transaction", None, &id)
                    .unwrap_err()
                    .code
                    .code(),
                1003
            );
            // -32602 here means capability admission succeeded and the deliberately
            // absent proposal body reached schema validation, never the host.
            assert_eq!(
                handler
                    .decode_request("proposal.submit", None, &id)
                    .unwrap_err()
                    .code
                    .code(),
                proposal_code
            );
            assert!(inbox.try_recv().is_err());
        }
    }

    // traceability: F-026-UNW-01 - the host-owned Reviewer disable policy refuses before reducer forwarding.
    #[test]
    fn disabled_reviewer_proposals_are_denied_before_forwarding() {
        let (sink, inbox) = mpsc::sync_channel(1);
        let write_grant = Arc::new(AtomicBool::new(false));
        let handler = ForwardingHandler {
            close_after_reply: Arc::new(AtomicBool::new(false)),
            client_id: ClientId("policy-reviewer".into()),
            limits: Limits::default(),
            sink,
            reply_timeout: REPLY_TIMEOUT,
            shared: Arc::new(Shared::default()),
            policy: CapabilityPolicy::for_role(AgentRole::Reviewer),
            write_grant,
            schema: ProtocolSchemaRegistry::new(),
            role: AgentRole::Reviewer,
            authenticated_role: Some(crate::capability::SessionRole::Reviewer),
            credentials: None,
            role_bound: true,
            reviewer_proposals_enabled: false,
        };
        let id = JsonValue::Number(77.0);
        let hostile_override = JsonValue::Object(vec![(
            "reviewer_proposals_enabled".into(),
            JsonValue::Bool(true),
        )]);
        let response = JsonValue::parse(&handler.invoke(
            &id,
            "proposal.submit",
            Some(&hostile_override),
            false,
        ))
        .expect("generated JSON-RPC response");
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003)
        );
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some("REVIEWER_PROPOSALS_DISABLED")
        );
        assert!(matches!(inbox.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    // traceability: F-026-UNW-01 - the Reviewer-only switch does not widen to Proposer sessions.
    #[test]
    fn disabled_reviewer_proposals_preserve_proposer_admission() {
        use crate::capability::SessionRole;
        let denied =
            |method, role, auth, enabled| reviewer_proposal_disabled(method, role, auth, enabled);
        assert!(denied(
            "proposal.submit",
            AgentRole::Reviewer,
            Some(SessionRole::Reviewer),
            false
        ));
        assert!(denied("proposal.submit", AgentRole::Reviewer, None, false));
        assert!(!denied(
            "proposal.submit",
            AgentRole::Reviewer,
            Some(SessionRole::Proposer),
            false
        ));
        assert!(!denied(
            "proposal.submit",
            AgentRole::Editor,
            Some(SessionRole::Editor),
            false
        ));
        assert!(!denied(
            "proposal.submit",
            AgentRole::Reviewer,
            Some(SessionRole::Reviewer),
            true
        ));
        assert!(!denied("document.info", AgentRole::Reviewer, None, false));
    }

    // traceability: untraced - R1051-418 anonymous clients hold the Reviewer ceiling, so the disable policy covers them.
    #[test]
    fn disabled_reviewer_proposals_also_refuse_an_anonymous_client() {
        let (sink, inbox) = mpsc::sync_channel(1);
        let shared = Arc::new(Shared::default());
        let handler = ForwardingHandler {
            close_after_reply: Arc::new(AtomicBool::new(false)),
            client_id: ClientId("anonymous".into()),
            limits: Limits::default(),
            sink,
            reply_timeout: REPLY_TIMEOUT,
            write_grant: Arc::clone(&shared.write_grant),
            shared,
            policy: CapabilityPolicy::for_role(AgentRole::Reviewer),
            schema: ProtocolSchemaRegistry::new(),
            role: AgentRole::Reviewer,
            authenticated_role: None,
            credentials: None,
            role_bound: false,
            reviewer_proposals_enabled: false,
        };
        let id = JsonValue::Number(7.0);
        let reply = JsonValue::parse(&handler.invoke(&id, "proposal.submit", None, false)).unwrap();
        let message = reply
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(JsonValue::as_str);
        assert_eq!(message, Some("REVIEWER_PROPOSALS_DISABLED"), "{reply:?}");
        assert!(
            inbox.try_recv().is_err(),
            "a denied submit never reaches the host"
        );
    }

    // mutant: M416-error-body-is-result - wrap all editor bodies as success results instead of preserving error.
    // traceability: F-024-EVT-02 - brokerage error bodies become top-level JSON-RPC errors with the original request ID.
    #[test]
    fn changes_since_error_body_is_wrapped_as_jsonrpc_error() {
        let id = JsonValue::Number(80.0);
        let body = r#"{"error":{"code":-32602,"message":"future revision"}}"#;
        let wire = wrap(&id, body, false);
        let response = JsonValue::parse(&wire).expect("wrapped response is JSON");

        assert_eq!(
            response.get("jsonrpc").and_then(JsonValue::as_str),
            Some("2.0")
        );
        assert_eq!(response.get("id").and_then(JsonValue::as_u64), Some(80));
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32602)
        );
        assert!(response.get("result").is_none());
    }

    // mutant: M416-restricted-changes-since-policy - omit the operation policy check; the restricted request is then admitted.
    // traceability: F-024-EVT-02 - changes_since is rejected by the listener's effective capability mask before it can enter the app host.
    #[test]
    fn changes_since_requires_read_structure_before_host_dispatch() {
        let (sink, inbox) = mpsc::sync_channel(1);
        let write_grant = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            shutdown_requested: AtomicBool::new(false),
            shutdown_pending: AtomicBool::new(false),
            shutdown_admission: Mutex::new(()),
            agents_stopped: AtomicBool::new(false),
            a2a: Mutex::new(A2aFacade::default()),
            write_grant: Arc::clone(&write_grant),
            active: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            permission_admission: Mutex::new(()),
            agent_permissions: Mutex::new(HashMap::new()),
            registry: Mutex::new(HashMap::new()),
            threads: Mutex::new(Vec::new()),
        });
        let mut policy = CapabilityPolicy::for_role(AgentRole::Reviewer);
        policy.explicit_mask = Some(EditorCapability::READ_DOCUMENT);
        let handler = ForwardingHandler {
            close_after_reply: Arc::new(AtomicBool::new(false)),
            client_id: ClientId("restricted-reviewer".into()),
            limits: Limits::default(),
            sink,
            reply_timeout: REPLY_TIMEOUT,
            shared,
            policy,
            write_grant,
            schema: ProtocolSchemaRegistry::new(),
            role: AgentRole::Reviewer,
            authenticated_role: None,
            credentials: None,
            role_bound: true,
            reviewer_proposals_enabled: true,
        };
        let params = JsonValue::Object(vec![("since_revision".into(), JsonValue::Number(0.0))]);
        let error = handler
            .decode_request(
                "document.changes_since",
                Some(&params),
                &JsonValue::Number(1.0),
            )
            .expect_err("a reviewer without read_structure must be denied at ingress");

        assert_eq!(error.code.code(), 1003);
        assert!(
            inbox.try_recv().is_err(),
            "denied reads never reach the host"
        );
    }

    // traceability: F-025-EVT-01 - intent ingress enforces shape, bounds, policy masks and both role ceilings before host state.
    #[test]
    fn intent_ingress_checks_shape_and_exact_bounds() {
        let schema = ProtocolSchemaRegistry::new();
        let request = |count: usize, ttl: u32| {
            JsonValue::Object(vec![
                ("workspace_id".into(), JsonValue::String("ws".into())),
                (
                    "anchor_ids".into(),
                    JsonValue::Array(vec![JsonValue::String("a".into()); count]),
                ),
                ("ttl_ms".into(), JsonValue::Number(f64::from(ttl))),
            ])
        };
        for (count, ttl, valid) in [
            (0, 1, false),
            (1, 0, false),
            (1, 1, true),
            (255, 59_999, true),
            (256, 60_000, true),
            (257, 1, false),
            (1, 60_001, false),
        ] {
            assert_eq!(
                claim_request(&schema, Some(&request(count, ttl))).is_ok(),
                valid,
                "count={count}, ttl={ttl}"
            );
        }
        for raw in [
            "null",
            "[]",
            "{}",
            r#"{"workspace_id":"ws","anchor_ids":["a"]}"#,
            r#"{"workspace_id":"ws","ttl_ms":1}"#,
            r#"{"anchor_ids":["a"],"ttl_ms":1}"#,
            r#"{"workspace_id":"ws","anchor_ids":[1],"ttl_ms":1}"#,
            r#"{"workspace_id":"ws","anchor_ids":["a"],"ttl_ms":1,"extra":0}"#,
            r#"{"workspace_id":"","anchor_ids":["a"],"ttl_ms":1}"#,
            r#"{"workspace_id":"ws","anchor_ids":[""],"ttl_ms":1}"#,
            r#"{"workspace_id":"ws","anchor_ids":["a"],"ttl_ms":1.5}"#,
        ] {
            assert!(
                claim_request(&schema, Some(&JsonValue::parse(raw).unwrap())).is_err(),
                "{raw}"
            );
        }
        for (ceiling, bound, mask, allowed) in [
            (AgentRole::Editor, AgentRole::Editor, None, true),
            (AgentRole::Reviewer, AgentRole::Reviewer, None, true),
            (
                AgentRole::ReadOnly,
                AgentRole::ReadOnly,
                Some(EditorCapability::PROPOSE_TRANSACTION),
                false,
            ),
            (
                AgentRole::Editor,
                AgentRole::ReadOnly,
                Some(EditorCapability::PROPOSE_TRANSACTION),
                false,
            ),
            (
                AgentRole::ReadOnly,
                AgentRole::Editor,
                Some(EditorCapability::PROPOSE_TRANSACTION),
                false,
            ),
            (
                AgentRole::Reviewer,
                AgentRole::Reviewer,
                Some(EditorCapability::READ_DOCUMENT),
                false,
            ),
            (
                AgentRole::Reviewer,
                AgentRole::Reviewer,
                Some(EditorCapability::PROPOSE_TRANSACTION),
                true,
            ),
        ] {
            let (sink, _inbox) = mpsc::sync_channel(1);
            let write_grant = Arc::new(AtomicBool::new(false));
            let shared = Arc::new(Shared {
                stop: AtomicBool::new(false),
                shutdown_requested: AtomicBool::new(false),
                shutdown_pending: AtomicBool::new(false),
                shutdown_admission: Mutex::new(()),
                agents_stopped: AtomicBool::new(false),
                a2a: Mutex::new(A2aFacade::default()),
                write_grant: Arc::clone(&write_grant),
                active: AtomicUsize::new(0),
                in_flight: AtomicUsize::new(0),
                permission_admission: Mutex::new(()),
                agent_permissions: Mutex::new(HashMap::new()),
                registry: Mutex::new(HashMap::new()),
                threads: Mutex::new(Vec::new()),
            });
            let mut policy = CapabilityPolicy::for_role(ceiling);
            policy.explicit_mask = mask;
            let handler = ForwardingHandler {
                close_after_reply: Arc::new(AtomicBool::new(false)),
                client_id: ClientId("intent-test".into()),
                limits: Limits::default(),
                sink,
                reply_timeout: REPLY_TIMEOUT,
                shared,
                policy,
                write_grant,
                schema: ProtocolSchemaRegistry::new(),
                role: bound,
                authenticated_role: None,
                credentials: None,
                role_bound: true,
                reviewer_proposals_enabled: true,
            };
            let id = JsonValue::Number(1.0);
            assert_eq!(
                handler
                    .decode_request("document.claim_intent", Some(&request(1, 1)), &id)
                    .is_ok(),
                allowed,
                "ceiling={ceiling:?}, bound={bound:?}, mask={mask:?}"
            );
            assert!(
                !handler.write_grant.load(Ordering::SeqCst),
                "intent never grants writes"
            );
            let write = JsonValue::parse(r#"{"workspace_id":"ws","expected_revision":0,"operations":[{"op":"insert_text","text":"x","at":{"anchor_id":"a","affinity":"after"}}]}"#).unwrap();
            let denial = handler
                .decode_request("document.apply_transaction", Some(&write), &id)
                .unwrap_err();
            assert_eq!(
                denial.code.code(),
                1003,
                "valid write remains denied after intent"
            );
            if ceiling == AgentRole::Editor && bound == AgentRole::Editor && mask.is_none() {
                handler.write_grant.store(true, Ordering::SeqCst);
                assert!(
                    handler
                        .decode_request("document.apply_transaction", Some(&write), &id)
                        .is_ok(),
                    "positive control: the same write decodes once explicitly granted"
                );
            }
        }
        assert!(claim_request(&schema, None).is_err());
        for (field, max) in [("workspace_id", 256), ("anchor_ids", 128)] {
            for length in [max - 1, max, max + 1] {
                let mut value = request(1, 1);
                if let JsonValue::Object(fields) = &mut value {
                    let replacement = JsonValue::String("a".repeat(length));
                    let replacement = if field == "anchor_ids" {
                        JsonValue::Array(vec![replacement])
                    } else {
                        replacement
                    };
                    fields.iter_mut().find(|(key, _)| key == field).unwrap().1 = replacement;
                }
                assert_eq!(claim_request(&schema, Some(&value)).is_ok(), length <= max);
            }
        }
    }
}

#[cfg(test)]
mod brokerage_revision_tests {
    use super::{parse_brokerage_since_revision, MAX_SAFE_JSON_INTEGER};
    use crate::json::JsonValue;

    // mutant: M416-safe-json-integer-exclusive-bound - change <= to < and the exact safe limit is rejected.
    // traceability: F-024-EVT-02 - the largest exact JSON revision is admitted by IPC parsing.
    #[test]
    fn changes_since_parser_accepts_the_exact_safe_integer_limit() {
        let params = JsonValue::parse(r#"{"since_revision":9007199254740991}"#)
            .expect("exact safe integer is valid JSON");
        let revision = parse_brokerage_since_revision(Some(&params))
            .expect("the exact f64-safe integer limit is admitted");
        assert_eq!(revision.get(), MAX_SAFE_JSON_INTEGER);
    }

    // mutant: M416-first-unsafe-json-integer-accepted - remove the maximum check and 2^53 is admitted.
    // traceability: F-024-EVT-02 - the first unsafe JSON integer is refused by IPC parsing.
    #[test]
    fn changes_since_parser_rejects_the_first_unsafe_safe_integer_limit() {
        let params = JsonValue::parse(r#"{"since_revision":9007199254740992}"#)
            .expect("first unsafe integer is valid JSON");
        let error = parse_brokerage_since_revision(Some(&params))
            .expect_err("2^53 cannot be represented exactly in the wire number model");
        assert!(error.message.contains("safe JSON integer"), "{error:?}");
    }
}

#[cfg(test)]
mod surface_tests {
    use super::*;

    fn handler() -> ForwardingHandler {
        let (sink, _) = mpsc::sync_channel(1);
        ForwardingHandler {
            close_after_reply: Arc::new(AtomicBool::new(false)),
            client_id: ClientId("surface".into()),
            limits: Limits::default(),
            sink,
            reply_timeout: REPLY_TIMEOUT,
            shared: Arc::new(Shared::default()),
            policy: CapabilityPolicy::for_role(AgentRole::Editor),
            write_grant: Arc::new(AtomicBool::new(false)),
            schema: ProtocolSchemaRegistry::new(),
            role: AgentRole::Editor,
            authenticated_role: None,
            credentials: None,
            role_bound: true,
            reviewer_proposals_enabled: true,
        }
    }

    // mutant: M409-ignore-shutdown - return success without requesting host teardown.
    // traceability: F-017-STA-01 - shutdown is denied without a trusted writer and acknowledged before teardown.
    #[test]
    fn service_shutdown_requires_trust_and_requests_teardown_after_reply() {
        let mut h = handler();
        let id = JsonValue::Number(1.0);
        let denied = JsonValue::parse(&h.dispatch(&id, "shutdown", None)).unwrap();
        assert_eq!(
            denied
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003)
        );
        h.write_grant.store(true, Ordering::SeqCst);
        let (sink, inbox) = mpsc::sync_channel(1);
        h.sink = sink;
        let editor = thread::spawn(move || {
            let request = inbox
                .recv_timeout(Duration::from_secs(1))
                .expect("shutdown barrier reaches host");
            assert!(matches!(request.request, RpcRequest::ShutdownService));
            request
                .reply
                .send("{\"status\":\"shutdown\"}".into())
                .unwrap();
        });
        let reply = JsonValue::parse(&h.dispatch(&id, "shutdown", None)).unwrap();
        assert!(reply.get("result").is_some(), "{reply:?}");
        assert!(
            !h.write_grant.load(Ordering::SeqCst),
            "shutdown revokes writes before its acknowledgement"
        );
        editor.join().unwrap();
        let later = JsonValue::parse(&h.dispatch(&id, "ping", None)).unwrap();
        assert!(
            later.get("error").is_some(),
            "requests after shutdown must refuse"
        );
    }

    // mutant: AUD-SHUTDOWN1-ignore-revoked - shutdown arm forwards after Global Stop Agents.
    // traceability: untraced - AUD-SHUTDOWN1-01 audit row; manifest is outside this slice's Touches.
    #[test]
    fn shutdown_after_credential_revoke_is_denied_and_forwards_nothing() {
        let mut h = handler();
        h.write_grant.store(true, Ordering::SeqCst);
        let (sink, inbox) = mpsc::sync_channel(1);
        h.sink = sink;
        h.shared.agents_stopped.store(true, Ordering::SeqCst);
        let reply =
            JsonValue::parse(&h.dispatch(&JsonValue::Number(1.0), "shutdown", None)).unwrap();
        assert_eq!(
            reply
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003),
            "{reply:?}"
        );
        assert!(inbox.try_recv().is_err(), "nothing may be forwarded");
        assert!(!h.shared.shutdown_pending.load(Ordering::SeqCst));
        assert!(!h.close_after_reply.load(Ordering::SeqCst));
    }

    // mutant: AUD-SHUTDOWN1-teardown-on-refusal - set close_after_reply after a busy refusal.
    // traceability: untraced - AUD-SHUTDOWN1-02 audit row; manifest is outside this slice's Touches.
    #[test]
    fn busy_shutdown_refusal_sets_no_teardown_flag() {
        let mut h = handler();
        h.write_grant.store(true, Ordering::SeqCst);
        let (sink, _inbox) = mpsc::sync_channel(1);
        // Fill the one-slot inbox so the shutdown barrier is refused as busy.
        let (reply, _answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId("filler".into()),
            request_id: "0".into(),
            request: RpcRequest::ShutdownService,
            reply,
        })
        .unwrap();
        h.sink = sink;
        let reply =
            JsonValue::parse(&h.dispatch(&JsonValue::Number(1.0), "shutdown", None)).unwrap();
        assert!(reply.get("error").is_some(), "{reply:?}");
        assert!(
            !h.close_after_reply.load(Ordering::SeqCst),
            "a refused shutdown must not tear the connection down"
        );
        assert!(
            !h.shared.shutdown_pending.load(Ordering::SeqCst),
            "a refused shutdown must not leave shutdown_pending set"
        );
    }

    // mutant: M409-surface-schema-bypass - admit extra keys or omit read capability enforcement.
    // traceability: F-017-UNW-01 - new reads validate schemas and respect restricted capabilities before host dispatch.
    #[test]
    fn remaining_surface_rejects_bad_shapes_and_restricted_capabilities() {
        use crate::capability::EditorCapability;
        let mut h = handler();
        for params in [
            r#"{"start":0,"end":65537}"#,
            r#"{"start":2,"end":1}"#,
            r#"{"start":0.5,"end":1}"#,
            r#"{"start":0,"end":1,"extra":true}"#,
            r#"{"start":0,"end":1,"start":0}"#,
            r#"{"start":0,"end":1,"expected_revision":9007199254740992}"#,
            r#"{"start":0,"end":1,"workspace_id":null}"#,
        ] {
            let value = JsonValue::parse(params).unwrap();
            assert!(
                h.decode_request("document.get_range", Some(&value), &JsonValue::Number(1.0))
                    .is_err(),
                "{params}"
            );
        }
        h.policy.explicit_mask = Some(EditorCapability::READ_GIT_STATE);
        let params = JsonValue::parse(r#"{"start":0,"end":1}"#).unwrap();
        assert_eq!(
            h.decode_request("document.get_range", Some(&params), &JsonValue::Number(1.0))
                .unwrap_err()
                .code
                .code(),
            1003
        );
        assert_eq!(
            h.decode_request("document.validate", None, &JsonValue::Number(1.0))
                .unwrap_err()
                .code
                .code(),
            1003
        );
    }

    // mutant: M409-selection-capability-bypass - authorize selection with read_document alone.
    // traceability: F-017-UNW-01 - a read_document-only mask cannot observe selection resources.
    #[test]
    fn selection_resource_requires_read_selection_capability() {
        use crate::capability::EditorCapability;
        let mut h = handler();
        h.policy.explicit_mask = Some(EditorCapability::READ_DOCUMENT);
        assert_eq!(
            h.decode_request("document.selection", None, &JsonValue::Number(1.0))
                .unwrap_err()
                .code
                .code(),
            1003
        );
        h.policy.explicit_mask = Some(EditorCapability::READ_SELECTION);
        assert!(h
            .decode_request("document.selection", None, &JsonValue::Number(1.0))
            .is_ok());
    }

    // mutant: M409-drop-range-route - omit bounded range from the socket whitelist.
    // traceability: F-017-EVT-01 - remaining documented reads/navigation reach the shipping ingress.
    #[test]
    fn remaining_surface_routes_are_admitted_by_the_socket() {
        let h = handler();
        for (method, params) in [
            ("document.get_range", r#"{"start":0,"end":1}"#),
            ("document.validate", "{}"),
            ("editor.focus_block", r#"{"block_id":"blk_head_0"}"#),
            ("editor.jump_to_heading", r#"{"heading":"One"}"#),
        ] {
            let params = JsonValue::parse(params).unwrap();
            assert!(
                h.decode_request(method, Some(&params), &JsonValue::Number(1.0))
                    .is_ok(),
                "{method}"
            );
        }
    }

    // mutant: M409-drop-resource-discovery - return method not found for discovery.
    // traceability: F-017-EVT-01 - MCP advertises only named resources/prompts and refuses unknown templates.
    #[test]
    fn resources_and_prompts_are_discoverable_but_unknown_names_refuse() {
        let mut h = handler();
        for (method, key, expected) in [
            ("resources/list", "resources", 7),
            ("prompts/list", "prompts", 6),
        ] {
            let value =
                JsonValue::parse(&h.dispatch(&JsonValue::Number(1.0), method, None)).unwrap();
            assert_eq!(
                value
                    .get("result")
                    .and_then(|r| r.get(key))
                    .and_then(JsonValue::as_array)
                    .map(<[_]>::len),
                Some(expected)
            );
        }
        let params = JsonValue::parse(r#"{"name":"not_a_template"}"#).unwrap();
        let value =
            JsonValue::parse(&h.dispatch(&JsonValue::Number(1.0), "prompts/get", Some(&params)))
                .unwrap();
        assert!(value.get("error").is_some());
    }
}

fn surface_keys(params: &JsonValue, keys: &[&str]) -> Result<(), ProtocolError> {
    only_keys(params, keys, 0, "surface arguments")?;
    let pairs = params.as_object().expect("validated object");
    if pairs
        .iter()
        .enumerate()
        .any(|(i, (key, _))| pairs[..i].iter().any(|(prior, _)| prior == key))
    {
        return Err(ProtocolError::invalid_params("duplicate surface argument"));
    }
    Ok(())
}

fn permission_profile_for_role(role: &str) -> Option<AgentPermissionProfile> {
    match role {
        "admin" => Some(AgentPermissionProfile::admin()),
        "editor" => Some(AgentPermissionProfile::editor()),
        "reviewer" => Some(AgentPermissionProfile::reviewer()),
        "proposer" => Some(AgentPermissionProfile::proposer()),
        "observer" | "readonly" => Some(AgentPermissionProfile::observer()),
        _ => None,
    }
}

fn parse_agent_policy_params(
    params: Option<&JsonValue>,
) -> Result<(ClientId, AgentPermissionProfile), ProtocolError> {
    let params =
        params.ok_or_else(|| ProtocolError::invalid_params("missing agent policy parameters"))?;
    surface_keys(params, &["agent_id", "role"])?;
    let fields = params
        .as_object()
        .expect("surface_keys validates the object");
    if fields.len() != 2 {
        return Err(ProtocolError::invalid_params(
            "agent policy requires agent_id and role",
        ));
    }
    let agent_id = params
        .get("agent_id")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .ok_or_else(|| {
            ProtocolError::invalid_params("agent_id must be a non-empty bounded string")
        })?;
    let role = params
        .get("role")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ProtocolError::invalid_params("role must be a string"))?;
    let profile = permission_profile_for_role(role).ok_or_else(|| {
        ProtocolError::invalid_params("role is not a built-in permission profile")
    })?;
    Ok((ClientId(agent_id.to_owned()), profile))
}

fn profile_allows_method(profile: &AgentPermissionProfile, method: &str) -> bool {
    match method {
        "document.apply_transaction" | "document_apply_transaction" => {
            !profile.propose_only && profile.mutate_document != ScopeRule::Deny
        }
        "proposal.submit"
        | "document.claim_intent"
        | "document_propose_transaction"
        | "document.propose_transaction" => {
            profile.propose_transaction && profile.read_document != ScopeRule::Deny
        }
        "git.status" | "git_status" => profile.read_git,
        "editor.focus_block"
        | "editor_focus_block"
        | "editor.jump_to_heading"
        | "editor_jump_to_heading" => profile.navigate_human_ui,
        _ => profile.read_document != ScopeRule::Deny,
    }
}

fn is_surface_method(method: &str) -> bool {
    matches!(
        method,
        "document.get_range"
            | "document_get_range"
            | "document.validate"
            | "document_validate"
            | "editor.focus_block"
            | "editor_focus_block"
            | "editor.jump_to_heading"
            | "editor_jump_to_heading"
            | "document.source"
            | "document.selection"
    )
}

fn surface_request(
    method: &str,
    params: Option<&JsonValue>,
    schema: &ProtocolSchemaRegistry,
) -> Result<RpcRequest, ProtocolError> {
    use editxr_core::command::ServiceRead;
    let empty = JsonValue::Object(Vec::new());
    let params = params.unwrap_or(&empty);
    let extra = match method {
        "document.get_range" | "document_get_range" => &["start", "end"][..],
        "editor.focus_block" | "editor_focus_block" => &["block_id"][..],
        "editor.jump_to_heading" | "editor_jump_to_heading" => &["heading"][..],
        _ => &[][..],
    };
    let mut keys = vec!["workspace_id", "expected_revision"];
    keys.extend(extra);
    surface_keys(params, &keys)?;
    let workspace_id = params
        .get("workspace_id")
        .map(|v| {
            let ws = v
                .as_str()
                .ok_or_else(|| ProtocolError::invalid_params("workspace_id must be a string"))?;
            schema.validate_workspace_id(ws)?;
            Ok(ws.to_owned())
        })
        .transpose()?;
    let number = |key| {
        params
            .get(key)
            .and_then(JsonValue::as_u64)
            .filter(|v| *v <= MAX_SAFE_JSON_INTEGER)
            .ok_or_else(|| {
                ProtocolError::invalid_params("expected a non-negative safe JSON integer")
            })
    };
    let expected_revision = params
        .get("expected_revision")
        .map(|_| number("expected_revision").map(BufferRevision::from_u64))
        .transpose()?;
    let text = |key| {
        params
            .get(key)
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| {
                ProtocolError::invalid_params("expected a nonempty string of at most 128 bytes")
            })
    };
    let operation = match method {
        "document.get_range" | "document_get_range" => {
            let start = usize::try_from(number("start")?)
                .map_err(|_| ProtocolError::invalid_params("start overflow"))?;
            let end = usize::try_from(number("end")?)
                .map_err(|_| ProtocolError::invalid_params("end overflow"))?;
            if start > end || end - start > 65536 {
                return Err(ProtocolError::invalid_params(
                    "range exceeds 65536-byte limit",
                ));
            }
            ServiceRead::Range { start, end }
        }
        "document.validate" | "document_validate" => ServiceRead::Validate,
        "document.source" => ServiceRead::Source,
        "document.selection" => ServiceRead::Selection,
        "git.status" => ServiceRead::GitSnapshot,
        "editor.focus_block" | "editor_focus_block" => {
            let block = text("block_id")?;
            schema.validate_block_id(block)?;
            ServiceRead::FocusBlock(block.into())
        }
        _ => ServiceRead::JumpHeading(text("heading")?.into()),
    };
    Ok(RpcRequest::ServiceRead {
        operation,
        workspace_id,
        expected_revision,
    })
}

const SURFACE_PROMPTS: [&str; 6] = [
    "review_current_section",
    "propose_rewrite",
    "validate_spec_requirements",
    "summarize_document",
    "identify_open_decisions",
    "generate_acceptance_tests",
];

fn surface_prompts() -> JsonValue {
    JsonValue::Object(vec![(
        "prompts".into(),
        JsonValue::Array(
            SURFACE_PROMPTS
                .into_iter()
                .map(|name| {
                    JsonValue::Object(vec![
                        ("name".into(), JsonValue::String(name.into())),
                        (
                            "description".into(),
                            JsonValue::String(format!("Non-applied workflow: {name}")),
                        ),
                    ])
                })
                .collect(),
        ),
    )])
}

fn surface_prompt(id: &JsonValue, params: Option<&JsonValue>) -> String {
    let result = (|| {
        let params =
            params.ok_or_else(|| ProtocolError::invalid_params("missing prompt params"))?;
        surface_keys(params, &["name"])?;
        let name = params
            .get("name")
            .and_then(JsonValue::as_str)
            .filter(|name| SURFACE_PROMPTS.contains(name))
            .ok_or_else(|| ProtocolError::invalid_params("unknown prompt template"))?;
        let value = JsonValue::Object(vec![(
            "messages".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("role".into(), JsonValue::String("user".into())),
                (
                    "content".into(),
                    JsonValue::Object(vec![
                        ("type".into(), JsonValue::String("text".into())),
                        (
                            "text".into(),
                            JsonValue::String(format!(
                                "Execute workflow for {name}; propose edits without applying them."
                            )),
                        ),
                    ]),
                ),
            ])]),
        )]);
        Ok(jsonrpc_success(Some(id), &value))
    })();
    result.unwrap_or_else(|error| jsonrpc_error(Some(id), &error))
}

fn surface_resources() -> JsonValue {
    let registry = JsonValue::parse(include_str!("../protocol/mcp-resources.json"))
        .expect("committed resources");
    let resources = registry
        .get("resources")
        .and_then(JsonValue::as_array)
        .expect("resource list")
        .iter()
        .map(|uri| {
            JsonValue::Object(vec![
                ("uri".into(), uri.clone()),
                ("name".into(), uri.clone()),
                (
                    "mimeType".into(),
                    JsonValue::String("application/json".into()),
                ),
            ])
        })
        .collect();
    JsonValue::Object(vec![("resources".into(), JsonValue::Array(resources))])
}

#[cfg(test)]
mod load_safe_read_deadline_tests {
    use super::*;

    // traceability: untraced - FLAKE-SWEEP3 preserves R7's frame/idle distinction without scheduler latency bounds (EX-253).
    // mutant: use the idle timeout for a partial frame, or reset its start on each byte.
    #[test]
    fn partial_frames_expire_independently_of_idle_and_trickles() {
        let timeouts = Timeouts {
            reply: Duration::from_secs(30),
            idle: Duration::from_secs(30),
            frame: Duration::from_millis(50),
        };
        let arrived = Instant::now();
        let old = arrived
            .checked_sub(Duration::from_secs(1))
            .expect("fixture instant has one second of history");
        assert_eq!(read_wait(timeouts, None), Some(timeouts.idle));
        assert_eq!(read_wait(timeouts, Some(old)), None);
        assert_eq!(next_partial_since(Some(old), false, 1, arrived), Some(old));
        assert_eq!(
            next_partial_since(Some(old), true, 1, arrived),
            Some(arrived)
        );
        assert_eq!(next_partial_since(Some(old), false, 0, arrived), None);
    }
}

#[cfg(test)]
mod revoked_proposer_unit_tests {
    use super::*;
    use std::fs::{self, DirBuilder};
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;

    fn unit_tokens(tag: &str) -> (PathBuf, SessionTokens) {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = crate::test_tmp::temp_dir();
        let root = if base
            .join("exrpu-xx-999999-99/editxr/999999.sock")
            .as_os_str()
            .len()
            < 96
        {
            base
        } else {
            PathBuf::from("/tmp")
        };
        let dir = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let candidate = root.join(format!("exrpu-{tag}-{}-{id}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create unit scratch dir: {error}"),
            }
        };
        let bound = BoundSocket::bind_xdg(&dir, 4416).expect("bind unit socket");
        let tokens = SessionTokens::create(bound.path()).expect("create unit tokens");
        drop(bound);
        (dir, tokens)
    }

    fn make_handler(
        role: AgentRole,
        authenticated_role: crate::capability::SessionRole,
        shared: Arc<Shared>,
        credentials: Option<Arc<Credentials>>,
        reviewer_proposals_enabled: bool,
    ) -> (ForwardingHandler, mpsc::Receiver<IpcRequest>) {
        let (sink, inbox) = mpsc::sync_channel(1);
        let handler = ForwardingHandler {
            close_after_reply: Arc::new(AtomicBool::new(false)),
            client_id: ClientId("unit-revoked-exemption".into()),
            limits: Limits::default(),
            sink,
            reply_timeout: REPLY_TIMEOUT,
            write_grant: Arc::clone(&shared.write_grant),
            shared,
            policy: CapabilityPolicy::for_role(AgentRole::Editor),
            schema: ProtocolSchemaRegistry::new(),
            role,
            authenticated_role: Some(authenticated_role),
            credentials,
            role_bound: true,
            reviewer_proposals_enabled,
        };
        (handler, inbox)
    }

    // mutant: revoke the grant or credentials before a full inbox rejects shutdown.
    // traceability: untraced - AUD-SHUTDOWN1-02 preserves authorization after busy refusal (EX-253).
    #[test]
    fn busy_shutdown_preserves_credentials_and_allows_retry_after_drain() {
        let (dir, tokens) = unit_tokens("shutdown-busy");
        let shared = Arc::new(Shared::default());
        shared.write_grant.store(true, Ordering::SeqCst);
        let (mut handler, inbox) = make_handler(
            AgentRole::Editor,
            crate::capability::SessionRole::Editor,
            Arc::clone(&shared),
            Some(Arc::clone(&tokens.credentials)),
            false,
        );
        let (reply, _answer) = mpsc::sync_channel(1);
        handler
            .sink
            .try_send(IpcRequest {
                client_id: ClientId("filler".into()),
                request_id: "0".into(),
                request: RpcRequest::ShutdownService,
                reply,
            })
            .unwrap();

        let id = JsonValue::Number(1.0);
        let busy = JsonValue::parse(&handler.dispatch(&id, "shutdown", None)).unwrap();
        assert_eq!(
            busy.get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some("editor busy")
        );
        assert!(shared.write_grant.load(Ordering::SeqCst), "grant survives");
        assert!(!shared.agents_stopped.load(Ordering::SeqCst));
        assert!(!tokens.credentials.is_revoked());
        assert!(!shared.shutdown_pending.load(Ordering::SeqCst));
        assert!(!handler.close_after_reply.load(Ordering::SeqCst));

        inbox.try_recv().expect("drain the full inbox");
        let editor_shared = Arc::clone(&shared);
        let editor = thread::spawn(move || {
            let request = inbox
                .recv_timeout(Duration::from_secs(30))
                .expect("retry reaches the editor");
            assert!(matches!(request.request, RpcRequest::ShutdownService));
            assert!(
                !editor_shared.write_grant.load(Ordering::SeqCst),
                "write grant must be revoked before the shutdown is queued"
            );
            request
                .reply
                .send("{\"status\":\"shutdown\"}".into())
                .unwrap();
        });
        let response = JsonValue::parse(&handler.dispatch(&id, "shutdown", None)).unwrap();
        editor.join().unwrap();
        assert!(response.get("result").is_some(), "{response:?}");
        assert!(handler.close_after_reply.load(Ordering::SeqCst));
        assert!(shared.agents_stopped.load(Ordering::SeqCst));
        assert!(tokens.credentials.is_revoked());

        drop(handler);
        drop(tokens);
        fs::remove_dir_all(&dir).expect("remove test directory");
    }

    // mutant: restore the write grant after a concurrent Global Stop has revoked it.
    // traceability: untraced - AUD-SHUTDOWN1-02 preserves a concurrent Global Stop (EX-253).
    #[test]
    fn busy_shutdown_racing_global_stop_does_not_restore_writes() {
        let shared = Arc::new(Shared::default());
        shared.write_grant.store(true, Ordering::SeqCst);
        let (mut handler, _inbox) = make_handler(
            AgentRole::Editor,
            crate::capability::SessionRole::Editor,
            Arc::clone(&shared),
            None,
            false,
        );
        let (reply, _answer) = mpsc::sync_channel(1);
        handler
            .sink
            .try_send(IpcRequest {
                client_id: ClientId("filler".into()),
                request_id: "0".into(),
                request: RpcRequest::ShutdownService,
                reply,
            })
            .unwrap();
        let handle = IpcHandle {
            bound: None,
            shared: Arc::clone(&shared),
            acceptor: None,
            tokens: None,
        };
        let start = Arc::new(std::sync::Barrier::new(3));
        let shutdown_start = Arc::clone(&start);
        let shutdown = thread::spawn(move || {
            shutdown_start.wait();
            handler.dispatch(&JsonValue::Number(1.0), "shutdown", None)
        });
        let stop_start = Arc::clone(&start);
        let stop_shared = Arc::clone(&shared);
        let stop = thread::spawn(move || {
            stop_start.wait();
            handle.revoke_credentials();
            stop_shared.write_grant.store(false, Ordering::SeqCst);
        });
        start.wait();
        let response = JsonValue::parse(&shutdown.join().unwrap()).unwrap();
        stop.join().unwrap();

        assert!(response.get("error").is_some(), "{response:?}");
        assert!(shared.agents_stopped.load(Ordering::SeqCst));
        assert!(!shared.write_grant.load(Ordering::SeqCst));
        assert!(!shared.shutdown_pending.load(Ordering::SeqCst));
    }

    // traceability: untraced - R1206-415-RPC-01 either shared.agents_stopped or credentials.is_revoked() alone ends open Proposer and Editor proposal exemptions when reviewer_proposals_enabled is false.
    // mutant: crates/editxr-ipc/src/listener.rs::ForwardingHandler::credentials_revoked (M1a check only credentials.is_revoked() without agents_stopped; M1b check only agents_stopped without credentials.is_revoked()).
    #[test]
    fn rpc_01_unit_either_agents_stopped_or_revoked_credentials_cuts_off_open_proposer_and_editor()
    {
        use crate::capability::SessionRole;

        let (dir_a, tokens_a) = unit_tokens("stop-only");
        let shared_stopped = Arc::new(Shared::default());
        shared_stopped.agents_stopped.store(true, Ordering::SeqCst);
        assert!(
            !tokens_a.credentials.is_revoked(),
            "precondition: credentials unrevoked"
        );
        for (role, auth) in [
            (AgentRole::Reviewer, SessionRole::Proposer),
            (AgentRole::Editor, SessionRole::Editor),
        ] {
            let (handler, inbox) = make_handler(
                role,
                auth,
                Arc::clone(&shared_stopped),
                Some(Arc::clone(&tokens_a.credentials)),
                false,
            );
            let reply = JsonValue::parse(&handler.invoke(
                &JsonValue::Number(1.0),
                "proposal.submit",
                None,
                false,
            ))
            .expect("json-rpc reply");
            assert_eq!(
                reply
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(JsonValue::as_str),
                Some("REVIEWER_PROPOSALS_DISABLED"),
                "agents_stopped alone must refuse {auth:?}: {reply:?}"
            );
            assert!(inbox.try_recv().is_err());
        }
        drop(tokens_a);
        let _ = fs::remove_dir_all(&dir_a);

        let (dir_b, tokens_b) = unit_tokens("cred-only");
        let shared_running = Arc::new(Shared::default());
        tokens_b.credentials.revoke();
        assert!(
            !shared_running.agents_stopped.load(Ordering::SeqCst),
            "precondition: agents_stopped false"
        );
        for (role, auth) in [
            (AgentRole::Reviewer, SessionRole::Proposer),
            (AgentRole::Editor, SessionRole::Editor),
        ] {
            let (handler, inbox) = make_handler(
                role,
                auth,
                Arc::clone(&shared_running),
                Some(Arc::clone(&tokens_b.credentials)),
                false,
            );
            let reply = JsonValue::parse(&handler.invoke(
                &JsonValue::Number(2.0),
                "proposal.submit",
                None,
                false,
            ))
            .expect("json-rpc reply");
            assert_eq!(
                reply
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(JsonValue::as_str),
                Some("REVIEWER_PROPOSALS_DISABLED"),
                "credentials.is_revoked() alone must refuse {auth:?}: {reply:?}"
            );
            assert!(inbox.try_recv().is_err());
        }
        drop(tokens_b);
        let _ = fs::remove_dir_all(&dir_b);
    }
}
