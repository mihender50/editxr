//! Integration tests for Claude Code integration (spec §19F, F-020).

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

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::capability::AgentRole;
use editxr_ipc::claude::{
    ClaudeCodeAdapter, ClaudeDoctor, ClaudeMcpProfile, ClaudeOperation, ClaudePermissionProfile,
    ClaudeProgressReport, ClaudeSessionMetadata, NormalizedTaskResult,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::transport::McpHandler;

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Architecture Overview\n\nClaude Code test document.\n\n## Implementation Details\n\nSection text.\n";
    InMemoryControlService::new(doc, Some("ws-claude".into()))
}

#[test]
fn scenario_claude_mcp_read() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // 1. Read document info via MCP
    let req_info = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#;
    let resp_info = server.handle(req_info).expect("response");
    let json_info = JsonValue::parse(&resp_info).expect("valid json");

    assert!(json_info.get("error").is_none());
    let content_text = json_info
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|item| item.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");

    let parsed_info = JsonValue::parse(content_text).expect("parsed info");
    assert_eq!(
        parsed_info.get("workspace_id").and_then(|w| w.as_str()),
        Some("ws-claude")
    );
    assert_eq!(
        parsed_info.get("revision").and_then(|r| r.as_u64()),
        Some(0)
    );

    // 2. Read outline via MCP
    let req_outline = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#;
    let resp_outline = server.handle(req_outline).expect("response");
    let json_outline = JsonValue::parse(&resp_outline).expect("valid json");
    assert!(json_outline.get("error").is_none());
}

#[test]
fn scenario_claude_mcp_proposal() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::for_role(AgentRole::Reviewer),
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Proposed change: ".into(),
    };

    let proposal_id = adapter.submit_proposal(&[op]).expect("proposal submitted");
    assert!(proposal_id.starts_with("prop-claude-"));

    // Verify document source and revision remain UNCHANGED by proposal
    let guard = service.read().unwrap();
    let (source, rev, _) = guard.document_source().unwrap();
    assert_eq!(rev, 0);
    assert!(source.starts_with("# Architecture Overview"));
}

#[test]
fn scenario_claude_headless_completion() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let structured_output = r#"{"summary":"Refactored auth module","files_modified":["src/auth.rs"],"tests_passed":true}"#;

    let res = adapter.normalize_task_completion(
        "task-headless-01",
        Some(0),
        "Execution finished successfully in 4.2s",
        Some(structured_output),
    );

    assert_eq!(res.task_id, "task-headless-01");
    assert!(res.success);
    assert_eq!(res.exit_code, Some(0));
    assert!(!res.is_degraded);

    let structured = res.structured_data.expect("structured data");
    assert_eq!(
        structured.get("summary").and_then(|s| s.as_str()),
        Some("Refactored auth module")
    );
    assert_eq!(
        structured.get("tests_passed").and_then(|b| b.as_bool()),
        Some(true)
    );
}

#[test]
fn scenario_claude_permission_denied() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    // Set permission profile to ReadOnly
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::for_role(AgentRole::ReadOnly),
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Unauthorized write".into(),
    };

    let err = adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "claude-client")
        .unwrap_err();

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert!(err.message.contains("Permission denied"));
    assert!(err.message.contains("ReadOnly"));

    // Document state remains untouched
    let guard = service.read().unwrap();
    assert_eq!(guard.editor_info().unwrap().revision, 0);
}

#[test]
fn scenario_claude_session_resume_metadata() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let vendor_session = ClaudeSessionMetadata {
        session_id: "claude-session-uuid-98765".to_string(),
        resumable: true,
        cwd: PathBuf::from("/repo/main"),
    };

    adapter.attach_session(vendor_session.clone());
    assert_eq!(adapter.active_session, Some(vendor_session));

    // Perform an edit while session is attached
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Session edit: ".into(),
    };

    let res = adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "claude-agent")
        .expect("mutation succeeded");

    // Transaction identity is strictly monotonically increasing BufferRevision
    assert_eq!(res.revision, 1);

    // Editor transaction identity remains revision 1, not the vendor session ID
    let info = adapter.query_editor_info().unwrap();
    assert_eq!(info.revision, 1);
    assert_ne!(info.revision.to_string(), "claude-session-uuid-98765");
}

#[test]
fn claude_preserves_canonical_source_and_single_writer() {
    // F-020-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Canonical write: ".into(),
    };

    let res = adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "claude-writer")
        .expect("applied");

    assert_eq!(res.revision, 1);
    assert_eq!(service.read().unwrap().editor_info().unwrap().revision, 1);
}

#[test]
fn claude_user_visible_state_consistent_with_revision_and_workspace() {
    // F-020-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let info_initial = adapter.query_editor_info().unwrap();
    assert_eq!(info_initial.revision, 0);
    assert_eq!(info_initial.workspace_id, "ws-claude");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "New text: ".into(),
    };
    adapter
        .apply_semantic_mutation(BufferRevision::INITIAL, vec![op], "claude-1")
        .unwrap();

    let info_after = adapter.query_editor_info().unwrap();
    assert_eq!(info_after.revision, 1);
    assert_eq!(info_after.workspace_id, "ws-claude");
}

#[test]
fn claude_mcp_policy_applied() {
    // F-020-EVT-01: MCP server enforces capability and revision rules
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Set policy to ReadOnly
    server.set_role(AgentRole::ReadOnly);

    let req_mutate = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"workspace_id":"ws-claude","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a","affinity":"after"},"text":"fail"}]}}}"#;
    let resp = server.handle(req_mutate).expect("response");
    let json = JsonValue::parse(&resp).expect("json");

    assert!(json.get("error").is_some());
    let err_code = json
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_i64())
        .unwrap();
    assert_eq!(err_code, ApplicationErrorCode::CapabilityDenied.code());
}

fn assert_headless_control_message(payload: &(dyn std::any::Any + Send), expected: &str) {
    let message = if let Some(message) = payload.downcast_ref::<String>() {
        message.as_str()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else {
        panic!("headless control produced a non-string panic payload");
    };
    assert!(
        message.contains(expected),
        "headless control rejected for an unrelated reason: {message:?}; expected {expected:?}"
    );
}

// traceability: F-020-EVT-02 - exit success and JSON degradation are independent; exact ordered history retains session metadata.
// mutant: HCD-M1/M2/M3 replace each control's expected diagnostic with a wrong marker; assertion-sensitivity evidence only.
#[test]
fn claude_headless_task_normalization() {
    // F-020-EVT-02: Normalizes completion result for headless tasks
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let res = adapter.normalize_task_completion(
        "headless-task-42",
        Some(1),
        "Build failed: syntax error in main.rs:12",
        None,
    );

    assert_eq!(res.task_id, "headless-task-42");
    assert!(!res.success);
    assert_eq!(res.exit_code, Some(1));
    assert!(res.is_degraded);
    assert!(res.raw_output.contains("syntax error"));

    // An independent adapter keeps the original failed/unstructured witness intact.
    // The executable path is inert constructor metadata; no provider is launched.
    let mut matrix_adapter = ClaudeCodeAdapter::new(
        PathBuf::from("unused-matrix-provider"),
        "ws-matrix",
        ClaudeMcpProfile::default_editxr("matrix-workspace"),
        ClaudePermissionProfile::default(),
        Arc::new(RwLock::new(create_sample_service())),
    );
    let session = ClaudeSessionMetadata {
        session_id: "session-matrix-雪".to_string(),
        resumable: true,
        cwd: PathBuf::from("matrix-workspace"),
    };
    matrix_adapter.attach_session(session.clone());
    let expected_json = JsonValue::Object(vec![
        ("summary".to_string(), JsonValue::String("完了".to_string())),
        ("checked".to_string(), JsonValue::Bool(true)),
    ]);
    let validate_result_and_history =
        |actual: &NormalizedTaskResult,
         expected: &NormalizedTaskResult,
         history: &[NormalizedTaskResult],
         expected_history: &[NormalizedTaskResult]| {
            assert_eq!(
                actual, expected,
                "matrix result must match independent expectation"
            );
            assert_eq!(
                history.len(),
                expected_history.len(),
                "one history entry per call"
            );
            assert_eq!(
                history, expected_history,
                "complete ordered history must be retained"
            );
        };
    let mut expected_history = Vec::new();
    assert!(matrix_adapter.task_history.is_empty());
    for (exit_index, exit_code) in [Some(0), Some(7), None].into_iter().enumerate() {
        for (json_index, structured_json) in [
            None,
            Some(r#"{"summary":"完了","checked":true}"#),
            Some(r#"{"summary":broken}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let task_id = format!("matrix-{exit_index}-{json_index}");
            let raw_output = format!("結果 雪 🦀 {task_id} — raw only");
            let expected = NormalizedTaskResult {
                task_id: task_id.clone(),
                success: exit_code == Some(0),
                exit_code,
                raw_output: raw_output.clone(),
                structured_data: (json_index == 1).then(|| expected_json.clone()),
                vendor_session: Some(session.clone()),
                is_degraded: json_index != 1,
            };
            let previous_len = matrix_adapter.task_history.len();
            let captured = matrix_adapter.normalize_task_completion(
                task_id,
                exit_code,
                raw_output,
                structured_json,
            );
            let captured_history = matrix_adapter.task_history.clone();
            expected_history.push(expected.clone());
            assert_eq!(captured_history.len(), previous_len + 1);
            validate_result_and_history(&captured, &expected, &captured_history, &expected_history);

            // Test-local oracle controls, not production-defect RED claims.
            if (exit_code == Some(0) && json_index == 2)
                || (exit_code == Some(7) && json_index == 1)
            {
                let mut corrupted = captured.clone();
                corrupted.success = !expected.success;
                let panic = std::panic::catch_unwind(|| {
                    validate_result_and_history(
                        &corrupted,
                        &expected,
                        &captured_history,
                        &expected_history,
                    );
                })
                .expect_err("flipped success must be rejected");
                assert_headless_control_message(
                    panic.as_ref(),
                    "matrix result must match independent expectation",
                );
            }
            let mut missing_session = captured.clone();
            missing_session.vendor_session = None;
            let panic = std::panic::catch_unwind(|| {
                validate_result_and_history(
                    &missing_session,
                    &expected,
                    &captured_history,
                    &expected_history,
                );
            })
            .expect_err("missing vendor session must be rejected");
            assert_headless_control_message(
                panic.as_ref(),
                "matrix result must match independent expectation",
            );
            if captured_history.len() > 1 {
                let mut stale_history = captured_history.clone();
                stale_history[0] = captured.clone();
                let panic = std::panic::catch_unwind(|| {
                    validate_result_and_history(
                        &captured,
                        &expected,
                        &stale_history,
                        &expected_history,
                    );
                })
                .expect_err("stale history must be rejected");
                assert_headless_control_message(
                    panic.as_ref(),
                    "complete ordered history must be retained",
                );
            }
        }
    }
    assert_eq!(matrix_adapter.task_history.len(), 9);
    assert_eq!(matrix_adapter.task_history, expected_history);
}

#[test]
fn claude_unstructured_progress_does_not_invent_events() {
    // F-020-STA-01: Do not invent event detail from unstable text parsing
    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = ClaudeCodeAdapter::new(
        PathBuf::from("/usr/local/bin/claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("/repo/main"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let report = adapter.ingest_progress("Working... [45%] checking packages...");
    match report {
        ClaudeProgressReport::DegradedText { raw_output } => {
            assert_eq!(raw_output, "Working... [45%] checking packages...");
        }
        ClaudeProgressReport::Structured { .. } => {
            panic!("Should not invent structured progress from unstructured raw text");
        }
    }
}

#[test]
fn claude_permission_denial_does_not_weaken_policy() {
    // F-020-UNW-01: Requested permission unavailable fails task without weakening policy
    let profile = ClaudePermissionProfile::for_role(AgentRole::Reviewer);

    let res_mutate = profile.check_permission(ClaudeOperation::Mutate);
    assert!(res_mutate.is_err());
    let err_mutate = res_mutate.unwrap_err();
    assert_eq!(err_mutate.operation, ClaudeOperation::Mutate);
    assert_eq!(err_mutate.role, AgentRole::Reviewer);
    assert!(err_mutate.actionable_remedy.contains("Permission denied"));

    let res_cmd = profile.check_permission(ClaudeOperation::ExecuteCommand);
    assert!(res_cmd.is_err());
    let err_cmd = res_cmd.unwrap_err();
    assert_eq!(err_cmd.operation, ClaudeOperation::ExecuteCommand);

    // Reading and proposing are still allowed
    assert!(profile.check_permission(ClaudeOperation::Read).is_ok());
    assert!(profile.check_permission(ClaudeOperation::Propose).is_ok());
}

static PATH_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvPathGuard {
    orig: Option<std::ffi::OsString>,
}

impl Drop for EnvPathGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.orig {
            std::env::set_var("PATH", p);
        } else {
            std::env::remove_var("PATH");
        }
    }
}

#[test]
fn claude_doctor_diagnostic_suite() {
    // Verifies Doctor diagnostics according to spec §19F.3 using deterministic mock executable on PATH
    let _lock = PATH_MUTEX.lock().unwrap();
    let temp_dir =
        crate::test_tmp::temp_dir().join(format!("editxr-claude-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).expect("create diag temp dir");

    let mock_claude = temp_dir.join("claude");
    stub_writer::write_executable_stub(&mock_claude, b"#!/bin/sh\nexit 0\n")
        .expect("write mock claude");

    let _guard = EnvPathGuard {
        orig: std::env::var_os("PATH"),
    };
    std::env::set_var("PATH", &temp_dir);

    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = ClaudeCodeAdapter::new(
        PathBuf::from("claude"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("ws-claude"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let report = adapter.run_doctor();
    assert!(report.healthy);
    assert_eq!(report.checks.len(), 6);
    assert!(report.checks.iter().all(|c| c.passed));

    let presence_check = report
        .checks
        .iter()
        .find(|c| c.name == "claude_presence")
        .expect("claude_presence check item must be present");
    assert!(presence_check.passed);
    assert!(presence_check.detail.contains("available at claude"));

    // MCP-SURF1: the default profile names no stdio launcher, so it writes no snippet.
    assert!(adapter.mcp_profile.generate_mcp_config_json().is_err());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn claude_doctor_reports_unhealthy_when_executable_missing() {
    // F-020-EVT-01: Verifies that Doctor reports an unhealthy diagnosis when executable is absent
    let service = Arc::new(RwLock::new(create_sample_service()));
    let adapter = ClaudeCodeAdapter::new(
        PathBuf::from("nonexistent_claude_binary_fixture"),
        "ws-claude",
        ClaudeMcpProfile::default_editxr("ws-claude"),
        ClaudePermissionProfile::default(),
        Arc::clone(&service),
    );

    let report = adapter.run_doctor();
    assert!(
        !report.healthy,
        "doctor report must be unhealthy when executable is missing"
    );
    let check = report
        .checks
        .iter()
        .find(|c| c.name == "claude_presence")
        .expect("claude_presence check item must be present");
    assert!(
        !check.passed,
        "claude_presence check must fail for nonexistent executable"
    );
    assert!(
        check.detail.contains("not found"),
        "detail must state executable was not found, got: {}",
        check.detail
    );
    assert!(
        check.actionable_remedy.is_some(),
        "actionable remedy must be provided for missing executable"
    );
}

#[test]
fn claude_doctor_bare_name_not_fabricated() {
    // F-020-EVT-01: Verifies that bare command names are not fabricated as present without PATH existence
    assert!(
        !ClaudeDoctor::is_executable_available(Path::new("definitely_missing_claude_binary_xyz")),
        "nonexistent bare command must not report as available"
    );
}

#[test]
fn claude_doctor_path_resolution_deterministic() {
    // F-020-EVT-01: Deterministic PATH resolution requiring executable bits (mode & 0o111)
    let _lock = PATH_MUTEX.lock().unwrap();
    let temp_dir =
        crate::test_tmp::temp_dir().join(format!("editxr-claude-path-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");

    // 1. Executable file (0755)
    let exec_name = "mock-claude-exec";
    let exec_path = temp_dir.join(exec_name);
    stub_writer::write_executable_stub(&exec_path, b"#!/bin/sh\nexit 0\n").expect("write exec");

    // 2. Non-executable file (0644)
    let nonexec_name = "mock-claude-nonexec";
    let nonexec_path = temp_dir.join(nonexec_name);
    std::fs::write(&nonexec_path, b"just text").expect("write nonexec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&nonexec_path, std::fs::Permissions::from_mode(0o644))
            .expect("set 0644");
    }

    let _guard = EnvPathGuard {
        orig: std::env::var_os("PATH"),
    };
    std::env::set_var("PATH", &temp_dir);

    // Bare name on PATH with exec bit => found
    let found_on_path = ClaudeDoctor::is_executable_available(Path::new(exec_name));

    // Bare name on PATH with 0644 => rejected on Unix
    #[cfg(unix)]
    let nonexec_on_path_rejected = !ClaudeDoctor::is_executable_available(Path::new(nonexec_name));
    #[cfg(not(unix))]
    let nonexec_on_path_rejected = true;

    // Explicit path to 0644 => rejected on Unix
    #[cfg(unix)]
    let explicit_nonexec_rejected = !ClaudeDoctor::is_executable_available(&nonexec_path);
    #[cfg(not(unix))]
    let explicit_nonexec_rejected = true;

    // Explicit path to 0755 => found
    let explicit_exec_found = ClaudeDoctor::is_executable_available(&exec_path);

    let _ = std::fs::remove_dir_all(&temp_dir);

    assert!(
        found_on_path,
        "executable in PATH must be found by bare name"
    );
    assert!(
        nonexec_on_path_rejected,
        "0644 file on PATH must not be considered executable"
    );
    assert!(
        explicit_nonexec_rejected,
        "0644 explicit path must not be considered executable"
    );
    assert!(
        explicit_exec_found,
        "0755 explicit path must be considered executable"
    );
}

#[test]
fn claude_doctor_bare_name_does_not_probe_cwd() {
    // F-020-EVT-01: Bare name resolution never searches cwd (Command::new on Unix)
    let _lock = PATH_MUTEX.lock().unwrap();

    let stray_name = format!("mock_stray_claude_{}", std::process::id());
    let stray_path = PathBuf::from(&stray_name);
    stub_writer::write_executable_stub(&stray_path, b"#!/bin/sh\nexit 0\n")
        .expect("write stray file");

    let empty_dir = crate::test_tmp::temp_dir().join(format!("empty_path_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&empty_dir);

    let _guard = EnvPathGuard {
        orig: std::env::var_os("PATH"),
    };
    std::env::set_var("PATH", &empty_dir);

    let found = ClaudeDoctor::is_executable_available(Path::new(&stray_name));

    let _ = std::fs::remove_file(&stray_path);
    let _ = std::fs::remove_dir_all(&empty_dir);

    assert!(
        !found,
        "bare name existing in cwd must not be reported available when not on PATH"
    );
}

#[test]
fn claude_windows_append_extension_preserves_dotted_name() {
    // F-020-EVT-01: with_extension replaces dotted name; append_extension preserves it
    let p = Path::new("claude.v2");
    assert_eq!(
        editxr_ipc::append_extension(p, ".exe"),
        PathBuf::from("claude.v2.exe")
    );
    assert_eq!(
        editxr_ipc::append_extension(Path::new("C:\\bin\\claude"), ".cmd"),
        PathBuf::from("C:\\bin\\claude.cmd")
    );
}
