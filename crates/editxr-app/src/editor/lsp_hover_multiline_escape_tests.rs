//! R1090-661-LHES-01..03 (`r1090-661-lsp-hover-multiline-control-sequence-stripping`, issue #661):
//! Hover control-sequence stripping in `extract_hover_lines` spans the complete
//! bounded hover contents across source newlines (`\n` and `\r\n`) before deciding
//! displayed rows, stripping multiline OSC/DCS/APC/PM sequences through BEL (`\x07`)
//! or ST (`\x1b\\`) and discarding unterminated sequence tails at EOF without
//! exposing embedded payload text or counting hidden newlines as displayed rows,
//! while retaining `MAX_LSP_HOVER_LINES` (16) and `MAX_LSP_HOVER_BYTES` (2048)
//! UTF-8 byte caps, C0/C1/bidi replacement, and public `sanitize_lsp_text` behavior.

use super::*;
use crate::editor::tests::create_test_app;

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

fn hover_result_string(raw: &str) -> JsonValue {
    let payload = format!(r#"{{"contents":"{}"}}"#, json_escape(raw));
    JsonValue::parse(&payload).expect("valid hover string JSON")
}

fn hover_result_markup(raw: &str) -> JsonValue {
    let payload = format!(
        r#"{{"contents":{{"kind":"markdown","value":"{}"}}}}"#,
        json_escape(raw)
    );
    JsonValue::parse(&payload).expect("valid hover MarkupContent JSON")
}

fn hover_result_array(items: &[(&str, bool)]) -> JsonValue {
    let mut parts = Vec::with_capacity(items.len());
    for (text, as_object) in items {
        if *as_object {
            parts.push(format!(
                r#"{{"language":"rust","value":"{}"}}"#,
                json_escape(text)
            ));
        } else {
            parts.push(format!(r#""{}""#, json_escape(text)));
        }
    }
    let payload = format!(r#"{{"contents":[{}]}}"#, parts.join(","));
    JsonValue::parse(&payload).expect("valid hover MarkedString array JSON")
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::extract_hover_lines (M-HES-LINE: reset escape state at every raw newline so lsp_hes_01_multiline_string_controls_never_leak_payload fails its beforeafter / non-leaking assertion)
// traceability: untraced - r1090-661-lsp-hover-multiline-control-sequence-stripping (R1090-661-LHES-01, #661): when a hover OSC/DCS/APC/PM sequence spans one or more LF or CRLF source newlines, extract_hover_lines and LspClient::handle_incoming_json strip the entire sequence through BEL or ST without exposing embedded payload text or counting hidden newlines as displayed rows.
#[test]
fn lsp_hes_01_multiline_string_controls_never_leak_payload() {
    let (mut app, _dir) = create_test_app("fn demo() {}\n");
    let doc_path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();

    // 1. Gherkin scenario via actual request-bound handle_incoming_json reply:
    // "before" + ESC ] title + "\n" + "SECRET" + BEL + "after" -> single row "beforeafter",
    // while ordinary "before\nafter" -> two rows ["before", "after"].
    let req_id = app
        .lsp_client
        .request_hover(Some(&doc_path), rev, 0, 2, "fn demo() {}")
        .expect("hover request id");
    let osc_bel_reply = format!(
        r#"{{"jsonrpc":"2.0","id":{req_id},"result":{{"contents":"{}"}}}}"#,
        json_escape("before\x1b]0;title\nSECRET\x07after")
    );
    app.lsp_client
        .handle_incoming_json(&osc_bel_reply, Some(&doc_path), rev, |_| {
            Some("fn demo() {}".to_owned())
        });
    let card = app
        .lsp_client
        .active_hover(rev)
        .expect("hover card must install");
    assert_eq!(
        card.lines,
        vec!["beforeafter".to_owned()],
        "multiline OSC+BEL must strip across newline without leaking SECRET or splitting the row"
    );
    assert!(
        card.lines.iter().all(|line| !line.contains("SECRET")),
        "hidden sequence payload SECRET must never appear in hover lines"
    );

    let req_plain = app
        .lsp_client
        .request_hover(Some(&doc_path), rev, 0, 2, "fn demo() {}")
        .expect("second hover request id");
    let plain_reply = format!(
        r#"{{"jsonrpc":"2.0","id":{req_plain},"result":{{"contents":"{}"}}}}"#,
        json_escape("before\nafter")
    );
    app.lsp_client
        .handle_incoming_json(&plain_reply, Some(&doc_path), rev, |_| {
            Some("fn demo() {}".to_owned())
        });
    let plain_card = app
        .lsp_client
        .active_hover(rev)
        .expect("plain multiline hover card");
    assert_eq!(
        plain_card.lines,
        vec!["before".to_owned(), "after".to_owned()],
        "ordinary newline outside stripped sequences must still produce two display rows"
    );

    // 2. OSC, DCS, APC, and PM with both BEL (\x07) and ST (\x1b\\), spanning multiple LF and CRLF
    // newlines, adjacent to multibyte and combining Unicode ("café e\u{301} 漢字 🦀").
    for intro in [']', 'P', '_', '^'] {
        for terminator in ["\x07", "\x1b\\"] {
            let payload = format!(
                "café e\u{301}\x1b{intro}header\nSECRET_LINE_1\r\nSECRET_LINE_2\n\x1bXstill_secret{terminator} 漢字 🦀\n row2-\x1b{intro}multi\r\nHIDDEN_ROW2{terminator}ok"
            );
            for result in [
                hover_result_string(&payload),
                hover_result_markup(&payload),
                hover_result_array(&[(&payload, true)]),
            ] {
                let lines = extract_hover_lines(&result);
                assert_eq!(
                    lines,
                    vec!["café e\u{301} 漢字 🦀".to_owned(), " row2-ok".to_owned()],
                    "intro={intro:?} term={terminator:?}: multiline sequence must strip completely across LF/CRLF"
                );
                assert!(
                    lines
                        .iter()
                        .all(|l| !l.contains("SECRET") && !l.contains("HIDDEN")),
                    "intro={intro:?} term={terminator:?}: no hidden payload may leak: {lines:?}"
                );
            }
        }
    }

    // 3. Multiline CSI, malformed two-character escape before a newline, consecutive/aborted ESC
    // introducers, and bare CR C0 replacement preserve outside line breaks without leaking payloads.
    let csi_and_malformed = "head\x1b[38;2;\n255;0;0mbody\x1b\nnext_line\r\nfinal\x1b[0m";
    assert_eq!(
        extract_hover_lines(&hover_result_markup(csi_and_malformed)),
        vec![
            "headbody".to_owned(),
            "next_line".to_owned(),
            "final".to_owned()
        ]
    );
    assert_eq!(
        extract_hover_lines(&hover_result_markup(
            "p1\x1b\x1b]0;title\nSECRET_ESC_ESC\x07p2\np3\x1b[\x1b]0;title\r\nSECRET_CSI_ESC\x1b\\p4"
        )),
        vec!["p1p2".to_owned(), "p3p4".to_owned()]
    );
    assert_eq!(
        extract_hover_lines(&hover_result_string("bare\rcr\ncrlf\r\nnext\n")),
        vec!["bare cr".to_owned(), "crlf".to_owned(), "next".to_owned()]
    );
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::extract_hover_lines (M-HES-EOF: emit the remainder of an unterminated sequence so lsp_hes_02_unterminated_sequences_discard_tail fails its discarded-tail assertion)
// traceability: untraced - r1090-661-lsp-hover-multiline-control-sequence-stripping (R1090-661-LHES-02, #661): when an OSC/DCS/APC/PM or CSI sequence is unterminated at the end of bounded hover contents, extract_hover_lines discards its remaining payload while keeping ordinary text before/after completed sequences and outside-sequence newlines in order.
#[test]
fn lsp_hes_02_unterminated_sequences_discard_tail() {
    let (app, _dir) = create_test_app("hello\n");
    let doc_path = app.session.resolved_path().to_path_buf();
    let rev = BufferRevision::from_u64(2);

    // 1. Unterminated OSC, DCS, APC, PM, and CSI spanning newlines to EOF discard their entire tail,
    // including a trailing lone ESC at EOF that does not complete ST (\x1b\\).
    for (label, raw, expected) in [
        (
            "unterminated OSC with multiline tail",
            "line1-kept\nline2-prefix-\x1b]0;unterminated_title\nLEAK_OSC_1\r\nLEAK_OSC_2",
            vec!["line1-kept".to_owned(), "line2-prefix-".to_owned()],
        ),
        (
            "unterminated DCS with trailing lone ESC at EOF",
            "alpha\x1b]0;done\x07beta\nstart-\x1bP1$r\nLEAK_DCS\x1b",
            vec!["alphabeta".to_owned(), "start-".to_owned()],
        ),
        (
            "unterminated APC after completed ST sequence",
            "rowA-\x1b_completed\nhidden\x1b\\kept\nrowB-\x1b_unterminated\r\nLEAK_APC",
            vec!["rowA-kept".to_owned(), "rowB-".to_owned()],
        ),
        (
            "unterminated PM with embedded ESC non-backslash",
            "keep1\r\nkeep2-\x1b^pm_open\n\x1bXLEAK_PM_AFTER_ESC_X\nLEAK_PM_2",
            vec!["keep1".to_owned(), "keep2-".to_owned()],
        ),
        (
            "unterminated CSI at EOF",
            "visible_ row\nsecond_row\x1b[38;5;196",
            vec!["visible_ row".to_owned(), "second_row".to_owned()],
        ),
    ] {
        let lines = extract_hover_lines(&hover_result_markup(raw));
        assert_eq!(
            lines, expected,
            "{label}: unterminated sequence tail must be discarded"
        );
        assert!(
            lines.iter().all(|l| !l.contains("LEAK")),
            "{label}: leaked tail in {lines:?}"
        );

        let mut client = LspClient::new();
        let req = client
            .request_hover(Some(&doc_path), rev, 0, 0, "hello")
            .expect("request_hover");
        let reply = format!(
            r#"{{"jsonrpc":"2.0","id":{req},"result":{{"contents":{{"kind":"markdown","value":"{}"}}}}}}"#,
            json_escape(raw)
        );
        client.handle_incoming_json(&reply, Some(&doc_path), rev, |_| Some("hello".to_owned()));
        let card = client.active_hover(rev).expect("hover card installed");
        assert_eq!(card.lines, expected, "{label} via handle_incoming_json");
    }

    // 2. Empty hover contents and contents whose entire body or trailing line is a stripped/unterminated
    // escape produce no leaked text or phantom trailing empty row.
    assert_eq!(
        extract_hover_lines(&hover_result_string("")),
        Vec::<String>::new()
    );
    assert_eq!(
        extract_hover_lines(&hover_result_markup("\x1b]0;only_secret\nLEAK\x07")),
        Vec::<String>::new()
    );
    assert_eq!(
        extract_hover_lines(&hover_result_markup("\x1b]0;unterminated_only\nLEAK")),
        Vec::<String>::new()
    );
    assert_eq!(
        extract_hover_lines(&hover_result_markup(
            "line1\n\x1b]0;trailing_secret\nLEAK\x07"
        )),
        vec!["line1".to_owned()]
    );
}

fn assert_hover_line_and_byte_bounds() {
    for (visible_rows, expected_rows) in [
        (MAX_LSP_HOVER_LINES - 1, MAX_LSP_HOVER_LINES - 1),
        (MAX_LSP_HOVER_LINES, MAX_LSP_HOVER_LINES),
        (MAX_LSP_HOVER_LINES + 1, MAX_LSP_HOVER_LINES),
    ] {
        let mut raw_rows: Vec<String> = (0..visible_rows).map(|i| format!("row-{i:02}")).collect();
        raw_rows[0] = "row-00-start\x1b]0;hidden\nh1\nh2\r\nh3\nh4\nh5\x07-end".to_owned();
        let raw = raw_rows.join("\n");
        let lines = extract_hover_lines(&hover_result_markup(&raw));
        assert_eq!(
            lines.len(),
            expected_rows,
            "hidden newlines inside stripped sequence must not count against MAX_LSP_HOVER_LINES={MAX_LSP_HOVER_LINES}"
        );
        assert_eq!(lines[0], "row-00-start-end");
        assert_eq!(
            lines[expected_rows - 1],
            format!("row-{:02}", expected_rows - 1)
        );
    }

    for (raw_len, expected_len) in [
        (MAX_LSP_HOVER_BYTES - 1, MAX_LSP_HOVER_BYTES - 1),
        (MAX_LSP_HOVER_BYTES, MAX_LSP_HOVER_BYTES),
        (MAX_LSP_HOVER_BYTES + 1, MAX_LSP_HOVER_BYTES),
    ] {
        let payload = format!("\x1b]0; hidden\nsecret\x1b\\{}", "a".repeat(raw_len));
        let lines = extract_hover_lines(&hover_result_string(&payload));
        let total_bytes: usize = lines.iter().map(String::len).sum();
        assert_eq!(
            total_bytes, expected_len,
            "ASCII byte boundary raw_len={raw_len} must clamp to {expected_len}"
        );
    }

    let single_han = extract_hover_lines(&hover_result_markup(&"漢".repeat(700)));
    assert_eq!(single_han.len(), 1);
    assert_eq!(single_han[0].len(), 2046);

    let crab_line = "🦀".repeat(256);
    let multibyte_lines = [
        crab_line.as_str(),
        crab_line.as_str(),
        crab_line.as_str(),
        crab_line.as_str(),
    ]
    .join("\n");
    let extracted_crab = extract_hover_lines(&hover_result_markup(&multibyte_lines));
    let total_crab_utf8_bytes: usize = extracted_crab.iter().map(String::len).sum();
    assert_eq!(total_crab_utf8_bytes, MAX_LSP_HOVER_BYTES);
    assert_eq!(extracted_crab.len(), 2);
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::extract_hover_lines (M-HES-CAP: remove total UTF-8 byte cap or apply scalar count instead so lsp_hes_03_real_hover_route_preserves_bounds_and_visible_lines fails its 2048-byte / 16-line bound assertion)
// traceability: untraced - r1090-661-lsp-hover-multiline-control-sequence-stripping (R1090-661-LHES-03, #661): across string, MarkupContent, and MarkedString-array hover shapes, extract_hover_lines and EditorApp/LspClient retain at most 16 display rows and 2048 sanitized UTF-8 bytes, preserve bidi/control replacement and UTF-8 validity, leave sanitize_lsp_text unchanged, and preserve document bytes, caret, and history.
#[test]
fn lsp_hes_03_real_hover_route_preserves_bounds_and_visible_lines() {
    assert_hover_line_and_byte_bounds();

    // 3. MarkedString array shape with bidi and C0/C1 controls, multiline escapes, and mismatched
    // request-id rejection verified end-to-end through EditorApp + LspClient::handle_incoming_json
    // while preserving document bytes, revision, caret, selection, undo/redo history, and sanitize_lsp_text.
    let (mut app, _dir) = create_test_app("alpha café 界\nbeta 🦀\n");
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("x");
    app.handle_key("y");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);

    let doc_path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let bytes_before = app.document_bytes();
    let saved_rev_before = app.editor_state.document.saved_revision();
    let history_before = app.editor_state.document.history().clone();
    let caret_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);

    let line_text = app.current_line_content();
    let req_id = app
        .lsp_client
        .request_hover(
            Some(&doc_path),
            rev,
            app.cursor_row,
            app.cursor_col,
            &line_text,
        )
        .expect("hover request id");

    // Stale/wrong request id does not install a hover card or consume pending request_id.
    let wrong_reply = format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{{"contents":"wrong"}}}}"#,
        req_id + 999
    );
    app.lsp_client
        .handle_incoming_json(&wrong_reply, Some(&doc_path), rev, |_| {
            Some(line_text.clone())
        });
    assert!(app.lsp_client.active_hover(rev).is_none());

    let arr_result = hover_result_array(&[
        ("item1\x1b]0;title\nSECRET\x07\u{202e}bidi\tctrl", false),
        ("item2\x1bP1$r\r\nHIDDEN\x1b\\ok\nitem3\u{0085}c1", true),
    ]);
    let reply = format!(
        r#"{{"jsonrpc":"2.0","id":{req_id},"result":{}}}"#,
        arr_result.serialize()
    );
    app.lsp_client
        .handle_incoming_json(&reply, Some(&doc_path), rev, |_| Some(line_text.clone()));

    let hover = app
        .lsp_client
        .active_hover(rev)
        .expect("hover card must be installed on EditorApp.lsp_client");
    assert_eq!(
        hover.lines,
        vec![
            "item1 bidi ctrl".to_owned(),
            "item2ok".to_owned(),
            "item3 c1".to_owned(),
        ]
    );
    assert_eq!(hover.row, 1);
    assert_eq!(hover.col_utf8, 4);

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.saved_revision(), saved_rev_before);
    assert_eq!(app.editor_state.document.history(), &history_before);
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection_before
    );
    assert_eq!(
        sanitize_lsp_text("a\x1b]0;t\x07b\u{202e}c\td", 64),
        "ab c d"
    );
}
