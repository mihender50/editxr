//! Integration tests for GitHub Copilot CLI integration (spec §19G, F-021).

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

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::capability::AgentRole;
use editxr_ipc::copilot::{
    CopilotAgentTemplateKind, CopilotConfigManager, CopilotEnterprisePolicy,
    CopilotIntegrationAdapter,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::transport::McpHandler;

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Copilot Workspace\n\nInitial document content.\n\n## Section 1\n\nContent.\n";
    InMemoryControlService::new(doc, Some("ws-copilot".into()))
}

#[test]
fn scenario_copilot_mcp_semantic_read() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Copilot reads editor info via MCP
    let req_info = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#;
    let resp_info = server.handle(req_info).expect("response");
    let json_info = JsonValue::parse(&resp_info).expect("valid json");

    assert!(json_info.get("error").is_none());
    let content_text = json_info
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");

    let parsed_info = JsonValue::parse(content_text).expect("parsed info");
    assert_eq!(
        parsed_info.get("workspace_id").and_then(|w| w.as_str()),
        Some("ws-copilot")
    );
    assert_eq!(
        parsed_info.get("revision").and_then(|r| r.as_u64()),
        Some(0)
    );

    // Copilot reads outline via MCP
    let req_outline = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#;
    let resp_outline = server.handle(req_outline).expect("response");
    let json_outline = JsonValue::parse(&resp_outline).expect("valid json");
    assert!(json_outline.get("error").is_none());
}

#[test]
fn scenario_copilot_proposal_only_role() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        CopilotEnterprisePolicy::default(),
        AgentRole::Reviewer,
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Direct edit".into(),
    };

    // Reviewer role cannot directly mutate buffer
    let err = adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op.clone()], "copilot-agent")
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("APPLY_TRANSACTION"));
    assert!(err.message.contains("Reviewer"));

    // Document unchanged
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 0);

    // Submitting proposal succeeds
    let proposal_id = adapter.submit_proposal(&[op]).expect("proposal succeeded");
    assert!(proposal_id.starts_with("prop-copilot-"));
}

#[test]
fn scenario_copilot_enterprise_deny() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let enterprise_policy = CopilotEnterprisePolicy::disabled(
        Some("contoso-corp".into()),
        "Contoso Enterprise policy strictly blocks external MCP registries.",
    );

    let adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        enterprise_policy,
        AgentRole::Editor,
        Arc::clone(&service),
    );

    // State query fails closed due to enterprise policy
    let err = adapter.query_editor_info().unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("disallows external MCP server"));
}

#[test]
fn scenario_copilot_install_reviewer_template() {
    let temp_dir =
        crate::test_tmp::temp_dir().join(format!("editxr-copilot-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);

    // Install spec reviewer template
    let installed_path =
        CopilotConfigManager::install_template(&temp_dir, CopilotAgentTemplateKind::SpecReviewer)
            .expect("installed");

    assert!(installed_path.exists());
    assert_eq!(
        installed_path.file_name().unwrap(),
        "editxr-spec-reviewer.agent.json"
    );

    let content = std::fs::read_to_string(&installed_path).expect("read content");
    assert!(content.contains("\"editxr-spec-reviewer\""));
    assert!(content.contains("\"read-only\""));
    assert!(content.contains("\"document_outline\""));

    // Clean up
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn scenario_copilot_existing_config_merge() {
    let existing_config = r#"{
  "mcpServers": {
    "github-tools": {
      "command": "gh",
      "args": ["mcp"]
    }
  },
  "customSettings": {
    "telemetry": false
  }
}"#;

    let merged =
        CopilotConfigManager::safe_merge(existing_config, "editxr", &["mcp"], "/path/to/repo")
            .expect("merged successfully");

    let parsed = JsonValue::parse(&merged).expect("valid merged json");

    // 1. Preserved pre-existing customSettings
    let custom = parsed.get("customSettings").expect("customSettings");
    assert_eq!(
        custom.get("telemetry").and_then(|t| t.as_bool()),
        Some(false)
    );

    // 2. Preserved pre-existing github-tools MCP server
    let servers = parsed.get("mcpServers").expect("mcpServers");
    let gh_tools = servers.get("github-tools").expect("github-tools preserved");
    assert_eq!(gh_tools.get("command").and_then(|c| c.as_str()), Some("gh"));

    // 3. Added editxr server safely
    let editxr_srv = servers.get("editxr").expect("editxr server added");
    assert_eq!(
        editxr_srv.get("command").and_then(|c| c.as_str()),
        Some("editxr")
    );

    // 4. Diff summary is generated
    let diff = CopilotConfigManager::diff_summary(existing_config, &merged);
    assert!(diff.contains("added safely"));
}

#[test]
fn copilot_preserves_canonical_source_and_single_writer() {
    // F-021-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        CopilotEnterprisePolicy::default(),
        AgentRole::Editor,
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Copilot single writer: ".into(),
    };

    let res = adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "copilot-writer")
        .expect("applied");

    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn copilot_user_visible_state_consistent_with_revision_and_workspace() {
    // F-021-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        CopilotEnterprisePolicy::default(),
        AgentRole::Editor,
        Arc::clone(&service),
    );

    let info_initial = adapter.query_editor_info().unwrap();
    assert_eq!(info_initial.revision, 0);
    assert_eq!(info_initial.workspace_id, "ws-copilot");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Mutated: ".into(),
    };
    adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "copilot-agent")
        .unwrap();

    let info_after = adapter.query_editor_info().unwrap();
    assert_eq!(info_after.revision, 1);
    assert_eq!(info_after.workspace_id, "ws-copilot");
}

#[test]
fn copilot_mcp_capability_and_revision_rules() {
    // F-021-EVT-01
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Stale revision rejection
    let req_stale = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-copilot","expected_revision":999,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"stale"}]}}}"#;
    let resp = server.handle(req_stale).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    assert!(json.get("error").is_some());
    let code = json
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_i64())
        .unwrap();
    assert_eq!(code, ApplicationErrorCode::RevisionConflict.code());
}

#[test]
fn copilot_install_template_writes_only_requested_config() {
    // F-021-EVT-02
    let temp_dir =
        crate::test_tmp::temp_dir().join(format!("editxr-copilot-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    // Place an unrelated file in target directory
    let unrelated = temp_dir.join("other_file.txt");
    std::fs::write(&unrelated, "unrelated content").unwrap();

    // Install SecurityReviewer template
    let installed = CopilotConfigManager::install_template(
        &temp_dir,
        CopilotAgentTemplateKind::SecurityReviewer,
    )
    .unwrap();

    assert!(installed.exists());

    // Verify unrelated file was untouched
    let read_unrelated = std::fs::read_to_string(&unrelated).unwrap();
    assert_eq!(read_unrelated, "unrelated content");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn copilot_enterprise_deny_keeps_integration_disabled() {
    // F-021-STA-01
    let policy = CopilotEnterprisePolicy::disabled(
        Some("enterprise-xyz".into()),
        "MCP disallowed by organization administrator.",
    );

    let res = policy.verify_mcp_permitted();
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert_eq!(err.organization_id, Some("enterprise-xyz".into()));
    assert!(err.reason.contains("disallows external MCP"));
}

#[test]
fn copilot_existing_config_not_overwritten_without_safe_merge() {
    // F-021-UNW-01
    let existing = r#"{"mcpServers":{"existing-server":{"command":"node","args":["server.js"]}}}"#;

    let merged =
        CopilotConfigManager::safe_merge(existing, "editxr", &["mcp"], "/my/workspace").unwrap();

    let parsed = JsonValue::parse(&merged).unwrap();
    let servers = parsed.get("mcpServers").unwrap();
    assert!(servers.get("existing-server").is_some());
    assert!(servers.get("editxr").is_some());
}

#[test]
fn copilot_enterprise_deny_retains_custom_reason() {
    // Verify that enterprise policy custom denial reasons are preserved and exposed (F-021-STA-01)
    let custom_reason = "Strict organization policy #99: MCP registries completely blocked.";
    let policy = CopilotEnterprisePolicy::disabled(Some("enterprise-sec".into()), custom_reason);

    let res = policy.verify_mcp_permitted();
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert_eq!(err.organization_id, Some("enterprise-sec".into()));
    assert!(err.reason.contains(custom_reason));

    // Verify adapter propagation
    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        policy,
        AgentRole::Editor,
        Arc::clone(&service),
    );
    let proto_err = adapter.query_editor_info().unwrap_err();
    assert_eq!(
        proto_err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(proto_err.message.contains(custom_reason));
}

#[test]
fn copilot_safe_merge_fails_on_malformed_json() {
    // F-021-UNW-01: ConfigMergeError::ParseError on invalid JSON syntax
    let malformed = r#"{"mcpServers": { unclosed json"#;
    let res = CopilotConfigManager::safe_merge(malformed, "editxr", &["mcp"], "/path");
    assert!(res.is_err());
    let editxr_ipc::copilot::ConfigMergeError::ParseError(msg) = res.unwrap_err() else {
        panic!("expected ConfigMergeError::ParseError");
    };
    assert!(!msg.is_empty());

    // Root not an object
    let not_object = r#"["not", "an", "object"]"#;
    let res = CopilotConfigManager::safe_merge(not_object, "editxr", &["mcp"], "/path");
    assert!(res.is_err());
    let editxr_ipc::copilot::ConfigMergeError::ParseError(msg) = res.unwrap_err() else {
        panic!("expected ConfigMergeError::ParseError");
    };
    assert!(msg.contains("Root is not a JSON object"));
}

#[test]
fn copilot_safe_merge_fails_on_conflicting_mcp_servers_type() {
    // F-021-UNW-01: ConfigMergeError::Conflict when mcpServers is not an object
    let conflict = r#"{"mcpServers": "should_be_an_object_not_a_string"}"#;
    let res = CopilotConfigManager::safe_merge(conflict, "editxr", &["mcp"], "/path");
    assert!(res.is_err());
    let editxr_ipc::copilot::ConfigMergeError::Conflict(msg) = res.unwrap_err() else {
        panic!("expected ConfigMergeError::Conflict");
    };
    assert!(msg.contains("Existing 'mcpServers' is not an object"));
}

#[test]
fn copilot_proposal_denied_for_read_only_agent() {
    // Read-only agent role cannot submit proposals
    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = CopilotIntegrationAdapter::for_role(
        "ws-copilot",
        CopilotEnterprisePolicy::default(),
        AgentRole::ReadOnly,
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Unauthorized proposal".into(),
    };

    let err = adapter.submit_proposal(&[op]).unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("PROPOSE_TRANSACTION"));
}

#[test]
fn copilot_enterprise_deny_empty_or_whitespace_reason_defaults_without_dangling_colon() {
    // F-021-STA-01: Empty or whitespace-only denial reasons default to standard message without trailing colon
    let policy_empty = CopilotEnterprisePolicy::disabled(Some("org-1".into()), "");
    let err_empty = policy_empty.verify_mcp_permitted().unwrap_err();
    assert_eq!(
        err_empty.reason,
        "Organization enterprise policy disallows external MCP server registration."
    );
    assert!(!err_empty.reason.ends_with(':'));
    assert!(!err_empty.reason.contains(": "));

    let policy_ws = CopilotEnterprisePolicy::disabled(Some("org-2".into()), "   \r\n\t  ");
    let err_ws = policy_ws.verify_mcp_permitted().unwrap_err();
    assert_eq!(
        err_ws.reason,
        "Organization enterprise policy disallows external MCP server registration."
    );
    assert!(!err_ws.reason.ends_with(':'));
}

#[test]
fn copilot_enterprise_deny_strips_control_characters() {
    // F-021-STA-01: Control characters (ESC, C0, C1, newlines) are stripped from denial reason
    let raw = "Policy rejection: \x1b]0;bad\x07\r\nAdministrative lock\x1b[2J";
    let policy = CopilotEnterprisePolicy::disabled(Some("org-sec".into()), raw);
    let err = policy.verify_mcp_permitted().unwrap_err();

    assert!(!err.reason.contains('\x1b'));
    assert!(!err.reason.contains('\x07'));
    assert!(!err.reason.contains('\r'));
    assert!(!err.reason.contains('\n'));
    assert!(err
        .reason
        .contains("Policy rejection: ]0;badAdministrative lock[2J"));
}
