//! `R1088-661-LDEN-01..03` (`r1088-661-lsp-diagnostic-present-end-validation`, issue `#661`):
//! Validate supplied `range.end` coordinates, ordering, line existence, and exact UTF-16 boundaries
//! in `LspClient::handle_publish_diagnostics` while preserving missing-end legacy point diagnostics.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::*;
use crate::testutil::ScratchDir;
use editxr_core::history::HistoryIntent;
use std::cell::RefCell;

const DOC_TEXT: &str = "abcdef\na😀b\n🦀éZ\n";
const DOC_LINES: [&str; 3] = ["abcdef", "a😀b", "🦀éZ"];

fn seeded_ready_app() -> (EditorApp, ScratchDir, PathBuf, String, BufferRevision) {
    let (mut app, dir) = create_test_app(DOC_TEXT);
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.handle_key("!");
    app.handle_key("backspace");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    assert_eq!(app.document_bytes(), DOC_TEXT.as_bytes());
    assert!(!app.editor_state.document.history().applied().is_empty());
    assert!(!app.editor_state.document.history().redoable().is_empty());

    app.cursor_row = 1;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.clipboard
        .set_internal_buffer("seeded-lden-clipboard-文");
    app.notification = Some("keep-lden-notice".to_owned());

    let path = app.session.resolved_path().to_path_buf();
    let uri = file_uri_for(&path);
    let rev = app.editor_state.document.revision();
    app.lsp_client.state = LspSessionState::Ready;
    app.lsp_client.active_uri = Some(uri.clone());
    app.lsp_client.opened_uri = Some(uri.clone());
    app.lsp_client.last_synced_revision = Some(rev);
    (app, dir, path, uri, rev)
}

fn editor_snapshot(app: &EditorApp) -> String {
    format!(
        "{:?}",
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.is_clean(),
            app.editor_state.document.history().clone(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.notification.clone(),
            app.tabs.active,
            app.tabs.parked.len(),
        )
    )
}

fn publish_payload(uri: &str, version: u64, items_json: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":{version},"diagnostics":[{items_json}]}}}}"#
    )
}

fn feed_diagnostics(
    app: &mut EditorApp,
    path: &Path,
    uri: &str,
    rev: BufferRevision,
    items_json: &str,
    observed_rows: &RefCell<Vec<usize>>,
) -> Option<String> {
    let raw = publish_payload(uri, rev.get(), items_json);
    app.lsp_client
        .handle_incoming_json(&raw, Some(path), rev, |row| {
            observed_rows.borrow_mut().push(row);
            DOC_LINES.get(row).map(|s| (*s).to_owned())
        })
}

// traceability: untraced - R1088-661-LDEN-01, R1088-661-LDEN-02 (#661) supplied reversed or malformed diagnostic range.end is dropped while retaining valid siblings in order and preserving editor state; post-v1 slice-local witness outside features.yaml.
// mutant: M-DEN-BYPASS ignore the supplied end in LspClient::handle_publish_diagnostics; M-DEN-ORDER omit the start<=end order check in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_den_01_supplied_reversed_or_malformed_end_is_dropped() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    // 1. Gherkin scenario & M-DEN-ORDER: same-line reversed (0:2..0:1) and cross-line reversed (1:0..0:4)
    // alongside a valid point diagnostic (0:2..0:2).
    let reversed_batch = [
        r#"{"range":{"start":{"line":0,"character":2},"end":{"line":0,"character":1}},"severity":1,"message":"reversed-col"}"#,
        r#"{"range":{"start":{"line":1,"character":0},"end":{"line":0,"character":4}},"severity":1,"message":"reversed-line"}"#,
        r#"{"range":{"start":{"line":0,"character":2},"end":{"line":0,"character":2}},"severity":2,"message":"kept-point"}"#,
    ]
    .join(",");

    let summary = feed_diagnostics(&mut app, &path, &uri, rev, &reversed_batch, &rows);
    assert_eq!(summary.as_deref(), Some("LSP (1 diag): L1: kept-point"));
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[LspDiagnostic {
            line: 0,
            col_utf8: 2,
            col_utf16: 2,
            severity: 2,
            message: "kept-point".to_owned(),
        }]
    );
    assert_eq!(editor_snapshot(&app), before);

    // 2. Malformed supplied end objects: null, string, number, array, missing line/character,
    // negative, fractional, over-u31, wrongly typed coordinates, and duplicate coordinate keys.
    let malformed_batch = [
        r#"{"range":{"start":{"line":0,"character":1},"end":null},"message":"null-end"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":"0:2"},"message":"string-end"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":2},"message":"number-end"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":[0,2]},"message":"array-end"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0}},"message":"missing-end-char"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"character":2}},"message":"missing-end-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":-1,"character":2}},"message":"neg-end-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":-1}},"message":"neg-end-char"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0.5,"character":2}},"message":"frac-end-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2.5}},"message":"frac-end-char"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":2147483648,"character":2}},"message":"over-u31-end-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2147483648}},"message":"over-u31-end-char"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":"0","character":2}},"message":"str-coord-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":null}},"message":"null-coord-char"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"line":0,"character":2}},"message":"dup-end-line"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2},"end":{"line":0,"character":3}},"message":"dup-end-key"}"#,
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":4}},"severity":3,"message":"kept-first"}"#,
        r#"{"range":{"start":{"line":2,"character":0},"end":{"line":2,"character":2}},"severity":4,"message":"kept-second"}"#,
    ]
    .join(",");

    let summary2 = feed_diagnostics(&mut app, &path, &uri, rev, &malformed_batch, &rows);
    assert_eq!(summary2.as_deref(), Some("LSP (2 diag): L1: kept-first"));
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[
            LspDiagnostic {
                line: 0,
                col_utf8: 1,
                col_utf16: 1,
                severity: 3,
                message: "kept-first".to_owned(),
            },
            LspDiagnostic {
                line: 2,
                col_utf8: 0,
                col_utf16: 0,
                severity: 4,
                message: "kept-second".to_owned(),
            },
        ]
    );
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1088-661-LDEN-01, R1088-661-LDEN-02 (#661) supplied range.end validates against the end line's own existence and exact UTF-16 character boundaries without clamping surrogate interiors or past-EOL offsets; post-v1 slice-local witness outside features.yaml.
// mutant: M-DEN-CLAMP use clamping conversion checked_utf16_to_utf8_or_clamp for end offsets in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_den_02_end_utf16_boundary_and_line_identity() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    // Line 0 is "abcdef" (6 UTF-16 code units; cols 0..=6 are valid boundaries).
    // Line 1 is "a😀b" (4 UTF-16 code units; '😀' spans UTF-16 1..3 so col 2 is surrogate interior, col 4 is EOL, col 5 is past EOL).
    // Line 2 is "🦀éZ" (4 UTF-16 code units; '🦀' spans UTF-16 0..2 so col 1 is surrogate interior, col 4 is EOL).
    let boundary_batch = [
        // Surrogate interior on same line 1 ('😀' interior at UTF-16 col 2).
        r#"{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":2}},"message":"same-line-surrogate-end"}"#,
        // Multiline end on line 1 at UTF-16 col 2: col 2 is valid on start line 0 ("abcdef"),
        // so validating end against start's line would falsely accept it; on end line 1 ("a😀b") col 2 is inside '😀'.
        r#"{"range":{"start":{"line":0,"character":1},"end":{"line":1,"character":2}},"message":"multiline-end-line-surrogate"}"#,
        // Surrogate interior on line 2 ('🦀' interior at UTF-16 col 1).
        r#"{"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":1}},"message":"line2-surrogate-end"}"#,
        // Past-EOL on same line 1 (UTF-16 col 5 > 4).
        r#"{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":5}},"message":"same-line-past-eol"}"#,
        // Multiline past-EOL on line 1 at UTF-16 col 5 (valid on start line 0 "abcdef", out of bounds on end line 1 "a😀b").
        r#"{"range":{"start":{"line":0,"character":0},"end":{"line":1,"character":5}},"message":"multiline-end-line-past-eol"}"#,
        // Non-existent end lines (3 and 99).
        r#"{"range":{"start":{"line":0,"character":0},"end":{"line":3,"character":0}},"message":"out-of-doc-end-line-3"}"#,
        r#"{"range":{"start":{"line":0,"character":0},"end":{"line":99,"character":0}},"message":"out-of-doc-end-line-99"}"#,
        // Valid sibling spanning '😀' on line 1 (UTF-16 1..3 -> UTF-8 byte 1).
        r#"{"range":{"start":{"line":1,"character":1},"end":{"line":1,"character":3}},"severity":2,"message":"valid-emoji-span"}"#,
        // Valid multiline sibling from line 1 col 3 ('b') to line 2 col 4 (exact EOL of "🦀éZ").
        r#"{"range":{"start":{"line":1,"character":3},"end":{"line":2,"character":4}},"severity":1,"message":"valid-multiline"}"#,
    ]
    .join(",");

    let summary = feed_diagnostics(&mut app, &path, &uri, rev, &boundary_batch, &rows);
    assert_eq!(
        summary.as_deref(),
        Some("LSP (2 diag): L2: valid-emoji-span")
    );
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[
            LspDiagnostic {
                line: 1,
                col_utf8: 1,
                col_utf16: 1,
                severity: 2,
                message: "valid-emoji-span".to_owned(),
            },
            LspDiagnostic {
                line: 1,
                col_utf8: 5,
                col_utf16: 3,
                severity: 1,
                message: "valid-multiline".to_owned(),
            },
        ]
    );
    let looked_up = rows.borrow().clone();
    assert!(
        looked_up.contains(&2) && looked_up.contains(&3) && looked_up.contains(&99),
        "handle_publish_diagnostics must look up end.line in line_lookup; observed={looked_up:?}"
    );
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1088-661-LDEN-03 (#661) missing-end legacy point diagnostics, zero-length start==end points, exact EOL ends, valid multiline ranges, severity defaults, and stale/version/foreign-URI refusals remain unchanged; post-v1 slice-local witness outside features.yaml.
// mutant: M-DEN-REQ-END require range.end to be present in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_den_03_missing_end_and_exact_boundary_controls() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    let controls_batch = [
        // Missing end legacy point diagnostic on line 1 after '😀' (UTF-16 col 3 -> UTF-8 byte 5), default severity 1.
        r#"{"range":{"start":{"line":1,"character":3}},"message":"legacy-no-end"}"#,
        // Zero-length point diagnostic at exact EOL of line 1 (UTF-16 col 4 -> UTF-8 byte 6).
        r#"{"range":{"start":{"line":1,"character":4},"end":{"line":1,"character":4}},"severity":2,"message":"zero-len-eol"}"#,
        // Exact EOL end on line 2 ("🦀éZ", UTF-16 col 0..4).
        r#"{"range":{"start":{"line":2,"character":2},"end":{"line":2,"character":4}},"severity":3,"message":"exact-line2-eol"}"#,
        // Valid multiline range across all 3 lines (0:0..2:4).
        r#"{"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":4}},"severity":4,"message":"full-doc-multiline"}"#,
    ]
    .join(",");

    let summary = feed_diagnostics(&mut app, &path, &uri, rev, &controls_batch, &rows);
    assert_eq!(summary.as_deref(), Some("LSP (4 diag): L2: legacy-no-end"));
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[
            LspDiagnostic {
                line: 1,
                col_utf8: 5,
                col_utf16: 3,
                severity: 1,
                message: "legacy-no-end".to_owned(),
            },
            LspDiagnostic {
                line: 1,
                col_utf8: 6,
                col_utf16: 4,
                severity: 2,
                message: "zero-len-eol".to_owned(),
            },
            LspDiagnostic {
                line: 2,
                col_utf8: 4,
                col_utf16: 2,
                severity: 3,
                message: "exact-line2-eol".to_owned(),
            },
            LspDiagnostic {
                line: 0,
                col_utf8: 0,
                col_utf16: 0,
                severity: 4,
                message: "full-doc-multiline".to_owned(),
            },
        ]
    );

    // Foreign URI and stale version are still refused without overwriting retained diagnostics.
    let kept_before = app.lsp_client.diagnostics(rev).to_vec();
    let foreign = publish_payload("file:///foreign.md", rev.get(), "");
    assert_eq!(
        app.lsp_client
            .handle_incoming_json(&foreign, Some(&path), rev, |_| None),
        None
    );
    let stale = publish_payload(&uri, rev.get() + 7, "");
    assert_eq!(
        app.lsp_client
            .handle_incoming_json(&stale, Some(&path), rev, |_| None),
        None
    );
    assert_eq!(app.lsp_client.diagnostics(rev), kept_before.as_slice());
    assert_eq!(editor_snapshot(&app), before);
}
