//! `R1089-661-LDCP-01..03` (`r1089-661-lsp-diagnostic-cap-counts-retained-entries`, issue `#661`):
//! Count retained valid diagnostics rather than raw prefix entries against `MAX_LSP_DIAGNOSTICS` (`64`)
//! in `LspClient::handle_publish_diagnostics`, and stop examining trailing entries immediately once
//! `64` valid diagnostics have been retained.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::*;
use crate::testutil::ScratchDir;
use editxr_core::history::HistoryIntent;
use std::cell::{Cell, RefCell};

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
        .set_internal_buffer("seeded-ldcp-clipboard-文");
    app.notification = Some("keep-ldcp-notice".to_owned());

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
    let raw = format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":{version},"diagnostics":[{items_json}]}}}}"#
    );
    assert!(
        raw.len() <= MAX_LSP_FRAME_BYTES,
        "test payload ({}) must stay within MAX_LSP_FRAME_BYTES ({MAX_LSP_FRAME_BYTES})",
        raw.len()
    );
    raw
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

fn diag_entry(line: usize, character: usize, severity: u8, message: &str) -> String {
    format!(
        r#"{{"range":{{"start":{{"line":{line},"character":{character}}}}},"severity":{severity},"message":"{message}"}}"#
    )
}

// traceability: untraced - R1089-661-LDCP-01, R1089-661-LDCP-03 (#661) malformed start-position prefixes do not consume the 64-entry diagnostic retention cap or starve valid tail diagnostics, while empty, all-invalid, stale, and foreign batches preserve existing replacement and identity guarantees without mutating document state; post-v1 slice-local witness outside features.yaml.
// mutant: M-DCP-RAW restore items.iter().take(MAX_LSP_DIAGNOSTICS) on the raw diagnostic array in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_dcp_01_invalid_prefix_does_not_starve_valid_tail() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    // 1. Gherkin Scenario 1: 64 out-of-document start-line diagnostic entries followed by 1 valid in-document entry.
    let mut batch_64_invalid_plus_1_valid: Vec<String> = (0..MAX_LSP_DIAGNOSTICS)
        .map(|i| diag_entry(100 + i, 0, 1, &format!("invalid-prefix-{i:02}")))
        .collect();
    batch_64_invalid_plus_1_valid.push(diag_entry(1, 3, 2, "valid-tail-after-64-invalid"));
    let joined = batch_64_invalid_plus_1_valid.join(",");

    let summary = feed_diagnostics(&mut app, &path, &uri, rev, &joined, &rows);
    assert_eq!(
        summary.as_deref(),
        Some("LSP (1 diag): L2: valid-tail-after-64-invalid")
    );
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[LspDiagnostic {
            line: 1,
            col_utf8: 5,
            col_utf16: 3,
            severity: 2,
            message: "valid-tail-after-64-invalid".to_owned(),
        }]
    );
    assert_eq!(editor_snapshot(&app), before);

    // 2. Mixed invalid start-position kinds (out-of-document lines, past-EOL UTF-16 cols,
    // surrogate interiors on line 1 '😀' col 2 and line 2 '🦀' col 1, negative/non-integer/missing start)
    // totaling 70 invalid entries interleaved with 3 valid entries in server order.
    let mut mixed_items = Vec::new();
    for i in 0..25 {
        mixed_items.push(diag_entry(200 + i, 0, 1, &format!("bad-line-{i}")));
    }
    mixed_items.push(diag_entry(0, 4, 3, "mixed-valid-0"));
    for i in 0..25 {
        mixed_items.push(diag_entry(0, 99 + i, 1, &format!("bad-col-{i}")));
    }
    // Surrogate interiors and malformed start coordinates.
    mixed_items.push(diag_entry(1, 2, 1, "bad-surrogate-line1"));
    mixed_items.push(diag_entry(2, 1, 1, "bad-surrogate-line2"));
    mixed_items
        .push(r#"{"range":{"start":{"line":-1,"character":0}},"message":"neg-line"}"#.to_owned());
    mixed_items
        .push(r#"{"range":{"start":{"line":0,"character":"bad"}},"message":"str-col"}"#.to_owned());
    mixed_items.push(r#"{"range":{},"message":"missing-start"}"#.to_owned());
    mixed_items.push(diag_entry(1, 3, 1, "mixed-valid-1"));
    for i in 0..15 {
        mixed_items.push(diag_entry(300 + i, 0, 1, &format!("bad-tail-line-{i}")));
    }
    mixed_items.push(diag_entry(2, 2, 4, "mixed-valid-2"));

    rows.borrow_mut().clear();
    let summary_mixed = feed_diagnostics(&mut app, &path, &uri, rev, &mixed_items.join(","), &rows);
    assert_eq!(
        summary_mixed.as_deref(),
        Some("LSP (3 diag): L1: mixed-valid-0")
    );
    let retained_messages: Vec<&str> = app
        .lsp_client
        .diagnostics(rev)
        .iter()
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        retained_messages,
        vec!["mixed-valid-0", "mixed-valid-1", "mixed-valid-2"]
    );
    assert_eq!(editor_snapshot(&app), before);

    // 3. R1089-661-LDCP-03 controls: foreign URI and stale version are refused without replacing retained diagnostics.
    let kept = app.lsp_client.diagnostics(rev).to_vec();
    let foreign = publish_payload(
        "file:///other.rs",
        rev.get(),
        &diag_entry(0, 0, 1, "foreign"),
    );
    assert_eq!(
        app.lsp_client
            .handle_incoming_json(&foreign, Some(&path), rev, |_| Some("abcdef".to_owned())),
        None
    );
    let stale = publish_payload(&uri, rev.get() + 9, &diag_entry(0, 0, 1, "stale"));
    assert_eq!(
        app.lsp_client
            .handle_incoming_json(&stale, Some(&path), rev, |_| Some("abcdef".to_owned())),
        None
    );
    assert_eq!(app.lsp_client.diagnostics(rev), kept.as_slice());

    // 4. All-invalid batch (70 invalid entries) replaces prior diagnostics with 0 diagnostics.
    let all_invalid: Vec<String> = (0..70)
        .map(|i| diag_entry(400 + i, 0, 1, &format!("only-invalid-{i}")))
        .collect();
    let summary_all_invalid =
        feed_diagnostics(&mut app, &path, &uri, rev, &all_invalid.join(","), &rows);
    assert_eq!(summary_all_invalid.as_deref(), Some("LSP: 0 diagnostics"));
    assert!(app.lsp_client.diagnostics(rev).is_empty());

    // 5. Empty batch produces "LSP: 0 diagnostics" and preserves editor state.
    let summary_empty = feed_diagnostics(&mut app, &path, &uri, rev, "", &rows);
    assert_eq!(summary_empty.as_deref(), Some("LSP: 0 diagnostics"));
    assert!(app.lsp_client.diagnostics(rev).is_empty());
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089-661-LDCP-01, R1089-661-LDCP-02, R1089-661-LDCP-03 (#661) batches with invalid prefixes followed by 63, 64, or 65 valid diagnostics retain at most MAX_LSP_DIAGNOSTICS (64) valid diagnostics in exact server order; post-v1 slice-local witness outside features.yaml.
// mutant: M-DCP-OVER allow MAX_LSP_DIAGNOSTICS + 1 (65) retained diagnostics in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_dcp_02_first64_valid_entries_in_server_order() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    for (valid_count, expected_retained, tag) in [
        (63_usize, 63_usize, "v63"),
        (64, 64, "v64"),
        (65, 64, "v65"),
    ] {
        let mut items: Vec<String> = (0..MAX_LSP_DIAGNOSTICS)
            .map(|i| diag_entry(500 + i, 0, 1, &format!("{tag}-bad-prefix-{i:02}")))
            .collect();
        for i in 0..valid_count {
            let line = i % 3;
            let character = match line {
                0 => i % 7, // "abcdef" has UTF-16 len 6 -> cols 0..=6 valid
                1 => {
                    if i % 2 == 0 {
                        0
                    } else {
                        3
                    }
                } // "a😀b": cols 0 and 3 are valid boundaries
                _ => {
                    if i % 2 == 0 {
                        2
                    } else {
                        4
                    }
                } // "🦀éZ": cols 2 and 4 are valid boundaries
            };
            let sev = u8::try_from((i % 4) + 1).unwrap_or(1);
            items.push(diag_entry(
                line,
                character,
                sev,
                &format!("{tag}-valid-{i:02}"),
            ));
        }

        rows.borrow_mut().clear();
        let summary = feed_diagnostics(&mut app, &path, &uri, rev, &items.join(","), &rows);
        assert_eq!(
            summary.as_deref(),
            Some(format!("LSP ({expected_retained} diag): L1: {tag}-valid-00").as_str())
        );

        let retained = app.lsp_client.diagnostics(rev);
        assert_eq!(retained.len(), expected_retained, "failed count for {tag}");
        let expected_names: Vec<String> = (0..expected_retained)
            .map(|i| format!("{tag}-valid-{i:02}"))
            .collect();
        let actual_names: Vec<String> = retained.iter().map(|d| d.message.clone()).collect();
        assert_eq!(
            actual_names, expected_names,
            "server order mismatch for {tag}"
        );
    }

    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089-661-LDCP-02 (#661) once 64 valid diagnostics are retained, handle_publish_diagnostics stops examining remaining array elements and does not invoke line_lookup for later entries; post-v1 slice-local witness outside features.yaml.
// mutant: M-DCP-SCAN continue validating trailing entries after 64 valid diagnostics have been retained in LspClient::handle_publish_diagnostics.
#[test]
fn lsp_dcp_03_scan_stops_at_retained_cap() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let rows = RefCell::new(Vec::new());

    // 1. Gherkin Scenario 2: 64 valid diagnostics (on lines 0 and 1 only) followed by an in-document
    // diagnostic on line 2 and an out-of-document diagnostic on line 999.
    let mut pure_valid_plus_tail: Vec<String> = (0..MAX_LSP_DIAGNOSTICS)
        .map(|i| {
            let line = i % 2; // only lines 0 and 1
            diag_entry(line, 0, 1, &format!("pure-cap-{i:02}"))
        })
        .collect();
    pure_valid_plus_tail.push(diag_entry(2, 0, 1, "tail-65-on-line-2"));
    pure_valid_plus_tail.push(diag_entry(999, 0, 1, "tail-66-on-line-999"));

    let summary1 = feed_diagnostics(
        &mut app,
        &path,
        &uri,
        rev,
        &pure_valid_plus_tail.join(","),
        &rows,
    );
    assert_eq!(summary1.as_deref(), Some("LSP (64 diag): L1: pure-cap-00"));
    assert_eq!(app.lsp_client.diagnostics(rev).len(), MAX_LSP_DIAGNOSTICS);
    assert_eq!(
        rows.borrow().len(),
        MAX_LSP_DIAGNOSTICS,
        "line_lookup must be called exactly 64 times when the first 64 entries are valid; observed={:?}",
        rows.borrow()
    );
    assert!(
        !rows.borrow().contains(&2) && !rows.borrow().contains(&999),
        "line_lookup must not be invoked for entries after the 64th retained diagnostic; observed={:?}",
        rows.borrow()
    );

    // 2. Prefix of 20 invalid start-line entries (lines 100..120) + 64 valid entries (lines 0 and 1)
    // + trailing in-document entry on line 2 and out-of-document entry on line 888.
    let mut mixed_plus_tail: Vec<String> = (0..20)
        .map(|i| diag_entry(100 + i, 0, 1, &format!("prefix-invalid-{i:02}")))
        .collect();
    for i in 0..MAX_LSP_DIAGNOSTICS {
        mixed_plus_tail.push(diag_entry(i % 2, 0, 2, &format!("mixed-cap-{i:02}")));
    }
    mixed_plus_tail.push(diag_entry(2, 0, 1, "unexamined-in-doc-line-2"));
    mixed_plus_tail.push(diag_entry(888, 0, 1, "unexamined-out-of-doc-line-888"));

    rows.borrow_mut().clear();
    let summary2 = feed_diagnostics(
        &mut app,
        &path,
        &uri,
        rev,
        &mixed_plus_tail.join(","),
        &rows,
    );
    assert_eq!(summary2.as_deref(), Some("LSP (64 diag): L1: mixed-cap-00"));
    let retained = app.lsp_client.diagnostics(rev);
    assert_eq!(retained.len(), MAX_LSP_DIAGNOSTICS);
    assert_eq!(
        retained.first().map(|d| d.message.as_str()),
        Some("mixed-cap-00")
    );
    assert_eq!(
        retained.last().map(|d| d.message.as_str()),
        Some("mixed-cap-63")
    );
    assert_eq!(
        rows.borrow().len(),
        20 + MAX_LSP_DIAGNOSTICS,
        "line_lookup must stop immediately after the 20 invalid + 64 valid entries"
    );
    assert!(
        !rows.borrow().contains(&2) && !rows.borrow().contains(&888),
        "line_lookup must not be called for trailing entries after 64 retained diagnostics"
    );
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089B-01, R1089B-02 (#661) a hostile 256 KiB publishDiagnostics frame of out-of-range diagnostics over a 2 MiB line bounds line scans by cap plus distinct lines and preserves r1089's retained set; post-v1 slice-local witness outside features.yaml.
// mutant: M-R1089B-UNCACHED remove frame-local PublishLineCache in LspClient::handle_publish_diagnostics so every dropped diagnostic re-queries line_lookup and re-scans the 2 MiB line.
#[test]
fn r1089b_01_hostile_256kib_frame_over_2mib_line_bounds_scans_and_keeps_retained_set() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let long_line = "x".repeat(2 * 1024 * 1024);

    // Build a hostile frame near MAX_LSP_FRAME_BYTES (256 KiB) packed with out-of-range
    // diagnostics on line 0 plus one valid tail diagnostic on line 0.
    let valid_tail = diag_entry(0, 7, 2, "tail-ok");
    let bad_entry = diag_entry(0, 9_999_999, 1, "oob");
    let overhead = publish_payload(&uri, rev.get(), &valid_tail).len() + 2;
    let max_bad = (MAX_LSP_FRAME_BYTES - overhead) / (bad_entry.len() + 1);
    assert!(
        max_bad >= 2_500,
        "expected thousands of out-of-range entries in a 256 KiB frame, got {max_bad}"
    );
    let mut items = Vec::with_capacity(max_bad + 1);
    for _ in 0..max_bad {
        items.push(bad_entry.clone());
    }
    items.push(valid_tail);
    let payload = publish_payload(&uri, rev.get(), &items.join(","));
    assert!(
        payload.len() > 250 * 1024 && payload.len() <= MAX_LSP_FRAME_BYTES,
        "hostile frame should be ~256 KiB, got {} bytes",
        payload.len()
    );

    let lookups = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary = app
        .lsp_client
        .handle_incoming_json(&payload, Some(&path), rev, |row| {
            lookups.set(lookups.get() + 1);
            (row == 0).then(|| long_line.clone())
        });
    assert_eq!(summary.as_deref(), Some("LSP (1 diag): L1: tail-ok"));
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[LspDiagnostic {
            line: 0,
            col_utf8: 7,
            col_utf16: 7,
            severity: 2,
            message: "tail-ok".to_owned(),
        }]
    );
    let max_allowed = MAX_LSP_DIAGNOSTICS + 1; // 1 distinct line
    assert!(
        lookups.get() <= max_allowed,
        "R1089B-01 violated: {} line_lookup calls for {max_bad} dropped diagnostics on 1 line (bound <= {max_allowed})",
        lookups.get()
    );
    assert_eq!(
        lookups.get(),
        1,
        "a single distinct ASCII line should be looked up once per frame"
    );
    assert_eq!(
        publish_line_scans(),
        1,
        "a single distinct ASCII line should be scanned once per frame"
    );
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089B-01, R1089B-02 (#661) dropped surrogate-interior, past-EOL, and invalid-end diagnostics on non-ASCII / astral lines (both sparse and bitset thresholds) stay bounded while preserving exact UTF-8 byte offsets and per-frame freshness across revisions; post-v1 slice-local witness outside features.yaml.
// mutant: M-R1089B-SURROGATE skip surrogate-interior caching or drop exact UTF-16 boundary rejection on non-ASCII lines in PublishLineCache.
#[test]
fn r1089b_02_unicode_surrogate_and_end_range_drops_stay_bounded_and_exact() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);

    // Line 0: sparse astral + BMP (1 emoji + BMP 'é' + ASCII)
    // "a😀ébc" -> UTF-16 units: a(0), 😀(1..3; interior=2), é(3), b(4), c(5); utf16_len=6, bytes: a(0), 😀(1..5), é(5..7), b(7), c(8), len=9
    let sparse_line = format!("a😀ébc{}", "z".repeat(4_096));
    // Line 1: dense astral (> 4096 emojis, exercises bitset surrogate index)
    // 4100 emojis -> utf16_len = 8200, odd offsets 1, 3, 5, ... are surrogate interiors; even offsets 2*k map to byte 4*k.
    let dense_line = "😀".repeat(4_100);

    let mut items = Vec::new();
    // 400 surrogate-interior drops on line 0 (col 2) and line 1 (odd cols)
    for i in 0..200 {
        items.push(diag_entry(0, 2, 1, "bad-sparse-surrogate"));
        items.push(diag_entry(1, 2 * i + 1, 1, "bad-dense-surrogate"));
    }
    // 200 past-EOL drops on line 0 and line 1
    for _ in 0..100 {
        items.push(diag_entry(0, 99_999, 1, "bad-sparse-eol"));
        items.push(diag_entry(1, 99_999, 1, "bad-dense-eol"));
    }
    // 200 valid-start + invalid-end drops on line 0 and line 1
    for _ in 0..100 {
        items.push(
            r#"{"range":{"start":{"line":0,"character":3},"end":{"line":0,"character":99999}},"severity":1,"message":"bad-end-oob"}"#
                .to_owned(),
        );
        items.push(
            r#"{"range":{"start":{"line":1,"character":2},"end":{"line":1,"character":3}},"severity":1,"message":"bad-end-surrogate"}"#
                .to_owned(),
        );
    }
    // Valid diagnostics on line 0 (start=3 -> byte 5 'é'; start=0 -> byte 0; start=eol) and line 1 (start=20 -> byte 40)
    items.push(diag_entry(0, 3, 2, "valid-sparse-mid"));
    items.push(diag_entry(0, 0, 3, "valid-sparse-start"));
    items.push(diag_entry(0, 6 + 4_096, 4, "valid-sparse-eol"));
    items.push(diag_entry(1, 20, 1, "valid-dense-mid"));

    let payload = publish_payload(&uri, rev.get(), &items.join(","));
    let lookups = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary = app
        .lsp_client
        .handle_incoming_json(&payload, Some(&path), rev, |row| {
            lookups.set(lookups.get() + 1);
            match row {
                0 => Some(sparse_line.clone()),
                1 => Some(dense_line.clone()),
                _ => None,
            }
        });
    assert_eq!(
        summary.as_deref(),
        Some("LSP (4 diag): L1: valid-sparse-mid")
    );
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[
            LspDiagnostic {
                line: 0,
                col_utf8: 5,
                col_utf16: 3,
                severity: 2,
                message: "valid-sparse-mid".to_owned(),
            },
            LspDiagnostic {
                line: 0,
                col_utf8: 0,
                col_utf16: 0,
                severity: 3,
                message: "valid-sparse-start".to_owned(),
            },
            LspDiagnostic {
                line: 0,
                col_utf8: sparse_line.len(),
                col_utf16: 6 + 4_096,
                severity: 4,
                message: "valid-sparse-eol".to_owned(),
            },
            LspDiagnostic {
                line: 1,
                col_utf8: 40,
                col_utf16: 20,
                severity: 1,
                message: "valid-dense-mid".to_owned(),
            },
        ]
    );
    // 2 distinct lines + at most 4 retained diagnostics (in fact 2 + 2 interior unicode = 4)
    assert!(
        lookups.get() <= MAX_LSP_DIAGNOSTICS + 2,
        "R1089B-01 violated on Unicode lines: {} lookups for 800 dropped + 4 retained on 2 distinct lines",
        lookups.get()
    );
    assert_eq!(
        publish_line_scans(),
        4,
        "expected 2 initial distinct-line scans + 2 retained interior Unicode byte-offset scans"
    );

    // Per-frame freshness: a subsequent frame with shorter line 0 must NOT reuse stale cached length.
    let next_rev = BufferRevision::from_u64(rev.get() + 1);
    app.lsp_client.last_synced_revision = Some(next_rev);
    let fresh_payload = publish_payload(&uri, next_rev.get(), &diag_entry(0, 100, 1, "now-oob"));
    let summary2 =
        app.lsp_client
            .handle_incoming_json(&fresh_payload, Some(&path), next_rev, |row| {
                (row == 0).then(|| "short".to_owned())
            });
    assert_eq!(summary2.as_deref(), Some("LSP: 0 diagnostics"));
    assert!(app.lsp_client.diagnostics(next_rev).is_empty());
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089B-01, R1089B-02 (#661) repeated missing-line drops, sparse/bitset surrogate boundary (4096 vs 4097 astral chars), and cap boundaries (0, 1, 63, 64, 65) keep line lookups bounded by cap plus distinct lines while preserving r1089 retained counts; post-v1 slice-local witness outside features.yaml.
// mutant: M-R1089B-MISSING do not cache Missing lines in PublishLineCache so repeated out-of-document line drops keep calling line_lookup.
#[test]
fn r1089b_03_missing_lines_and_distinct_line_boundaries_stay_bounded() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);

    // 500 repeated drops on the same 3 missing lines (rows 500, 501, 502) + 65 valid entries on 4 distinct lines (rows 0..4)
    let mut items = Vec::new();
    for i in 0..500 {
        items.push(diag_entry(500 + (i % 3), 0, 1, "missing-row"));
    }
    for i in 0..=MAX_LSP_DIAGNOSTICS {
        items.push(diag_entry(i % 4, 0, 1, &format!("ok-{i:02}")));
    }
    // Trailing entry on unseen row 999 must never be looked up after cap is reached.
    items.push(diag_entry(999, 0, 1, "unexamined-after-cap"));

    let payload = publish_payload(&uri, rev.get(), &items.join(","));
    let seen_rows = RefCell::new(Vec::new());
    let summary = app
        .lsp_client
        .handle_incoming_json(&payload, Some(&path), rev, |row| {
            seen_rows.borrow_mut().push(row);
            (row < 4).then(|| "abcdef".to_owned())
        });
    assert_eq!(summary.as_deref(), Some("LSP (64 diag): L1: ok-00"));
    assert_eq!(app.lsp_client.diagnostics(rev).len(), MAX_LSP_DIAGNOSTICS);
    assert!(
        !seen_rows.borrow().contains(&999),
        "trailing row after cap must not be queried"
    );
    // 3 distinct missing lines (cached after 1 lookup each) + 64 retained entries = 67 (never 564)
    assert_eq!(
        seen_rows.borrow().len(),
        3 + MAX_LSP_DIAGNOSTICS,
        "expected 3 missing-line lookups + {} retained lookups (bound <= 2*cap + 7), got {}",
        MAX_LSP_DIAGNOSTICS,
        seen_rows.borrow().len()
    );

    // Exact sparse/bitset boundary: 4096 astral chars (sparse) and 4097 astral chars (bitset)
    let line_4096 = "😀".repeat(4_096);
    let line_4097 = "😀".repeat(4_097);
    let boundary_items = [
        diag_entry(0, 8_191, 1, "sparse-interior-last"), // odd -> surrogate interior -> drop
        diag_entry(0, 8_193, 1, "sparse-past-eol"),      // > 8192 -> drop
        diag_entry(0, 8_192, 2, "sparse-exact-eol"),     // == 8192 -> retain (byte 16384)
        diag_entry(1, 8_193, 1, "bitset-interior-last"), // odd -> surrogate interior -> drop
        diag_entry(1, 8_195, 1, "bitset-past-eol"),      // > 8194 -> drop
        diag_entry(1, 8_194, 3, "bitset-exact-eol"),     // == 8194 -> retain (byte 16388)
        diag_entry(1, 8_192, 4, "bitset-last-char"),     // even -> retain (byte 16384)
    ];
    let b_payload = publish_payload(&uri, rev.get(), &boundary_items.join(","));
    let b_lookups = Cell::new(0_usize);
    let _ = app
        .lsp_client
        .handle_incoming_json(&b_payload, Some(&path), rev, |row| {
            b_lookups.set(b_lookups.get() + 1);
            match row {
                0 => Some(line_4096.clone()),
                1 => Some(line_4097.clone()),
                _ => None,
            }
        });
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[
            LspDiagnostic {
                line: 0,
                col_utf8: 4_096 * 4,
                col_utf16: 8_192,
                severity: 2,
                message: "sparse-exact-eol".to_owned(),
            },
            LspDiagnostic {
                line: 1,
                col_utf8: 4_097 * 4,
                col_utf16: 8_194,
                severity: 3,
                message: "bitset-exact-eol".to_owned(),
            },
            LspDiagnostic {
                line: 1,
                col_utf8: 4_096 * 4,
                col_utf16: 8_192,
                severity: 4,
                message: "bitset-last-char".to_owned(),
            },
        ]
    );
    assert!(
        b_lookups.get() <= MAX_LSP_DIAGNOSTICS + 2,
        "boundary lookups {} exceeded bound",
        b_lookups.get()
    );
    assert_eq!(editor_snapshot(&app), before);
}

// traceability: untraced - R1089B-01, R1089B-02 (#661) cold-cache valid-start + invalid-end drops (malformed, reversed, same-line surrogate/EOL, and cross-line) scan each distinct line at most once across 200 distinct lines and across a single 2 MiB Unicode line; post-v1 slice-local witness outside features.yaml.
// mutant: M-R1089B-COLD-END re-scan start line from byte 0 (recording a second scan) in StartLineScan::check_same_line_end or finish_cache on cold-cache valid-start + invalid-end drop.
#[test]
fn r1089b_04_cold_cache_valid_start_invalid_end_scans_each_distinct_line_once() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);

    // 1. 200 distinct cold lines (100 Unicode same-line invalid end + 50 ASCII null end + 50 Unicode reversed end), 0 retained
    let distinct = 200_usize;
    let mut items = Vec::with_capacity(distinct);
    for i in 0..100 {
        items.push(format!(
            r#"{{"range":{{"start":{{"line":{i},"character":1}},"end":{{"line":{i},"character":2}}}},"severity":1,"message":"u-end"}}"#
        ));
    }
    for i in 100..150 {
        items.push(format!(
            r#"{{"range":{{"start":{{"line":{i},"character":0}},"end":null}},"severity":1,"message":"null-end"}}"#
        ));
    }
    for i in 150..200 {
        items.push(format!(
            r#"{{"range":{{"start":{{"line":{i},"character":3}},"end":{{"line":{i},"character":1}}}},"severity":1,"message":"rev-end"}}"#
        ));
    }
    let payload = publish_payload(&uri, rev.get(), &items.join(","));
    let lookups = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary = app
        .lsp_client
        .handle_incoming_json(&payload, Some(&path), rev, |row| {
            lookups.set(lookups.get() + 1);
            if row < 100 || (150..200).contains(&row) {
                Some("a😀bc".to_owned())
            } else if row < 150 {
                Some("abcdef".to_owned())
            } else {
                None
            }
        });
    assert_eq!(summary.as_deref(), Some("LSP: 0 diagnostics"));
    assert!(app.lsp_client.diagnostics(rev).is_empty());
    assert_eq!(lookups.get(), distinct);
    assert_eq!(
        publish_line_scans(),
        distinct,
        "R1089B-01 violated on cold valid-start + invalid-end: {} scans for {distinct} distinct lines (expected {distinct})",
        publish_line_scans()
    );

    // 2. Single cold 2 MiB Unicode line with 1,500 valid-start + invalid-end drops (0 retained)
    let long_emoji_line = "😀".repeat(524_288); // 2 MiB, utf16_len = 1_048_576, 1_048_575 is trailing surrogate
    let bad_item = r#"{"range":{"start":{"line":0,"character":1048574},"end":{"line":0,"character":1048575}},"severity":1,"message":"e"}"#;
    let repeated: Vec<&str> = vec![bad_item; 1_500];
    let payload_long = publish_payload(&uri, rev.get(), &repeated.join(","));
    let lookups_long = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary_long =
        app.lsp_client
            .handle_incoming_json(&payload_long, Some(&path), rev, |row| {
                lookups_long.set(lookups_long.get() + 1);
                (row == 0).then(|| long_emoji_line.clone())
            });
    assert_eq!(summary_long.as_deref(), Some("LSP: 0 diagnostics"));
    assert_eq!(lookups_long.get(), 1);
    assert_eq!(
        publish_line_scans(),
        1,
        "R1089B-01 violated on single cold 2 MiB Unicode line: {} scans (expected 1)",
        publish_line_scans()
    );

    // 3. Cross-line valid start (row 0) + invalid end (row 1) scans each distinct cold line once (2 total),
    // and repeated drops on the same pair cost 0 extra scans; also verify a retained same-line Unicode range scans once.
    let cross_bad = r#"{"range":{"start":{"line":0,"character":1},"end":{"line":1,"character":2}},"severity":1,"message":"x"}"#;
    let cross_items = [cross_bad; 20];
    let payload_cross = publish_payload(&uri, rev.get(), &cross_items.join(","));
    let lookups_cross = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary_cross =
        app.lsp_client
            .handle_incoming_json(&payload_cross, Some(&path), rev, |row| {
                lookups_cross.set(lookups_cross.get() + 1);
                (row <= 1).then(|| "a😀bc".to_owned())
            });
    assert_eq!(summary_cross.as_deref(), Some("LSP: 0 diagnostics"));
    assert_eq!(lookups_cross.get(), 2);
    assert_eq!(
        publish_line_scans(),
        2,
        "cross-line cold valid-start + invalid-end must scan each of the 2 distinct lines once, got {}",
        publish_line_scans()
    );

    // Retained same-line Unicode range scans once in a single pass
    let valid_same_line = r#"{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":4}},"severity":2,"message":"ok-span"}"#;
    let payload_ok = publish_payload(&uri, rev.get(), valid_same_line);
    let lookups_ok = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary_ok = app
        .lsp_client
        .handle_incoming_json(&payload_ok, Some(&path), rev, |row| {
            lookups_ok.set(lookups_ok.get() + 1);
            (row == 0).then(|| "a😀bc".to_owned())
        });
    assert_eq!(summary_ok.as_deref(), Some("LSP (1 diag): L1: ok-span"));
    assert_eq!(lookups_ok.get(), 1);
    assert_eq!(
        publish_line_scans(),
        1,
        "retained same-line Unicode range should scan line 0 once"
    );
    assert_eq!(editor_snapshot(&app), before);
}

struct ColdDropTarget<'a> {
    path: &'a Path,
    uri: &'a str,
    rev: BufferRevision,
}

fn assert_single_pass_cold_drop(
    app: &mut EditorApp,
    target: &ColdDropTarget<'_>,
    line_text: &str,
    item_json: &str,
    repeat: usize,
    label: &str,
) {
    let items: Vec<&str> = vec![item_json; repeat];
    let payload = publish_payload(target.uri, target.rev.get(), &items.join(","));
    let lookups = Cell::new(0_usize);
    reset_publish_line_scans();
    let summary =
        app.lsp_client
            .handle_incoming_json(&payload, Some(target.path), target.rev, |row| {
                lookups.set(lookups.get() + 1);
                (row == 0).then(|| line_text.to_owned())
            });
    assert_eq!(summary.as_deref(), Some("LSP: 0 diagnostics"), "{label}");
    assert_eq!(lookups.get(), 1, "{label}: lookups");
    assert_eq!(publish_line_scans(), 1, "{label}: scan count");
    assert_eq!(
        publish_line_bytes_scanned(),
        line_text.len(),
        "{label}: traversed {} bytes for {}-byte cold late-non-ASCII line (must be single pass)",
        publish_line_bytes_scanned(),
        line_text.len()
    );
}

// traceability: untraced - R1089B-01, R1089B-02 (#661) cold lines with a long ASCII prefix followed by a trailing astral character traverse bytes at most once across malformed-end, same-line invalid-end, reversed-end, invalid-start, cross-line invalid-end, and retained ranges; post-v1 slice-local witness outside features.yaml.
// mutant: M-R1089B-ASCII-DOUBLE run a separate line.is_ascii() pre-scan before PartialLineScan::advance_to_boundary in StartLineScan::scan_start.
#[test]
fn r1089b_05_cold_late_non_ascii_line_traverses_bytes_once() {
    let (mut app, _dir, path, uri, rev) = seeded_ready_app();
    let before = editor_snapshot(&app);
    let target = ColdDropTarget {
        path: &path,
        uri: &uri,
        rev,
    };

    // 1. 2 MiB ASCII prefix + trailing astral char: valid start col 0 + malformed end: null (pGQ counterexample)
    let late_2mib = format!("{}😀", "a".repeat(2_097_152));
    assert_single_pass_cold_drop(
        &mut app,
        &target,
        &late_2mib,
        r#"{"range":{"start":{"line":0,"character":0},"end":null},"severity":1,"message":"m"}"#,
        500,
        "2mib-malformed-end",
    );

    // 2. 256 KiB ASCII prefix + trailing astral char across same-line invalid end, reversed end, and invalid cold start
    let late_256k = format!("{}😀", "a".repeat(262_144)); // byte_len = 262_148, utf16_len = 262_146, surrogate interior = 262_145
    for (label, item_json) in [
        (
            "256k-same-line-surrogate-end",
            r#"{"range":{"start":{"line":0,"character":100000},"end":{"line":0,"character":262145}},"severity":1,"message":"s"}"#,
        ),
        (
            "256k-reversed-end",
            r#"{"range":{"start":{"line":0,"character":262144},"end":{"line":0,"character":10}},"severity":1,"message":"r"}"#,
        ),
        (
            "256k-invalid-cold-start",
            r#"{"range":{"start":{"line":0,"character":262145}},"severity":1,"message":"i"}"#,
        ),
    ] {
        assert_single_pass_cold_drop(&mut app, &target, &late_256k, item_json, 100, label);
    }

    // 3. Cross-line valid start (row 0) + invalid end (row 1) on two 256 KiB late-non-ASCII lines
    let cross_item = r#"{"range":{"start":{"line":0,"character":100000},"end":{"line":1,"character":262145}},"severity":1,"message":"x"}"#;
    let cross_payload = publish_payload(&uri, rev.get(), &[cross_item; 50].join(","));
    let cross_lookups = Cell::new(0_usize);
    reset_publish_line_scans();
    let cross_summary =
        app.lsp_client
            .handle_incoming_json(&cross_payload, Some(&path), rev, |row| {
                cross_lookups.set(cross_lookups.get() + 1);
                (row <= 1).then(|| late_256k.clone())
            });
    assert_eq!(cross_summary.as_deref(), Some("LSP: 0 diagnostics"));
    assert_eq!(cross_lookups.get(), 2);
    assert_eq!(publish_line_scans(), 2);
    assert_eq!(
        publish_line_bytes_scanned(),
        2 * late_256k.len(),
        "cross-line cold late-non-ASCII drop must traverse each line once"
    );

    // 4. Retained early ASCII range stops at end_col without scanning the tail; retained exact-EOL range scans once
    let ok_early = publish_payload(
        &uri,
        rev.get(),
        r#"{"range":{"start":{"line":0,"character":10},"end":{"line":0,"character":20}},"severity":2,"message":"early-ok"}"#,
    );
    reset_publish_line_scans();
    let early_summary = app
        .lsp_client
        .handle_incoming_json(&ok_early, Some(&path), rev, |row| {
            (row == 0).then(|| late_256k.clone())
        });
    assert_eq!(early_summary.as_deref(), Some("LSP (1 diag): L1: early-ok"));
    assert_eq!(publish_line_scans(), 1);
    assert_eq!(publish_line_bytes_scanned(), 20);

    let ok_eol = publish_payload(
        &uri,
        rev.get(),
        r#"{"range":{"start":{"line":0,"character":262144},"end":{"line":0,"character":262146}},"severity":3,"message":"eol-ok"}"#,
    );
    reset_publish_line_scans();
    let eol_summary = app
        .lsp_client
        .handle_incoming_json(&ok_eol, Some(&path), rev, |row| {
            (row == 0).then(|| late_256k.clone())
        });
    assert_eq!(eol_summary.as_deref(), Some("LSP (1 diag): L1: eol-ok"));
    assert_eq!(publish_line_scans(), 1);
    assert_eq!(publish_line_bytes_scanned(), late_256k.len());
    assert_eq!(
        app.lsp_client.diagnostics(rev),
        &[LspDiagnostic {
            line: 0,
            col_utf8: 262_144,
            col_utf16: 262_144,
            severity: 3,
            message: "eol-ok".to_owned(),
        }]
    );
    assert_eq!(editor_snapshot(&app), before);
}
