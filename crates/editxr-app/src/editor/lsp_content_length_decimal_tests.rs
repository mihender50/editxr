//! Slice-local R1091-661-LCLD-01..03 witnesses (`r1091-661-lsp-content-length-unsigned-decimal`);
//! post-v1 #661, no feature catalog edits.

use std::io::{self, BufRead, Cursor, Read};

use super::super::tests::create_test_app;
use super::*;

struct TrackingBufReader<'a> {
    inner: Cursor<&'a [u8]>,
    header_end: u64,
    body_read_calls: usize,
    body_bytes_read: usize,
}

impl<'a> TrackingBufReader<'a> {
    fn new(wire: &'a [u8], header_end: usize) -> Self {
        Self {
            inner: Cursor::new(wire),
            header_end: header_end as u64,
            body_read_calls: 0,
            body_bytes_read: 0,
        }
    }

    fn position(&self) -> u64 {
        self.inner.position()
    }
}

impl Read for TrackingBufReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos_before = self.inner.position();
        if pos_before >= self.header_end {
            self.body_read_calls += 1;
        }
        let n = self.inner.read(buf)?;
        let pos_after = self.inner.position();
        if pos_after > self.header_end {
            let body_start = pos_before.max(self.header_end);
            self.body_bytes_read += usize::try_from(pos_after - body_start).unwrap_or(0);
        }
        Ok(n)
    }
}

impl BufRead for TrackingBufReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        let pos_before = self.inner.position();
        self.inner.consume(amt);
        let pos_after = self.inner.position();
        if pos_after > self.header_end {
            self.body_read_calls += 1;
            let body_start = pos_before.max(self.header_end);
            self.body_bytes_read += usize::try_from(pos_after - body_start).unwrap_or(0);
        }
    }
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

fn client_records(client: &LspClient) -> String {
    format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        client.state,
        client.desired_document,
        client.pending_sync,
        client.unsynced_revision,
        client.active_uri,
        client.opened_uri,
        client.pending_close_uri,
        client.last_synced_revision,
        client.next_request_id,
        client.pending_hover,
        client.pending_definition,
        client.definition_result,
        client.pending_symbols,
        client.symbols_result,
        client.diagnostics_revision,
        client.diagnostics,
        client.hover,
        client.sent_messages,
        client.server_generation,
        client.document_generation,
    )
}

fn assert_wire_refusal_preserves_editor_and_lsp_state() {
    let (mut app, _dir) = create_test_app("# café 界\nunchanged\n");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.clipboard.set_internal_buffer("clipboard-界");
    let _ = app.projection_mut();
    let before = canonical_snapshot(&app);
    let path = app.session.resolved_path().to_path_buf();
    let rev = app.editor_state.document.revision();
    let uri = file_uri_for(&path);
    app.lsp_client.active_uri = Some(uri.clone());
    app.lsp_client.pending_hover = Some(PendingHover {
        request_id: 91,
        uri: uri.clone(),
        revision: rev,
        row: 1,
        col_utf8: 2,
        col_utf16: 2,
        requested_at: Instant::now(),
    });
    app.lsp_client.pending_definition = Some(PendingDefinition {
        request_id: 92,
        uri: uri.clone(),
        revision: rev,
        server_generation: app.lsp_client.server_generation,
        document_generation: app.lsp_client.document_generation,
        workspace_root: path.parent().unwrap().to_path_buf(),
        doc_path: path.clone(),
        requested_at: Instant::now(),
    });
    let client_before = client_records(&app.lsp_client);

    let body = r#"{"jsonrpc":"2.0","id":91,"result":{"contents":"accepted hover"}}"#;
    let signed_wire = format!("Content-Length: +{}\r\n\r\n{body}", body.len());
    let status = app
        .lsp_client
        .handle_incoming_wire_frame(signed_wire.as_bytes(), Some(&path), rev, |_| None)
        .expect("plus-prefixed Content-Length must report a malformed-header status");
    assert!(
        status.starts_with("LSP rejected malformed header:"),
        "expected malformed header status for +length, got {status:?}"
    );
    assert_eq!(client_records(&app.lsp_client), client_before);
    assert_eq!(canonical_snapshot(&app), before);

    // Equivalent unsigned decimal Content-Length frame succeeds and delivers the pending hover.
    let valid_wire = encode_lsp_frame(body).expect("encode valid frame");
    let ok_status =
        app.lsp_client
            .handle_incoming_wire_frame(&valid_wire, Some(&path), rev, |_| {
                Some("unchanged".into())
            });
    assert_eq!(ok_status, None);
    assert!(app.lsp_client.pending_hover.is_none());
    assert_eq!(
        app.lsp_client.hover.as_ref().unwrap().lines,
        vec!["accepted hover"]
    );
    assert_eq!(canonical_snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::read_lsp_frame (M-CLD-PARSE removing the digit-only guard and relying on usize::parse causes lsp_cld_01_plus_length_is_refused_before_body_read to accept "+2" and consume body bytes instead of returning MalformedHeader).
// traceability: untraced - post-v1 #661 R1091-661-LCLD-01 Content-Length values containing any nondigit after trimming (including +2, +0, -2, empty, fraction, exponent, internal whitespace, and non-ASCII digits) return MalformedHeader before reading payload bytes.
#[test]
fn lsp_cld_01_plus_length_is_refused_before_body_read() {
    // Specific unchanged-main semantic RED cases: leading '+' accepted by usize::parse.
    for plus_header in [
        "Content-Length: +2\r\n\r\n",
        "Content-Length: +0\r\n\r\n",
        " content-length : \t+2 \t\r\nX-Extra: ok\r\n\r\n",
        "Content-Length: +002\r\n\r\n",
    ] {
        let mut wire = plus_header.as_bytes().to_vec();
        wire.extend_from_slice(b"{}");
        wire.extend(encode_lsp_frame("[]").unwrap());

        let mut cursor = Cursor::new(wire.as_slice());
        assert!(
            matches!(
                read_lsp_frame(&mut cursor),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "R1091-661-LCLD-01 must refuse signed Content-Length header {plus_header:?}"
        );
        assert!(
            cursor.position() <= plus_header.len() as u64,
            "R1091-661-LCLD-01 must stop before consuming body bytes on {plus_header:?}"
        );

        let mut tracker = TrackingBufReader::new(&wire, plus_header.len());
        assert!(matches!(
            read_lsp_frame(&mut tracker),
            Err(LspFrameError::MalformedHeader(_))
        ));
        assert_eq!(
            (tracker.body_read_calls, tracker.body_bytes_read),
            (0, 0),
            "TrackingBufReader must observe zero body reads on {plus_header:?}"
        );
        assert!(tracker.position() <= plus_header.len() as u64);
    }

    // Nondigit controls (already rejected by main or covered by the digit-only guard).
    for bad_token in [
        "-2", "-0", "", "   \t  ", "2.0", "2e1", "2E1", "1 2", "1\t2", "1_0", "0x2", "+ 2", "2+",
        "2a", "２", "٢",
    ] {
        let header = format!("Content-Length: {bad_token}\r\n\r\n");
        let mut wire = header.as_bytes().to_vec();
        wire.extend_from_slice(b"{}");
        let mut tracker = TrackingBufReader::new(&wire, header.len());
        assert!(
            matches!(
                read_lsp_frame(&mut tracker),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "nondigit token {bad_token:?} must return MalformedHeader"
        );
        assert_eq!((tracker.body_read_calls, tracker.body_bytes_read), (0, 0));
    }

    assert_wire_refusal_preserves_editor_and_lsp_state();
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::read_lsp_frame (M-CLD-CAP omitting the len > MAX_LSP_FRAME_BYTES check causes lsp_cld_02_decimal_zero_leading_zero_and_overflow_controls to fail its OversizedFrame assertion).
// traceability: untraced - post-v1 #661 R1091-661-LCLD-02 all-ASCII-digit Content-Length values preserve zero, leading zeros, usize overflow MalformedHeader refusal, MAX_LSP_FRAME_BYTES exact/oversized checks, and MAX_LSP_HEADER_BYTES exact/oversized checks.
#[test]
fn lsp_cld_02_decimal_zero_leading_zero_and_overflow_controls() {
    // Zero and leading-zero valid frames leave an adjacent frame intact.
    for (raw_len, body) in [("0", ""), ("000", ""), ("02", "{}"), (" \t0002\t ", "{}")] {
        let first = format!("Content-Length: {raw_len}\r\n\r\n{body}");
        let mut wire = first.as_bytes().to_vec();
        wire.extend(encode_lsp_frame("[]").unwrap());
        let mut cursor = Cursor::new(wire.as_slice());
        assert_eq!(read_lsp_frame(&mut cursor), Ok(Some(body.to_owned())));
        assert_eq!(cursor.position(), first.len() as u64);
        assert_eq!(read_lsp_frame(&mut cursor), Ok(Some("[]".to_owned())));
        assert_eq!(read_lsp_frame(&mut cursor), Ok(None));
    }

    // Huge all-digit overflow values fail conversion with MalformedHeader before reading body bytes.
    let overflow_1 = format!("{}0", usize::MAX);
    let overflow_2 = "9999999999999999999999999999999999999999";
    for huge in [overflow_1.as_str(), overflow_2] {
        let header = format!("Content-Length: {huge}\r\n\r\n");
        let mut wire = header.as_bytes().to_vec();
        wire.extend_from_slice(b"{}");
        let mut tracker = TrackingBufReader::new(&wire, header.len());
        assert!(
            matches!(
                read_lsp_frame(&mut tracker),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "overflow digit token {huge:?} must return MalformedHeader"
        );
        assert_eq!((tracker.body_read_calls, tracker.body_bytes_read), (0, 0));
    }

    // Exact and over MAX_LSP_FRAME_BYTES boundaries (including leading-zero oversized token).
    for valid_size in [MAX_LSP_FRAME_BYTES - 1, MAX_LSP_FRAME_BYTES] {
        let body = "a".repeat(valid_size);
        let wire = format!("Content-Length: 0{valid_size}\r\n\r\n{body}");
        let mut cursor = Cursor::new(wire.as_bytes());
        assert_eq!(read_lsp_frame(&mut cursor), Ok(Some(body)));
    }
    let over_frame = MAX_LSP_FRAME_BYTES + 1;
    for raw_over in [format!("{over_frame}"), format!("00{over_frame}")] {
        let header = format!("Content-Length: {raw_over}\r\n\r\n");
        let mut wire = header.as_bytes().to_vec();
        wire.extend_from_slice(b"{}");
        let mut tracker = TrackingBufReader::new(&wire, header.len());
        assert_eq!(
            read_lsp_frame(&mut tracker),
            Err(LspFrameError::OversizedFrame {
                len: over_frame,
                max: MAX_LSP_FRAME_BYTES,
            }),
            "MAX_LSP_FRAME_BYTES + 1 ({raw_over}) must return OversizedFrame"
        );
        assert_eq!((tracker.body_read_calls, tracker.body_bytes_read), (0, 0));
    }

    // Exact and over MAX_LSP_HEADER_BYTES boundaries.
    let prefix = "Content-Length: 02\r\nX-Pad: ";
    for total_hdr in [
        MAX_LSP_HEADER_BYTES - 1,
        MAX_LSP_HEADER_BYTES,
        MAX_LSP_HEADER_BYTES + 1,
    ] {
        let pad_len = total_hdr - prefix.len() - 4;
        let wire = format!("{prefix}{}\r\n\r\n{{}}", "p".repeat(pad_len));
        let mut cursor = Cursor::new(wire.as_bytes());
        if total_hdr <= MAX_LSP_HEADER_BYTES {
            assert_eq!(read_lsp_frame(&mut cursor), Ok(Some("{}".to_owned())));
        } else {
            assert!(matches!(
                read_lsp_frame(&mut cursor),
                Err(LspFrameError::MalformedHeader(_))
            ));
        }
    }
}

// mutant: crates/editxr-app/src/editor/lsp_client.rs::read_lsp_frame (M-CLD-CONFLICT allowing conflicting duplicate Content-Length values causes lsp_cld_03_concatenated_frames_and_duplicate_header_controls to accept conflicting Content-Length headers instead of returning MalformedHeader).
// traceability: untraced - post-v1 #661 R1091-661-LCLD-03 concatenated valid frames consume exact declared bytes of each frame, preserve header case/whitespace/unknown-header and equal duplicate-length behaviors, and refuse conflicting or signed duplicate Content-Length headers before reading payload bytes.
#[test]
fn lsp_cld_03_concatenated_frames_and_duplicate_header_controls() {
    // 1. Concatenated valid frames (digit-only, leading zero, zero-length, case/whitespace, unknown header).
    let frame1 = "Content-Length: 2\r\n\r\n{}";
    let frame2 = " content-length : \t000 \t\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n";
    let frame3 = "CONTENT-LENGTH: 0006\r\nX-Unknown: keep\r\n\r\n\"界a\"";
    let combined = format!("{frame1}{frame2}{frame3}");
    let mut cursor = Cursor::new(combined.as_bytes());

    assert_eq!(read_lsp_frame(&mut cursor), Ok(Some("{}".to_owned())));
    assert_eq!(cursor.position(), frame1.len() as u64);

    assert_eq!(read_lsp_frame(&mut cursor), Ok(Some(String::new())));
    assert_eq!(cursor.position(), (frame1.len() + frame2.len()) as u64);

    assert_eq!(read_lsp_frame(&mut cursor), Ok(Some("\"界a\"".to_owned())));
    assert_eq!(cursor.position(), combined.len() as u64);
    assert_eq!(read_lsp_frame(&mut cursor), Ok(None));

    // 2. Equal duplicate Content-Length headers (including leading zeros) succeed and leave following frame intact.
    for dup_ok in [
        "Content-Length: 2\r\ncontent-length: 02\r\n\r\n{}",
        "Content-Length: 002\r\nCONTENT-LENGTH: 2\r\nX-Other: 1\r\n\r\n{}",
    ] {
        let mut wire = dup_ok.as_bytes().to_vec();
        wire.extend(encode_lsp_frame("[]").unwrap());
        let mut reader = Cursor::new(wire.as_slice());
        assert_eq!(read_lsp_frame(&mut reader), Ok(Some("{}".to_owned())));
        assert_eq!(reader.position(), dup_ok.len() as u64);
        assert_eq!(read_lsp_frame(&mut reader), Ok(Some("[]".to_owned())));
        assert_eq!(read_lsp_frame(&mut reader), Ok(None));
    }

    // 3. Conflicting duplicate Content-Length headers and signed duplicate headers fail before reading body bytes.
    for bad_dup_header in [
        "Content-Length: 2\r\nContent-Length: 3\r\n\r\n",
        "Content-Length: 03\r\ncontent-length: 2\r\n\r\n",
        "Content-Length: 0\r\nContent-Length: 2\r\n\r\n",
        "Content-Length: 2\r\nContent-Length: +2\r\n\r\n",
        "Content-Length: +2\r\nContent-Length: 2\r\n\r\n",
    ] {
        let mut wire = bad_dup_header.as_bytes().to_vec();
        wire.extend_from_slice(b"{}[]");
        let mut tracker = TrackingBufReader::new(&wire, bad_dup_header.len());
        assert!(
            matches!(
                read_lsp_frame(&mut tracker),
                Err(LspFrameError::MalformedHeader(_))
            ),
            "conflicting or signed duplicate header {bad_dup_header:?} must return MalformedHeader"
        );
        assert_eq!(
            (tracker.body_read_calls, tracker.body_bytes_read),
            (0, 0),
            "conflicting duplicate header {bad_dup_header:?} must not consume body bytes"
        );
        assert!(tracker.position() <= bad_dup_header.len() as u64);
    }
}
