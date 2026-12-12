//! Protocol Schema Registry (F-046).
//!
//! Enforces:
//! - F-046-UBI-01: Canonical source, workspace identity, capability policy, revision checks,
//!   and single-writer reducer are preserved.
//! - F-046-UNW-01: Invalid or out-of-bounds protocol requests are rejected atomically with
//!   typed errors without partial mutation.
//! - Protocol version 1.0 schema constraints and operations from `docs/protocol/operations.json`
//!   and `docs/protocol/editor-control-service.schema.json`.

use std::collections::{HashMap, HashSet};

use crate::capability::EditorCapability;
use crate::json::JsonValue;
use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

/// Maximum allowed single request payload in bytes (1 MiB).
pub const MAX_REQUEST_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Maximum allowed unpaged response in bytes (4 MiB).
pub const MAX_UNPAGED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum allowed operations in a single mutation request (256).
pub const MAX_OPERATIONS_PER_REQUEST: usize = 256;

/// Minimum workspace ID length in bytes (1).
pub const MIN_WORKSPACE_ID_BYTES: usize = 1;

/// Maximum workspace ID length in bytes (256).
pub const MAX_WORKSPACE_ID_BYTES: usize = 256;

/// Minimum stable block ID length in bytes (1).
pub const MIN_BLOCK_ID_BYTES: usize = 1;

/// Maximum stable block ID length in bytes (128).
pub const MAX_BLOCK_ID_BYTES: usize = 128;

/// Maximum cursor length in bytes (1024).
pub const MAX_CURSOR_BYTES: usize = 1024;

/// Minimum page size (1).
pub const MIN_PAGE_SIZE: usize = 1;

/// Maximum page size (500).
pub const MAX_PAGE_SIZE: usize = 500;

/// Default page size (100).
pub const DEFAULT_PAGE_SIZE: usize = 100;

/// Metadata for a registered protocol operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationDescriptor {
    /// Name of the operation.
    pub name: &'static str,
    /// Whether this operation mutates canonical document state.
    pub mutation: bool,
    /// Required capability to invoke this operation.
    pub capability: EditorCapability,
    /// Name of revision field if checked, e.g. "expected_revision" or "since_revision".
    pub revision_field: Option<&'static str>,
    /// Human-readable result description.
    pub result_description: &'static str,
}

/// Validated mutation request summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMutationRequest {
    /// Bound workspace ID.
    pub workspace_id: String,
    /// Expected buffer revision for optimistic concurrency.
    pub expected_revision: u64,
    /// Number of valid operations in the request.
    pub operation_count: usize,
}

/// Protocol Schema Registry for validating requests and inspecting operation contracts (F-046).
#[derive(Debug, Clone)]
pub struct ProtocolSchemaRegistry {
    operations: HashMap<&'static str, OperationDescriptor>,
}

impl Default for ProtocolSchemaRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProtocolSchemaRegistry {
    /// Creates a new protocol schema registry populated with all normative operations
    /// from `docs/protocol/operations.json`.
    #[must_use]
    pub fn new() -> Self {
        let mut operations = HashMap::new();

        let ops = [
            OperationDescriptor {
                name: "editor_info",
                mutation: false,
                capability: EditorCapability::READ_DOCUMENT,
                revision_field: None,
                result_description: "editor/workspace/document/revision/capabilities",
            },
            OperationDescriptor {
                name: "document_outline",
                mutation: false,
                capability: EditorCapability::READ_STRUCTURE,
                revision_field: None,
                result_description: "paged heading/block summary + revision",
            },
            OperationDescriptor {
                name: "document_get_block",
                mutation: false,
                capability: EditorCapability::READ_DOCUMENT,
                revision_field: None,
                result_description: "source/semantic representation + revision",
            },
            OperationDescriptor {
                name: "document_get_neighborhood",
                mutation: false,
                capability: EditorCapability::READ_DOCUMENT,
                revision_field: None,
                result_description: "bounded neighborhood + truncation metadata + revision",
            },
            OperationDescriptor {
                name: "document_get_range",
                mutation: false,
                capability: EditorCapability::READ_DOCUMENT,
                revision_field: None,
                result_description: "bounded source + revision",
            },
            OperationDescriptor {
                name: "document_changes_since",
                mutation: false,
                capability: EditorCapability::READ_STRUCTURE,
                revision_field: Some("since_revision"),
                result_description: "changed/invalidated block IDs + current revision",
            },
            OperationDescriptor {
                name: "document_validate",
                mutation: false,
                capability: EditorCapability::READ_DIAGNOSTICS,
                revision_field: None,
                result_description: "bounded diagnostics + revision",
            },
            OperationDescriptor {
                name: "editor_focus_block",
                mutation: false,
                capability: EditorCapability::NAVIGATE_EDITOR,
                revision_field: None,
                result_description: "viewport/cursor result",
            },
            OperationDescriptor {
                name: "editor_jump_to_heading",
                mutation: false,
                capability: EditorCapability::NAVIGATE_EDITOR,
                revision_field: None,
                result_description: "resolved block/viewport",
            },
            OperationDescriptor {
                name: "document_apply_transaction",
                mutation: true,
                capability: EditorCapability::APPLY_TRANSACTION,
                revision_field: Some("expected_revision"),
                result_description: "transaction ID + previous/new revision + changed blocks",
            },
            OperationDescriptor {
                name: "document_propose_transaction",
                mutation: false,
                capability: EditorCapability::PROPOSE_TRANSACTION,
                revision_field: Some("expected_revision"),
                result_description: "proposal ID + validation state",
            },
            OperationDescriptor {
                name: "document_dispatch_intent",
                mutation: false,
                capability: EditorCapability::READ_DOCUMENT,
                revision_field: None,
                result_description: "target operation + confidence + proposed structural transform",
            },
            OperationDescriptor {
                name: "git_status",
                mutation: false,
                capability: EditorCapability::READ_GIT_STATE,
                revision_field: None,
                result_description: "local Git/worktree state",
            },
        ];

        for op in ops {
            operations.insert(op.name, op);
        }

        Self { operations }
    }

    /// Looks up operation metadata by name.
    #[must_use]
    pub fn get_operation(&self, name: &str) -> Option<&OperationDescriptor> {
        self.operations.get(name)
    }

    /// Returns whether the operation mutates canonical document state.
    #[must_use]
    pub fn is_mutation(&self, name: &str) -> bool {
        self.operations.get(name).is_some_and(|op| op.mutation)
    }

    /// Returns the required capability for an operation.
    #[must_use]
    pub fn required_capability(&self, name: &str) -> Option<EditorCapability> {
        self.operations.get(name).map(|op| op.capability)
    }

    /// Returns the total number of registered protocol operations.
    #[must_use]
    pub fn operation_count(&self) -> usize {
        self.operations.len()
    }

    /// Validates raw payload byte length against the 1 MiB request bound.
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` with `ResourceLimit` if payload exceeds 1 MiB.
    pub fn validate_payload_size(&self, len_bytes: usize) -> Result<(), ProtocolError> {
        if len_bytes > MAX_REQUEST_PAYLOAD_BYTES {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                format!(
                    "request payload size ({len_bytes} bytes) exceeds limit of {MAX_REQUEST_PAYLOAD_BYTES} bytes"
                ),
            ));
        }
        Ok(())
    }

    /// Validates workspace ID bounds (1..256 bytes).
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` if length is invalid.
    pub fn validate_workspace_id(&self, workspace_id: &str) -> Result<(), ProtocolError> {
        let len = workspace_id.len();
        if !(MIN_WORKSPACE_ID_BYTES..=MAX_WORKSPACE_ID_BYTES).contains(&len) {
            return Err(ProtocolError::invalid_params(format!(
                "workspace_id length must be between {MIN_WORKSPACE_ID_BYTES} and {MAX_WORKSPACE_ID_BYTES} bytes; got {len}"
            )));
        }
        Ok(())
    }

    /// Validates stable block ID bounds (1..128 bytes).
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` if length is invalid.
    pub fn validate_block_id(&self, block_id: &str) -> Result<(), ProtocolError> {
        let len = block_id.len();
        if !(MIN_BLOCK_ID_BYTES..=MAX_BLOCK_ID_BYTES).contains(&len) {
            return Err(ProtocolError::invalid_params(format!(
                "stable_block_id length must be between {MIN_BLOCK_ID_BYTES} and {MAX_BLOCK_ID_BYTES} bytes; got {len}"
            )));
        }
        Ok(())
    }

    /// Validates page size bounds (1..500).
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` if page size is out of bounds.
    pub fn validate_page_size(&self, page_size: usize) -> Result<(), ProtocolError> {
        if !(MIN_PAGE_SIZE..=MAX_PAGE_SIZE).contains(&page_size) {
            return Err(ProtocolError::invalid_params(format!(
                "page_size must be between {MIN_PAGE_SIZE} and {MAX_PAGE_SIZE}; got {page_size}"
            )));
        }
        Ok(())
    }

    /// Validates cursor byte length (<= 1024 bytes).
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` if cursor exceeds maximum allowed length.
    pub fn validate_cursor(&self, cursor: &str) -> Result<(), ProtocolError> {
        if cursor.len() > MAX_CURSOR_BYTES {
            return Err(ProtocolError::invalid_params(format!(
                "cursor length exceeds {MAX_CURSOR_BYTES} bytes limit"
            )));
        }
        Ok(())
    }

    /// Validates a MutationRequest according to `docs/protocol/editor-control-service.schema.json`.
    ///
    /// Enforces:
    /// - Unique immediate `MutationRequest` and `EditOperation` property names.
    /// - `additionalProperties: false` (no unexpected fields).
    /// - `workspace_id`: valid string (1..256 bytes).
    /// - `expected_revision`: valid unsigned 64-bit integer.
    /// - `operations`: array of 1..256 valid edit operations, each with `additionalProperties: false`.
    ///
    /// # Errors
    ///
    /// Returns `ProtocolError` if validation fails.
    pub fn validate_mutation_request(
        &self,
        json: &JsonValue,
    ) -> Result<ValidatedMutationRequest, ProtocolError> {
        let pairs = json.as_object().ok_or_else(|| {
            ProtocolError::invalid_request("MutationRequest must be a JSON object")
        })?;

        Self::check_unique_keys(pairs, "MutationRequest")?;

        // additionalProperties: false
        let allowed_keys = ["workspace_id", "expected_revision", "operations"];
        for (k, _) in pairs {
            if !allowed_keys.contains(&k.as_str()) {
                return Err(ProtocolError::invalid_params(format!(
                    "unexpected property in MutationRequest: {k:?} (additionalProperties is false)"
                )));
            }
        }

        // Required field: workspace_id
        let ws_val = json.get("workspace_id").ok_or_else(|| {
            ProtocolError::invalid_params("missing required field 'workspace_id'")
        })?;
        let ws_str = ws_val
            .as_str()
            .ok_or_else(|| ProtocolError::invalid_params("'workspace_id' must be a string"))?;
        self.validate_workspace_id(ws_str)?;

        // Required field: expected_revision
        let rev_val = json.get("expected_revision").ok_or_else(|| {
            ProtocolError::invalid_params("missing required field 'expected_revision'")
        })?;
        let expected_rev = rev_val.as_u64().ok_or_else(|| {
            ProtocolError::invalid_params(
                "'expected_revision' must be a non-negative 64-bit integer",
            )
        })?;

        // Required field: operations
        let ops_val = json
            .get("operations")
            .ok_or_else(|| ProtocolError::invalid_params("missing required field 'operations'"))?;
        let ops_arr = ops_val
            .as_array()
            .ok_or_else(|| ProtocolError::invalid_params("'operations' must be an array"))?;

        if ops_arr.is_empty() {
            return Err(ProtocolError::invalid_params(
                "'operations' array must contain at least 1 operation",
            ));
        }

        if ops_arr.len() > MAX_OPERATIONS_PER_REQUEST {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                format!(
                    "'operations' count ({}) exceeds maximum limit of {}",
                    ops_arr.len(),
                    MAX_OPERATIONS_PER_REQUEST
                ),
            ));
        }

        // Validate each operation
        for (idx, op_val) in ops_arr.iter().enumerate() {
            Self::validate_edit_operation(op_val, idx)?;
        }

        Ok(ValidatedMutationRequest {
            workspace_id: ws_str.to_string(),
            expected_revision: expected_rev,
            operation_count: ops_arr.len(),
        })
    }

    /// Validates an individual EditOperation schema and ensures `additionalProperties: false`.
    fn validate_edit_operation(val: &JsonValue, idx: usize) -> Result<(), ProtocolError> {
        let op_obj = val.as_object().ok_or_else(|| {
            ProtocolError::invalid_params(format!("operation at index {idx} must be a JSON object"))
        })?;

        Self::check_unique_keys(op_obj, &format!("EditOperation at index {idx}"))?;

        let op_name = val.get("op").and_then(JsonValue::as_str).ok_or_else(|| {
            ProtocolError::invalid_params(format!(
                "operation at index {idx} missing required string field 'op'"
            ))
        })?;

        match op_name {
            "replace_range" => {
                let allowed = ["op", "start", "end", "start_anchor", "end_anchor", "text"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "replace_range")?;
                if val.get("text").and_then(JsonValue::as_str).is_none() {
                    return Err(ProtocolError::invalid_params(format!(
                        "operation {idx} (replace_range) missing string field 'text'"
                    )));
                }
                Self::validate_range_endpoint(
                    val,
                    "start",
                    Some("start_anchor"),
                    idx,
                    "replace_range",
                )?;
                Self::validate_range_endpoint(
                    val,
                    "end",
                    Some("end_anchor"),
                    idx,
                    "replace_range",
                )?;
            }
            "insert_text" => {
                let allowed = ["op", "at", "text"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "insert_text")?;
                if val.get("text").and_then(JsonValue::as_str).is_none() {
                    return Err(ProtocolError::invalid_params(format!(
                        "operation {idx} (insert_text) missing string field 'text'"
                    )));
                }
                Self::validate_anchor_field(val.get("at"), "at", idx, "insert_text")?;
            }
            "delete_range" => {
                let allowed = ["op", "start", "end"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "delete_range")?;
                Self::validate_anchor_field(val.get("start"), "start", idx, "delete_range")?;
                Self::validate_anchor_field(val.get("end"), "end", idx, "delete_range")?;
            }
            "set_block_kind" => {
                let allowed = ["op", "block_id", "kind"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "set_block_kind")?;
            }
            "insert_block" => {
                let allowed = ["op", "relation", "block_id", "markdown"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "insert_block")?;
            }
            "delete_block" => {
                let allowed = ["op", "block_id"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "delete_block")?;
            }
            "table_insert_row" => {
                let allowed = ["op", "table_id", "after_row"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "table_insert_row")?;
            }
            "table_delete_row" => {
                let allowed = ["op", "table_id", "row"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "table_delete_row")?;
            }
            "table_insert_column" => {
                let allowed = ["op", "table_id", "after_column"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "table_insert_column")?;
            }
            "table_delete_column" => {
                let allowed = ["op", "table_id", "column"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "table_delete_column")?;
            }
            "table_set_cell" => {
                let allowed = ["op", "table_id", "row", "column", "content"];
                Self::check_allowed_keys(op_obj, &allowed, idx, "table_set_cell")?;
            }
            unknown => {
                return Err(ProtocolError::invalid_params(format!(
                    "operation at index {idx} has unknown op type: {unknown:?}"
                )));
            }
        }

        Ok(())
    }

    fn validate_range_endpoint(
        val: &JsonValue,
        canonical: &str,
        legacy: Option<&str>,
        idx: usize,
        op_name: &str,
    ) -> Result<(), ProtocolError> {
        let canonical_val = val.get(canonical);
        let legacy_val = legacy.and_then(|k| val.get(k));
        if canonical_val.is_none() && legacy_val.is_none() {
            return Err(ProtocolError::invalid_params(format!(
                "operation {idx} ({op_name}) field '{canonical}' is required"
            )));
        }
        if let Some(c) = canonical_val {
            Self::validate_anchor_field(Some(c), canonical, idx, op_name)?;
        }
        if let Some((k, l)) = legacy.zip(legacy_val) {
            Self::validate_anchor_field(Some(l), k, idx, op_name)?;
        }
        Ok(())
    }

    /// Validates a required canonical `AnchorRef` object or retained legacy scalar-string anchor
    /// without echoing caller-supplied values in error diagnostics.
    fn validate_anchor_field(
        value: Option<&JsonValue>,
        field: &str,
        idx: usize,
        op_name: &str,
    ) -> Result<(), ProtocolError> {
        let invalid = |reason: &str| {
            ProtocolError::invalid_params(format!(
                "operation {idx} ({op_name}) field '{field}' {reason}"
            ))
        };
        let value = value.ok_or_else(|| invalid("is required"))?;
        if value.as_str().is_some() {
            return Ok(());
        }
        let members = value
            .as_object()
            .ok_or_else(|| invalid("must be an AnchorRef object"))?;
        Self::check_unique_keys(members, &format!("AnchorRef '{field}' at operation {idx}"))?;
        for (key, _) in members {
            if key != "anchor_id" && key != "affinity" {
                return Err(invalid(
                    "contains an unexpected property (additionalProperties is false)",
                ));
            }
        }
        let anchor_id = value
            .get("anchor_id")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| invalid("requires string 'anchor_id'"))?;
        if !(MIN_BLOCK_ID_BYTES..=MAX_BLOCK_ID_BYTES).contains(&anchor_id.len()) {
            return Err(invalid(
                "'anchor_id' length must be between 1 and 128 bytes",
            ));
        }
        match value.get("affinity").and_then(JsonValue::as_str) {
            Some("before" | "after") => Ok(()),
            _ => Err(invalid("requires 'affinity' to be 'before' or 'after'")),
        }
    }

    // Mutation envelope, EditOperation, and canonical AnchorRef objects reject duplicate property names.
    fn check_unique_keys(
        pairs: &[(String, JsonValue)],
        context: &str,
    ) -> Result<(), ProtocolError> {
        let mut seen = HashSet::new();
        for (key, _) in pairs {
            if !seen.insert(key.as_str()) {
                return Err(ProtocolError::invalid_params(format!(
                    "duplicate property {key:?} in {context}"
                )));
            }
        }
        Ok(())
    }

    fn check_allowed_keys(
        pairs: &[(String, JsonValue)],
        allowed: &[&str],
        idx: usize,
        op_name: &str,
    ) -> Result<(), ProtocolError> {
        for (k, _) in pairs {
            if !allowed.contains(&k.as_str()) {
                return Err(ProtocolError::invalid_params(format!(
                    "operation {idx} ({op_name}) has unexpected property {k:?} (additionalProperties is false)"
                )));
            }
        }
        Ok(())
    }
}
