//! F-024 brokerage reads over the local socket.
#![cfg(unix)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::too_many_lines)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::Duration;

use editxr_document::{
    Affinity, AnchorId, AnchorRange, AnchorRef, BufferRevision, ClientId, EditOp,
};
use editxr_ipc::brokerage::{
    BlockLookupResult, ContextBroker, ContextCompleteness, ContextDescriptor,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcHandle, IpcListener, IpcRequest};
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::socket::BoundSocket;

struct Socket(PathBuf);
impl Socket {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "f024-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> PathBuf {
        self.0
            .join("editxr")
            .join(format!("{}.sock", std::process::id()))
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start(socket: &Socket) -> (IpcHandle, mpsc::Receiver<IpcRequest>) {
    let bound = BoundSocket::bind_xdg(&socket.0, std::process::id()).unwrap();
    let (tx, rx) = mpsc::sync_channel(Limits::default().max_connections);
    (
        IpcListener::start(bound, Limits::default(), tx).unwrap(),
        rx,
    )
}
fn exchange(path: &std::path::Path, req: &str) -> String {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let bytes = req.as_bytes();
    let byte_len = u32::try_from(bytes.len()).expect("test request fits a socket frame");
    stream.write_all(&byte_len.to_be_bytes()).unwrap();
    stream.write_all(bytes).unwrap();
    let mut header = [0; 4];
    stream.read_exact(&mut header).unwrap();
    let mut body = vec![0; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut body).unwrap();
    String::from_utf8(body).unwrap()
}
fn result_field<'a>(value: &'a JsonValue, name: &str) -> &'a JsonValue {
    value.get("result").unwrap().get(name).unwrap()
}
fn descriptor_value(descriptor: &ContextDescriptor) -> JsonValue {
    let completeness = match descriptor.completeness {
        ContextCompleteness::Exact => "exact",
        ContextCompleteness::BoundedNeighborhood => "bounded_neighborhood",
        ContextCompleteness::OutlineOnly => "outline_only",
        ContextCompleteness::Truncated => "truncated",
    };
    JsonValue::Object(vec![
        (
            "revision".into(),
            JsonValue::Number(descriptor.revision.get() as f64),
        ),
        (
            "workspace".into(),
            JsonValue::String(descriptor.workspace.clone()),
        ),
        (
            "block_ids".into(),
            JsonValue::Array(
                descriptor
                    .block_ids
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
        (
            "completeness".into(),
            JsonValue::String(completeness.into()),
        ),
        (
            "total_bytes".into(),
            JsonValue::Number(descriptor.total_bytes as f64),
        ),
        (
            "is_truncated".into(),
            JsonValue::Bool(descriptor.is_truncated),
        ),
    ])
}
fn fixture() -> Arc<RwLock<InMemoryControlService>> {
    Arc::new(RwLock::new(InMemoryControlService::new(
        "# A\n\nbody\n\n## B\n\nmore\n",
        Some("fixture-ws".into()),
    )))
}

fn headings_fixture(count: usize) -> Arc<RwLock<InMemoryControlService>> {
    // One source line per heading so blk_head_{n} equals heading index n.
    let mut source = String::new();
    for index in 0..count {
        use std::fmt::Write as _;
        writeln!(&mut source, "# Heading {index}").unwrap();
    }
    Arc::new(RwLock::new(InMemoryControlService::new(
        &source,
        Some("fixture-ws".into()),
    )))
}

fn neighborhood_worker(
    requests: mpsc::Receiver<IpcRequest>,
    broker_service: Arc<RwLock<InMemoryControlService>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for request in requests {
            let body = match request.request {
                editxr_core::command::RpcRequest::DocumentNeighborhood {
                    block_id,
                    radius,
                    byte_budget,
                } => {
                    let broker = ContextBroker::new(Arc::clone(&broker_service), "fixture-ws");
                    match broker.get_bounded_neighborhood(&block_id, radius, byte_budget) {
                        Ok(r) => {
                            let blocks = JsonValue::Array(
                                r.included_blocks
                                    .into_iter()
                                    .map(JsonValue::String)
                                    .collect(),
                            )
                            .serialize();
                            format!(
                                "{{\"center_block_id\":{},\"included_blocks\":{},\"content\":{},\"descriptor\":{{\"is_truncated\":{},\"completeness\":\"{}\"}}}}",
                                JsonValue::String(r.center_block_id).serialize(),
                                blocks,
                                JsonValue::String(r.content).serialize(),
                                r.descriptor.is_truncated,
                                if r.descriptor.is_truncated {
                                    "truncated"
                                } else {
                                    "bounded_neighborhood"
                                }
                            )
                        }
                        Err(error)
                            if matches!(
                                error.code,
                                editxr_ipc::protocol::ErrorCode::Application(
                                    editxr_ipc::protocol::ApplicationErrorCode::InvalidAnchor
                                )
                            ) =>
                        {
                            format!(
                                "{{\"error\":{{\"code\":1004,\"message\":{},\"data\":{{\"block_id\":{},\"suggested_rediscovery_path\":{}}}}}}}",
                                JsonValue::String(error.message).serialize(),
                                JsonValue::String(block_id).serialize(),
                                JsonValue::String(
                                    "Query document_outline at revision 0 to re-index blocks".into()
                                )
                                .serialize()
                            )
                        }
                        Err(_) => "{}".into(),
                    }
                }
                _ => "{}".into(),
            };
            let _ = request.reply.send(body);
        }
    })
}

// traceability: F-024-EVT-01 - local socket outline and block responses carry ContextBroker descriptors.
#[test]
fn r1066_416_f024_01_outline_and_block_carry_broker_metadata() {
    let socket = Socket::new();
    let (handle, requests) = start(&socket);
    let service = fixture();
    let broker_service = Arc::clone(&service);
    let worker = thread::spawn(move || {
        for request in requests {
            let broker = ContextBroker::new(Arc::clone(&broker_service), "fixture-ws");
            let body = match request.request {
                editxr_core::command::RpcRequest::DocumentOutline => {
                    let r = broker.get_outline().unwrap();
                    JsonValue::Object(vec![
                        (
                            "workspace_id".into(),
                            JsonValue::String(r.descriptor.workspace.clone()),
                        ),
                        (
                            "revision".into(),
                            JsonValue::Number(r.descriptor.revision.get() as f64),
                        ),
                        ("descriptor".into(), descriptor_value(&r.descriptor)),
                    ])
                    .serialize()
                }
                editxr_core::command::RpcRequest::DocumentGetBlock { block_id } => {
                    match broker.get_block(&block_id).unwrap() {
                        BlockLookupResult::Found {
                            block_id,
                            descriptor,
                            ..
                        } => JsonValue::Object(vec![
                            (
                                "workspace_id".into(),
                                JsonValue::String(descriptor.workspace.clone()),
                            ),
                            (
                                "revision".into(),
                                JsonValue::Number(descriptor.revision.get() as f64),
                            ),
                            ("block_id".into(), JsonValue::String(block_id)),
                            ("descriptor".into(), descriptor_value(&descriptor)),
                        ])
                        .serialize(),
                        BlockLookupResult::Invalidated { .. } => "{}".into(),
                    }
                }
                _ => "{}".into(),
            };
            let _ = request.reply.send(body);
        }
    });
    let outline = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":1,"method":"document.get_outline","params":{}}"#,
    );
    let block = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":2,"method":"document.get_block","params":{"block_id":"blk_head_0"}}"#,
    );
    for (reply, completeness) in [(outline, "outline_only"), (block, "exact")] {
        let json = JsonValue::parse(&reply).unwrap();
        assert_eq!(
            result_field(&json, "workspace_id").as_str(),
            Some("fixture-ws")
        );
        assert_eq!(result_field(&json, "revision").as_i64(), Some(0));
        assert_eq!(
            result_field(&json, "descriptor")
                .get("completeness")
                .and_then(JsonValue::as_str),
            Some(completeness)
        );
        assert_eq!(
            result_field(&json, "descriptor")
                .get("workspace")
                .and_then(JsonValue::as_str),
            Some("fixture-ws")
        );
        assert_eq!(
            result_field(&json, "descriptor")
                .get("revision")
                .and_then(JsonValue::as_i64),
            Some(0)
        );
        assert_eq!(
            result_field(&json, "descriptor")
                .get("is_truncated")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert!(!result_field(&json, "descriptor")
            .get("block_ids")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
    }
    drop(handle);
    drop(service);
    worker.join().unwrap();
}

// mutant: M2 drop 128-entry cap / cut only the tail so a centre at index>=128 vanishes
// traceability: F-024-UNW-01 - local socket neighborhood centers its 128-entry window and flags truncation explicitly.
#[test]
fn r1066_416_f024_02_neighbourhood_is_bounded_and_flags_truncation() {
    let socket = Socket::new();
    let (handle, requests) = start(&socket);
    let service = headings_fixture(300);
    let worker = neighborhood_worker(requests, Arc::clone(&service));
    // Centre past the first 128 so a tail-only cap would drop the requested block.
    let reply = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":3,"method":"document.get_neighborhood","params":{"block_id":"blk_head_150","radius":128,"byte_budget":65536}}"#,
    );
    let json = JsonValue::parse(&reply).unwrap();
    let included = result_field(&json, "included_blocks").as_array().unwrap();
    assert_eq!(
        included.len(),
        128,
        "broker must cut a radius-128 window to its explicit entry limit"
    );
    assert!(
        included
            .iter()
            .any(|id| id.as_str() == Some("blk_head_150")),
        "centre block must survive the 128-entry window: {included:?}"
    );
    assert_eq!(
        result_field(&json, "center_block_id").as_str(),
        Some("blk_head_150")
    );
    let descriptor = result_field(&json, "descriptor");
    assert_eq!(
        descriptor.get("is_truncated").unwrap().as_bool(),
        Some(true)
    );
    assert!(result_field(&json, "content").as_str().unwrap().len() <= 65_536);
    let byte_cut = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":6,"method":"document.get_neighborhood","params":{"block_id":"blk_head_150","radius":1,"byte_budget":16}}"#,
    );
    let byte_cut = JsonValue::parse(&byte_cut).unwrap();
    assert!(result_field(&byte_cut, "descriptor")
        .get("is_truncated")
        .and_then(JsonValue::as_bool)
        .unwrap());
    assert!(result_field(&byte_cut, "content").as_str().unwrap().len() <= 16);
    let over_radius = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":5,"method":"document.get_neighborhood","params":{"block_id":"blk_head_150","radius":129,"byte_budget":65536}}"#,
    );
    assert_eq!(
        JsonValue::parse(&over_radius)
            .unwrap()
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602),
        "oversized radius must be refused at socket ingress on its own"
    );
    let over_bytes = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":7,"method":"document.get_neighborhood","params":{"block_id":"blk_head_150","radius":1,"byte_budget":65537}}"#,
    );
    assert_eq!(
        JsonValue::parse(&over_bytes)
            .unwrap()
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602),
        "oversized byte_budget must be refused at socket ingress on its own"
    );
    drop(handle);
    drop(service);
    worker.join().unwrap();
}

// mutant: M416-unknown-neighborhood-unwrap0 - map a missing centre to index 0 and return another block's content
// traceability: F-024-STA-01 - unknown neighborhood centre returns 1004 with document_outline rediscovery metadata.
#[test]
fn r1066_416_f024_04_unknown_neighborhood_returns_rediscovery() {
    let socket = Socket::new();
    let (handle, requests) = start(&socket);
    let service = headings_fixture(10);
    let worker = neighborhood_worker(requests, Arc::clone(&service));
    let reply = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":8,"method":"document.get_neighborhood","params":{"block_id":"blk_head_nonexistent","radius":2,"byte_budget":65536}}"#,
    );
    let json = JsonValue::parse(&reply).unwrap();
    let error = json.get("error").expect("missing block must error");
    assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1004));
    assert!(
        error
            .get("data")
            .and_then(|data| data.get("suggested_rediscovery_path"))
            .and_then(JsonValue::as_str)
            .is_some_and(|path| path.contains("document_outline")),
        "{reply}"
    );
    assert!(
        json.get("result").is_none(),
        "unknown neighbourhood must not return another block's content: {reply}"
    );
    drop(handle);
    drop(service);
    worker.join().unwrap();
}

// traceability: F-024-STA-01 - invalidated block returns 1004 with rediscovery path and no stale content over the local socket.
#[test]
fn r1066_416_f024_03_invalidated_block_returns_rediscovery_over_socket() {
    let socket = Socket::new();
    let (handle, requests) = start(&socket);
    let service = fixture();
    let broker_service = Arc::clone(&service);
    let worker = thread::spawn(move || {
        for request in requests {
            let body = match request.request {
                editxr_core::command::RpcRequest::DocumentGetBlock { block_id } => {
                    let before = ContextBroker::new(Arc::clone(&broker_service), "fixture-ws")
                        .get_block(&block_id)
                        .unwrap();
                    assert!(matches!(before, BlockLookupResult::Found { .. }));
                    broker_service
                        .write()
                        .unwrap()
                        .document_apply_transaction(
                            "fixture-ws",
                            BufferRevision::INITIAL,
                            vec![EditOp::DeleteRange {
                                range: AnchorRange {
                                    start: AnchorRef {
                                        anchor_id: AnchorId("start".into()),
                                        affinity: Affinity::After,
                                    },
                                    end: AnchorRef {
                                        anchor_id: AnchorId("end".into()),
                                        affinity: Affinity::Before,
                                    },
                                },
                            }],
                            ClientId("human-edit".into()),
                        )
                        .unwrap();
                    let broker = ContextBroker::new(Arc::clone(&broker_service), "fixture-ws");
                    match broker.get_block(&block_id).unwrap() {
                        BlockLookupResult::Invalidated {
                            block_id,
                            reason,
                            suggested_rediscovery_path,
                        } => format!(
                            "{{\"error\":{{\"code\":1004,\"message\":{},\"data\":{{\"block_id\":{},\"suggested_rediscovery_path\":{},\"revision\":{}}}}}}}",
                            JsonValue::String(format!("INVALID_ANCHOR: {reason}")).serialize(),
                            JsonValue::String(block_id).serialize(),
                            JsonValue::String(suggested_rediscovery_path).serialize(),
                            BufferRevision::from_u64(1).get()
                        ),
                        BlockLookupResult::Found { content, .. } => {
                            format!("{{\"content\":{}}}", JsonValue::String(content).serialize())
                        }
                    }
                }
                _ => "{}".into(),
            };
            let _ = request.reply.send(body);
        }
    });
    let reply = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":4,"method":"document.get_block","params":{"block_id":"blk_head_0"}}"#,
    );
    let json = JsonValue::parse(&reply).unwrap();
    let error = json.get("error").unwrap();
    assert!(error
        .get("data")
        .unwrap()
        .get("suggested_rediscovery_path")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("document_outline"));
    assert!(error
        .get("data")
        .unwrap()
        .get("suggested_rediscovery_path")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("revision 1"));
    assert!(
        error.get("data").unwrap().get("content").is_none(),
        "invalidated read must not return stale content"
    );
    drop(handle);
    drop(service);
    worker.join().unwrap();
}

// mutant: M416-mcp-neighborhood-unlisted-or-structure-only - omit document_get_neighborhood from LOCAL_TOOL_NAMES or allow it under read_structure alone.
// traceability: F-024-UBI-01 - MCP document_get_neighborhood is advertised on the local socket, enforces exact bounds, and requires read_document.
#[test]
fn r1066_416_f024_05_mcp_neighborhood_tool_respects_schema_and_read_document_policy() {
    use editxr_ipc::capability::{AgentRole, CapabilityPolicy, EditorCapability};

    let socket = Socket::new();
    let (handle, requests) = start(&socket);
    let service = headings_fixture(140);
    let worker = neighborhood_worker(requests, Arc::clone(&service));

    let list_reply = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}"#,
    );
    let list_json = JsonValue::parse(&list_reply).unwrap();
    let tools = result_field(&list_json, "tools").as_array().unwrap();
    let nb_tool = tools
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some("document_get_neighborhood"))
        .expect("document_get_neighborhood must be advertised in local tools/list");
    let schema = nb_tool.get("inputSchema").expect("inputSchema");
    assert_eq!(
        schema
            .get("additionalProperties")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    // Exact limits (radius=128, byte_budget=65536) succeed through MCP tools/call.
    let mcp_ok = exchange(
        &socket.path(),
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"document_get_neighborhood","arguments":{"block_id":"blk_head_70","radius":128,"byte_budget":65536}}}"#,
    );
    let mcp_ok_json = JsonValue::parse(&mcp_ok).unwrap();
    let mcp_text = result_field(&mcp_ok_json, "content").as_array().unwrap()[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .unwrap();
    let mcp_body = JsonValue::parse(mcp_text).unwrap();
    assert_eq!(
        mcp_body.get("center_block_id").and_then(JsonValue::as_str),
        Some("blk_head_70")
    );
    assert_eq!(
        mcp_body
            .get("included_blocks")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(128)
    );
    assert_eq!(
        mcp_body
            .get("descriptor")
            .and_then(|d| d.get("is_truncated"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // Limit + 1 and malformed values are refused via MCP tools/call with -32602.
    for (id, args) in [
        (
            12,
            r#"{"block_id":"blk_head_70","radius":129,"byte_budget":65536}"#,
        ),
        (
            13,
            r#"{"block_id":"blk_head_70","radius":1,"byte_budget":65537}"#,
        ),
        (
            14,
            r#"{"block_id":"blk_head_70","radius":-1,"byte_budget":128}"#,
        ),
        (
            15,
            r#"{"block_id":"blk_head_70","radius":1.5,"byte_budget":128}"#,
        ),
        (
            16,
            r#"{"block_id":"blk_head_70","radius":1,"byte_budget":128,"extra":true}"#,
        ),
    ] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"document_get_neighborhood","arguments":{args}}}}}"#
        );
        let reply = exchange(&socket.path(), &req);
        let parsed = JsonValue::parse(&reply).unwrap();
        assert_eq!(
            parsed
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32602),
            "expected -32602 for {args}, got {reply}"
        );
    }

    drop(handle);
    drop(service);
    worker.join().unwrap();

    // A read_structure-only transport policy denies neighborhood (direct and MCP)
    // with 1003 before argument validation while allowing document.get_outline.
    let restricted_socket = Socket::new();
    let bound = BoundSocket::bind_xdg(&restricted_socket.0, std::process::id()).unwrap();
    let (tx, rx) = mpsc::sync_channel(Limits::default().max_connections);
    let mut policy = CapabilityPolicy::for_role(AgentRole::Reviewer);
    policy.explicit_mask = Some(EditorCapability::READ_STRUCTURE);
    let restricted_handle = IpcListener::start_with_policy(
        bound,
        Limits::default(),
        tx,
        Duration::from_secs(2),
        policy,
    )
    .unwrap();
    let outline_worker = thread::spawn(move || {
        for req in rx {
            let body = match req.request {
                editxr_core::command::RpcRequest::DocumentOutline => {
                    r#"{"workspace_id":"fixture-ws","revision":0,"headings":[]}"#.into()
                }
                _ => "{}".into(),
            };
            let _ = req.reply.send(body);
        }
    });

    let outline_ok = exchange(
        &restricted_socket.path(),
        r#"{"jsonrpc":"2.0","id":20,"method":"document.get_outline","params":{}}"#,
    );
    assert!(
        JsonValue::parse(&outline_ok)
            .unwrap()
            .get("result")
            .is_some(),
        "read_structure policy must still permit outline: {outline_ok}"
    );
    for (id, req) in [
        (
            21,
            r#"{"jsonrpc":"2.0","id":21,"method":"document.get_neighborhood","params":{"block_id":"blk_head_0","radius":1,"byte_budget":128}}"#,
        ),
        (
            22,
            r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"document_get_neighborhood","arguments":{"block_id":"blk_head_0","radius":1,"byte_budget":128}}}"#,
        ),
    ] {
        let denied = exchange(&restricted_socket.path(), req);
        let parsed = JsonValue::parse(&denied).unwrap();
        assert_eq!(
            parsed
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003),
            "request {id} must be denied with 1003 under read_structure-only policy: {denied}"
        );
    }
    drop(restricted_handle);
    outline_worker.join().unwrap();
}
