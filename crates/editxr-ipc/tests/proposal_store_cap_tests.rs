//! PSC-01..03: retained-record admission policy for the reusable IPC manager (EX-418).
use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::capability::AgentRole;
use editxr_ipc::proposal::{
    AgentProposal, ProposalDiff, ProposalId, ProposalManager, ProposalStatus,
};
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use std::collections::HashSet;

fn submit(
    m: &mut ProposalManager,
    ws: &str,
    role: AgentRole,
    rev: BufferRevision,
) -> Result<ProposalId, ProtocolError> {
    m.submit_proposal(
        ClientId("cap-reviewer".into()),
        role,
        ws,
        ws,
        rev,
        ProposalDiff {
            description: "bounded review history".into(),
            target_blocks: vec!["start".into()],
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("start".into()),
                    affinity: Affinity::After,
                },
                text: "reviewed insertion\n".into(),
            }],
        },
        42,
    )
}
fn records(m: &ProposalManager, ids: &[ProposalId]) -> Vec<AgentProposal> {
    ids.iter()
        .map(|id| m.get_proposal(id).expect("history retained").clone())
        .collect()
}
fn full_error(r: Result<ProposalId, ProtocolError>) {
    let e = r.expect_err("33rd retained proposal must be refused");
    assert_eq!(
        e.code,
        ErrorCode::Application(ApplicationErrorCode::ResourceLimit)
    );
    assert_eq!(e.code.code(), 1006);
    assert!(e.message.contains("proposal storage full"), "{}", e.message);
}

// traceability: untraced - PSC-01/03 exact 31/32/33 retained-record boundary (EX-418).
// mutant: disable admission bound, use > instead of >=, or refuse prematurely at 31.
#[test]
fn psc_01_exact_boundary_retains_distinct_retrievable_records() {
    let mut m = ProposalManager::new();
    let mut ids = Vec::new();
    for _ in 0..31 {
        ids.push(submit(&mut m, "a", AgentRole::Reviewer, BufferRevision::INITIAL).unwrap());
    }
    assert_eq!(m.list_proposals("a").len(), 31);
    ids.push(
        submit(&mut m, "a", AgentRole::Reviewer, BufferRevision::INITIAL)
            .expect("32nd slot usable"),
    );
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 32);
    assert_eq!(m.list_proposals("a").len(), 32);
    let before = records(&m, &ids);
    let result = submit(&mut m, "a", AgentRole::Reviewer, BufferRevision::INITIAL);
    assert_eq!(records(&m, &ids), before);
    assert_eq!(m.list_proposals("a").len(), 32);
    full_error(result);
}

// traceability: untraced - PSC-02/03 total history across workspaces and terminal states (EX-418).
// mutant: count only Pending records, or evict one record when refusing a full store.
#[test]
fn psc_02_terminal_history_and_documents_survive_total_quota_refusal() {
    let mut m = ProposalManager::default();
    let mut a = InMemoryControlService::new("Original A\n", Some("a".into()));
    let mut b = InMemoryControlService::new("Original B\n", Some("b".into()));
    let mut ids = Vec::new();
    for n in 0..32 {
        let (ws, service) = if n % 2 == 0 {
            ("a", &mut a)
        } else {
            ("b", &mut b)
        };
        let rev = BufferRevision::from_u64(service.document_source().unwrap().1);
        let id = submit(&mut m, ws, AgentRole::Reviewer, rev).unwrap();
        let stale_rev = BufferRevision::from_u64(service.document_source().unwrap().1 + 1);
        match n % 4 {
            1 => {
                m.accept_proposal(&id, service, rev).unwrap();
            }
            2 => {
                m.reject_proposal(&id, Some("human rationale 理由".into()))
                    .unwrap();
            }
            3 => {
                m.accept_proposal(&id, service, stale_rev)
                    .expect_err("stale invalidates");
            }
            _ => {}
        }
        ids.push(id);
    }
    let before = records(&m, &ids);
    for terminal in [
        ProposalStatus::Accepted,
        ProposalStatus::Rejected {
            reason: Some("human rationale 理由".into()),
        },
    ] {
        assert!(before.iter().any(|p| p.status == terminal));
    }
    assert!(before
        .iter()
        .any(|p| matches!(p.status, ProposalStatus::Invalidated { .. })));
    assert!(before.iter().any(|p| p.status == ProposalStatus::Pending));
    assert_eq!(
        (m.list_proposals("a").len(), m.list_proposals("b").len()),
        (16, 16)
    );
    let documents = (a.document_source().unwrap(), b.document_source().unwrap());
    for ws in ["a", "b", "new-workspace"] {
        let result = submit(&mut m, ws, AgentRole::Reviewer, BufferRevision::INITIAL);
        assert_eq!(
            records(&m, &ids),
            before,
            "refusal must not evict or alter history"
        );
        assert_eq!(
            (m.list_proposals("a").len(), m.list_proposals("b").len()),
            (16, 16)
        );
        assert!(m.list_proposals("new-workspace").is_empty());
        assert_eq!(
            (a.document_source().unwrap(), b.document_source().unwrap()),
            documents
        );
        full_error(result);
    }
}

// traceability: untraced - PSC-03 existing authority ordering and independent empty manager (EX-418).
// mutant: place capacity refusal before existing workspace/role policy, or reject all admissions.
#[test]
fn psc_03_workspace_and_role_denials_keep_precedence_at_empty_and_full() {
    for count in [0, 32] {
        let mut m = ProposalManager::new();
        let ids: Vec<_> = (0..count)
            .map(|_| submit(&mut m, "a", AgentRole::Reviewer, BufferRevision::INITIAL).unwrap())
            .collect();
        let before = records(&m, &ids);
        let mismatch = m
            .submit_proposal(
                ClientId("agent".into()),
                AgentRole::Reviewer,
                "foreign",
                "a",
                BufferRevision::INITIAL,
                ProposalDiff {
                    description: "x".into(),
                    target_blocks: vec![],
                    ops: vec![],
                },
                0,
            )
            .unwrap_err();
        assert_eq!(
            mismatch.code,
            ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch)
        );
        let observer =
            submit(&mut m, "a", AgentRole::ReadOnly, BufferRevision::INITIAL).unwrap_err();
        assert_eq!(
            observer.code,
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied)
        );
        m.set_reviewer_proposals_enabled(false);
        let reviewer =
            submit(&mut m, "a", AgentRole::Reviewer, BufferRevision::INITIAL).unwrap_err();
        assert_eq!(
            reviewer.code,
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied)
        );
        assert_eq!(records(&m, &ids), before);
        assert_eq!(m.list_proposals("a").len(), count);
        let mut fresh = ProposalManager::default();
        let id = submit(
            &mut fresh,
            "a",
            AgentRole::Reviewer,
            BufferRevision::INITIAL,
        )
        .unwrap();
        assert_eq!(
            fresh.get_proposal(&id).unwrap().status,
            ProposalStatus::Pending
        );
    }
}
