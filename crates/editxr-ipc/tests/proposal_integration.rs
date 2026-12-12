//! Integration tests for Agent Proposal Review (spec §19K, F-026).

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

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::capability::AgentRole;
use editxr_ipc::proposal::{ProposalDiff, ProposalManager, ProposalStatus};
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Overview\n\nInitial documentation text.\n\n## Next Steps\n\nPending items.\n";
    InMemoryControlService::new(doc, Some("ws-proposal".into()))
}

#[test]
fn scenario_proposal_submit_proposal() {
    let mut mgr = ProposalManager::new();
    let service = create_sample_service();
    let agent = ClientId("agent-writer".into());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "<!-- updated -->\n".into(),
    };

    let diff = ProposalDiff {
        description: "Add update marker".into(),
        target_blocks: vec!["blk_overview".into()],
        ops: vec![op],
    };

    let prop_id = mgr
        .submit_proposal(
            agent.clone(),
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .expect("proposal submitted");

    let prop = mgr.get_proposal(&prop_id).expect("proposal exists");
    assert_eq!(prop.author, agent);
    assert_eq!(prop.status, ProposalStatus::Pending);

    // Document rope MUST NOT be mutated by proposal submission (F-026-EVT-01)
    let (source, rev, _) = service.document_source().unwrap();
    assert!(!source.contains("<!-- updated -->"));
    assert_eq!(rev, 0);
}

#[test]
fn scenario_proposal_accept() {
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-writer".into());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "# Preamble\n\n".into(),
    };

    let diff = ProposalDiff {
        description: "Add preamble".into(),
        target_blocks: vec!["blk_preamble".into()],
        ops: vec![op],
    };

    let prop_id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    // Human accepts proposal
    let res = mgr
        .accept_proposal(&prop_id, &mut service, BufferRevision::INITIAL)
        .expect("proposal accepted");

    assert_eq!(res.revision, 1);
    let prop = mgr.get_proposal(&prop_id).unwrap();
    assert_eq!(prop.status, ProposalStatus::Accepted);

    // Document rope is now updated
    let (source, rev, _) = service.document_source().unwrap();
    assert!(source.contains("# Preamble\n\n"));
    assert_eq!(rev, 1);
}

#[test]
fn scenario_proposal_reject() {
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-writer".into());

    let diff = ProposalDiff {
        description: "Unwanted refactor".into(),
        target_blocks: vec!["blk_overview".into()],
        ops: vec![],
    };

    let prop_id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    // Human rejects proposal with explanation
    mgr.reject_proposal(&prop_id, Some("Too invasive for current sprint".into()))
        .expect("rejected");

    let prop = mgr.get_proposal(&prop_id).unwrap();
    assert_eq!(
        prop.status,
        ProposalStatus::Rejected {
            reason: Some("Too invasive for current sprint".into()),
        }
    );

    // Accepting a rejected proposal fails with code 1009
    let err = mgr
        .accept_proposal(&prop_id, &mut service, BufferRevision::INITIAL)
        .expect_err("rejected proposal cannot be accepted");
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::ProposalInvalidated.code()
    );
}

#[test]
fn scenario_proposal_invalidated_by_human_edit() {
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-writer".into());

    let diff = ProposalDiff {
        description: "Edit overview block".into(),
        target_blocks: vec!["blk_overview".into()],
        ops: vec![],
    };

    let prop_id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    // Human edits document, advancing revision from 0 to 1
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Human header\n".into(),
    };
    service
        .document_apply_transaction(
            "ws-proposal",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("human".into()),
        )
        .unwrap();

    // Proposal manager is informed of mutation
    let invalidated_count = mgr.on_document_mutated(
        "ws-proposal",
        BufferRevision::from_u64(1),
        &["blk_overview".to_string()],
    );
    assert_eq!(invalidated_count, 1);

    let prop = mgr.get_proposal(&prop_id).unwrap();
    assert!(matches!(prop.status, ProposalStatus::Invalidated { .. }));

    // Attempting to accept fails with ProposalInvalidated (1009)
    let err = mgr
        .accept_proposal(&prop_id, &mut service, BufferRevision::from_u64(1))
        .expect_err("Cannot accept invalidated proposal");
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::ProposalInvalidated.code()
    );
}

#[test]
fn scenario_proposal_from_reviewer_denied() {
    let mut mgr = ProposalManager::new();
    let agent = ClientId("reviewer-agent".into());

    let diff = ProposalDiff {
        description: "Unauthorized reviewer proposal".into(),
        target_blocks: vec![],
        ops: vec![],
    };

    // Reviewer proposals are disabled by policy
    mgr.set_reviewer_proposals_enabled(false);

    let err = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .expect_err("Reviewer role cannot submit proposals when policy disables them");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
}

#[test]
fn proposal_preserves_canonical_source_and_single_writer() {
    // F-026-UBI-01
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-test".into());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "// single writer\n".into(),
    };

    let diff = ProposalDiff {
        description: "Preserve single-writer".into(),
        target_blocks: vec![],
        ops: vec![op],
    };

    let id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    let res = mgr
        .accept_proposal(&id, &mut service, BufferRevision::INITIAL)
        .unwrap();
    assert_eq!(res.revision, 1);
}

#[test]
fn proposal_user_visible_state_consistent_with_revision_and_workspace() {
    // F-026-UBI-02
    let mut mgr = ProposalManager::new();
    let agent = ClientId("agent-test".into());

    let diff = ProposalDiff {
        description: "Consistency test".into(),
        target_blocks: vec!["blk_1".into()],
        ops: vec![],
    };

    let id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    let list = mgr.list_proposals("ws-proposal");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id);
    assert_eq!(list[0].workspace_id, "ws-proposal");
    assert_eq!(list[0].base_revision, BufferRevision::INITIAL);
}

#[test]
fn proposal_when_submitted_stores_without_mutating_rope() {
    // F-026-EVT-01
    let mut mgr = ProposalManager::new();
    let service = create_sample_service();
    let agent = ClientId("agent-proposer".into());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Mutating text\n".into(),
    };

    let diff = ProposalDiff {
        description: "Test non-mutating storage".into(),
        target_blocks: vec!["blk_target".into()],
        ops: vec![op],
    };

    let id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    assert!(mgr.get_proposal(&id).is_some());

    // Rope is unchanged
    let (source, rev, _) = service.document_source().unwrap();
    assert!(!source.contains("Mutating text"));
    assert_eq!(rev, 0);
}

#[test]
fn proposal_when_human_accepts_commits_through_transaction_engine() {
    // F-026-EVT-02
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-accepted".into());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "# Committed Title\n\n".into(),
    };

    let diff = ProposalDiff {
        description: "Apply title".into(),
        target_blocks: vec![],
        ops: vec![op],
    };

    let id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    let res = mgr
        .accept_proposal(&id, &mut service, BufferRevision::INITIAL)
        .unwrap();
    assert_eq!(res.revision, 1);

    let (src, rev, _) = service.document_source().unwrap();
    assert!(src.contains("# Committed Title\n\n"));
    assert_eq!(rev, 1);
}

#[test]
fn proposal_stale_base_marked_invalidated_or_requires_refresh() {
    // F-026-STA-01
    let mut mgr = ProposalManager::new();
    let mut service = create_sample_service();
    let agent = ClientId("agent-stale".into());

    let diff = ProposalDiff {
        description: "Stale proposal".into(),
        target_blocks: vec![],
        ops: vec![],
    };

    let id = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-proposal",
            "ws-proposal",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    // Pass current_rev = 1 when proposal was base_rev = 0
    let err = mgr
        .accept_proposal(&id, &mut service, BufferRevision::from_u64(1))
        .expect_err("Stale proposal must fail");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::ProposalInvalidated.code()
    );
}

#[test]
fn proposal_unauthorized_target_rejected_before_storing() {
    // F-026-UNW-01
    let mut mgr = ProposalManager::new();
    let agent = ClientId("agent-intruder".into());

    let diff = ProposalDiff {
        description: "Cross-workspace injection".into(),
        target_blocks: vec![],
        ops: vec![],
    };

    // Target workspace does not match active workspace
    let err = mgr
        .submit_proposal(
            agent,
            AgentRole::Reviewer,
            "ws-unauthorized",
            "ws-active",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .expect_err("Unauthorized workspace target must be rejected");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::WorkspaceMismatch.code()
    );
    assert_eq!(mgr.list_proposals("ws-unauthorized").len(), 0);
}
