//! Pending-only rejection contract for the post-v1 #418 lifecycle slice.

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::capability::AgentRole;
use editxr_ipc::proposal::{ProposalDiff, ProposalId, ProposalManager, ProposalStatus};
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode};
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

const WORKSPACE: &str = "reject-lifecycle";

fn service() -> InMemoryControlService {
    InMemoryControlService::new("Original document\n", Some(WORKSPACE.into()))
}

fn submit(manager: &mut ProposalManager) -> ProposalId {
    manager
        .submit_proposal(
            ClientId("reviewer".into()),
            AgentRole::Reviewer,
            WORKSPACE,
            WORKSPACE,
            BufferRevision::INITIAL,
            ProposalDiff {
                description: "Insert reviewed text".into(),
                target_blocks: vec!["first-block".into()],
                ops: vec![EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: AnchorId("start".into()),
                        affinity: Affinity::After,
                    },
                    text: "Reviewed insertion\n".into(),
                }],
            },
            1234,
        )
        .expect("valid in-memory proposal")
}

fn assert_terminal_refusal(manager: &mut ProposalManager, id: &ProposalId) {
    let before = manager.get_proposal(id).unwrap().clone();
    assert_ne!(before.status, ProposalStatus::Pending);
    for new_reason in [None, Some(String::new()), Some("replacement 理由\0".into())] {
        let result = manager.reject_proposal(id, new_reason);
        assert_eq!(
            manager.get_proposal(id),
            Some(&before),
            "terminal proposal and original reason must remain unchanged"
        );
        let error = result.expect_err("terminal rejection must refuse");
        assert_eq!(
            error.code,
            ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated)
        );
        assert_eq!(error.code.code(), 1009);
    }
}

// traceability: untraced - post-v1 R1077-418-PRTS-01 contract (EX-418).
// mutant: permit Accepted through the Pending-only rejection guard.
#[test]
fn r1077_prts_01_accepted_proposal_cannot_be_rejected() {
    let mut manager = ProposalManager::new();
    let mut document = service();
    let id = submit(&mut manager);
    manager
        .accept_proposal(&id, &mut document, BufferRevision::INITIAL)
        .unwrap();
    assert_eq!(
        manager.get_proposal(&id).unwrap().status,
        ProposalStatus::Accepted
    );
    let before = document.document_source().unwrap();
    assert!(before.0.contains("Reviewed insertion\n"));
    assert_eq!(before.1, 1);
    assert_terminal_refusal(&mut manager, &id);
    assert_eq!(document.document_source().unwrap(), before);
}

// traceability: untraced - post-v1 R1077-418-PRTS-02 original rejection reason (EX-418).
// mutant: permit Rejected through the Pending-only rejection guard.
#[test]
fn r1077_prts_02_rejected_proposal_preserves_original_reason() {
    for original_reason in [None, Some(String::new()), Some("first 理由\0".into())] {
        let mut manager = ProposalManager::new();
        let id = submit(&mut manager);
        manager
            .reject_proposal(&id, original_reason.clone())
            .unwrap();
        assert_eq!(
            manager.get_proposal(&id).unwrap().status,
            ProposalStatus::Rejected {
                reason: original_reason
            }
        );
        assert_terminal_refusal(&mut manager, &id);
    }
}

// traceability: untraced - post-v1 R1077-418-PRTS-02 invalidation reason (EX-418).
// mutant: permit Invalidated through the Pending-only rejection guard.
#[test]
fn r1077_prts_03_invalidated_proposal_preserves_original_reason() {
    for invalidate_by_notification in [true, false] {
        let mut manager = ProposalManager::new();
        let mut document = service();
        let id = submit(&mut manager);
        if invalidate_by_notification {
            assert_eq!(
                manager.on_document_mutated(
                    WORKSPACE,
                    BufferRevision::from_u64(1),
                    &["first-block".into()],
                ),
                1
            );
        } else {
            let error = manager
                .accept_proposal(&id, &mut document, BufferRevision::from_u64(1))
                .expect_err("stale acceptance must invalidate");
            assert_eq!(error.code.code(), 1009);
        }
        assert!(matches!(
            &manager.get_proposal(&id).unwrap().status,
            ProposalStatus::Invalidated { reason } if !reason.is_empty()
        ));
        let before = document.document_source().unwrap();
        assert_terminal_refusal(&mut manager, &id);
        assert_eq!(document.document_source().unwrap(), before);
    }
}

// traceability: untraced - post-v1 R1077-418-PRTS-03 preserved unknown-ID refusal (EX-418).
// mutant: change the unknown-ID error in reject_proposal to InternalError.
#[test]
fn r1077_prts_04_unknown_id_preserves_stored_proposals() {
    let mut manager = ProposalManager::new();
    let pending = submit(&mut manager);
    let rejected = submit(&mut manager);
    manager
        .reject_proposal(&rejected, Some("original".into()))
        .unwrap();
    let before_pending = manager.get_proposal(&pending).unwrap().clone();
    let before_rejected = manager.get_proposal(&rejected).unwrap().clone();
    for unknown in ["", "not-stored", "unknown 理由\0"] {
        let error = manager
            .reject_proposal(&ProposalId(unknown.into()), Some("new".into()))
            .expect_err("unknown ID must refuse");
        assert_eq!(
            error.code,
            ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams)
        );
        assert_eq!(manager.get_proposal(&pending), Some(&before_pending));
        assert_eq!(manager.get_proposal(&rejected), Some(&before_rejected));
        assert_eq!(manager.list_proposals(WORKSPACE).len(), 2);
    }
}

// traceability: untraced - post-v1 R1077-418-PRTS-04 preserved Pending rejection (EX-418).
// mutant: refuse Pending proposals as well as terminal ones.
#[test]
fn r1077_prts_05_pending_rejects_with_supplied_reason_and_cannot_be_accepted() {
    for reason in [None, Some(String::new()), Some("human 理由\0".into())] {
        let mut manager = ProposalManager::new();
        let mut document = service();
        let id = submit(&mut manager);
        let mut expected = manager.get_proposal(&id).unwrap().clone();
        let before_document = document.document_source().unwrap();
        assert_eq!(manager.reject_proposal(&id, reason.clone()), Ok(()));
        expected.status = ProposalStatus::Rejected { reason };
        assert_eq!(manager.get_proposal(&id), Some(&expected));
        let error = manager
            .accept_proposal(&id, &mut document, BufferRevision::INITIAL)
            .expect_err("rejected proposal must never be applied");
        assert_eq!(error.code.code(), 1009);
        assert_eq!(manager.get_proposal(&id), Some(&expected));
        assert_eq!(document.document_source().unwrap(), before_document);
    }
}
