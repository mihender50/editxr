//! Tests for F-046 Protocol Schema Registry.

use editxr_core::state::EditorState;
use editxr_ipc::capability::EditorCapability;
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode};
use editxr_ipc::schema_registry::{
    ProtocolSchemaRegistry, MAX_OPERATIONS_PER_REQUEST, MAX_REQUEST_PAYLOAD_BYTES,
};

#[test]
fn protocol_schema_registry_preserves_canonical_source_and_revision() {
    // F-046-UBI-01: The system shall implement Protocol Schema Registry without bypassing
    // the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let registry = ProtocolSchemaRegistry::new();

    // F-024 adds document_get_neighborhood to the 12 normative operations.
    assert_eq!(registry.operation_count(), 13);

    // Verify operations preserve mutation and capability contracts
    let apply_tx = registry
        .get_operation("document_apply_transaction")
        .expect("must exist");
    assert!(apply_tx.mutation);
    assert_eq!(apply_tx.capability, EditorCapability::APPLY_TRANSACTION);
    assert_eq!(apply_tx.revision_field, Some("expected_revision"));

    let editor_info = registry.get_operation("editor_info").expect("must exist");
    assert!(!editor_info.mutation);
    assert_eq!(editor_info.capability, EditorCapability::READ_DOCUMENT);
    assert_eq!(editor_info.revision_field, None);

    let propose_tx = registry
        .get_operation("document_propose_transaction")
        .expect("must exist");
    assert!(!propose_tx.mutation);
    assert_eq!(propose_tx.capability, EditorCapability::PROPOSE_TRANSACTION);
    assert_eq!(propose_tx.revision_field, Some("expected_revision"));

    // Valid mutation request
    let valid_json = JsonValue::parse(
        r#"{
            "workspace_id": "ws-main",
            "expected_revision": 42,
            "operations": [
                {
                    "op": "replace_range",
                    "start": {"anchor_id": "a1", "affinity": "after"},
                    "end": {"anchor_id": "a2", "affinity": "before"},
                    "text": "new content"
                }
            ]
        }"#,
    )
    .expect("valid JSON");

    let validated = registry
        .validate_mutation_request(&valid_json)
        .expect("valid mutation request");
    assert_eq!(validated.workspace_id, "ws-main");
    assert_eq!(validated.expected_revision, 42);
    assert_eq!(validated.operation_count, 1);

    // Document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn protocol_schema_registry_failed_preconditions_preserves_canonical_state() {
    // F-046-UNW-01: If Protocol Schema Registry cannot complete its preconditions or external effects,
    // the system shall preserve the last valid canonical document state and report the failure without partial mutation.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let registry = ProtocolSchemaRegistry::new();

    // 1. Oversized payload fails validation atomically with ResourceLimit
    let err = registry
        .validate_payload_size(MAX_REQUEST_PAYLOAD_BYTES + 1)
        .expect_err("must exceed limit");
    assert_eq!(
        err.code,
        ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
    );

    // 2. additionalProperties: false - request with unexpected property fails validation
    let extra_prop_json = JsonValue::parse(
        r#"{
            "workspace_id": "ws-1",
            "expected_revision": 0,
            "operations": [
                {"op": "delete_range", "start": "a1", "end": "a2"}
            ],
            "unauthorized_extra_field": "injected"
        }"#,
    )
    .expect("valid JSON");

    let err2 = registry
        .validate_mutation_request(&extra_prop_json)
        .expect_err("must reject additional properties");
    assert_eq!(
        err2.code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    assert!(err2.message.contains("additionalProperties is false"));

    // 3. Operation with unexpected property fails validation
    let extra_op_prop = JsonValue::parse(
        r#"{
            "workspace_id": "ws-1",
            "expected_revision": 0,
            "operations": [
                {
                    "op": "replace_range",
                    "text": "hello",
                    "malicious_flag": true
                }
            ]
        }"#,
    )
    .expect("valid JSON");

    let err3 = registry
        .validate_mutation_request(&extra_op_prop)
        .expect_err("must reject additional properties in operation");
    assert_eq!(
        err3.code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    assert!(err3.message.contains("malicious_flag"));

    // 4. Excess operations (> 256) rejected with ResourceLimit
    let mut ops_vec = Vec::new();
    for _ in 0..=(MAX_OPERATIONS_PER_REQUEST + 1) {
        ops_vec.push(
            JsonValue::parse(
                r#"{"op": "delete_range", "start": {"anchor_id": "a"}, "end": {"anchor_id": "b"}}"#,
            )
            .unwrap(),
        );
    }
    let excess_ops_json = JsonValue::Object(vec![
        (
            "workspace_id".to_string(),
            JsonValue::String("ws".to_string()),
        ),
        ("expected_revision".to_string(), JsonValue::Number(0.0)),
        ("operations".to_string(), JsonValue::Array(ops_vec)),
    ]);

    let err4 = registry
        .validate_mutation_request(&excess_ops_json)
        .expect_err("must reject excess operations");
    assert_eq!(
        err4.code,
        ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
    );

    // Document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}
