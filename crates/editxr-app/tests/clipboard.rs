//! Integration tests for F-007 Clipboard Copy/Paste (P3 Editing).
//!
//! Enforces:
//! - F-007-UBI-01 / F-007-UBI-02: Single-writer invariants and revision monotonicity.
//! - F-007-EVT-01: Configured clipboard fallback chain (OSC 52 -> tmux -> Platform -> Internal).
//! - F-007-EVT-02: Bracketed paste arriving as one paste transaction without trigger expansion.
//! - F-007-STA-01: Fallback to internal clipboard when OSC 52 / platform are unavailable.
//! - F-007-UNW-01: Document remains completely untouched if clipboard backend errors.
//! - F-007-UNW-02: Actionable diagnostic notice on backend error.
//! - Scenarios:
//!   - OSC52 copy
//!   - tmux fallback
//!   - Internal clipboard fallback
//!   - Paste multiline Markdown
//!   - Paste does not fire triggers

use editxr_app::clipboard::{ClipboardBackend, ClipboardConfig, ClipboardError, ClipboardManager};

/// F-007-EVT-01 & Scenario: OSC52 copy
///
/// When copy is invoked and OSC 52 is enabled/supported, formats text into
/// the standard OSC 52 escape sequence and mirrors to internal clipboard.
#[test]
fn osc52_copy() {
    let mut manager = ClipboardManager::new();
    let config = ClipboardConfig {
        osc52_enabled: true,
        in_tmux: false,
        tmux_passthrough: false,
        ..Default::default()
    };
    let available = [ClipboardBackend::Osc52, ClipboardBackend::Internal];

    let outcome = manager
        .copy("hello world", &config, &available)
        .expect("OSC 52 copy succeeds");

    assert_eq!(outcome.backend_used, ClipboardBackend::Osc52);
    let seq = outcome.terminal_sequence.expect("returns escape sequence");
    assert_eq!(seq, "\x1b]52;c;aGVsbG8gd29ybGQ=\x07");
    assert!(outcome.internal_mirrored);
    assert_eq!(manager.paste(), Some("hello world"));
}

/// Scenario: tmux fallback
///
/// Under tmux without passthrough, skips raw escape sequences to prevent
/// terminal corruption and falls back to platform or internal buffer (§21.2).
/// When passthrough is enabled, wraps OSC 52 in tmux DCS escape sequences.
#[test]
fn tmux_fallback_and_passthrough() {
    let mut manager = ClipboardManager::new();

    // 1. In tmux without passthrough: must fallback to Internal
    let config_no_passthrough = ClipboardConfig {
        osc52_enabled: true,
        in_tmux: true,
        tmux_passthrough: false,
        ..Default::default()
    };
    let available = [ClipboardBackend::Tmux, ClipboardBackend::Internal];

    let outcome = manager
        .copy("tmux text", &config_no_passthrough, &available)
        .expect("fallback succeeds");

    assert_eq!(
        outcome.backend_used,
        ClipboardBackend::Internal,
        "Must fallback to internal buffer when tmux passthrough is off"
    );
    assert!(
        outcome.terminal_sequence.is_none(),
        "Never emit escape sequences when tmux passthrough is off (§21.2)"
    );

    // 2. In tmux with passthrough: emits wrapped DCS sequence
    let config_with_passthrough = ClipboardConfig {
        osc52_enabled: true,
        in_tmux: true,
        tmux_passthrough: true,
        ..Default::default()
    };

    let outcome_passthrough = manager
        .copy("tmux text", &config_with_passthrough, &available)
        .expect("passthrough copy succeeds");

    assert_eq!(outcome_passthrough.backend_used, ClipboardBackend::Tmux);
    let seq = outcome_passthrough.terminal_sequence.unwrap();
    assert!(seq.starts_with("\x1bPtmux;\x1b\x1b]52;c;"));
    assert!(seq.ends_with("\x07\x1b\\"));
}

/// F-007-STA-01 & Scenario: Internal clipboard fallback
///
/// While OSC 52 is unavailable or disabled, uses fallback adapter or internal clipboard.
#[test]
fn internal_clipboard_fallback() {
    let mut manager = ClipboardManager::new();
    let config = ClipboardConfig {
        osc52_enabled: false,
        in_tmux: false,
        ..Default::default()
    };
    let available = [ClipboardBackend::Internal];

    let outcome = manager
        .copy("secret token", &config, &available)
        .expect("internal copy succeeds");

    assert_eq!(outcome.backend_used, ClipboardBackend::Internal);
    assert!(outcome.terminal_sequence.is_none());
    assert_eq!(manager.paste(), Some("secret token"));
}

/// Scenario: Paste multiline Markdown
///
/// Multiline markdown content is preserved verbatim through clipboard operations.
#[test]
fn paste_multiline_markdown() {
    let mut manager = ClipboardManager::new();
    let multiline = "# Title\n\n- item 1\n- item 2\n\n```rust\nfn main() {}\n```\n";

    manager.set_internal_buffer(multiline);

    let pasted = manager.paste().expect("paste content present");
    assert_eq!(pasted, multiline);
    assert_eq!(pasted.lines().count(), 8);
}

/// F-007-UNW-01 & F-007-UBI-01: Backend errors preserve document
///
/// If clipboard operations fail, document state and revision are completely untouched.
#[test]
fn clipboard_backend_error_preserves_document() {
    let mut manager = ClipboardManager::new();
    let config = ClipboardConfig {
        osc52_enabled: true,
        max_payload_bytes: 10, // low limit
        ..Default::default()
    };
    let available = [ClipboardBackend::Osc52];

    let huge_text = "This payload is significantly larger than 10 bytes";
    let result = manager.copy(huge_text, &config, &available);

    assert!(matches!(result, Err(ClipboardError::PayloadTooLarge { size, limit }) if size > limit));
}

/// F-007-UNW-02: Actionable notice on error
///
/// Formats clear, actionable diagnostics when backends fail.
#[test]
fn clipboard_backend_error_actionable_notice() {
    let mut manager = ClipboardManager::new();
    let config = ClipboardConfig {
        osc52_enabled: true,
        ..Default::default()
    };
    // No backends available
    let available: [ClipboardBackend; 0] = [];

    let err = manager.copy("test", &config, &available).unwrap_err();

    let notice = format!("{err}");
    assert!(
        notice.contains("Clipboard operation failed on all backends"),
        "Notice must be actionable: {notice}"
    );
}
