//! Integration tests for OpenAI Codex integration (spec §19B, F-019).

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
use editxr_ipc::codex::{
    AgentThreadStatus, ApprovalBridge, ApprovalDecision, ApprovalRequest, CodexEvent,
    CodexHarnessAdapter, CodexProtocolVersion, CodexThreadId, CodexThreadState, CodexTurnId,
    MAX_AUTO_REGISTERED_THREADS, SUPPORTED_CODEX_PROTOCOL_VERSION,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, EditorInfoResult, InMemoryControlService};
use editxr_ipc::transport::McpHandler;

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Architecture\n\nCodex test document.\n\n## Implementation\n\nDetails.\n";
    InMemoryControlService::new(doc, Some("ws-test".into()))
}

#[test]
fn scenario_codex_reads_via_mcp() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Codex queries editor info via MCP tools/call
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#;
    let resp = server.handle(req).expect("resp");
    let json = JsonValue::parse(&resp).expect("valid json");

    let content_text = json
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");

    let info = JsonValue::parse(content_text).expect("parsed info");
    assert_eq!(
        info.get("workspace_id").and_then(|w| w.as_str()),
        Some("ws-test")
    );
    assert_eq!(info.get("revision").and_then(|r| r.as_u64()), Some(0));

    // Codex reads outline
    let req_out = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#;
    let resp_out = server.handle(req_out).expect("resp_out");
    assert!(resp_out.contains("Architecture"));
}

#[test]
fn scenario_codex_semantic_edit() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-001".into());
    let worktree = PathBuf::from("/repo/worktree-a");
    adapter.create_thread(thread_id.clone(), Some(worktree.clone()));

    // Submit semantic mutation from Codex
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Prefix from Codex: ".into(),
    };

    let result = adapter
        .apply_semantic_mutation(&thread_id, &worktree, BufferRevision::INITIAL, vec![op])
        .expect("mutation succeeds");

    assert_eq!(result.previous_revision, 0);
    assert_eq!(result.revision, 1);

    // Verify document rope canonical state updated
    let guard = service.read().unwrap();
    let (src, rev, _) = guard.document_source().unwrap();
    assert_eq!(rev, 1);
    assert!(src.starts_with("Prefix from Codex: # Architecture"));
}

#[test]
fn scenario_app_server_progress() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-002".into());
    adapter.create_thread(thread_id.clone(), None);

    // Ingest events from App Server
    adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-1".into()),
        })
        .unwrap();

    let t1 = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(t1.status, AgentThreadStatus::Running);
    assert_eq!(t1.active_turn, Some(CodexTurnId("turn-1".into())));

    adapter
        .ingest_event(CodexEvent::PlanUpdate {
            thread_id: thread_id.clone(),
            plan: vec!["Step 1".into(), "Step 2".into()],
        })
        .unwrap();

    adapter
        .ingest_event(CodexEvent::ToolCallStarted {
            thread_id: thread_id.clone(),
            tool_name: "document_get_block".into(),
            call_id: "call-1".into(),
        })
        .unwrap();

    adapter
        .ingest_event(CodexEvent::TurnCompleted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-1".into()),
        })
        .unwrap();

    let t2 = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(t2.status, AgentThreadStatus::Completed);
    assert_eq!(t2.active_turn, None);

    // Verify editor markdown content was NOT modified by progress events
    let guard = service.read().unwrap();
    let (src, rev, _) = guard.document_source().unwrap();
    assert_eq!(rev, 0);
    assert!(src.starts_with("# Architecture"));
}

#[test]
fn scenario_approval_request() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-003".into());
    adapter.create_thread(thread_id.clone(), None);

    // Ingest approval request
    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-123".into(),
            category: "command".into(),
            intent: "cargo check".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    let t = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(t.status, AgentThreadStatus::WaitingForApproval);

    assert!(adapter.approval_bridge_mut().is_pending("req-123"));
    assert!(!adapter.approval_bridge_mut().is_approved("req-123"));

    // Explicit human approval
    adapter
        .approval_bridge_mut()
        .resolve_approval("req-123", ApprovalDecision::Approved)
        .expect("resolved");

    assert!(adapter.approval_bridge_mut().is_approved("req-123"));
    assert!(!adapter.approval_bridge_mut().is_pending("req-123"));
}

#[test]
fn scenario_disconnect() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-004".into());
    adapter.create_thread(thread_id.clone(), None);

    let initial_source = service.read().unwrap().document_source().unwrap().0;

    // Disconnect event
    adapter.disconnect_thread(&thread_id, "connection reset by peer");

    // UNW-01: Editor state and document source remain intact
    let (current_source, rev, _) = service.read().unwrap().document_source().unwrap();
    assert_eq!(rev, 0);
    assert_eq!(current_source, initial_source);

    // UNW-02: Thread marked Disconnected
    let t = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(t.status, AgentThreadStatus::Disconnected);
}

#[test]
fn scenario_two_worktrees() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-wt1".into());
    let worktree_a = PathBuf::from("/repo/worktree-a");
    let worktree_b = PathBuf::from("/repo/worktree-b");

    // Thread is bound to worktree A
    adapter.create_thread(thread_id.clone(), Some(worktree_a.clone()));

    // Agent attempts mutation targeting worktree B: cross-worktree mutation rejected
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Cross worktree invalid write".into(),
    };

    let err = adapter
        .apply_semantic_mutation(&thread_id, &worktree_b, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::WorkspaceMismatch.code()
    );
    assert!(err.message.contains("WORKSPACE_MISMATCH"));
}

#[test]
fn codex_preserves_canonical_source_and_single_writer() {
    // F-019-UBI-01: canonical source, monotonic revision, single writer
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-ubi".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "UBI test: ".into(),
    };

    let res = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .expect("committed");

    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn codex_user_visible_state_consistent_with_revision_and_workspace() {
    // F-019-UBI-02: state consistent with revision and workspace
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-state".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "State test: ".into(),
    };

    adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap();

    let info = adapter.query_editor_info().unwrap();
    assert_eq!(info.revision, 1);
    assert_eq!(info.workspace_id, "ws-test");
    assert_eq!(
        adapter
            .get_thread(&thread_id)
            .unwrap()
            .related_document_revision,
        Some(BufferRevision::from_u64(1))
    );
}

#[derive(Debug, PartialEq, Eq)]
struct CodexRevisionSnapshot {
    source: (String, u64, String),
    editor_info: EditorInfoResult,
    thread: CodexThreadState,
}

fn codex_revision_snapshot(
    service: &RwLock<InMemoryControlService>,
    adapter: &CodexHarnessAdapter<InMemoryControlService>,
    thread_id: &CodexThreadId,
) -> CodexRevisionSnapshot {
    let guard = service.read().unwrap();
    CodexRevisionSnapshot {
        source: guard.document_source().unwrap(),
        editor_info: guard.editor_info().unwrap(),
        thread: adapter.get_thread(thread_id).unwrap().clone(),
    }
}

fn assert_codex_revision_refusal_unchanged(
    actual: &CodexRevisionSnapshot,
    expected: &CodexRevisionSnapshot,
) {
    assert_eq!(
        actual, expected,
        "refusal preserves complete service and thread state"
    );
}

// traceability: untraced - CSN-P3-01 tests the snapshot assertion oracle, not production refusal behavior (EX-CSN-P3-01).
#[test]
fn codex_refusal_snapshot_rejects_corrupted_source_revisions() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );
    let thread_id = CodexThreadId("th-snapshot-controls".into());
    let worktree = PathBuf::from("/repo/snapshot-controls");
    adapter.create_thread(thread_id.clone(), Some(worktree.clone()));
    adapter
        .apply_semantic_mutation(
            &thread_id,
            &worktree,
            BufferRevision::INITIAL,
            vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("start".into()),
                    affinity: Affinity::After,
                },
                text: "1: ".into(),
            }],
        )
        .expect("fixture reaches document revision 1");
    let baseline = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_eq!(baseline.source.1, 1);
    assert_eq!(baseline.editor_info.revision, 1);
    assert_eq!(
        baseline.thread.related_document_revision,
        Some(BufferRevision::from_u64(1))
    );
    let unchanged = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_codex_revision_refusal_unchanged(&unchanged, &baseline);

    let mut rejected_revisions = Vec::new();
    for revision in [0, 999] {
        let mut corrupted = codex_revision_snapshot(&service, &adapter, &thread_id);
        corrupted.source.1 = revision;
        // Only the assertion is caught: fixture/capture panics cannot count as rejection.
        if std::panic::catch_unwind(|| {
            assert_codex_revision_refusal_unchanged(&corrupted, &baseline);
        })
        .is_err()
        {
            rejected_revisions.push(revision);
        }
    }
    assert_eq!(
        rejected_revisions,
        [0, 999],
        "snapshot oracle must reject both corrupted source revisions"
    );
}

// traceability: F-019-EVT-01 - stale/future refusals preserve full service/thread state and allow the next valid commit.
#[test]
fn codex_mutation_routed_through_revision_safe_service() {
    // F-019-EVT-01: route mutation through revision-safe service
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-safe".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    // First mutation moves revision to 1
    let op1 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "1: ".into(),
    };
    adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op1])
        .unwrap();

    let before_refusals = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_eq!(before_refusals.source.1, 1);
    assert_eq!(before_refusals.editor_info.workspace_id, "ws-test");
    assert_eq!(before_refusals.editor_info.revision, 1);
    assert_eq!(
        before_refusals.thread.related_document_revision,
        Some(BufferRevision::from_u64(1))
    );

    // Second mutation with stale revision 0 is rejected with 1001 REVISION_CONFLICT
    let op2 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "2: ".into(),
    };
    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op2])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
    let stale_snapshot = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_codex_revision_refusal_unchanged(&stale_snapshot, &before_refusals);

    let future_op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "future refused: ".into(),
    };
    let future_err = adapter
        .apply_semantic_mutation(
            &thread_id,
            &wt,
            BufferRevision::from_u64(999),
            vec![future_op],
        )
        .unwrap_err();
    assert_eq!(
        future_err.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
    let future_snapshot = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_codex_revision_refusal_unchanged(&future_snapshot, &before_refusals);

    let valid_op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "3: ".into(),
    };
    let committed = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::from_u64(1), vec![valid_op])
        .expect("current-revision mutation still commits after refusals");
    assert_eq!(committed.previous_revision, 1);
    assert_eq!(committed.revision, 2);
    assert_eq!(committed.workspace_id, "ws-test");
    let after = codex_revision_snapshot(&service, &adapter, &thread_id);
    assert_eq!(
        after.source.0,
        "3: 1: # Architecture\n\nCodex test document.\n\n## Implementation\n\nDetails.\n"
    );
    assert_eq!(after.source.1, 2);
    assert_eq!(after.source.2, before_refusals.source.2);
    let mut expected_info = before_refusals.editor_info.clone();
    expected_info.revision = 2;
    assert_eq!(after.editor_info, expected_info);
    let mut expected_thread = before_refusals.thread.clone();
    expected_thread.related_document_revision = Some(BufferRevision::from_u64(2));
    assert_eq!(after.thread, expected_thread);
}

#[test]
fn codex_approval_routed_through_bridge() {
    // F-019-EVT-02: approval request surfaced through approval bridge
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-appr".into());
    adapter.create_thread(thread_id.clone(), None);

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-abc".into(),
            category: "filesystem".into(),
            intent: "rm -rf /tmp/test".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert!(adapter.approval_bridge_mut().is_pending("req-abc"));
    adapter
        .approval_bridge_mut()
        .resolve_approval(
            "req-abc",
            ApprovalDecision::Rejected {
                reason: "dangerous operation".into(),
            },
        )
        .unwrap();

    assert!(!adapter.approval_bridge_mut().is_approved("req-abc"));
}

#[test]
fn codex_unsupported_protocol_version_fails_closed() {
    // F-019-STA-01: fail closed for unsupported protocol version
    let service = Arc::new(RwLock::new(create_sample_service()));
    let unsupported_version = CodexProtocolVersion(999);
    let mut adapter = CodexHarnessAdapter::new(Arc::clone(&service), unsupported_version);

    let thread_id = CodexThreadId("th-unsupported".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Should fail".into(),
    };

    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::ProtocolVersionUnsupported.code()
    );
    assert!(err.message.contains("unsupported"));
}

#[test]
fn codex_mutation_denied_when_thread_disconnected() {
    // F-019-UNW-01, F-019-UNW-02: Disconnected thread cannot mutate document
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-disc-mut".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));
    adapter.disconnect_thread(&thread_id, "peer closed");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "should not be applied".into(),
    };

    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("disconnected"));
}

#[test]
fn codex_mutation_denied_when_waiting_for_approval() {
    // F-019-EVT-02: Thread awaiting approval cannot mutate document
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-wait-approval".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-mut-1".into(),
            category: "filesystem".into(),
            intent: "edit file".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "should not be applied while waiting".into(),
    };

    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("approval"));
}

#[test]
fn codex_unknown_thread_event_fails_closed() {
    // F-019-STA-01: Ingesting an event for an unknown thread returns an error
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let err = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: CodexThreadId("nonexistent-thread".into()),
            turn_id: CodexTurnId("turn-1".into()),
        })
        .unwrap_err();

    assert_eq!(err.code.code(), ApplicationErrorCode::InvalidAnchor.code());
    assert!(err.message.contains("not found"));
}

#[test]
fn codex_approval_rejection_recorded() {
    // F-019-EVT-02: Rejected approval decisions are queryable with reason
    let mut bridge = ApprovalBridge::new();
    bridge.request_approval(ApprovalRequest {
        request_id: "req-reject-1".into(),
        thread_id: CodexThreadId("th-rej".into()),
        category: "command".into(),
        intent: "curl evil.com".into(),
        scope: "network".into(),
        permission_mode: String::new(),
    });

    assert!(bridge.is_pending("req-reject-1"));
    bridge
        .resolve_approval(
            "req-reject-1",
            ApprovalDecision::Rejected {
                reason: "network access denied".into(),
            },
        )
        .unwrap();

    assert!(!bridge.is_approved("req-reject-1"));
    assert!(bridge.is_rejected("req-reject-1"));
    assert_eq!(
        bridge.rejection_reason("req-reject-1"),
        Some("network access denied")
    );
}

#[test]
fn codex_terminal_thread_cannot_be_revived_by_peer_events() {
    // F-019-STA-01, F-019-UNW-01, F-019-UNW-02: Terminal states (Disconnected and Failed)
    // cannot be revived by peer events.
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-term-disc".into());
    adapter.create_thread(thread_id.clone(), None);

    // Disconnect the thread
    adapter.disconnect_thread(&thread_id, "peer closed");
    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::Disconnected
    );

    // Peer event attempting to revive disconnected thread is rejected
    let err = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-revive".into()),
        })
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("terminal"));
    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::Disconnected
    );

    // Idempotent Disconnected event is accepted without error
    adapter
        .ingest_event(CodexEvent::Disconnected {
            thread_id: thread_id.clone(),
            reason: "redundant disconnect".into(),
        })
        .unwrap();

    // Now test a thread in Failed status
    let thread_id_failed = CodexThreadId("th-term-fail".into());
    adapter.create_thread(thread_id_failed.clone(), None);
    adapter
        .ingest_event(CodexEvent::TurnFailed {
            thread_id: thread_id_failed.clone(),
            turn_id: CodexTurnId("turn-fail".into()),
            reason: "compilation error".into(),
        })
        .unwrap();
    assert_eq!(
        adapter.get_thread(&thread_id_failed).unwrap().status,
        AgentThreadStatus::Failed
    );

    let err_fail = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id_failed.clone(),
            turn_id: CodexTurnId("turn-revive-fail".into()),
        })
        .unwrap_err();
    assert_eq!(
        err_fail.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err_fail.message.contains("terminal"));
    assert_eq!(
        adapter.get_thread(&thread_id_failed).unwrap().status,
        AgentThreadStatus::Failed
    );
}

#[test]
fn codex_waiting_for_approval_cannot_be_cleared_by_unapproved_peer_event() {
    // F-019-EVT-02, F-019-STA-01: Peer events cannot clear WaitingForApproval without recorded decision
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-wait-bypass".into());
    adapter.create_thread(thread_id.clone(), None);

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-bypass-1".into(),
            category: "command".into(),
            intent: "rm -rf /".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Untrusted peer sends TurnStarted without approval decision having been recorded
    let err = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-unapproved".into()),
        })
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("waiting for approval"));
    // Status must remain WaitingForApproval
    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );
}

#[test]
fn codex_mutation_denied_after_failed() {
    // F-019-STA-01, F-019-UNW-01: Failed thread cannot apply semantic mutations
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-failed-mut".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::TurnFailed {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-f".into()),
            reason: "agent crashed".into(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::Failed
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "should fail".into(),
    };

    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("failed"));
}

#[test]
fn codex_thread_started_auto_registers_unknown_thread() {
    // F-019-STA-01: ThreadStarted auto-registers an unknown thread without failing
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-auto-started".into());
    assert!(adapter.get_thread(&thread_id).is_none());

    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: thread_id.clone(),
        })
        .expect("ThreadStarted auto-registers unknown thread");

    let thread = adapter.get_thread(&thread_id).expect("thread registered");
    assert_eq!(thread.status, AgentThreadStatus::Idle);
}

#[test]
fn codex_approval_lifecycle_end_to_end_approve_and_reject() {
    // F-019-EVT-02, F-019-UBI-01: End-to-end approval lifecycle:
    // WaitingForApproval -> approve -> mutation allowed
    // WaitingForApproval -> reject -> mutation stays denied
    // No deadlock.
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let wt = PathBuf::from("/repo/main");

    // Case 1: Approval unblocks mutation
    let thread_approved = CodexThreadId("th-lifecycle-appr".into());
    adapter.create_thread(thread_approved.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_approved.clone(),
            request_id: "req-appr-ok".into(),
            category: "command".into(),
            intent: "edit document".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_approved).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Mutation is denied while waiting for approval
    let op1 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Approved edit: ".into(),
    };
    let err = adapter
        .apply_semantic_mutation(
            &thread_approved,
            &wt,
            BufferRevision::INITIAL,
            vec![op1.clone()],
        )
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );

    // Resolve approval with Approved
    adapter
        .resolve_approval("req-appr-ok", ApprovalDecision::Approved)
        .expect("approval resolved");

    assert_eq!(
        adapter.get_thread(&thread_approved).unwrap().status,
        AgentThreadStatus::Running
    );

    // Mutation is now allowed
    let res = adapter
        .apply_semantic_mutation(&thread_approved, &wt, BufferRevision::INITIAL, vec![op1])
        .expect("mutation succeeds after approval");
    assert_eq!(res.revision, 1);

    // Case 2: Rejection keeps mutation denied
    let thread_rejected = CodexThreadId("th-lifecycle-rej".into());
    adapter.create_thread(thread_rejected.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_rejected.clone(),
            request_id: "req-rej-fail".into(),
            category: "command".into(),
            intent: "delete section".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    adapter
        .resolve_approval(
            "req-rej-fail",
            ApprovalDecision::Rejected {
                reason: "policy violation".into(),
            },
        )
        .expect("rejection resolved");

    assert_eq!(
        adapter.get_thread(&thread_rejected).unwrap().status,
        AgentThreadStatus::Failed
    );

    // Mutation remains denied
    let op2 = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Should stay blocked".into(),
    };
    let err_rej = adapter
        .apply_semantic_mutation(
            &thread_rejected,
            &wt,
            BufferRevision::from_u64(1),
            vec![op2],
        )
        .unwrap_err();
    assert_eq!(
        err_rej.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err_rej.message.contains("failed"));
}

#[test]
fn codex_approval_replay_resets_resolved_state() {
    // F-019-EVT-02: Replay of an already-resolved request_id resets resolution state
    // so is_approved and is_pending can never both be true.
    // Resolving an unknown id returns an error.
    let mut bridge = ApprovalBridge::new();
    let req = ApprovalRequest {
        request_id: "req-replay-1".into(),
        thread_id: CodexThreadId("th-rep".into()),
        category: "file".into(),
        intent: "overwrite".into(),
        scope: "workspace".into(),
        permission_mode: String::new(),
    };

    bridge.request_approval(req.clone());
    assert!(bridge.is_pending("req-replay-1"));
    assert!(!bridge.is_approved("req-replay-1"));

    bridge
        .resolve_approval("req-replay-1", ApprovalDecision::Approved)
        .unwrap();
    assert!(!bridge.is_pending("req-replay-1"));
    assert!(bridge.is_approved("req-replay-1"));

    // Replay of the same request_id resets resolution
    bridge.request_approval(req);
    assert!(bridge.is_pending("req-replay-1"));
    assert!(
        !bridge.is_approved("req-replay-1"),
        "replay must not leave is_approved and is_pending both true"
    );
    assert!(!bridge.is_rejected("req-replay-1"));

    // Resolving an unknown request ID returns an error
    let err = bridge
        .resolve_approval("unknown-req-id", ApprovalDecision::Approved)
        .unwrap_err();
    assert_eq!(err.code.code(), ApplicationErrorCode::InvalidAnchor.code());

    // Also test adapter.resolve_approval with unknown id
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        service,
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );
    let adapter_err = adapter
        .resolve_approval("nonexistent-id", ApprovalDecision::Approved)
        .unwrap_err();
    assert_eq!(
        adapter_err.code.code(),
        ApplicationErrorCode::InvalidAnchor.code()
    );
}

#[test]
fn codex_two_threads_same_approval_request_id_isolated() {
    // Finding (1): Approval IDs bound to thread. Two threads with same request_id "r1":
    // resolving one never releases the other.
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_a = CodexThreadId("th-cross-a".into());
    let thread_b = CodexThreadId("th-cross-b".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_a.clone(), Some(wt.clone()));
    adapter.create_thread(thread_b.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_a.clone(),
            request_id: "r1".into(),
            category: "command".into(),
            intent: "edit a".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_b.clone(),
            request_id: "r1".into(),
            category: "command".into(),
            intent: "edit b".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_a).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );
    assert_eq!(
        adapter.get_thread(&thread_b).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Resolving ambiguous r1 without specifying thread fails
    let err_ambig = adapter
        .resolve_approval("r1", ApprovalDecision::Approved)
        .unwrap_err();
    assert_eq!(
        err_ambig.code.code(),
        ApplicationErrorCode::InvalidAnchor.code()
    );

    // Resolve specifically for thread_a
    adapter
        .resolve_thread_approval(&thread_a, "r1", ApprovalDecision::Approved)
        .expect("thread a resolved");

    assert_eq!(
        adapter.get_thread(&thread_a).unwrap().status,
        AgentThreadStatus::Running
    );
    // Thread B MUST NEVER be released by resolving Thread A!
    assert_eq!(
        adapter.get_thread(&thread_b).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Mutation for thread A succeeds
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "from thread a: ".into(),
    };
    let res = adapter
        .apply_semantic_mutation(&thread_a, &wt, BufferRevision::INITIAL, vec![op.clone()])
        .expect("thread a mutation succeeds");
    assert_eq!(res.revision, 1);

    // Mutation for thread B MUST still be denied!
    let err_b = adapter
        .apply_semantic_mutation(&thread_b, &wt, BufferRevision::from_u64(1), vec![op])
        .unwrap_err();
    assert_eq!(
        err_b.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err_b.message.contains("waiting for approval"));

    // TurnStarted for thread B MUST still be denied!
    let err_turn_b = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_b.clone(),
            turn_id: CodexTurnId("turn-b".into()),
        })
        .unwrap_err();
    assert_eq!(
        err_turn_b.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
}

#[test]
fn codex_unbound_worktree_mutation_denied() {
    // Finding (2): Thread with worktree None fails closed on mutation
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    // Peer auto-registers an unbound thread
    let thread_id = CodexThreadId("th-unbound".into());
    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: thread_id.clone(),
        })
        .unwrap();

    let thread = adapter.get_thread(&thread_id).unwrap();
    assert!(thread.worktree.is_none());

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "unbound write".into(),
    };

    let target_wt = PathBuf::from("/repo/any-worktree");
    let err = adapter
        .apply_semantic_mutation(&thread_id, &target_wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("no bound worktree"));
}

#[test]
fn codex_auto_registered_threads_cap_enforced() {
    // Finding (2): Auto-registration cap of 64 threads is enforced
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    for i in 0..MAX_AUTO_REGISTERED_THREADS {
        let th = CodexThreadId(format!("th-auto-{i}"));
        adapter
            .ingest_event(CodexEvent::ThreadStarted { thread_id: th })
            .expect("auto-registration within limit");
    }

    // 65th auto-registration is denied
    let th_overflow = CodexThreadId("th-auto-overflow".into());
    let err = adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow.clone(),
        })
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("limit"));

    // Disconnect one of the live auto-registered threads
    let th_to_disc = CodexThreadId("th-auto-0".into());
    adapter
        .ingest_event(CodexEvent::Disconnected {
            thread_id: th_to_disc,
            reason: "done".into(),
        })
        .expect("disconnect succeeded");

    // Now a new auto-registration is accepted because live count is 63!
    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow,
        })
        .expect("new thread accepted after previous thread disconnected");

    // Live count is back to 64; 65th is denied again
    let th_overflow_2 = CodexThreadId("th-auto-overflow-2".into());
    assert!(adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow_2.clone(),
        })
        .is_err());

    // Completed thread releases its slot
    let th_to_complete = CodexThreadId("th-auto-1".into());
    adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: th_to_complete.clone(),
            turn_id: CodexTurnId("turn-1".into()),
        })
        .expect("turn started");
    adapter
        .ingest_event(CodexEvent::TurnCompleted {
            thread_id: th_to_complete,
            turn_id: CodexTurnId("turn-1".into()),
        })
        .expect("turn completed");

    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow_2,
        })
        .expect("new thread accepted after completed thread");

    // Failed thread releases its slot
    let th_overflow_3 = CodexThreadId("th-auto-overflow-3".into());
    assert!(adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow_3.clone(),
        })
        .is_err());

    let th_to_fail = CodexThreadId("th-auto-2".into());
    adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: th_to_fail.clone(),
            turn_id: CodexTurnId("turn-2".into()),
        })
        .expect("turn started");
    adapter
        .ingest_event(CodexEvent::TurnFailed {
            thread_id: th_to_fail,
            turn_id: CodexTurnId("turn-2".into()),
            reason: "turn error".into(),
        })
        .expect("turn failed");

    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: th_overflow_3,
        })
        .expect("new thread accepted after failed thread");
}

// traceability: F-019-STA-01, F-019-UNW-01 - completed auto threads cannot revive or bypass the live cap
#[test]
fn codex_completed_auto_thread_cannot_revive_or_bypass_live_cap() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    for i in 0..MAX_AUTO_REGISTERED_THREADS {
        adapter
            .ingest_event(CodexEvent::ThreadStarted {
                thread_id: CodexThreadId(format!("th-live-{i}")),
            })
            .expect("64 live auto-registered threads are admitted");
    }
    assert_eq!(adapter.live_auto_registered_count(), 64);

    let completed = CodexThreadId("th-live-0".into());
    adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: completed.clone(),
            turn_id: CodexTurnId("turn-done".into()),
        })
        .expect("turn starts before completion");
    adapter
        .ingest_event(CodexEvent::TurnCompleted {
            thread_id: completed.clone(),
            turn_id: CodexTurnId("turn-done".into()),
        })
        .expect("completion releases one live slot");
    assert_eq!(adapter.live_auto_registered_count(), 63);

    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-replacement".into()),
        })
        .expect("a new auto thread uses the released slot");
    assert_eq!(adapter.live_auto_registered_count(), 64);

    let err = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: completed.clone(),
            turn_id: CodexTurnId("turn-revive".into()),
        })
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(
        adapter.get_thread(&completed).unwrap().status,
        AgentThreadStatus::Completed
    );
    assert_eq!(adapter.live_auto_registered_count(), 64);

    let overflow = adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: CodexThreadId("th-overflow-after-revival".into()),
        })
        .unwrap_err();
    assert_eq!(
        overflow.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(adapter.live_auto_registered_count(), 64);
}

#[test]
fn codex_disconnected_throwaways_do_not_block_new_auto_registration() {
    // 64 disconnected throwaways do not block a legitimate registration
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    // 64 throwaway threads that immediately disconnect
    for i in 0..MAX_AUTO_REGISTERED_THREADS {
        let th = CodexThreadId(format!("th-throwaway-{i}"));
        adapter
            .ingest_event(CodexEvent::ThreadStarted {
                thread_id: th.clone(),
            })
            .expect("started");
        adapter
            .ingest_event(CodexEvent::Disconnected {
                thread_id: th,
                reason: "throwaway".into(),
            })
            .expect("disconnected");
    }

    // A legitimate new auto-registration must succeed because live non-terminal count is 0!
    let legitimate = CodexThreadId("th-legitimate".into());
    adapter
        .ingest_event(CodexEvent::ThreadStarted {
            thread_id: legitimate.clone(),
        })
        .expect("legitimate thread auto-registers even after 64 throwaways");

    assert_eq!(
        adapter.get_thread(&legitimate).unwrap().status,
        AgentThreadStatus::Idle
    );
}

#[test]
fn codex_adapter_approval_replay_returns_to_waiting_and_denies_mutation() {
    // Finding (3): Replay of a resolved request_id returns thread to Waiting and denies mutation
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-rep-adapter".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-rep-1".into(),
            category: "command".into(),
            intent: "edit document".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    adapter
        .resolve_thread_approval(&thread_id, "req-rep-1", ApprovalDecision::Approved)
        .expect("approved");
    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::Running
    );

    // Mutation is allowed while Running
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "first edit: ".into(),
    };
    let res = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op.clone()])
        .expect("first mutation succeeds");
    assert_eq!(res.revision, 1);

    // Replay of the same request_id puts thread back to WaitingForApproval
    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-rep-1".into(),
            category: "command".into(),
            intent: "edit document again".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    let thread_state = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(thread_state.status, AgentThreadStatus::WaitingForApproval);
    assert_eq!(
        thread_state.pending_approval_id.as_deref(),
        Some("req-rep-1")
    );

    // Mutation is now denied
    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::from_u64(1), vec![op])
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("waiting for approval"));
}

#[test]
fn codex_adapter_positive_path_waiting_to_approval_to_turn_started() {
    // Finding (3): Positive path: WaitingForApproval -> approval on bridge -> TurnStarted gives Running
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-pos-flow".into());
    adapter.create_thread(thread_id.clone(), None);

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-pos-1".into(),
            category: "command".into(),
            intent: "continue turn".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Approval recorded directly on bridge
    adapter
        .approval_bridge_mut()
        .resolve_thread_approval(&thread_id, "req-pos-1", ApprovalDecision::Approved)
        .expect("bridge resolution");

    // Next peer event TurnStarted advances thread to Running
    adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-pos-1".into()),
        })
        .expect("TurnStarted succeeds after approval");

    let thread = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(thread.status, AgentThreadStatus::Running);
    assert_eq!(thread.active_turn, Some(CodexTurnId("turn-pos-1".into())));
    assert_eq!(thread.pending_approval_id, None);
}

#[test]
fn codex_adapter_rejection_on_bridge_moves_thread_to_failed_in_ingest_event() {
    // Finding (3): Rejection on bridge moves thread to Failed in ingest_event and clears pending_approval_id
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-rej-bridge".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-rej-br".into(),
            category: "command".into(),
            intent: "dangerous op".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    // Rejection recorded on bridge
    adapter
        .approval_bridge_mut()
        .resolve_thread_approval(
            &thread_id,
            "req-rej-br",
            ApprovalDecision::Rejected {
                reason: "policy denial".into(),
            },
        )
        .expect("bridge rejection");

    // Next peer event TurnStarted is denied and transitions thread to Failed
    let err = adapter
        .ingest_event(CodexEvent::TurnStarted {
            thread_id: thread_id.clone(),
            turn_id: CodexTurnId("turn-rej-attempt".into()),
        })
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("rejected"));

    let thread = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(thread.status, AgentThreadStatus::Failed);
    assert_eq!(thread.pending_approval_id, None);

    // Mutation is denied on Failed thread
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "should fail".into(),
    };
    let mut_err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();
    assert_eq!(
        mut_err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(mut_err.message.contains("failed"));
}

#[test]
fn codex_adapter_disconnected_while_waiting_for_approval() {
    // Finding (3): Disconnected event while waiting for approval transitions thread to Disconnected and clears pending_approval_id
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );

    let thread_id = CodexThreadId("th-disc-wait".into());
    let wt = PathBuf::from("/repo/main");
    adapter.create_thread(thread_id.clone(), Some(wt.clone()));

    let initial_source = service.read().unwrap().document_source().unwrap().0;

    adapter
        .ingest_event(CodexEvent::ApprovalRequested {
            thread_id: thread_id.clone(),
            request_id: "req-disc-1".into(),
            category: "command".into(),
            intent: "edit document".into(),
            scope: String::new(),
            permission_mode: String::new(),
        })
        .unwrap();

    assert_eq!(
        adapter.get_thread(&thread_id).unwrap().status,
        AgentThreadStatus::WaitingForApproval
    );

    // Peer disconnects while waiting
    adapter
        .ingest_event(CodexEvent::Disconnected {
            thread_id: thread_id.clone(),
            reason: "client aborted".into(),
        })
        .expect("disconnect succeeds while waiting");

    let thread = adapter.get_thread(&thread_id).unwrap();
    assert_eq!(thread.status, AgentThreadStatus::Disconnected);
    assert_eq!(thread.pending_approval_id, None);

    // Document state remains intact
    let (current_source, rev, _) = service.read().unwrap().document_source().unwrap();
    assert_eq!(rev, 0);
    assert_eq!(current_source, initial_source);

    // Mutation is denied on Disconnected thread
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "should fail".into(),
    };
    let err = adapter
        .apply_semantic_mutation(&thread_id, &wt, BufferRevision::INITIAL, vec![op])
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("disconnected"));
}

#[test]
fn t2_f019_mutation_for_a_foreign_worktree_is_denied_and_the_source_is_untouched() {
    // F-019 permission fixture (T2, #191): a thread bound to one worktree is an unauthorised caller for any other.
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );
    let thread_id = CodexThreadId("th-bound-main".into());
    adapter.create_thread(thread_id.clone(), Some(PathBuf::from("/repo/main")));
    let initial_source = service.read().unwrap().document_source().unwrap().0;

    let op = || EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "foreign worktree write".into(),
    };
    let err = adapter
        .apply_semantic_mutation(
            &thread_id,
            &PathBuf::from("/repo/other"),
            BufferRevision::INITIAL,
            vec![op()],
        )
        .unwrap_err();
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::WorkspaceMismatch.code()
    );
    let (current_source, rev, _) = service.read().unwrap().document_source().unwrap();
    assert_eq!(rev, 0);
    assert_eq!(current_source, initial_source);

    // The same thread still writes in its own worktree: the refusal is about the caller's scope, not a latched failure.
    adapter
        .apply_semantic_mutation(
            &thread_id,
            &PathBuf::from("/repo/main"),
            BufferRevision::INITIAL,
            vec![op()],
        )
        .expect("a bound thread may write in its own worktree");
    let (after, rev, _) = service.read().unwrap().document_source().unwrap();
    assert_eq!(rev, 1);
    assert!(after.contains("foreign worktree write"));
}
