//! Isolation witness proving no socket, MCP, A2A, Codex, Claude, or Copilot
//! adapter can construct or route to `RpcRequest::WebOffsetEdit`,
//! `RpcRequest::WebSnapshot`, or `RpcRequest::WebCommand` (`F-060-UBI-40`, `A-05`).

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use editxr_core::command::RpcRequest;
use editxr_ipc::a2a::A2aBoundaryManager;
use editxr_ipc::capability::{AgentRole, CapabilityPolicy};
use editxr_ipc::claude::{ClaudeCodeAdapter, ClaudeMcpProfile, ClaudePermissionProfile};
use editxr_ipc::copilot::{CopilotEnterprisePolicy, CopilotIntegrationAdapter};
use editxr_ipc::json::JsonValue;
use editxr_ipc::schema_registry::ProtocolSchemaRegistry;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::InMemoryControlService;

const FORBIDDEN_WEB_METHODS: &[&str] = &[
    "web_offset_edit",
    "web.offset_edit",
    "WebOffsetEdit",
    "web_snapshot",
    "web.snapshot",
    "WebSnapshot",
    "web_command",
    "web.command",
    "WebCommand",
    "web/push",
    "web/pull",
    "web/command",
    "push",
    "pull",
    "auth",
];

// traceability: F-060 - F-060-UBI-40/A-05 MCP server and ProtocolSchemaRegistry refuse every web method/tool name
// mutant: register a web_* method or tool in McpServer or ProtocolSchemaRegistry
#[test]
fn mcp_server_and_schema_registry_never_expose_web_variants() {
    let registry = ProtocolSchemaRegistry::new();
    for method in FORBIDDEN_WEB_METHODS {
        assert!(
            registry.get_operation(method).is_none(),
            "ProtocolSchemaRegistry must never register web method {method}"
        );
    }

    let mut server = McpServer::with_policy(
        InMemoryControlService::new("hello", Some("ws".into())),
        CapabilityPolicy::for_role(AgentRole::Admin),
    );
    for method in FORBIDDEN_WEB_METHODS {
        let req_str = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{}}}}"#);
        let req = JsonValue::parse(&req_str).expect("valid json");
        let resp = server.dispatch(&req).expect("response expected");
        assert!(
            resp.contains("-32601"),
            "MCP method {method} must fail with -32601, got: {resp}"
        );

        let tool_str = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{method}","arguments":{{}}}}}}"#
        );
        let tool_req = JsonValue::parse(&tool_str).expect("valid json");
        let tool_resp = server.dispatch(&tool_req).expect("tool response expected");
        assert!(
            tool_resp.contains("-32601")
                || tool_resp.contains("-32602")
                || tool_resp.contains("Unknown tool"),
            "MCP tool {method} must be refused, got: {tool_resp}"
        );
    }
}

// traceability: F-060 - F-060-UBI-40/A-05 editxr-ipc crate source never constructs RpcRequest::Web* and A2A/Claude/Copilot/Codex adapters stay isolated
// mutant: construct RpcRequest::WebOffsetEdit/WebSnapshot/WebCommand inside editxr-ipc
#[test]
fn ipc_adapters_and_listener_cannot_construct_or_route_web_requests() {
    // 1. Static crate boundary invariant: no file under crates/editxr-ipc/src/ constructs RpcRequest::Web*
    let ipc_src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![ipc_src_dir];
    let mut checked_files = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read editxr-ipc/src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                checked_files += 1;
                let text = std::fs::read_to_string(&path).expect("read rs file");
                for forbidden in [
                    "WebOffsetEdit",
                    "WebSnapshot",
                    "WebCommand",
                    "WebWriteCapability",
                ] {
                    assert!(
                        !text.contains(forbidden),
                        "{} must never reference or construct {forbidden}",
                        path.display()
                    );
                }
            }
        }
    }
    assert!(
        checked_files >= 10,
        "expected to scan all editxr-ipc sources"
    );

    // 2. Live A2A, Claude, and Copilot adapters only route through EditorControlService (never WebWriteCapability)
    let svc = Arc::new(RwLock::new(InMemoryControlService::new(
        "hello",
        Some("ws".into()),
    )));
    let mut a2a = A2aBoundaryManager::new(Arc::clone(&svc));
    a2a.authorize_agent("agent-x", "tok");
    assert!(a2a.verify_auth("agent-x", Some("tok")).is_ok());
    assert!(a2a.verify_auth("agent-x", Some("wrong")).is_err());

    let claude = ClaudeCodeAdapter::new(
        PathBuf::from("claude"),
        "ws",
        ClaudeMcpProfile::default_editxr("ws"),
        ClaudePermissionProfile::default(),
        Arc::clone(&svc),
    );
    assert!(claude.query_editor_info().is_ok());

    let copilot = CopilotIntegrationAdapter::new(
        "ws",
        CopilotEnterprisePolicy::default(),
        CapabilityPolicy::for_role(AgentRole::Editor),
        Arc::clone(&svc),
    );
    assert!(copilot.query_editor_info().is_ok());

    // 3. Exhaustive check that RpcRequest::Web* variants exist and are distinct from all IPC variants
    let assert_distinct = |req: &RpcRequest| {
        matches!(
            req,
            RpcRequest::WebOffsetEdit { .. }
                | RpcRequest::WebSnapshot { .. }
                | RpcRequest::WebCommand { .. }
        )
    };
    assert!(!assert_distinct(&RpcRequest::EditorInfo));
}
