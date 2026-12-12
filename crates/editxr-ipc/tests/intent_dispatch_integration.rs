//! Integration tests for natural language intent dispatching over JSON-RPC IPC and MCP (spec §19, §19A).

use editxr_ipc::json::JsonValue;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::transport::McpHandler;

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Main Heading\n\n- Coffee: $5 daily\n- Gym: $50 monthly\n- Internet: $80 monthly\n";
    InMemoryControlService::new(doc, Some("ws-intent-test".into()))
}

// traceability: untraced natural language table conversion rpc dispatch
#[test]
fn scenario_intent_dispatch_table_conversion() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{
        "jsonrpc": "2.0",
        "id": 101,
        "method": "document.dispatch_intent",
        "params": {
            "user_prompt": "convert this list into a 3-column table comparing item, cost, and frequency",
            "selected_text": "- Coffee: $5 daily\n- Gym: $50 monthly\n- Internet: $80 monthly"
        }
    }"#;

    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    assert_eq!(json.get("jsonrpc").and_then(JsonValue::as_str), Some("2.0"));
    assert_eq!(json.get("id").and_then(JsonValue::as_u64), Some(101));

    let res = json.get("result").expect("result object");
    assert_eq!(
        res.get("target_operation").and_then(JsonValue::as_str),
        Some("table_convert")
    );
    assert_eq!(
        res.get("operation_name").and_then(JsonValue::as_str),
        Some("Convert to Table")
    );
    assert_eq!(
        res.get("is_actionable").and_then(JsonValue::as_bool),
        Some(true)
    );

    let transformed = res
        .get("transformed_text")
        .and_then(JsonValue::as_str)
        .expect("transformed text present");

    assert!(transformed.contains("| Item | Cost | Frequency |"));
    assert!(transformed.contains("| Coffee | $5 | daily |"));
    assert!(transformed.contains("| Gym | $50 | monthly |"));
    assert!(transformed.contains("| Internet | $80 | monthly |"));
}

// traceability: untraced mcp tool call intent routing code format
#[test]
fn scenario_intent_dispatch_mcp_tool_call() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{
        "jsonrpc": "2.0",
        "id": 102,
        "method": "tools/call",
        "params": {
            "name": "document_dispatch_intent",
            "arguments": {
                "user_prompt": "wrap this in a rust code block",
                "selected_text": "let answer = 42;"
            }
        }
    }"#;

    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    let res = json.get("result").expect("result object");
    let content_arr = res
        .get("content")
        .and_then(JsonValue::as_array)
        .expect("content array");
    assert_eq!(content_arr.len(), 1);

    let text_val = content_arr[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .expect("text payload");
    let inner_json = JsonValue::parse(text_val).expect("parsed inner json");

    assert_eq!(
        inner_json
            .get("target_operation")
            .and_then(JsonValue::as_str),
        Some("format_code")
    );
    let transformed = inner_json
        .get("transformed_text")
        .and_then(JsonValue::as_str)
        .expect("transformed code block");

    assert!(transformed.starts_with("```rust\n"));
    assert!(transformed.contains("let answer = 42;"));
    assert!(transformed.ends_with("\n```\n"));
}

// traceability: untraced callout admonition structural dispatch test
#[test]
fn scenario_intent_dispatch_callout_admonition() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{
        "jsonrpc": "2.0",
        "id": 103,
        "method": "document_dispatch_intent",
        "params": {
            "user_prompt": "turn this into a warning callout",
            "selected_text": "Never commit plaintext credentials."
        }
    }"#;

    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");
    let res = json.get("result").expect("result object");

    assert_eq!(
        res.get("target_operation").and_then(JsonValue::as_str),
        Some("create_callout")
    );

    let transformed = res
        .get("transformed_text")
        .and_then(JsonValue::as_str)
        .expect("transformed callout");

    assert!(transformed.starts_with("> [!WARNING]\n"));
    assert!(transformed.contains("> Never commit plaintext credentials."));
}

// traceability: untraced unmapped operation safe fallback test
#[test]
fn scenario_intent_dispatch_unmapped_other() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{
        "jsonrpc": "2.0",
        "id": 104,
        "method": "document.dispatch_intent",
        "params": {
            "user_prompt": "what is 2 + 2?",
            "selected_text": "unrelated content"
        }
    }"#;

    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");
    let res = json.get("result").expect("result object");

    assert_eq!(
        res.get("target_operation").and_then(JsonValue::as_str),
        Some("other")
    );
    assert_eq!(
        res.get("is_actionable").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(res.get("transformed_text"), Some(&JsonValue::Null));
}

// traceability: untraced invalid payload rejection negative test
#[test]
fn scenario_intent_dispatch_missing_prompt_rejected() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{
        "jsonrpc": "2.0",
        "id": 105,
        "method": "document.dispatch_intent",
        "params": {
            "selected_text": "missing user prompt"
        }
    }"#;

    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    let err = json.get("error").expect("error object");
    let msg = err
        .get("message")
        .and_then(JsonValue::as_str)
        .expect("error message");
    assert!(msg.contains("missing 'user_prompt'"));
}
