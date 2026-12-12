//! Conformance tests for MCP stdio NDJSON framing (ADR-044, 063-mcp-stdio-ndjson, #1265).
//!
//! Covers R-MCP-001..R-MCP-009 and S-MCP-01..S-MCP-07 across `LineDecoder`, `encode_line`,
//! `StdioTransport`, `McpServer` notification silence, and `LocalTransport` isolation.

use editxr_ipc::frame;
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::ndjson::{encode_line, LineDecoder, NdjsonError};
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::transport::{
    LocalTransport, McpHandler, McpTransport, StdioTransport, StdioTransportError, TransportError,
};
use editxr_ipc::{AgentRole, CapabilityPolicy, McpServer};

struct StaticReplyHandler {
    reply: Option<String>,
    calls: usize,
}

impl McpHandler for StaticReplyHandler {
    fn handle(&mut self, _request: &str) -> Option<String> {
        self.calls += 1;
        self.reply.clone()
    }
}

fn read_only_server() -> McpServer<InMemoryControlService> {
    let svc = InMemoryControlService::new("# Heading\n\nBody.\n", Some("/ws".into()));
    McpServer::with_policy(svc, CapabilityPolicy::for_role(AgentRole::ReadOnly))
}

// traceability: untraced #1265 - R-MCP-001/R-MCP-003 S-MCP-01 NDJSON initialize, notifications/initialized, and tools/list exchange over StdioTransport (manifest edit deferred).
// mutant: fail to strip CRLF or drop a tool from tools/list on StdioTransport.
#[test]
fn s_mcp_01_stdio_transport_initialize_and_tools_list_lf_and_crlf() {
    let mut transport = StdioTransport::new(Limits::default());
    assert!(!transport.is_running());
    transport.start(read_only_server()).unwrap();
    assert!(transport.is_running());

    // Split across small chunks including both LF and CRLF delimiters.
    let stream = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\r\n",
    );
    let mut replies = Vec::new();
    for chunk in stream.as_bytes().chunks(7) {
        replies.extend(transport.feed(chunk).unwrap());
    }
    transport.finish_input().unwrap();
    transport.shutdown().unwrap();
    assert!(!transport.is_running());

    assert_eq!(replies.len(), 2, "notification must emit zero frames");
    for raw in &replies {
        assert_eq!(raw.last(), Some(&b'\n'));
        assert!(!raw[..raw.len() - 1].contains(&b'\n'));
        assert!(!raw[..raw.len() - 1].contains(&b'\r'));
    }
    let init = JsonValue::parse(std::str::from_utf8(&replies[0]).unwrap().trim_end()).unwrap();
    assert_eq!(init.get("id").and_then(JsonValue::as_i64), Some(1));
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(JsonValue::as_str),
        Some("editxr")
    );
    let tools_reply =
        JsonValue::parse(std::str::from_utf8(&replies[1]).unwrap().trim_end()).unwrap();
    assert_eq!(tools_reply.get("id").and_then(JsonValue::as_i64), Some(2));
    let tool_names: Vec<&str> = tools_reply
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "editor_info",
            "document_outline",
            "document_get_block",
            "document_validate",
            "editor_focus_block",
            "editor_jump_to_heading",
            "document_apply_transaction",
            "git_status",
            "document_dispatch_intent",
        ]
    );
}

// traceability: untraced #1265 - R-MCP-002 S-MCP-02 id-less notifications emit zero bytes while id:null is not silently swallowed (manifest edit deferred).
// mutant: emit a response for notifications/roots/list_changed or silence a request carrying "id": null.
#[test]
fn s_mcp_02_notifications_emit_zero_bytes_and_id_null_is_not_silenced() {
    let mut transport = StdioTransport::new(Limits::default());
    transport.start(read_only_server()).unwrap();

    // Id-less notifications across initialized and notifications/* produce zero bytes.
    let silent = concat!(
        "{\"jsonrpc\":\"2.0\",\"method\":\"initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":99}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/roots/list_changed\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progressToken\":\"t\",\"progress\":1}}\n",
    );
    assert!(transport.feed(silent.as_bytes()).unwrap().is_empty());

    // Interleaved id-bearing requests still receive aligned single-line replies.
    let ping = transport
        .feed(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n")
        .unwrap();
    assert_eq!(ping.len(), 1);
    let ping_json = JsonValue::parse(std::str::from_utf8(&ping[0]).unwrap().trim_end()).unwrap();
    assert_eq!(ping_json.get("id").and_then(JsonValue::as_i64), Some(7));

    // Explicit `"id": null` is NOT an id-less notification (JSON-RPC 2.0): server answers instead of silencing.
    let with_null_id = transport
        .feed(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"notifications/initialized\"}\n")
        .unwrap();
    assert_eq!(with_null_id.len(), 1);
    let err_json =
        JsonValue::parse(std::str::from_utf8(&with_null_id[0]).unwrap().trim_end()).unwrap();
    assert_eq!(
        err_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );

    // Invalid envelope on a notification still validates jsonrpc version before silencing.
    let bad_ver = transport
        .feed(b"{\"jsonrpc\":\"1.0\",\"method\":\"notifications/initialized\"}\n")
        .unwrap();
    assert_eq!(bad_ver.len(), 1);
    let bad_ver_json =
        JsonValue::parse(std::str::from_utf8(&bad_ver[0]).unwrap().trim_end()).unwrap();
    assert_eq!(
        bad_ver_json
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32600)
    );

    transport.finish_input().unwrap();
}

// traceability: untraced #1265 - R-MCP-004/R-MCP-005 S-MCP-03 empty lines ignored and malformed JSON/Content-Length returns -32700 without dropping session (manifest edit deferred).
// mutant: error on empty lines or terminate the session on malformed JSON / Content-Length header.
#[test]
fn s_mcp_03_empty_lines_ignored_and_malformed_json_recovers() {
    let mut transport = StdioTransport::new(Limits::default());
    transport.start(read_only_server()).unwrap();

    assert!(transport.feed(b"\n\r\n\n\r\n").unwrap().is_empty());

    let replies = transport
        .feed(concat!(
            "Content-Length: 42\r\n",
            "\r\n",
            "{not valid json\n",
            "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{\"name\":\"editor_info\",\"arguments\":{}}}\n",
        ).as_bytes())
        .unwrap();
    assert_eq!(replies.len(), 3, "{replies:?}");

    for bad in &replies[..2] {
        let parsed = JsonValue::parse(std::str::from_utf8(bad).unwrap().trim_end()).unwrap();
        assert_eq!(
            parsed
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32700),
            "{parsed:?}"
        );
    }
    let ok = JsonValue::parse(std::str::from_utf8(&replies[2]).unwrap().trim_end()).unwrap();
    assert_eq!(ok.get("id").and_then(JsonValue::as_i64), Some(10));
    assert!(ok.get("result").is_some(), "{ok:?}");
    transport.finish_input().unwrap();
}

// traceability: untraced #1265 - R-MCP-006 S-MCP-04 exact N-byte line accepted (LF and split CRLF), N+1 rejected pre-allocation and latched terminal (manifest edit deferred).
// mutant: allow N+1 bytes, miscount split CRLF at exact N, or admit trailing bytes after LineTooLong.
#[test]
fn s_mcp_04_line_decoder_enforces_exact_n_and_rejects_n_plus_one_pre_allocation() {
    let limit = 16;
    let mut limits = Limits::default();
    limits.max_request_bytes = limit;
    let mut decoder = LineDecoder::new(limits);
    assert_eq!(decoder.buffer_ceiling(), limit);

    // Exact N bytes with LF succeeds.
    let exact_lf = format!("{}\n", "a".repeat(limit));
    let mut slice = exact_lf.as_bytes();
    assert_eq!(
        decoder.next_line(&mut slice).unwrap(),
        Some("a".repeat(limit))
    );
    assert!(slice.is_empty());
    assert_eq!(decoder.buffered(), 0);

    // Exact N bytes with CRLF split across chunk boundary right between `\r` and `\n` succeeds.
    let part1 = format!("{}\r", "b".repeat(limit));
    let mut s1 = part1.as_bytes();
    assert_eq!(decoder.next_line(&mut s1).unwrap(), None);
    let mut s2 = b"\n".as_slice();
    assert_eq!(decoder.next_line(&mut s2).unwrap(), Some("b".repeat(limit)));
    assert_eq!(decoder.buffered(), 0);

    // Exact N bytes followed by `\r` then non-LF byte `x` breaches N+1 immediately.
    let mut cr_non_lf = LineDecoder::new(limits);
    let mut s_cr = format!("{}\rx\n", "c".repeat(limit)).into_bytes();
    let mut view = s_cr.as_slice();
    assert_eq!(
        cr_non_lf.next_line(&mut view),
        Err(NdjsonError::LineTooLong {
            observed: limit + 1,
            limit,
        })
    );
    assert_eq!(cr_non_lf.buffered(), 0);
    s_cr.clear();

    // Exact (N + 1)-byte non-newline chunk with no trailing bytes fails immediately pre-allocation.
    let mut exact_over_dec = LineDecoder::new(limits);
    let exact_over = vec![b'z'; limit + 1];
    let mut exact_over_view = exact_over.as_slice();
    assert_eq!(
        exact_over_dec.next_line(&mut exact_over_view),
        Err(NdjsonError::LineTooLong {
            observed: limit + 1,
            limit,
        })
    );
    assert_eq!(exact_over_dec.buffered(), 0);

    // N+1 bytes without newline latches LineTooLong before buffering excess bytes and refuses all later lines.
    let mut transport = StdioTransport::new(limits);
    let handler = StaticReplyHandler {
        reply: Some("{\"ok\":true}".into()),
        calls: 0,
    };
    transport.start(handler).unwrap();

    let mut oversized = vec![b'x'; limit + 1];
    oversized.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
    assert_eq!(
        transport.feed(&oversized),
        Err(StdioTransportError::Ndjson(NdjsonError::LineTooLong {
            observed: limit + 1,
            limit,
        }))
    );
    assert_eq!(transport.buffered(), 0);
    // Subsequent valid line is still rejected by the terminal latch without calling handler.
    assert_eq!(
        transport.feed(b"{}\n"),
        Err(StdioTransportError::Ndjson(NdjsonError::LineTooLong {
            observed: limit + 1,
            limit,
        }))
    );
    assert_eq!(
        transport.finish_input(),
        Err(StdioTransportError::Ndjson(NdjsonError::LineTooLong {
            observed: limit + 1,
            limit,
        }))
    );
}

// traceability: untraced #1265 - R-MCP-007 S-MCP-05 invalid UTF-8 and unterminated EOF trailing bytes fail closed (manifest edit deferred).
// mutant: ignore unterminated trailing bytes at EOF or silently replace invalid UTF-8 bytes.
#[test]
fn s_mcp_05_invalid_utf8_and_unterminated_eof_fail_closed() {
    // 1. Invalid UTF-8 line fails with NotUtf8 and latches terminal error.
    let mut dec = LineDecoder::new(Limits::default());
    let mut bad_utf8 = b"ab\xffcd\n{}\n".as_slice();
    assert_eq!(
        dec.next_line(&mut bad_utf8),
        Err(NdjsonError::NotUtf8 {
            valid_up_to: 2,
            line_len: 5,
        })
    );
    assert_eq!(dec.buffered(), 0);
    assert_eq!(
        dec.finish_eof(),
        Err(NdjsonError::NotUtf8 {
            valid_up_to: 2,
            line_len: 5,
        })
    );

    // 2. Non-empty unterminated trailing bytes at EOF fail with UnterminatedLine.
    let mut transport = StdioTransport::new(Limits::default());
    transport.start(read_only_server()).unwrap();
    assert!(transport.feed(b"{\"jsonrpc\":\"2.0\"").unwrap().is_empty());
    assert_eq!(transport.buffered(), 16);
    assert_eq!(
        transport.finish_input(),
        Err(StdioTransportError::Ndjson(NdjsonError::UnterminatedLine {
            buffered: 16,
        }))
    );

    // 3. Trailing lone CR at EOF also fails with UnterminatedLine.
    let mut cr_dec = LineDecoder::new(Limits::default());
    let mut lone_cr = b"\r".as_slice();
    assert_eq!(cr_dec.next_line(&mut lone_cr).unwrap(), None);
    assert_eq!(
        cr_dec.finish_eof(),
        Err(NdjsonError::UnterminatedLine { buffered: 1 })
    );
}

// traceability: untraced #1265 - R-MCP-008 S-MCP-06 outbound encode_line rejects oversized payloads and raw LF/CR bytes (manifest edit deferred).
// mutant: allow raw LF/CR in encode_line or allow max_response_bytes + 1.
#[test]
fn s_mcp_06_outbound_encoder_rejects_oversized_and_embedded_newlines() {
    let mut limits = Limits::default();
    limits.max_response_bytes = 12;
    // Exact limit succeeds and appends a single LF.
    let exact = "x".repeat(12);
    let encoded = encode_line(&exact, limits).unwrap();
    assert_eq!(encoded.len(), 13);
    assert_eq!(encoded.last(), Some(&b'\n'));

    // Limit + 1 fails with ResponseTooLarge.
    let over = "x".repeat(13);
    assert_eq!(
        encode_line(&over, limits),
        Err(NdjsonError::ResponseTooLarge {
            bytes: 13,
            limit: 12,
        })
    );

    // Raw LF and CR fail with EmbeddedNewline at exact offset.
    assert_eq!(
        encode_line("abc\ndef", Limits::default()),
        Err(NdjsonError::EmbeddedNewline { offset: 3 })
    );
    assert_eq!(
        encode_line("ab\rcd", Limits::default()),
        Err(NdjsonError::EmbeddedNewline { offset: 2 })
    );

    // StdioTransport propagates outbound encoding errors and latches terminal failure.
    let mut transport = StdioTransport::new(limits);
    transport
        .start(StaticReplyHandler {
            reply: Some("line1\nline2".into()),
            calls: 0,
        })
        .unwrap();
    assert_eq!(
        transport.feed(b"{}\n"),
        Err(StdioTransportError::Ndjson(NdjsonError::EmbeddedNewline {
            offset: 5,
        }))
    );

    // Lifecycle errors: NotStarted and AlreadyStarted.
    let mut unstarted: StdioTransport<StaticReplyHandler> = StdioTransport::new(limits);
    assert_eq!(
        unstarted.feed(b"{}\n"),
        Err(StdioTransportError::NotStarted { operation: "feed" })
    );
    assert_eq!(
        unstarted.finish_input(),
        Err(StdioTransportError::NotStarted {
            operation: "finish_input",
        })
    );
    assert_eq!(
        unstarted.shutdown(),
        Err(TransportError::NotStarted {
            operation: "shutdown",
        })
    );
    unstarted
        .start(StaticReplyHandler {
            reply: None,
            calls: 0,
        })
        .unwrap();
    assert_eq!(
        unstarted.start(StaticReplyHandler {
            reply: None,
            calls: 0,
        }),
        Err(TransportError::AlreadyStarted)
    );
}

// traceability: untraced #1265 - R-MCP-009 S-MCP-07 LocalTransport retains 4-byte big-endian length-prefixed framing for local socket IPC (manifest edit deferred).
// mutant: change LocalTransport from 4-byte BE framing to NDJSON.
#[test]
fn s_mcp_07_local_transport_retains_4byte_be_framing_for_socket_ipc() {
    let mut local = LocalTransport::new(Limits::default());
    local.start(read_only_server()).unwrap();
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let wire = frame::encode(req, Limits::default()).unwrap();
    assert_eq!(&wire[..4], &u32::try_from(req.len()).unwrap().to_be_bytes());
    let replies = local.feed(&wire).unwrap();
    assert_eq!(replies.len(), 1);
    let reply_len = u32::from_be_bytes(replies[0][..4].try_into().unwrap()) as usize;
    assert_eq!(reply_len + 4, replies[0].len());
    let body = std::str::from_utf8(&replies[0][4..]).unwrap();
    let parsed = JsonValue::parse(body).unwrap();
    assert_eq!(parsed.get("id").and_then(JsonValue::as_i64), Some(1));
    local.shutdown().unwrap();
}
