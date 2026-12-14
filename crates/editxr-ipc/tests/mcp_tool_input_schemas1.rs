//! mcp-tool-input-schemas1: the stdio MCP `tools/list` advertises each tool's real `inputSchema`
//! (what the handler reads and refuses without), and nothing more or less than the handler.

use editxr_ipc::capability::{AgentRole, CapabilityPolicy};
use editxr_ipc::json::JsonValue;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::transport::McpHandler;

const INVALID_PARAMS: i64 = -32602;
const PROTOCOL_SCHEMA: &str = include_str!("../protocol/editor-control-service.schema.json");
const TOOLS: [&str; 9] = [
    "editor_info",
    "document_outline",
    "document_get_block",
    "document_validate",
    "editor_focus_block",
    "editor_jump_to_heading",
    "document_apply_transaction",
    "git_status",
    "document_dispatch_intent",
];

fn server() -> McpServer<InMemoryControlService> {
    let service = InMemoryControlService::new("# Title\n\nBody.\n", Some("ws-schemas1".into()));
    McpServer::with_policy(service, CapabilityPolicy::for_role(AgentRole::Admin))
}

fn listed(server: &mut McpServer<InMemoryControlService>) -> Vec<(String, JsonValue)> {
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
        .map(|t| {
            let name = t
                .get("name")
                .and_then(JsonValue::as_str)
                .expect("a tool name");
            let schema = t.get("inputSchema").expect("an inputSchema").clone();
            (name.to_owned(), schema)
        })
        .collect()
}

fn schema_of(tool: &str) -> JsonValue {
    listed(&mut server())
        .into_iter()
        .find(|(name, _)| name == tool)
        .unwrap_or_else(|| panic!("{tool} is not listed"))
        .1
}

fn required_of(schema: &JsonValue) -> Vec<String> {
    schema
        .get("required")
        .and_then(JsonValue::as_array)
        .map(|names| {
            names
                .iter()
                .map(|n| n.as_str().expect("required holds strings").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn property_names(schema: &JsonValue) -> Vec<String> {
    schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .expect("properties object")
        .iter()
        .map(|(k, _)| k.clone())
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn property_type(schema: &JsonValue, name: &str) -> Option<String> {
    schema
        .get("properties")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("type"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn committed_defs() -> JsonValue {
    JsonValue::parse(PROTOCOL_SCHEMA)
        .expect("committed protocol schema is JSON")
        .get("$defs")
        .expect("committed $defs")
        .clone()
}

/// A plausible value for each argument name the nine handlers read.
fn value_for(name: &str) -> &'static str {
    match name {
        "block_id" => r#""blk_0""#,
        "heading" => r#""Title""#,
        "user_prompt" => r#""make this shorter""#,
        "selected_text" => r#""Body.""#,
        "model" => r#""test-model""#,
        "workspace_id" => r#""ws-schemas1""#,
        "expected_revision" => "0",
        "operations" => {
            r#"[{"op":"insert_text","at":{"anchor_id":"anc_start","affinity":"after"},"text":"x"}]"#
        }
        other => panic!("the test has no value for the required argument {other:?}"),
    }
}

fn arguments(names: &[String], extra: &str) -> String {
    let mut fields: Vec<String> = names
        .iter()
        .map(|n| format!("\"{n}\":{}", value_for(n)))
        .collect();
    if !extra.is_empty() {
        fields.push(extra.to_owned());
    }
    format!("{{{}}}", fields.join(","))
}

fn call(tool: &str, arguments: &str) -> JsonValue {
    let mut server = server();
    let request = format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"{tool}","arguments":{arguments}}}}}"#
    );
    JsonValue::parse(&server.handle(&request).expect("a response")).expect("valid json")
}

fn error_code(response: &JsonValue) -> Option<i64> {
    response
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(JsonValue::as_i64)
}

fn error_message(response: &JsonValue) -> String {
    response
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn collect_refs(value: &JsonValue, out: &mut Vec<String>) {
    match value {
        JsonValue::Object(fields) => {
            for (key, inner) in fields {
                if key == "$ref" {
                    if let Some(target) = inner.as_str() {
                        out.push(target.to_owned());
                    }
                } else {
                    collect_refs(inner, out);
                }
            }
        }
        JsonValue::Array(items) => items.iter().for_each(|i| collect_refs(i, out)),
        _ => {}
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R1,R9: nine tools, same names, same order, every schema an object schema.
#[test]
fn r1_r9_nine_tools_in_the_same_order_each_with_an_object_schema() {
    let tools = listed(&mut server());
    let names: Vec<&str> = tools.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names, TOOLS,
        "the list of tools and its order must not change"
    );
    for (name, schema) in &tools {
        assert_eq!(
            schema.get("type").and_then(JsonValue::as_str),
            Some("object"),
            "{name} inputSchema type"
        );
        assert!(schema.get("properties").is_some(), "{name} has properties");
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R2: block_id is a bounded required string on both block tools.
#[test]
fn r2_block_tools_require_a_bounded_block_id() {
    for tool in ["document_get_block", "editor_focus_block"] {
        let schema = schema_of(tool);
        assert_eq!(property_names(&schema), ["block_id"], "{tool} properties");
        let block_id = schema
            .get("properties")
            .and_then(|p| p.get("block_id"))
            .expect("block_id");
        assert_eq!(
            block_id.get("type").and_then(JsonValue::as_str),
            Some("string"),
            "{tool}"
        );
        assert_eq!(
            block_id.get("minLength").and_then(JsonValue::as_u64),
            Some(1),
            "{tool}"
        );
        assert_eq!(
            block_id.get("maxLength").and_then(JsonValue::as_u64),
            Some(128),
            "{tool}"
        );
        assert_eq!(required_of(&schema), ["block_id"], "{tool} required");
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R3: heading is a bounded required string.
#[test]
fn r3_jump_to_heading_requires_a_bounded_heading() {
    let schema = schema_of("editor_jump_to_heading");
    assert_eq!(property_names(&schema), ["heading"]);
    let heading = schema
        .get("properties")
        .and_then(|p| p.get("heading"))
        .expect("heading");
    assert_eq!(
        heading.get("type").and_then(JsonValue::as_str),
        Some("string")
    );
    assert_eq!(
        heading.get("maxLength").and_then(JsonValue::as_u64),
        Some(128)
    );
    assert_eq!(required_of(&schema), ["heading"]);
}

// traceability: untraced - mcp-tool-input-schemas1 R4: user_prompt is required; selected_text and model are optional strings.
#[test]
fn r4_dispatch_intent_requires_only_user_prompt() {
    let schema = schema_of("document_dispatch_intent");
    assert_eq!(
        sorted(property_names(&schema)),
        ["model", "selected_text", "user_prompt"]
    );
    for name in ["user_prompt", "selected_text", "model"] {
        assert_eq!(
            property_type(&schema, name).as_deref(),
            Some("string"),
            "{name}"
        );
    }
    assert_eq!(required_of(&schema), ["user_prompt"]);
}

// traceability: untraced - mcp-tool-input-schemas1 R5: apply_transaction carries the committed MutationRequest schema and the definitions it uses.
#[test]
fn r5_apply_transaction_carries_the_committed_mutation_request_schema() {
    let schema = schema_of("document_apply_transaction");
    let defs = committed_defs();
    let committed = defs
        .get("MutationRequest")
        .expect("committed MutationRequest");
    assert_eq!(required_of(&schema), required_of(committed));
    assert_eq!(
        sorted(required_of(&schema)),
        ["expected_revision", "operations", "workspace_id"]
    );
    assert_eq!(schema.get("properties"), committed.get("properties"));
    assert_eq!(schema.get("type"), committed.get("type"));
    let carried = schema.get("$defs").expect("the schema carries its $defs");
    assert!(
        carried.get("EditOperation").is_some(),
        "$defs carries EditOperation"
    );
    let carried_fields = carried.as_object().expect("$defs is an object");
    // The crate's JSON writer saturates numbers above i64::MAX (BufferRevision.maximum is 2^64-1 in the
    // committed file and 2^63-1 on the wire), so each carried definition is compared with the committed
    // one as that same writer emits it. json.rs is out of scope for this row.
    let on_the_wire = JsonValue::parse(&defs.serialize()).expect("committed $defs round-trips");
    for (name, def) in carried_fields {
        assert_eq!(
            on_the_wire.get(name),
            Some(def),
            "$defs/{name} is the committed definition"
        );
    }
    // every $ref in the schema resolves inside its own $defs (no dangling pointer for a client)
    let mut refs = Vec::new();
    collect_refs(&schema, &mut refs);
    assert!(
        !refs.is_empty(),
        "the mutation schema refers to definitions"
    );
    for target in refs {
        let name = target
            .strip_prefix("#/$defs/")
            .unwrap_or_else(|| panic!("unexpected $ref {target}"));
        assert!(carried.get(name).is_some(), "$ref {target} is not carried");
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R6: the four tools that read no arguments say so.
#[test]
fn r6_tools_without_arguments_have_an_empty_object_schema() {
    for tool in [
        "editor_info",
        "document_outline",
        "document_validate",
        "git_status",
    ] {
        let schema = schema_of(tool);
        assert!(property_names(&schema).is_empty(), "{tool} properties");
        assert!(schema.get("required").is_none(), "{tool} has no required");
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R7: additionalProperties:false only where the handler rejects an unknown argument.
#[test]
fn r7_additional_properties_false_only_where_the_handler_rejects_unknown_arguments() {
    for (tool, schema) in listed(&mut server()) {
        let closed = schema
            .get("additionalProperties")
            .and_then(JsonValue::as_bool)
            == Some(false);
        let rejects = {
            let names = required_of(&schema);
            let response = call(&tool, &arguments(&names, r#""unknown_argument_xyz":true"#));
            error_code(&response) == Some(INVALID_PARAMS)
                && error_message(&response).contains("unknown_argument_xyz")
        };
        if tool == "document_apply_transaction" {
            assert!(
                closed && rejects,
                "the mutation schema is closed because the handler rejects extras"
            );
        } else {
            assert!(!closed, "{tool} must not claim additionalProperties:false");
            assert!(
                !rejects,
                "{tool} handler unexpectedly rejects an unknown argument"
            );
        }
    }
}

// traceability: untraced - mcp-tool-input-schemas1 R8: the schema promises exactly what the handler checks.
#[test]
fn r8_required_names_are_accepted_and_each_missing_one_is_named_in_invalid_params() {
    for (tool, schema) in listed(&mut server()) {
        let required = required_of(&schema);
        for name in &required {
            assert!(
                property_names(&schema).contains(name),
                "{tool}: required {name} is not a property"
            );
        }
        let full = call(&tool, &arguments(&required, ""));
        assert_ne!(
            error_code(&full),
            Some(INVALID_PARAMS),
            "{tool}: the schema's required arguments were refused: {}",
            error_message(&full)
        );
        for missing in &required {
            let others: Vec<String> = required.iter().filter(|n| *n != missing).cloned().collect();
            let response = call(&tool, &arguments(&others, ""));
            assert_eq!(
                error_code(&response),
                Some(INVALID_PARAMS),
                "{tool}: omitting {missing} must be invalid params"
            );
            assert!(
                error_message(&response).contains(missing.as_str()),
                "{tool}: the error must name {missing}: {}",
                error_message(&response)
            );
        }
    }
}
