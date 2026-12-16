//! Integration tests for Local JSON-RPC IPC (spec §19, §19A, F-018).

#![allow(
    clippy::cast_possible_truncation,
    clippy::match_same_arms,
    clippy::unnecessary_wraps,
    clippy::redundant_closure_for_method_calls,
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::doc_markdown,
    clippy::manual_let_else,
    clippy::unused_self,
    clippy::elidable_lifetime_names,
    clippy::uninlined_format_args,
    clippy::format_push_string
)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs::File;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use editxr_ipc::capability::CapabilityPolicy;
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};
use editxr_ipc::session::ConcurrentSessionManager;
use editxr_ipc::socket::SocketEndpoint;
use editxr_ipc::transport::{LocalTransport, McpHandler, McpTransport};

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Main Heading\n\nInitial paragraph.\n\n## Subheading 1\n\nSecond paragraph.\n";
    InMemoryControlService::new(doc, Some("ws-test".into()))
}

#[test]
fn scenario_editor_info() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Test dotted JSON-RPC method name
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{}}"#;
    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    assert_eq!(json.get("jsonrpc").and_then(|x| x.as_str()), Some("2.0"));
    assert_eq!(json.get("id").and_then(|x| x.as_u64()), Some(1));

    let res = json.get("result").expect("result object");
    assert_eq!(
        res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(res.get("revision").and_then(|x| x.as_u64()), Some(0));
    assert_eq!(res.get("is_dirty").and_then(|x| x.as_bool()), Some(false));
    assert!(res.get("capabilities").is_some());
}

#[test]
fn scenario_jump_to_heading() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{"jsonrpc":"2.0","id":2,"method":"editor.jump_to_heading","params":{"heading":"Subheading 1"}}"#;
    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    let res = json.get("result").expect("result object");
    assert_eq!(
        res.get("heading").and_then(|x| x.as_str()),
        Some("Subheading 1")
    );
    assert_eq!(res.get("row").and_then(|x| x.as_u64()), Some(4));

    // Verify cursor updated in terminal state
    let sel = server.service().selection_state().expect("selection");
    assert!(sel.contains("row: 4, col: 0"));
}

#[test]
fn scenario_ipc_apply_transaction() {
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r##"{"jsonrpc":"2.0","id":3,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"# Preamble\n\n"}]}}"##;
    let resp = server.handle(req).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");

    let res = json.get("result").expect("result object");
    assert_eq!(
        res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(
        res.get("previous_revision").and_then(|x| x.as_u64()),
        Some(0)
    );
    assert_eq!(res.get("revision").and_then(|x| x.as_u64()), Some(1));

    let (src, rev, ws) = server.service().document_source().expect("source");
    assert_eq!(rev, 1);
    assert_eq!(ws, "ws-test");
    assert!(src.starts_with("# Preamble\n\n# Main Heading"));
}

#[test]
fn scenario_malformed_frame() {
    let service = create_sample_service();
    let limits = Limits::default();
    let mut transport = LocalTransport::new(limits);
    transport.start(McpServer::new(service)).expect("started");

    // Feed non-UTF8 payload: frame length 4, followed by non-UTF-8 bytes [0xFF, 0xFE, 0xFD, 0xFC]
    let bad_frame = vec![0, 0, 0, 4, 0xFF, 0xFE, 0xFD, 0xFC];
    let err = transport.feed(&bad_frame).unwrap_err();
    assert!(err.to_string().contains("not valid UTF-8"));

    // Transport recovered or can accept a valid frame after reset
    let mut transport2 = LocalTransport::new(limits);
    transport2
        .start(McpServer::new(create_sample_service()))
        .expect("started");
    let valid_req = r#"{"jsonrpc":"2.0","id":42,"method":"editor.info","params":{}}"#;
    let valid_frame = editxr_ipc::frame::encode(valid_req, limits).expect("encoded");
    let replies = transport2.feed(&valid_frame).expect("fed");
    assert_eq!(replies.len(), 1);
    assert!(replies[0].len() > 4);
}

#[test]
fn scenario_concurrent_clients() {
    let service = create_sample_service();
    let limits = Limits::default();
    let policy = CapabilityPolicy::default();
    let manager = ConcurrentSessionManager::new(service, limits, policy);

    // Connect 4 concurrent client sessions
    let mut client1 = manager.connect_client().expect("client 1");
    let mut client2 = manager.connect_client().expect("client 2");
    let mut client3 = manager.connect_client().expect("client 3");
    let mut client4 = manager.connect_client().expect("client 4");

    assert_eq!(manager.active_connection_count(), 4);
    assert_eq!(client1.client_id().0, "client_1");
    assert_eq!(client2.client_id().0, "client_2");
    assert_eq!(client3.client_id().0, "client_3");
    assert_eq!(client4.client_id().0, "client_4");

    // Concurrent read requests from multiple clients
    let resp1 = client1
        .handle_text(r#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{}}"#)
        .expect("resp1");
    let resp2 = client2
        .handle_text(r#"{"jsonrpc":"2.0","id":2,"method":"document.get_outline","params":{}}"#)
        .expect("resp2");
    let resp3 = client3
        .handle_text(r#"{"jsonrpc":"2.0","id":3,"method":"editor.info","params":{}}"#)
        .expect("resp3");

    assert!(resp1.contains("\"revision\":0"));
    assert!(resp2.contains("\"headings\""));
    assert!(resp3.contains("\"revision\":0"));

    // Mutation by client 1
    let mut_req = r#"{"jsonrpc":"2.0","id":10,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"C1: "}]}}"#;
    let mut_resp = client1.handle_text(mut_req).expect("mut_resp");
    assert!(mut_resp.contains("\"revision\":1"));

    // Subsequent read by client 4 observes revision 1
    let resp4 = client4
        .handle_text(r#"{"jsonrpc":"2.0","id":4,"method":"editor.info","params":{}}"#)
        .expect("resp4");
    assert!(resp4.contains("\"revision\":1"));

    // Drop clients and observe connection count decrement
    drop(client1);
    drop(client2);
    assert_eq!(manager.active_connection_count(), 2);
}

#[test]
fn scenario_socket_cleanup() {
    let tmp_dir = crate::test_tmp::temp_dir();
    let sock_path = tmp_dir.join("editxr_test_socket_cleanup.sock");

    // Clean up preexisting file if any
    let _ = std::fs::remove_file(&sock_path);

    // Create a dummy socket file on disk
    File::create(&sock_path).expect("create socket file");
    assert!(sock_path.exists());

    // Endpoint wraps socket path and cleans it up when dropped
    {
        let endpoint = SocketEndpoint::new(sock_path.clone());
        assert!(endpoint.is_active());
        assert!(endpoint.path().exists());
    }

    assert!(
        !sock_path.exists(),
        "socket file must be unlinked upon SocketEndpoint drop"
    );
}

#[test]
fn scenario_ipc_mutation_is_rejected_at_stale_revision() {
    let service = create_sample_service();
    let limits = Limits::default();
    let manager = ConcurrentSessionManager::new(service, limits, CapabilityPolicy::default());

    let mut client = manager.connect_client().expect("client");

    // Mutation 1 advances revision 0 -> 1
    let req1 = r#"{"jsonrpc":"2.0","id":1,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"A"}]}}"#;
    let resp1 = client.handle_text(req1).expect("resp1");
    assert!(resp1.contains("\"revision\":1"));

    // Stale mutation with expected_revision 0 rejected with 1001 REVISION_CONFLICT
    let req2 = r#"{"jsonrpc":"2.0","id":2,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"B"}]}}"#;
    let resp2 = client.handle_text(req2).expect("resp2");
    assert!(resp2.contains("REVISION_CONFLICT"));
    assert!(resp2.contains("1001"));
}

#[test]
fn rpc_preserves_single_writer_and_canonical_invariants() {
    // F-018-UBI-01: verify canonical source, monotonic revision, single writer
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let initial_rev = server.service().editor_info().unwrap().revision;
    assert_eq!(initial_rev, 0);

    let req = r#"{"jsonrpc":"2.0","id":100,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"PREFIX: "}]}}"#;
    let resp = server.handle(req).expect("resp");
    let json = JsonValue::parse(&resp).expect("valid json");

    let res = json.get("result").expect("result");
    assert_eq!(res.get("revision").and_then(|x| x.as_u64()), Some(1));

    let (src, rev, ws) = server.service().document_source().unwrap();
    assert_eq!(rev, 1);
    assert_eq!(ws, "ws-test");
    assert!(src.starts_with("PREFIX: # Main Heading"));
}

#[test]
fn rpc_user_visible_state_consistent_with_revision_and_workspace() {
    // F-018-UBI-02: verify user visible state consistency
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    // Mutate
    let req = r#"{"jsonrpc":"2.0","id":1,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"X"}]}}"#;
    server.handle(req);

    // Check editor.info
    let info_req = r#"{"jsonrpc":"2.0","id":2,"method":"editor.info","params":{}}"#;
    let info_resp = server.handle(info_req).expect("info_resp");
    let info_json = JsonValue::parse(&info_resp).expect("info_json");
    let res = info_json.get("result").expect("res");
    assert_eq!(
        res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(res.get("revision").and_then(|x| x.as_u64()), Some(1));

    // Check document.get_outline
    let out_req = r#"{"jsonrpc":"2.0","id":3,"method":"document.get_outline","params":{}}"#;
    let out_resp = server.handle(out_req).expect("out_resp");
    let out_json = JsonValue::parse(&out_resp).expect("out_json");
    let out_res = out_json.get("result").expect("out_res");
    assert_eq!(
        out_res.get("workspace_id").and_then(|x| x.as_str()),
        Some("ws-test")
    );
    assert_eq!(out_res.get("revision").and_then(|x| x.as_u64()), Some(1));
}

#[test]
fn rpc_enqueues_shared_editor_control_command() {
    // F-018-EVT-01: valid RPC executes shared EditorControlService command
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let req = r#"{"jsonrpc":"2.0","id":7,"method":"editor.focus_block","params":{"block_id":"blk_head_0"}}"#;
    let resp = server.handle(req).expect("resp");
    let json = JsonValue::parse(&resp).expect("valid json");

    let res = json.get("result").expect("result");
    assert_eq!(
        res.get("block_id").and_then(|x| x.as_str()),
        Some("blk_head_0")
    );
    assert_eq!(res.get("cursor_row").and_then(|x| x.as_u64()), Some(0));
}

#[test]
fn rpc_read_only_executes_concurrently() {
    // F-018-STA-01: read-only queries execute concurrently outside mutation ownership
    let service = create_sample_service();
    let limits = Limits::default();
    let manager = Arc::new(ConcurrentSessionManager::new(
        service,
        limits,
        CapabilityPolicy::default(),
    ));

    let mut handles = Vec::new();
    for i in 0..4 {
        let mgr = Arc::clone(&manager);
        handles.push(thread::spawn(move || {
            let mut client = mgr.connect_client().expect("connect client");
            let req =
                format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"editor.info","params":{{}}}}"#);
            let resp = client.handle_text(&req).expect("resp");
            assert!(resp.contains("\"revision\":0"));
        }));
    }

    for h in handles {
        h.join().expect("thread completed");
    }
}

// traceability: F-018 - F-018-STA-01 TRIPC-01/02 (#1350): a read-only request is answered while another client holds the read lock and waits while a mutation holds the write lock.
// mutant: TRIPC-01 take `self.service.write()` instead of `read()` for read-only methods in `SessionHandler::dispatch_request` (crates/editxr-ipc/src/session.rs); TRIPC-02 take `self.service.try_read()` there and return `None` when it fails, so a read-only request does not wait for the writer.
#[test]
fn rpc_read_only_is_answered_beside_a_reader_and_waits_for_a_writer() {
    const INFO: &str = r#"{"jsonrpc":"2.0","id":7,"method":"editor.info","params":{}}"#;
    let manager = Arc::new(ConcurrentSessionManager::new(
        create_sample_service(),
        Limits::default(),
        CapabilityPolicy::default(),
    ));
    // A client on its own thread sends `editor.info` and reports the reply.
    let ask = |manager: &Arc<ConcurrentSessionManager<InMemoryControlService>>| {
        let (reply_tx, reply_rx) = mpsc::channel();
        let manager = Arc::clone(manager);
        let worker = thread::spawn(move || {
            let mut client = manager.connect_client().expect("connect client");
            let reply = client.handle_text(INFO).expect("a reply to editor.info");
            // The receiver is gone when the test already failed: nothing to report.
            let _ = reply_tx.send(reply);
        });
        (reply_rx, worker)
    };

    // TRIPC-01: another reader holds the service lock; the request is answered anyway.
    let reader = manager.service_lock().read().expect("read lock");
    let (reply_rx, worker) = ask(&manager);
    let reply = reply_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("a read-only request is answered while another reader holds the lock");
    assert!(reply.contains("\"revision\":0"), "{reply}");
    drop(reader);
    worker.join().expect("reader-side client finished");

    // TRIPC-02: a writer holds the service lock; the request waits for it.
    let writer = manager.service_lock().write().expect("write lock");
    let (reply_rx, worker) = ask(&manager);
    match reply_rx.recv_timeout(Duration::from_millis(200)) {
        Err(RecvTimeoutError::Timeout) => {}
        other => panic!("a read-only request must wait for the writer, got {other:?}"),
    }
    drop(writer);
    let reply = reply_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the request is answered once the writer releases the lock");
    assert!(reply.contains("\"revision\":0"), "{reply}");
    worker.join().expect("writer-side client finished");
}

#[test]
fn rpc_malformed_payload_returns_error_and_preserves_state() {
    // F-018-UNW-01: malformed payload returns protocol error and preserves state
    let service = create_sample_service();
    let mut server = McpServer::new(service);

    let initial_source = server.service().document_source().unwrap().0;

    // Bad JSON
    let bad_json_resp = server.handle("NOT JSON").expect("resp");
    assert!(bad_json_resp.contains("-32700"));

    // Missing method
    let missing_method_resp = server.handle(r#"{"jsonrpc":"2.0","id":1}"#).expect("resp");
    assert!(missing_method_resp.contains("-32600"));

    // Method not found
    let unknown_method_resp = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"nonexistent"}"#)
        .expect("resp");
    assert!(unknown_method_resp.contains("-32601"));

    // Invalid params
    let invalid_params_resp = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"editor.jump_to_heading","params":{}}"#)
        .expect("resp");
    assert!(invalid_params_resp.contains("-32602"));

    // Verify source rope and revision untouched
    let (current_source, rev, _) = server.service().document_source().unwrap();
    assert_eq!(rev, 0);
    assert_eq!(current_source, initial_source);
}

#[test]
fn t2_f018_a_read_only_caller_is_refused_the_rpc_write_with_the_capability_code() {
    // F-018 permission fixture (T2, #191): the dotted JSON-RPC write method over the shared server, for a Reviewer.
    use editxr_ipc::capability::AgentRole;
    use editxr_ipc::protocol::ApplicationErrorCode;

    let service = create_sample_service();
    let initial = service.document_source().expect("source").0;
    let mut server =
        McpServer::with_policy(service, CapabilityPolicy::for_role(AgentRole::Reviewer));

    let write = r#"{"jsonrpc":"2.0","id":7,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"INTRUDER"}]}}"#;
    let resp = server.handle(write).expect("response");
    let json = JsonValue::parse(&resp).expect("valid json");
    let err = json.get("error").expect("error object");
    assert_eq!(
        err.get("code").and_then(|c| c.as_i64()),
        Some(ApplicationErrorCode::CapabilityDenied.code())
    );
    assert_eq!(json.get("id").and_then(|x| x.as_u64()), Some(7));
    let (src, rev, _) = server.service().document_source().expect("source");
    assert_eq!((rev, src), (0, initial));

    // The read side of the same method family stays open to that caller.
    let info = server
        .handle(r#"{"jsonrpc":"2.0","id":8,"method":"editor.info","params":{}}"#)
        .expect("response");
    assert!(JsonValue::parse(&info)
        .expect("json")
        .get("result")
        .is_some());
}
