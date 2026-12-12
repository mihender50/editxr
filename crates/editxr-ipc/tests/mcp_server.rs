//! Integration tests for Native MCP Server (spec §19, §19A, F-017).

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
    clippy::format_push_string
)]

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::capability::{AgentRole, CapabilityPolicy};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::transport::{LocalTransport, McpHandler, McpTransport};

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Main Heading\n\nThis is paragraph one.\n\n## Subheading 1\n\nDetails here.\n";
    InMemoryControlService::new(doc, Some("ws-test".into()))
}

#[test]
fn scenario_read_outline() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#;
    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    assert_eq!(json.get("jsonrpc").and_then(|x| x.as_str()), Some("2.0"));
    assert_eq!(json.get("id").and_then(|x| x.as_u64()), Some(1));

    let content_text = json
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");

    let outline_val = JsonValue::parse(content_text).expect("parsed outline");
    assert_eq!(
        outline_val.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(
        outline_val.get("revision").and_then(|x| x.as_u64()),
        Some(0)
    );

    let headings = outline_val
        .get("headings")
        .and_then(|h| h.as_array())
        .expect("headings array");
    assert_eq!(headings.len(), 2);
    assert_eq!(
        headings[0].get("title").and_then(|t| t.as_str()),
        Some("Main Heading")
    );
    assert_eq!(headings[0].get("level").and_then(|l| l.as_u64()), Some(1));
    assert_eq!(
        headings[1].get("title").and_then(|t| t.as_str()),
        Some("Subheading 1")
    );
    assert_eq!(headings[1].get("level").and_then(|l| l.as_u64()), Some(2));
}

#[test]
fn scenario_get_block() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document_get_block","arguments":{"block_id":"blk_head_0"}}}"#;
    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    let content_text = json
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("block text");

    let block_val = JsonValue::parse(content_text).expect("parsed block");
    assert_eq!(
        block_val.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(block_val.get("revision").and_then(|x| x.as_u64()), Some(0));
    assert_eq!(
        block_val.get("block_id").and_then(|x| x.as_str()),
        Some("blk_head_0")
    );
    assert!(block_val
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap()
        .contains("Main Heading"));
}

#[test]
fn scenario_apply_transaction() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_start","affinity":"after"},"text":"Prefix: "}]}}}"#;
    let resp = server.handle(req).expect("response");
    eprintln!("RESP: {resp}");
    let json = JsonValue::parse(&resp).expect("valid json");

    assert!(json.get("error").is_none());
    let content_text = json
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("mutation result text");

    let mut_val = JsonValue::parse(content_text).expect("parsed mutation result");
    assert_eq!(
        mut_val.get("previous_revision").and_then(|x| x.as_u64()),
        Some(0)
    );
    assert_eq!(mut_val.get("revision").and_then(|x| x.as_u64()), Some(1));

    let src = server.service().document_source().expect("source").0;
    assert!(src.starts_with("Prefix: # Main Heading"));
}

// traceability: F-046-UNW-01 - schema rejects unknown mutation fields before any document change.
#[test]
fn schema_registry_rejects_extra_fields_before_mcp_mutation() {
    for tool_call in [false, true] {
        let mut server = McpServer::new(create_sample_service());
        let before = server.service().document_source().expect("source before");
        let arguments = r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_start","affinity":"after"},"text":"Prefix: "}],"bypass":true}"#;
        let bad_request = if tool_call {
            format!(
                r#"{{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{arguments}}}}}"#
            )
        } else {
            format!(
                r#"{{"jsonrpc":"2.0","id":41,"method":"document.apply_transaction","params":{arguments}}}"#
            )
        };
        let bad = server.handle(&bad_request).expect("schema error response");
        let parsed = JsonValue::parse(&bad).expect("JSON-RPC response");
        let error = parsed
            .get("error")
            .expect("unexpected field must be refused");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(-32602));
        assert!(
            error
                .get("message")
                .and_then(JsonValue::as_str)
                .is_some_and(|message| message.contains("additionalProperties")),
            "schema diagnostic missing: {bad}"
        );
        assert_eq!(
            server.service().document_source().expect("source after"),
            before
        );

        let valid_arguments = arguments.replace(",\"bypass\":true", "");
        let valid_request = if tool_call {
            format!(
                r#"{{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{valid_arguments}}}}}"#
            )
        } else {
            format!(
                r#"{{"jsonrpc":"2.0","id":42,"method":"document.apply_transaction","params":{valid_arguments}}}"#
            )
        };
        let valid = server.handle(&valid_request).expect("valid response");
        let parsed = JsonValue::parse(&valid).expect("JSON-RPC response");
        assert!(
            parsed.get("error").is_none(),
            "valid mutation was refused: {valid}"
        );
        assert_eq!(
            server
                .service()
                .document_source()
                .expect("source after valid")
                .1,
            1
        );
    }

    // The direct method has historically inferred workspace_id from the
    // active editor; schema validation must preserve that valid shorthand.
    let mut server = McpServer::new(create_sample_service());
    let direct_without_workspace = r#"{"jsonrpc":"2.0","id":43,"method":"document.apply_transaction","params":{"expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_start","affinity":"after"},"text":"Prefix: "}]}}"#;
    let response = server
        .handle(direct_without_workspace)
        .expect("direct response");
    let parsed = JsonValue::parse(&response).expect("JSON-RPC response");
    assert!(
        parsed.get("error").is_none(),
        "direct shorthand was refused: {response}"
    );
}

#[test]
fn scenario_stale_revision() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Apply first transaction: revision moves from 0 to 1
    let req1 = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"A"}]}}}"#;
    let resp1 = server.handle(req1).expect("resp1");
    let json1 = JsonValue::parse(&resp1).expect("valid json1");
    let content1 = json1
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    let mut_val1 = JsonValue::parse(content1).expect("parsed mutation result");
    assert_eq!(mut_val1.get("revision").and_then(|x| x.as_u64()), Some(1));

    // Agent attempts mutation with stale revision 0
    let req2 = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"b","affinity":"after"},"text":"B"}]}}}"#;
    let resp2 = server.handle(req2).expect("resp2");
    let json2 = JsonValue::parse(&resp2).expect("valid json");

    let err = json2.get("error").expect("error object");
    assert_eq!(
        err.get("code").and_then(|c| c.as_i64()),
        Some(ApplicationErrorCode::RevisionConflict.code())
    );
    assert_eq!(
        err.get("message").and_then(|m| m.as_str()),
        Some("REVISION_CONFLICT")
    );

    // Document revision remains 1
    assert_eq!(server.service().editor_info().unwrap().revision, 1);
}

#[test]
fn scenario_capability_denied() {
    let service = create_sample_service();
    let mut server =
        McpServer::with_policy(service, CapabilityPolicy::for_role(AgentRole::Reviewer));

    // Reviewer can read outline
    let req_read = r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#;
    let resp_read = server.handle(req_read).expect("resp_read");
    assert!(!resp_read.contains("CAPABILITY_DENIED"));

    // Reviewer attempts to mutate
    let req_mut = r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"Denied"}]}}}"#;
    let resp_mut = server.handle(req_mut).expect("resp_mut");
    let json_mut = JsonValue::parse(&resp_mut).expect("valid json");

    let err = json_mut.get("error").expect("error object");
    assert_eq!(
        err.get("code").and_then(|c| c.as_i64()),
        Some(ApplicationErrorCode::CapabilityDenied.code())
    );
    assert_eq!(
        err.get("message").and_then(|m| m.as_str()),
        Some("CAPABILITY_DENIED")
    );

    // Document unchanged
    assert_eq!(server.service().editor_info().unwrap().revision, 0);
}

#[test]
fn scenario_malformed_request() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // 1. Invalid JSON
    let resp1 = server.handle("not json {").expect("resp1");
    let json1 = JsonValue::parse(&resp1).expect("valid json response");
    assert_eq!(
        json1
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32700)
    );

    // 2. Unknown method
    let resp2 = server
        .handle(r#"{"jsonrpc":"2.0","id":30,"method":"unknown_method"}"#)
        .expect("resp2");
    let json2 = JsonValue::parse(&resp2).expect("valid json response");
    assert_eq!(
        json2
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32601)
    );

    // 3. Editor remains fully usable
    let info = server.service().editor_info().expect("editor usable");
    assert_eq!(info.workspace_id, "ws-test");
}

#[test]
fn scenario_server_shutdown() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    assert!(!server.is_shutting_down());

    // Send shutdown request
    let req_shut = r#"{"jsonrpc":"2.0","id":40,"method":"shutdown"}"#;
    let resp_shut = server.handle(req_shut).expect("resp_shut");
    assert!(resp_shut.contains("\"status\":\"shutdown\""));
    assert!(server.is_shutting_down());

    // Subsequent mutations are rejected
    let req_mut = r#"{"jsonrpc":"2.0","id":41,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[]}}}"#;
    let resp_mut = server.handle(req_mut).expect("resp_mut");
    let json_mut = JsonValue::parse(&resp_mut).expect("valid json");
    let err = json_mut.get("error").expect("error");
    assert_eq!(
        err.get("code").and_then(|c| c.as_i64()),
        Some(ApplicationErrorCode::AgentMutationsStopped.code())
    );
}

#[test]
fn scenario_reject_stale_agent_write() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Agent A commits
    let req_a = r#"{"jsonrpc":"2.0","id":50,"method":"document_apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"From A"}]}}"#;
    let resp_a = server.handle(req_a).expect("resp_a");
    assert!(resp_a.contains("\"revision\":1"));

    // Agent B commits with stale revision 0
    let req_b = r#"{"jsonrpc":"2.0","id":51,"method":"document_apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"b","affinity":"after"},"text":"From B"}]}}"#;
    let resp_b = server.handle(req_b).expect("resp_b");
    assert!(resp_b.contains("REVISION_CONFLICT"));
}

#[test]
fn scenario_mcp_mutation_is_rejected_at_stale_revision() {
    let service = create_sample_service();
    let server = McpServer::new(service);
    let mut transport = LocalTransport::new(Limits::default());
    transport.start(server).expect("started");

    // Advance revision by 1 via direct service mutation
    let mut_req = r#"{"jsonrpc":"2.0","id":60,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"Edit 1"}]}}}"#;
    let mut frame1 = vec![
        0,
        0,
        (mut_req.len() >> 8) as u8,
        (mut_req.len() & 0xFF) as u8,
    ];
    frame1.extend_from_slice(mut_req.as_bytes());
    let resp_bytes1 = transport.feed(&frame1).expect("fed");
    assert_ne!(resp_bytes1, [] as [Vec<u8>; 0]);

    // Now send framed MCP request expecting stale revision 0
    let stale_req = r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"Stale"}]}}}"#;
    let mut frame2 = vec![
        0,
        0,
        (stale_req.len() >> 8) as u8,
        (stale_req.len() & 0xFF) as u8,
    ];
    frame2.extend_from_slice(stale_req.as_bytes());
    let resp_bytes2 = transport.feed(&frame2).expect("fed");
    assert_ne!(resp_bytes2, [] as [Vec<u8>; 0]);

    // Decode response payload
    assert!(resp_bytes2[0].len() >= 4);
    let payload = std::str::from_utf8(&resp_bytes2[0][4..]).expect("valid utf8 response");
    assert!(payload.contains("REVISION_CONFLICT"));
    assert!(payload.contains("1001"));
}

#[test]
fn mcp_server_preserves_canonical_source_and_invariants() {
    // F-017-UBI-01: verify canonical source rope, revision monotonicity, and single-writer rule
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    assert_eq!(server.service().editor_info().unwrap().revision, 0);

    let req = r##"{"jsonrpc":"2.0","id":70,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"# Added Header\n\n"}]}}}"##;
    let resp = server.handle(req).expect("resp");
    let json = JsonValue::parse(&resp).expect("valid json");
    let content = json
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    let mut_val = JsonValue::parse(content).expect("parsed mutation result");
    assert_eq!(mut_val.get("revision").and_then(|x| x.as_u64()), Some(1));

    let (src, rev, ws) = server.service().document_source().unwrap();
    assert_eq!(rev, 1);
    assert_eq!(ws, "ws-test");
    assert!(src.starts_with("# Added Header\n\n# Main Heading"));
}

#[test]
fn mcp_user_visible_state_consistent_with_revision_and_workspace() {
    // F-017-UBI-02: verify all resources carry consistent workspace identity and buffer revision
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Mutate to advance revision
    let mut_req = r#"{"jsonrpc":"2.0","id":80,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"A"}]}}}"#;
    server.handle(mut_req);

    // Read resources/read for document
    let req_res = r#"{"jsonrpc":"2.0","id":81,"method":"resources/read","params":{"uri":"editxr://document"}}"#;
    let resp_res = server.handle(req_res).expect("resp");
    let json_res = JsonValue::parse(&resp_res).expect("resp_res json");
    let text_res = json_res
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("text_res");
    let doc_res = JsonValue::parse(text_res).expect("doc_res json");
    assert_eq!(
        doc_res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(doc_res.get("revision").and_then(|x| x.as_u64()), Some(1));

    // Read resources/read for outline
    let req_out = r#"{"jsonrpc":"2.0","id":82,"method":"resources/read","params":{"uri":"editxr://document/outline"}}"#;
    let resp_out = server.handle(req_out).expect("resp");
    let json_out = JsonValue::parse(&resp_out).expect("resp_out json");
    let text_out = json_out
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("text_out");
    let out_res = JsonValue::parse(text_out).expect("out_res json");
    assert_eq!(
        out_res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(out_res.get("revision").and_then(|x| x.as_u64()), Some(1));
}

#[test]
fn tool_invocation_validates_capability_workspace_schema_revision_before_dispatch() {
    // F-017-EVT-01: validate capability, workspace, schema, and revision before dispatch
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // 1. Workspace mismatch (1002)
    let req_ws = r#"{"jsonrpc":"2.0","id":90,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"wrong-ws","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"X"}]}}}"#;
    let resp_ws = server.handle(req_ws).expect("resp");
    assert!(resp_ws.contains("WORKSPACE_MISMATCH"));
    assert!(resp_ws.contains("1002"));

    // 2. Schema / invalid params (-32602)
    let req_schema = r#"{"jsonrpc":"2.0","id":91,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test"}}}"#;
    let resp_schema = server.handle(req_schema).expect("resp");
    assert!(resp_schema.contains("-32602"));

    // 3. Stale revision (1001)
    let req_rev = r#"{"jsonrpc":"2.0","id":92,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":999,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"X"}]}}}"#;
    let resp_rev = server.handle(req_rev).expect("resp");
    assert!(resp_rev.contains("REVISION_CONFLICT"));
    assert!(resp_rev.contains("1001"));

    // 4. Capability denied (1003)
    server.set_role(AgentRole::ReadOnly);
    let req_cap = r#"{"jsonrpc":"2.0","id":93,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[]}}}"#;
    let resp_cap = server.handle(req_cap).expect("resp");
    assert!(resp_cap.contains("CAPABILITY_DENIED"));
    assert!(resp_cap.contains("1003"));
}

#[test]
fn mcp_degradation_keeps_editor_usable() {
    // F-017-STA-01: editor core remains completely usable when MCP degrades or fails
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Feed multiple malformed and crashing frames
    assert!(server.handle("MALFORMED JUNK").unwrap().contains("-32700"));
    assert!(server.handle("").unwrap().contains("-32700"));
    assert!(server.handle("{\"bad\":true}").unwrap().contains("-32600"));

    // Editor state remains intact and usable
    let info = server.service().editor_info().expect("editor info");
    assert_eq!(info.revision, 0);
    assert_eq!(info.workspace_id, "ws-test");

    // Local editor can continue committing edits
    let client = ClientId("local".into());
    let mut_res = server
        .service_mut()
        .document_apply_transaction(
            "ws-test",
            BufferRevision::from_u64(0),
            vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("anc_0".into()),
                    affinity: Affinity::After,
                },
                text: "Local edit: ".into(),
            }],
            client,
        )
        .expect("local commit succeeds");

    assert_eq!(mut_res.revision, 1);
    assert!(server
        .service()
        .document_source()
        .unwrap()
        .0
        .starts_with("Local edit: "));
}

#[test]
fn unauthorized_mutation_denied_without_changing_document() {
    // F-017-UNW-01: deny unauthorized mutation without changing document
    let service = create_sample_service();
    let initial_source = service.document_source().unwrap().0;
    let mut server =
        McpServer::with_policy(service, CapabilityPolicy::for_role(AgentRole::Reviewer));

    let req = r#"{"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"x","affinity":"after"},"text":"INTRUDER"}]}}}"#;
    let resp = server.handle(req).expect("resp");
    assert!(resp.contains("CAPABILITY_DENIED"));

    // Verify source is byte-identical and revision is 0
    let (current_source, rev, _) = server.service().document_source().unwrap();
    assert_eq!(rev, 0);
    assert_eq!(current_source, initial_source);
}
