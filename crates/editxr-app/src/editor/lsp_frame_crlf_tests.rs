//! Slice-local LCR-01..03 witnesses; post-v1 #661, no feature catalog edits.
use super::super::tests::create_test_app;
use super::*;

fn malformed_headers() -> Vec<&'static [u8]> {
    vec![
        b"Content-Length: 2\n\n",
        b"Content-Length: 2\n\r\n",
        b"Content-Length: 2\r\n\n",
        b"Content-Length: 2\r\r\n\r\n",
        b"Content-Length: 2\r\n\r\r\n",
        b"Content-Length: 2\r\nX-Test: a\rb\r\n\r\n",
        b"Content-Length\r: 2\r\n\r\n",
        b"Content-Length: 2\r\nX-Test: a\n\r\n",
    ]
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: editxr_document::History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
    projection: String,
}

fn canonical_snapshot(app: &super::super::EditorApp) -> CanonicalSnapshot {
    CanonicalSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        projection: format!("{:?}", app.projection_cache),
    }
}

fn seed_pending_requests(
    client: &mut LspClient,
    path: &Path,
    uri: String,
    revision: BufferRevision,
) {
    client.pending_definition = Some(PendingDefinition {
        request_id: 72,
        uri: uri.clone(),
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        workspace_root: path.parent().unwrap().to_path_buf(),
        doc_path: path.to_path_buf(),
        requested_at: Instant::now(),
    });
    client.pending_symbols = Some(PendingSymbols {
        request_id: 73,
        uri,
        revision,
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        line_count: 3,
        requested_at: Instant::now(),
    });
}

fn client_records(client: &LspClient) -> String {
    format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        client.state, client.desired_document, client.pending_sync, client.unsynced_revision,
        client.active_uri, client.opened_uri, client.pending_close_uri, client.last_synced_revision,
        client.next_request_id, client.pending_hover, client.pending_definition,
        client.definition_result, client.pending_symbols, client.symbols_result,
        client.diagnostics_revision, client.diagnostics, client.hover, client.sent_messages,
        client.server_generation, client.document_generation,
    )
}

// traceability: untraced - post-v1 #661 slice-local LCR-01 exact CRLF framing contract
// mutant: M-TRIM restores normalization; M-SEPARATOR accepts an LF-only blank line.
#[test]
fn lcr_01_noncanonical_terminators_refused_before_body() {
    for header in malformed_headers() {
        let mut wire = header.to_vec();
        wire.extend_from_slice(b"{}");
        wire.extend(encode_lsp_frame("[]").unwrap());
        let mut reader = Cursor::new(wire);
        assert!(
            matches!(
                read_lsp_frame(&mut reader),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "LCR-01 must refuse noncanonical header {header:?}"
        );
        assert!(
            reader.position() <= header.len() as u64,
            "LCR-01 consumed body bytes"
        );
    }
}

// traceability: untraced - post-v1 #661 slice-local LCR-02 canonical framing compatibility controls
// mutant: M-CONSUME reads one extra body byte, damaging the adjacent frame.
#[test]
fn lcr_02_valid_frames_and_byte_bounds_preserved() {
    for header in [
        "Content-Length: 2\r\n\r\n",
        " content-length : \t2 \t\r\nX-Unknown: value\r\n\r\n",
        "CONTENT-LENGTH: 02\r\nContent-Length: 2\r\n\r\n",
    ] {
        let first = format!("{header}{{}}");
        let mut wire = first.as_bytes().to_vec();
        wire.extend(encode_lsp_frame("[]").unwrap());
        let mut reader = Cursor::new(wire);
        assert_eq!(read_lsp_frame(&mut reader), Ok(Some("{}".into())));
        assert_eq!(
            reader.position(),
            first.len() as u64,
            "LCR-02 exact body boundary"
        );
        assert_eq!(read_lsp_frame(&mut reader), Ok(Some("[]".into())));
        assert_eq!(read_lsp_frame(&mut reader), Ok(None));
    }
    let mut conflicting = Cursor::new(b"Content-Length: 2\r\nContent-Length: 3\r\n\r\n{}");
    assert!(matches!(
        read_lsp_frame(&mut conflicting),
        Err(LspFrameError::MalformedHeader(_))
    ));
    for size in [
        MAX_LSP_FRAME_BYTES - 1,
        MAX_LSP_FRAME_BYTES,
        MAX_LSP_FRAME_BYTES + 1,
    ] {
        let body = "x".repeat(size);
        let mut reader = Cursor::new(format!("Content-Length: {size}\r\n\r\n{body}"));
        let result = read_lsp_frame(&mut reader);
        if size <= MAX_LSP_FRAME_BYTES {
            assert_eq!(result, Ok(Some(body)));
        } else {
            assert_eq!(
                result,
                Err(LspFrameError::OversizedFrame {
                    len: size,
                    max: MAX_LSP_FRAME_BYTES
                })
            );
        }
    }
    for size in [
        MAX_LSP_HEADER_BYTES - 1,
        MAX_LSP_HEADER_BYTES,
        MAX_LSP_HEADER_BYTES + 1,
    ] {
        let prefix = "Content-Length: 2\r\nX-Pad: ";
        let wire = format!(
            "{prefix}{}\r\n\r\n{{}}",
            "x".repeat(size - prefix.len() - 4)
        );
        let mut reader = Cursor::new(wire);
        let result = read_lsp_frame(&mut reader);
        if size <= MAX_LSP_HEADER_BYTES {
            assert_eq!(result, Ok(Some("{}".into())));
        } else {
            assert!(matches!(result, Err(LspFrameError::MalformedHeader(_))));
        }
    }
}

// traceability: untraced - post-v1 #661 slice-local LCR-03 wire rejection preserves canonical state
// mutant: M-TRIM allows a malformed wire frame to reach JSON dispatch instead of refusal.
#[test]
fn lcr_03_wire_refusal_preserves_state_and_eof() {
    let (mut app, _dir) = create_test_app("# café\nunchanged\n");
    app.handle_key("X");
    assert!(app.editor_state.document.revision().get() > 0);
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.clipboard.set_internal_buffer("clipboard sentinel");
    let _ = app.projection_mut();
    assert!(app.projection_cache.is_some());
    let before = canonical_snapshot(&app);
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let uri = file_uri_for(&path);
    app.lsp_client.active_uri = Some(uri.clone());
    app.lsp_client.pending_hover = Some(PendingHover {
        request_id: 71,
        uri: uri.clone(),
        revision: rev,
        row: 1,
        col_utf8: 2,
        col_utf16: 2,
        requested_at: Instant::now(),
    });
    app.lsp_client.pending_sync = Some(PendingDocumentSync {
        uri: uri.clone(),
        revision: rev,
        text: String::from_utf8(app.document_bytes()).unwrap(),
    });
    seed_pending_requests(&mut app.lsp_client, &path, uri, rev);
    app.lsp_client.inject_diagnostics_for_test(
        rev,
        vec![LspDiagnostic {
            line: 1,
            col_utf8: 2,
            col_utf16: 2,
            severity: 2,
            message: "retained diagnostic".into(),
        }],
    );
    let body = r#"{"jsonr\u0070c":"2.0","id":71,"result":{"contents":"new hover"}}"#;
    let wire = format!("Content-Length: {}\n\n{body}", body.len());
    let client_before = client_records(&app.lsp_client);
    let status = app
        .lsp_client
        .handle_incoming_wire_frame(wire.as_bytes(), Some(&path), rev, |_| None)
        .expect("LCR-03 malformed wire produces a local diagnostic");
    assert!(
        status.starts_with("LSP rejected malformed header:"),
        "LCR-03 refusal: {status}"
    );
    assert!(status.len() <= "LSP rejected malformed header: ".len() + 120);
    assert!(!status.chars().any(char::is_control));
    assert_eq!(client_records(&app.lsp_client), client_before);
    assert_eq!(canonical_snapshot(&app), before);
    let accepted = app.lsp_client.handle_incoming_wire_frame(
        &encode_lsp_frame(body).unwrap(),
        Some(&path),
        rev,
        |_| Some("unchanged".into()),
    );
    assert_eq!(accepted, None, "canonical hover response needs no status");
    assert!(app.lsp_client.pending_hover.is_none());
    assert_eq!(
        app.lsp_client.hover.as_ref().unwrap().lines,
        vec!["new hover"]
    );
    assert_eq!(read_lsp_frame(&mut Cursor::new(b"")), Ok(None));
    for partial in [
        b"Content-Length: 2".as_slice(),
        b"Content-Length: 2\r",
        b"Content-Length: 2\r\n",
    ] {
        assert!(
            matches!(
                read_lsp_frame(&mut Cursor::new(partial)),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "LCR-03 partial EOF {partial:?}"
        );
    }
}
