//! Untraced issue #253, BRU-01..03: single opaque block-resource path segment.
//! No manifest edit: this bounded protocol correction is not a new feature.
use std::cell::Cell;

use editxr_document::{BufferRevision, ClientId, EditOp};
use editxr_ipc::json::JsonValue;
use editxr_ipc::protocol::{resources, ApplicationErrorCode, ErrorCode, ProtocolError};
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, JumpResult, MutationResult, OutlineResult,
    ValidateResult,
};
use editxr_ipc::transport::McpHandler;

#[derive(Default)]
struct ReadTrap(Cell<usize>);
impl EditorControlService for ReadTrap {
    fn document_get_block(&self, _: &str) -> Result<BlockResult, ProtocolError> {
        self.0.set(self.0.get() + 1);
        Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
            "read trap reached",
        ))
    }
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        panic!("unexpected editor_info")
    }
    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        panic!("unexpected outline")
    }
    fn document_get_range(&self, _: usize, _: usize) -> Result<String, ProtocolError> {
        panic!("unexpected range")
    }
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        panic!("unexpected source")
    }
    fn selection_state(&self) -> Result<String, ProtocolError> {
        panic!("unexpected selection")
    }
    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        panic!("unexpected git")
    }
    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        panic!("unexpected validate")
    }
    fn editor_focus_block(&mut self, _: &str) -> Result<FocusResult, ProtocolError> {
        panic!("unexpected focus")
    }
    fn editor_jump_to_heading(&mut self, _: &str) -> Result<JumpResult, ProtocolError> {
        panic!("unexpected jump")
    }
    fn document_apply_transaction(
        &mut self,
        _: &str,
        _: BufferRevision,
        _: Vec<EditOp>,
        _: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        panic!("unexpected mutation")
    }
    fn dispatch_intent(
        &mut self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        panic!("unexpected intent")
    }
}

fn read<S: EditorControlService>(server: &mut McpServer<S>, uri: &str) -> JsonValue {
    let request = JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::String("resource-request".into())),
        ("method".into(), JsonValue::String("resources/read".into())),
        (
            "params".into(),
            JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.into()))]),
        ),
    ])
    .serialize();
    JsonValue::parse(&server.handle(&request).expect("response")).expect("valid response")
}

fn assert_refused(suffixes: &[&str]) {
    let mut server = McpServer::new(ReadTrap::default());
    for suffix in suffixes {
        let uri = format!("{}{suffix}", resources::BLOCK_PREFIX);
        assert_eq!(resources::parse_block_uri(&uri), None, "suffix {suffix:?}");
        let response = read(&mut server, &uri);
        assert_eq!(
            server.service().0.get(),
            0,
            "invalid URI reached document_get_block"
        );
        assert_eq!(
            response.get("id").and_then(JsonValue::as_str),
            Some("resource-request")
        );
        let error = response.get("error").expect("unknown-resource error");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1004));
        assert_eq!(
            error.get("message").and_then(JsonValue::as_str),
            Some(format!("resource URI {uri:?} not recognized").as_str())
        );
    }
}

// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: an empty segment cannot become a block read.
#[test]
fn bru_empty_segment_refused() {
    assert_refused(&[""]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: raw path separators cannot become a block read.
#[test]
fn bru_slash_refused() {
    assert_refused(&["b/next", "/b", "b/"]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: query syntax cannot become a block read.
#[test]
fn bru_query_refused() {
    assert_refused(&["b?query", "?", "b?"]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: fragment syntax cannot become a block read.
#[test]
fn bru_fragment_refused() {
    assert_refused(&["b#fragment", "#", "b#"]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: whitespace is refused rather than trimmed.
#[test]
fn bru_whitespace_refused() {
    assert_refused(&[
        " b",
        "b ",
        "b c",
        "b\t",
        "b\n",
        "b\r",
        "b\u{a0}",
        "b\u{2003}",
    ]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-01/03, untraced #253: JSON-escaped C0/C1 controls reach the real handler.
#[test]
fn bru_controls_refused() {
    assert_refused(&["b\0", "b\u{1}", "b\u{7f}", "b\u{85}", "b\u{9f}"]);
}
// traceability: untraced - issue #253 protocol correctness; BRU-03, untraced #253: decoded malformed URIs never invoke the block service.
#[test]
fn bru_real_handler_rejects_before_service_read() {
    for suffix in ["", "b/next", "b?query", "b#fragment", " b", "b\0", "b\n"] {
        let mut server = McpServer::new(ReadTrap::default());
        let uri = format!("{}{suffix}", resources::BLOCK_PREFIX);
        let response = read(&mut server, &uri);
        assert_eq!(
            server.service().0.get(),
            0,
            "suffix {suffix:?} reached service"
        );
        assert_eq!(
            response.get("id").and_then(JsonValue::as_str),
            Some("resource-request")
        );
        let error = response.get("error").expect("unknown-resource error");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1004));
        assert_eq!(
            error.get("message").and_then(JsonValue::as_str),
            Some(format!("resource URI {uri:?} not recognized").as_str())
        );
    }
}
// traceability: untraced - issue #253 protocol correctness; BRU-02, untraced #253: preserve opaque Unicode and encoded spelling without allocation.
#[test]
fn bru_opaque_segment_borrowed_unchanged() {
    for suffix in [
        "blk_head_0",
        "42",
        "Σé文",
        "%2F%3f%23%20%00",
        "a:b@!$&'()+,;=",
        ".",
        "..",
    ] {
        let uri = format!("{}{suffix}", resources::BLOCK_PREFIX);
        let parsed = resources::parse_block_uri(&uri).expect("valid opaque segment");
        assert_eq!(parsed, suffix);
        assert_eq!(
            parsed.as_ptr(),
            uri[resources::BLOCK_PREFIX.len()..].as_ptr()
        );
    }
}
// traceability: untraced - issue #253 protocol correctness; BRU-03, untraced #253: unrelated prefixes keep the existing refusal path.
#[test]
fn bru_nonblock_prefix_refused_without_read() {
    let mut server = McpServer::new(ReadTrap::default());
    for uri in [
        "other://document/block/b",
        "editxr://document/blocks/b",
        "EDITXR://document/block/b",
    ] {
        assert_eq!(resources::parse_block_uri(uri), None);
        let response = read(&mut server, uri);
        assert_eq!(server.service().0.get(), 0);
        assert_eq!(
            response
                .get("error")
                .unwrap()
                .get("code")
                .and_then(JsonValue::as_i64),
            Some(1004)
        );
    }
}
// traceability: untraced - issue #253 protocol correctness; BRU-02/03, untraced #253: a real outline ID still reads exact content/revision/request ID.
#[test]
fn bru_real_outline_block_read_preserved() {
    let service = InMemoryControlService::new("# Heading\n\nBody.\n", Some("bru-workspace".into()));
    let outline = service.document_outline().expect("outline");
    let block_id = &outline.headings[0].block_id;
    let expected = service.document_get_block(block_id).expect("real block");
    let mut server = McpServer::new(service);
    let uri = format!("{}{block_id}", resources::BLOCK_PREFIX);
    let response = read(&mut server, &uri);
    assert_eq!(
        response.get("id").and_then(JsonValue::as_str),
        Some("resource-request")
    );
    assert!(response.get("error").is_none());
    let item = &response
        .get("result")
        .unwrap()
        .get("contents")
        .unwrap()
        .as_array()
        .unwrap()[0];
    assert_eq!(
        item.get("uri").and_then(JsonValue::as_str),
        Some(uri.as_str())
    );
    assert_eq!(
        item.get("mimeType").and_then(JsonValue::as_str),
        Some("application/json")
    );
    let block = JsonValue::parse(item.get("text").and_then(JsonValue::as_str).unwrap()).unwrap();
    assert_eq!(
        block.get("block_id").and_then(JsonValue::as_str),
        Some(expected.block_id.as_str())
    );
    assert_eq!(
        block.get("content").and_then(JsonValue::as_str),
        Some(expected.content.as_str())
    );
    assert_eq!(
        block.get("workspace_id").and_then(JsonValue::as_str),
        Some(expected.workspace_id.as_str())
    );
    assert_eq!(
        block.get("revision").and_then(JsonValue::as_u64),
        Some(expected.revision)
    );
}
