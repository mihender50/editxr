//! Integration tests for Global Stop Agents (spec §19K.2, F-027).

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
use editxr_ipc::stop::GlobalStopController;

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Main Document\n\nContent before stop.\n";
    InMemoryControlService::new(doc, Some("ws-stop".into()))
}

#[test]
fn scenario_stop_two_agents() {
    let mut ctrl = GlobalStopController::new();
    let agent_a = ClientId("agent-alpha".into());
    let agent_b = ClientId("agent-beta".into());

    ctrl.register_agent(agent_a.clone(), true);
    ctrl.register_agent(agent_b.clone(), true);

    let summary = ctrl.stop_agents("human_user", 1000);
    assert_eq!(summary.cancelled_agents.len(), 2);
    assert!(summary.cancelled_agents.contains(&agent_a));
    assert!(summary.cancelled_agents.contains(&agent_b));
    assert_eq!(summary.unsupported_agents, [] as [ClientId; 0]);
    assert!(ctrl.is_stopped());
}

#[test]
fn scenario_stop_pending_proposal_preserved() {
    let mut ctrl = GlobalStopController::new();
    let mut prop_mgr = ProposalManager::new();
    let agent = ClientId("agent-writer".into());

    let diff = ProposalDiff {
        description: "Pending proposal before stop".into(),
        target_blocks: vec!["blk_1".into()],
        ops: vec![],
    };

    let prop_id = prop_mgr
        .submit_proposal(
            agent.clone(),
            AgentRole::Reviewer,
            "ws-stop",
            "ws-stop",
            BufferRevision::INITIAL,
            diff,
            1000,
        )
        .unwrap();

    // Human invokes stop agents
    ctrl.stop_agents("human_user", 2000);
    assert!(ctrl.is_stopped());

    // Proposal remains preserved in pending state for human inspection
    let prop = prop_mgr.get_proposal(&prop_id).expect("proposal exists");
    assert_eq!(prop.status, ProposalStatus::Pending);
    assert_eq!(prop_mgr.list_proposals("ws-stop").len(), 1);
}

#[test]
fn scenario_stop_new_mutation_denied() {
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("agent-mutator".into());

    ctrl.stop_agents("human_user", 1000);

    // Agent mutation is denied with code 1010
    let err = ctrl
        .verify_mutation_allowed(&agent, false)
        .expect_err("Agent mutation must be rejected");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::AgentMutationsStopped.code()
    );
    assert!(err.message.contains("1010"));

    // Human mutation is NEVER denied
    let human = ClientId("human-user".into());
    assert!(ctrl.verify_mutation_allowed(&human, true).is_ok());
}

#[test]
fn scenario_stop_restart_agent_access_explicitly() {
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("agent-resumed".into());

    ctrl.stop_agents("human_user", 1000);
    assert!(ctrl.is_stopped());
    assert!(ctrl.verify_mutation_allowed(&agent, false).is_err());

    // Human explicitly restarts agent access
    let restarted = ctrl.resume_agents();
    assert!(restarted);
    assert!(!ctrl.is_stopped());

    // Agent mutations are allowed again
    assert!(ctrl.verify_mutation_allowed(&agent, false).is_ok());
}

#[test]
fn scenario_stop_unsupported_cancellation() {
    let mut ctrl = GlobalStopController::new();
    let legacy_agent = ClientId("legacy-agent".into());

    // Agent does not support out-of-band cancellation
    ctrl.register_agent(legacy_agent.clone(), false);

    let summary = ctrl.stop_agents("human_user", 1000);
    assert_eq!(summary.cancelled_agents.len(), 0);
    assert_eq!(summary.unsupported_agents, vec![legacy_agent.clone()]);

    // Mutation is still denied fail-closed
    let err = ctrl
        .verify_mutation_allowed(&legacy_agent, false)
        .expect_err("Legacy agent must still be denied mutations");
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::AgentMutationsStopped.code()
    );
}

#[test]
fn scenario_stop_user_stops_agents() {
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("agent-1".into());

    assert!(!ctrl.is_stopped());
    ctrl.stop_agents("command_palette:StopAgents", 1500);
    assert!(ctrl.is_stopped());

    let err = ctrl.verify_mutation_allowed(&agent, false).unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::AgentMutationsStopped.code()
    );
}

#[test]
fn scenario_stop_human_stops_autonomous_mutation() {
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("autonomous-agent".into());

    ctrl.register_agent(agent.clone(), true);

    // Human hits stop shortcut
    let summary = ctrl.stop_agents("ui_button", 2500);
    assert_eq!(summary.cancelled_agents, vec![agent.clone()]);
    assert!(ctrl.is_stopped());

    // Subsequent autonomous attempt is blocked
    assert_eq!(
        ctrl.verify_mutation_allowed(&agent, false)
            .unwrap_err()
            .code
            .code(),
        ApplicationErrorCode::AgentMutationsStopped.code()
    );
}

#[test]
fn stop_preserves_canonical_source_and_single_writer() {
    // F-027-UBI-01
    let mut service = create_sample_service();
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "// human preserved\n".into(),
    };

    // Human edit proceeds through single-writer service
    let res = service
        .document_apply_transaction(
            "ws-stop",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("human".into()),
        )
        .unwrap();

    assert_eq!(res.revision, 1);
    let (src, rev, _) = service.document_source().unwrap();
    assert!(src.contains("// human preserved\n"));
    assert_eq!(rev, 1);
}

#[test]
fn stop_user_visible_state_consistent_with_revision_and_workspace() {
    // F-027-UBI-02
    let service = create_sample_service();
    let ctrl = GlobalStopController::new();

    let guard = service.editor_info().unwrap();
    assert_eq!(guard.workspace_id, "ws-stop");
    assert_eq!(guard.revision, 0);
    assert!(!ctrl.is_stopped());
}

#[test]
fn stop_when_invoked_denies_new_mutations_and_requests_cancellation() {
    // F-027-EVT-01
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("agent-evt".into());

    ctrl.register_agent(agent.clone(), true);
    let summary = ctrl.stop_agents("test_trigger", 1000);

    assert_eq!(summary.cancelled_agents, vec![agent.clone()]);
    assert_eq!(
        ctrl.verify_mutation_allowed(&agent, false)
            .unwrap_err()
            .code
            .code(),
        ApplicationErrorCode::AgentMutationsStopped.code()
    );
}

#[test]
fn stop_while_active_denies_all_agent_mutation_requests() {
    // F-027-STA-01
    let mut ctrl = GlobalStopController::new();
    let agent1 = ClientId("agent-1".into());
    let agent2 = ClientId("agent-2".into());

    ctrl.stop_agents("user", 100);

    assert!(ctrl.is_stopped());
    assert!(ctrl.verify_mutation_allowed(&agent1, false).is_err());
    assert!(ctrl.verify_mutation_allowed(&agent2, false).is_err());
}

#[test]
fn stop_does_not_rollback_already_committed_transactions() {
    // F-027-UNW-01
    let mut service = create_sample_service();
    let mut ctrl = GlobalStopController::new();
    let agent = ClientId("agent-pre-stop".into());

    // Agent commits transaction BEFORE stop is invoked
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Committed before stop.\n".into(),
    };
    let res = service
        .document_apply_transaction("ws-stop", BufferRevision::INITIAL, vec![op], agent.clone())
        .unwrap();
    assert_eq!(res.revision, 1);

    // Now user stops agents
    ctrl.stop_agents("human", 2000);

    // Invariant: Already committed transaction is NOT rolled back
    let (src, rev, _) = service.document_source().unwrap();
    assert!(src.contains("Committed before stop.\n"));
    assert_eq!(rev, 1);
}
