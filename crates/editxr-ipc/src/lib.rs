//! `editxr-ipc`
//!
//! Local JSON-RPC 2.0 IPC and the native MCP control plane (spec §19, §19A).
//!
//! **This unit delivers transport and lifecycle only.** Framing (§19.2), bounds
//! (§19.3), the transport abstraction (§19A.7) and the two ordered lifecycle
//! sequences (§19A.9). There is no editor capability here: no tool surface, no
//! document read, no transaction. Those are the read and write surfaces, and
//! they land in their own units on top of this one.
//!
//! # Prohibitions at this scaffold boundary
//!
//! This unit has no edit path, second Rope, parser or projection. That is a
//! source observation, not a structural guarantee about future code. The
//! dependency-direction checker rejects edges from this crate to
//! `editxr-projection`, but cannot reject an inline
//! reimplementation. `editxr-document` is a permitted dependency, so it
//! cannot rule out a second Rope either. Queue and revision prohibitions
//! become reachable only when a write surface exists and must be proved there.
//! A concrete [`transport::McpHandler`] also remains responsible for not
//! owning editor state; generic `H` does not enforce that requirement.
//!
//! # No external dependency, deliberately
//!
//! §19.2's framing is a length prefix over an opaque payload, and this unit
//! stops at the frame boundary. Deciding that the payload is JSON — and taking
//! the dependency and ADR that implies — belongs to the unit that first needs
//! to read one. Taking it here would mean an ADR arguing for a parser this unit
//! never calls.
//!
//! # Threading
//!
//! [`frame`] and [`transport`] spawn nothing, block on nothing and perform no
//! IO. [`transport::LocalTransport`] turns bytes into bytes. That is the same
//! choice `editxr-testkit`'s golden harness makes in taking a frame value
//! rather than a terminal, and for the same reason: a transport that needs a
//! socket can only be tested by having one.
//!
//! The IO loop that supplies those bytes is `listener` (unix only): one
//! acceptor thread and at most `max_connections` connection threads, none of
//! which holds editor state. They reach the editor only through a bounded
//! channel of validated requests that the editor reduces on its own thread.

#![allow(
    clippy::cast_possible_truncation,
    clippy::match_same_arms,
    clippy::unnecessary_wraps,
    clippy::redundant_closure_for_method_calls,
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::doc_markdown,
    clippy::manual_let_else,
    clippy::unused_self,
    clippy::elidable_lifetime_names,
    clippy::uninlined_format_args,
    clippy::format_push_string,
    clippy::map_unwrap_or,
    clippy::cast_lossless,
    clippy::single_match_else
)]

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-ipc";

pub mod a2a;
pub mod audit;
#[cfg(unix)]
mod authentication;
pub mod brokerage;
pub mod capability;
pub mod claude;
pub mod codex;
pub mod collision;
pub mod copilot;
pub mod frame;
pub mod json;
pub mod lifecycle;
pub mod limits;
#[cfg(unix)]
pub mod listener;
pub mod ndjson;
pub mod permission;
pub mod proposal;
pub mod protocol;
pub mod schema_registry;
pub mod server;
pub mod service;
pub mod session;
pub mod socket;
pub mod stop;
pub mod transport;

pub use a2a::{
    A2aArtifact, A2aBoundaryManager, A2aSkill, A2aTask, A2aTaskStatus, AgentCard, AgentTaskBinding,
    MAX_A2A_ARTIFACT_BYTES,
};
pub use audit::{
    AgentApprovalRequest, AgentAuditManager, ApprovalStatus, AuditCategory, AuditError,
    AuditEventInput, AuditRecord, RetentionPolicy,
};
pub use brokerage::{
    BlockLookupResult, ChangesSinceResponse, ContextBroker, ContextCompleteness, ContextDescriptor,
    NeighborhoodResponse, OutlineResponse,
};
pub use capability::{AgentRole, CapabilityPolicy, EditorCapability};
pub use claude::{
    append_extension, ClaudeCodeAdapter, ClaudeDoctor, ClaudeDoctorCheckItem, ClaudeDoctorReport,
    ClaudeMcpProfile, ClaudeMcpProfileError, ClaudeOperation, ClaudePermissionError,
    ClaudePermissionProfile, ClaudeProgressReport, ClaudeSessionMetadata, NormalizedTaskResult,
};
pub use codex::{
    approval_field_display, format_approval_overlay_lines, write_app_server_line,
    AgentThreadStatus, AppServerMutationRequest, ApprovalBridge, ApprovalDecision, ApprovalRequest,
    CodexAppServerIngest, CodexAppServerRefuse, CodexAppServerSession, CodexAppServerTransport,
    CodexEvent, CodexHarnessAdapter, CodexProtocolVersion, CodexThreadId, CodexThreadState,
    CodexTurnId, MAX_AUTO_REGISTERED_THREADS, SUPPORTED_CODEX_PROTOCOL_VERSION,
};
pub use collision::{
    ClaimContention, ClaimId, ClaimResult, CollisionArbitrator, CollisionMetadata, IntentClaim,
    ProgressThrottler, QueuedRequest, RequestPriority, SoftClaimManager,
};
pub use copilot::{
    sanitize_denial_reason, ConfigMergeError, CopilotAgentTemplateKind, CopilotConfigManager,
    CopilotEnterprisePolicy, CopilotIntegrationAdapter, CopilotPolicyError,
};
pub use json::{JsonError, JsonValue};
#[cfg(unix)]
pub use listener::{IpcHandle, IpcListener, IpcRequest, ShutdownReport};
pub use ndjson::{encode_line, LineDecoder, NdjsonError};
pub use permission::{
    AgentOperation, AgentPermissionProfile, CapabilityIntersection, PermissionEngine, ScopeRule,
};
pub use proposal::{AgentProposal, ProposalDiff, ProposalId, ProposalManager, ProposalStatus};
pub use protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
pub use schema_registry::{
    OperationDescriptor, ProtocolSchemaRegistry, ValidatedMutationRequest, DEFAULT_PAGE_SIZE,
    MAX_BLOCK_ID_BYTES, MAX_CURSOR_BYTES, MAX_OPERATIONS_PER_REQUEST, MAX_PAGE_SIZE,
    MAX_REQUEST_PAYLOAD_BYTES, MAX_UNPAGED_RESPONSE_BYTES, MAX_WORKSPACE_ID_BYTES,
    MIN_BLOCK_ID_BYTES, MIN_PAGE_SIZE, MIN_WORKSPACE_ID_BYTES,
};
pub use server::McpServer;
pub use service::{
    BlockResult, CoreControlService, EditorControlService, EditorInfoResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, MutationResult, OutlineHeading, OutlineResult,
};
pub use session::{ClientSession, ConcurrentSessionManager, SessionError};
#[cfg(unix)]
pub use socket::BoundSocket;
pub use socket::{determine_socket_path, SocketEndpoint};
pub use stop::{AgentCancellationHandle, GlobalStopController, StopSummary};

#[cfg(test)]
mod frame_tests;

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod transport_tests;

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;
