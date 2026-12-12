//! MCP-SURF1 (ruling 1030): the MCP tool list, the Claude MCP profile and the operations registry
//! state only what exists.

use editxr_ipc::capability::{AgentRole, CapabilityPolicy, EditorCapability};
use editxr_ipc::json::JsonValue;
use editxr_ipc::schema_registry::ProtocolSchemaRegistry;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::transport::McpHandler;

const METHOD_NOT_FOUND: i64 = -32601;
const NOT_SERVED_OVER_MCP: [&str; 3] = [
    "document_get_range",
    "document_changes_since",
    "document_propose_transaction",
];

fn server() -> McpServer<InMemoryControlService> {
    let service = InMemoryControlService::new("# Title\n\nBody.\n", Some("ws-surf1".into()));
    McpServer::with_policy(service, CapabilityPolicy::for_role(AgentRole::Admin))
}

fn error_code(response: &str) -> Option<i64> {
    JsonValue::parse(response)
        .expect("valid json")
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(JsonValue::as_i64)
}

fn call(server: &mut McpServer<InMemoryControlService>, name: &str) -> String {
    let request = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"{name}","arguments":{{}}}}}}"#
    );
    server.handle(&request).expect("a response")
}

fn listed_tools(server: &mut McpServer<InMemoryControlService>) -> Vec<String> {
    let response = server
        .handle(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .expect("a response");
    JsonValue::parse(&response)
        .expect("valid json")
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .expect("tools array")
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str).map(str::to_owned))
        .collect()
}

// traceability: untraced - MCP-SURF1-01 (ruling 1030): every listed MCP tool is served.
#[test]
fn every_listed_mcp_tool_is_served() {
    let mut server = server();
    let tools = listed_tools(&mut server);
    assert!(!tools.is_empty());
    for name in &tools {
        let response = call(&mut server, name);
        assert_ne!(
            error_code(&response),
            Some(METHOD_NOT_FOUND),
            "tools/list names {name} but tools/call does not serve it"
        );
    }
}

// traceability: untraced - MCP-SURF1-02 (ruling 1030): tools served only by the local socket are not advertised over MCP.
#[test]
fn tools_not_served_over_mcp_are_not_listed_and_stay_refused() {
    let mut server = server();
    let tools = listed_tools(&mut server);
    for name in NOT_SERVED_OVER_MCP {
        assert!(
            !tools.iter().any(|t| t == name),
            "{name} must not be listed"
        );
        assert_eq!(
            error_code(&call(&mut server, name)),
            Some(METHOD_NOT_FOUND),
            "{name}"
        );
    }
}

fn capability_named(name: &str) -> EditorCapability {
    match name {
        "read_document" => EditorCapability::READ_DOCUMENT,
        "read_structure" => EditorCapability::READ_STRUCTURE,
        "read_diagnostics" => EditorCapability::READ_DIAGNOSTICS,
        "navigate_editor" => EditorCapability::NAVIGATE_EDITOR,
        "apply_transaction" => EditorCapability::APPLY_TRANSACTION,
        "propose_transaction" => EditorCapability::PROPOSE_TRANSACTION,
        "read_git_state" => EditorCapability::READ_GIT_STATE,
        other => panic!("operations.json names an unknown capability {other}"),
    }
}

// traceability: untraced - MCP-SURF1-06 (ruling 1030): operations.json and the registry hold the same operations.
#[test]
fn operations_json_and_registry_agree() {
    let file = JsonValue::parse(include_str!("../../../docs/protocol/operations.json"))
        .expect("operations.json is JSON");
    let entries = file
        .get("operations")
        .and_then(JsonValue::as_array)
        .expect("operations array");
    let registry = ProtocolSchemaRegistry::new();
    assert_eq!(registry.operation_count(), entries.len());
    for entry in entries {
        let name = entry.get("name").and_then(JsonValue::as_str).expect("name");
        let op = registry
            .get_operation(name)
            .unwrap_or_else(|| panic!("registry lacks {name}"));
        assert_eq!(
            entry.get("mutation").and_then(JsonValue::as_bool),
            Some(op.mutation),
            "{name} mutation"
        );
        assert_eq!(
            capability_named(
                entry
                    .get("capability")
                    .and_then(JsonValue::as_str)
                    .expect("capability")
            ),
            op.capability,
            "{name} capability"
        );
        assert_eq!(
            entry.get("revision_field").and_then(JsonValue::as_str),
            op.revision_field,
            "{name} revision field"
        );
    }
    let intent = registry
        .get_operation("document_dispatch_intent")
        .expect("document_dispatch_intent is registered");
    assert!(!intent.mutation);
    assert_eq!(intent.capability, EditorCapability::READ_DOCUMENT);
    assert_eq!(intent.revision_field, None);
}
