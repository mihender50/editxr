//! Slice-local R1086-661-LENV-01..03: the top-level LSP JSON-RPC envelope is validated once, right after parsing and before any
//! dispatch. Genuine pending identities (a real `request_hover`, an initialize state, pending definition/outline records), the
//! real `handle_incoming_json` entry point and the client's own outbox log; no alternative validator, no live server.
use super::*;
use std::cell::Cell;

const URI: &str = "file:///env.md";
const REPLY_NOTICE: &str = "LSP rejected ambiguous JSON-RPC envelope";

fn feed(client: &mut LspClient, raw: &str) -> Option<String> {
    client.handle_incoming_json(
        raw,
        Some(Path::new("/env.md")),
        BufferRevision::default(),
        |row| (row == 0).then(|| "a😀bc".to_owned()),
    )
}

/// A ready client that already holds one diagnostic projection (seeded through the real notification path).
fn ready() -> LspClient {
    let mut client = LspClient::new();
    client.state = LspSessionState::Ready;
    client.active_uri = Some(URI.to_owned());
    client.opened_uri = Some(URI.to_owned());
    client.last_synced_revision = Some(BufferRevision::default());
    let seeded = feed(&mut client, &publish_diagnostics_json("seed", None));
    assert!(seeded.is_some(), "the seed notification must publish");
    assert_eq!(client.diagnostics[0].message, "seed");
    client
}

fn publish_diagnostics_json(message: &str, id: Option<&str>) -> String {
    let id = id.map_or(String::new(), |id| format!(r#""id":{id},"#));
    format!(
        r#"{{"jsonrpc":"2.0",{id}"method":"textDocument/publishDiagnostics","params":{{"uri":"{URI}","version":0,"diagnostics":[{{"range":{{"start":{{"line":0,"character":1}}}},"severity":2,"message":"{message}"}}]}}}}"#
    )
}

/// A ready client with a genuine pending hover (the id comes from the real request path).
fn with_hover() -> (LspClient, u64) {
    let mut client = ready();
    let id = client
        .request_hover(
            Some(Path::new("/env.md")),
            BufferRevision::default(),
            0,
            0,
            "a😀bc",
        )
        .expect("a ready client sends a hover request");
    assert_eq!(
        client.pending_hover.as_ref().map(|p| p.request_id),
        Some(id)
    );
    (client, id)
}

fn hover_reply(id: u64, extra: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"contents":"docs"}}{extra}}}"#)
}

/// The observable state a refused envelope must leave alone.
fn observable(client: &LspClient) -> String {
    format!(
        "{:?}",
        (
            &client.state,
            &client.pending_hover,
            &client.pending_definition,
            &client.pending_symbols,
            &client.definition_result,
            &client.symbols_result,
            &client.hover,
            &client.diagnostics,
            client.diagnostics_revision,
            &client.sent_messages,
            client.definition_supported,
            client.symbols_supported,
        )
    )
}

fn assert_refused(client: &mut LspClient, raw: &str, what: &str) {
    let before = observable(client);
    let notice = feed(client, raw);
    assert_eq!(notice.as_deref(), Some(REPLY_NOTICE), "{what}: {raw}");
    assert_eq!(client.last_status.as_deref(), Some(REPLY_NOTICE), "{what}");
    assert_eq!(
        observable(client),
        before,
        "{what}: refused envelope changed state: {raw}"
    );
}

fn pending_definition(client: &mut LspClient) -> u64 {
    let id = client.alloc_request_id();
    client.pending_definition = Some(PendingDefinition {
        request_id: id,
        uri: URI.to_owned(),
        revision: BufferRevision::default(),
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        workspace_root: PathBuf::from("/"),
        doc_path: PathBuf::from("/env.md"),
        requested_at: Instant::now(),
    });
    id
}

fn pending_symbols(client: &mut LspClient) -> u64 {
    let id = client.alloc_request_id();
    client.pending_symbols = Some(PendingSymbols {
        request_id: id,
        uri: URI.to_owned(),
        revision: BufferRevision::default(),
        server_generation: client.server_generation,
        document_generation: client.document_generation,
        line_count: 1,
        requested_at: Instant::now(),
    });
    id
}

// R1086-661-LENV-01: a missing, wrong-type or wrong-value jsonrpc is refused before any dispatch.
// traceability: untraced - r1086-661 LENV-01 (#661): a wrong or missing jsonrpc is refused before dispatch; the pending identity survives
#[test]
fn lsp_env_01_invalid_version_does_not_consume_hover() {
    for (label, version) in [
        ("1.0", r#""jsonrpc":"1.0","#),
        ("missing", ""),
        ("number", r#""jsonrpc":2.0,"#),
        ("null", r#""jsonrpc":null,"#),
        ("padded", r#""jsonrpc":"2.0 ","#),
        ("array", r#""jsonrpc":["2.0"],"#),
    ] {
        let (mut client, id) = with_hover();
        let raw = format!(r#"{{{version}"id":{id},"result":{{"contents":"docs"}}}}"#);
        assert_refused(&mut client, &raw, label);
        assert!(client.hover.is_none(), "{label}: no hover may be published");
        // the pending identity is intact: a later unambiguous reply completes that same hover
        assert!(feed(&mut client, &hover_reply(id, "")).is_none());
        assert!(
            client.hover.is_some(),
            "{label}: the same pending hover completes afterwards"
        );
        assert!(client.pending_hover.is_none());
    }
    // the initialize identity is protected the same way
    let mut client = LspClient::new();
    client.state = LspSessionState::Initializing {
        init_request_id: 7,
        started_at: Instant::now(),
    };
    assert_refused(
        &mut client,
        r#"{"jsonrpc":"1.0","id":7,"result":{"capabilities":{}}}"#,
        "initialize",
    );
    assert!(matches!(
        client.state,
        LspSessionState::Initializing {
            init_request_id: 7,
            ..
        }
    ));
    assert!(feed(
        &mut client,
        r#"{"jsonrpc":"2.0","id":7,"result":{"capabilities":{}}}"#
    )
    .is_none());
    assert!(
        !matches!(client.state, LspSessionState::Initializing { .. }),
        "a valid reply still initializes"
    );
}

// R1086-661-LENV-01: a repeated decoded routing key (including escaped spellings) is refused.
// traceability: untraced - r1086-661 LENV-01 (#661): a repeated decoded routing key (escaped spellings included) is refused
#[test]
fn lsp_env_02_decoded_duplicate_key_is_rejected() {
    let (mut client, id) = with_hover();
    let cases = [
        (
            "result twice",
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"result":null,"result":{{"contents":"docs"}}}}"#
            ),
        ),
        (
            "escaped result",
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"result":null,"result":{{"contents":"docs"}}}}"#
            ),
        ),
        (
            "id twice",
            format!(
                r#"{{"jsonrpc":"2.0","id":{},"id":{id},"result":{{"contents":"docs"}}}}"#,
                id + 90
            ),
        ),
        (
            "escaped id",
            format!(
                r#"{{"jsonrpc":"2.0","id":{},"id":{id},"result":{{"contents":"docs"}}}}"#,
                id + 90
            ),
        ),
        (
            "jsonrpc twice",
            format!(
                r#"{{"jsonrpc":"2.0","jsonrpc":"2.0","id":{id},"result":{{"contents":"docs"}}}}"#
            ),
        ),
        (
            "escaped jsonrpc",
            format!(
                r#"{{"jsonrpc":"2.0","jsonrpc":"2.0","id":{id},"result":{{"contents":"docs"}}}}"#
            ),
        ),
        (
            "error twice",
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"error":{{"message":"a"}},"error":{{"message":"b"}}}}"#
            ),
        ),
        (
            "method twice",
            r#"{"jsonrpc":"2.0","method":"$/progress","method":"textDocument/publishDiagnostics"}"#
                .to_owned(),
        ),
        (
            "params twice",
            r#"{"jsonrpc":"2.0","method":"$/progress","params":{},"params":{}}"#.to_owned(),
        ),
        (
            "request id twice",
            r#"{"jsonrpc":"2.0","id":"a","id":"b","method":"workspace/applyEdit","params":{}}"#
                .to_owned(),
        ),
        (
            "notification params twice",
            format!(
                r#"{{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{{"uri":"{URI}","version":0,"diagnostics":[]}},"params":{{"uri":"{URI}","version":0,"diagnostics":[{{"range":{{"start":{{"line":0,"character":1}}}},"message":"evil"}}]}}}}"#
            ),
        ),
    ];
    for (label, raw) in &cases {
        assert_refused(&mut client, raw, label);
    }
    assert!(client.hover.is_none());
    assert_eq!(
        client.diagnostics[0].message, "seed",
        "the seeded projection survives every refusal"
    );
    assert_eq!(
        client.sent_messages.len(),
        1,
        "only the hover request was ever sent: no reply to a refused envelope"
    );
    assert!(feed(&mut client, &hover_reply(id, "")).is_none());
    assert!(client.hover.is_some(), "the pending hover still completes");
}

// R1086-661-LENV-02: an ambiguous shape is refused without consuming pending initialize/hover/definition/symbol work.
// traceability: untraced - r1086-661 LENV-02 (#661): an ambiguous result/error/method shape consumes no pending work and projects nothing
#[test]
fn lsp_env_03_ambiguous_shape_preserves_pending_and_projections() {
    let (mut client, hover_id) = with_hover();
    client.definition_supported = true;
    client.symbols_supported = true;
    let def_id = pending_definition(&mut client);
    let sym_id = pending_symbols(&mut client);
    let mut shapes: Vec<(String, String)> = Vec::new();
    for id in [hover_id, def_id, sym_id] {
        shapes.push((format!("result+error {id}"), format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"contents":"docs"}},"error":{{"message":"x"}}}}"#)));
        shapes.push((
            format!("neither {id}"),
            format!(r#"{{"jsonrpc":"2.0","id":{id}}}"#),
        ));
        shapes.push((format!("method+result {id}"), format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"$/progress","result":{{"contents":"docs"}}}}"#)));
        shapes.push((
            format!("method+error {id}"),
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"$/progress","error":{{"message":"x"}}}}"#
            ),
        ));
        shapes.push((
            format!("null method {id}"),
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":null,"result":{{"contents":"docs"}}}}"#
            ),
        ));
        shapes.push((
            format!("numeric method {id}"),
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":7,"result":{{"contents":"docs"}}}}"#),
        ));
    }
    for (label, raw) in [
        (
            "object method",
            r#"{"jsonrpc":"2.0","method":{"x":1},"params":{}}"#,
        ),
        (
            "array method",
            r#"{"jsonrpc":"2.0","method":["$/progress"]}"#,
        ),
        ("null root", "null"),
        ("array root", r#"[{"jsonrpc":"2.0","id":1,"result":1}]"#),
        ("string root", r#""jsonrpc""#),
        ("number root", "7"),
        ("bool root", "true"),
        ("empty object", "{}"),
        ("version only", r#"{"jsonrpc":"2.0"}"#),
    ] {
        shapes.push((label.to_owned(), raw.to_owned()));
    }
    for (label, raw) in &shapes {
        assert_refused(&mut client, raw, label);
    }
    assert!(
        client.pending_hover.is_some()
            && client.pending_definition.is_some()
            && client.pending_symbols.is_some()
    );
    // a later unambiguous reply still completes each identity
    assert!(feed(&mut client, &hover_reply(hover_id, "")).is_none());
    assert!(client.hover.is_some());
    assert!(feed(
        &mut client,
        &format!(r#"{{"jsonrpc":"2.0","id":{def_id},"result":null}}"#)
    )
    .is_some());
    assert!(client.pending_definition.is_none());
    assert!(
        feed(
            &mut client,
            &format!(r#"{{"jsonrpc":"2.0","id":{sym_id},"result":[]}}"#)
        )
        .is_some()
            || client.pending_symbols.is_none()
    );
    assert!(client.pending_symbols.is_none());
}

// R1086-661-LENV-03 controls: well-formed traffic keeps its identity joins, quiet notifications and the read-only refusal.
// traceability: untraced - r1086-661 LENV-03 (#661): well-formed notifications, replies and read-only request refusals are unchanged; an id-bearing publishDiagnostics is a request
#[test]
fn lsp_env_04_valid_notification_and_readonly_request_controls() {
    let (mut client, id) = with_hover();
    // an id-less notification stays quiet and leaves the status line alone
    let status = client.last_status.clone();
    assert!(feed(
        &mut client,
        r#"{"jsonrpc":"2.0","method":"$/progress","params":{"token":1,"value":{"kind":"begin"}}}"#
    )
    .is_none());
    assert_eq!(client.last_status, status);
    // a well-formed publishDiagnostics notification publishes
    assert!(feed(&mut client, &publish_diagnostics_json("fresh", None)).is_some());
    assert_eq!(client.diagnostics[0].message, "fresh");
    // a string-id server request keeps the -32601 read-only refusal and the notice
    let sent_before = client.sent_messages.len();
    let notice = feed(
        &mut client,
        r#"{"jsonrpc":"2.0","id":"r1","method":"workspace/applyEdit","params":{}}"#,
    );
    assert_eq!(
        notice.as_deref(),
        Some("LSP refused server-initiated workspace/applyEdit (read-only client)")
    );
    assert_eq!(client.sent_messages.len(), sent_before + 1);
    let reply = JsonValue::parse(client.sent_messages.last().unwrap()).unwrap();
    assert_eq!(reply.get("id").and_then(JsonValue::as_str), Some("r1"));
    assert_eq!(
        reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );
    // a publishDiagnostics message carrying an id is a REQUEST, not a notification: refused, nothing published
    let before = client.diagnostics.clone();
    let sent_before = client.sent_messages.len();
    let notice = feed(
        &mut client,
        &publish_diagnostics_json("smuggled", Some("42")),
    );
    assert_eq!(
        notice.as_deref(),
        Some("LSP refused server-initiated textDocument/publishDiagnostics (read-only client)")
    );
    assert_eq!(
        client.diagnostics, before,
        "an id-bearing publishDiagnostics must not publish"
    );
    assert_eq!(client.sent_messages.len(), sent_before + 1);
    let reply = JsonValue::parse(client.sent_messages.last().unwrap()).unwrap();
    assert_eq!(reply.get("id").and_then(JsonValue::as_u64), Some(42));
    assert_eq!(
        reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );
    // unknown unique extension fields, nested extension objects and nested repeated keys stay opaque
    let reply = hover_reply(
        id,
        r#","x-ext":{"result":1,"result":2,"id":3,"id":4,"jsonrpc":"1.0"},"extra":[1,2]"#,
    );
    assert!(feed(&mut client, &reply).is_none());
    assert!(
        client.hover.is_some(),
        "a valid reply with extension data completes the pending hover"
    );
    // a valid error reply is still an error reply (handled, not refused as an envelope)
    let hover_before = client.hover.clone();
    let id2 = client
        .request_hover(
            Some(Path::new("/env.md")),
            BufferRevision::default(),
            0,
            0,
            "a😀bc",
        )
        .unwrap();
    let handled = Cell::new(false);
    let notice = feed(
        &mut client,
        &format!(
            r#"{{"jsonrpc":"2.0","id":{id2},"error":{{"code":-32803,"message":"no hover"}}}}"#
        ),
    );
    handled.set(notice.as_deref() != Some(REPLY_NOTICE));
    assert!(
        handled.get(),
        "a valid error reply is not an ambiguous envelope"
    );
    assert!(
        client.pending_hover.is_none(),
        "the error reply consumed its own pending hover"
    );
    assert_eq!(client.hover, hover_before);
}
