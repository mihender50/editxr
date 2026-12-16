//! Integration tests for A2A interoperability boundary (spec §19E, F-022).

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

use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::a2a::{
    A2aArtifact, A2aBoundaryManager, A2aTask, A2aTaskStatus, AgentTaskBinding,
    MAX_A2A_ARTIFACT_BYTES,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::transport::McpHandler;

fn create_sample_service(workspace_id: &str, content: &str) -> InMemoryControlService {
    InMemoryControlService::new(content, Some(workspace_id.into()))
}

#[test]
fn scenario_herdr_delegates_review() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Architecture\n\nSpec content.\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("herdr:supervisor", "secret-token-123");

    let task = manager
        .delegate_task(
            "herdr:supervisor",
            Some("secret-token-123"),
            "task-a2a-001",
            "review_markdown_document",
            "ws-main",
            Vec::new(),
        )
        .expect("task delegated");

    assert_eq!(task.task_id, "task-a2a-001");
    assert_eq!(task.sender_id, "herdr:supervisor");
    assert_eq!(task.status, A2aTaskStatus::Running);

    let binding = manager.bindings.get("task-a2a-001").unwrap();
    assert_eq!(binding.workspace, "ws-main");
    assert_eq!(binding.orchestration_task, "orch-task-a2a-001");
}

#[test]
fn scenario_a2a_disconnect() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Resilient Doc\n\nActive text.\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("abc", "tok-abc");
    manager.authorize_agent("herdr:supervisor", "tok-abc");

    manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-abc"),
            "task-disc-1",
            "navigate_document",
            "ws-main",
            Vec::new(),
        )
        .unwrap();

    // Supervisor disconnects
    manager.disconnect();
    assert!(!manager.is_connected);

    // Task is marked Disconnected
    let task = manager.tasks.get("task-disc-1").unwrap();
    assert_eq!(task.status, A2aTaskStatus::Disconnected);

    // Document state remains fully intact
    let info = manager.query_editor_info("ws-main").unwrap();
    assert_eq!(info.revision, 0);
    assert_eq!(info.workspace_id, "ws-main");
}

#[test]
fn scenario_unauthorized_remote_task() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Secure Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));

    // Agent is not authorized
    let err = manager
        .delegate_task(
            "rogue-agent",
            Some("bad-token"),
            "task-rogue",
            "review_markdown_document",
            "ws-main",
            Vec::new(),
        )
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("not authorized"));
}

#[test]
fn scenario_artifact_bounded() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Bounded Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("bounded", "tok-bounded");
    manager.authorize_agent("herdr:supervisor", "tok-bounded");

    // Oversized artifact (exceeds 1 MiB limit)
    let oversized = A2aArtifact {
        name: "giant-dump.bin".into(),
        data: vec![0u8; MAX_A2A_ARTIFACT_BYTES + 10],
    };

    let err = manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-bounded"),
            "task-oversized",
            "review_markdown_document",
            "ws-main",
            vec![oversized],
        )
        .unwrap_err();

    assert_eq!(err.code.code(), ApplicationErrorCode::ResourceLimit.code());
    assert!(err.message.contains("exceeds maximum allowed size"));
}

#[test]
fn scenario_mcp_still_works_without_a2a() {
    let service_inst = create_sample_service("ws-local", "# Standalone MCP\n\nLocal work.\n");
    let mut server = McpServer::new(service_inst);

    let service_arc = Arc::new(RwLock::new(create_sample_service(
        "ws-local",
        "# Standalone MCP\n\nLocal work.\n",
    )));
    let mut manager = A2aBoundaryManager::new(service_arc);

    // Disconnect A2A
    manager.disconnect();
    assert!(!manager.is_connected);

    // Local MCP server still answers requests seamlessly
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#;
    let resp = server.handle(req).expect("mcp response");
    let json = JsonValue::parse(&resp).expect("valid json");
    assert!(json.get("error").is_none());
}

#[test]
fn scenario_a2a_same_relative_path_in_two_worktrees() {
    // Two worktrees containing the same relative path ("docs/architecture.md")
    let service_a = Arc::new(RwLock::new(create_sample_service(
        "worktree-a",
        "# Document in A\n",
    )));
    let service_b = Arc::new(RwLock::new(create_sample_service(
        "worktree-b",
        "# Document in B\n",
    )));

    let mut manager = A2aBoundaryManager::new(Arc::clone(&service_a));
    manager.authorize_agent("agent-a", "tok-agent-a");
    manager.register_worktree("worktree-b", Arc::clone(&service_b));

    // Agent applies edit in worktree-a
    let op_a = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Branch A: ".into(),
    };

    manager
        .apply_agent_mutation(
            "worktree-a",
            BufferRevision::INITIAL,
            vec![op_a],
            "agent-a",
            Some("tok-agent-a"),
        )
        .expect("applied to A");

    // Verify Worktree A moved to revision 1
    let info_a = manager.query_editor_info("worktree-a").unwrap();
    assert_eq!(info_a.revision, 1);
    assert_eq!(info_a.workspace_id, "worktree-a");

    // Verify Worktree B is unchanged at revision 0
    let info_b = manager.query_editor_info("worktree-b").unwrap();
    assert_eq!(info_b.revision, 0);
    assert_eq!(info_b.workspace_id, "worktree-b");
}

#[test]
fn scenario_a2a_reject_stale_agent_write() {
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Document\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("agent-stale", "tok-agent-stale");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Stale write".into(),
    };

    // Stale expected revision 999
    let err = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::from_u64(999),
            vec![op],
            "agent-stale",
            Some("tok-agent-stale"),
        )
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
}

#[test]
fn scenario_a2a_two_agents_and_one_human_use_three_copies_of_the_same_relative_path() {
    // 3 distinct copies of the same relative path: Human, Agent 1, Agent 2
    let s_human = Arc::new(RwLock::new(create_sample_service(
        "human-workspace",
        "# Human Draft\n",
    )));
    let s_agent1 = Arc::new(RwLock::new(create_sample_service(
        "agent-1-wt",
        "# Agent 1 Draft\n",
    )));
    let s_agent2 = Arc::new(RwLock::new(create_sample_service(
        "agent-2-wt",
        "# Agent 2 Draft\n",
    )));

    let mut manager = A2aBoundaryManager::new(Arc::clone(&s_human));
    manager.authorize_agent("agent-1", "tok-agent-1");
    manager.authorize_agent("agent-2", "tok-agent-2");
    manager.register_worktree("agent-1-wt", Arc::clone(&s_agent1));
    manager.register_worktree("agent-2-wt", Arc::clone(&s_agent2));

    // Edit in Agent 1
    let op1 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "A1: ".into(),
    };
    manager
        .apply_agent_mutation(
            "agent-1-wt",
            BufferRevision::INITIAL,
            vec![op1],
            "agent-1",
            Some("tok-agent-1"),
        )
        .unwrap();

    // Edit in Agent 2 twice
    let op2a = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "A2a: ".into(),
    };
    let op2b = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "A2b: ".into(),
    };
    manager
        .apply_agent_mutation(
            "agent-2-wt",
            BufferRevision::INITIAL,
            vec![op2a],
            "agent-2",
            Some("tok-agent-2"),
        )
        .unwrap();
    manager
        .apply_agent_mutation(
            "agent-2-wt",
            BufferRevision::from_u64(1),
            vec![op2b],
            "agent-2",
            Some("tok-agent-2"),
        )
        .unwrap();

    // Assert isolation:
    // Human is still revision 0
    assert_eq!(
        manager
            .query_editor_info("human-workspace")
            .unwrap()
            .revision,
        0
    );
    // Agent 1 is revision 1
    assert_eq!(manager.query_editor_info("agent-1-wt").unwrap().revision, 1);
    // Agent 2 is revision 2
    assert_eq!(manager.query_editor_info("agent-2-wt").unwrap().revision, 2);
}

#[test]
fn a2a_preserves_canonical_source_and_single_writer() {
    // F-022-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Canonical Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("agent-ubi", "tok-agent-ubi");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Single writer check: ".into(),
    };

    let res = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::INITIAL,
            vec![op],
            "agent-ubi",
            Some("tok-agent-ubi"),
        )
        .expect("applied");

    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn a2a_user_visible_state_consistent_with_revision_and_workspace() {
    // F-022-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-consistent",
        "# Consistent Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("agent-c", "tok-agent-c");

    let info_init = manager.query_editor_info("ws-consistent").unwrap();
    assert_eq!(info_init.revision, 0);
    assert_eq!(info_init.workspace_id, "ws-consistent");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Edited: ".into(),
    };
    manager
        .apply_agent_mutation(
            "ws-consistent",
            BufferRevision::INITIAL,
            vec![op],
            "agent-c",
            Some("tok-agent-c"),
        )
        .unwrap();

    let info_after = manager.query_editor_info("ws-consistent").unwrap();
    assert_eq!(info_after.revision, 1);
    assert_eq!(info_after.workspace_id, "ws-consistent");
}

fn validate_task_records(
    tasks: &std::collections::HashMap<String, A2aTask>,
    bindings: &std::collections::HashMap<String, AgentTaskBinding>,
    expected: &[(A2aTask, AgentTaskBinding); 2],
) -> Result<(), &'static str> {
    if tasks.len() != 2 || bindings.len() != 2 {
        return Err("wrong record count");
    }
    for (task, binding) in expected {
        if tasks.get(&task.task_id) != Some(task) {
            return Err("task record mismatch");
        }
        if bindings.get(&task.task_id) != Some(binding) {
            return Err("binding record mismatch");
        }
    }
    Ok(())
}

// traceability: F-022-EVT-01 - complete independent task/binding records survive two workspace delegations without document mutation.
// mutant: captured task B reuses task A's sender, workspace or artifacts; the full-record oracle rejects each corruption.
#[test]
fn a2a_task_bound_to_workspace_and_agent_identity() {
    // F-022-EVT-01
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-bound",
        "# Bound Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("supervisor:herdr", "token-bound");

    manager
        .delegate_task(
            "supervisor:herdr",
            Some("token-bound"),
            "task-bind-99",
            "validate_document_specification",
            "ws-bound",
            Vec::new(),
        )
        .unwrap();

    let binding = manager.bindings.get("task-bind-99").unwrap();
    assert_eq!(binding.workspace, "ws-bound");
    assert_eq!(binding.orchestration_task, "orch-task-bind-99");
    assert_eq!(binding.a2a_task, Some("task-bind-99".into()));

    // A fresh manager keeps the original single-task binding witness above intact.
    let service_a = Arc::new(RwLock::new(create_sample_service(
        "records-workspace-a",
        "# Source A\n\nCafé A.\n",
    )));
    let service_b = Arc::new(RwLock::new(create_sample_service(
        "records-workspace-b",
        "# Source B\n\n文書 B.\n",
    )));
    let before_a = service_a.read().unwrap().document_source().unwrap();
    let before_b = service_b.read().unwrap().document_source().unwrap();
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service_a));
    manager.register_worktree("records-workspace-b", Arc::clone(&service_b));
    manager.authorize_agent("records-sender-a", "records-credential-a");
    manager.authorize_agent("records-sender-b", "records-credential-b");

    // Expected records are built from literal fixtures, never from returned records.
    let expected = [
        (
            A2aTask {
                task_id: "records-task-a".into(),
                sender_id: "records-sender-a".into(),
                skill_id: "review_markdown_document".into(),
                workspace: "records-workspace-a".into(),
                status: A2aTaskStatus::Running,
                artifacts: vec![
                    A2aArtifact {
                        name: "résumé-a.bin".into(),
                        data: vec![0, 255, 128, 65],
                    },
                    A2aArtifact {
                        name: "補足-a.bin".into(),
                        data: vec![1, 0, 254],
                    },
                ],
            },
            AgentTaskBinding {
                orchestration_task: "orch-records-task-a".into(),
                a2a_task: Some("records-task-a".into()),
                vendor_session: None,
                workspace: "records-workspace-a".into(),
                related_blocks: Vec::new(),
            },
        ),
        (
            A2aTask {
                task_id: "records-task-b".into(),
                sender_id: "records-sender-b".into(),
                skill_id: "navigate_document".into(),
                workspace: "records-workspace-b".into(),
                status: A2aTaskStatus::Running,
                artifacts: vec![
                    A2aArtifact {
                        name: "文書-b.bin".into(),
                        data: vec![255, 0, 129, 66],
                    },
                    A2aArtifact {
                        name: "annexe-é-b.bin".into(),
                        data: vec![2, 253, 0],
                    },
                ],
            },
            AgentTaskBinding {
                orchestration_task: "orch-records-task-b".into(),
                a2a_task: Some("records-task-b".into()),
                vendor_session: None,
                workspace: "records-workspace-b".into(),
                related_blocks: Vec::new(),
            },
        ),
    ];
    let first = manager
        .delegate_task(
            "records-sender-a",
            Some("records-credential-a"),
            "records-task-a",
            "review_markdown_document",
            "records-workspace-a",
            expected[0].0.artifacts.clone(),
        )
        .unwrap()
        .clone();
    let first_binding = manager.bindings.get("records-task-a").unwrap().clone();
    assert_eq!(first, expected[0].0);
    assert_eq!(first_binding, expected[0].1);
    let second = manager
        .delegate_task(
            "records-sender-b",
            Some("records-credential-b"),
            "records-task-b",
            "navigate_document",
            "records-workspace-b",
            expected[1].0.artifacts.clone(),
        )
        .unwrap();
    assert_eq!(second, &expected[1].0);
    assert_eq!(manager.tasks.get("records-task-a"), Some(&first));
    assert_eq!(manager.bindings.get("records-task-a"), Some(&first_binding));

    let tasks = manager.tasks.clone();
    let bindings = manager.bindings.clone();
    assert_eq!(validate_task_records(&tasks, &bindings, &expected), Ok(()));
    assert_eq!(
        service_a.read().unwrap().document_source().unwrap(),
        before_a
    );
    assert_eq!(
        service_b.read().unwrap().document_source().unwrap(),
        before_b
    );

    // Oracle controls corrupt captured results only, keeping IDs and map lengths intact.
    for fault in ["sender", "workspace", "artifacts"] {
        let mut corrupted = tasks.clone();
        let task_b = corrupted.get_mut("records-task-b").unwrap();
        match fault {
            "sender" => task_b.sender_id.clone_from(&expected[0].0.sender_id),
            "workspace" => task_b.workspace.clone_from(&expected[0].0.workspace),
            "artifacts" => task_b.artifacts.clone_from(&expected[0].0.artifacts),
            _ => unreachable!(),
        }
        assert_eq!(
            validate_task_records(&corrupted, &bindings, &expected),
            Err("task record mismatch"),
            "{fault}"
        );
    }
    let mut corrupted_bindings = bindings.clone();
    corrupted_bindings
        .get_mut("records-task-b")
        .unwrap()
        .workspace
        .clone_from(&expected[0].1.workspace);
    assert_eq!(
        validate_task_records(&tasks, &corrupted_bindings, &expected),
        Err("binding record mismatch")
    );
}

#[test]
fn a2a_disconnect_keeps_mcp_and_local_editing_unaffected() {
    // F-022-STA-01
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Main Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("local-editor", "tok-local-editor");

    manager.disconnect();
    assert!(!manager.is_connected);

    // Local mutation still succeeds
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Local edit: ".into(),
    };

    let res = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::INITIAL,
            vec![op],
            "local-editor",
            Some("tok-local-editor"),
        )
        .expect("succeeded");
    assert_eq!(res.revision, 1);
}

#[test]
fn a2a_unauthorized_task_rejected_without_affecting_state() {
    // F-022-UNW-01
    let service = Arc::new(RwLock::new(create_sample_service(
        "ws-main",
        "# Unaffected Doc\n",
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));

    let err = manager
        .delegate_task(
            "unauthorized:agent",
            None,
            "task-reject",
            "review_markdown_document",
            "ws-main",
            Vec::new(),
        )
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );

    assert_eq!(manager.tasks.len(), 0);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 0);
}
