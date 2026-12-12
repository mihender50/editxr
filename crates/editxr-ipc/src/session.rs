//! Concurrent multi-client session manager for Local JSON-RPC IPC (spec §19.3, F-018).

use std::sync::{Arc, Mutex, PoisonError, RwLock};

use editxr_document::ClientId;

use crate::capability::CapabilityPolicy;
use crate::frame;
use crate::json::JsonValue;
use crate::limits::Limits;
use crate::protocol::{jsonrpc_error, jsonrpc_success, ProtocolError};
use crate::server::McpServer;
use crate::service::EditorControlService;
use crate::transport::{LocalTransport, McpHandler, McpTransport, TransportError};

/// Error when establishing or handling a client session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// Connection rejected because maximum concurrent connections limit was reached.
    ConnectionLimitExceeded {
        /// Current connection count.
        current: usize,
        /// Maximum allowed.
        max: usize,
    },
    /// Underlying transport framing error.
    Transport(TransportError),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectionLimitExceeded { current, max } => {
                write!(
                    f,
                    "max concurrent connections limit reached: {current} >= {max}"
                )
            }
            Self::Transport(e) => write!(f, "transport error: {e}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<TransportError> for SessionError {
    fn from(e: TransportError) -> Self {
        Self::Transport(e)
    }
}

/// Shared state for concurrent sessions.
pub struct ConcurrentSessionManager<S: EditorControlService> {
    service: Arc<RwLock<S>>,
    limits: Limits,
    policy: CapabilityPolicy,
    // Both counters hold one integer each, so a writer that panics while
    // holding the guard cannot leave a half-updated value; recovering a
    // poisoned guard with `into_inner` is sound for them (editxr #255).
    next_client_idx: Mutex<u64>,
    active_connections: Arc<Mutex<usize>>,
}

impl<S: EditorControlService> ConcurrentSessionManager<S> {
    /// Creates a new concurrent session manager over a shared service.
    pub fn new(service: S, limits: Limits, policy: CapabilityPolicy) -> Self {
        Self {
            service: Arc::new(RwLock::new(service)),
            limits,
            policy,
            next_client_idx: Mutex::new(1),
            active_connections: Arc::new(Mutex::new(0)),
        }
    }

    /// Number of currently active connected clients.
    pub fn active_connection_count(&self) -> usize {
        *self
            .active_connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Shared reference to the service rwlock.
    pub fn service_lock(&self) -> &Arc<RwLock<S>> {
        &self.service
    }

    /// Establishes a new client session.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::ConnectionLimitExceeded`] if the active connection count
    /// equals or exceeds [`Limits::max_concurrent_connections`].
    pub fn connect_client(&self) -> Result<ClientSession<S>, SessionError> {
        let mut active = self
            .active_connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *active >= self.limits.max_connections {
            return Err(SessionError::ConnectionLimitExceeded {
                current: *active,
                max: self.limits.max_connections,
            });
        }
        *active += 1;

        let mut next_idx = self
            .next_client_idx
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let idx = *next_idx;
        *next_idx += 1;
        let client_id = ClientId(format!("client_{idx}"));

        let handler = SessionHandler {
            service: Arc::clone(&self.service),
            policy: self.policy.clone(),
            limits: self.limits,
            client_numeric_id: idx,
        };

        let mut transport = LocalTransport::new(self.limits);
        transport.start(handler).map_err(SessionError::Transport)?;

        Ok(ClientSession {
            client_id,
            transport,
            active_tracker: Arc::clone(&self.active_connections),
        })
    }
}

/// Handler responding to client JSON-RPC requests via read or write lock.
struct SessionHandler<S: EditorControlService> {
    service: Arc<RwLock<S>>,
    policy: CapabilityPolicy,
    limits: Limits,
    client_numeric_id: u64,
}

impl<S: EditorControlService> SessionHandler<S> {
    fn is_mutation_op(method: &str) -> bool {
        matches!(
            method,
            "document.apply_transaction"
                | "document_apply_transaction"
                | "editor_focus_block"
                | "editor.focus_block"
                | "editor_jump_to_heading"
                | "editor.jump_to_heading"
        )
    }

    fn dispatch_read_only(
        service: &S,
        id: Option<&JsonValue>,
        method: &str,
        params: Option<&JsonValue>,
    ) -> String {
        match method {
            "editor.info" | "editor_info" => match service.editor_info() {
                Ok(info) => {
                    let val = JsonValue::Object(vec![
                        (
                            "editor_version".into(),
                            JsonValue::String(info.editor_version),
                        ),
                        (
                            "active_file".into(),
                            match info.active_file {
                                Some(f) => JsonValue::String(f),
                                None => JsonValue::Null,
                            },
                        ),
                        ("workspace_id".into(), JsonValue::String(info.workspace_id)),
                        ("revision".into(), JsonValue::Number(info.revision as f64)),
                        ("is_dirty".into(), JsonValue::Bool(info.is_dirty)),
                        (
                            "capabilities".into(),
                            JsonValue::Array(
                                info.capabilities
                                    .into_iter()
                                    .map(JsonValue::String)
                                    .collect(),
                            ),
                        ),
                    ]);
                    jsonrpc_success(id, &val)
                }
                Err(err) => jsonrpc_error(id, &err),
            },
            "document.get_outline" | "document.outline" | "document_outline" => {
                match service.document_outline() {
                    Ok(out) => {
                        let headings_json = out
                            .headings
                            .into_iter()
                            .map(|h| {
                                JsonValue::Object(vec![
                                    ("block_id".into(), JsonValue::String(h.block_id)),
                                    ("level".into(), JsonValue::Number(h.level as f64)),
                                    ("title".into(), JsonValue::String(h.title)),
                                    ("line".into(), JsonValue::Number(h.line as f64)),
                                ])
                            })
                            .collect();
                        let val = JsonValue::Object(vec![
                            ("workspace_id".into(), JsonValue::String(out.workspace_id)),
                            ("revision".into(), JsonValue::Number(out.revision as f64)),
                            ("headings".into(), JsonValue::Array(headings_json)),
                        ]);
                        jsonrpc_success(id, &val)
                    }
                    Err(err) => jsonrpc_error(id, &err),
                }
            }
            "document.get_block" | "document_get_block" => {
                let block_id = match params
                    .and_then(|p| p.get("block_id"))
                    .and_then(JsonValue::as_str)
                {
                    Some(b) => b,
                    None => {
                        return jsonrpc_error(
                            id,
                            &ProtocolError::invalid_params("missing 'block_id'"),
                        );
                    }
                };
                match service.document_get_block(block_id) {
                    Ok(blk) => {
                        let val = JsonValue::Object(vec![
                            ("workspace_id".into(), JsonValue::String(blk.workspace_id)),
                            ("revision".into(), JsonValue::Number(blk.revision as f64)),
                            ("block_id".into(), JsonValue::String(blk.block_id)),
                            ("kind".into(), JsonValue::String(blk.kind)),
                            ("content".into(), JsonValue::String(blk.content)),
                        ]);
                        jsonrpc_success(id, &val)
                    }
                    Err(err) => jsonrpc_error(id, &err),
                }
            }
            "git.status" | "git_status" => match service.git_status() {
                Ok(g) => {
                    let val = JsonValue::Object(vec![
                        (
                            "branch".into(),
                            match g.branch {
                                Some(b) => JsonValue::String(b),
                                None => JsonValue::Null,
                            },
                        ),
                        (
                            "head_sha".into(),
                            match g.head_sha {
                                Some(s) => JsonValue::String(s),
                                None => JsonValue::Null,
                            },
                        ),
                        ("is_detached".into(), JsonValue::Bool(g.is_detached)),
                        ("is_rebasing".into(), JsonValue::Bool(g.is_rebasing)),
                        ("upstream".into(), JsonValue::String(g.upstream)),
                        ("file_status".into(), JsonValue::String(g.file_status)),
                    ]);
                    jsonrpc_success(id, &val)
                }
                Err(err) => jsonrpc_error(id, &err),
            },
            "document.validate" | "document_validate" => match service.document_validate() {
                Ok(v) => {
                    let val = JsonValue::Object(vec![
                        ("is_valid".into(), JsonValue::Bool(v.is_valid)),
                        ("diagnostics".into(), JsonValue::Array(Vec::new())),
                        ("revision".into(), JsonValue::Number(v.revision as f64)),
                    ]);
                    jsonrpc_success(id, &val)
                }
                Err(err) => jsonrpc_error(id, &err),
            },
            _ => jsonrpc_error(id, &ProtocolError::method_not_found(method)),
        }
    }

    fn dispatch_request(&self, parsed: &JsonValue) -> Option<String> {
        let method = match parsed.get("method").and_then(JsonValue::as_str) {
            Some(m) => m,
            None => {
                let id = parsed.get("id");
                return Some(jsonrpc_error(
                    id,
                    &ProtocolError::invalid_request("missing or non-string 'method'"),
                ));
            }
        };

        let id = parsed.get("id");
        let params = parsed.get("params");

        // Match McpServer's silent handling for these control notifications.
        // Other id-less methods and every id-bearing request keep their current path.
        if id.is_none()
            && matches!(
                method,
                "notifications/initialized" | "initialized" | "notifications/cancelled"
            )
        {
            return None;
        }

        // Validate capability before lock acquisition
        if let Err(err) = self.policy.check_operation(method) {
            return Some(jsonrpc_error(id, &err));
        }

        // F-018-STA-01: Read-only requests execute concurrently under read lock
        if !Self::is_mutation_op(method) {
            // Poison recovery via `into_inner` (editxr #255). The service lock guards a
            // document whose rope is edited before its revision is bumped
            // (editxr-document lib.rs:2597-2611), so a panic between those two steps would
            // leave a half-applied rope that the next guard holder builds on. No panic site
            // exists in that window today (operations are validated before the first rope
            // edit). If one appears, the follow-up is a recovery path that re-validates or
            // rebuilds the service after poison, not a return to `unwrap`.
            let guard = self.service.read().unwrap_or_else(PoisonError::into_inner);
            return Some(Self::dispatch_read_only(&*guard, id, method, params));
        }

        // Mutations acquire write lock to preserve single-writer invariant (F-018-UBI-01)
        // Poison recovery via `into_inner` (editxr #255). The service lock guards a
        // document whose rope is edited before its revision is bumped
        // (editxr-document lib.rs:2597-2611), so a panic between those two steps would
        // leave a half-applied rope that the next guard holder builds on. No panic site
        // exists in that window today (operations are validated before the first rope
        // edit). If one appears, the follow-up is a recovery path that re-validates or
        // rebuilds the service after poison, not a return to `unwrap`.
        let mut guard = self.service.write().unwrap_or_else(PoisonError::into_inner);
        let mut server = McpServer::with_policy(&mut *guard, self.policy.clone());
        server.set_client_counter(self.client_numeric_id);
        server.dispatch(parsed)
    }
}

impl<S: EditorControlService> McpHandler for SessionHandler<S> {
    fn handle(&mut self, request: &str) -> Option<String> {
        let parsed = match JsonValue::parse_with_limits(request, &self.limits) {
            Ok(v) => v,
            Err(e) => {
                return Some(jsonrpc_error(
                    None,
                    &ProtocolError::parse_error(format!("JSON parse error: {e}")),
                ));
            }
        };
        self.dispatch_request(&parsed)
    }
}

/// A connected client session over an IPC connection.
pub struct ClientSession<S: EditorControlService> {
    client_id: ClientId,
    transport: LocalTransport<SessionHandler<S>>,
    active_tracker: Arc<Mutex<usize>>,
}

impl<S: EditorControlService> ClientSession<S> {
    /// The unique client identifier assigned to this connection.
    #[must_use]
    pub fn client_id(&self) -> &ClientId {
        &self.client_id
    }

    /// Feeds framed bytes from this client and receives framed responses.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError`] if framing fails or is malformed.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, TransportError> {
        self.transport.feed(bytes)
    }

    /// Dispatches a direct text request string framed with length prefix.
    pub fn handle_text(&mut self, request_str: &str) -> Option<String> {
        let frame_bytes = frame::encode(request_str, Limits::default()).ok()?;
        let resp_frames = self.transport.feed(&frame_bytes).ok()?;
        if let Some(first) = resp_frames.first() {
            if first.len() >= 4 {
                return std::str::from_utf8(&first[4..]).ok().map(String::from);
            }
        }
        None
    }
}

impl<S: EditorControlService> Drop for ClientSession<S> {
    fn drop(&mut self) {
        let mut active = self
            .active_tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *active > 0 {
            *active -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::InMemoryControlService;
    use std::thread;

    fn manager() -> ConcurrentSessionManager<InMemoryControlService> {
        ConcurrentSessionManager::new(
            InMemoryControlService::new("# T\n", Some("ws".into())),
            Limits::default(),
            CapabilityPolicy::default(),
        )
    }

    /// Poisons `lock` by panicking in a thread that holds its guard.
    fn poison<T: Send>(lock: &Mutex<T>) {
        thread::scope(|s| {
            let joined = s
                .spawn(|| {
                    let _guard = lock.lock().expect("a fresh lock is not yet poisoned");
                    panic!("poisoning the lock on purpose");
                })
                .join();
            assert!(joined.is_err(), "the poisoning thread must have panicked");
        });
        assert!(lock.is_poisoned(), "the lock must now be poisoned");
    }

    // traceability: untraced - editxr #255 poisoned connection counter must not cascade
    #[test]
    fn a_poisoned_connection_counter_still_counts_and_admits() {
        let m = manager();
        poison(&m.active_connections);

        assert_eq!(m.active_connection_count(), 0, "read, not a panic");
        let client = m.connect_client().expect("admitted, not a panic");
        assert_eq!(m.active_connection_count(), 1);
        drop(client);
        assert_eq!(m.active_connection_count(), 0, "drop also survives");
    }

    // traceability: untraced - editxr #255 poisoned client index must not cascade
    #[test]
    fn a_poisoned_client_index_still_issues_ids() {
        let m = manager();
        poison(&m.next_client_idx);

        let first = m.connect_client().expect("first, not a panic");
        let second = m.connect_client().expect("second, not a panic");
        assert_eq!(first.client_id().0, "client_1");
        assert_eq!(second.client_id().0, "client_2");
    }

    // traceability: untraced - INV-011 the configured depth bound reaches the session handler (editxr #255)
    #[test]
    fn the_session_applies_the_configured_json_depth_bound() {
        let m = ConcurrentSessionManager::new(
            InMemoryControlService::new("# T\n", Some("ws".into())),
            Limits {
                max_depth: 3,
                ..Limits::default()
            },
            CapabilityPolicy::default(),
        );
        let mut client = m.connect_client().expect("admitted");

        // Root object (1) > params object (2) > array (3): at the bound.
        let three = r#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{"a":[1]}}"#;
        let ok = client.handle_text(three).expect("a response frame");
        assert!(
            !ok.contains("-32700"),
            "three levels is at the bound and must parse: {ok}"
        );
        assert!(ok.contains("\"result\""), "and must dispatch: {ok}");

        // One more level is past the bound and the default of 64 would accept it.
        let four = r#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{"a":[[1]]}}"#;
        let err = client.handle_text(four).expect("an error response frame");
        assert!(err.contains("-32700"), "a parse error code: {err}");
        assert!(
            err.contains("nesting deeper than 3 levels"),
            "the depth error, naming the configured bound: {err}"
        );
    }
}
