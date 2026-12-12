//! Slice-local audit expiry invariants for out-of-order timestamps (EX-253).

use editxr_ipc::audit::{
    AgentApprovalRequest, AgentAuditManager, ApprovalStatus, AuditCategory, AuditEventInput,
    AuditRecord, RetentionPolicy,
};

const CATEGORIES: [AuditCategory; 4] = [
    AuditCategory::AgentTransaction,
    AuditCategory::ApprovalDecision,
    AuditCategory::SecurityAudit,
    AuditCategory::DiagnosticLog,
];

fn manager(retention_secs: u64) -> AgentAuditManager {
    AgentAuditManager::new(RetentionPolicy {
        max_records_per_category: 16,
        retention_secs,
    })
}

fn record(manager: &mut AgentAuditManager, category: AuditCategory, timestamp: u64) -> u64 {
    manager.record_event(AuditEventInput {
        timestamp_secs: timestamp,
        category,
        agent_id: Some("synthetic-agent"),
        workspace_id: "synthetic-workspace",
        buffer_revision: Some(timestamp),
        action: "synthetic-event",
        details: "synthetic-details",
    })
}

fn records(manager: &AgentAuditManager) -> Vec<Vec<AuditRecord>> {
    CATEGORIES
        .iter()
        .map(|&category| manager.get_records(category).into_iter().cloned().collect())
        .collect()
}

fn ids(manager: &AgentAuditManager, category: AuditCategory) -> Vec<u64> {
    manager
        .get_records(category)
        .iter()
        .map(|record| record.id)
        .collect()
}

fn stamps(manager: &AgentAuditManager, category: AuditCategory) -> Vec<u64> {
    manager
        .get_records(category)
        .iter()
        .map(|record| record.timestamp_secs)
        .collect()
}

fn pending(id: &str) -> AgentApprovalRequest {
    AgentApprovalRequest {
        request_id: id.into(),
        agent_id: "synthetic-agent".into(),
        workspace_id: "synthetic-workspace".into(),
        target_revision: 17,
        description: "synthetic approval".into(),
        status: ApprovalStatus::Pending,
        decision_reason: None,
        submitted_secs: 100,
    }
}

// traceability: untraced - R1096-253-AOT-01 expired records are removed regardless of position (EX-253).
// mutant: restore prefix-only popping; sort or reverse the survivors.
#[test]
fn aot_01_expired_middle_and_tail_are_removed() {
    let mut audit = manager(100);
    let mut expected_ids = Vec::new();
    for category in CATEGORIES {
        let issued: Vec<u64> = [950, 899, 900, 998, 1]
            .iter()
            .map(|&timestamp| record(&mut audit, category, timestamp))
            .collect();
        expected_ids.push(vec![issued[0], issued[2], issued[3]]);
    }
    let before = records(&audit);

    audit.prune_expired(1000);

    for (index, category) in CATEGORIES.into_iter().enumerate() {
        assert_eq!(ids(&audit, category), expected_ids[index], "{category:?}");
        assert_eq!(
            stamps(&audit, category),
            vec![950, 900, 998],
            "{category:?}"
        );
        let survivors: Vec<AuditRecord> = [0, 2, 3]
            .iter()
            .map(|&position| before[index][position].clone())
            .collect();
        assert_eq!(records(&audit)[index], survivors, "{category:?}");
    }
}

// traceability: untraced - R1096-253-AOT-02/03 boundary, zero window and saturating cutoff (EX-253).
// mutant: expire the cutoff timestamp; prune when the window is zero.
#[test]
fn aot_02_cutoff_and_unbounded_controls_preserve_state() {
    let mut audit = manager(100);
    record(&mut audit, AuditCategory::SecurityAudit, 899);
    record(&mut audit, AuditCategory::SecurityAudit, 900);
    record(&mut audit, AuditCategory::SecurityAudit, 901);
    record(&mut audit, AuditCategory::DiagnosticLog, 899);
    record(&mut audit, AuditCategory::DiagnosticLog, 900);
    audit
        .submit_approval_request(pending("kept-pending"))
        .unwrap();
    audit
        .submit_approval_request(pending("kept-decided"))
        .unwrap();
    audit
        .resolve_approval("kept-decided", true, Some("original decision"), 999)
        .unwrap();
    let pending_before = audit.get_approval_request("kept-pending").cloned();
    let decided_before = audit.get_approval_request("kept-decided").cloned();
    let decision_ids = ids(&audit, AuditCategory::ApprovalDecision);

    audit.prune_expired(1000);

    assert_eq!(stamps(&audit, AuditCategory::SecurityAudit), vec![900, 901]);
    assert_eq!(stamps(&audit, AuditCategory::DiagnosticLog), vec![900]);
    assert_eq!(ids(&audit, AuditCategory::SecurityAudit), vec![2, 3]);
    assert_eq!(ids(&audit, AuditCategory::DiagnosticLog), vec![5]);
    assert_eq!(ids(&audit, AuditCategory::ApprovalDecision), decision_ids);
    assert_eq!(
        audit.get_approval_request("kept-pending").cloned(),
        pending_before
    );
    assert_eq!(
        audit.get_approval_request("kept-decided").cloned(),
        decided_before
    );
    // Pruning neither renumbers records nor consumes IDs: five seeded records and one resolution above.
    let next = record(&mut audit, AuditCategory::AgentTransaction, 1000);
    assert_eq!(next, 7, "next id must continue after the last issued id");

    // Zero window: every record survives, however old.
    let mut unbounded = manager(0);
    for category in CATEGORIES {
        record(&mut unbounded, category, 1);
        record(&mut unbounded, category, 5);
    }
    let before = records(&unbounded);
    unbounded.prune_expired(1_000_000);
    assert_eq!(records(&unbounded), before);

    // Current time below the window: cutoff saturates at zero, nothing is removed.
    let mut young = manager(100);
    for category in CATEGORIES {
        record(&mut young, category, 7);
        record(&mut young, category, 0);
        record(&mut young, category, 50);
    }
    let before = records(&young);
    young.prune_expired(50);
    assert_eq!(records(&young), before);
    young.prune_expired(0);
    assert_eq!(records(&young), before);
}
