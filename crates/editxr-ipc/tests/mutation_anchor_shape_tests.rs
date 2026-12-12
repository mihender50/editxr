//! B12-06-01..03 (#430): canonical text-operation anchor shape refusal at the schema boundary.
//!
//! Pure in-memory `JsonValue` inputs. Scalar-string anchors remain accepted as retained legacy
//! (Amendment 2026-11-23 Ruling (a)), while missing anchors, non-string/non-object anchor values,
//! and malformed object-shaped anchors are refused atomically with `InvalidParams` and the
//! zero-based operation index.

use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::{ErrorCode, JsonRpcErrorCode};
use editxr_ipc::schema_registry::ProtocolSchemaRegistry;

fn op(s: &str) -> JsonValue {
    JsonValue::parse(s).expect("valid fixture JSON")
}

fn request(ops: Vec<JsonValue>) -> JsonValue {
    JsonValue::Object(vec![
        ("workspace_id".into(), JsonValue::String("ws-anchor".into())),
        ("expected_revision".into(), JsonValue::Number(7.0)),
        ("operations".into(), JsonValue::Array(ops)),
    ])
}

fn good() -> JsonValue {
    op(r#"{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"ok"}"#)
}

/// Refuse `bad` placed at index 1 behind a valid operation; returns the error message.
fn refuse_at_index_1(bad: &str) -> String {
    let registry = ProtocolSchemaRegistry::new();
    let req = request(vec![good(), op(bad)]);
    let snapshot = req.clone();
    let err = registry
        .validate_mutation_request(&req)
        .expect_err(&format!("must refuse: {bad}"));
    assert_eq!(
        err.code,
        ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams),
        "{bad}"
    );
    assert_eq!(err.data, None, "{bad}");
    assert!(
        err.message.contains("operation 1"),
        "index missing: {bad}: {}",
        err.message
    );
    assert_eq!(req, snapshot, "input must be unchanged");
    err.message
}

// traceability: untraced - B12-06-01 #430 missing required canonical text-operation anchors refuse with zero-based operation index
#[test]
fn anchor_01_missing_required_anchor_refused_with_index() {
    let msg = refuse_at_index_1(r#"{"op":"insert_text","text":"x"}"#);
    assert!(msg.contains("'at'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"delete_range","start":"a"}"#);
    assert!(msg.contains("'end'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"delete_range","end":"b"}"#);
    assert!(msg.contains("'start'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"delete_range"}"#);
    assert!(msg.contains("'start'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"replace_range","end":"b","text":"x"}"#);
    assert!(msg.contains("'start'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"replace_range","start":"a","text":"x"}"#);
    assert!(msg.contains("'end'"), "{msg}");
    let msg = refuse_at_index_1(r#"{"op":"replace_range","text":"x"}"#);
    assert!(msg.contains("'start'"), "{msg}");
}

// traceability: untraced - B12-06-01 #430 incomplete, duplicate-key, extra-field, and wrong-typed AnchorRef objects refuse
#[test]
fn anchor_02_malformed_object_anchors_refused_in_every_position() {
    let shapes = [
        r"{}",
        r#"{"anchor_id":"a"}"#,
        r#"{"affinity":"after"}"#,
        r#"{"anchor_id":"a","affinity":"after","extra":1}"#,
        r#"{"anchor_id":"a","anchor_id":"b","affinity":"after"}"#,
        r#"{"anchor_id":"a","affinity":"after","anchor_id":"b"}"#,
        r#"{"anchor_id":"a","affinity":"before","affinity":"after"}"#,
        r#"{"anchor_id":7,"affinity":"after"}"#,
        r#"{"anchor_id":"a","affinity":7}"#,
        r#"{"anchor_id":null,"affinity":"after"}"#,
        r#"{"anchor_id":"a","affinity":null}"#,
    ];
    for shape in shapes {
        let ops = [
            format!(r#"{{"op":"insert_text","at":{shape},"text":"x"}}"#),
            format!(r#"{{"op":"delete_range","start":{shape},"end":"b"}}"#),
            format!(r#"{{"op":"delete_range","start":"a","end":{shape}}}"#),
            format!(r#"{{"op":"replace_range","start":{shape},"end":"b","text":"x"}}"#),
            format!(r#"{{"op":"replace_range","start":"a","end":{shape},"text":"x"}}"#),
            format!(r#"{{"op":"replace_range","start_anchor":{shape},"end":"b","text":"x"}}"#),
            format!(r#"{{"op":"replace_range","start":"a","end_anchor":{shape},"text":"x"}}"#),
            format!(
                r#"{{"op":"replace_range","start":{{"anchor_id":"a","affinity":"after"}},"start_anchor":{shape},"end":"b","text":"x"}}"#
            ),
            format!(
                r#"{{"op":"replace_range","start":{shape},"start_anchor":"a","end":"b","text":"x"}}"#
            ),
            format!(
                r#"{{"op":"replace_range","start":"a","end":{{"anchor_id":"b","affinity":"before"}},"end_anchor":{shape},"text":"x"}}"#
            ),
            format!(
                r#"{{"op":"replace_range","start":"a","end":{shape},"end_anchor":"b","text":"x"}}"#
            ),
        ];
        for bad in ops {
            refuse_at_index_1(&bad);
        }
    }
}

// traceability: untraced - B12-06-02 #430 anchor_id byte bounds (1..=128) and affinity enum are enforced without echoing values
#[test]
fn anchor_03_id_bounds_and_affinity_enum_refused_without_echo() {
    let min_ok = "a";
    let max_ok = "a".repeat(128);
    let too_long = "a".repeat(129);
    let multibyte_too_long = "é".repeat(65); // 130 bytes (65 chars)
    let registry = ProtocolSchemaRegistry::new();
    for ok_id in [min_ok, max_ok.as_str()] {
        let valid = request(vec![op(&format!(
            r#"{{"op":"insert_text","at":{{"anchor_id":"{ok_id}","affinity":"before"}},"text":"x"}}"#
        ))]);
        assert_eq!(
            registry
                .validate_mutation_request(&valid)
                .expect("1..=128 byte anchor_id must be admitted")
                .operation_count,
            1
        );
    }
    for bad in [
        format!(
            r#"{{"op":"insert_text","at":{{"anchor_id":"{too_long}","affinity":"before"}},"text":"x"}}"#
        ),
        format!(
            r#"{{"op":"insert_text","at":{{"anchor_id":"{multibyte_too_long}","affinity":"before"}},"text":"x"}}"#
        ),
        r#"{"op":"insert_text","at":{"anchor_id":"","affinity":"before"},"text":"x"}"#.into(),
        r#"{"op":"insert_text","at":{"anchor_id":"a","affinity":"sideways"},"text":"x"}"#.into(),
        r#"{"op":"insert_text","at":{"anchor_id":"a","affinity":"After"},"text":"x"}"#.into(),
        r#"{"op":"insert_text","at":{"anchor_id":"a","affinity":"BEFORE"},"text":"x"}"#.into(),
        r#"{"op":"insert_text","at":{"anchor_id":"a","affinity":""},"text":"x"}"#.into(),
    ] {
        refuse_at_index_1(&bad);
    }
    let msg = refuse_at_index_1(
        r#"{"op":"insert_text","at":{"anchor_id":"PRIVATE_ANCHOR","affinity":"PRIVATE_SIDE"},"text":"PRIVATE_TEXT"}"#,
    );
    assert!(!msg.contains("PRIVATE_"), "{msg}");
    let msg = refuse_at_index_1(
        r#"{"op":"insert_text","at":{"anchor_id":"PRIVATE_ANCHOR","extra":"PRIVATE_EXTRA"},"text":"PRIVATE_TEXT"}"#,
    );
    assert!(!msg.contains("PRIVATE_"), "{msg}");
}

// traceability: untraced - B12-06-01 #430 non-string non-object anchor values are refused
#[test]
fn anchor_04_non_string_non_object_anchor_values_refused() {
    for value in ["7", "true", "false", "null", "[]", r#"["a"]"#] {
        refuse_at_index_1(&format!(
            r#"{{"op":"insert_text","at":{value},"text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"delete_range","start":{value},"end":"b"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"delete_range","start":"a","end":{value}}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":{value},"end":"b","text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":"a","end":{value},"text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start_anchor":{value},"end":"b","text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":"a","end_anchor":{value},"text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":{{"anchor_id":"a","affinity":"after"}},"start_anchor":{value},"end":"b","text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":{value},"start_anchor":"a","end":"b","text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":"a","end":{{"anchor_id":"b","affinity":"before"}},"end_anchor":{value},"text":"x"}}"#
        ));
        refuse_at_index_1(&format!(
            r#"{{"op":"replace_range","start":"a","end":{value},"end_anchor":"b","text":"x"}}"#
        ));
    }
}

// traceability: untraced - B12-06-03 #430 valid canonical and retained legacy anchor forms preserve summary and input
#[test]
fn anchor_05_valid_canonical_and_retained_legacy_forms_preserved() {
    let registry = ProtocolSchemaRegistry::new();
    let ops = vec![
        op(
            r#"{"op":"insert_text","at":{"anchor_id":"a1","affinity":"before"},"text":"workspace_id text"}"#,
        ),
        op(
            r#"{"op":"insert_text","text":"{\"op\":\"at\"}","at":{"affinity":"after","anchor_id":"a1"}}"#,
        ),
        op(
            r#"{"op":"delete_range","start":{"anchor_id":"a","affinity":"after"},"end":{"affinity":"before","anchor_id":"b"}}"#,
        ),
        op(
            r#"{"op":"replace_range","start":{"anchor_id":"a","affinity":"after"},"end":{"anchor_id":"b","affinity":"before"},"text":"r"}"#,
        ),
        // retained legacy: scalar-string anchors
        op(r#"{"op":"insert_text","at":"a","text":"legacy"}"#),
        op(r#"{"op":"delete_range","start":"a","end":"b"}"#),
        op(r#"{"op":"replace_range","start":"a","end":"b","text":"legacy"}"#),
        // retained legacy: explicit start_anchor/end_anchor spelling
        op(
            r#"{"op":"replace_range","start":"a","end":"b","start_anchor":"a","end_anchor":"b","text":"legacy"}"#,
        ),
        op(r#"{"op":"replace_range","start_anchor":"a","end_anchor":"b","text":"legacy"}"#),
        op(
            r#"{"op":"replace_range","start":{"anchor_id":"a","affinity":"after"},"end_anchor":"b","text":"mixed"}"#,
        ),
    ];
    let req = request(ops);
    let snapshot = req.clone();
    let summary = registry.validate_mutation_request(&req).unwrap();
    assert_eq!(summary.workspace_id, "ws-anchor");
    assert_eq!(summary.expected_revision, 7);
    assert_eq!(summary.operation_count, 10);
    assert_eq!(req, snapshot);
    for single in req.get("operations").unwrap().as_array().unwrap() {
        let one = request(vec![single.clone()]);
        assert_eq!(
            registry
                .validate_mutation_request(&one)
                .unwrap()
                .operation_count,
            1
        );
    }
}

// traceability: untraced - B12-06-03 #430 malformed later operation rejects the entire request without admitting a prefix
#[test]
fn anchor_06_malformed_later_operation_admits_no_prefix() {
    let registry = ProtocolSchemaRegistry::new();
    let bad = op(r#"{"op":"delete_range","start":{"anchor_id":"a"},"end":"b"}"#);
    for position in [0usize, 1, 2, 5] {
        let mut ops = vec![good(); 6];
        ops[position] = bad.clone();
        let err = registry
            .validate_mutation_request(&request(ops))
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
        );
        assert!(
            err.message.contains(&format!("operation {position}")),
            "{}",
            err.message
        );
    }
    let mut ops = vec![good(); 40];
    ops[39] = op(r#"{"op":"insert_text","text":"x"}"#);
    let err = registry
        .validate_mutation_request(&request(ops))
        .unwrap_err();
    assert!(err.message.contains("operation 39"), "{}", err.message);
}
