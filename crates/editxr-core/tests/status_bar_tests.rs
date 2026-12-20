//! Tests for F-028 Status Bar and Notifications.

use editxr_core::state::EditorState;
use editxr_core::status_bar::{
    IntegrationHealth, Notification, NotificationManager, NotificationSeverity, StatusBarModel,
};

#[test]
fn status_bar_preserves_canonical_source_and_revision() {
    // F-028-UBI-01: Status bar rendering MUST NOT mutate canonical document rope or revision.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let model = StatusBarModel {
        file_name: "test.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: initial_rev.get(),
        git_status: Some("main [clean]".to_string()),
        mcp_health: IntegrationHealth::Healthy,
        active_notification: None,
    };

    let line = model.render_line(100);
    assert!(line.contains("test.md"));
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn status_bar_consistent_with_revision_and_workspace() {
    // F-028-UBI-02: Status bar segments reflect current revision and workspace state.
    let model = StatusBarModel {
        file_name: "doc.md".to_string(),
        is_dirty: true,
        cursor: (42, 12),
        revision: 7,
        git_status: Some("feature-1".to_string()),
        mcp_health: IntegrationHealth::Healthy,
        active_notification: None,
    };

    let rendered = model.render_line(100);
    assert!(rendered.contains("doc.md [+]"));
    assert!(rendered.contains("r7"));
    assert!(rendered.contains("Ln 42, Col 12"));
    assert!(rendered.contains("git:feature-1"));
}

#[test]
fn status_bar_updates_compact_segment_on_state_change() {
    // F-028-EVT-01: When state changes, status segment updates immediately.
    let mut model = StatusBarModel {
        file_name: "clean.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: None,
    };
    assert!(!model.render_line(80).contains("[+]"));

    // Mutate state to dirty
    model.is_dirty = true;
    model.revision = 2;
    let dirty_rendered = model.render_line(80);
    assert!(dirty_rendered.contains("[+]"));
    assert!(dirty_rendered.contains("r2"));
}

#[test]
fn status_bar_enqueues_and_coalesces_notifications() {
    // F-028-EVT-02: Enqueues/coalesces notifications by severity and key.
    let mut manager = NotificationManager::new();

    // Push info notification
    manager.push(Notification::info("save", "Document saved"));
    assert_eq!(manager.len(), 1);
    assert_eq!(manager.current().unwrap().message, "Document saved");

    // Overwrite same key with new message
    manager.push(Notification::info("save", "Document re-saved"));
    assert_eq!(manager.len(), 1, "coalesced into single key entry");
    assert_eq!(manager.current().unwrap().message, "Document re-saved");

    // Push second notification with distinct key
    manager.push(Notification::info("sync", "Synced"));
    assert_eq!(manager.len(), 2);
}

// traceability: untraced - CB-NOTIFICATION-REPLACE-01 / F-028-EVT-02 coverage; slice forbids manifest edits (EX-1350).
// mutant: captured Error retains Progress progress; captured Info retains Error sticky or timestamp.
#[test]
fn cb_notification_same_key_replaces_complete_record() {
    use std::time::{Duration, Instant};

    fn validate_record(actual: Option<&Notification>, expected: &Notification) {
        assert_eq!(actual, Some(expected), "complete replacement record");
    }

    let mut manager = NotificationManager::new();
    let key = "agent:replacement";
    let base = Instant::now();
    let mut progress = Notification::progress(key, "Processing", 37);
    progress.timestamp = base;
    let expected_progress = progress.clone();
    manager.push(progress);
    assert_eq!(manager.len(), 1);
    validate_record(manager.current(), &expected_progress);

    let mut error = Notification::error(key, "Processing failed");
    error.timestamp = base + Duration::from_secs(1);
    let expected_error = error.clone();
    manager.push(error);
    assert_eq!(manager.len(), 1);
    validate_record(manager.current(), &expected_error);
    let captured_error = manager.current().unwrap().clone();

    let mut info = Notification::info(key, "Processing recovered");
    info.timestamp = base + Duration::from_secs(2);
    let expected_info = info.clone();
    manager.push(info);
    assert_eq!(manager.len(), 1);
    validate_record(manager.current(), &expected_info);
    let captured_info = manager.current().unwrap().clone();

    // Test-local negative controls use the same validator as the real observations.
    let mut stale_progress = captured_error.clone();
    stale_progress.progress = expected_progress.progress;
    assert!(std::panic::catch_unwind(|| {
        validate_record(Some(&stale_progress), &expected_error);
    })
    .is_err());

    let mut stale_sticky = captured_info.clone();
    stale_sticky.sticky = captured_error.sticky;
    assert!(std::panic::catch_unwind(|| {
        validate_record(Some(&stale_sticky), &expected_info);
    })
    .is_err());

    let mut stale_timestamp = captured_info;
    stale_timestamp.timestamp = captured_error.timestamp;
    assert!(std::panic::catch_unwind(|| {
        validate_record(Some(&stale_timestamp), &expected_info);
    })
    .is_err());

    assert!(manager.dismiss(key));
    assert!(manager.is_empty());
    assert_eq!(manager.len(), 0);
    assert_eq!(manager.current(), None);

    let mut restarted = Notification::progress(key, "Processing restarted", 5);
    restarted.timestamp = base + Duration::from_secs(3);
    let expected_restarted = restarted.clone();
    manager.push(restarted);
    assert_eq!(manager.len(), 1);
    validate_record(manager.current(), &expected_restarted);
}

#[test]
fn status_bar_readonly_refusal_visible_over_long_ascii_path() {
    // editxr #289 / F-028-STA-01: truncate the path so the refused-save notice fits at width 80.
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/alpha.md");
    let notice = Notification::error("save", "Cannot save: document is read-only");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: true,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(notice),
    };
    let line = model.render_line(80);
    assert!(
        line.contains("Cannot save: document is read-only"),
        "notice must remain visible: {line:?}"
    );
    assert!(
        line.contains("alpha.md"),
        "basename tail preserved: {line:?}"
    );
}

#[test]
fn status_bar_hides_low_priority_segments_when_narrow() {
    // F-028-STA-01: On narrow terminals, hide Git and integrations first.
    let model = StatusBarModel {
        file_name: "important_document.md".to_string(),
        is_dirty: true,
        cursor: (10, 5),
        revision: 4,
        git_status: Some("main [clean]".to_string()),
        mcp_health: IntegrationHealth::Degraded,
        active_notification: None,
    };

    // Wide (100 cols): contains Git and MCP status
    let wide = model.render_line(100);
    assert!(wide.contains("git:main"));
    assert!(wide.contains("MCP:degraded"));

    // Narrow (40 cols): suppresses Git and MCP to preserve document name and dirty marker
    let narrow = model.render_line(40);
    assert!(narrow.contains("important_document.md [+]"));
    assert!(!narrow.contains("git:"));
    assert!(!narrow.contains("MCP:"));
}

#[test]
fn status_bar_coalesces_repetitive_agent_progress() {
    // F-028-UNW-01: Repetitive agent progress coalesces rather than spamming.
    let mut manager = NotificationManager::new();

    // 20 rapid progress events from agent
    for pct in (5..=100).step_by(5) {
        manager.push(Notification::progress("agent:task", "Processing", pct));
    }

    // Still only 1 active notification for this task key
    assert_eq!(manager.len(), 1);
    let active = manager.current().unwrap();
    assert_eq!(active.progress, Some(100));
}

#[test]
fn scenario_status_bar_wide() {
    // Scenario: Wide status bar
    let model = StatusBarModel {
        file_name: "notes.md".to_string(),
        is_dirty: false,
        cursor: (15, 8),
        revision: 10,
        git_status: Some("develop [ahead 1]".to_string()),
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info("lsp", "LSP ready")),
    };

    let rendered = model.render_line(120);
    assert!(rendered.contains("notes.md"));
    assert!(rendered.contains("git:develop [ahead 1]"));
    assert!(rendered.contains("[LSP ready]"));
    assert!(rendered.contains("Ln 15, Col 8"));
}

#[test]
fn scenario_status_bar_narrow_terminal() {
    // Scenario: Narrow terminal
    let model = StatusBarModel {
        file_name: "app.rs".to_string(),
        is_dirty: true,
        cursor: (5, 2),
        revision: 1,
        git_status: Some("feature".to_string()),
        mcp_health: IntegrationHealth::Degraded,
        active_notification: None,
    };

    let narrow = model.render_line(30);
    assert_eq!(narrow, "app.rs [+]");
}

#[test]
fn scenario_status_bar_dirty_indicator() {
    // Scenario: Dirty indicator
    let clean = StatusBarModel {
        file_name: "file.txt".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: None,
    };
    assert!(!clean.render_line(50).contains("[+]"));

    let dirty = StatusBarModel {
        is_dirty: true,
        ..clean
    };
    assert!(dirty.render_line(50).contains("[+]"));
}

#[test]
fn scenario_status_bar_mcp_degraded() {
    // Scenario: MCP degraded
    let model = StatusBarModel {
        file_name: "test.md".to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 1,
        git_status: None,
        mcp_health: IntegrationHealth::Degraded,
        active_notification: None,
    };

    let rendered = model.render_line(90);
    assert!(rendered.contains("MCP:degraded"));
}

#[test]
fn scenario_status_bar_agent_progress_coalescing() {
    // Scenario: Agent progress coalescing
    let mut manager = NotificationManager::new();
    manager.push(Notification::progress("tool:1", "Compiling", 10));
    manager.push(Notification::progress("tool:1", "Compiling", 50));
    manager.push(Notification::progress("tool:1", "Compiling", 90));

    assert_eq!(manager.len(), 1);
    assert_eq!(manager.current().unwrap().progress, Some(90));
}

#[test]
fn scenario_status_bar_error_persists() {
    // Scenario: Error persists (sticky error takes precedence over ephemeral info)
    let mut manager = NotificationManager::new();

    manager.push(Notification::error("fs:err", "Failed to save document"));
    manager.push(Notification::info("tick", "Tick event"));

    // Error notification must take precedence and remain sticky
    let current = manager.current().unwrap();
    assert_eq!(current.severity, NotificationSeverity::Error);
    assert!(current.sticky);
    assert_eq!(current.message, "Failed to save document");
}

// traceability: F-028-STA-01 - an informational menu refusal remains visible beside a long document path.
#[test]
fn status_bar_info_notice_visible_over_long_ascii_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/alpha.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 3),
        revision: 1,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info("selection", "Nothing selected to cut")),
    };
    let line = model.render_line(80);
    assert!(
        line.contains("Nothing selected to cut"),
        "notice hidden: {line:?}"
    );
    assert!(line.contains("alpha.md"), "basename hidden: {line:?}");
    assert!(
        line.chars().count() <= 80,
        "status row overflowed: {line:?}"
    );
}

// traceability: F-028-STA-01 - command palette stays full-width when the path is long (>= 60 cols).
#[test]
fn status_bar_command_palette_prompt_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/palette/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Command Palette (type to filter, Enter to run, Esc to close)",
        )),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(
        line.ends_with("Ln 1, Col 1"),
        "cursor segment must stay visible: {line:?}"
    );
    assert!(
        !line.contains("git:"),
        "mode prompt must not use compact notice row: {line:?}"
    );
}

// traceability: F-028-STA-01 - command palette prompt keeps doc.md on an 80-column row.
#[test]
fn status_bar_command_palette_prompt_keeps_basename_at_80_columns() {
    let rel_path = "tests-tmp/e109-state/palette/doc.md";
    let model = StatusBarModel {
        file_name: rel_path.to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Command Palette (type to filter, Enter to run, Esc to close)",
        )),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(
        line.contains("Command Palette"),
        "palette prompt hidden: {line:?}"
    );
    assert!(
        line.contains(rel_path),
        "short-path palette must keep the full document segment when the row fits: {line:?}"
    );
}

// traceability: F-028-STA-01 - command palette with git keeps git on the full-width row.
#[test]
fn status_bar_command_palette_prompt_keeps_git_segment_at_80_columns() {
    let rel_path = "tests-tmp/e109-state/palette/doc.md";
    let model = StatusBarModel {
        file_name: rel_path.to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: Some("main [clean]".to_string()),
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Command Palette (type to filter, Enter to run, Esc to close)",
        )),
    };
    let line = model.render_line(80);
    assert!(
        line.contains("git:main [clean]"),
        "palette prompt must not drop git when the full row fits: {line:?}"
    );
}

// traceability: F-028-STA-01 - Save As cancel notice never uses compact row beside a long path.
#[test]
fn status_bar_save_as_cancel_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/save-as/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info("status", "Save As cancelled")),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(
        line.ends_with("Ln 1, Col 1"),
        "cursor segment must stay visible: {line:?}"
    );
    assert!(
        !line.contains("git:"),
        "Save As mode prompt must not use compact notice row: {line:?}"
    );
}

// traceability: F-028-STA-01 - quit-confirm cancel never uses compact row beside a long path.
#[test]
fn status_bar_quit_cancel_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/quit/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: true,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Quit cancelled; editing resumed",
        )),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(line.ends_with("Ln 1, Col 1"), "cursor visible: {line:?}");
}

// traceability: F-028-STA-01 - intent prompt never uses compact row beside a long path.
#[test]
fn status_bar_intent_prompt_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/intent/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info("status", "Intent prompt: █")),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(line.ends_with("Ln 1, Col 1"), "cursor visible: {line:?}");
}

// traceability: F-028-STA-01 - find/search prompt never uses compact row beside a long path.
#[test]
fn status_bar_search_prompt_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/find/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info("status", "Search: needle")),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(line.ends_with("Ln 1, Col 1"), "cursor visible: {line:?}");
}

// traceability: F-028-STA-01 - visual consent stays full-width when the path is long (>= 60 cols).
#[test]
fn status_bar_visual_consent_prompt_keeps_full_width_with_long_document_path() {
    let segment = "a".repeat(61);
    let long_path = format!("/{segment}/{segment}/{segment}/consent-preview/doc.md");
    let model = StatusBarModel {
        file_name: long_path,
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Visual Consent Preview: table_convert (confidence: 0.95). [Y] to commit, [N/Esc] to reject.",
        )),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(
        line.ends_with("Ln 1, Col 1"),
        "cursor segment must stay visible: {line:?}"
    );
    assert!(
        !line.contains("git:"),
        "mode prompt must not use compact notice row: {line:?}"
    );
}

// traceability: F-028-STA-01 - visual consent prompt keeps doc.md on an 80-column row.
#[test]
fn status_bar_visual_consent_prompt_keeps_basename_at_80_columns() {
    let rel_path = "tests-tmp/e109-state/consent-preview/doc.md";
    let model = StatusBarModel {
        file_name: rel_path.to_string(),
        is_dirty: false,
        cursor: (1, 1),
        revision: 0,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(Notification::info(
            "status",
            "Visual Consent Preview: table_convert (confidence: 0.95). [Y] to commit, [N/Esc] to reject.",
        )),
    };
    let line = model.render_line(80);
    assert!(line.contains("doc.md"), "basename hidden: {line:?}");
    assert!(
        line.contains("Visual Consent"),
        "consent lead-in hidden: {line:?}"
    );
}

// traceability: F-028-FAIL-01 - a failed save stays the visible notice at a narrow width, and clears only by its own key.
// mutant: current() ignores severity and returns the newest notice; dismiss() removes every notice instead of the keyed one.
#[test]
fn f028_failed_save_error_stays_visible_when_narrow_and_clears_only_by_key() {
    let mut manager = NotificationManager::new();
    manager.push(Notification::error("fs:save", "Save failed: disk full"));
    manager.push(Notification::progress("tool:1", "Compiling", 40));
    manager.push(Notification::info("tick", "Tick"));

    let current = manager.current().expect("an error is active").clone();
    assert_eq!(current.severity, NotificationSeverity::Error);
    assert_eq!(current.message, "Save failed: disk full");

    let model = StatusBarModel {
        file_name: "notes.md".to_string(),
        is_dirty: true,
        cursor: (1, 1),
        revision: 3,
        git_status: None,
        mcp_health: IntegrationHealth::Healthy,
        active_notification: Some(current),
    };
    let narrow = model.render_line(60);
    assert!(narrow.contains("Save failed"), "error hidden: {narrow:?}");
    assert!(narrow.contains("[+]"), "dirty marker lost: {narrow:?}");

    // Dismissing an unrelated key leaves the error; dismissing its own key clears it.
    assert!(manager.dismiss("tick"));
    assert_eq!(
        manager.current().map(|n| n.severity),
        Some(NotificationSeverity::Error)
    );
    assert!(!manager.dismiss("fs:missing"));
    assert!(manager.dismiss("fs:save"));
    assert_ne!(
        manager.current().map(|n| n.severity),
        Some(NotificationSeverity::Error)
    );
}
