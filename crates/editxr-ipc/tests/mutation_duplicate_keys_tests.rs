//! MDK-01..05: supplemental #430 mutation-envelope ambiguity refusals.
//! These in-memory boundary tests do not claim generic JSON or nested-anchor uniqueness.

use editxr_core::state::EditorState;
use editxr_ipc::capability::EditorCapability;
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode};
use editxr_ipc::schema_registry::{
    ProtocolSchemaRegistry, MAX_OPERATIONS_PER_REQUEST, MAX_REQUEST_PAYLOAD_BYTES,
};

fn operation_fixtures() -> Vec<JsonValue> {
    [
        r#"{"op":"replace_range","start":"a","end":"b","start_anchor":"a","end_anchor":"b","text":"original"}"#,
        r#"{"op":"insert_text","at":"a","text":"original"}"#,
        r#"{"op":"delete_range","start":"a","end":"b"}"#,
        r#"{"op":"set_block_kind","block_id":"b","kind":"paragraph"}"#,
        r#"{"op":"insert_block","relation":"after","block_id":"b","markdown":"original"}"#,
        r#"{"op":"delete_block","block_id":"b"}"#,
        r#"{"op":"table_insert_row","table_id":"t","after_row":1}"#,
        r#"{"op":"table_delete_row","table_id":"t","row":1}"#,
        r#"{"op":"table_insert_column","table_id":"t","after_column":1}"#,
        r#"{"op":"table_delete_column","table_id":"t","column":1}"#,
        r#"{"op":"table_set_cell","table_id":"t","row":1,"column":1,"content":"original"}"#,
    ]
    .into_iter()
    .map(|s| JsonValue::parse(s).unwrap())
    .collect()
}

fn request(ops: Vec<JsonValue>) -> JsonValue {
    JsonValue::Object(vec![
        ("workspace_id".into(), JsonValue::String("ws-safe".into())),
        ("expected_revision".into(), JsonValue::Number(42.0)),
        ("operations".into(), JsonValue::Array(ops)),
    ])
}

fn pairs(value: &JsonValue) -> Vec<(String, JsonValue)> {
    value.as_object().unwrap().to_vec()
}

fn duplicate(value: &JsonValue, key: &str, other: JsonValue, reverse: bool) -> JsonValue {
    let mut members = pairs(value);
    let index = members.iter().position(|(k, _)| k == key).unwrap();
    // Keep a different member between repeats, including for the final key.
    if index == members.len() - 1 {
        members.insert(0, (key.into(), other));
    } else {
        members.push((key.into(), other));
    }
    if reverse {
        members.reverse();
    }
    JsonValue::Object(members)
}

fn assert_duplicate(value: &JsonValue, key: &str, level: &str) {
    let snapshot = value.clone();
    let state = EditorState::default();
    let revision = state.document.revision();
    let source = state.document.rope().to_bytes();
    let error = ProtocolSchemaRegistry::new()
        .validate_mutation_request(value)
        .expect_err("duplicate property must refuse the entire request");
    assert_eq!(
        error.code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    assert!(error.message.contains("duplicate"), "{error:?}");
    assert!(error.message.contains(&format!("{key:?}")), "{error:?}");
    assert!(error.message.contains(level), "{error:?}");
    assert_eq!(value, &snapshot, "validation must not rewrite its input");
    assert_eq!(state.document.revision(), revision);
    assert_eq!(state.document.rope().to_bytes(), source);
}

// traceability: untraced - supplemental #430 MDK-01 boundary; protected F-046 manifest ownership remains separate.
#[test]
fn mdk_01_duplicate_envelope_keys_refuse() {
    let registry = ProtocolSchemaRegistry::new();
    let valid = request(vec![operation_fixtures().remove(0)]);
    registry.validate_mutation_request(&valid).unwrap();
    for (key, original) in pairs(&valid) {
        let alternative = match key.as_str() {
            "workspace_id" => JsonValue::String("ws-other".into()),
            "expected_revision" => JsonValue::Number(99.0),
            "operations" => JsonValue::Array(operation_fixtures()),
            _ => unreachable!(),
        };
        for other in [original, alternative] {
            for reverse in [false, true] {
                let repeated = duplicate(&valid, &key, other.clone(), reverse);
                assert_duplicate(&repeated, &key, "MutationRequest");
                // Serialization preserves repeated keys; the parser must not be the only guard.
                assert_duplicate(
                    &JsonValue::parse(&repeated.serialize()).unwrap(),
                    &key,
                    "MutationRequest",
                );
            }
        }
    }
    let mut unknown = pairs(&valid);
    unknown.push(("unknown_repeated".into(), JsonValue::Null));
    unknown.push(("unknown_repeated".into(), JsonValue::Bool(true)));
    assert_duplicate(
        &JsonValue::Object(unknown),
        "unknown_repeated",
        "MutationRequest",
    );
}

// traceability: untraced - supplemental #430 MDK-02 atomic operation ambiguity refusal, no manifest/reach change.
#[test]
fn mdk_02_duplicate_operation_keys_refuse_atomically() {
    let registry = ProtocolSchemaRegistry::new();
    let operations = operation_fixtures();
    // Failing-first witness: both text values are valid; no unrelated schema refusal.
    let text_repeat = duplicate(
        &operations[0],
        "text",
        JsonValue::String("second".into()),
        false,
    );
    assert_duplicate(
        &request(vec![operations[0].clone(), text_repeat]),
        "text",
        "index 1",
    );
    for operation in &operations {
        registry
            .validate_mutation_request(&request(vec![operation.clone()]))
            .unwrap();
        for (key, original) in pairs(operation) {
            for other in [original, JsonValue::String("contradictory-value".into())] {
                for reverse in [false, true] {
                    let repeated = duplicate(operation, &key, other.clone(), reverse);
                    let batch = request(vec![operations[0].clone(), repeated]);
                    assert_duplicate(&batch, &key, "index 1");
                    assert_duplicate(
                        &JsonValue::parse(&batch.serialize()).unwrap(),
                        &key,
                        "index 1",
                    );
                }
            }
        }
    }
    let mut unknown = pairs(&operations[0]);
    unknown.push(("unknown_repeated".into(), JsonValue::Null));
    unknown.push(("unknown_repeated".into(), JsonValue::Null));
    assert_duplicate(
        &request(vec![JsonValue::Object(unknown)]),
        "unknown_repeated",
        "index 0",
    );
}

// traceability: untraced - supplemental #430 MDK-03 rejects ambiguity without exposing supplied values.
#[test]
fn mdk_03_diagnostics_do_not_echo_values() {
    let registry = ProtocolSchemaRegistry::new();
    let mut envelope = request(operation_fixtures());
    if let JsonValue::Object(ref mut members) = envelope {
        members[0].1 = JsonValue::String("PRIVATE_WORKSPACE_FIRST".into());
    }
    let envelope = duplicate(
        &envelope,
        "workspace_id",
        JsonValue::String("PRIVATE_TOKEN_SECOND".into()),
        false,
    );
    let mut operation = operation_fixtures().remove(0);
    if let JsonValue::Object(ref mut members) = operation {
        members.iter_mut().find(|(k, _)| k == "text").unwrap().1 =
            JsonValue::String("PRIVATE_DOCUMENT_FIRST".into());
    }
    let operation = duplicate(
        &operation,
        "text",
        JsonValue::String("PRIVATE_CREDENTIAL_SECOND".into()),
        true,
    );
    for value in [envelope, request(vec![operation])] {
        let snapshot = value.clone();
        let error = registry
            .validate_mutation_request(&value)
            .expect_err("duplicate values must not be admitted");
        assert_eq!(
            error.code,
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
        );
        assert!(error.message.contains("duplicate"));
        assert_eq!(
            error.data, None,
            "duplicate errors must not carry hidden values"
        );
        assert!(!format!("{error:?}").contains("PRIVATE_"), "{error:?}");
        assert_eq!(value, snapshot);
    }
}

// traceability: untraced - supplemental #430 MDK-04 unique-member order and cross-object compatibility control.
#[test]
fn mdk_04_unique_order_and_cross_object_keys_pass() {
    let registry = ProtocolSchemaRegistry::new();
    let mut operations = operation_fixtures();
    if let JsonValue::Object(ref mut members) = operations[0] {
        members.iter_mut().find(|(k, _)| k == "text").unwrap().1 =
            JsonValue::String(r#"workspace_id text text {"op":"op"} 😀"#.into());
    }
    let valid = request(operations.clone());
    let before = valid.clone();
    let summary = registry.validate_mutation_request(&valid).unwrap();
    assert_eq!(summary.workspace_id, "ws-safe");
    assert_eq!(summary.expected_revision, 42);
    assert_eq!(summary.operation_count, 11);
    assert_eq!(valid, before);
    let reversed_ops = operations
        .into_iter()
        .map(|op| {
            let mut p = pairs(&op);
            p.reverse();
            JsonValue::Object(p)
        })
        .collect();
    let mut reversed = pairs(&request(reversed_ops));
    reversed.reverse();
    let reversed = JsonValue::Object(reversed);
    assert_eq!(
        registry.validate_mutation_request(&reversed).unwrap(),
        summary
    );
    assert_eq!(
        registry
            .validate_mutation_request(&JsonValue::parse(&reversed.serialize()).unwrap())
            .unwrap(),
        summary
    );
    // Nested duplicate-key object-shaped anchors are refused (B12-06-01).
    let nested = JsonValue::parse(r#"{"workspace_id":"ws-safe","expected_revision":42,"operations":[{"op":"delete_range","start":{"anchor_id":"a","anchor_id":"b","affinity":"after"},"end":"c"}]}"#).unwrap();
    assert_eq!(
        registry
            .validate_mutation_request(&nested)
            .unwrap_err()
            .code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    // The maximum admitted batch remains accepted; same names in separate operations are ordinary.
    let maximum = request(vec![
        operation_fixtures().remove(0);
        MAX_OPERATIONS_PER_REQUEST
    ]);
    assert_eq!(
        registry
            .validate_mutation_request(&maximum)
            .unwrap()
            .operation_count,
        MAX_OPERATIONS_PER_REQUEST
    );
}

// traceability: untraced - supplemental #430 MDK-05 preserves existing nonduplicate typed refusals and metadata.
#[test]
fn mdk_05_existing_refusals_preserved() {
    let registry = ProtocolSchemaRegistry::new();
    let op = operation_fixtures().remove(0);
    let valid = request(vec![op.clone()]);
    for key in ["workspace_id", "expected_revision", "operations"] {
        let value = JsonValue::Object(
            pairs(&valid)
                .into_iter()
                .filter(|(k, _)| k != key)
                .collect(),
        );
        let error = registry.validate_mutation_request(&value).unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
        );
        assert!(
            error.message.contains("missing required field"),
            "{error:?}"
        );
    }
    let mut extra = pairs(&valid);
    extra.push(("unknown".into(), JsonValue::Null));
    let unknown = registry
        .validate_mutation_request(&JsonValue::Object(extra))
        .unwrap_err();
    assert_eq!(
        unknown.code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    assert!(unknown.message.contains("additionalProperties is false"));
    let mut extra_op = pairs(&op);
    extra_op.push(("unknown".into(), JsonValue::Null));
    assert!(registry
        .validate_mutation_request(&request(vec![JsonValue::Object(extra_op)]))
        .unwrap_err()
        .message
        .contains("additionalProperties is false"));
    assert_eq!(
        registry
            .validate_mutation_request(&request(vec![op; MAX_OPERATIONS_PER_REQUEST + 1]))
            .unwrap_err()
            .code,
        ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
    );
    assert_eq!(
        registry
            .validate_mutation_request(&JsonValue::Null)
            .unwrap_err()
            .code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidRequest)
    );
    assert_eq!(
        registry
            .validate_mutation_request(&request(vec![]))
            .unwrap_err()
            .code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
    );
    assert!(registry
        .validate_payload_size(MAX_REQUEST_PAYLOAD_BYTES)
        .is_ok());
    assert_eq!(
        registry
            .validate_payload_size(MAX_REQUEST_PAYLOAD_BYTES + 1)
            .unwrap_err()
            .code,
        ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
    );
    assert_eq!(registry.operation_count(), 13);
    let neighborhood = registry.get_operation("document_get_neighborhood").unwrap();
    assert!(!neighborhood.mutation);
    assert_eq!(neighborhood.capability, EditorCapability::READ_DOCUMENT);
    assert_eq!(neighborhood.revision_field, None);
    let apply = registry
        .get_operation("document_apply_transaction")
        .unwrap();
    assert!(apply.mutation);
    assert_eq!(apply.capability, EditorCapability::APPLY_TRANSACTION);
    assert_eq!(apply.revision_field, Some("expected_revision"));
    assert!(!registry.get_operation("editor_info").unwrap().mutation);
}
