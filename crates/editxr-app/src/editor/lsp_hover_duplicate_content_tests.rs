//! Slice-local HDU-01..03 contracts (#661); raw JSON responses and no live server.
use super::*;

const DOC_PATH: &str = "/hdu.md";
const DOC_URI: &str = "file:///hdu.md";
const LINE_0: &str = "a😀bc";

fn hover_reply(id: u64, result_body: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result_body}}}"#)
}

fn ready_client() -> LspClient {
    let mut client = LspClient::new();
    client.state = LspSessionState::Ready;
    client.active_uri = Some(DOC_URI.to_owned());
    client.opened_uri = Some(DOC_URI.to_owned());
    client.last_synced_revision = Some(BufferRevision::default());
    client
}

fn request_and_feed(client: &mut LspClient, result_body: &str) -> Option<String> {
    let rev = BufferRevision::default();
    let req_id = client
        .request_hover(Some(Path::new(DOC_PATH)), rev, 0, 1, LINE_0)
        .expect("ready client must allocate hover request");
    client.handle_incoming_json(
        &hover_reply(req_id, result_body),
        Some(Path::new(DOC_PATH)),
        rev,
        |row| (row == 0).then(|| LINE_0.to_owned()),
    )
}

fn ambiguous_hover_results() -> Vec<String> {
    let mut late_prefix: Vec<String> = (0..MAX_LSP_HOVER_LINES - 1)
        .map(|i| format!(r#""item-{i}""#))
        .collect();
    late_prefix.push(r#"{"language":"rust","value":"late-a","value":"late-b"}"#.to_owned());
    let late_array = format!(r#"{{"contents":[{}]}}"#, late_prefix.join(","));
    vec![
        r#"{"contents":"first hover","contents":"second hover"}"#.to_owned(),
        r#"{"contents":"second hover","contents":"first hover"}"#.to_owned(),
        r#"{"contents":"equal hover","contents":"equal hover"}"#.to_owned(),
        r#"{"contents":"first hover","range":null,"contents":"second hover"}"#.to_owned(),
        r#"{"contents":"first hover","\u0063ontents":"second hover"}"#.to_owned(),
        r#"{"\u0063ontents":"equal hover","contents":"equal hover"}"#.to_owned(),
        r#"{"contents":{"kind":"markdown","value":"first hover"},"contents":"second hover"}"#
            .to_owned(),
        r#"{"contents":{"kind":"markdown","value":"first hover","value":"second hover"}}"#
            .to_owned(),
        r#"{"contents":{"kind":"markdown","value":"second hover","value":"first hover"}}"#
            .to_owned(),
        r#"{"contents":{"kind":"markdown","value":"equal hover","value":"equal hover"}}"#
            .to_owned(),
        r#"{"contents":{"value":"first hover","kind":"markdown","value":"second hover"}}"#
            .to_owned(),
        r#"{"contents":{"kind":"markdown","value":"first hover","\u0076alue":"second hover"}}"#
            .to_owned(),
        r#"{"contents":{"\u0076alue":"equal hover","kind":"markdown","value":"equal hover"}}"#
            .to_owned(),
        r#"{"contents":[{"language":"rust","value":"first hover","value":"second hover"}]}"#
            .to_owned(),
        r#"{"contents":["valid prefix",{"language":"rust","value":"first hover","value":"second hover"}]}"#
            .to_owned(),
        r#"{"contents":["valid prefix",{"language":"rust","value":"equal hover","value":"equal hover"}]}"#
            .to_owned(),
        r#"{"contents":["valid prefix",{"value":"first hover","language":"rust","value":"second hover"}]}"#
            .to_owned(),
        r#"{"contents":["valid prefix",{"language":"rust","value":"first hover","\u0076alue":"second hover"}]}"#
            .to_owned(),
        late_array,
    ]
}

// traceability: untraced - HDU-01 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M1 bypass consumed-field uniqueness; M2 check root contents only or array element zero; M3 permit identical duplicate values; M5 retain valid prefix before ambiguous array element.
#[test]
fn hdu_01_consumed_duplicates_refuse_atomically() {
    let rev = BufferRevision::default();
    for result_body in ambiguous_hover_results() {
        let parsed = JsonValue::parse(&result_body).expect("valid JSON hover result");
        assert!(
            extract_hover_lines(&parsed).is_empty(),
            "HDU-01 ambiguous hover result must extract zero lines: {result_body}"
        );
        let mut client = ready_client();
        assert_eq!(request_and_feed(&mut client, &result_body), None);
        assert!(
            client.pending_hover.is_none(),
            "HDU-01 matching response still consumes pending_hover: {result_body}"
        );
        assert!(
            client.active_hover(rev).is_none() && client.hover.is_none(),
            "HDU-01 ambiguous hover must not publish a card: {result_body}"
        );
    }
}

fn assert_hover_bounds_and_cutoff() {
    let rev = BufferRevision::default();
    let mut cutoff_items: Vec<String> = (0..MAX_LSP_HOVER_LINES)
        .map(|i| format!(r#""cutoff-{i}""#))
        .collect();
    cutoff_items.push(r#"{"language":"rust","value":"past-a","value":"past-b"}"#.to_owned());
    let cutoff_body = format!(r#"{{"contents":[{}]}}"#, cutoff_items.join(","));
    let mut client = ready_client();
    request_and_feed(&mut client, &cutoff_body);
    let expected_cutoff: Vec<String> = (0..MAX_LSP_HOVER_LINES)
        .map(|i| format!("cutoff-{i}"))
        .collect();
    assert_eq!(client.active_hover(rev).unwrap().lines, expected_cutoff);

    for (count, expected) in [
        (MAX_LSP_HOVER_LINES - 1, MAX_LSP_HOVER_LINES - 1),
        (MAX_LSP_HOVER_LINES, MAX_LSP_HOVER_LINES),
        (MAX_LSP_HOVER_LINES + 1, MAX_LSP_HOVER_LINES),
    ] {
        let joined = (0..count)
            .map(|i| format!("L{i}"))
            .collect::<Vec<_>>()
            .join("\\n");
        let body = format!(r#"{{"contents":{{"kind":"markdown","value":"{joined}"}}}}"#);
        request_and_feed(&mut client, &body);
        assert_eq!(client.active_hover(rev).unwrap().lines.len(), expected);
    }

    for (byte_len, expected_len) in [
        (MAX_LSP_HOVER_BYTES - 1, MAX_LSP_HOVER_BYTES - 1),
        (MAX_LSP_HOVER_BYTES, MAX_LSP_HOVER_BYTES),
        (MAX_LSP_HOVER_BYTES + 1, MAX_LSP_HOVER_BYTES),
    ] {
        let body = format!(r#"{{"contents":"{}"}}"#, "x".repeat(byte_len));
        request_and_feed(&mut client, &body);
        assert_eq!(
            client.active_hover(rev).unwrap().lines[0].len(),
            expected_len
        );
    }
}

// traceability: untraced - HDU-02 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M4 reject duplicate unknown keys.
#[test]
fn hdu_02_supported_shapes_and_extensions() {
    let rev = BufferRevision::default();
    for (body, expected) in [
        (
            r#"{"contents":"plain one\nplain two"}"#,
            vec!["plain one".to_owned(), "plain two".to_owned()],
        ),
        (
            r#"{"contents":{"kind":"markdown","value":"markup line"}}"#,
            vec!["markup line".to_owned()],
        ),
        (
            r#"{"contents":["arr-0",{"language":"rust","value":"arr-1"}]}"#,
            vec!["arr-0".to_owned(), "arr-1".to_owned()],
        ),
        (
            r#"{"\u0063ontents":{"kind":"markdown","\u0076alue":"escaped unique"}}"#,
            vec!["escaped unique".to_owned()],
        ),
        (
            r#"{"contents":{"kind":"markdown","kind":"plaintext","language":"rs","language":"md","value":"ext-obj","extra":{"contents":"a","contents":"b","value":"c","value":"d"}},"ext":1,"ext":2,"range":null,"range":null}"#,
            vec!["ext-obj".to_owned()],
        ),
        (
            r#"{"contents":[{"language":"rust","language":"toml","ext":1,"ext":2,"value":"ext-arr-0"},"ext-arr-1"]}"#,
            vec!["ext-arr-0".to_owned(), "ext-arr-1".to_owned()],
        ),
        (
            r#"{"contents":"a\u001b[31m🦀\u202eb\u0007c"}"#,
            vec!["a🦀 b c".to_owned()],
        ),
    ] {
        let mut client = ready_client();
        request_and_feed(&mut client, body);
        let card = client.active_hover(rev).expect("valid hover card");
        assert_eq!(card.lines, expected, "HDU-02 body: {body}");
        assert_eq!((card.row, card.col_utf8, card.col_utf16), (0, 1, 1));
    }
    for empty_body in [
        r#"{"contents":""}"#,
        r#"{"contents":null}"#,
        r#"{"contents":[]}"#,
        "null",
    ] {
        let mut client = ready_client();
        request_and_feed(&mut client, empty_body);
        assert!(client.active_hover(rev).is_none());
    }
    assert_hover_bounds_and_cutoff();
}

fn canonical_app_state(app: &super::super::EditorApp) -> String {
    let rev = app.editor_state.document.revision();
    format!(
        "{:?}",
        (
            app.document_bytes(),
            app.editor_state.document.history().clone(),
            (
                rev,
                app.editor_state.document.saved_revision(),
                app.editor_state.document.is_clean(),
            ),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.lsp_client.diagnostics(rev),
            (
                &app.lsp_client.pending_definition,
                &app.lsp_client.pending_symbols,
                &app.lsp_client.definition_result,
                &app.lsp_client.symbols_result,
            ),
        )
    )
}

fn seed_app_with_prior_projections(app: &mut super::super::EditorApp) -> PathBuf {
    let path = app.session.resolved_path().to_path_buf();
    let uri = file_uri_for(&path);
    let rev = app.editor_state.document.revision();
    let now = Instant::now();
    app.cursor_row = 0;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(5);
    app.clipboard.set_internal_buffer("kept clipboard");
    app.lsp_client.state = LspSessionState::Ready;
    app.lsp_client.active_uri = Some(uri.clone());
    app.lsp_client.opened_uri = Some(uri.clone());
    app.lsp_client.last_synced_revision = Some(rev);
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![LspDiagnostic {
            line: 0,
            col_utf8: 1,
            col_utf16: 1,
            severity: 2,
            message: "kept diag".to_owned(),
        }],
    );
    app.lsp_client.hover = Some(LspHoverCard {
        revision: rev,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        lines: vec!["kept hover".to_owned()],
    });
    app.lsp_client.pending_definition = Some(PendingDefinition {
        request_id: 401,
        uri: uri.clone(),
        revision: rev,
        server_generation: 0,
        document_generation: 0,
        workspace_root: PathBuf::from("/"),
        doc_path: path.clone(),
        requested_at: now,
    });
    app.lsp_client.pending_symbols = Some(PendingSymbols {
        request_id: 402,
        uri,
        revision: rev,
        server_generation: 0,
        document_generation: 0,
        line_count: 2,
        requested_at: now,
    });
    path
}

// traceability: untraced - HDU-03 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M1 bypass consumed-field uniqueness; M5 retain valid prefix before ambiguous array element.
#[test]
fn hdu_03_real_matching_reply_and_followup() {
    let (mut app, _dir) = super::super::tests::create_test_app("a😀bc\nsecond\n");
    let path = seed_app_with_prior_projections(&mut app);
    let rev = app.editor_state.document.revision();
    let state_before = canonical_app_state(&app);
    let frame_before = format!("{:?}", app.render_frame(80, 24));
    let disk_before = std::fs::read(&path).unwrap();

    for bad_body in ambiguous_hover_results() {
        let req_id = app
            .lsp_client
            .request_hover(Some(&path), rev, app.cursor_row, app.cursor_col, LINE_0)
            .expect("request hover on app client");
        assert_eq!(
            app.lsp_client.handle_incoming_json(
                &hover_reply(req_id, &bad_body),
                Some(&path),
                rev,
                |row| (row == 0).then(|| LINE_0.to_owned()),
            ),
            None
        );
        assert!(app.lsp_client.pending_hover.is_none());
        assert_eq!(
            app.lsp_client.active_hover(rev).unwrap().lines,
            vec!["kept hover".to_owned()],
            "HDU-03 prior hover card must remain intact on ambiguous reply: {bad_body}"
        );
        assert_eq!(canonical_app_state(&app), state_before);
        assert_eq!(format!("{:?}", app.render_frame(80, 24)), frame_before);
        assert_eq!(std::fs::read(&path).unwrap(), disk_before);
    }

    app.lsp_client.hover = None;
    let amb_id = app
        .lsp_client
        .request_hover(Some(&path), rev, app.cursor_row, app.cursor_col, LINE_0)
        .unwrap();
    app.lsp_client.handle_incoming_json(
        &hover_reply(
            amb_id,
            r#"{"contents":["prefix",{"value":"a","value":"b"}]}"#,
        ),
        Some(&path),
        rev,
        |_| Some(LINE_0.to_owned()),
    );
    assert!(app.lsp_client.pending_hover.is_none());
    assert!(app.lsp_client.active_hover(rev).is_none());

    let follow_id = app
        .lsp_client
        .request_hover(Some(&path), rev, app.cursor_row, app.cursor_col, LINE_0)
        .unwrap();
    app.lsp_client.handle_incoming_json(
        &hover_reply(
            follow_id,
            r#"{"contents":{"kind":"markdown","value":"followup hover card"}}"#,
        ),
        Some(&path),
        rev,
        |_| Some(LINE_0.to_owned()),
    );
    assert_eq!(
        app.lsp_client.active_hover(rev).unwrap().lines,
        vec!["followup hover card".to_owned()]
    );
    assert_eq!(canonical_app_state(&app), state_before);
}
