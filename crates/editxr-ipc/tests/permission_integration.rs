//! Integration tests for Agent Permissions (spec §19J, F-023).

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

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::permission::{
    AgentPermissionProfile, CapabilityIntersection, PermissionEngine, ScopeRule,
};
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn create_sample_service(workspace_id: &str, content: &str) -> InMemoryControlService {
    InMemoryControlService::new(content, Some(workspace_id.into()))
}

#[test]
fn scenario_reviewer_denied_write() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Secure Spec\n\nContent.\n",
    )));
    let active_doc = PathBuf::from("/repo/spec.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::reviewer(),
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("reviewer-1", intersection);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Unauthorized text".into(),
    };

    let err = engine
        .apply_mutation("reviewer-1", &active_doc, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("propose-only"));
}

#[test]
fn scenario_proposer_submits_proposal() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Spec\n\nExisting text.\n",
    )));
    let active_doc = PathBuf::from("/repo/spec.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::proposer(),
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::admin(),
    );
    engine.register_agent("proposer-1", intersection);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Proposed addition: ".into(),
    };

    // Direct mutation is denied (F-023-STA-01)
    let err = engine
        .apply_mutation(
            "proposer-1",
            &active_doc,
            BufferRevision::INITIAL,
            vec![op.clone()],
        )
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );

    // Proposal submission succeeds
    let proposal_id = engine
        .submit_proposal("proposer-1", &active_doc, &[op])
        .expect("proposal accepted");
    assert!(proposal_id.starts_with("prop-proposer-1-"));
}

#[test]
fn scenario_editor_writes_active_document() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Architecture\n\nText.\n",
    )));
    let active_doc = PathBuf::from("/repo/doc.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("editor-1", intersection);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Editor write: ".into(),
    };

    let res = engine
        .apply_mutation("editor-1", &active_doc, BufferRevision::INITIAL, vec![op])
        .expect("mutation applied");

    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn scenario_cross_workspace_denial() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Workspace Main\n",
    )));
    let active_doc = PathBuf::from("/repo/worktree-a/doc.md");
    let active_ws = PathBuf::from("/repo/worktree-a");

    let mut engine = PermissionEngine::new(active_doc, active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("editor-1", intersection);

    // Attempt mutation targeting /repo/worktree-b/doc.md (outside active workspace scope)
    let outside_path = PathBuf::from("/repo/worktree-b/doc.md");
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Cross-worktree edit".into(),
    };

    let err = engine
        .apply_mutation("editor-1", &outside_path, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::WorkspaceMismatch.code()
    );
    assert!(err.message.contains("outside authorized workspace scope"));
}

#[test]
fn scenario_policy_tightened_mid_session() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Tighten Policy Doc\n",
    )));
    let active_doc = PathBuf::from("/repo/doc.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    // Initially granted Editor role
    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("dynamic-agent", intersection);

    // First edit succeeds
    let op1 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Edit 1: ".into(),
    };
    let res1 = engine
        .apply_mutation(
            "dynamic-agent",
            &active_doc,
            BufferRevision::INITIAL,
            vec![op1],
        )
        .expect("edit 1 applied");
    assert_eq!(res1.revision, 1);

    // Mid-session demotion: user tightens policy to Reviewer
    engine.tighten_policy("dynamic-agent", &AgentPermissionProfile::reviewer());

    // Subsequent edit is denied
    let op2 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Edit 2: ".into(),
    };
    let err2 = engine
        .apply_mutation(
            "dynamic-agent",
            &active_doc,
            BufferRevision::from_u64(1),
            vec![op2],
        )
        .unwrap_err();

    assert_eq!(
        err2.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err2.message.contains("propose-only"));
}

#[test]
fn scenario_reviewer_agent_attempts_to_mutate() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Reviewer Attempt\n",
    )));
    let active_doc = PathBuf::from("/repo/spec.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::reviewer(),
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::admin(),
    );
    engine.register_agent("reviewer-x", intersection);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Mutate attempt".into(),
    };

    let err = engine
        .apply_mutation("reviewer-x", &active_doc, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 0);
}

#[test]
fn scenario_perm_two_agents_and_one_human_use_three_copies_of_the_same_relative_path() {
    let s_human = Arc::new(RwLock::new(create_sample_service(
        "ws-human",
        "# Human Copy\n",
    )));
    let s_agent1 = Arc::new(RwLock::new(create_sample_service(
        "ws-agent1",
        "# Agent 1 Copy\n",
    )));
    let s_agent2 = Arc::new(RwLock::new(create_sample_service(
        "ws-agent2",
        "# Agent 2 Copy\n",
    )));

    let mut eng_human = PermissionEngine::new(
        PathBuf::from("/ws/human/doc.md"),
        PathBuf::from("/ws/human"),
        Arc::clone(&s_human),
    );
    let mut eng_a1 = PermissionEngine::new(
        PathBuf::from("/ws/a1/doc.md"),
        PathBuf::from("/ws/a1"),
        Arc::clone(&s_agent1),
    );
    let mut eng_a2 = PermissionEngine::new(
        PathBuf::from("/ws/a2/doc.md"),
        PathBuf::from("/ws/a2"),
        Arc::clone(&s_agent2),
    );

    eng_human.register_agent(
        "human",
        CapabilityIntersection::new(
            AgentPermissionProfile::admin(),
            AgentPermissionProfile::admin(),
            AgentPermissionProfile::admin(),
        ),
    );
    eng_a1.register_agent(
        "agent-1",
        CapabilityIntersection::new(
            AgentPermissionProfile::editor(),
            AgentPermissionProfile::editor(),
            AgentPermissionProfile::editor(),
        ),
    );
    eng_a2.register_agent(
        "agent-2",
        CapabilityIntersection::new(
            AgentPermissionProfile::reviewer(),
            AgentPermissionProfile::reviewer(),
            AgentPermissionProfile::reviewer(),
        ),
    );

    // Human edits human copy
    let op_h = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Human: ".into(),
    };
    eng_human
        .apply_mutation(
            "human",
            &PathBuf::from("/ws/human/doc.md"),
            BufferRevision::INITIAL,
            vec![op_h],
        )
        .unwrap();

    // Agent 1 edits agent 1 copy
    let op_a1 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "A1: ".into(),
    };
    eng_a1
        .apply_mutation(
            "agent-1",
            &PathBuf::from("/ws/a1/doc.md"),
            BufferRevision::INITIAL,
            vec![op_a1],
        )
        .unwrap();

    // Agent 2 (Reviewer) attempts edit on agent 2 copy -> Denied
    let op_a2 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "A2: ".into(),
    };
    let err_a2 = eng_a2
        .apply_mutation(
            "agent-2",
            &PathBuf::from("/ws/a2/doc.md"),
            BufferRevision::INITIAL,
            vec![op_a2],
        )
        .unwrap_err();
    assert_eq!(
        err_a2.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );

    // Human revision = 1
    assert_eq!(s_human.read().unwrap().editor_info().unwrap().revision, 1);
    // Agent 1 revision = 1
    assert_eq!(s_agent1.read().unwrap().editor_info().unwrap().revision, 1);
    // Agent 2 revision = 0 (denied)
    assert_eq!(s_agent2.read().unwrap().editor_info().unwrap().revision, 0);
}

#[test]
fn permission_preserves_canonical_source_and_single_writer() {
    // F-023-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# UBI Test\n",
    )));
    let active_doc = PathBuf::from("/repo/doc.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("editor", intersection);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Canonical write: ".into(),
    };

    let res = engine
        .apply_mutation("editor", &active_doc, BufferRevision::INITIAL, vec![op])
        .unwrap();
    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn permission_user_visible_state_consistent_with_revision_and_workspace() {
    // F-023-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Consistent State\n",
    )));
    let active_doc = PathBuf::from("/repo/doc.md");
    let active_ws = PathBuf::from("/repo");

    let mut engine = PermissionEngine::new(active_doc.clone(), active_ws, Arc::clone(&service));

    let intersection = CapabilityIntersection::new(
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::editor(),
    );
    engine.register_agent("editor", intersection);

    let info1 = engine.query_editor_info("editor").unwrap();
    assert_eq!(info1.revision, 0);
    assert_eq!(info1.workspace_id, "ws-main");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Change: ".into(),
    };
    engine
        .apply_mutation("editor", &active_doc, BufferRevision::INITIAL, vec![op])
        .unwrap();

    let info2 = engine.query_editor_info("editor").unwrap();
    assert_eq!(info2.revision, 1);
    assert_eq!(info2.workspace_id, "ws-main");
}

#[test]
fn permission_capability_intersection_authorizes_or_denies() {
    // F-023-EVT-01
    // Most restrictive rule wins across all layers
    let editor_policy = AgentPermissionProfile::editor(); // allows mutate
    let transport_policy = AgentPermissionProfile::reviewer(); // restricts to propose-only
    let agent_claim = AgentPermissionProfile::admin(); // claims admin

    let intersection = CapabilityIntersection::new(editor_policy, transport_policy, agent_claim);
    let effective = intersection.compute_effective();

    // Transport policy restricted to propose-only, so effective must be propose-only
    assert!(effective.propose_only);
    assert_eq!(effective.mutate_document, ScopeRule::Deny);
}

#[test]
fn permission_proposer_role_denies_direct_commit_while_allowing_proposals() {
    // F-023-STA-01
    let profile = AgentPermissionProfile::proposer();
    assert!(profile.propose_only);
    assert_eq!(profile.mutate_document, ScopeRule::Deny);
    assert_ne!(profile.read_document, ScopeRule::Deny);
}

#[test]
fn permission_vendor_elevated_claim_cannot_override_editor_policy() {
    // F-023-UNW-01: Vendor claims Admin, but User/Editor policy is Reviewer
    let user_policy = AgentPermissionProfile::reviewer();
    let transport_policy = AgentPermissionProfile::admin();
    let vendor_claim = AgentPermissionProfile::admin(); // elevated claim

    let intersection = CapabilityIntersection::new(user_policy, transport_policy, vendor_claim);
    let effective = intersection.compute_effective();

    // User policy prevails: cannot mutate
    assert_eq!(effective.mutate_document, ScopeRule::Deny);
    assert!(effective.propose_only);
    assert!(!effective.request_external_execution);
}
