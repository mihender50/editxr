//! Tests for F-047 Agent Approval / Audit Retention.

use editxr_core::state::EditorState;
use editxr_ipc::audit::{
    AgentApprovalRequest, AgentAuditManager, ApprovalStatus, AuditCategory, AuditError,
    AuditEventInput, RetentionPolicy,
};

#[test]
fn agent_approval_audit_preserves_canonical_source_and_revision() {
    // F-047-UBI-01: The system shall implement Agent Approval / Audit Retention without bypassing
    // the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let policy = RetentionPolicy {
        max_records_per_category: 3,
        retention_secs: 3600,
    };
    let mut manager = AgentAuditManager::new(policy);

    // 1. Submit approval request
    let request = AgentApprovalRequest {
        request_id: "req-101".to_string(),
        agent_id: "claude-code".to_string(),
        workspace_id: "ws-editxr".to_string(),
        target_revision: 5,
        description: "Refactor headings into title case".to_string(),
        status: ApprovalStatus::Pending,
        decision_reason: None,
        submitted_secs: 1000,
    };
    manager
        .submit_approval_request(request)
        .expect("submit succeeds");

    // Verify pending status
    let pending_req = manager.get_approval_request("req-101").unwrap();
    assert_eq!(pending_req.status, ApprovalStatus::Pending);

    // 2. Resolve approval: Approved
    let status = manager
        .resolve_approval("req-101", true, Some("Approved by lead"), 1050)
        .expect("resolve succeeds");
    assert_eq!(status, ApprovalStatus::Approved);

    // 3. Verify category separation (P2-03)
    let approval_records = manager.get_records(AuditCategory::ApprovalDecision);
    assert_eq!(approval_records.len(), 1);
    assert_eq!(approval_records[0].action, "APPROVAL_GRANTED");
    assert_eq!(approval_records[0].agent_id.as_deref(), Some("claude-code"));
    assert_eq!(approval_records[0].buffer_revision, Some(5));

    // 4. Record agent transactions
    for i in 1..=4 {
        let details = format!("transaction {i}");
        manager.record_event(AuditEventInput {
            timestamp_secs: 1100 + i,
            category: AuditCategory::AgentTransaction,
            agent_id: Some("claude-code"),
            workspace_id: "ws-editxr",
            buffer_revision: Some(i),
            action: "APPLY_TRANSACTION",
            details: &details,
        });
    }

    // Capacity bound enforced (max 3 records)
    let tx_records = manager.get_records(AuditCategory::AgentTransaction);
    assert_eq!(tx_records.len(), 3);
    // Oldest record (seq 1) was pruned
    assert_eq!(tx_records[0].buffer_revision, Some(2));
    assert_eq!(tx_records[2].buffer_revision, Some(4));

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn agent_approval_audit_failed_preconditions_preserves_canonical_state() {
    // F-047-UNW-01: If Agent Approval / Audit Retention cannot complete its preconditions or external
    // effects, the system shall preserve the last valid canonical document state and report the failure without partial mutation.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut manager = AgentAuditManager::new(RetentionPolicy::default());

    // 1. Empty agent_id fails with PreconditionFailed
    let invalid_agent = AgentApprovalRequest {
        request_id: "req-err-1".to_string(),
        agent_id: String::new(), // Invalid!
        workspace_id: "ws-1".to_string(),
        target_revision: 0,
        description: "noop".to_string(),
        status: ApprovalStatus::Pending,
        decision_reason: None,
        submitted_secs: 100,
    };
    assert!(matches!(
        manager.submit_approval_request(invalid_agent),
        Err(AuditError::PreconditionFailed(_))
    ));

    // 2. Resolve nonexistent request fails with RequestNotFound
    let err = manager
        .resolve_approval("unknown-req", true, None, 200)
        .expect_err("must fail");
    assert_eq!(err, AuditError::RequestNotFound("unknown-req".to_string()));

    // 3. Human rejection preserves document state and records rejection audit
    let valid_req = AgentApprovalRequest {
        request_id: "req-reject-me".to_string(),
        agent_id: "unverified-agent".to_string(),
        workspace_id: "ws-1".to_string(),
        target_revision: 10,
        description: "Dangerous operation".to_string(),
        status: ApprovalStatus::Pending,
        decision_reason: None,
        submitted_secs: 300,
    };
    manager
        .submit_approval_request(valid_req)
        .expect("submission valid");

    let rejected_status = manager
        .resolve_approval("req-reject-me", false, Some("Policy violation"), 350)
        .expect("rejection resolution succeeds");
    assert_eq!(rejected_status, ApprovalStatus::Rejected);

    // Resolving again fails with AlreadyResolved
    let err_double = manager
        .resolve_approval("req-reject-me", true, None, 400)
        .expect_err("cannot resolve twice");
    assert_eq!(
        err_double,
        AuditError::AlreadyResolved("req-reject-me".to_string())
    );

    let records = manager.get_records(AuditCategory::ApprovalDecision);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].action, "APPROVAL_REJECTED");
    assert!(records[0].details.contains("Policy violation"));

    // Document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}
