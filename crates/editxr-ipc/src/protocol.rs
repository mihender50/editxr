//! Protocol definitions, error codes, and JSON-RPC message helpers (spec §19, §19A).
//!
//! Aligned with:
//! - `docs/protocol/error-codes.json`
//! - `docs/protocol/mcp-resources.json`
//! - `docs/protocol/operations.json`

use core::fmt;

use crate::json::{escape_string_into, JsonValue};

/// Protocol version advertised in initialize and headers.
pub const PROTOCOL_VERSION: &str = "1.0";

/// MCP protocol version.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// All application error codes from `docs/protocol/error-codes.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApplicationErrorCode {
    /// 1001: Revision conflict (expected != actual).
    RevisionConflict = 1001,
    /// 1002: Workspace mismatch (workspace_id mismatch).
    WorkspaceMismatch = 1002,
    /// 1003: Capability denied (role or policy denies operation).
    CapabilityDenied = 1003,
    /// 1004: Invalid anchor (anchor not found or invalid).
    InvalidAnchor = 1004,
    /// 1005: Conflict modal active.
    ConflictModalActive = 1005,
    /// 1006: Resource limit exceeded (any size, count, or rate limit, e.g. payload > 1 MiB, ops/ranges > 256, or rate/snapshot cap).
    ResourceLimit = 1006,
    /// 1007: Read-only document or session.
    ReadOnly = 1007,
    /// 1008: Protocol version unsupported.
    ProtocolVersionUnsupported = 1008,
    /// 1009: Proposal invalidated.
    ProposalInvalidated = 1009,
    /// 1010: Agent mutations stopped by user.
    AgentMutationsStopped = 1010,
}

impl ApplicationErrorCode {
    /// Returns the numerical code.
    pub const fn code(self) -> i64 {
        self as i64
    }

    /// Returns standard symbol name.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::RevisionConflict => "REVISION_CONFLICT",
            Self::WorkspaceMismatch => "WORKSPACE_MISMATCH",
            Self::CapabilityDenied => "CAPABILITY_DENIED",
            Self::InvalidAnchor => "INVALID_ANCHOR",
            Self::ConflictModalActive => "CONFLICT_MODAL_ACTIVE",
            Self::ResourceLimit => "RESOURCE_LIMIT",
            Self::ReadOnly => "READ_ONLY",
            Self::ProtocolVersionUnsupported => "PROTOCOL_VERSION_UNSUPPORTED",
            Self::ProposalInvalidated => "PROPOSAL_INVALIDATED",
            Self::AgentMutationsStopped => "AGENT_MUTATIONS_STOPPED",
        }
    }
}

/// Standard JSON-RPC 2.0 error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum JsonRpcErrorCode {
    /// -32700: Parse error (invalid JSON).
    ParseError = -32700,
    /// -32600: Invalid Request (not a valid Request object).
    InvalidRequest = -32600,
    /// -32601: Method not found.
    MethodNotFound = -32601,
    /// -32602: Invalid params.
    InvalidParams = -32602,
    /// -32603: Internal error.
    InternalError = -32603,
}

impl JsonRpcErrorCode {
    /// Returns numerical code.
    pub const fn code(self) -> i64 {
        self as i64
    }

    /// Returns standard symbol name.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::ParseError => "PARSE_ERROR",
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::MethodNotFound => "METHOD_NOT_FOUND",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::InternalError => "INTERNAL_ERROR",
        }
    }
}

/// Unified error code for application or JSON-RPC errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// Application domain error (1001-1010).
    Application(ApplicationErrorCode),
    /// JSON-RPC transport/dispatch error (-32700 to -32603).
    JsonRpc(JsonRpcErrorCode),
    /// Custom error code.
    Custom(i64),
}

impl ErrorCode {
    /// Returns integer code.
    pub fn code(self) -> i64 {
        match self {
            Self::Application(app) => app.code(),
            Self::JsonRpc(rpc) => rpc.code(),
            Self::Custom(c) => c,
        }
    }

    /// Returns standard symbol name if recognized.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Application(app) => app.symbol(),
            Self::JsonRpc(rpc) => rpc.symbol(),
            Self::Custom(_) => "CUSTOM_ERROR",
        }
    }
}

/// A structured protocol error.
#[derive(Debug, Clone, PartialEq)]
pub struct ProtocolError {
    /// Error code.
    pub code: ErrorCode,
    /// Human-readable message.
    pub message: String,
    /// Optional structured data payload.
    pub data: Option<JsonValue>,
}

impl ProtocolError {
    /// Creates a new protocol error.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Attaches structured diagnostic data.
    #[must_use]
    pub fn with_data(mut self, data: JsonValue) -> Self {
        self.data = Some(data);
        self
    }

    /// Predefined helper for 1001 REVISION_CONFLICT.
    pub fn revision_conflict(expected: u64, actual: u64) -> Self {
        Self::new(
            ErrorCode::Application(ApplicationErrorCode::RevisionConflict),
            "REVISION_CONFLICT",
        )
        .with_data(JsonValue::Object(vec![
            (
                "expected_revision".to_string(),
                JsonValue::Number(expected as f64),
            ),
            (
                "actual_revision".to_string(),
                JsonValue::Number(actual as f64),
            ),
        ]))
    }

    /// Predefined helper for 1002 WORKSPACE_MISMATCH.
    pub fn workspace_mismatch(expected: impl Into<String>, actual: impl Into<String>) -> Self {
        Self::new(
            ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch),
            "WORKSPACE_MISMATCH",
        )
        .with_data(JsonValue::Object(vec![
            (
                "expected_workspace".to_string(),
                JsonValue::String(expected.into()),
            ),
            (
                "actual_workspace".to_string(),
                JsonValue::String(actual.into()),
            ),
        ]))
    }

    /// Predefined helper for 1003 CAPABILITY_DENIED.
    pub fn capability_denied(op: impl Into<String>, capability: impl Into<String>) -> Self {
        Self::new(
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
            "CAPABILITY_DENIED",
        )
        .with_data(JsonValue::Object(vec![
            ("operation".to_string(), JsonValue::String(op.into())),
            (
                "required_capability".to_string(),
                JsonValue::String(capability.into()),
            ),
        ]))
    }

    /// Predefined helper for 1010 AGENT_MUTATIONS_STOPPED.
    pub fn agent_mutations_stopped() -> Self {
        Self::new(
            ErrorCode::Application(ApplicationErrorCode::AgentMutationsStopped),
            "AGENT_MUTATIONS_STOPPED",
        )
    }

    /// Predefined helper for -32700 PARSE_ERROR.
    pub fn parse_error(detail: impl Into<String>) -> Self {
        Self::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::ParseError),
            detail.into(),
        )
    }

    /// Predefined helper for -32600 INVALID_REQUEST.
    pub fn invalid_request(detail: impl Into<String>) -> Self {
        Self::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidRequest),
            detail.into(),
        )
    }

    /// Predefined helper for -32601 METHOD_NOT_FOUND.
    pub fn method_not_found(method: impl Into<String>) -> Self {
        let m = method.into();
        Self::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::MethodNotFound),
            format!("method {m:?} not found"),
        )
    }

    /// Predefined helper for -32602 INVALID_PARAMS.
    pub fn invalid_params(detail: impl Into<String>) -> Self {
        Self::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams),
            detail.into(),
        )
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.symbol(), self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// Serializes a JSON-RPC 2.0 success response.
pub fn jsonrpc_success(id: Option<&JsonValue>, result: &JsonValue) -> String {
    let mut out = String::new();
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    match id {
        Some(id_val) => out.push_str(&id_val.serialize()),
        None => out.push_str("null"),
    }
    out.push_str(",\"result\":");
    out.push_str(&result.serialize());
    out.push('}');
    out
}

/// Serializes a JSON-RPC 2.0 error response.
pub fn jsonrpc_error(id: Option<&JsonValue>, error: &ProtocolError) -> String {
    let mut out = String::new();
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    match id {
        Some(id_val) => out.push_str(&id_val.serialize()),
        None => out.push_str("null"),
    }
    out.push_str(",\"error\":{\"code\":");
    out.push_str(&error.code.code().to_string());
    out.push_str(",\"message\":");
    escape_string_into(&error.message, &mut out);
    if let Some(data) = &error.data {
        out.push_str(",\"data\":");
        out.push_str(&data.serialize());
    }
    out.push_str("}}");
    out
}

/// Serializes an MCP tool call response in MCP standard shape.
pub fn mcp_tool_result(id: Option<&JsonValue>, text: &str, is_error: bool) -> String {
    let mut out = String::new();
    out.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
    match id {
        Some(id_val) => out.push_str(&id_val.serialize()),
        None => out.push_str("null"),
    }
    out.push_str(",\"result\":{\"content\":[{\"type\":\"text\",\"text\":");
    escape_string_into(text, &mut out);
    out.push_str("}],\"isError\":");
    out.push_str(if is_error { "true" } else { "false" });
    out.push_str("}}");
    out
}

/// Normative MCP resource URIs from `docs/protocol/mcp-resources.json`.
pub mod resources {
    /// Editor overview and configuration.
    pub const EDITOR: &str = "editxr://editor";
    /// Full active document source.
    pub const DOCUMENT: &str = "editxr://document";
    /// Document headings outline.
    pub const OUTLINE: &str = "editxr://document/outline";
    /// Active selection.
    pub const SELECTION: &str = "editxr://document/selection";
    /// Git and worktree status.
    pub const GIT_STATUS: &str = "editxr://git/status";
    /// Document diagnostics.
    pub const DIAGNOSTICS: &str = "editxr://diagnostics";
    /// Prefix for individual block resources.
    pub const BLOCK_PREFIX: &str = "editxr://document/block/";

    /// Returns a nonempty opaque block ID consisting of one raw path segment.
    /// Delimiters, whitespace and controls are refused, without decoding or trimming.
    pub fn parse_block_uri(uri: &str) -> Option<&str> {
        let block_id = uri.strip_prefix(BLOCK_PREFIX)?;
        if !block_id.is_empty()
            && !block_id
                .chars()
                .any(|c| matches!(c, '/' | '?' | '#') || c.is_whitespace() || c.is_control())
        {
            Some(block_id)
        } else {
            None
        }
    }
}
