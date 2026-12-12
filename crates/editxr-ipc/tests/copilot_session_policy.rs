//! R413M policy registry semantics without a provider or filesystem.
use editxr_ipc::copilot::{CopilotEnterprisePolicy, CopilotIntegrationAdapter};
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::AgentRole;
use std::sync::{Arc, RwLock};

// traceability: untraced #413 - R413M-08 registry enforcement; manifest mapping explicitly deferred.
// mutant: ignore a nonempty registry list excluding editxr and local.
#[test]
fn r413m_08_registries_are_carried_unchanged_and_enforced() {
    for (registries, allowed) in [
        (vec![], true),
        (vec!["other", "local", "other"], true),
        (vec!["editxr", "local"], true),
        (vec!["other"], false),
        (vec!["LOCAL"], false),
    ] {
        let policy = CopilotEnterprisePolicy {
            allowed_registries: registries.iter().map(|s| (*s).to_string()).collect(),
            ..CopilotEnterprisePolicy::default()
        };
        let adapter = CopilotIntegrationAdapter::for_role(
            "workspace",
            policy.clone(),
            AgentRole::ReadOnly,
            Arc::new(RwLock::new(InMemoryControlService::new("# Fixture", None))),
        );
        assert_eq!(adapter.enterprise_policy, policy);
        assert_eq!(
            adapter.query_editor_info().is_ok(),
            allowed,
            "{registries:?}"
        );
    }
}

// traceability: untraced #413 - R413M-03/08 MCP service defense; manifest mapping explicitly deferred.
// mutant: bypass check_session_operation in the adapter service implementation.
#[test]
fn r413m_03_08_adapter_checks_policy_and_capability_at_the_service_boundary() {
    use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
    use editxr_ipc::service::EditorControlService;
    let shared = Arc::new(RwLock::new(InMemoryControlService::new("# Fixture", None)));
    let mut adapter = CopilotIntegrationAdapter::for_role(
        "default",
        CopilotEnterprisePolicy::default(),
        AgentRole::ReadOnly,
        Arc::clone(&shared),
    );
    let before = adapter.document_source().unwrap();
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "changed".into(),
    };
    assert_eq!(
        adapter
            .document_apply_transaction(
                "default",
                BufferRevision::INITIAL,
                vec![op],
                ClientId("fake".into())
            )
            .unwrap_err()
            .code
            .code(),
        1003
    );
    assert_eq!(
        adapter
            .editor_focus_block("blk_line_0")
            .unwrap_err()
            .code
            .code(),
        1003
    );
    assert_eq!(
        adapter
            .editor_jump_to_heading("Fixture")
            .unwrap_err()
            .code
            .code(),
        1003
    );
    assert_eq!(adapter.document_source().unwrap(), before);
    assert!(!adapter
        .editor_info()
        .unwrap()
        .capabilities
        .iter()
        .any(|cap| cap == "apply_transaction"));
    adapter.enterprise_policy.mcp_allowed = false;
    assert_eq!(adapter.document_source().unwrap_err().code.code(), 1003);
    assert_eq!(adapter.document_outline().unwrap_err().code.code(), 1003);
    assert_eq!(
        adapter
            .document_get_block("blk_line_0")
            .unwrap_err()
            .code
            .code(),
        1003
    );
    assert_eq!(
        adapter.document_get_range(0, 1).unwrap_err().code.code(),
        1003
    );
    assert_eq!(adapter.selection_state().unwrap_err().code.code(), 1003);
    assert_eq!(adapter.git_status().unwrap_err().code.code(), 1003);
    assert_eq!(adapter.document_validate().unwrap_err().code.code(), 1003);
    assert_eq!(
        adapter
            .dispatch_intent("format", "text", None)
            .unwrap_err()
            .code
            .code(),
        1003
    );
    assert_eq!(shared.read().unwrap().document_source().unwrap(), before);
}
