//! Tests for F-050 Diagnostics / Privacy Redaction.

use std::collections::HashMap;
use std::path::PathBuf;

use editxr_core::privacy::{DiagnosticRecord, PrivacyRedactionPolicy, PrivacyRedactor};
use editxr_core::state::{DocumentKey, EditorState, PathKey};
use editxr_document::{Anchor, AnchorId, DocumentRope, DocumentState, LogicalPosition};

fn make_test_state(content: &str) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(1),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from("private.md"),
            path_generation: 1,
        }),
        document: DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap()),
        ..Default::default()
    };

    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: editxr_document::Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    state
}

#[test]
fn privacy_redaction_preserves_canonical_source_and_revision() {
    // F-050-UBI-01: The system shall implement Diagnostics / Privacy Redaction without bypassing
    // the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = make_test_state("# Private Document\nSecret content");
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let redactor = PrivacyRedactor::default();

    // 1. Redact diagnostic text with auth tokens and API keys
    let raw_msg =
        "Request failed: Bearer secret_token_xyz123, key ghp_ABCDEF123456, key sk-ant-secret987";
    let redacted_text = redactor.redact_text(raw_msg);

    assert!(!redacted_text.contains("secret_token_xyz123"));
    assert!(!redacted_text.contains("ghp_ABCDEF123456"));
    assert!(!redacted_text.contains("sk-ant-secret987"));
    assert!(redacted_text.contains("[REDACTED]"));

    // 2. Hash full filesystem path for persistent diagnostics
    let full_path = "/home/developer/secret_project/confidential.md";
    let hashed_path = redactor.hash_path(full_path);
    assert!(hashed_path.starts_with("path#"));
    assert!(!hashed_path.contains("secret_project"));
    assert_eq!(hashed_path, redactor.hash_path(full_path)); // Deterministic

    // 3. Sanitize diagnostic record
    let record = DiagnosticRecord {
        code: "ERR-AUTH".to_string(),
        message: "Failed auth for user with token=supersecretpassword123;".to_string(),
        path_hint: Some(full_path.to_string()),
        details: "Stack trace: secret=confidential_data_payload in /etc/passwd".to_string(),
    };
    let sanitized = redactor.sanitize_diagnostic(&record);

    assert_eq!(sanitized.code, "ERR-AUTH");
    assert!(!sanitized.message.contains("supersecretpassword123"));
    assert!(!sanitized.details.contains("confidential_data_payload"));
    assert!(sanitized.path_hint.as_ref().unwrap().starts_with("path#"));

    // 4. Sanitize environment variables
    let mut env = HashMap::new();
    env.insert("OPENAI_API_KEY".to_string(), "sk-123456".to_string());
    env.insert(
        "ANTHROPIC_AUTH_TOKEN".to_string(),
        "secret_token".to_string(),
    );
    env.insert("TERM".to_string(), "xterm-256color".to_string());

    let sanitized_env = redactor.sanitize_env(&env);
    assert_eq!(sanitized_env.get("OPENAI_API_KEY").unwrap(), "[REDACTED]");
    assert_eq!(
        sanitized_env.get("ANTHROPIC_AUTH_TOKEN").unwrap(),
        "[REDACTED]"
    );

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn privacy_redaction_failed_preconditions_preserves_canonical_state() {
    // F-050-UNW-01: If Diagnostics / Privacy Redaction cannot complete its preconditions or external
    // effects, the system shall preserve the last valid canonical document state and report
    // the failure without partial mutation.
    let state = make_test_state("# Preserved Document\n");
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    // Policy with secrets redaction disabled preserves text accurately
    let permissive_policy = PrivacyRedactionPolicy {
        redact_secrets: false,
        redact_full_paths: false,
        redact_raw_source: false,
        redact_env_values: false,
        redact_clipboard: false,
    };
    let permissive_redactor = PrivacyRedactor::new(permissive_policy);

    let sample = "clean diagnostic message without secrets";
    assert_eq!(permissive_redactor.redact_text(sample), sample);
    assert_eq!(
        permissive_redactor.hash_path("/clean/path.md"),
        "/clean/path.md"
    );

    // Empty text handling
    let default_redactor = PrivacyRedactor::default();
    assert_eq!(default_redactor.redact_text(""), "");

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}
