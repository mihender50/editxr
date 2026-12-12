//! Slice-local DPD-01..03 contracts; raw notifications and no live server.
use super::*;
use std::cell::Cell;

const URI: &str = "file:///dpd.md";
const ITEM: &str = r#"{"range":{"start":{"line":0,"character":1}},"severity":2,"message":"new"}"#;

fn notification(params: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{{params}}}}}"#
    )
}

fn params(items: &str) -> String {
    format!(r#""uri":"{URI}","version":0,"diagnostics":[{items}]"#)
}

fn feed(client: &mut LspClient, fields: &str, lookups: &Cell<usize>) -> Option<String> {
    client.handle_incoming_json(
        &notification(fields),
        Some(Path::new("/dpd.md")),
        BufferRevision::default(),
        |row| {
            lookups.set(lookups.get() + 1);
            (row == 0).then(|| "a😀bc".to_owned())
        },
    )
}

fn seeded() -> LspClient {
    let mut client = LspClient::new();
    client.state = LspSessionState::Ready;
    client.active_uri = Some(URI.to_owned());
    client.opened_uri = Some(URI.to_owned());
    client.last_synced_revision = Some(BufferRevision::default());
    assert!(feed(
        &mut client,
        &params(&ITEM.replace("new", "seed")),
        &Cell::new(0)
    )
    .is_some());
    assert_eq!(client.diagnostics[0].message, "seed");
    client
}

fn projection(client: &LspClient) -> String {
    format!(
        "{:?}",
        (
            &client.diagnostics,
            client.diagnostics_revision,
            &client.last_status
        )
    )
}

fn pending(client: &LspClient) -> String {
    format!(
        "{:?}",
        (
            &client.pending_hover,
            &client.pending_definition,
            &client.pending_symbols,
            &client.definition_result,
            &client.symbols_result,
            &client.hover,
            &client.sent_messages
        )
    )
}

fn duplicate_cases() -> Vec<String> {
    let mut cases = Vec::new();
    for (key, escaped, first, second) in [
        (
            "uri",
            r"\u0075ri",
            format!("\"{URI}\""),
            "\"file:///foreign.md\"".to_owned(),
        ),
        ("version", r"vers\u0069on", "0".to_owned(), "1".to_owned()),
        (
            "diagnostics",
            r"diagno\u0073tics",
            format!("[{ITEM}]"),
            "[]".to_owned(),
        ),
    ] {
        for other_key in [key, escaped] {
            for (a, b) in [(&first, &second), (&second, &first), (&first, &first)] {
                let mut pairs = vec![
                    format!(r#""uri":"{URI}""#),
                    "\"version\":0".to_owned(),
                    format!("\"diagnostics\":[{ITEM}]"),
                ];
                pairs.retain(|pair| !pair.starts_with(&format!("\"{key}\":")));
                pairs.push(format!("\"{key}\":{a}"));
                pairs.push(format!("\"{other_key}\":{b}"));
                cases.push(pairs.join(","));
            }
        }
    }
    cases
}

// traceability: untraced - DPD-01 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M1 bypass guard; M2 permit identical duplicates.
#[test]
fn dpd_01_decoded_duplicates_never_choose_a_value() {
    for fields in duplicate_cases() {
        let mut client = seeded();
        let before = projection(&client);
        let sent = client.sent_messages.clone();
        let lookups = Cell::new(0);
        assert_eq!(
            feed(&mut client, &fields, &lookups),
            None,
            "DPD-01 duplicate decoded field: {fields}"
        );
        assert_eq!(
            projection(&client),
            before,
            "DPD-01 previous projection: {fields}"
        );
        assert_eq!(lookups.get(), 0, "DPD-01 no callback: {fields}");
        assert_eq!(client.sent_messages, sent, "DPD-01 no reply: {fields}");
    }
}

// traceability: untraced - DPD-02 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M3 reject opaque duplicate extensions.
#[test]
fn dpd_02_unique_extensions_and_boundaries() {
    let mut client = seeded();
    let fields = format!(
        r#"{},"x":1,"x":2,"nested":{{"uri":1,"uri":2,"version":0,"version":1}}"#,
        params(ITEM)
    );
    let lookups = Cell::new(0);
    assert_eq!(
        feed(&mut client, &fields, &lookups),
        Some("LSP (1 diag): L1: new".to_owned())
    );
    assert_eq!(
        client.diagnostics,
        vec![LspDiagnostic {
            line: 0,
            col_utf8: 1,
            col_utf16: 1,
            severity: 2,
            message: "new".to_owned()
        }]
    );
    assert_eq!(lookups.get(), 1);
    // Decoded unique consumed names and nested duplicate extension names stay compatible.
    let escaped = params(ITEM)
        .replace("\"uri\"", r#""\u0075ri""#)
        .replace("\"version\"", r#""vers\u0069on""#);
    assert!(feed(&mut client, &escaped, &Cell::new(0)).is_some());
    for fields in [
        params(ITEM).replace(URI, "file:///foreign.md"),
        params(ITEM).replace("\"version\":0", "\"version\":1"),
        params(ITEM).replace("\"version\":0", "\"version\":-1"),
        params(ITEM).replace("\"version\":0", "\"version\":2147483648"),
    ] {
        let before = projection(&client);
        let calls = Cell::new(0);
        assert_eq!(feed(&mut client, &fields, &calls), None);
        assert_eq!(projection(&client), before);
        assert_eq!(calls.get(), 0);
    }
    for state in [
        LspSessionState::Initializing {
            init_request_id: 1,
            started_at: Instant::now(),
        },
        LspSessionState::Failed,
    ] {
        client.state = state;
        let before = projection(&client);
        assert_eq!(feed(&mut client, &params(ITEM), &Cell::new(0)), None);
        assert_eq!(projection(&client), before);
    }
    client.state = LspSessionState::Ready;
    client.unsynced_revision = Some(BufferRevision::default());
    let before = projection(&client);
    assert_eq!(feed(&mut client, &params(ITEM), &Cell::new(0)), None);
    assert_eq!(projection(&client), before);
    client.unsynced_revision = None;
    // Existing missing-end compatibility and coordinate filtering; no per-item schema expansion.
    let items = format!(
        r#"{ITEM},{{"range":{{"start":{{"line":0,"character":2}}}},"message":"surrogate interior"}},{{"range":{{"start":{{"line":9,"character":0}}}},"message":"outside"}}"#
    );
    assert!(feed(&mut client, &params(&items), &Cell::new(0)).is_some());
    assert_eq!(client.diagnostics.len(), 1);
    assert_eq!(client.diagnostics[0].message, "new");
    for count in [MAX_LSP_DIAGNOSTICS, MAX_LSP_DIAGNOSTICS + 1] {
        let capped = std::iter::repeat_n(ITEM, count)
            .collect::<Vec<_>>()
            .join(",");
        assert!(feed(&mut client, &params(&capped), &Cell::new(0)).is_some());
        assert_eq!(client.diagnostics.len(), MAX_LSP_DIAGNOSTICS);
    }
    assert_eq!(
        feed(&mut client, &params(""), &Cell::new(0)),
        Some("LSP: 0 diagnostics".to_owned())
    );
    assert!(client.diagnostics.is_empty());
}

fn canonical(app: &super::super::EditorApp) -> String {
    format!(
        "{:?}",
        (
            app.document_bytes(),
            app.editor_state.document.history().clone(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.is_clean(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.tabs.active,
            app.tabs.parked.len()
        )
    )
}

fn seed_pending_and_projections(client: &mut LspClient) {
    let now = Instant::now();
    let revision = BufferRevision::default();
    client.pending_hover = Some(PendingHover {
        request_id: 301,
        uri: URI.to_owned(),
        revision,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        requested_at: now,
    });
    client.pending_definition = Some(PendingDefinition {
        request_id: 302,
        uri: URI.to_owned(),
        revision,
        server_generation: 0,
        document_generation: 0,
        workspace_root: PathBuf::from("/"),
        doc_path: PathBuf::from("/dpd.md"),
        requested_at: now,
    });
    client.pending_symbols = Some(PendingSymbols {
        request_id: 303,
        uri: URI.to_owned(),
        revision,
        server_generation: 0,
        document_generation: 0,
        line_count: 2,
        requested_at: now,
    });
    client.hover = Some(LspHoverCard {
        revision,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        lines: vec!["kept hover".to_owned()],
    });
    client.definition_result = Some(LspDefinitionResult {
        revision,
        workspace_root: PathBuf::from("/"),
        doc_path: PathBuf::from("/dpd.md"),
        targets: vec![LspDefinitionTarget {
            uri: URI.to_owned(),
            start_line: 0,
            start_char: 0,
            end_line: 0,
            end_char: 1,
        }],
    });
    client.symbols_result = Some(LspSymbolsResult {
        revision,
        symbols: vec![LspSymbolEntry {
            name: "kept symbol".to_owned(),
            kind: "fn",
            depth: 1,
            line: 0,
            character: 0,
        }],
        truncated: false,
    });
}

// traceability: untraced - DPD-03 post-v1 issue #661 contract; protected manifest outside Touches.
// mutant: M4 clear projection before refusal.
#[test]
fn dpd_03_atomic_refusal_and_followup() {
    let (mut app, _dir) = super::super::tests::create_test_app("a😀bc\nsecond\n");
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(5);
    app.clipboard.set_internal_buffer("kept clipboard");
    app.lsp_client = seeded();
    seed_pending_and_projections(&mut app.lsp_client);
    let before = canonical(&app);
    let frame_before = format!("{:?}", app.render_frame(80, 24));
    let disk_path = app.session.resolved_path().to_path_buf();
    let disk = std::fs::read(&disk_path).unwrap();
    let outstanding = pending(&app.lsp_client);
    let projection_before = projection(&app.lsp_client);
    for fields in duplicate_cases() {
        assert_eq!(feed(&mut app.lsp_client, &fields, &Cell::new(0)), None);
        assert_eq!(
            projection(&app.lsp_client),
            projection_before,
            "DPD-03 whole projection retained"
        );
        assert_eq!(
            pending(&app.lsp_client),
            outstanding,
            "DPD-03 unrelated requests retained"
        );
        assert_eq!(canonical(&app), before, "DPD-03 canonical editor retained");
        assert_eq!(
            format!("{:?}", app.render_frame(80, 24)),
            frame_before,
            "DPD-03 refusal keeps rendered projection"
        );
        assert_eq!(std::fs::read(&disk_path).unwrap(), disk);
    }
    assert!(feed(&mut app.lsp_client, &params(ITEM), &Cell::new(0)).is_some());
    assert_eq!(app.lsp_client.diagnostics[0].message, "new");
    assert_eq!(pending(&app.lsp_client), outstanding);
    assert!(feed(&mut app.lsp_client, &params(""), &Cell::new(0)).is_some());
    assert!(app.lsp_client.diagnostics.is_empty());
    assert_eq!(pending(&app.lsp_client), outstanding);
    assert_eq!(canonical(&app), before);
    assert_eq!(std::fs::read(&disk_path).unwrap(), disk);
}
