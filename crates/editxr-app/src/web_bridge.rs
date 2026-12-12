//! Bounded `FeedBatch` bridge (`WebBridge`) and live loopback web session host (`WebHost`)
//! for `editxr-app` (`F-060`, `ADR-043`, `D-INTERFACES.md` §5).

use std::fmt;
use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use editxr_core::client_text::{OffsetError, TextMirror, MAX_WEB_DOC_BYTES};
use editxr_core::state::{DocumentKey, EditorState};
use editxr_core::text_feed::{FeedBatch, FeedEntry, FeedOrigin, ResetReason};
use editxr_core::web_capability::WebWriteCapability;
use editxr_document::{ClientId, MutationOrigin};
use editxr_ipc::listener::IpcRequest;
use editxr_web::adapter::{WebAdapter, WebAuditEntry};
use editxr_web::protocol::REASON_DOC_OVER_1MIB;
use editxr_web::session::{OsRandom, SessionService, SocketStatus, SystemClock};

/// Capacity of the bounded non-blocking app-to-adapter `FeedBatch` channel (`F-060-UNW-51`, `A-04`).
pub const WEB_FEED_CHANNEL_CAPACITY: usize = 64;

/// Capacity of the bounded web-adapter-to-editor `IpcRequest` queue (`F-060-UNW-41`).
pub const WEB_IPC_QUEUE_CAPACITY: usize = 16;

/// Non-blocking editor-thread bridge draining [`DocumentState`] commit records into
/// a bounded 64-batch [`FeedBatch`] channel (`D-INTERFACES.md` §5).
pub struct WebBridge {
    tx: SyncSender<FeedBatch>,
    mirror: Option<TextMirror>,
    bound_document_key: Option<DocumentKey>,
    pending_web_origin: Option<ClientId>,
    pending_overflow: bool,
    closed: bool,
}

impl fmt::Debug for WebBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebBridge")
            .field("attached", &self.mirror.is_some())
            .field("closed", &self.closed)
            .field("pending_overflow", &self.pending_overflow)
            .finish_non_exhaustive()
    }
}

impl WebBridge {
    /// Creates a new [`WebBridge`] and its bounded capacity-64 [`FeedBatch`] receiver.
    pub fn new() -> (Self, Receiver<FeedBatch>) {
        let (tx, rx) = mpsc::sync_channel::<FeedBatch>(WEB_FEED_CHANNEL_CAPACITY);
        (
            Self {
                tx,
                mirror: None,
                bound_document_key: None,
                pending_web_origin: None,
                pending_overflow: false,
                closed: false,
            },
            rx,
        )
    }

    /// Attaches the bridge to `state`'s active document, enabling commit recording and
    /// minting the single unforgeable [`WebWriteCapability`] (`A-05`).
    ///
    /// # Errors
    /// Returns [`OffsetError::DocTooLarge`] if the document exceeds 1 MiB.
    pub fn attach(
        &mut self,
        state: &mut EditorState,
    ) -> Result<(DocumentKey, WebWriteCapability), OffsetError> {
        let mirror = TextMirror::from_document(&state.document)?;
        let doc_key = *state.document_key.get_or_insert(DocumentKey {
            editor_instance_id: 0,
            open_generation: 0,
        });
        state.document.set_commit_recording(true);
        let _ = state.document.take_commit_records();
        let capability = state.enable_web_session();
        self.mirror = Some(mirror);
        self.bound_document_key = Some(doc_key);
        self.pending_web_origin = None;
        self.pending_overflow = false;
        self.closed = false;
        Ok((doc_key, capability))
    }

    /// Detaches from `state`, disabling commit recording and revoking the web capability.
    pub fn detach(&mut self, state: &mut EditorState) {
        state.document.set_commit_recording(false);
        let _ = state.document.take_commit_records();
        state.disable_web_session();
        self.mirror = None;
        self.bound_document_key = None;
        self.pending_web_origin = None;
        self.pending_overflow = false;
        self.closed = true;
    }

    /// Tags the next `HumanCommand` commit on the bound document as originating from `client_id`.
    pub fn set_pending_web_origin(&mut self, client_id: ClientId) {
        self.pending_web_origin = Some(client_id);
    }

    fn flush_overflow(&mut self, state: &mut EditorState) {
        let _ = state.document.take_commit_records();
        let reset = FeedBatch::Reset {
            generation: state.document.generation(),
            revision: state.document.revision().get(),
            reason: ResetReason::Overflow,
        };
        match self.tx.try_send(reset) {
            Ok(()) => {
                self.pending_overflow = false;
                self.pending_web_origin = None;
                state.document.set_commit_recording(true);
                match TextMirror::from_document(&state.document) {
                    Ok(m) => self.mirror = Some(m),
                    Err(_) => self.close(REASON_DOC_OVER_1MIB),
                }
            }
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => self.closed = true,
        }
    }

    fn emit_reset(&mut self, state: &mut EditorState, reason: ResetReason) {
        state.document.set_commit_recording(true);
        let _ = state.document.take_commit_records();
        self.pending_web_origin = None;
        match TextMirror::from_document(&state.document) {
            Ok(m) => {
                let reset = FeedBatch::Reset {
                    generation: m.generation(),
                    revision: m.revision().get(),
                    reason,
                };
                self.mirror = Some(m);
                match self.tx.try_send(reset) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => self.pending_overflow = true,
                    Err(TrySendError::Disconnected(_)) => self.closed = true,
                }
            }
            Err(_) => self.close(REASON_DOC_OVER_1MIB),
        }
    }

    /// Drains commits after one editor turn and pushes a non-blocking [`FeedBatch`],
    /// coalescing `TrySendError::Full` into `FeedBatch::Reset { reason: Overflow }`.
    pub fn after_turn(&mut self, state: &mut EditorState) {
        if self.closed || self.mirror.is_none() {
            return;
        }
        if state.document_key != self.bound_document_key {
            let _ = state.document.take_commit_records();
            self.close("tab switched");
            return;
        }
        if state.document.rope().len_bytes() > MAX_WEB_DOC_BYTES {
            state.document.set_commit_recording(false);
            let _ = state.document.take_commit_records();
            self.close(REASON_DOC_OVER_1MIB);
            return;
        }
        if self.pending_overflow {
            self.flush_overflow(state);
            return;
        }

        let drained = state.document.take_commit_records();
        let current_gen = state.document.generation();
        let mirror_gen = self
            .mirror
            .as_ref()
            .map_or(current_gen, TextMirror::generation);
        if current_gen != mirror_gen || drained.overflowed {
            let reason = if drained.overflowed {
                ResetReason::Overflow
            } else {
                ResetReason::Reload
            };
            self.emit_reset(state, reason);
            return;
        }
        if drained.records.is_empty() {
            return;
        }
        let Some(mirror) = self.mirror.as_mut() else {
            return;
        };
        let mut entries = Vec::with_capacity(drained.records.len());
        for rec in &drained.records {
            let changes = mirror.apply_record(rec);
            let origin = match &rec.origin {
                MutationOrigin::HumanCommand => match self.pending_web_origin.take() {
                    Some(cid) => FeedOrigin::Web(cid),
                    None => FeedOrigin::Terminal,
                },
                MutationOrigin::HumanInput => FeedOrigin::Terminal,
                MutationOrigin::Agent { client_id } => FeedOrigin::Agent(client_id.clone()),
                MutationOrigin::Undo => FeedOrigin::Undo,
                MutationOrigin::Redo => FeedOrigin::Redo,
                _ => FeedOrigin::Other,
            };
            entries.push(FeedEntry {
                revision: rec.revision.get(),
                origin,
                changes,
            });
        }
        self.pending_web_origin = None;

        let batch = FeedBatch::Entries {
            generation: drained.generation,
            entries,
        };
        match self.tx.try_send(batch) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.pending_overflow = true,
            Err(TrySendError::Disconnected(_)) => self.closed = true,
        }
    }

    /// Sends a terminal `FeedBatch::Closed` notification and marks the bridge closed.
    pub fn close(&mut self, reason: &str) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.mirror = None;
        self.pending_web_origin = None;
        let _ = self.tx.try_send(FeedBatch::Closed {
            reason: reason.to_owned(),
        });
    }

    /// Returns whether the bridge has closed (document closed/switched/>1 MiB/detached).
    pub const fn is_closed(&self) -> bool {
        self.closed
    }
}

/// Trait abstracting the running [`WebAdapter`] lifecycle so `U2` tests can inject a
/// stopped/failed listener thread (`F-060-UNW-35`, `S-WEB-98`).
pub trait WebRuntimeHandle: Send {
    /// Bound `127.0.0.1:<port>` address.
    fn local_addr(&self) -> SocketAddr;
    /// Whether the background coordinator/listener is still healthy.
    fn is_running(&self) -> bool;
    /// Snapshot of coalesced secret-free web audit entries.
    fn audit_snapshot(&self) -> Vec<WebAuditEntry>;
    /// Cleanly shuts down the listener and closes sockets within 2 s.
    fn shutdown_boxed(self: Box<Self>);
}

impl WebRuntimeHandle for WebAdapter {
    fn local_addr(&self) -> SocketAddr {
        WebAdapter::local_addr(self)
    }

    fn is_running(&self) -> bool {
        WebAdapter::is_running(self)
    }

    fn audit_snapshot(&self) -> Vec<WebAuditEntry> {
        WebAdapter::audit_snapshot(self)
    }

    fn shutdown_boxed(self: Box<Self>) {
        (*self).shutdown();
    }
}

/// Editor-owned handle combining [`WebBridge`], [`SessionService`], web RPC inbox,
/// and running [`WebRuntimeHandle`]. Redacts all fields in `Debug` (`F-060-UBI-11`).
pub struct WebHost {
    runtime: Option<Box<dyn WebRuntimeHandle>>,
    session: Arc<SessionService<OsRandom, SystemClock>>,
    /// Editor-thread commit bridge.
    pub bridge: WebBridge,
    /// Incoming validated `RpcRequest::Web*` requests from the adapter.
    pub ipc_rx: Receiver<IpcRequest>,
    addr: SocketAddr,
    /// Tracks whether a post-startup listener failure notice has already been shown.
    pub stopped_notified: bool,
}

impl fmt::Debug for WebHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebHost")
            .field("addr", &self.addr)
            .field("running", &self.is_running())
            .field("credentials", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl WebHost {
    /// Wraps a started runtime handle, session service, bridge, and RPC inbox.
    pub fn from_parts(
        runtime: Box<dyn WebRuntimeHandle>,
        session: Arc<SessionService<OsRandom, SystemClock>>,
        bridge: WebBridge,
        ipc_rx: Receiver<IpcRequest>,
    ) -> Self {
        let addr = runtime.local_addr();
        Self {
            runtime: Some(runtime),
            session,
            bridge,
            ipc_rx,
            addr,
            stopped_notified: false,
        }
    }

    /// Returns the bound `127.0.0.1:<port>` address.
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the shared [`SessionService`].
    pub const fn session(&self) -> &Arc<SessionService<OsRandom, SystemClock>> {
        &self.session
    }

    /// Returns whether the background web listener is still running.
    pub fn is_running(&self) -> bool {
        self.runtime
            .as_deref()
            .is_some_and(WebRuntimeHandle::is_running)
    }

    /// Returns the non-secret client count and session start time for the status bar.
    pub fn status(&self) -> SocketStatus {
        self.session.status()
    }

    /// Returns a snapshot of secret-free coalesced audit entries for `Help: Audit Trail`.
    pub fn audit_snapshot(&self) -> Vec<WebAuditEntry> {
        self.runtime
            .as_deref()
            .map(WebRuntimeHandle::audit_snapshot)
            .unwrap_or_default()
    }

    /// Formats the status bar tag (`web: on, <n> clients` or `web: on, <n> clients (since HH:MM:SS)`).
    pub fn status_bar_tag(&self) -> String {
        format_web_status_tag(self.status())
    }

    /// Shuts down the bridge and background listener cleanly within 2 s (`F-060-EVT-26`).
    pub fn shutdown(&mut self, state: &mut EditorState) {
        self.bridge.close("editor exiting");
        self.bridge.detach(state);
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_boxed();
        }
    }
}

/// Formats the status bar indicator for an active web listener (`F-060-STA-05`, `F-060-STA-09`).
#[must_use]
pub fn format_web_status_tag(status: SocketStatus) -> String {
    if status.active_clients > 0 {
        if let Some(started_at) = status.session_started_at {
            let secs = started_at
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_secs()
                % 86_400;
            let hh = secs / 3600;
            let mm = (secs % 3600) / 60;
            let ss = secs % 60;
            return format!(
                "web: on, {} clients (since {hh:02}:{mm:02}:{ss:02})",
                status.active_clients
            );
        }
    }
    format!("web: on, {} clients", status.active_clients)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use editxr_core::state::{DiskIdentity, PathKey};
    use editxr_core::text_feed::{FeedOrigin, ResetReason};
    use editxr_document::{
        Affinity, AnchorId, AnchorRef, DocumentRope, DocumentState, EditOp, LogicalPosition,
        MutationOrigin, SelectionMetadataPair, Transaction, TransactionId, TransactionMetadata,
    };

    fn opened_state(content: &str) -> (EditorState, DocumentKey) {
        let key = DocumentKey {
            editor_instance_id: 11,
            open_generation: 1,
        };
        let state = EditorState {
            document: DocumentState::new(
                DocumentRope::from_bytes(content.as_bytes()).expect("valid utf-8"),
            ),
            editor_instance_id: Some(11),
            last_open_generation: 1,
            document_key: Some(key),
            path_key: Some(PathKey {
                canonical_path: PathBuf::from("/tmp/bridge_test.md"),
                path_generation: 1,
            }),
            disk_identity: Some(DiskIdentity {
                len: content.len() as u64,
                modified: None,
                unix_ids: Some((1, 1)),
                content_sha256: None,
            }),
            path_verified: true,
            ..EditorState::default()
        };
        (state, key)
    }

    fn commit_insert(state: &mut EditorState, offset: usize, text: &str, origin: MutationOrigin) {
        let rev = state.document.revision();
        let aid = AnchorId(format!("a-{}", rev.get()));
        state
            .anchors
            .insert(aid.clone(), LogicalPosition::ByteOffset(offset));
        let tx = Transaction {
            id: TransactionId(format!("t-{}", rev.get())),
            origin,
            base_revision: rev,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: aid.clone(),
                    affinity: Affinity::After,
                },
                text: text.to_owned(),
            }],
            metadata: TransactionMetadata {
                label: None,
                selection: SelectionMetadataPair::default(),
            },
        };
        state
            .document
            .commit(&tx, &mut state.anchors)
            .expect("commit");
        let _ = state.anchors.remove(&aid);
    }

    // traceability: F-060 - F-060-UNW-51/EVT-17/EVT-18/EVT-19 WebBridge 64-batch non-blocking overflow coalescing, reload reset, tab switch close, Save As keep, and >1 MiB close
    // mutant: M1 block on full feed channel instead of coalescing Overflow, or close session on Save As path rename
    #[test]
    fn web_bridge_overflow_coalesces_without_blocking_and_handles_lifecycle_events() {
        let (mut state, key) = opened_state("hello");
        let (mut bridge, rx) = WebBridge::new();
        let (bound_key, cap) = bridge.attach(&mut state).expect("attach");
        assert_eq!(bound_key, key);
        assert!(state.verify_web_capability(cap));

        // 1. Web edit tags FeedOrigin::Web(client_id).
        bridge.set_pending_web_origin(ClientId("cid-web-1".into()));
        commit_insert(&mut state, 5, "!", MutationOrigin::HumanCommand);
        bridge.after_turn(&mut state);
        match rx.try_recv().expect("first batch") {
            FeedBatch::Entries { entries, .. } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    entries[0].origin,
                    FeedOrigin::Web(ClientId("cid-web-1".into()))
                );
            }
            other => panic!("expected Entries, got {other:?}"),
        }

        // 2. Save As updates path_key ONLY (same document_key and generation) -> NO reset, NO close (S-WEB-91).
        state.path_key = Some(PathKey {
            canonical_path: PathBuf::from("/tmp/renamed.md"),
            path_generation: 2,
        });
        bridge.after_turn(&mut state);
        assert!(rx.try_recv().is_err(), "Save As must not reset or close");

        // 3. Fill all 64 batches without reading + 50 extra commits -> never blocks, coalesces Reset::Overflow (UNW-51, A-04).
        for _ in 0..(WEB_FEED_CHANNEL_CAPACITY + 50) {
            commit_insert(&mut state, 0, "a", MutationOrigin::HumanInput);
            bridge.after_turn(&mut state);
        }
        // Drain the 64 filled batches; next turn flushes coalesced Reset::Overflow.
        let mut drained = 0usize;
        while rx.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, WEB_FEED_CHANNEL_CAPACITY);
        bridge.after_turn(&mut state);
        assert!(matches!(
            rx.try_recv().expect("overflow reset"),
            FeedBatch::Reset {
                reason: ResetReason::Overflow,
                ..
            }
        ));

        // 4. Reload (new DocumentState generation) -> Reset::Reload (EVT-17, S-WEB-89).
        state.document = DocumentState::new(DocumentRope::from_bytes(b"reloaded").expect("utf-8"));
        bridge.after_turn(&mut state);
        assert!(matches!(
            rx.try_recv().expect("reload reset"),
            FeedBatch::Reset {
                reason: ResetReason::Reload,
                ..
            }
        ));

        // 5. Growth past 1 MiB -> FeedBatch::Closed("document over 1 MiB") (EVT-19, S-WEB-92).
        commit_insert(
            &mut state,
            0,
            &"x".repeat(1_048_577),
            MutationOrigin::HumanInput,
        );
        bridge.after_turn(&mut state);
        assert_eq!(
            rx.try_recv().expect("1mib close"),
            FeedBatch::Closed {
                reason: "document over 1 MiB".into(),
            }
        );
        assert!(bridge.is_closed());
    }

    // traceability: F-060 - F-060-EVT-18/STA-05/STA-09 WebBridge closes on tab switch and WebHost formats status bar with UTC HH:MM:SS without secrets
    // mutant: omit session timestamp from status bar tag or keep session open after tab switch
    #[test]
    fn web_bridge_tab_switch_closes_and_status_tag_formats_clients_and_since() {
        let (mut state, _) = opened_state("tabA");
        let (mut bridge, rx) = WebBridge::new();
        let _ = bridge.attach(&mut state).expect("attach");
        state.document_key = Some(DocumentKey {
            editor_instance_id: 11,
            open_generation: 2,
        });
        bridge.after_turn(&mut state);
        assert!(matches!(
            rx.try_recv().expect("tab switch closed"),
            FeedBatch::Closed { .. }
        ));
        assert!(bridge.is_closed());

        // Check pure status formatting helper.
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(3 * 3600 + 4 * 60 + 5);
        assert_eq!(
            format_web_status_tag(SocketStatus {
                active_clients: 0,
                session_started_at: None,
            }),
            "web: on, 0 clients"
        );
        assert_eq!(
            format_web_status_tag(SocketStatus {
                active_clients: 1,
                session_started_at: Some(t),
            }),
            "web: on, 1 clients (since 03:04:05)"
        );
    }
}
