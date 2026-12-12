//! Slice-local LURI identity contracts with private fixtures and no live server.

use super::*;

// traceability: untraced - LURI-01 is a slice-local post-v1 contract (#661), outside the generated feature catalog.
// mutant: M-LOSSY: compare lossy percent-decoded strings in uri_matches.
#[test]
fn luri_01_distinct_invalid_utf8_does_not_alias() {
    for (a, b) in [
        ("file:///work/%FF.md", "file:///work/%FE.md"),
        ("file:///work/%FF.md", "file:///work/%EF%BF%BD.md"),
        ("file:///work/%FE.md", "file:///work/�.md"),
        (
            "file:///work/%C0%AF.md",
            "file:///work/%EF%BF%BD%EF%BF%BD.md",
        ),
    ] {
        assert!(
            !uri_matches(a, b),
            "LURI-01: distinct decoded bytes alias: {a} / {b}"
        );
        assert!(!uri_matches(b, a), "LURI-01: reverse identity aliases");
    }
}

// traceability: untraced - LURI-02 is a slice-local post-v1 contract (#661), outside the generated feature catalog.
// mutant: M-RAW: compare raw URI strings only.
#[test]
fn luri_02_equivalent_encodings_and_literal_percent_controls() {
    for (a, b) in [
        ("file:///work/é.md", "file:///work/%C3%A9.md"),
        ("file:///work/%c3%a9.md", "file:///work/%C3%A9.md"),
        ("file:///work/�.md", "file:///work/%EF%BF%BD.md"),
        ("file:///work/%FF.md", "file:///work/%ff.md"),
        ("file:///work/%.md", "file:///work/%25.md"),
        ("file:///work/%", "file:///work/%25"),
        ("file:///work/%A", "file:///work/%25A"),
        ("file:///work/%G0", "file:///work/%25G0"),
        ("file:///work/%0G", "file:///work/%250G"),
        ("", ""),
    ] {
        assert!(
            uri_matches(a, b),
            "LURI-02: equal decoded bytes differ: {a} / {b}"
        );
        assert!(uri_matches(b, a), "LURI-02: reverse equality differs");
    }
    assert!(!uri_matches("%A", "%B"));
    assert!(!uri_matches("%G0", "%G1"));
    assert!(!uri_matches("%2541", "A"), "decode exactly once");
}

fn diagnostic(uri: &str, version: u64, message: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{uri}","version":{version},"diagnostics":[{{"range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":1}}}},"severity":2,"message":"{message}"}}]}}}}"#
    )
}

// traceability: untraced - LURI-03 is a slice-local post-v1 contract (#661), outside the generated feature catalog.
// mutant: M-JOIN: bypass the diagnostic URI identity join.
#[test]
fn luri_03_foreign_uri_does_not_publish() {
    let path = Path::new("/work/�.md");
    let revision = BufferRevision::default();
    let (mut app, _dir) = super::super::tests::create_test_app("abc\n");
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.clipboard.set_internal_buffer("clipboard seed");
    let canonical = canonical_snapshot(&app);
    let client = &mut app.lsp_client;
    client.state = LspSessionState::Ready;
    let genuine = file_uri_for(path);
    let seed = diagnostic(&genuine, revision.get(), "seed");
    client.handle_incoming_json(&seed, Some(path), revision, |_| Some("abc".to_owned()));
    client.pending_hover = Some(PendingHover {
        request_id: 301,
        uri: genuine.clone(),
        revision,
        row: 0,
        col_utf8: 1,
        col_utf16: 1,
        requested_at: Instant::now(),
    });
    client.pending_symbols = Some(PendingSymbols {
        request_id: 302,
        uri: genuine.clone(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        line_count: 1,
        requested_at: Instant::now(),
    });
    client.pending_definition = Some(PendingDefinition {
        request_id: 303,
        uri: genuine.clone(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        workspace_root: PathBuf::from("/work"),
        doc_path: path.to_path_buf(),
        requested_at: Instant::now(),
    });
    let pending = pending_snapshot(client);
    let sent = client.sent_messages.clone();
    let before = client.diagnostics.clone();
    assert_eq!(before[0].message, "seed");
    let status = client.last_status.clone();
    for uri in [
        "file:///work/%FF.md",
        "file:///work/%FE.md",
        "file:///work/other.md",
    ] {
        let wire =
            encode_lsp_frame(&diagnostic(uri, revision.get(), "foreign")).expect("valid frame");
        client.handle_incoming_wire_frame(&wire, Some(path), revision, |_| Some("abc".to_owned()));
        assert_eq!(
            client.diagnostics, before,
            "LURI-03: foreign URI replaced seeded diagnostics: {uri}"
        );
        assert_eq!(client.diagnostics_revision, Some(revision));
        assert_eq!(client.last_status, status);
        assert_eq!(
            pending_snapshot(client),
            pending,
            "diagnostics must not consume valid pending work"
        );
        assert_eq!(client.sent_messages, sent);
    }
    client.handle_incoming_json(
        &diagnostic(&genuine, revision.get(), "accepted"),
        Some(path),
        revision,
        |_| Some("abc".to_owned()),
    );
    assert_eq!(client.diagnostics[0].message, "accepted");
    pending_and_flat_controls(client, path, revision);
    assert_eq!(canonical_snapshot(&app), canonical);
}

#[derive(Debug, PartialEq)]
struct CanonicalSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved: BufferRevision,
    history: editxr_document::History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
}

fn canonical_snapshot(app: &super::super::EditorApp) -> CanonicalSnapshot {
    CanonicalSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved: app.editor_state.document.saved_revision(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
    }
}

fn pending_snapshot(client: &LspClient) -> (String, String, String) {
    (
        format!("{:?}", client.pending_hover),
        format!("{:?}", client.pending_symbols),
        format!("{:?}", client.pending_definition),
    )
}

fn flat_symbol(uri: &str, name: &str) -> String {
    format!(
        r#"{{"name":"{name}","kind":12,"location":{{"uri":"{uri}","range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":1}}}}}}}}"#
    )
}

fn pending_and_flat_controls(client: &mut LspClient, path: &Path, revision: BufferRevision) {
    let genuine = file_uri_for(path);
    client.active_uri = Some(genuine.clone());
    client.last_synced_revision = Some(revision);
    client.hover = Some(LspHoverCard {
        revision,
        row: 0,
        col_utf8: 0,
        col_utf16: 0,
        lines: vec!["seed hover".to_owned()],
    });
    let hover = client.hover.clone();
    // A foreign context response must not replace a seeded hover. An unrelated
    // request ID must leave the complete valid pending record untouched.
    client.pending_hover = Some(PendingHover {
        request_id: 71,
        uri: "file:///work/%FF.md".to_owned(),
        revision,
        row: 0,
        col_utf8: 0,
        col_utf16: 0,
        requested_at: Instant::now(),
    });
    client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":71,"result":{"contents":"foreign hover"}}"#,
        Some(path),
        revision,
        |_| None,
    );
    assert_eq!(
        client.hover, hover,
        "LURI-03: foreign pending hover published"
    );
    assert!(client.pending_hover.is_none());
    let valid_pending = PendingHover {
        request_id: 72,
        uri: genuine.clone(),
        revision,
        row: 0,
        col_utf8: 0,
        col_utf16: 0,
        requested_at: Instant::now(),
    };
    client.pending_hover = Some(valid_pending.clone());
    client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":999,"result":{"contents":"unrelated"}}"#,
        Some(path),
        revision,
        |_| None,
    );
    assert_eq!(
        format!("{:?}", client.pending_hover),
        format!("{:?}", Some(valid_pending))
    );
    client.handle_incoming_json(
        r#"{"jsonrpc":"2.0","id":72,"result":{"contents":"valid hover"}}"#,
        Some(path),
        revision,
        |_| None,
    );
    assert_eq!(client.hover.as_ref().unwrap().lines, vec!["valid hover"]);

    definition_controls(client, path, revision, &genuine);
    symbol_controls(client, path, revision, &genuine);
}

fn definition_controls(
    client: &mut LspClient,
    path: &Path,
    revision: BufferRevision,
    genuine: &str,
) {
    let seed_definition = LspDefinitionResult {
        revision,
        workspace_root: PathBuf::from("/work"),
        doc_path: path.to_path_buf(),
        targets: vec![LspDefinitionTarget {
            uri: "file:///work/seed.md".to_owned(),
            start_line: 0,
            start_char: 0,
            end_line: 0,
            end_char: 1,
        }],
    };
    client.definition_result = Some(seed_definition.clone());
    for (id, uri, server_generation, document_generation, request_revision) in [
        (
            91,
            "file:///work/%FF.md",
            client.server_generation,
            client.document_generation,
            revision,
        ),
        (
            92,
            genuine,
            client.server_generation + 1,
            client.document_generation,
            revision,
        ),
        (
            93,
            genuine,
            client.server_generation,
            client.document_generation + 1,
            revision,
        ),
        (
            94,
            genuine,
            client.server_generation,
            client.document_generation,
            BufferRevision::from_u64(revision.get() + 1),
        ),
    ] {
        client.pending_definition = Some(PendingDefinition {
            request_id: id,
            uri: uri.to_owned(),
            revision: request_revision,
            server_generation,
            document_generation,
            workspace_root: PathBuf::from("/work"),
            doc_path: path.to_path_buf(),
            requested_at: Instant::now(),
        });
        let response = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"uri":"file:///work/new.md","range":{{"start":{{"line":0,"character":0}},"end":{{"line":0,"character":1}}}}}}}}"#
        );
        client.handle_incoming_json(&response, Some(path), revision, |_| None);
        assert_eq!(
            client.definition_result,
            Some(seed_definition.clone()),
            "LURI-03: invalid pending definition context published"
        );
        assert!(client.pending_definition.is_none());
    }
    client.pending_definition = Some(PendingDefinition {
        request_id: 95,
        uri: genuine.to_owned(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        workspace_root: PathBuf::from("/work"),
        doc_path: path.to_path_buf(),
        requested_at: Instant::now(),
    });
    client.handle_incoming_json(r#"{"jsonrpc":"2.0","id":95,"result":{"uri":"file:///work/new.md","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}}}"#, Some(path), revision, |_| None);
    assert_eq!(
        client.definition_result.as_ref().unwrap().targets[0].uri,
        "file:///work/new.md"
    );
    assert!(client.pending_definition.is_none());
}

fn symbol_controls(client: &mut LspClient, path: &Path, revision: BufferRevision, genuine: &str) {
    let seed_result = LspSymbolsResult {
        revision,
        symbols: vec![LspSymbolEntry {
            name: "seed outline".to_owned(),
            kind: "Fn",
            depth: 1,
            line: 0,
            character: 0,
        }],
        truncated: false,
    };
    client.symbols_result = Some(seed_result.clone());
    for (id, uri, server_generation, document_generation, request_revision) in [
        (
            81,
            "file:///work/%FE.md",
            client.server_generation,
            client.document_generation,
            revision,
        ),
        (
            82,
            genuine,
            client.server_generation + 1,
            client.document_generation,
            revision,
        ),
        (
            83,
            genuine,
            client.server_generation,
            client.document_generation + 1,
            revision,
        ),
        (
            84,
            genuine,
            client.server_generation,
            client.document_generation,
            BufferRevision::from_u64(revision.get() + 1),
        ),
    ] {
        client.pending_symbols = Some(PendingSymbols {
            request_id: id,
            uri: uri.to_owned(),
            revision: request_revision,
            server_generation,
            document_generation,
            line_count: 1,
            requested_at: Instant::now(),
        });
        let response = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":[{}]}}"#,
            flat_symbol(genuine, "refused")
        );
        client.handle_incoming_json(&response, Some(path), revision, |_| None);
        assert_eq!(
            client.symbols_result,
            Some(seed_result.clone()),
            "LURI-03: invalid pending outline context published"
        );
        assert!(client.pending_symbols.is_none());
    }
    client.pending_symbols = Some(PendingSymbols {
        request_id: 85,
        uri: genuine.to_owned(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        line_count: 1,
        requested_at: Instant::now(),
    });
    let response = format!(
        r#"{{"jsonrpc":"2.0","id":85,"result":[{},{},{}]}}"#,
        flat_symbol("file:///work/%FF.md", "foreign"),
        flat_symbol("file:///work/%ef%bf%bd.md", "valid encoded"),
        flat_symbol("file:///work/\\ufffd.md", "valid escaped")
    );
    client.handle_incoming_json(&response, Some(path), revision, |_| None);
    let names: Vec<_> = client
        .symbols_result
        .as_ref()
        .unwrap()
        .symbols
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["valid encoded", "valid escaped"],
        "LURI-03: flat symbol URI filtering"
    );
    assert!(client.pending_symbols.is_none());
}
