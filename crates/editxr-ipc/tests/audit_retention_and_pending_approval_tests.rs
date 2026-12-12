//! Slice-local audit retention and approval submission invariants (EX-253).

use editxr_ipc::audit::{
    AgentApprovalRequest, AgentAuditManager, ApprovalStatus, AuditCategory, AuditError,
    AuditEventInput, AuditRecord, RetentionPolicy,
};

const CATEGORIES: [AuditCategory; 4] = [
    AuditCategory::AgentTransaction,
    AuditCategory::ApprovalDecision,
    AuditCategory::SecurityAudit,
    AuditCategory::DiagnosticLog,
];

fn manager(capacity: usize) -> AgentAuditManager {
    AgentAuditManager::new(RetentionPolicy {
        max_records_per_category: capacity,
        retention_secs: 0,
    })
}

fn record(manager: &mut AgentAuditManager, category: AuditCategory, sequence: u64) -> u64 {
    manager.record_event(AuditEventInput {
        timestamp_secs: sequence,
        category,
        agent_id: Some("synthetic-agent"),
        workspace_id: "synthetic-workspace",
        buffer_revision: Some(sequence),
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

fn pending(id: &str) -> AgentApprovalRequest {
    AgentApprovalRequest {
        request_id: id.into(),
        agent_id: "synthetic-agent".into(),
        workspace_id: "空間".into(),
        target_revision: 17,
        description: "synthetic approval".into(),
        status: ApprovalStatus::Pending,
        decision_reason: None,
        submitted_secs: 100,
    }
}

fn assert_refused_without_mutation(candidate: &AgentApprovalRequest) {
    let mut audit = manager(8);
    for category in CATEGORIES {
        record(&mut audit, category, 10);
    }
    let existing = pending("existing-pending");
    audit.submit_approval_request(existing.clone()).unwrap();
    audit
        .submit_approval_request(pending("existing-resolved"))
        .unwrap();
    audit
        .resolve_approval("existing-resolved", false, Some("original decision"), 101)
        .unwrap();
    let resolved = audit
        .get_approval_request("existing-resolved")
        .unwrap()
        .clone();
    let before = records(&audit);
    let id = candidate.request_id.clone();
    assert!(audit.get_approval_request(&id).is_none());
    for _ in 0..2 {
        let result = audit.submit_approval_request(candidate.clone());
        assert!(
            matches!(&result, Err(AuditError::PreconditionFailed(reason)) if !reason.is_empty()),
            "{result:?}"
        );
        assert_eq!(audit.get_approval_request(&id), None);
        assert_eq!(
            audit.get_approval_request("existing-pending"),
            Some(&existing)
        );
        assert_eq!(
            audit.get_approval_request("existing-resolved"),
            Some(&resolved)
        );
        assert_eq!(records(&audit), before);
    }
    // Four seed events + one resolution: rejected submission must allocate no audit IDs.
    assert_eq!(record(&mut audit, AuditCategory::DiagnosticLog, 200), 6);
}

// traceability: untraced - R1077-253-AURA-01 supplemental zero retention boundary (EX-253).
// mutant: remove zero-cap return, allowing push_back to retain one record.
#[test]
fn aura_01_zero_capacity_retains_nothing_with_global_monotonic_ids() {
    let mut audit = manager(0);
    let mut expected = 1;
    for _ in 0..3 {
        for category in CATEGORIES {
            assert_eq!(record(&mut audit, category, expected), expected);
            expected += 1;
            for stored in records(&audit) {
                assert!(stored.is_empty(), "zero capacity retained {stored:?}");
            }
        }
    }
    assert_eq!(expected, 13);
}

// traceability: untraced - R1077-253-AURA-02 positive FIFO/category preservation control (EX-253).
// mutant: evict the newest record with pop_back instead of the oldest with pop_front.
#[test]
fn aura_02_positive_capacity_keeps_newest_records_and_isolates_categories() {
    for capacity in [1, 2, 3] {
        let mut audit = manager(capacity);
        let mut id = 1;
        for category in CATEGORIES {
            record(&mut audit, category, id);
            id += 1;
        }
        for category in CATEGORIES {
            let mut expected: Vec<AuditRecord> =
                audit.get_records(category).into_iter().cloned().collect();
            for _ in 0..capacity + 2 {
                let before = records(&audit);
                assert_eq!(record(&mut audit, category, id), id);
                expected.push(AuditRecord {
                    id,
                    timestamp_secs: id,
                    category,
                    agent_id: Some("synthetic-agent".into()),
                    workspace_id: "synthetic-workspace".into(),
                    buffer_revision: Some(id),
                    action: "synthetic-event".into(),
                    details: "synthetic-details".into(),
                });
                id += 1;
                if expected.len() > capacity {
                    expected.remove(0);
                }
                assert_eq!(
                    audit
                        .get_records(category)
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>(),
                    expected
                );
                for (index, other) in CATEGORIES.iter().enumerate() {
                    if *other != category {
                        assert_eq!(
                            audit
                                .get_records(*other)
                                .into_iter()
                                .cloned()
                                .collect::<Vec<_>>(),
                            before[index]
                        );
                    }
                }
            }
        }
    }
}

// traceability: untraced - R1077-253-AURA-03 terminal submission refusal without state mutation (EX-253).
// mutant: allow Approved or Rejected through the Pending-only guard.
#[test]
fn aura_03_terminal_requests_refuse_without_mutation() {
    for status in [ApprovalStatus::Approved, ApprovalStatus::Rejected] {
        let mut request = pending("new-terminal");
        request.status = status;
        assert_refused_without_mutation(&request);
    }
}

// traceability: untraced - R1077-253-AURA-03 workspace precondition (EX-253).
// mutant: remove the empty workspace guard.
#[test]
fn aura_03_empty_workspace_refuses_without_mutation() {
    let mut request = pending("new-workspace");
    request.workspace_id.clear();
    assert_refused_without_mutation(&request);
}

// traceability: untraced - R1077-253-AURA-03 preset-reason precondition including Some(empty) (EX-253).
// mutant: remove decision_reason.is_some rejection.
#[test]
fn aura_03_preset_reason_refuses_without_mutation() {
    for reason in ["", "synthetic decision", "理由\0e\u{301}"] {
        let mut request = pending("new-reason");
        request.decision_reason = Some(reason.into());
        assert_refused_without_mutation(&request);
    }
}

// traceability: untraced - R1077-253-AURA-04 valid Pending and one-time decision control (EX-253).
// mutant: refuse Pending instead of non-Pending requests.
#[test]
fn aura_04_valid_pending_resolves_once_and_records_the_decision() {
    let capacity = 2;
    for approved in [false, true] {
        for workspace in ["空間", " "] {
            for reason in [None, Some(""), Some("理由\0e\u{301}")] {
                let mut audit = manager(capacity);
                let mut request = pending("valid");
                request.workspace_id = workspace.into();
                audit.submit_approval_request(request.clone()).unwrap();
                assert_eq!(audit.get_approval_request("valid"), Some(&request));
                assert!(records(&audit).iter().all(Vec::is_empty));
                let status = if approved {
                    ApprovalStatus::Approved
                } else {
                    ApprovalStatus::Rejected
                };
                assert_eq!(
                    audit.resolve_approval("valid", approved, reason, 101),
                    Ok(status)
                );
                request.status = status;
                request.decision_reason = reason.map(str::to_owned);
                assert_eq!(audit.get_approval_request("valid"), Some(&request));
                let actual: Vec<_> = audit
                    .get_records(AuditCategory::ApprovalDecision)
                    .into_iter()
                    .cloned()
                    .collect();
                let expected = AuditRecord {
                    id: 1,
                    timestamp_secs: 101,
                    category: AuditCategory::ApprovalDecision,
                    agent_id: Some(request.agent_id.clone()),
                    workspace_id: workspace.into(),
                    buffer_revision: Some(17),
                    action: if approved {
                        "APPROVAL_GRANTED"
                    } else {
                        "APPROVAL_REJECTED"
                    }
                    .into(),
                    details: format!(
                        "request_id=valid, agent_id=synthetic-agent, reason={}",
                        reason.unwrap_or("none")
                    ),
                };
                assert_eq!(
                    actual,
                    if capacity == 0 {
                        vec![]
                    } else {
                        vec![expected]
                    }
                );
                let before = records(&audit);
                assert_eq!(
                    audit.resolve_approval("valid", !approved, Some("replacement"), 102),
                    Err(AuditError::AlreadyResolved("valid".into()))
                );
                assert_eq!(audit.get_approval_request("valid"), Some(&request));
                assert_eq!(records(&audit), before);
                assert_eq!(record(&mut audit, AuditCategory::DiagnosticLog, 103), 2);
            }
        }
    }
}

// traceability: untraced - retained empty identity/duplicate-ID typed errors, independent of AURA repair (EX-253).
// mutant: remove request_id.is_empty refusal.
#[test]
fn aura_05_existing_identity_and_duplicate_refusals_stay_unchanged() {
    let mut audit = manager(2);
    let request = pending("existing");
    audit.submit_approval_request(request.clone()).unwrap();
    for field in ["request", "agent"] {
        let mut invalid = pending("invalid");
        if field == "request" {
            invalid.request_id.clear();
        } else {
            invalid.agent_id.clear();
        }
        let id = invalid.request_id.clone();
        assert!(matches!(
            audit.submit_approval_request(invalid),
            Err(AuditError::PreconditionFailed(_))
        ));
        assert_eq!(audit.get_approval_request(&id), None);
    }
    let mut duplicate = request.clone();
    duplicate.description = "replacement".into();
    assert_eq!(
        audit.submit_approval_request(duplicate),
        Err(AuditError::PreconditionFailed(
            "duplicate request_id: existing".into()
        ))
    );
    assert_eq!(audit.get_approval_request("existing"), Some(&request));
    assert!(records(&audit).iter().all(Vec::is_empty));
}
