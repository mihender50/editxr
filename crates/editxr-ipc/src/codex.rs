//! OpenAI Codex integration and App Server harness adapter (spec §19B, F-019).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::json::JsonValue;
use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};
use crate::service::{EditorControlService, MutationResult};

/// Supported Codex protocol version.
pub const SUPPORTED_CODEX_PROTOCOL_VERSION: u32 = 1;

/// Unique identifier for a Codex agent thread (§19B.4).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CodexThreadId(pub String);

/// Unique identifier for a Codex conversation turn.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CodexTurnId(pub String);

/// Protocol version identifier for Codex App Server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CodexProtocolVersion(pub u32);

impl CodexProtocolVersion {
    /// Returns whether this protocol version is supported by editxr.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        self.0 == SUPPORTED_CODEX_PROTOCOL_VERSION
    }
}

/// Execution status of a Codex agent thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentThreadStatus {
    /// Thread is idle and awaiting instructions.
    Idle,
    /// Thread is actively executing a turn.
    Running,
    /// Thread is blocked waiting for human approval.
    WaitingForApproval,
    /// Thread completed successfully.
    Completed,
    /// Thread failed or terminated abnormally.
    Failed,
    /// Thread disconnected from App Server.
    Disconnected,
}

/// Independent thread execution state for Codex (§19B.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexThreadState {
    /// Thread identifier.
    pub thread_id: CodexThreadId,
    /// Whether an App Server `ThreadStarted` event auto-registered this thread.
    pub auto_registered: bool,
    /// Worktree path bound to this thread.
    pub worktree: Option<PathBuf>,
    /// Current thread status.
    pub status: AgentThreadStatus,
    /// Currently active turn identifier.
    pub active_turn: Option<CodexTurnId>,
    /// Last event sequence number observed.
    pub last_event_seq: Option<u64>,
    /// Buffer revision observed or produced by this thread.
    pub related_document_revision: Option<BufferRevision>,
    /// Stable block IDs affected or referenced.
    pub related_blocks: Vec<String>,
    /// Currently pending approval request ID if in `WaitingForApproval`.
    pub pending_approval_id: Option<String>,
}

/// Normalized Codex event emitted by App Server (§19B.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexEvent {
    /// New thread was started.
    ThreadStarted {
        /// Thread identifier.
        thread_id: CodexThreadId,
    },
    /// A turn was started.
    TurnStarted {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Turn identifier.
        turn_id: CodexTurnId,
    },
    /// Plan or todo list updated.
    PlanUpdate {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Plan items.
        plan: Vec<String>,
    },
    /// Tool invocation started.
    ToolCallStarted {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Tool name.
        tool_name: String,
        /// Call identifier.
        call_id: String,
    },
    /// Tool invocation completed.
    ToolCallCompleted {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Call identifier.
        call_id: String,
        /// Whether tool succeeded.
        success: bool,
    },
    /// Human approval requested.
    ApprovalRequested {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Request identifier.
        request_id: String,
        /// Category of operation.
        category: String,
        /// Detailed intent.
        intent: String,
        /// Proposed scope (empty when the App Server omitted it).
        scope: String,
        /// Applicable sandbox/permission mode (empty when omitted).
        permission_mode: String,
    },
    /// Revision-safe mutation apply request (R411C; after approval).
    MutationApply {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Expected live document revision.
        expected_revision: u64,
        /// Text payload to insert at buffer start (fixture / stub shape).
        text: String,
    },
    /// Turn completed normally.
    TurnCompleted {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Turn identifier.
        turn_id: CodexTurnId,
    },
    /// Turn failed or cancelled.
    TurnFailed {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Turn identifier.
        turn_id: CodexTurnId,
        /// Failure reason.
        reason: String,
    },
    /// Disconnected from harness.
    Disconnected {
        /// Thread identifier.
        thread_id: CodexThreadId,
        /// Reason for disconnect.
        reason: String,
    },
}

impl CodexEvent {
    /// Returns the thread identifier associated with this event.
    #[must_use]
    pub fn thread_id(&self) -> &CodexThreadId {
        match self {
            Self::ThreadStarted { thread_id }
            | Self::TurnStarted { thread_id, .. }
            | Self::PlanUpdate { thread_id, .. }
            | Self::ToolCallStarted { thread_id, .. }
            | Self::ToolCallCompleted { thread_id, .. }
            | Self::ApprovalRequested { thread_id, .. }
            | Self::MutationApply { thread_id, .. }
            | Self::TurnCompleted { thread_id, .. }
            | Self::TurnFailed { thread_id, .. }
            | Self::Disconnected { thread_id, .. } => thread_id,
        }
    }
}

/// Pending App Server mutation waiting on the editor apply path (R411C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppServerMutationRequest {
    /// Expected live document revision.
    pub expected_revision: u64,
    /// Text to insert when authorized.
    pub text: String,
}

/// Request for human operation approval (§19B.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// Unique request identifier.
    pub request_id: String,
    /// Originating thread.
    pub thread_id: CodexThreadId,
    /// Operation category (e.g. "command", "network", "filesystem").
    pub category: String,
    /// Concrete intent string (command to run or path to access).
    pub intent: String,
    /// Operation scope description (empty when not supplied by the App Server).
    pub scope: String,
    /// Sandbox/permission mode (empty when not supplied by the App Server).
    pub permission_mode: String,
}

/// Decision made on an approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Operation is approved.
    Approved,
    /// Operation is rejected with reason.
    Rejected {
        /// Rejection reason.
        reason: String,
    },
}

/// Maximum number of threads that can be auto-registered via `ThreadStarted` (§19B.5).
pub const MAX_AUTO_REGISTERED_THREADS: usize = 64;

/// Bridge managing human approvals for autonomous operations (§19B.6).
#[derive(Debug, Default)]
pub struct ApprovalBridge {
    pending: HashMap<(CodexThreadId, String), ApprovalRequest>,
    resolved: HashMap<(CodexThreadId, String), ApprovalDecision>,
}

impl ApprovalBridge {
    /// Creates a new approval bridge.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Submits a new approval request. Replay resets any previously resolved state.
    pub fn request_approval(&mut self, request: ApprovalRequest) {
        let key = (request.thread_id.clone(), request.request_id.clone());
        self.resolved.remove(&key);
        self.pending.insert(key, request);
    }

    /// Resolves an approval request for a specific thread with explicit decision.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if request ID is unknown for the given thread.
    pub fn resolve_thread_approval(
        &mut self,
        thread_id: &CodexThreadId,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ProtocolError> {
        let key = (thread_id.clone(), request_id.to_string());
        if self.pending.remove(&key).is_some() {
            self.resolved.insert(key, decision);
            Ok(())
        } else {
            Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("approval request {request_id:?} for thread {thread_id:?} not found"),
            ))
        }
    }

    /// Resolves an approval request with explicit decision across threads.
    ///
    /// If multiple threads share this `request_id`, this call returns an error;
    /// use [`resolve_thread_approval`] to specify the thread.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if request ID is unknown or ambiguous.
    pub fn resolve_approval(
        &mut self,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ProtocolError> {
        let matching: Vec<CodexThreadId> = self
            .pending
            .keys()
            .filter(|(_, r)| r == request_id)
            .map(|(t, _)| t.clone())
            .collect();

        match matching.as_slice() {
            [thread_id] => self.resolve_thread_approval(thread_id, request_id, decision),
            [] => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("approval request {request_id:?} not found"),
            )),
            _ => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("ambiguous approval request {request_id:?} across multiple threads; specify thread_id"),
            )),
        }
    }

    /// Returns whether the approval request for the given thread has been approved.
    #[must_use]
    pub fn is_thread_approved(&self, thread_id: &CodexThreadId, request_id: &str) -> bool {
        let key = (thread_id.clone(), request_id.to_string());
        matches!(self.resolved.get(&key), Some(ApprovalDecision::Approved))
    }

    /// Checks if a request was approved across any thread.
    #[must_use]
    pub fn is_approved(&self, request_id: &str) -> bool {
        self.resolved
            .iter()
            .any(|((_, r), d)| r == request_id && *d == ApprovalDecision::Approved)
    }

    /// Returns whether the approval request for the given thread is pending decision.
    #[must_use]
    pub fn is_thread_pending(&self, thread_id: &CodexThreadId, request_id: &str) -> bool {
        let key = (thread_id.clone(), request_id.to_string());
        self.pending.contains_key(&key)
    }

    /// Checks if an approval request is pending across any thread.
    #[must_use]
    pub fn is_pending(&self, request_id: &str) -> bool {
        self.pending.keys().any(|(_, r)| r == request_id)
    }

    /// Returns whether the approval request for the given thread has been rejected.
    #[must_use]
    pub fn is_thread_rejected(&self, thread_id: &CodexThreadId, request_id: &str) -> bool {
        let key = (thread_id.clone(), request_id.to_string());
        matches!(
            self.resolved.get(&key),
            Some(ApprovalDecision::Rejected { .. })
        )
    }

    /// Checks if an approval request was rejected across any thread.
    #[must_use]
    pub fn is_rejected(&self, request_id: &str) -> bool {
        self.resolved
            .iter()
            .any(|((_, r), d)| r == request_id && matches!(d, ApprovalDecision::Rejected { .. }))
    }

    /// Returns the rejection reason for the given thread, if rejected.
    #[must_use]
    pub fn thread_rejection_reason(
        &self,
        thread_id: &CodexThreadId,
        request_id: &str,
    ) -> Option<&str> {
        let key = (thread_id.clone(), request_id.to_string());
        if let Some(ApprovalDecision::Rejected { reason }) = self.resolved.get(&key) {
            Some(reason.as_str())
        } else {
            None
        }
    }

    /// Returns the rejection reason if the request was rejected.
    #[must_use]
    pub fn rejection_reason(&self, request_id: &str) -> Option<&str> {
        self.resolved.iter().find_map(|((_, r), d)| {
            if r == request_id {
                if let ApprovalDecision::Rejected { reason } = d {
                    Some(reason.as_str())
                } else {
                    None
                }
            } else {
                None
            }
        })
    }
}

/// Codex harness adapter managing threads, App Server events, and control routing (§19B.3).
pub struct CodexHarnessAdapter<S: EditorControlService> {
    service: Arc<RwLock<S>>,
    protocol_version: CodexProtocolVersion,
    threads: HashMap<CodexThreadId, CodexThreadState>,
    approval_bridge: ApprovalBridge,
    events: Vec<CodexEvent>,
    next_event_seq: u64,
}

impl<S: EditorControlService> CodexHarnessAdapter<S> {
    /// Creates a new Codex harness adapter over a shared control service.
    pub fn new(service: Arc<RwLock<S>>, protocol_version: CodexProtocolVersion) -> Self {
        Self {
            service,
            protocol_version,
            threads: HashMap::new(),
            approval_bridge: ApprovalBridge::new(),
            events: Vec::new(),
            next_event_seq: 1,
        }
    }

    /// Returns the number of currently live (non-terminal) auto-registered threads (§19B.5).
    #[must_use]
    pub fn live_auto_registered_count(&self) -> usize {
        self.threads
            .values()
            .filter(|t| {
                t.auto_registered
                    && !matches!(
                        t.status,
                        AgentThreadStatus::Disconnected
                            | AgentThreadStatus::Failed
                            | AgentThreadStatus::Completed
                    )
            })
            .count()
    }

    /// Active protocol version.
    #[must_use]
    pub const fn protocol_version(&self) -> CodexProtocolVersion {
        self.protocol_version
    }

    /// Mutable reference to the approval bridge.
    pub fn approval_bridge_mut(&mut self) -> &mut ApprovalBridge {
        &mut self.approval_bridge
    }

    /// Registers a new Codex thread.
    pub fn create_thread(&mut self, thread_id: CodexThreadId, worktree: Option<PathBuf>) {
        self.insert_thread(thread_id, worktree, false);
    }

    fn insert_thread(
        &mut self,
        thread_id: CodexThreadId,
        worktree: Option<PathBuf>,
        auto_registered: bool,
    ) {
        let state = CodexThreadState {
            thread_id: thread_id.clone(),
            auto_registered,
            worktree,
            status: AgentThreadStatus::Idle,
            active_turn: None,
            last_event_seq: None,
            related_document_revision: None,
            related_blocks: Vec::new(),
            pending_approval_id: None,
        };
        self.threads.insert(thread_id, state);
    }

    /// Retrieves thread state by identifier.
    #[must_use]
    pub fn get_thread(&self, thread_id: &CodexThreadId) -> Option<&CodexThreadState> {
        self.threads.get(thread_id)
    }

    /// Ingests a Codex App Server event, updating thread state without altering document Markdown (§19B.5).
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if thread is unknown.
    pub fn ingest_event(&mut self, event: CodexEvent) -> Result<(), ProtocolError> {
        let thread_id = event.thread_id().clone();

        // CodexEvent::ThreadStarted auto-registers an unknown thread up to the cap of live non-terminal threads
        if let CodexEvent::ThreadStarted { ref thread_id } = event {
            if !self.threads.contains_key(thread_id) {
                if self.live_auto_registered_count() >= MAX_AUTO_REGISTERED_THREADS {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!(
                            "auto-registered thread limit of {MAX_AUTO_REGISTERED_THREADS} reached"
                        ),
                    ));
                }
                self.insert_thread(thread_id.clone(), None, true);
            }
        } else if !self.threads.contains_key(&thread_id) {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("Codex thread {thread_id:?} not found"),
            ));
        }

        let t = self.threads.get_mut(&thread_id).expect("thread exists");

        // Terminal thread states cannot be revived by peer events.
        if matches!(
            t.status,
            AgentThreadStatus::Disconnected
                | AgentThreadStatus::Failed
                | AgentThreadStatus::Completed
        ) {
            if t.status != AgentThreadStatus::Completed
                && matches!(event, CodexEvent::Disconnected { .. })
            {
                return Ok(());
            }
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!(
                    "cannot ingest event for terminal Codex thread {thread_id:?} in status {status:?}",
                    status = t.status
                ),
            ));
        }

        // WaitingForApproval: peer events cannot clear waiting state without a recorded approval decision
        if t.status == AgentThreadStatus::WaitingForApproval {
            if let CodexEvent::Disconnected { .. } = event {
                // Peer disconnection while waiting for approval is allowed
            } else {
                let is_rejected = t.pending_approval_id.as_deref().is_some_and(|req_id| {
                    self.approval_bridge.is_thread_rejected(&thread_id, req_id)
                });

                if is_rejected {
                    t.status = AgentThreadStatus::Failed;
                    t.pending_approval_id = None;
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!("cannot advance Codex thread {thread_id:?}: approval request was rejected"),
                    ));
                }

                let is_approved = t.pending_approval_id.as_deref().is_some_and(|req_id| {
                    self.approval_bridge.is_thread_approved(&thread_id, req_id)
                });

                if !is_approved {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!(
                            "cannot advance Codex thread {thread_id:?} while waiting for approval"
                        ),
                    ));
                }
                t.status = AgentThreadStatus::Running;
                t.pending_approval_id = None;
            }
        }

        let seq = self.next_event_seq;
        self.next_event_seq += 1;

        match &event {
            CodexEvent::ThreadStarted { thread_id } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::Idle;
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::TurnStarted { thread_id, turn_id } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::Running;
                    t.active_turn = Some(turn_id.clone());
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::PlanUpdate { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::ToolCallStarted { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::ToolCallCompleted { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::MutationApply { thread_id, .. } => {
                // Apply goes through `apply_semantic_mutation` after approval (R411C).
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::ApprovalRequested {
                thread_id,
                request_id,
                category,
                intent,
                scope,
                permission_mode,
            } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::WaitingForApproval;
                    t.pending_approval_id = Some(request_id.clone());
                    t.last_event_seq = Some(seq);
                }
                self.approval_bridge.request_approval(ApprovalRequest {
                    request_id: request_id.clone(),
                    thread_id: thread_id.clone(),
                    category: category.clone(),
                    intent: intent.clone(),
                    scope: scope.clone(),
                    permission_mode: permission_mode.clone(),
                });
            }
            CodexEvent::TurnCompleted { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::Completed;
                    t.active_turn = None;
                    t.pending_approval_id = None;
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::TurnFailed { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::Failed;
                    t.active_turn = None;
                    t.pending_approval_id = None;
                    t.last_event_seq = Some(seq);
                }
            }
            CodexEvent::Disconnected { thread_id, .. } => {
                if let Some(t) = self.threads.get_mut(thread_id) {
                    t.status = AgentThreadStatus::Disconnected;
                    t.active_turn = None;
                    t.pending_approval_id = None;
                    t.last_event_seq = Some(seq);
                }
            }
        }

        self.events.push(event);
        Ok(())
    }

    /// Disconnects a Codex thread, keeping editor state intact and marking thread disconnected (F-019-UNW-01, F-019-UNW-02).
    pub fn disconnect_thread(&mut self, thread_id: &CodexThreadId, reason: &str) {
        if let Some(t) = self.threads.get_mut(thread_id) {
            t.status = AgentThreadStatus::Disconnected;
            t.active_turn = None;
            t.pending_approval_id = None;
        }
        self.events.push(CodexEvent::Disconnected {
            thread_id: thread_id.clone(),
            reason: reason.to_string(),
        });
    }

    /// Resolves an approval request for a specific thread and updates that thread's status.
    ///
    /// If approved, transitions thread from `WaitingForApproval` to `Running` and clears `pending_approval_id`.
    /// If rejected, transitions thread to `Failed` and clears `pending_approval_id`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if request ID is unknown for the thread.
    pub fn resolve_thread_approval(
        &mut self,
        thread_id: &CodexThreadId,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ProtocolError> {
        let is_approved = matches!(decision, ApprovalDecision::Approved);
        self.approval_bridge
            .resolve_thread_approval(thread_id, request_id, decision)?;

        if let Some(thread) = self.threads.get_mut(thread_id) {
            if thread.pending_approval_id.as_deref() == Some(request_id) {
                if is_approved {
                    thread.status = AgentThreadStatus::Running;
                } else {
                    thread.status = AgentThreadStatus::Failed;
                }
                thread.pending_approval_id = None;
            }
        }
        Ok(())
    }

    /// Resolves an approval request and updates the associated thread status.
    ///
    /// If approved, transitions thread from `WaitingForApproval` to `Running` and clears `pending_approval_id`.
    /// If rejected, transitions thread to `Failed` and clears `pending_approval_id`.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if request ID is unknown or ambiguous across multiple threads.
    pub fn resolve_approval(
        &mut self,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ProtocolError> {
        let matching: Vec<CodexThreadId> = self
            .threads
            .iter()
            .filter(|(_, t)| t.pending_approval_id.as_deref() == Some(request_id))
            .map(|(id, _)| id.clone())
            .collect();

        match matching.as_slice() {
            [thread_id] => self.resolve_thread_approval(thread_id, request_id, decision),
            [] => self.approval_bridge.resolve_approval(request_id, decision),
            _ => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("ambiguous approval request {request_id:?} across multiple threads; specify thread_id"),
            )),
        }
    }

    /// Applies a revision-safe semantic transaction from Codex (F-019-EVT-01, F-019-UBI-01).
    ///
    /// # Errors
    ///
    /// - Returns code 1008 [`ApplicationErrorCode::ProtocolVersionUnsupported`] if protocol version is unsupported (F-019-STA-01).
    /// - Returns code 1002 [`ApplicationErrorCode::WorkspaceMismatch`] if worktree mismatches (F-019, §19B.8).
    /// - Returns code 1001 [`ApplicationErrorCode::RevisionConflict`] if expected revision is stale.
    pub fn apply_semantic_mutation(
        &mut self,
        thread_id: &CodexThreadId,
        target_worktree: &Path,
        expected_revision: BufferRevision,
        operations: Vec<EditOp>,
    ) -> Result<MutationResult, ProtocolError> {
        // F-019-STA-01: Fail closed if protocol version is unsupported
        if !self.protocol_version.is_supported() {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ProtocolVersionUnsupported),
                format!(
                    "Codex protocol version {ver} is unsupported; expected {SUPPORTED_CODEX_PROTOCOL_VERSION}",
                    ver = self.protocol_version.0
                ),
            ));
        }

        // Sync thread status if an approval decision was recorded directly on the bridge
        if let Some(thread) = self.threads.get_mut(thread_id) {
            if thread.status == AgentThreadStatus::WaitingForApproval {
                if let Some(ref req_id) = thread.pending_approval_id {
                    if self.approval_bridge.is_thread_approved(thread_id, req_id) {
                        thread.status = AgentThreadStatus::Running;
                        thread.pending_approval_id = None;
                    } else if self.approval_bridge.is_thread_rejected(thread_id, req_id) {
                        thread.status = AgentThreadStatus::Failed;
                        thread.pending_approval_id = None;
                    }
                }
            }
        }

        let thread = self.threads.get(thread_id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("Codex thread {thread_id:?} not found"),
            )
        })?;

        // F-019-UNW-01, F-019-UNW-02: Fail closed if thread lifecycle cannot accept mutations
        if thread.status == AgentThreadStatus::Disconnected {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("cannot apply mutation to disconnected Codex thread {thread_id:?}"),
            ));
        }
        if thread.status == AgentThreadStatus::WaitingForApproval {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!(
                    "cannot apply mutation while Codex thread {thread_id:?} is waiting for approval"
                ),
            ));
        }
        if thread.status == AgentThreadStatus::Failed {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("cannot apply mutation to failed Codex thread {thread_id:?}"),
            ));
        }

        // F-019, §19B.8: Enforce worktree isolation across parallel agent threads.
        // Threads with no bound worktree (such as auto-registered threads) fail closed.
        let Some(ref bound_worktree) = thread.worktree else {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("cannot apply mutation: Codex thread {thread_id:?} has no bound worktree"),
            ));
        };
        if bound_worktree != target_worktree {
            return Err(ProtocolError::workspace_mismatch(
                bound_worktree.display().to_string(),
                target_worktree.display().to_string(),
            ));
        }

        let client = ClientId(format!("codex:{}", thread_id.0));

        // Poison recovery via `into_inner` (editxr #255). The service lock guards a
        // document whose rope is edited before its revision is bumped
        // (editxr-document lib.rs:2597-2611), so a panic between those two steps would
        // leave a half-applied rope that the next guard holder builds on. No panic site
        // exists in that window today (operations are validated before the first rope
        // edit). If one appears, the follow-up is a recovery path that re-validates or
        // rebuilds the service after poison, not a return to `unwrap`.
        let mut guard = self.service.write().unwrap_or_else(PoisonError::into_inner);
        let ws_name = guard
            .editor_info()
            .map(|i| i.workspace_id)
            .unwrap_or_else(|_| "default".to_string());

        let result =
            guard.document_apply_transaction(&ws_name, expected_revision, operations, client)?;

        // Update thread state with new buffer revision
        if let Some(t) = self.threads.get_mut(thread_id) {
            t.related_document_revision = Some(BufferRevision::from_u64(result.revision));
        }

        Ok(result)
    }

    /// Read-only inspection of active editor info through Codex adapter (F-019-UBI-02).
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] if service fails.
    pub fn query_editor_info(&self) -> Result<crate::service::EditorInfoResult, ProtocolError> {
        // Poison recovery via `into_inner` (editxr #255). The service lock guards a
        // document whose rope is edited before its revision is bumped
        // (editxr-document lib.rs:2597-2611), so a panic between those two steps would
        // leave a half-applied rope that the next guard holder builds on. No panic site
        // exists in that window today (operations are validated before the first rope
        // edit). If one appears, the follow-up is a recovery path that re-validates or
        // rebuilds the service after poison, not a return to `unwrap`.
        let guard = self.service.read().unwrap_or_else(PoisonError::into_inner);
        guard.editor_info()
    }
}

/// Named refusal when a Codex App Server request cannot be served (R411A-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexAppServerRefuse {
    /// Stable machine-readable reason (`thread-disconnected`, `thread-not-registered`, …).
    pub reason: &'static str,
    /// Human-readable detail.
    pub detail: String,
}

impl CodexAppServerRefuse {
    /// Builds a named refuse with a stable `reason` and human `detail`.
    #[must_use]
    pub fn new(reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

/// Child-process stdio transport for a fake or real Codex App Server (R411A transport).
///
/// Wire format is one JSON object per line:
/// `{"event":"thread.started","thread_id":"…"}` and
/// `{"event":"disconnected","thread_id":"…","reason":"…"}`.
///
/// A dedicated reader thread owns the blocking stdout pipe so the host event loop
/// never stalls on `try_read_event`.
pub struct CodexAppServerTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Receiver<Result<CodexEvent, ProtocolError>>,
    reader: Option<JoinHandle<()>>,
    /// Ensures `-KILL -<pgid>` runs at most once (P1-2).
    pgroup_killed: bool,
    /// The process group created at spawn (the child's own id); `None` when no group was created.
    /// Only this group is ever signalled (IPCPGOWN1-04).
    pgid: Option<u32>,
    /// The last reason ending the group failed for a cause other than the group already being gone
    /// (IPCPGOWN1-03); `Drop` cannot return it, so callers that care read it before the handle is dropped.
    group_kill_error: Option<String>,
    /// Attempts made by the FINAL end (`Drop`); the budget is two, and only the final end spends it (IPCPGOWN1-07).
    group_end_attempts: u8,
    /// Whether the one best-effort early end (a poll tick or an explicit `shutdown`) has been made; it never spends the final budget.
    early_tried: bool,
    /// Whether the failure line was written; it is written at most once per transport (IPCPGOWN1-08).
    failure_reported: bool,
    /// Where the failure line goes: the editor's stderr diagnostics unless a test replaces it.
    diag: Box<dyn Write + Send>,
    /// Test seam: how many upcoming real group ends are made to fail before the real signal is tried.
    #[cfg(test)]
    inject_group_end_failures: u32,
}

/// Marker of the stderr line written when the final group end failed (IPCPGOWN1-08).
const GROUP_END_FAILED_MARKER: &str = "CODEX_APP_SERVER_GROUP_END_FAILED";

/// Result of one attempt to end a process group (IPCPGOWN1-03).
#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupKill {
    /// The signal was delivered.
    Ended,
    /// The group no longer exists (ESRCH): success, silently.
    Gone,
    /// Any other failure, with a reason for the log.
    Failed(String),
}

/// Whether any live process still has group id `pgid`, from `ps` (exit status and columns, never message text).
/// `None` when the probe itself cannot run.
#[cfg(unix)]
fn pgroup_has_members(pgid: u32) -> Option<bool> {
    let out = Command::new("/bin/ps")
        .args(["-axww", "-o", "pgid=,stat="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let wanted = pgid.to_string();
    // A zombie is already dead (IPCPGOWN1-06): only a member whose state does not start with Z counts.
    Some(String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let mut cols = line.split_whitespace();
        cols.next() == Some(wanted.as_str())
            && !cols.next().is_some_and(|stat| stat.starts_with('Z'))
    }))
}

/// A signal that did not succeed is `Gone` only when the group is provably empty; a group that still has members, or a probe
/// that could not run, is a real failure carrying `detail` (never decided from message text).
#[cfg(unix)]
fn classify_failed_end(members: Option<bool>, detail: &str) -> GroupKill {
    match members {
        Some(false) => GroupKill::Gone,
        Some(true) => GroupKill::Failed(detail.to_string()),
        None => GroupKill::Failed(format!("{detail}; the group state is unknown")),
    }
}

/// Arguments passed to `/bin/kill` to signal process group `pgid`.
///
/// The POSIX `--` terminator stops option parsing before the negative PGID so Linux `/bin/kill`
/// implementations (`procps`, `util-linux`, `uutils`) never misparse `-<pgid>` as a flag.
#[cfg(unix)]
fn bin_kill_group_args(pgid: u32) -> [String; 4] {
    [
        "-s".to_string(),
        "KILL".to_string(),
        "--".to_string(),
        format!("-{pgid}"),
    ]
}

/// Classifies one `/bin/kill` attempt from the pre-signal membership probe, the kill exit status,
/// and (when `/bin/kill` returns non-zero) the post-signal membership probe.
///
/// - When the group already has no live non-zombie members (`Some(false)`) before the signal runs,
///   even a zero exit status (e.g., Linux `/bin/kill` returning success on a zombie/reaped group)
///   classifies as `Gone` rather than `Ended`.
/// - When `/bin/kill` succeeds and the group was live (or the pre-probe could not run), returns `Ended`.
/// - When `/bin/kill` fails, `members_after` decides `Gone` vs `Failed` via `classify_failed_end`.
#[cfg(unix)]
fn classify_group_kill(
    members_before: Option<bool>,
    kill_succeeded: bool,
    members_after: impl FnOnce() -> Option<bool>,
    failure_detail: impl FnOnce() -> String,
) -> GroupKill {
    if kill_succeeded {
        if members_before == Some(false) {
            GroupKill::Gone
        } else {
            GroupKill::Ended
        }
    } else {
        classify_failed_end(members_after(), &failure_detail())
    }
}

/// Ends process group `pgid` with `/bin/kill -s KILL -- -<pgid>` and classifies the outcome. Never panics.
/// A group that already has no live non-zombie members classifies as `Gone` on both Linux and macOS even if
/// `/bin/kill` exits 0; a failed signal is `Gone` only when the group is then provably empty (the exit status
/// of `kill` is the same for "no such process" and "not permitted"); an unknown probe leaves it `Failed`.
#[cfg(unix)]
fn kill_group_with_bin_kill(pgid: u32) -> GroupKill {
    let members_before = pgroup_has_members(pgid);
    let args = bin_kill_group_args(pgid);
    match Command::new("/bin/kill")
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) => classify_group_kill(
            members_before,
            out.status.success(),
            || pgroup_has_members(pgid),
            || {
                format!(
                    "/bin/kill exited with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                )
            },
        ),
        Err(err) => GroupKill::Failed(format!("cannot run /bin/kill: {err}")),
    }
}

impl CodexAppServerTransport {
    /// Spawns `program` with `args` as the App Server child (stdin/stdout piped).
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when the process cannot be spawned or pipes are missing.
    pub fn spawn(program: &Path, args: &[String]) -> Result<Self, ProtocolError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // Own process group so shutdown can kill grandchildren that inherit stdout (B2).
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|err| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("cannot spawn Codex App Server {}: {err}", program.display()),
            )
        })?;
        // process_group(0) at spawn makes the child's id the group id; capture it once (IPCPGOWN1-04).
        #[cfg(unix)]
        let pgid = Some(child.id());
        #[cfg(not(unix))]
        let pgid = None;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                "Codex App Server stdout pipe missing",
            )
        })?;
        let (tx, events) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut lines = BufReader::new(stdout);
            let mut buf = String::new();
            loop {
                buf.clear();
                match lines.read_line(&mut buf) {
                    Ok(0) => {
                        // Pipe EOF is a terminal disconnect: notify the host, then exit.
                        let _ = tx.send(Err(ProtocolError::new(
                            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                            "Codex App Server pipe closed",
                        )));
                        break;
                    }
                    Ok(_) => match Self::parse_event_line(&buf) {
                        Ok(event) => {
                            if tx.send(Ok(event)).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            // Parse/protocol error is a disconnect: never keep serving.
                            let _ = tx.send(Err(err));
                            break;
                        }
                    },
                    Err(err) => {
                        let _ = tx.send(Err(ProtocolError::new(
                            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                            format!("Codex App Server read failed: {err}"),
                        )));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            events,
            reader: Some(reader),
            pgroup_killed: false,
            pgid,
            group_kill_error: None,
            group_end_attempts: 0,
            early_tried: false,
            failure_reported: false,
            diag: Box::new(std::io::stderr()),
            #[cfg(test)]
            inject_group_end_failures: 0,
        })
    }

    /// Writes an approval decision to the App Server stdin (P2-2 / R411B-02).
    ///
    /// Must succeed before the host reports ACCEPTED/REJECTED. A closed stdin is fail-closed.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when stdin is missing or the write/flush fails.
    pub fn write_approval_decision(
        &mut self,
        request_id: &str,
        accepted: bool,
    ) -> Result<(), ProtocolError> {
        let decision = if accepted { "accept" } else { "reject" };
        // AUD-APPROVAL1-01: the peer-supplied request id is serialized by the JSON encoder, so a quote, backslash or newline
        // cannot break the reply or add a second protocol line.
        let line = JsonValue::Object(vec![
            (
                "response".to_owned(),
                JsonValue::String("approval.decision".to_owned()),
            ),
            (
                "request_id".to_owned(),
                JsonValue::String(request_id.to_owned()),
            ),
            (
                "decision".to_owned(),
                JsonValue::String(decision.to_owned()),
            ),
        ])
        .serialize();
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                "Codex App Server stdin closed",
            )
        })?;
        write_app_server_line(stdin, &line)?;
        stdin.flush().map_err(|err| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("Codex App Server stdin flush failed: {err}"),
            )
        })
    }

    /// Parses one App Server event line into a [`CodexEvent`].
    ///
    /// Duplicate JSON keys are rejected (P1-1): both key orders fail closed as protocol-error.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] for malformed, duplicate-key, or unsupported lines.
    pub fn parse_event_line(line: &str) -> Result<CodexEvent, ProtocolError> {
        let line = line.trim();
        if line.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                "empty Codex App Server event line",
            ));
        }
        let value = JsonValue::parse(line).map_err(|err| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("Codex App Server line is not JSON: {err}"),
            )
        })?;
        let object = value.as_object().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("Codex App Server line is not a JSON object: {line}"),
            )
        })?;
        reject_duplicate_json_keys(object)?;
        let event = object_string(object, "event").ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("Codex App Server line missing event: {line}"),
            )
        })?;
        let thread_id = CodexThreadId(
            object_string(object, "thread_id")
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                        format!("Codex App Server line missing thread_id: {line}"),
                    )
                })?
                .to_owned(),
        );
        match event {
            "thread.started" => Ok(CodexEvent::ThreadStarted { thread_id }),
            "disconnected" => Ok(CodexEvent::Disconnected {
                thread_id,
                reason: object_string(object, "reason")
                    .unwrap_or("peer-disconnected")
                    .to_owned(),
            }),
            "approval.requested" => Ok(CodexEvent::ApprovalRequested {
                thread_id,
                request_id: object_string(object, "request_id")
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                            format!(
                                "Codex App Server approval.requested missing request_id: {line}"
                            ),
                        )
                    })?
                    .to_owned(),
                category: object_string(object, "category")
                    .unwrap_or("unknown")
                    .to_owned(),
                intent: object_string(object, "intent")
                    .unwrap_or_default()
                    .to_owned(),
                scope: object_string(object, "scope")
                    .unwrap_or_default()
                    .to_owned(),
                permission_mode: object_string(object, "permission_mode")
                    .unwrap_or_default()
                    .to_owned(),
            }),
            "mutation.apply" => {
                let expected_revision = object_string(object, "expected_revision")
                    .and_then(|raw| raw.parse::<u64>().ok())
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                            "mutation.apply missing or invalid expected_revision",
                        )
                    })?;
                Ok(CodexEvent::MutationApply {
                    thread_id,
                    expected_revision,
                    text: object_string(object, "text").unwrap_or_default().to_owned(),
                })
            }
            "tool.call.started" => Ok(CodexEvent::ToolCallStarted {
                thread_id,
                tool_name: object_string(object, "tool_name")
                    .unwrap_or("tool")
                    .to_owned(),
                call_id: object_string(object, "call_id")
                    .unwrap_or("call")
                    .to_owned(),
            }),
            "turn.started" => Ok(CodexEvent::TurnStarted {
                thread_id,
                turn_id: CodexTurnId(
                    object_string(object, "turn_id")
                        .unwrap_or("turn")
                        .to_owned(),
                ),
            }),
            other => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("unsupported Codex App Server event {other:?}"),
            )),
        }
    }

    /// Reads the next complete event, if one is already queued or arrives within `budget`.
    ///
    /// # Errors
    ///
    /// Returns a [`ProtocolError`] when the child pipe closes, fails, or a line does not parse.
    /// Channel disconnect (reader exited) is never collapsed into `Ok(None)`.
    pub fn try_read_event(
        &mut self,
        budget: Duration,
    ) -> Result<Option<CodexEvent>, ProtocolError> {
        let received = if budget.is_zero() {
            match self.events.try_recv() {
                Ok(msg) => Some(msg),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        "Codex App Server pipe closed",
                    ));
                }
            }
        } else {
            match self.events.recv_timeout(budget) {
                Ok(msg) => Some(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        "Codex App Server pipe closed",
                    ));
                }
            }
        };
        match received {
            Some(Ok(event)) => Ok(Some(event)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }

    /// Whether the child is still running.
    ///
    /// When the group leader has exited, kills the process group once so grandchildren
    /// cannot outlive the host (P1-2).
    #[must_use]
    pub fn child_alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.kill_process_group_once();
                false
            }
        }
    }

    /// The one best-effort end made by `child_alive` and `shutdown` (never the final end): at most once per transport, it does not
    /// spend the final budget and never reports (IPCPGOWN1-07). An already exited leader is reaped first so it is not a zombie
    /// group member when the signal is sent.
    fn kill_process_group_once(&mut self) {
        #[cfg(unix)]
        {
            let _ = self.child.try_wait();
            self.end_group_real(false);
        }
        #[cfg(not(unix))]
        {
            self.pgroup_killed = true;
        }
    }

    /// Runs the early or the final end with the real `/bin/kill` signaller (and, in tests, injected failures).
    #[cfg(unix)]
    fn end_group_real(&mut self, final_end: bool) {
        #[cfg(test)]
        let mut inject = self.inject_group_end_failures;
        #[cfg(not(test))]
        let mut inject = 0u32;
        let mut kill = |pgid: u32| {
            if inject > 0 {
                inject -= 1;
                GroupKill::Failed("injected failure".into())
            } else {
                kill_group_with_bin_kill(pgid)
            }
        };
        if final_end {
            self.end_group_final_with(&mut kill);
        } else {
            self.end_group_early_with(&mut kill);
        }
        #[cfg(test)]
        {
            self.inject_group_end_failures = inject;
        }
    }

    /// One signal attempt at the group created at spawn; only that group, never group 0 or 1 (IPCPGOWN1-04). The group is spent
    /// only once it is provably ended (delivered or gone). -> whether a signal was attempted.
    #[cfg(unix)]
    fn attempt_group_end(&mut self, kill: &mut dyn FnMut(u32) -> GroupKill) -> bool {
        if self.pgroup_killed {
            return false;
        }
        let Some(pgid) = self.pgid.filter(|pgid| *pgid > 1) else {
            self.pgroup_killed = true;
            return false;
        };
        // Always kill the group, even if the leader already exited (orphan grandchildren).
        match kill(pgid) {
            GroupKill::Ended | GroupKill::Gone => {
                self.pgroup_killed = true;
                self.group_kill_error = None;
            }
            GroupKill::Failed(reason) => {
                self.group_kill_error = Some(format!("cannot end process group {pgid}: {reason}"));
            }
        }
        true
    }

    /// The early end: one attempt in the transport's life, no report.
    #[cfg(unix)]
    fn end_group_early_with(&mut self, kill: &mut dyn FnMut(u32) -> GroupKill) {
        if self.pgroup_killed || self.early_tried {
            return;
        }
        self.early_tried = true;
        self.attempt_group_end(kill);
    }

    /// The final end (`Drop`): at most two attempts, and the failure line is written once, only if the last attempt failed.
    #[cfg(unix)]
    fn end_group_final_with(&mut self, kill: &mut dyn FnMut(u32) -> GroupKill) {
        while !self.pgroup_killed && self.group_end_attempts < 2 {
            self.group_end_attempts += 1;
            if !self.attempt_group_end(kill) {
                break;
            }
        }
        if !self.pgroup_killed {
            self.report_group_end_failure();
        }
    }

    /// Writes `editxr: CODEX_APP_SERVER_GROUP_END_FAILED detail=...` to the diagnostics sink, once per transport; a broken sink
    /// cannot panic (this runs in `Drop`).
    fn report_group_end_failure(&mut self) {
        if self.failure_reported {
            return;
        }
        self.failure_reported = true;
        if let Some(detail) = self.group_kill_error.as_deref() {
            let _ = writeln!(
                self.diag,
                "editxr: {GROUP_END_FAILED_MARKER} detail={detail}"
            );
        }
    }

    /// Why ending the process group failed for a cause other than the group already being gone.
    #[must_use]
    pub fn group_kill_error(&self) -> Option<&str> {
        self.group_kill_error.as_deref()
    }

    /// Best-effort stdin close + process-group kill; reader join is bounded (B2 / P1-2).
    pub fn shutdown(&mut self) {
        self.end_all(false);
    }

    /// Shutdown body; `final_end` is true only from `Drop`, which owns the final group end and its retry (IPCPGOWN1-07).
    fn end_all(&mut self, final_end: bool) {
        self.stdin.take();
        #[cfg(unix)]
        if final_end {
            let _ = self.child.try_wait();
            self.end_group_real(true);
        } else {
            self.kill_process_group_once();
        }
        #[cfg(not(unix))]
        {
            let _ = final_end;
            self.kill_process_group_once();
        }
        // Direct kill(2) fallback on every platform so a failed /bin/kill spawn cannot hang wait.
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Drop the event receiver so post-shutdown poll cannot drain late events (P3 RESIDUAL-2).
        let (_tx, rx) = mpsc::channel();
        self.events = rx;
        if let Some(handle) = self.reader.take() {
            let deadline = Instant::now() + Duration::from_millis(250);
            while !handle.is_finished() {
                if Instant::now() >= deadline {
                    // Detach rather than hang forever if a grandchild still holds stdout.
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let _ = handle.join();
        }
    }
}

impl Drop for CodexAppServerTransport {
    fn drop(&mut self) {
        self.end_all(true);
    }
}

/// Rejects App Server JSON objects that contain any duplicate key at any depth (R4 P1-2).
fn reject_duplicate_json_keys(object: &[(String, JsonValue)]) -> Result<(), ProtocolError> {
    for (idx, (key, value)) in object.iter().enumerate() {
        if object[..idx].iter().any(|(prev, _)| prev == key) {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!("duplicate JSON key in Codex App Server event: {key}"),
            ));
        }
        reject_duplicate_json_keys_in_value(value)?;
    }
    Ok(())
}

fn reject_duplicate_json_keys_in_value(value: &JsonValue) -> Result<(), ProtocolError> {
    match value {
        JsonValue::Object(nested) => reject_duplicate_json_keys(nested),
        JsonValue::Array(items) => {
            for item in items {
                reject_duplicate_json_keys_in_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn object_string<'a>(object: &'a [(String, JsonValue)], key: &str) -> Option<&'a str> {
    object
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_str())
}

/// Outcome of ingesting one App Server event into the shipping session (R411A/R411B/R411C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexAppServerIngest {
    /// Thread registered from `ThreadStarted`.
    Registered,
    /// Approval request is now pending for the editor.
    ApprovalPending(ApprovalRequest),
    /// Approved-path mutation is waiting for revision-safe apply.
    MutationPending(AppServerMutationRequest),
    /// Peer disconnected or child exited.
    Disconnected,
    /// Unapproved peer event while waiting (fail closed).
    UnapprovedRefused {
        /// Stable reason (`approval-pending`, …).
        reason: &'static str,
        /// Detail for logs / markers.
        detail: String,
    },
    /// Event noted without a UI transition (e.g. turn progress after accept).
    Noted,
}

/// Host-side session that registers a thread, tracks approvals, and refuses later work (R411A/R411B/R411C).
#[derive(Debug)]
pub struct CodexAppServerSession {
    thread_id: Option<CodexThreadId>,
    disconnected_reason: Option<String>,
    bridge: ApprovalBridge,
    pending: Option<ApprovalRequest>,
    pending_mutation: Option<AppServerMutationRequest>,
    status: AgentThreadStatus,
    /// Document mutations applied via the authorized App Server path (R411C).
    mutations_applied: u32,
}

impl CodexAppServerSession {
    /// Empty session: no registration and not yet disconnected.
    #[must_use]
    pub fn new() -> Self {
        Self {
            thread_id: None,
            disconnected_reason: None,
            bridge: ApprovalBridge::new(),
            pending: None,
            pending_mutation: None,
            status: AgentThreadStatus::Idle,
            mutations_applied: 0,
        }
    }

    /// Applies one transport event: register, approval pending, fail-closed unapproved, or disconnect.
    pub fn ingest(&mut self, event: CodexEvent) -> CodexAppServerIngest {
        if self.disconnected_reason.is_some() {
            // P3 RESIDUAL-1: mutation.apply after disconnect must surface as a named refuse.
            if matches!(event, CodexEvent::MutationApply { .. }) {
                return CodexAppServerIngest::UnapprovedRefused {
                    reason: "thread-disconnected",
                    detail: format!(
                        "refusing mutation.apply after disconnect ({})",
                        self.disconnected_reason.as_deref().unwrap_or("?")
                    ),
                };
            }
            return CodexAppServerIngest::Disconnected;
        }
        match event {
            CodexEvent::ThreadStarted { thread_id } => {
                // Register only from ThreadStarted; never retarget an existing id (P2-6).
                if self.thread_id.is_none() {
                    self.thread_id = Some(thread_id);
                    self.status = AgentThreadStatus::Idle;
                    CodexAppServerIngest::Registered
                } else {
                    CodexAppServerIngest::Noted
                }
            }
            CodexEvent::Disconnected { thread_id, reason } => {
                if let Err((reason, detail)) = self.require_registered_thread(&thread_id) {
                    return CodexAppServerIngest::UnapprovedRefused { reason, detail };
                }
                self.disconnected_reason = Some(reason);
                self.status = AgentThreadStatus::Disconnected;
                self.pending = None;
                self.pending_mutation = None;
                CodexAppServerIngest::Disconnected
            }
            CodexEvent::ApprovalRequested {
                thread_id,
                request_id,
                category,
                intent,
                scope,
                permission_mode,
            } => {
                if let Err((reason, detail)) = self.require_registered_thread(&thread_id) {
                    return CodexAppServerIngest::UnapprovedRefused { reason, detail };
                }
                // P3 residual-1 (cheap): refuse a second approval while one is visible.
                if self.pending.is_some() {
                    return CodexAppServerIngest::UnapprovedRefused {
                        reason: "approval-already-pending",
                        detail: format!(
                            "refusing second approval {request_id} while {} is pending",
                            self.pending
                                .as_ref()
                                .map(|p| p.request_id.as_str())
                                .unwrap_or("?")
                        ),
                    };
                }
                let request = ApprovalRequest {
                    request_id,
                    thread_id,
                    category,
                    intent,
                    scope,
                    permission_mode,
                };
                self.bridge.request_approval(request.clone());
                self.pending = Some(request.clone());
                self.status = AgentThreadStatus::WaitingForApproval;
                CodexAppServerIngest::ApprovalPending(request)
            }
            CodexEvent::MutationApply {
                thread_id,
                expected_revision,
                text,
            } => {
                if let Err((reason, detail)) = self.require_registered_thread(&thread_id) {
                    return CodexAppServerIngest::UnapprovedRefused { reason, detail };
                }
                match self.status {
                    AgentThreadStatus::Running => {
                        // P1-2: one accepted approval authorizes exactly one queued mutation.
                        if self.pending_mutation.is_some() {
                            return CodexAppServerIngest::UnapprovedRefused {
                                reason: "mutation-already-pending",
                                detail:
                                    "refusing second mutation.apply while one is already pending"
                                        .into(),
                            };
                        }
                        let request = AppServerMutationRequest {
                            expected_revision,
                            text,
                        };
                        self.pending_mutation = Some(request.clone());
                        CodexAppServerIngest::MutationPending(request)
                    }
                    AgentThreadStatus::WaitingForApproval => {
                        CodexAppServerIngest::UnapprovedRefused {
                            reason: "approval-pending",
                            detail: "refusing mutation.apply while approval is still pending"
                                .into(),
                        }
                    }
                    AgentThreadStatus::Failed => CodexAppServerIngest::UnapprovedRefused {
                        reason: "approval-rejected",
                        detail: "refusing mutation.apply after approval was rejected".into(),
                    },
                    AgentThreadStatus::Idle | AgentThreadStatus::Completed => {
                        CodexAppServerIngest::UnapprovedRefused {
                            reason: "unapproved",
                            detail: "refusing mutation.apply without an accepted approval".into(),
                        }
                    }
                    AgentThreadStatus::Disconnected => CodexAppServerIngest::UnapprovedRefused {
                        reason: "thread-disconnected",
                        detail: "refusing mutation.apply on a disconnected App Server thread"
                            .into(),
                    },
                }
            }
            other => {
                let tid = other.thread_id().clone();
                if let Err((reason, detail)) = self.require_registered_thread(&tid) {
                    return CodexAppServerIngest::UnapprovedRefused { reason, detail };
                }
                match self.status {
                    AgentThreadStatus::WaitingForApproval => {
                        CodexAppServerIngest::UnapprovedRefused {
                            reason: "approval-pending",
                            detail: format!(
                                "refusing unapproved peer event {:?} while waiting for approval",
                                tid.0
                            ),
                        }
                    }
                    AgentThreadStatus::Idle => CodexAppServerIngest::UnapprovedRefused {
                        reason: "approval-missing",
                        detail: format!(
                            "refusing peer event on {} without a matching approved request",
                            tid.0
                        ),
                    },
                    AgentThreadStatus::Failed => CodexAppServerIngest::UnapprovedRefused {
                        reason: "approval-rejected",
                        detail: format!(
                            "refusing peer event on {} after approval was rejected",
                            tid.0
                        ),
                    },
                    AgentThreadStatus::Running | AgentThreadStatus::Completed => {
                        CodexAppServerIngest::Noted
                    }
                    AgentThreadStatus::Disconnected => CodexAppServerIngest::Disconnected,
                }
            }
        }
    }

    /// Validates `thread_id` against the registered thread; never auto-registers (P2-6).
    fn require_registered_thread(
        &self,
        thread_id: &CodexThreadId,
    ) -> Result<(), (&'static str, String)> {
        match self.thread_id.as_ref() {
            None => Err((
                "thread-not-registered",
                format!(
                    "event for unknown thread {} before ThreadStarted",
                    thread_id.0
                ),
            )),
            Some(registered) if registered != thread_id => Err((
                "thread-mismatch",
                format!(
                    "event for thread {} ignored; registered {}",
                    thread_id.0, registered.0
                ),
            )),
            Some(_) => Ok(()),
        }
    }

    /// Marks the session disconnected when the child exits without a peer event.
    pub fn mark_child_exited(&mut self) {
        if self.disconnected_reason.is_none() {
            self.disconnected_reason = Some("child-exited".into());
            self.status = AgentThreadStatus::Disconnected;
            self.pending = None;
            self.pending_mutation = None;
        }
    }

    /// Marks the session disconnected when the transport pipe EOF/errors (B1 / P2-5).
    pub fn mark_transport_closed(&mut self, reason: impl Into<String>) {
        if self.disconnected_reason.is_none() {
            self.disconnected_reason = Some(reason.into());
            self.status = AgentThreadStatus::Disconnected;
            self.pending = None;
            self.pending_mutation = None;
        }
    }

    /// Thread id from the first `ThreadStarted`, if any.
    #[must_use]
    pub fn registered_thread(&self) -> Option<&CodexThreadId> {
        self.thread_id.as_ref()
    }

    /// Whether disconnect or child exit has closed the session.
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.disconnected_reason.is_some()
    }

    /// Pending approval waiting on the editor, if any.
    #[must_use]
    pub fn pending_approval(&self) -> Option<&ApprovalRequest> {
        self.pending.as_ref()
    }

    /// Current thread status for the App Server session.
    #[must_use]
    pub fn status(&self) -> AgentThreadStatus {
        self.status
    }

    /// Document mutations applied via the authorized App Server path (R411C).
    #[must_use]
    pub fn mutations_applied(&self) -> u32 {
        self.mutations_applied
    }

    /// Pending mutation waiting for the editor revision-safe apply, if any.
    #[must_use]
    pub fn pending_mutation(&self) -> Option<&AppServerMutationRequest> {
        self.pending_mutation.as_ref()
    }

    /// Takes the pending mutation request, if any.
    pub fn take_pending_mutation(&mut self) -> Option<AppServerMutationRequest> {
        self.pending_mutation.take()
    }

    /// Authorizes a mutation against session state and live revision (R411C).
    ///
    /// # Errors
    ///
    /// Returns [`CodexAppServerRefuse`] when disconnected, unapproved, malformed, or stale.
    pub fn authorize_mutation(
        &self,
        expected_revision: u64,
        live_revision: u64,
        text: &str,
    ) -> Result<(), CodexAppServerRefuse> {
        if let Some(reason) = self.disconnected_reason.as_deref() {
            return Err(CodexAppServerRefuse::new(
                "thread-disconnected",
                format!("refusing mutation: App Server disconnected ({reason})"),
            ));
        }
        if self.status == AgentThreadStatus::WaitingForApproval {
            return Err(CodexAppServerRefuse::new(
                "approval-pending",
                "refusing mutation: App Server approval still pending",
            ));
        }
        if self.status != AgentThreadStatus::Running {
            return Err(CodexAppServerRefuse::new(
                "unapproved",
                format!(
                    "refusing mutation: thread status {:?} is not approved/running",
                    self.status
                ),
            ));
        }
        if text.is_empty() {
            return Err(CodexAppServerRefuse::new(
                "malformed",
                "refusing mutation: empty text payload",
            ));
        }
        if expected_revision != live_revision {
            return Err(CodexAppServerRefuse::new(
                "revision-conflict",
                format!(
                    "refusing mutation: expected revision {expected_revision} != live {live_revision}"
                ),
            ));
        }
        Ok(())
    }

    /// Records that the editor applied an authorized mutation (revision-safe path).
    ///
    /// Consumes the single-mutation approval budget (P1-2): status returns to Idle so a
    /// further `mutation.apply` requires a new accepted approval.
    pub fn note_mutation_applied(&mut self) {
        self.mutations_applied = self.mutations_applied.saturating_add(1);
        self.pending_mutation = None;
        if self.status == AgentThreadStatus::Running {
            self.status = AgentThreadStatus::Idle;
        }
    }

    /// Consumes the single-mutation approval budget without applying (refuse / stop).
    pub fn note_mutation_budget_consumed(&mut self) {
        self.pending_mutation = None;
        if self.status == AgentThreadStatus::Running {
            self.status = AgentThreadStatus::Idle;
        }
    }

    /// Accepts the pending approval (mutation apply is a separate R411C step).
    ///
    /// # Errors
    ///
    /// Returns [`CodexAppServerRefuse`] when nothing is pending or the session is dead.
    pub fn accept_pending(&mut self) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        self.resolve_pending(ApprovalDecision::Approved)
    }

    /// Rejects the pending approval without changing the document.
    ///
    /// # Errors
    ///
    /// Returns [`CodexAppServerRefuse`] when nothing is pending or the session is dead.
    pub fn reject_pending(
        &mut self,
        reason: impl Into<String>,
    ) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        self.resolve_pending(ApprovalDecision::Rejected {
            reason: reason.into(),
        })
    }

    fn resolve_pending(
        &mut self,
        decision: ApprovalDecision,
    ) -> Result<ApprovalRequest, CodexAppServerRefuse> {
        if self.disconnected_reason.is_some() {
            return Err(CodexAppServerRefuse::new(
                "thread-disconnected",
                "cannot resolve approval after disconnect",
            ));
        }
        let request = self.pending.take().ok_or_else(|| {
            CodexAppServerRefuse::new("no-pending-approval", "no App Server approval is pending")
        })?;
        let approved = matches!(decision, ApprovalDecision::Approved);
        self.bridge
            .resolve_thread_approval(&request.thread_id, &request.request_id, decision)
            .map_err(|err| CodexAppServerRefuse::new("approval-resolve-failed", err.to_string()))?;
        self.status = if approved {
            AgentThreadStatus::Running
        } else {
            AgentThreadStatus::Failed
        };
        Ok(request)
    }

    /// Serves a host-originated Codex request on the registered thread, or refuses.
    ///
    /// # Errors
    ///
    /// Returns [`CodexAppServerRefuse`] when the thread was never registered, is disconnected,
    /// or is still waiting for approval.
    pub fn serve_request(&self, kind: &str) -> Result<(), CodexAppServerRefuse> {
        if let Some(reason) = self.disconnected_reason.as_deref() {
            return Err(CodexAppServerRefuse::new(
                "thread-disconnected",
                format!("refusing {kind}: App Server disconnected ({reason})"),
            ));
        }
        if self.thread_id.is_none() {
            return Err(CodexAppServerRefuse::new(
                "thread-not-registered",
                format!("refusing {kind}: no ThreadStarted registration"),
            ));
        }
        match self.status {
            AgentThreadStatus::Running => Ok(()),
            AgentThreadStatus::WaitingForApproval => Err(CodexAppServerRefuse::new(
                "approval-pending",
                format!("refusing {kind}: App Server approval still pending"),
            )),
            AgentThreadStatus::Failed => Err(CodexAppServerRefuse::new(
                "approval-rejected",
                format!("refusing {kind}: approval was rejected"),
            )),
            AgentThreadStatus::Idle | AgentThreadStatus::Completed => {
                Err(CodexAppServerRefuse::new(
                    "approval-missing",
                    format!("refusing {kind}: no matching approved request"),
                ))
            }
            AgentThreadStatus::Disconnected => Err(CodexAppServerRefuse::new(
                "thread-disconnected",
                format!("refusing {kind}: App Server disconnected"),
            )),
        }
    }
}

impl Default for CodexAppServerSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Formats an approval field for the editor overlay (P2-1): empty → "not supplied".
#[must_use]
pub fn approval_field_display(value: &str) -> &str {
    if value.is_empty() {
        "not supplied"
    } else {
        value
    }
}

/// Overlay lines for a pending App Server approval (thread/category/intent/scope/mode).
#[must_use]
pub fn format_approval_overlay_lines(pending: &ApprovalRequest) -> Vec<String> {
    vec![
        "Codex approval".into(),
        format!("thread {}", pending.thread_id.0),
        format!("category {}", pending.category),
        format!("intent {}", pending.intent),
        format!("scope {}", approval_field_display(&pending.scope)),
        format!(
            "permission_mode {}",
            approval_field_display(&pending.permission_mode)
        ),
        format!("request {}", pending.request_id),
        "y accept · n reject".into(),
    ]
}

/// Writes a single handshake line to a child stdin (test / stub helper).
///
/// # Errors
///
/// Returns [`ProtocolError`] when the write fails.
pub fn write_app_server_line(stdin: &mut impl Write, line: &str) -> Result<(), ProtocolError> {
    writeln!(stdin, "{line}").map_err(|err| {
        ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
            format!("Codex App Server write failed: {err}"),
        )
    })
}

#[cfg(test)]
mod app_server_transport_tests {
    mod stub_writer {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test-support/stub_writer.rs"
        ));
    }

    use super::*;

    const TEST_STUB_SPAWN_ATTEMPTS: usize = 8;

    struct StubCleanup(std::path::PathBuf);

    impl Drop for StubCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_stub_spawn_error(stub: &Path, detail: &str) -> ProtocolError {
        ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
            format!("cannot spawn Codex App Server {}: {detail}", stub.display()),
        )
    }

    fn spawn_test_stub_with<T>(
        stub: &Path,
        mut spawn: impl FnMut() -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        let busy = test_stub_spawn_error(stub, "Text file busy (os error 26)");
        for attempt in 1..=TEST_STUB_SPAWN_ATTEMPTS {
            match spawn() {
                Ok(result) => return Ok(result),
                Err(error) if error == busy => {
                    if attempt == TEST_STUB_SPAWN_ATTEMPTS {
                        return Err(ProtocolError::new(
                            error.code,
                            format!(
                                "fake-app-server ETXTBSY harness bound exhausted after {attempt} attempts: {}",
                                error.message
                            ),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("nonzero test-stub attempt bound")
    }

    fn spawn_test_stub(stub: &Path) -> Result<CodexAppServerTransport, ProtocolError> {
        spawn_test_stub_with(stub, || CodexAppServerTransport::spawn(stub, &[]))
    }

    // traceability: untraced - FET3-01/03 test-only spawn retries exact busy errors up to the last attempt (EX-253).
    #[test]
    fn fet3_spawn_recovers_on_last_attempt() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-fet3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir(&dir).expect("private fixture directory");
        let cleanup = StubCleanup(dir.clone());
        let stub = dir.join("stub");
        let contents =
            "#!/bin/sh\nprintf '%s\\n' '{\"event\":\"thread.started\",\"thread_id\":\"fet3\"}'\n";
        stub_writer::write_executable_stub(&stub, contents).expect("write stub");
        assert_eq!(
            std::fs::read(&stub).expect("read stub"),
            contents.as_bytes()
        );
        let mut attempts = 0;
        let result = spawn_test_stub_with(&stub, || {
            attempts += 1;
            if attempts < TEST_STUB_SPAWN_ATTEMPTS {
                Err(test_stub_spawn_error(&stub, "Text file busy (os error 26)"))
            } else {
                CodexAppServerTransport::spawn(&stub, &[])
            }
        });
        let mut transport = result.expect("busy error must be retried");
        assert_eq!(attempts, TEST_STUB_SPAWN_ATTEMPTS);
        assert!(matches!(
            transport
                .try_read_event(Duration::from_secs(2))
                .expect("read"),
            Some(CodexEvent::ThreadStarted { .. })
        ));
        transport.shutdown();
        drop(transport);
        drop(cleanup);
        assert!(!dir.exists());
    }

    // traceability: untraced - FET3-03 test-only spawn preserves other errors and reports bounded exhaustion (EX-253).
    #[test]
    fn fet3_spawn_reports_other_errors_and_exhaustion() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-fet3-exhausted-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir(&dir).expect("private fixture directory");
        let cleanup = StubCleanup(dir.clone());
        let stub = dir.join("stub");
        stub_writer::write_executable_stub(&stub, "#!/bin/sh\nexit 0\n").expect("write stub");
        let busy = test_stub_spawn_error(&stub, "Text file busy (os error 26)");
        for expected in [
            test_stub_spawn_error(&stub, "Permission denied (os error 13)"),
            test_stub_spawn_error(&stub, "Text file busy (os error 260)"),
            test_stub_spawn_error(Path::new("/other/stub"), "Text file busy (os error 26)"),
            ProtocolError::new(
                ErrorCode::JsonRpc(crate::JsonRpcErrorCode::InternalError),
                busy.message.clone(),
            ),
            busy.clone().with_data(crate::JsonValue::Bool(true)),
        ] {
            let mut attempts = 0;
            let actual = spawn_test_stub_with::<()>(&stub, || {
                attempts += 1;
                assert_eq!(attempts, 1, "unexpected retry");
                Err(expected.clone())
            })
            .expect_err("other errors must fail");
            assert_eq!(actual, expected);
        }
        let mut attempts = 0;
        let error = spawn_test_stub_with::<()>(&stub, || {
            attempts += 1;
            assert!(attempts <= TEST_STUB_SPAWN_ATTEMPTS, "retry exceeded bound");
            Err(busy.clone())
        })
        .expect_err("busy must fail at the bound");
        assert_eq!(attempts, TEST_STUB_SPAWN_ATTEMPTS);
        assert!(error
            .message
            .contains("ETXTBSY harness bound exhausted after 8 attempts"));
        drop(cleanup);
        assert!(!dir.exists());
    }

    // traceability: untraced - R411A/R411B transport parser fixture (EX-411b).
    #[test]
    fn parse_event_line_accepts_thread_started_and_disconnected() {
        let started = CodexAppServerTransport::parse_event_line(
            r#"{"event":"thread.started","thread_id":"th-1"}"#,
        )
        .expect("started");
        assert_eq!(
            started,
            CodexEvent::ThreadStarted {
                thread_id: CodexThreadId("th-1".into())
            }
        );
        let gone = CodexAppServerTransport::parse_event_line(
            r#"{"event":"disconnected","thread_id":"th-1","reason":"bye"}"#,
        )
        .expect("disconnected");
        assert_eq!(
            gone,
            CodexEvent::Disconnected {
                thread_id: CodexThreadId("th-1".into()),
                reason: "bye".into(),
            }
        );
        let approval = CodexAppServerTransport::parse_event_line(
            r#"{"event":"approval.requested","thread_id":"th-1","request_id":"req-1","category":"filesystem","intent":"write","scope":"workspace","permission_mode":"sandbox"}"#,
        )
        .expect("approval");
        assert_eq!(
            approval,
            CodexEvent::ApprovalRequested {
                thread_id: CodexThreadId("th-1".into()),
                request_id: "req-1".into(),
                category: "filesystem".into(),
                intent: "write".into(),
                scope: "workspace".into(),
                permission_mode: "sandbox".into(),
            }
        );
    }

    // traceability: untraced - B1 field-order / unique keys (EX-411a-fix / R3 P1-1).
    #[test]
    fn parse_event_line_json_object_reason_before_event_and_rejects_event_spoof() {
        let gone = CodexAppServerTransport::parse_event_line(
            r#"{"reason":"bye","thread_id":"th-1","event":"disconnected"}"#,
        )
        .expect("reason-before-event disconnected");
        assert_eq!(
            gone,
            CodexEvent::Disconnected {
                thread_id: CodexThreadId("th-1".into()),
                reason: "bye".into(),
            }
        );
        assert!(
            CodexAppServerTransport::parse_event_line(
                r#"{"event":"not.a.real.event","thread_id":"th-1"}"#,
            )
            .is_err(),
            "unsupported event is a protocol error (disconnect, never keep serving)"
        );
    }

    // traceability: untraced - P1-1 reject duplicate JSON keys in both orders (EX-411a-fix2).
    // mutant: restore object_string / skip reject_duplicate_json_keys
    #[test]
    fn p1_1_parse_event_line_rejects_duplicate_keys_both_orders() {
        let started_then_disc = CodexAppServerTransport::parse_event_line(
            r#"{"event":"thread.started","thread_id":"th-1","event":"disconnected","reason":"bye"}"#,
        );
        assert!(
            started_then_disc.is_err(),
            "duplicate event (started then disconnected) must fail closed: {started_then_disc:?}"
        );
        assert!(
            started_then_disc
                .unwrap_err()
                .to_string()
                .contains("duplicate JSON key"),
            "named duplicate-key refuse"
        );

        let disc_then_started = CodexAppServerTransport::parse_event_line(
            r#"{"event":"disconnected","thread_id":"th-q1a","reason":"peer-died","event":"thread.started"}"#,
        );
        assert!(
            disc_then_started.is_err(),
            "duplicate event (disconnected then started) must fail closed: {disc_then_started:?}"
        );

        // Mid-session: protocol error must disconnect and refuse later work.
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-q1a".into()),
        });
        session.mark_transport_closed("protocol-error");
        let err = session.serve_request("probe").expect_err("after spoof");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - R4 P1-2 nested duplicate keys fail closed (EX-411a-fix3).
    // mutant: drop recursion into Object/Array in reject_duplicate_json_keys
    #[test]
    fn p1_r4_parse_event_line_rejects_nested_duplicate_keys() {
        let nested_object = CodexAppServerTransport::parse_event_line(
            r#"{"event":"thread.started","thread_id":"th-nested-obj","meta":{"event":"disconnected","event":"thread.started"}}"#,
        );
        assert!(
            nested_object.is_err(),
            "duplicate key inside nested object must fail closed: {nested_object:?}"
        );
        assert!(
            nested_object
                .unwrap_err()
                .to_string()
                .contains("duplicate JSON key"),
            "nested object duplicate-key refuse"
        );

        let nested_array = CodexAppServerTransport::parse_event_line(
            r#"{"event":"thread.started","thread_id":"th-nested-arr","items":[{"k":1,"k":2}]}"#,
        );
        assert!(
            nested_array.is_err(),
            "duplicate key inside nested array object must fail closed: {nested_array:?}"
        );
        assert!(
            nested_array
                .unwrap_err()
                .to_string()
                .contains("duplicate JSON key"),
            "nested array duplicate-key refuse"
        );
    }

    // traceability: untraced - P1-2 group kill when leader exits leaving grandchild (EX-411a-fix2; CP12-01, CP12-02, B4).
    // mutant: gate kill_process_group_once on still_alive / skip child.kill on Unix / instant leader-exit assert without bounded wait / single-shot kill -0 without bounded reap wait
    #[test]
    fn p1_2_shutdown_kills_grandchild_after_leader_exits() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-411a-p12-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let _cleanup = StubCleanup(dir.clone());
        let stub = dir.join("q4_grandchild_orphan.sh");
        let pid_file = dir.join("grandchild.pid");
        let pid_tmp = dir.join("grandchild.pid.tmp");
        stub_writer::write_executable_stub(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-q4\"}}'\nprintf '%s\\n' '{{\"event\":\"disconnected\",\"thread_id\":\"th-q4\",\"reason\":\"bye\"}}'\nsleep 30 &\nprintf '%s\\n' \"$!\" > '{}' && mv '{}' '{}'\nsleep 0.3\nexit 0\n",
                pid_tmp.display(),
                pid_tmp.display(),
                pid_file.display()
            ),
        )
        .expect("write stub");
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        let _ = transport.try_read_event(Duration::from_secs(2));
        // Wait until the leader has written the grandchild pid.
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_none()
            && Instant::now() < deadline
        {
            let _ = transport.child_alive();
            std::thread::sleep(Duration::from_millis(20));
        }
        let grandchild: u32 = std::fs::read_to_string(&pid_file)
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid");
        // Leader should be gone; wait bounded (up to 5 s, polling) before asserting (CP12-01).
        // Without the fix this would skip group kill.
        let leader_exit_deadline = Instant::now() + Duration::from_secs(5);
        while transport.child_alive() && Instant::now() < leader_exit_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !transport.child_alive(),
            "leader must have exited before shutdown"
        );
        transport.shutdown();
        #[cfg(unix)]
        {
            assert!(
                p1_2_grandchild_gone(grandchild),
                "grandchild {grandchild} must be dead after shutdown"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Checks whether the killed grandchild pid has exited and been reaped, polling with a bounded wait
    /// so async SIGKILL delivery and PID 1 zombie reaping under CI load cannot cause a spurious `kill -0` hit.
    #[cfg(unix)]
    fn p1_2_grandchild_gone(pid: u32) -> bool {
        pgown_wait_gone(pid)
    }

    // traceability: untraced - B4 regression control for p1_2_shutdown_kills_grandchild_after_leader_exits zombie-reap race (Refs #1259).
    // mutant: replace bounded poll in p1_2_grandchild_gone with single-shot kill -0 (fails on delayed zombie reap) or always return true (fails on live survivor).
    #[cfg(unix)]
    #[test]
    fn p1_2_reap_wait_handles_delayed_zombie_reap_and_rejects_live_survivor() {
        // 1. Delayed zombie reap (mirrors PID 1 taking >0 ms to reap a SIGKILLed orphan under CI load).
        let mut zombie = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn short child");
        let zombie_pid = zombie.id();
        // Wait until the child has actually become a zombie (state Z) so it is dead but unreaped.
        let z_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < z_deadline {
            let out = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &zombie_pid.to_string()])
                .output()
                .expect("ps");
            let stat = String::from_utf8_lossy(&out.stdout);
            if stat.trim().starts_with('Z') {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            pgown_pid_exists(zombie_pid),
            "control: an unreaped zombie still answers kill -0"
        );
        let reaper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let _ = zombie.wait();
        });
        let gone = p1_2_grandchild_gone(zombie_pid);
        reaper.join().expect("reaper thread");
        assert!(
            gone,
            "p1_2_grandchild_gone must poll past delayed zombie reaping instead of failing on single-shot kill -0"
        );

        // 2. Truly live survivor must still be rejected by bounded polling.
        let mut live = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn live sleeper");
        let live_pid = live.id();
        let falsely_gone = pgown_wait_gone_within(live_pid, Duration::from_millis(120));
        let _ = live.kill();
        let _ = live.wait();
        assert!(
            !falsely_gone,
            "bounded reap wait must return false while a live process survives"
        );
    }

    // traceability: untraced - B1 transport-closed refuse (EX-411a-fix).
    #[test]
    fn session_transport_closed_refuses_later_requests() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-eof".into()),
        });
        session.mark_transport_closed("pipe-closed");
        let err = session.serve_request("probe").expect_err("after eof");
        assert_eq!(err.reason, "thread-disconnected");
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-revive".into()),
        });
        let err = session.serve_request("probe").expect_err("no revive");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - R411A-02 session refuse matrix (EX-411a).
    #[test]
    fn session_refuses_before_register_and_after_disconnect() {
        let mut session = CodexAppServerSession::new();
        let err = session.serve_request("probe").expect_err("unregistered");
        assert_eq!(err.reason, "thread-not-registered");
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-9".into()),
        });
        let err = session
            .serve_request("probe")
            .expect_err("idle needs approval");
        assert_eq!(err.reason, "approval-missing");
        session.ingest(CodexEvent::Disconnected {
            thread_id: CodexThreadId("th-9".into()),
            reason: "peer".into(),
        });
        let err = session.serve_request("probe").expect_err("disconnected");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - R411B approval appear / accept / reject / unapproved (EX-411b).
    #[test]
    fn session_streams_approval_accept_reject_and_refuses_unapproved() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-b".into()),
        });
        let pending = match session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-b".into()),
            request_id: "req-9".into(),
            category: "filesystem".into(),
            intent: "touch".into(),
            scope: String::new(),
            permission_mode: String::new(),
        }) {
            CodexAppServerIngest::ApprovalPending(r) => r,
            other => panic!("expected pending, got {other:?}"),
        };
        assert_eq!(pending.request_id, "req-9");
        assert_eq!(session.status(), AgentThreadStatus::WaitingForApproval);
        let err = session.serve_request("probe").expect_err("while pending");
        assert_eq!(err.reason, "approval-pending");
        match session.ingest(CodexEvent::ToolCallStarted {
            thread_id: CodexThreadId("th-b".into()),
            tool_name: "write".into(),
            call_id: "c1".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "approval-pending");
            }
            other => panic!("expected unapproved refuse, got {other:?}"),
        }
        session.reject_pending("no").expect("reject");
        assert_eq!(session.status(), AgentThreadStatus::Failed);
        assert!(session.pending_approval().is_none());
        assert_eq!(
            session.mutations_applied(),
            0,
            "reject must not mutate the document"
        );

        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-b2".into()),
        });
        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-b2".into()),
            request_id: "req-ok".into(),
            category: "cmd".into(),
            intent: "echo".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        session.accept_pending().expect("accept");
        assert_eq!(session.status(), AgentThreadStatus::Running);
        assert_eq!(
            session.mutations_applied(),
            0,
            "accept alone must not apply a document mutation"
        );
        session.serve_request("probe").expect("resumed");
    }

    // traceability: untraced - R411C revision-safe mutation authorize matrix (EX-411c).
    #[test]
    fn session_authorized_mutation_match_and_refuse_stale_unapproved_disconnected() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-c".into()),
        });
        assert_eq!(
            session.authorize_mutation(0, 0, "x").unwrap_err().reason,
            "unapproved"
        );

        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-c".into()),
            request_id: "req-c".into(),
            category: "edit".into(),
            intent: "insert".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        assert_eq!(
            session.authorize_mutation(0, 0, "x").unwrap_err().reason,
            "approval-pending"
        );
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-c".into()),
            expected_revision: 0,
            text: "x".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "approval-pending");
            }
            other => panic!("expected unapproved refuse, got {other:?}"),
        }

        session.accept_pending().expect("accept");
        assert_eq!(
            session.authorize_mutation(0, 0, "").unwrap_err().reason,
            "malformed"
        );
        assert_eq!(
            session.authorize_mutation(9, 0, "x").unwrap_err().reason,
            "revision-conflict"
        );
        session.authorize_mutation(0, 0, "x").expect("match");
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-c".into()),
            expected_revision: 0,
            text: "x".into(),
        }) {
            CodexAppServerIngest::MutationPending(req) => {
                assert_eq!(req.expected_revision, 0);
                assert_eq!(req.text, "x");
            }
            other => panic!("expected mutation pending, got {other:?}"),
        }
        // P1-2: second mutation.apply while one is pending must not overwrite.
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-c".into()),
            expected_revision: 0,
            text: "overwrite".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "mutation-already-pending");
            }
            other => panic!("expected mutation-already-pending, got {other:?}"),
        }
        let req = session.take_pending_mutation().expect("pending");
        assert_eq!(req.text, "x", "first pending mutation preserved");
        session
            .authorize_mutation(req.expected_revision, 0, &req.text)
            .expect("authorized");
        session.note_mutation_applied();
        assert_eq!(session.mutations_applied(), 1);
        assert_eq!(session.status(), AgentThreadStatus::Idle);

        // P1-2: no second mutation without a fresh approval.
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-c".into()),
            expected_revision: 1,
            text: "second".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "unapproved");
            }
            other => panic!("expected unapproved after budget consumed, got {other:?}"),
        }

        session.ingest(CodexEvent::Disconnected {
            thread_id: CodexThreadId("th-c".into()),
            reason: "bye".into(),
        });
        assert_eq!(
            session.authorize_mutation(1, 1, "y").unwrap_err().reason,
            "thread-disconnected"
        );
    }

    // traceability: untraced - R2 P1-2 one approval one mutation + no overwrite (EX-411c-fix).
    // mutant: allow second MutationApply while pending_mutation is Some / skip Idle after note
    #[test]
    fn p1_2_one_approval_one_mutation_refuses_second_and_overwrite() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-p12".into()),
        });
        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-p12".into()),
            request_id: "req-p12".into(),
            category: "edit".into(),
            intent: "ins".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        session.accept_pending().expect("accept");
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-p12".into()),
            expected_revision: 0,
            text: "FIRST\n".into(),
        }) {
            CodexAppServerIngest::MutationPending(req) => assert_eq!(req.text, "FIRST\n"),
            other => panic!("expected first pending, got {other:?}"),
        }
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-p12".into()),
            expected_revision: 0,
            text: "SECOND\n".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "mutation-already-pending");
            }
            other => panic!("expected overwrite refuse, got {other:?}"),
        }
        let req = session.take_pending_mutation().expect("first");
        session
            .authorize_mutation(req.expected_revision, 0, &req.text)
            .expect("auth");
        session.note_mutation_applied();
        match session.ingest(CodexEvent::MutationApply {
            thread_id: CodexThreadId("th-p12".into()),
            expected_revision: 1,
            text: "THIRD\n".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "unapproved");
            }
            other => panic!("expected unapproved reuse refuse, got {other:?}"),
        }
    }

    // traceability: untraced - R2 P3 residual-2 malformed expected_revision (EX-411c-fix).
    #[test]
    fn p3_r2_mutation_apply_rejects_missing_or_invalid_expected_revision() {
        let missing = CodexAppServerTransport::parse_event_line(
            r#"{"event":"mutation.apply","thread_id":"th-1","text":"x"}"#,
        );
        assert!(
            missing.is_err(),
            "missing expected_revision must fail closed: {missing:?}"
        );
        let bad = CodexAppServerTransport::parse_event_line(
            r#"{"event":"mutation.apply","thread_id":"th-1","expected_revision":"not-a-u64","text":"x"}"#,
        );
        assert!(
            bad.is_err(),
            "invalid expected_revision must fail closed: {bad:?}"
        );
    }

    // traceability: untraced - R411B-05 disconnect mid-approval (EX-411b).
    #[test]
    fn session_disconnect_mid_approval_refuses_later_requests() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-x".into()),
        });
        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-x".into()),
            request_id: "req-x".into(),
            category: "fs".into(),
            intent: "x".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        session.ingest(CodexEvent::Disconnected {
            thread_id: CodexThreadId("th-x".into()),
            reason: "drop".into(),
        });
        assert!(session.pending_approval().is_none());
        let err = session.serve_request("later").expect_err("disconnected");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - P2-1 approval overlay shows thread/category/intent/scope/mode (EX-411b-fix).
    // mutant: omit thread or render empty scope/permission_mode without "not supplied"
    #[test]
    fn p2_1_approval_overlay_shows_thread_category_intent_scope_and_mode() {
        let full = ApprovalRequest {
            request_id: "req-ui".into(),
            thread_id: CodexThreadId("th-ui".into()),
            category: "filesystem".into(),
            intent: "touch /tmp/a".into(),
            scope: "workspace".into(),
            permission_mode: "sandbox".into(),
        };
        let lines = format_approval_overlay_lines(&full);
        let joined = lines.join("\n");
        for needle in [
            "thread th-ui",
            "category filesystem",
            "intent touch /tmp/a",
            "scope workspace",
            "permission_mode sandbox",
            "request req-ui",
        ] {
            assert!(joined.contains(needle), "missing {needle} in {joined}");
        }
        let sparse = ApprovalRequest {
            request_id: "req-sparse".into(),
            thread_id: CodexThreadId("th-s".into()),
            category: "cmd".into(),
            intent: "echo".into(),
            scope: String::new(),
            permission_mode: String::new(),
        };
        let sparse_lines = format_approval_overlay_lines(&sparse).join("\n");
        assert!(
            sparse_lines.contains("scope not supplied"),
            "empty scope must say not supplied: {sparse_lines}"
        );
        assert!(
            sparse_lines.contains("permission_mode not supplied"),
            "empty permission_mode must say not supplied: {sparse_lines}"
        );
    }

    // traceability: untraced - P2-2 decision written to stdin before local accept (EX-411b-fix).
    // mutant: accept_pending without write_approval_decision / emit ACCEPTED on closed stdin
    #[test]
    fn p2_2_write_approval_decision_reaches_child_stdin_before_accept() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-411b-p22-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let _cleanup = StubCleanup(dir.clone());
        let stub = dir.join("stdin-reader");
        let captured = dir.join("decision.txt");
        stub_writer::write_executable_stub(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-w\"}}'\nIFS= read -r line\nprintf '%s\\n' \"$line\" > '{}'\nwhile :; do sleep 1; done\n",
                captured.display()
            ),
        )
        .expect("write stub");
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        transport
            .write_approval_decision("req-w", true)
            .expect("write decision");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !captured.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let body = std::fs::read_to_string(&captured).expect("captured decision");
        assert!(
            body.contains(r#""response":"approval.decision""#)
                && body.contains(r#""request_id":"req-w""#)
                && body.contains(r#""decision":"accept""#),
            "unexpected decision line: {body}"
        );
        // Closed stdin must fail closed (no silent local-only success path).
        transport.shutdown();
        let err = transport
            .write_approval_decision("req-w", true)
            .expect_err("stdin closed");
        assert!(
            err.to_string().contains("stdin") || err.to_string().contains("write"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - AUD-APPROVAL1-01/02 the approval reply is one JSON line whatever the peer request id holds.
    // mutant: restore the format! line (id spliced between quotes) or drop the JSON encoder
    #[test]
    fn aud_approval1_hostile_request_ids_round_trip_in_one_json_line() {
        let ids = [
            "quo\"te",
            "back\\slash",
            "new\nline",
            "x\",\"decision\":\"accept",
            "all\"\\\n\r\t",
        ];
        for id in ids {
            let dir = crate::test_tmp::temp_dir().join(format!(
                "aud-approval1-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("tmpdir");
            let _cleanup = StubCleanup(dir.clone());
            let stub = dir.join("stdin-reader");
            let captured = dir.join("decision.txt");
            let drained = dir.join("decision.drained");
            stub_writer::write_executable_stub(
                &stub,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-h\"}}'\n: > '{cap}'\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> '{cap}'; done\n: > '{done}'\n",
                    cap = captured.display(),
                    done = drained.display()
                ),
            )
            .expect("write stub");
            let mut transport = spawn_test_stub(&stub).expect("spawn");
            let started = transport
                .try_read_event(Duration::from_secs(2))
                .expect("read")
                .expect("thread.started");
            assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
            transport
                .write_approval_decision(id, false)
                .expect("write decision");
            // Close the child's stdin and wait for its explicit drain marker (it writes it after reading EOF), so the capture
            // holds every line the child ever received: no fixed sleep, no snapshot of a half-run child.
            drop(transport.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(30);
            while !drained.exists() {
                assert!(
                    Instant::now() < deadline,
                    "id {id:?}: the child never reported reading EOF on stdin"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let body = std::fs::read_to_string(&captured).expect("captured decision");
            transport.shutdown();
            let lines: Vec<&str> = body.lines().collect();
            assert_eq!(
                lines.len(),
                1,
                "id {id:?}: the reply must be exactly one line, got {body:?}"
            );
            let parsed = JsonValue::parse(lines[0])
                .unwrap_or_else(|err| panic!("id {id:?}: reply is not JSON ({err:?}): {body:?}"));
            assert_eq!(
                parsed.get("request_id").and_then(JsonValue::as_str),
                Some(id),
                "id {id:?}: request_id must round-trip: {body:?}"
            );
            assert_eq!(
                parsed.get("decision").and_then(JsonValue::as_str),
                Some("reject"),
                "id {id:?}: a peer id must not change the decision: {body:?}"
            );
            assert_eq!(
                parsed.get("response").and_then(JsonValue::as_str),
                Some("approval.decision")
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    // traceability: untraced - P2-4 action/serve gated on matching approval (EX-411b-fix).
    // mutant: allow serve_request while Idle or after reject; Note ToolCallStarted without approval
    #[test]
    fn p2_4_action_and_serve_require_matching_approval() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-a".into()),
        });
        match session.ingest(CodexEvent::ToolCallStarted {
            thread_id: CodexThreadId("th-a".into()),
            tool_name: "write".into(),
            call_id: "c0".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "approval-missing");
            }
            other => panic!("no-approval tool must refuse, got {other:?}"),
        }
        let err = session.serve_request("probe").expect_err("idle");
        assert_eq!(err.reason, "approval-missing");

        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-a".into()),
            request_id: "req-a".into(),
            category: "fs".into(),
            intent: "x".into(),
            scope: "workspace".into(),
            permission_mode: "default".into(),
        });
        session.reject_pending("no").expect("reject");
        match session.ingest(CodexEvent::ToolCallStarted {
            thread_id: CodexThreadId("th-a".into()),
            tool_name: "write".into(),
            call_id: "c1".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "approval-rejected");
            }
            other => panic!("after reject must refuse, got {other:?}"),
        }
        let err = session.serve_request("probe").expect_err("rejected");
        assert_eq!(err.reason, "approval-rejected");

        // Fresh session: only matching accept authorizes.
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-b".into()),
        });
        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-b".into()),
            request_id: "req-b".into(),
            category: "fs".into(),
            intent: "y".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        session.accept_pending().expect("accept");
        match session.ingest(CodexEvent::ToolCallStarted {
            thread_id: CodexThreadId("th-b".into()),
            tool_name: "write".into(),
            call_id: "c2".into(),
        }) {
            CodexAppServerIngest::Noted => {}
            other => panic!("after matching accept must note, got {other:?}"),
        }
        session.serve_request("probe").expect("authorized");
    }

    // traceability: untraced - P2-5 transport error clears pending and refuses (EX-411b-fix).
    // mutant: leave pending visible after mark_transport_closed
    #[test]
    fn p2_5_transport_closed_clears_pending_and_refuses() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-t".into()),
        });
        session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-t".into()),
            request_id: "req-t".into(),
            category: "fs".into(),
            intent: "x".into(),
            scope: String::new(),
            permission_mode: String::new(),
        });
        assert!(session.pending_approval().is_some());
        session.mark_transport_closed("protocol-error");
        assert!(session.pending_approval().is_none());
        assert!(session.is_disconnected());
        let err = session
            .serve_request("later")
            .expect_err("after transport close");
        assert_eq!(err.reason, "thread-disconnected");
        let err = session.accept_pending().expect_err("no stale accept");
        assert_eq!(err.reason, "thread-disconnected");
    }

    // traceability: untraced - P2-6 events bound to registered thread only (EX-411b-fix).
    // mutant: retarget on ThreadStarted th-b, or auto-register from ApprovalRequested
    #[test]
    fn p2_6_foreign_thread_events_do_not_retarget_session() {
        let mut session = CodexAppServerSession::new();
        session.ingest(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-a".into()),
        });
        assert_eq!(
            session.registered_thread().map(|t| t.0.as_str()),
            Some("th-a")
        );
        assert!(matches!(
            session.ingest(CodexEvent::ThreadStarted {
                thread_id: CodexThreadId("th-b".into()),
            }),
            CodexAppServerIngest::Noted
        ));
        assert_eq!(
            session.registered_thread().map(|t| t.0.as_str()),
            Some("th-a"),
            "must not retarget"
        );
        match session.ingest(CodexEvent::Disconnected {
            thread_id: CodexThreadId("th-b".into()),
            reason: "bye".into(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "thread-mismatch");
            }
            other => panic!("foreign disconnect must mismatch, got {other:?}"),
        }
        assert!(!session.is_disconnected());
        match session.ingest(CodexEvent::TurnStarted {
            thread_id: CodexThreadId("th-b".into()),
            turn_id: CodexTurnId("tu-b".into()),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "thread-mismatch");
            }
            other => panic!("foreign turn must mismatch, got {other:?}"),
        }
        match session.ingest(CodexEvent::ApprovalRequested {
            thread_id: CodexThreadId("th-b".into()),
            request_id: "req-b".into(),
            category: "fs".into(),
            intent: "x".into(),
            scope: String::new(),
            permission_mode: String::new(),
        }) {
            CodexAppServerIngest::UnapprovedRefused { reason, .. } => {
                assert_eq!(reason, "thread-mismatch");
            }
            other => panic!("foreign approval must mismatch, got {other:?}"),
        }
        assert!(session.pending_approval().is_none());
        assert_eq!(
            session.registered_thread().map(|t| t.0.as_str()),
            Some("th-a")
        );
    }

    // --- IPC-PGROUP-OWN1 (#411): the handle owns and ends its process group ---

    /// A private stub app server: prints `thread.started`, starts a grandchild that ignores TERM and HUP,
    /// records its pid, then waits. Returns (dir, stub path, grandchild pid file).
    #[cfg(unix)]
    fn pgown_stub(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "ex-pgown1-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let stub = dir.join("pgown_stub.sh");
        let pid_file = dir.join("grandchild.pid");
        stub_writer::write_executable_stub(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-pg\"}}'\n( trap '' TERM HUP; exec sleep 30 ) &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        )
        .expect("write stub");
        (dir, stub, pid_file)
    }

    /// Reads the grandchild pid once the stub has written it (bounded).
    #[cfg(unix)]
    fn pgown_grandchild_pid(pid_file: &std::path::Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pid) = std::fs::read_to_string(pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "stub never wrote the grandchild pid"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether `pid` still exists, by `kill -0` (a zombie still counts as existing, so callers reap or poll).
    #[cfg(unix)]
    fn pgown_pid_exists(pid: u32) -> bool {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    /// Polls until `pid` is gone within `timeout`; the answer is by pid, the poll only bounds how long the kernel may take to reap.
    #[cfg(unix)]
    fn pgown_wait_gone_within(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while pgown_pid_exists(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Polls until `pid` is gone; the answer is by pid, the poll only bounds how long the kernel may take to reap.
    #[cfg(unix)]
    fn pgown_wait_gone(pid: u32) -> bool {
        pgown_wait_gone_within(pid, Duration::from_secs(5))
    }

    // traceability: untraced - IPCPGOWN1-01 dropping an un-shut-down handle ends the whole group (EX-411).
    // mutant: remove `impl Drop for CodexAppServerTransport`, or make it skip the group end.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_01_dropped_handle_ends_leader_and_grandchild() {
        let (dir, stub, pid_file) = pgown_stub("drop");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let leader = transport.child.id();
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        let grandchild = pgown_grandchild_pid(&pid_file);
        assert!(
            pgown_pid_exists(grandchild),
            "control: the grandchild runs before the drop"
        );
        drop(transport);
        assert!(
            pgown_wait_gone(grandchild),
            "grandchild {grandchild} must be gone after the drop"
        );
        assert!(
            pgown_wait_gone(leader),
            "leader {leader} must be gone after the drop"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A diagnostics sink the test can read back after the transport is gone.
    #[cfg(unix)]
    #[derive(Clone, Default)]
    struct SharedSink(Arc<std::sync::Mutex<Vec<u8>>>);

    #[cfg(unix)]
    impl Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    impl SharedSink {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
                .into_owned()
        }
    }

    /// A stub whose leader exits at once, leaving a TERM/HUP-ignoring grandchild in the group.
    #[cfg(unix)]
    fn pgown_orphan_stub(
        tag: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let (dir, _stub, pid_file) = pgown_stub(tag);
        let stub = dir.join("pgown_orphan_stub.sh");
        stub_writer::write_executable_stub(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-pg\"}}'\n( trap '' TERM HUP; exec sleep 30 ) &\necho $! > '{}'\nexit 0\n",
                pid_file.display()
            ),
        )
        .expect("write stub");
        (dir, stub, pid_file)
    }

    // traceability: untraced - IPCPGOWN1-02 the early end and the final end spend the group exactly once between them (EX-411).
    // mutant: drop the pgroup_killed check so a second end signals again.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_02_group_is_ended_once_across_early_and_final_ends() {
        let (dir, stub, _pid_file) = pgown_stub("once");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let expected = transport.child.id();
        let mut calls = Vec::new();
        let mut counter = |pgid: u32| {
            calls.push(pgid);
            GroupKill::Ended
        };
        transport.end_group_early_with(&mut counter);
        transport.end_group_early_with(&mut counter);
        transport.end_group_final_with(&mut counter);
        assert_eq!(
            calls,
            vec![expected],
            "exactly one signal, to the spawned group"
        );
        // The signaller above was a counter, so the real stub group still runs: end it for real.
        assert!(matches!(
            kill_group_with_bin_kill(expected),
            GroupKill::Ended | GroupKill::Gone
        ));
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-03 a gone group is success and other failures are reported, never a panic (EX-411).
    // mutant: panic when the group is already gone, or discard a non-ESRCH failure.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_03_gone_group_is_silent_and_other_failures_are_reported() {
        // A real group that has already exited and been reaped: the classifier must say Gone.
        let mut gone = Command::new("/bin/sh");
        gone.args(["-c", "exit 0"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        {
            use std::os::unix::process::CommandExt;
            gone.process_group(0);
        }
        let mut child = gone.spawn().expect("spawn short-lived group");
        let pgid = child.id();
        child.wait().expect("reap");
        assert_eq!(kill_group_with_bin_kill(pgid), GroupKill::Gone);

        let (dir, stub, _pid_file) = pgown_stub("err");
        let _cleanup = StubCleanup(dir.clone());
        let mut attempts = 0;
        let mut transport = spawn_test_stub_with(&stub, || {
            attempts += 1;
            if attempts == 1 {
                Err(test_stub_spawn_error(&stub, "Text file busy (os error 26)"))
            } else {
                CodexAppServerTransport::spawn(&stub, &[])
            }
        })
        .expect("spawn after injected busy error");
        assert_eq!(attempts, 2);
        let leader = transport.child.id();
        transport.end_group_early_with(&mut |_| GroupKill::Gone);
        assert_eq!(transport.group_kill_error(), None, "ESRCH is silent");
        let sink = SharedSink::default();
        transport.diag = Box::new(sink.clone());
        assert!(matches!(
            kill_group_with_bin_kill(leader),
            GroupKill::Ended | GroupKill::Gone
        ));
        drop(transport);
        assert_eq!(sink.text(), "", "a gone group writes nothing");

        let mut transport = spawn_test_stub(&stub).expect("spawn");
        transport
            .end_group_early_with(&mut |_| GroupKill::Failed("operation not permitted".into()));
        let reported = transport.group_kill_error().expect("a failure is kept");
        assert!(reported.contains("operation not permitted"), "{reported}");
        drop(transport); // the final end really ends the group and must not panic
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-04 only the spawned group is signalled, never group 0 or 1 or an unspawned handle (EX-411).
    // mutant: signal -1 or the wrong pgid, or drop the `pgid > 1` guard.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_04_only_the_spawned_group_is_signalled() {
        // A spawn that fails creates no handle, so nothing can signal anything.
        let missing = crate::test_tmp::temp_dir().join("ex-pgown1-no-such-program");
        assert!(CodexAppServerTransport::spawn(&missing, &[]).is_err());

        let (dir, stub, _pid_file) = pgown_stub("pgid");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let leader = transport.child.id();
        assert_eq!(
            transport.pgid,
            Some(leader),
            "the pgid is the spawned child's own id"
        );
        for bad in [None, Some(0), Some(1)] {
            transport.pgroup_killed = false;
            transport.early_tried = false;
            transport.pgid = bad;
            let mut signalled = Vec::new();
            transport.end_group_early_with(&mut |pgid| {
                signalled.push(pgid);
                GroupKill::Ended
            });
            assert!(
                signalled.is_empty(),
                "pgid {bad:?} must never be signalled: {signalled:?}"
            );
        }
        transport.pgid = Some(leader);
        transport.pgroup_killed = false;
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-07 a direct Drop still gets its retry: one failed attempt, then the group ends and nothing is reported (EX-411, hostile R4 P2-2).
    // mutant: Drop makes a single attempt.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_05_direct_drop_retries_a_failed_end_silently() {
        let (dir, stub, pid_file) = pgown_stub("retry");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        let grandchild = pgown_grandchild_pid(&pid_file);
        let sink = SharedSink::default();
        transport.diag = Box::new(sink.clone());
        transport.inject_group_end_failures = 1;
        drop(transport); // no shutdown first: the final end owns two attempts
        assert!(
            pgown_wait_gone(grandchild),
            "the retry must end the TERM/HUP-ignoring grandchild {grandchild}"
        );
        assert_eq!(sink.text(), "", "a recovered retry reports nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-07 early ends (poll ticks, explicit shutdowns) never spend the final budget (EX-411, hostile R4 P2-2).
    // mutant: every child_alive / shutdown call spends from the same two-attempt budget.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_06_early_ends_do_not_spend_the_final_budget() {
        let (dir, stub, pid_file) = pgown_orphan_stub("early");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        let grandchild = pgown_grandchild_pid(&pid_file);
        let sink = SharedSink::default();
        transport.diag = Box::new(sink.clone());
        // /bin/kill fails for the next two real attempts: the poll ticks and the explicit shutdowns below meet them.
        transport.inject_group_end_failures = 2;
        let deadline = Instant::now() + Duration::from_secs(5);
        while transport.child_alive() {
            assert!(Instant::now() < deadline, "the stub leader never exited");
            std::thread::sleep(Duration::from_millis(10));
        }
        for _ in 0..3 {
            let _ = transport.child_alive();
            transport.shutdown();
        }
        assert!(
            pgown_pid_exists(grandchild),
            "control: the early ends failed, so the orphan still runs"
        );
        assert_eq!(
            transport.group_end_attempts, 0,
            "no early end spends the final budget"
        );
        drop(transport);
        assert!(
            pgown_wait_gone(grandchild),
            "Drop's own two attempts must end the orphan {grandchild}"
        );
        assert_eq!(
            sink.text(),
            "",
            "the final end recovered, so nothing is reported"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-08 the failure line is written exactly once, only when the final attempt fails, on a direct Drop too (EX-411, hostile R4 P2-3).
    // mutant: write the line on every end call, or never write it.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_07_failure_line_is_written_once_when_the_final_end_fails() {
        let (dir, stub, pid_file) = pgown_stub("report");
        let _cleanup = StubCleanup(dir.clone());
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let started = transport
            .try_read_event(Duration::from_secs(2))
            .expect("read")
            .expect("thread.started");
        assert!(matches!(started, CodexEvent::ThreadStarted { .. }));
        let grandchild = pgown_grandchild_pid(&pid_file);
        let leader = transport.child.id();
        let sink = SharedSink::default();
        transport.diag = Box::new(sink.clone());
        transport.inject_group_end_failures = 6;
        for _ in 0..3 {
            transport.shutdown();
        }
        assert_eq!(sink.text(), "", "early ends never report");
        drop(transport);
        let text = sink.text();
        assert_eq!(
            text.lines().count(),
            1,
            "exactly one line for one transport: {text:?}"
        );
        assert!(
            text.starts_with(
                "editxr: CODEX_APP_SERVER_GROUP_END_FAILED detail=cannot end process group"
            ),
            "{text:?}"
        );
        // The injected failures kept the real group alive: end it for real.
        assert!(matches!(
            kill_group_with_bin_kill(leader),
            GroupKill::Ended | GroupKill::Gone
        ));
        assert!(pgown_wait_gone(grandchild));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-03 a failed signal is Gone only when the group is provably empty (exit status and ps columns, not message text).
    // mutant: treat every failed signal as Gone.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_08_failed_signal_is_gone_only_when_the_group_is_provably_empty() {
        assert_eq!(classify_failed_end(Some(false), "x"), GroupKill::Gone);
        assert_eq!(
            classify_failed_end(Some(true), "not permitted"),
            GroupKill::Failed("not permitted".into())
        );
        assert!(matches!(
            classify_failed_end(None, "x"),
            GroupKill::Failed(reason) if reason.contains("unknown")
        ));
        // The real probe sees a live group and does not see an unused id.
        let mut own = Command::new("/bin/sleep");
        own.arg("5").stdout(Stdio::null()).stderr(Stdio::null());
        {
            use std::os::unix::process::CommandExt;
            own.process_group(0);
        }
        let mut child = own.spawn().expect("spawn sleeper group");
        assert_eq!(pgroup_has_members(child.id()), Some(true));
        child.kill().expect("end sleeper");
        child.wait().expect("reap sleeper");
        assert_eq!(pgroup_has_members(child.id()), Some(false));
    }

    // traceability: untraced - IPCPGOWN1-06 a group of unreaped zombies is gone, and a clean exit never reports (EX-411, hostile R4 P2-1).
    // mutant: count a zombie as a live group member, or do not reap an exited leader before signalling.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_09_zombie_only_group_is_gone_and_a_clean_exit_never_reports() {
        // A leader that exited and is NOT reaped yet: ps shows it as a zombie, and /bin/kill answers EPERM on macOS.
        let mut zombie = Command::new("/bin/sh");
        zombie
            .args(["-c", "exit 0"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        {
            use std::os::unix::process::CommandExt;
            zombie.process_group(0);
        }
        let mut child = zombie.spawn().expect("spawn");
        let pgid = child.id();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pgroup_has_members(pgid) != Some(false) {
            assert!(
                Instant::now() < deadline,
                "the zombie group never counted as gone"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            kill_group_with_bin_kill(pgid),
            GroupKill::Gone,
            "zombies only: gone, not failed"
        );
        child.wait().expect("reap");

        // The same through the transport: a stub that exits cleanly, then shutdown() BEFORE any wait.
        let (dir, _stub, _pid_file) = pgown_stub("zombie");
        let _cleanup = StubCleanup(dir.clone());
        let stub = dir.join("pgown_clean_exit.sh");
        stub_writer::write_executable_stub(&stub, "#!/bin/sh\nexit 0\n").expect("write stub");
        let mut transport = spawn_test_stub(&stub).expect("spawn");
        let sink = SharedSink::default();
        transport.diag = Box::new(sink.clone());
        std::thread::sleep(Duration::from_millis(300));
        transport.shutdown();
        assert_eq!(
            transport.group_kill_error(),
            None,
            "a cleanly exited group is not a failure"
        );
        drop(transport);
        assert_eq!(sink.text(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - IPCPGOWN1-03/06 Linux-semantics classifier: a reaped or zombie-only group reads Gone even if /bin/kill exits 0, and negative PGIDs follow `--` (EX-411, PR 1022 ubuntu fix).
    // mutant: drop the `members_before == Some(false)` check (Linux zero-exit reaped group becomes Ended) or drop `--` before `-<pgid>`.
    #[cfg(unix)]
    #[test]
    fn ipcpgown1_10_reaped_or_zombie_group_reads_gone_on_linux_zero_exit_and_uses_option_terminator(
    ) {
        // Linux semantics: /bin/kill may exit 0 when the group has already been reaped or holds only zombies.
        assert_eq!(
            classify_group_kill(
                Some(false),
                true,
                || panic!("members_after must not run on zero exit"),
                || panic!("failure_detail must not run on zero exit"),
            ),
            GroupKill::Gone
        );

        // Live group with zero exit still classifies as Ended (never collapsed into Gone).
        assert_eq!(
            classify_group_kill(
                Some(true),
                true,
                || panic!("members_after must not run on zero exit"),
                || panic!("failure_detail must not run on zero exit"),
            ),
            GroupKill::Ended
        );

        // Unreadable pre-probe with zero exit classifies as Ended rather than spuriously Gone or Failed.
        assert_eq!(
            classify_group_kill(
                None,
                true,
                || panic!("members_after must not run on zero exit"),
                || panic!("failure_detail must not run on zero exit"),
            ),
            GroupKill::Ended
        );

        // Race: live before signal, exited before kill ran (ESRCH) -> members_after decides Gone.
        assert_eq!(
            classify_group_kill(Some(true), false, || Some(false), || "esrch".to_string()),
            GroupKill::Gone
        );

        // Real failure on a live group (EPERM) stays Failed.
        assert_eq!(
            classify_group_kill(
                Some(true),
                false,
                || Some(true),
                || "operation not permitted".to_string(),
            ),
            GroupKill::Failed("operation not permitted".to_string())
        );

        // Post-signal probe remains authoritative fail-closed on non-zero exit even if pre-probe was false.
        assert_eq!(
            classify_group_kill(
                Some(false),
                false,
                || Some(true),
                || "operation not permitted".to_string(),
            ),
            GroupKill::Failed("operation not permitted".to_string())
        );
        assert!(matches!(
            classify_group_kill(Some(false), false, || None, || "failed".to_string()),
            GroupKill::Failed(reason) if reason.contains("unknown")
        ));

        // POSIX `--` terminator precedes the negative PGID so Linux /bin/kill never parses `-<pgid>` as a flag.
        let args = bin_kill_group_args(50445);
        assert_eq!(
            args,
            [
                "-s".to_string(),
                "KILL".to_string(),
                "--".to_string(),
                "-50445".to_string(),
            ]
        );
    }
}
