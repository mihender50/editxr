//! `document.apply_transaction` over a real Unix socket into the real reducer
//! (spec §19A, F-017, ADR-390-010 D2). Default deny, stale revision, malformed
//! requests, unknown anchors, and one undo step per accepted transaction.

#![cfg(unix)]
#![allow(clippy::missing_panics_doc)]

use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use editxr_core::command::{OpenLoaded, RpcEnvelope};
use editxr_core::state::{CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_core::{reduce, AppCommand, Effect};
use editxr_document::{Affinity, Anchor, AnchorId, AnchorTable, DocumentRope, LogicalPosition};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcHandle, IpcListener, IpcRequest};
use editxr_ipc::socket::BoundSocket;
use editxr_ipc::{AgentRole, CapabilityPolicy};

const PID: u32 = 4343;
const SOURCE: &str = "# source\n";

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = Path::new("/tmp").join(format!("exapl-{tag}-{}-{id}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create scratch runtime dir: {error}"),
            }
        }
    }

    fn socket(&self) -> PathBuf {
        self.0.join("editxr").join(format!("{PID}.sock"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn identity() -> DiskIdentity {
    DiskIdentity {
        len: 9,
        modified: None,
        unix_ids: None,
        content_sha256: Some([1; 32]),
    }
}

/// A real opened document with two anchors (start and end) installed the way
/// a production open would have, and workspace `ws-test`.
fn opened_state() -> EditorState {
    let mut anchors = AnchorTable::new();
    for (id, offset) in [("a1", 0), ("a2", SOURCE.len())] {
        let _ = anchors.insert_anchor(Anchor {
            id: AnchorId(id.into()),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(offset),
        });
    }
    let mut state = EditorState::default();
    let effects = reduce(
        &mut state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 7,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/doc.md"),
                path_generation: 1,
            },
            identity: identity(),
            rope: DocumentRope::from_bytes(SOURCE.as_bytes()).expect("rope"),
            anchors,
            read_only: false,
        })),
    );
    assert!(effects.is_empty());
    state.workspace_id = Some("ws-test".into());
    state
}

fn send_frame(stream: &mut UnixStream, payload: &str) {
    let len = u32::try_from(payload.len()).expect("small payload");
    stream.write_all(&len.to_be_bytes()).expect("write header");
    stream.write_all(payload.as_bytes()).expect("write payload");
}

fn read_frame(stream: &mut UnixStream) -> String {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header).expect("read header");
    let mut body = vec![0_u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut body).expect("read body");
    String::from_utf8(body).expect("utf-8 reply")
}

fn connect(scratch: &Scratch) -> UnixStream {
    let stream = UnixStream::connect(scratch.socket()).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
}

fn call(stream: &mut UnixStream, payload: &str) -> String {
    send_frame(stream, payload);
    read_frame(stream)
}

fn error_code(reply: &str) -> Option<i64> {
    JsonValue::parse(reply)
        .ok()?
        .get("error")?
        .get("code")?
        .as_i64()
}

fn result_u64(reply: &str, key: &str) -> Option<u64> {
    JsonValue::parse(reply)
        .ok()?
        .get("result")?
        .get(key)?
        .as_u64()
}

/// The editor thread: reduces every request with the real reducer, answers
/// each `SendRpc`, and hands the final state back once the listener is gone.
fn reducer_thread(
    inbox: Receiver<IpcRequest>,
    state: EditorState,
) -> (Arc<AtomicUsize>, thread::JoinHandle<EditorState>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&seen);
    let handle = thread::spawn(move || {
        let mut state = state;
        for request in inbox {
            counter.fetch_add(1, Ordering::SeqCst);
            let effects = reduce(
                &mut state,
                AppCommand::Rpc(RpcEnvelope {
                    client_id: request.client_id,
                    request_id: request.request_id,
                    request: request.request,
                }),
            );
            for effect in effects {
                if let Effect::SendRpc { body, .. } = effect {
                    let _ = request.reply.try_send(body);
                }
            }
        }
        state
    });
    (seen, handle)
}

fn start(scratch: &Scratch, policy: Option<CapabilityPolicy>) -> (IpcHandle, Receiver<IpcRequest>) {
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let handle = match policy {
        None => IpcListener::start(bound, Limits::default(), sink),
        Some(policy) => IpcListener::start_with_policy(
            bound,
            Limits::default(),
            sink,
            Duration::from_secs(2),
            policy,
        ),
    }
    .expect("start");
    (handle, inbox)
}

fn granted() -> CapabilityPolicy {
    CapabilityPolicy::for_role(AgentRole::Editor)
}

fn insert(id: u32, revision: u64, anchor: &str, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"document.apply_transaction","params":{{"workspace_id":"ws-test","expected_revision":{revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"{anchor}","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

const INFO: &str = r#"{"jsonrpc":"2.0","id":99,"method":"editor.info"}"#;

const SHUTDOWN: &str = r#"{"jsonrpc":"2.0","id":409,"method":"shutdown"}"#;
const PING: &str = r#"{"jsonrpc":"2.0","id":410,"method":"ping"}"#;

fn wait_for_connections(handle: &IpcHandle, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while handle.connections() != expected && Instant::now() < deadline {
        thread::park_timeout(Duration::from_millis(1));
    }
    assert_eq!(handle.connections(), expected, "connection exit deadline");
}

fn answer_shutdown(inbox: &Receiver<IpcRequest>, state: &mut EditorState) {
    let request = inbox
        .recv_timeout(Duration::from_secs(1))
        .expect("accepted shutdown reaches the reducer barrier");
    assert!(matches!(
        request.request,
        editxr_core::command::RpcRequest::ShutdownService
    ));
    let effects = reduce(
        state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: request.client_id,
            request_id: request.request_id,
            request: request.request,
        }),
    );
    assert_eq!(effects.len(), 1);
    for effect in effects {
        let Effect::SendRpc { body, .. } = effect else {
            panic!("shutdown must only answer, not mutate source");
        };
        request.reply.send(body).expect("reply barrier");
    }
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.revision().get(), 0);
    assert!(state.document.is_clean());
}

fn assert_stopped(handle: &IpcHandle, scratch: &Scratch) {
    wait_for_connections(handle, 0);
    assert!(
        handle.shutdown_requested(),
        "accepted shutdown failed to publish teardown after connection exit"
    );
    // This embedding does not consume the host teardown flag, so a later
    // connection can witness the irreversible stopped state before cleanup.
    let mut later = connect(scratch);
    assert_eq!(error_code(&call(&mut later, PING)), Some(1010));
}

// mutant: remove connection-exit shutdown publication; both malformed-frame exits leave teardown unpublished.
// traceability: untraced #409 - F-017-STA-01 error-exit regression; protected manifest is outside this follow-up's exact Touches.
#[test]
fn accepted_shutdown_publishes_stopped_after_later_frame_errors() {
    for suffix in [u32::MAX.to_be_bytes().to_vec(), vec![0, 0, 0, 1, 0xff]] {
        let scratch = Scratch::new("shutdown-frame");
        let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
        // Queue both frames before starting the acceptor. The malformed
        // frame must be in the same feed as shutdown, not a later lucky read.
        let mut client = connect(&scratch);
        let mut wire = u32::try_from(SHUTDOWN.len())
            .unwrap()
            .to_be_bytes()
            .to_vec();
        wire.extend_from_slice(SHUTDOWN.as_bytes());
        wire.extend_from_slice(&suffix);
        client.write_all(&wire).expect("prebuffer both frames");
        let (sink, inbox) = mpsc::sync_channel(8);
        let handle = IpcListener::start_with_policy(
            bound,
            Limits::default(),
            sink,
            Duration::from_secs(2),
            granted(),
        )
        .expect("start");
        let mut state = opened_state();
        answer_shutdown(&inbox, &mut state);
        let reply = read_frame(&mut client);
        let expected = if suffix.len() == 4 { 1006 } else { -32700 };
        assert_eq!(error_code(&reply), Some(expected), "{reply}");
        assert_stopped(&handle, &scratch);
    }
}

// mutant: remove connection-exit shutdown publication; an ACK write to a disconnected peer bypasses normal teardown.
// traceability: untraced #409 - F-017-STA-01 disconnected ACK regression; protected manifest is outside this follow-up's exact Touches.
#[test]
fn accepted_shutdown_publishes_stopped_after_disconnected_ack() {
    let scratch = Scratch::new("shutdown-disconnect");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let mut client = connect(&scratch);
    send_frame(&mut client, SHUTDOWN);
    let request = inbox
        .recv_timeout(Duration::from_secs(1))
        .expect("shutdown accepted before disconnect");
    assert!(matches!(
        request.request,
        editxr_core::command::RpcRequest::ShutdownService
    ));
    // The listener is still waiting for the reducer. Close both directions
    // before releasing the barrier, guaranteeing the ACK cannot be delivered.
    client.shutdown(std::net::Shutdown::Both).unwrap();
    drop(client);
    let mut state = opened_state();
    let effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: request.client_id,
            request_id: request.request_id,
            request: request.request,
        }),
    );
    for effect in effects {
        let Effect::SendRpc { body, .. } = effect else {
            panic!("shutdown must only answer");
        };
        request.reply.send(body).expect("release ACK barrier");
    }
    assert_stopped(&handle, &scratch);
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.revision().get(), 0);
    assert!(state.document.is_clean());
}

// mutant: publish from shared shutdown_pending rather than the exiting connection's flag; an unrelated disconnect publishes early.
// traceability: untraced #409 - F-017-STA-01 connection ownership and ACK ordering; protected manifest is outside exact Touches.
#[test]
fn accepted_shutdown_is_not_published_by_another_connection_exit() {
    let scratch = Scratch::new("shutdown-owner");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let mut owner = connect(&scratch);
    let mut other = connect(&scratch);
    assert!(JsonValue::parse(&call(&mut other, PING))
        .unwrap()
        .get("result")
        .is_some());
    send_frame(&mut owner, SHUTDOWN);
    let request = inbox
        .recv_timeout(Duration::from_secs(1))
        .expect("owner's shutdown barrier");
    assert_eq!(error_code(&call(&mut other, PING)), Some(1010));
    drop(other);
    wait_for_connections(&handle, 1);
    assert!(
        !handle.shutdown_requested(),
        "another connection borrowed the owner's pending shutdown"
    );
    assert!(matches!(
        request.request,
        editxr_core::command::RpcRequest::ShutdownService
    ));
    request
        .reply
        .send("{\"status\":\"shutdown\"}".into())
        .unwrap();
    let ack = JsonValue::parse(&read_frame(&mut owner)).unwrap();
    assert_eq!(
        ack.get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("shutdown")
    );
    let mut byte = [0];
    assert_eq!(owner.read(&mut byte).unwrap(), 0, "ACK precedes close");
    assert_stopped(&handle, &scratch);
    assert!(
        inbox.try_recv().is_err(),
        "ping never reaches source reducer"
    );
}

// mutant: bypass trusted-writer shutdown admission; an untrusted shutdown arms teardown or reaches the reducer.
// traceability: untraced #409 - F-017-STA-01 untrusted shutdown control; protected manifest is outside exact Touches.
#[test]
fn untrusted_shutdown_errors_and_disconnect_do_not_publish_stopped() {
    let scratch = Scratch::new("shutdown-untrusted");
    let (handle, inbox) = start(&scratch, None);
    let mut client = connect(&scratch);
    assert_eq!(error_code(&call(&mut client, SHUTDOWN)), Some(1003));
    assert!(JsonValue::parse(&call(&mut client, PING))
        .unwrap()
        .get("result")
        .is_some());
    client.write_all(&u32::MAX.to_be_bytes()).unwrap();
    assert_eq!(error_code(&read_frame(&mut client)), Some(1006));
    drop(client);
    wait_for_connections(&handle, 0);
    assert!(!handle.shutdown_requested());
    assert!(
        inbox.try_recv().is_err(),
        "untrusted shutdown reached reducer"
    );
    let mut later = connect(&scratch);
    assert!(JsonValue::parse(&call(&mut later, PING))
        .unwrap()
        .get("result")
        .is_some());
}

// traceability: untraced #409 - F-017 revocation at the listener refuses an existing client's writes before the UI sink.
#[test]
fn revoked_process_grant_stops_at_the_listener_before_the_editor_sink() {
    let scratch = Scratch::new("revoke");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let grant = Arc::new(AtomicBool::new(true));
    let handle = IpcListener::start_with_policy_and_grant(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        granted(),
        Arc::clone(&grant),
    )
    .expect("start");
    // This reducer thread deliberately has no app-side grant recheck: only
    // the listener can prevent a revoked request from reaching this sink.
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let reply = call(&mut client, &insert(1, 0, "a1", "X"));
    assert_eq!(result_u64(&reply, "revision"), Some(1), "{reply}");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    grant.store(false, Ordering::SeqCst);
    let reply = call(&mut client, &insert(2, 1, "a1", "Y"));
    assert_eq!(error_code(&reply), Some(1003), "{reply}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        1,
        "revoked write reached UI sink"
    );
    let reply = call(&mut client, INFO);
    assert_eq!(result_u64(&reply, "revision"), Some(1), "{reply}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        2,
        "reads must still reach UI sink"
    );
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: untraced - F-017 apply_transaction over IPC, apply_transaction over the socket is refused for every client unless a capability was granted at startup; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn default_listener_refuses_apply_transaction_before_it_reaches_the_editor() {
    let scratch = Scratch::new("deny");
    let (handle, inbox) = start(&scratch, None);
    let (seen, editor) = reducer_thread(inbox, opened_state());

    for _ in 0..2 {
        let mut client = connect(&scratch);
        let reply = call(&mut client, &insert(1, 0, "a1", "X"));
        assert_eq!(error_code(&reply), Some(1003), "{reply}");
        assert!(reply.contains("CAPABILITY_DENIED"), "{reply}");
        // The underscore alias is the same operation, not a way round the deny.
        let alias = call(
            &mut client,
            &insert(3, 0, "a1", "X")
                .replace("document.apply_transaction", "document_apply_transaction"),
        );
        assert_eq!(error_code(&alias), Some(1003), "{alias}");
        // Capability is judged before the shape of the request.
        let malformed = call(
            &mut client,
            r#"{"jsonrpc":"2.0","id":2,"method":"document.apply_transaction","params":{}}"#,
        );
        assert_eq!(error_code(&malformed), Some(1003), "{malformed}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0, "nothing reached the editor");
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.revision().get(), 0);
}

// traceability: untraced - F-017 apply_transaction over IPC, a read-only grant is not an apply grant; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_reviewer_grant_without_apply_transaction_is_still_refused() {
    let scratch = Scratch::new("reviewer");
    let (handle, inbox) = start(
        &scratch,
        Some(CapabilityPolicy::for_role(AgentRole::Reviewer)),
    );
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let reply = call(&mut client, &insert(1, 0, "a1", "X"));
    assert_eq!(error_code(&reply), Some(1003), "{reply}");
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    drop(client);
    drop(handle);
    editor.join().expect("editor thread");
}

// traceability: untraced - F-017 apply_transaction over IPC, a granted apply_transaction commits through the reducer as one revision bump and one undo step; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_granted_transaction_commits_once_and_undoes_in_one_step() {
    let scratch = Scratch::new("grant");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (_seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);

    // Two operations, one transaction.
    let reply = call(
        &mut client,
        r#"{"jsonrpc":"2.0","id":1,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"<"},{"op":"insert_text","at":{"anchor_id":"a2","affinity":"after"},"text":">"}]}}"#,
    );
    assert_eq!(result_u64(&reply, "previous_revision"), Some(0), "{reply}");
    assert_eq!(result_u64(&reply, "revision"), Some(1), "{reply}");
    let info = call(&mut client, INFO);
    assert_eq!(result_u64(&info, "revision"), Some(1), "{info}");
    drop(client);
    drop(handle);

    let mut state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), b"<# source\n>");
    assert!(
        !state.document.is_clean(),
        "an applied edit dirties the buffer"
    );

    let target = editxr_core::state::SourceTarget {
        document_key: state.document_key.expect("key"),
        path_key: state.path_key.clone().expect("path"),
    };
    let undo = reduce(
        &mut state,
        AppCommand::SemanticUndo {
            target: target.clone(),
        },
    );
    assert!(undo.is_empty());
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.revision().get(), 2, "undo is its own commit");
    let again = reduce(&mut state, AppCommand::SemanticUndo { target });
    assert!(again.is_empty());
    assert_eq!(state.last_outcome, Some(CoreOutcome::NothingToUndoOrRedo));
}

// traceability: untraced - F-017 anchor-issuing get_block read over IPC enables a granted transaction; protected manifest mapping follows (EX-409)
#[test]
fn a_block_read_issues_an_anchor_that_a_granted_write_can_use() {
    let scratch = Scratch::new("readanchor");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let mut state = opened_state();
    state.document = editxr_document::DocumentState::new(
        DocumentRope::from_bytes(b"intro\n# H\n").expect("rope"),
    );
    state.anchors = AnchorTable::new();
    let (_seen, editor) = reducer_thread(inbox, state);
    let mut client = connect(&scratch);

    let outline = call(
        &mut client,
        r#"{"jsonrpc":"2.0","id":1,"method":"document.get_outline"}"#,
    );
    let outline_json = JsonValue::parse(&outline).expect("outline JSON");
    let block_id = outline_json
        .get("result")
        .and_then(|result| result.get("headings"))
        .and_then(JsonValue::as_array)
        .and_then(|headings| headings.first())
        .and_then(|heading| heading.get("block_id"))
        .and_then(JsonValue::as_str)
        .expect("heading id from outline");
    let block = call(
        &mut client,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"document.get_block","params":{{"block_id":"{block_id}"}}}}"#
        ),
    );
    let block_json = JsonValue::parse(&block).expect("block JSON");
    let anchor_id = block_json
        .get("result")
        .and_then(|result| result.get("anchor_id"))
        .and_then(JsonValue::as_str)
        .expect("get_block must issue a live anchor");
    assert_eq!(result_u64(&block, "revision"), Some(0), "{block}");

    let applied = call(&mut client, &insert(3, 0, anchor_id, "X"));
    assert_eq!(result_u64(&applied, "revision"), Some(1), "{applied}");
    let revision_conflict = call(&mut client, &insert(4, 0, anchor_id, "Y"));
    assert_eq!(
        error_code(&revision_conflict),
        Some(1001),
        "{revision_conflict}"
    );
    let missing = call(
        &mut client,
        r#"{"jsonrpc":"2.0","id":5,"method":"document.get_block","params":{"block_id":"nope"}}"#,
    );
    assert_eq!(error_code(&missing), Some(1004), "{missing}");
    drop(client);
    drop(handle);

    let mut state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), b"intro\nX# H\n");
    assert_eq!(state.document.revision().get(), 1);
    assert_eq!(
        state.anchors.len(),
        1,
        "invalid block did not issue an anchor"
    );
    let target = editxr_core::state::SourceTarget {
        document_key: state.document_key.expect("key"),
        path_key: state.path_key.clone().expect("path"),
    };
    let effects = reduce(&mut state, AppCommand::SemanticUndo { target });
    assert!(effects.is_empty());
    assert_eq!(state.document.rope().to_bytes(), b"intro\n# H\n");
}

// traceability: untraced - F-017 old IPC heading anchors track preceding committed edits (EX-409)
#[test]
fn a_read_anchor_shifts_when_used_with_the_current_revision() {
    let scratch = Scratch::new("shiftanchor");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let mut state = opened_state();
    state.document = editxr_document::DocumentState::new(
        DocumentRope::from_bytes(b"intro\n# H\n").expect("rope"),
    );
    let (_seen, editor) = reducer_thread(inbox, state);
    let mut client = connect(&scratch);

    let block = call(
        &mut client,
        r#"{"jsonrpc":"2.0","id":1,"method":"document.get_block","params":{"block_id":"blk_head_1"}}"#,
    );
    let block_json = JsonValue::parse(&block).expect("block JSON");
    let anchor_id = block_json
        .get("result")
        .and_then(|result| result.get("anchor_id"))
        .and_then(JsonValue::as_str)
        .expect("anchor");
    let prefix = call(&mut client, &insert(2, 0, "a1", "P"));
    assert_eq!(result_u64(&prefix, "revision"), Some(1), "{prefix}");
    let at_heading = call(&mut client, &insert(3, 1, anchor_id, "X"));
    assert_eq!(result_u64(&at_heading, "revision"), Some(2), "{at_heading}");
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), b"Pintro\nX# H\n");
}

// traceability: untraced - F-017 repeated IPC heading reads evict old anchors at a fixed cap (EX-409)
#[test]
fn polling_block_reads_evict_old_ipc_anchors() {
    let scratch = Scratch::new("boundanchor");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let mut state = opened_state();
    state.document = editxr_document::DocumentState::new(
        DocumentRope::from_bytes(b"intro\n# H\n").expect("rope"),
    );
    let (_seen, editor) = reducer_thread(inbox, state);
    let mut client = connect(&scratch);
    let mut first_anchor = String::new();
    for revision in 0..=64 {
        let block = call(
            &mut client,
            r#"{"jsonrpc":"2.0","id":1,"method":"document.get_block","params":{"block_id":"blk_head_1"}}"#,
        );
        let parsed = JsonValue::parse(&block).expect("block JSON");
        let anchor = parsed
            .get("result")
            .and_then(|result| result.get("anchor_id"))
            .and_then(JsonValue::as_str)
            .expect("issued anchor");
        if revision == 0 {
            first_anchor = anchor.to_owned();
        }
        if revision < 64 {
            let edit = call(&mut client, &insert(2, revision, "a1", "p"));
            assert_eq!(result_u64(&edit, "revision"), Some(revision + 1), "{edit}");
        }
    }
    let evicted = call(&mut client, &insert(3, 64, &first_anchor, "X"));
    assert_eq!(error_code(&evicted), Some(1004), "{evicted}");
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(
        state.anchors.len(),
        66,
        "two installed anchors plus 64 IPC anchors"
    );
    assert_eq!(state.document.revision().get(), 64);
}

// traceability: untraced - F-017 apply_transaction over IPC, a stale expected_revision is refused with REVISION_CONFLICT and the document is untouched; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_stale_expected_revision_is_refused_and_changes_nothing() {
    let scratch = Scratch::new("stale");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (_seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);

    let first = call(&mut client, &insert(1, 0, "a1", "A"));
    assert_eq!(result_u64(&first, "revision"), Some(1), "{first}");
    let behind = call(&mut client, &insert(2, 0, "a1", "B"));
    assert_eq!(error_code(&behind), Some(1001), "{behind}");
    assert!(behind.contains("\"actual_revision\":1"), "{behind}");
    let future = call(&mut client, &insert(3, 5, "a1", "C"));
    assert_eq!(error_code(&future), Some(1001), "{future}");
    drop(client);
    drop(handle);

    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), b"A# source\n");
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: untraced - F-017 apply_transaction over IPC, malformed apply_transaction params are -32602 at the listener and never reach the editor; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn malformed_requests_are_invalid_params_and_never_reach_the_editor() {
    let scratch = Scratch::new("malformed");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);

    let wrap = |params: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"document.apply_transaction","params":{params}}}"#
        )
    };
    let anchor = r#"{"anchor_id":"a1","affinity":"after"}"#;
    let cases = [
        (
            "no params".to_owned(),
            r#"{"jsonrpc":"2.0","id":1,"method":"document.apply_transaction"}"#.to_owned(),
        ),
        ("params not an object".to_owned(), wrap("[1]")),
        (
            "no expected_revision".to_owned(),
            wrap(&format!(
                r#"{{"workspace_id":"ws-test","operations":[{{"op":"insert_text","at":{anchor},"text":"x"}}]}}"#
            )),
        ),
        (
            "empty operations".to_owned(),
            wrap(r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[]}"#),
        ),
        (
            "affinity missing".to_owned(),
            wrap(
                r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1"},"text":"x"}]}"#,
            ),
        ),
        (
            "affinity unknown".to_owned(),
            wrap(
                r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1","affinity":"sideways"},"text":"x"}]}"#,
            ),
        ),
        (
            "anchor id missing".to_owned(),
            wrap(
                r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"affinity":"after"},"text":"x"}]}"#,
            ),
        ),
        (
            "text missing".to_owned(),
            wrap(&format!(
                r#"{{"workspace_id":"ws-test","expected_revision":0,"operations":[{{"op":"insert_text","at":{anchor}}}]}}"#
            )),
        ),
        (
            "structural op not served".to_owned(),
            wrap(
                r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"delete_block","block_id":"blk_head_1"}]}"#,
            ),
        ),
        (
            "extra property".to_owned(),
            wrap(&format!(
                r#"{{"workspace_id":"ws-test","expected_revision":0,"operations":[{{"op":"insert_text","at":{anchor},"text":"x"}}],"force":true}}"#
            )),
        ),
        (
            "extra property on an anchor".to_owned(),
            wrap(
                r#"{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after","x":1},"text":"x"}]}"#,
            ),
        ),
        (
            "extra property on an operation".to_owned(),
            wrap(&format!(
                r#"{{"workspace_id":"ws-test","expected_revision":0,"operations":[{{"op":"insert_text","at":{anchor},"text":"x","end":{anchor}}}]}}"#
            )),
        ),
        (
            "fractional revision".to_owned(),
            wrap(&format!(
                r#"{{"workspace_id":"ws-test","expected_revision":0.5,"operations":[{{"op":"insert_text","at":{anchor},"text":"x"}}]}}"#
            )),
        ),
    ];
    for (name, request) in &cases {
        let reply = call(&mut client, request);
        assert_eq!(error_code(&reply), Some(-32602), "{name}: {reply}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0, "nothing reached the editor");
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
}

// traceability: untraced - F-017 apply_transaction over IPC, an anchor the editor does not hold is INVALID_ANCHOR and changes nothing; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn an_unknown_anchor_is_invalid_anchor_and_changes_nothing() {
    let scratch = Scratch::new("anchor");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (_seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let reply = call(&mut client, &insert(1, 0, "nope", "X"));
    assert_eq!(error_code(&reply), Some(1004), "{reply}");
    // The refusal consumed no revision: the next request still sees revision 0.
    let ok = call(&mut client, &insert(2, 0, "a1", "Y"));
    assert_eq!(result_u64(&ok, "revision"), Some(1), "{ok}");
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), b"Y# source\n");
}

// traceability: untraced - F-017 apply_transaction over IPC, a notification (no id) is never applied, even for a granted client; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_notification_is_not_applied() {
    let scratch = Scratch::new("notify");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    send_frame(
        &mut client,
        r#"{"jsonrpc":"2.0","method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"N"}]}}"#,
    );
    // Frames on one connection are handled in order, so this reply proves the
    // notification was already dealt with.
    let info = call(&mut client, INFO);
    assert_eq!(result_u64(&info, "revision"), Some(0), "{info}");
    assert_eq!(seen.load(Ordering::SeqCst), 1, "only editor.info arrived");
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor thread");
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
}

fn mcp_call(id: u32, name: &str, arguments: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
    )
}

fn tool_payload(reply: &str) -> JsonValue {
    let value = JsonValue::parse(reply).expect("reply JSON");
    let result = value.get("result").expect("MCP result");
    assert_eq!(
        result.get("isError"),
        Some(&JsonValue::Bool(false)),
        "{reply}"
    );
    let content = result
        .get("content")
        .and_then(JsonValue::as_array)
        .expect("MCP content");
    assert_eq!(content.len(), 1);
    assert_eq!(
        content[0].get("type").and_then(JsonValue::as_str),
        Some("text")
    );
    JsonValue::parse(
        content[0]
            .get("text")
            .and_then(JsonValue::as_str)
            .expect("MCP text"),
    )
    .expect("tool JSON")
}

// Check the actual advertised tree, not a second copy of the protocol schema.
fn assert_schema_references_resolve(root: &JsonValue, node: &JsonValue) -> usize {
    let mut count = 0;
    if let Some(reference) = node.get("$ref") {
        let reference = reference.as_str().expect("schema ref is a string");
        let pointer = reference
            .strip_prefix("#/")
            .expect("local schema reference");
        let mut target = root;
        for segment in pointer.split('/') {
            let key = segment.replace("~1", "/").replace("~0", "~");
            target = target
                .get(&key)
                .unwrap_or_else(|| panic!("dangling schema reference {reference}"));
        }
        count += 1;
    }
    match node {
        JsonValue::Object(fields) => {
            for (_, value) in fields {
                count += assert_schema_references_resolve(root, value);
            }
        }
        JsonValue::Array(values) => {
            for value in values {
                count += assert_schema_references_resolve(root, value);
            }
        }
        _ => {}
    }
    count
}

fn assert_local_mcp_catalog(client: &mut UnixStream) {
    let initialized = call(client, r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#);
    let init = JsonValue::parse(&initialized).expect("init JSON");
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(JsonValue::as_str),
        Some(editxr_ipc::protocol::MCP_PROTOCOL_VERSION)
    );
    let listing = call(client, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    let list = JsonValue::parse(&listing).expect("list JSON");
    let tools = list
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .expect("tools");
    let names: Vec<_> = tools
        .iter()
        .map(|t| t.get("name").and_then(JsonValue::as_str).expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "editor_info",
            "document_outline",
            "document_get_block",
            "document_get_neighborhood",
            "document_changes_since",
            "git_status",
            "document_apply_transaction",
            "document_get_range",
            "document_validate",
            "editor_focus_block",
            "editor_jump_to_heading"
        ]
    );
    assert!(tools[2]
        .get("inputSchema")
        .and_then(|s| s.get("required"))
        .and_then(JsonValue::as_array)
        .is_some_and(|a| a == [JsonValue::String("block_id".into())]));
    let neighborhood_schema = tools[3].get("inputSchema").expect("neighborhood schema");
    assert_neighborhood_schema(neighborhood_schema);
    let changes_schema = tools[4].get("inputSchema").expect("changes-since schema");
    assert_changes_schema(changes_schema);
    let schema = tools[6].get("inputSchema").expect("mutation schema");
    assert!(assert_schema_references_resolve(schema, schema) > 0);
    let mut properties: Vec<_> = schema
        .get("properties")
        .and_then(JsonValue::as_object)
        .expect("mutation properties")
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    properties.sort_unstable();
    assert_eq!(
        properties,
        ["expected_revision", "operations", "workspace_id"]
    );
    let mut required: Vec<_> = schema
        .get("required")
        .and_then(JsonValue::as_array)
        .expect("required mutation fields")
        .iter()
        .map(|name| name.as_str().expect("field name"))
        .collect();
    required.sort_unstable();
    assert_eq!(required, properties);
    assert_eq!(
        schema.get("additionalProperties"),
        Some(&JsonValue::Bool(false))
    );
    let ops = tools[6]
        .get("inputSchema")
        .and_then(|s| s.get("$defs"))
        .and_then(|s| s.get("EditOperation"))
        .and_then(|s| s.get("oneOf"))
        .and_then(JsonValue::as_array)
        .expect("local text operation schemas");
    let names: Vec<_> = ops
        .iter()
        .map(|op| {
            op.get("properties")
                .unwrap()
                .get("op")
                .unwrap()
                .get("const")
                .unwrap()
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(names, ["insert_text", "delete_range", "replace_range"]);
}

fn assert_neighborhood_schema(schema: &JsonValue) {
    assert_eq!(
        schema.get("required").and_then(JsonValue::as_array),
        Some(
            &[
                JsonValue::String("block_id".into()),
                JsonValue::String("radius".into()),
                JsonValue::String("byte_budget".into()),
            ][..]
        )
    );
    assert_eq!(
        schema.get("additionalProperties"),
        Some(&JsonValue::Bool(false))
    );
    let props = schema.get("properties").expect("neighborhood properties");
    assert_eq!(
        props
            .get("radius")
            .and_then(|v| v.get("maximum"))
            .and_then(JsonValue::as_u64),
        Some(128)
    );
    assert_eq!(
        props
            .get("byte_budget")
            .and_then(|v| v.get("maximum"))
            .and_then(JsonValue::as_u64),
        Some(65_536)
    );
}

fn assert_changes_schema(schema: &JsonValue) {
    assert_eq!(
        schema.get("required").and_then(JsonValue::as_array),
        Some(&[JsonValue::String("since_revision".into())][..])
    );
    assert_eq!(
        schema.get("additionalProperties"),
        Some(&JsonValue::Bool(false))
    );
    let revision = schema
        .get("properties")
        .and_then(|properties| properties.get("since_revision"))
        .expect("since_revision schema");
    assert_eq!(
        revision.get("type").and_then(JsonValue::as_str),
        Some("integer")
    );
    assert_eq!(
        revision.get("maximum").and_then(JsonValue::as_u64),
        Some(9_007_199_254_740_991),
        "the advertised upper bound must match the f64-safe request parser"
    );
}

fn read_mcp_anchor(client: &mut UnixStream) -> String {
    let info = tool_payload(&call(client, &mcp_call(3, "editor_info", "{}")));
    assert_eq!(info.get("revision").and_then(JsonValue::as_u64), Some(0));
    let outline = tool_payload(&call(client, &mcp_call(4, "document_outline", "{}")));
    let block_id = outline
        .get("headings")
        .and_then(JsonValue::as_array)
        .unwrap()[0]
        .get("block_id")
        .and_then(JsonValue::as_str)
        .unwrap();
    let block = tool_payload(&call(
        client,
        &mcp_call(
            5,
            "document_get_block",
            &format!(r#"{{"block_id":"{block_id}"}}"#),
        ),
    ));
    assert_eq!(
        block.get("content").and_then(JsonValue::as_str),
        Some(SOURCE)
    );
    let anchor = block.get("anchor_id").and_then(JsonValue::as_str).unwrap();
    let git = tool_payload(&call(client, &mcp_call(6, "git_status", "{}")));
    assert_eq!(
        git,
        JsonValue::parse(&editxr_core::outline::git_status_json(&opened_state().git)).unwrap()
    );
    anchor.to_owned()
}

// traceability: F-017-EVT-01 - real MCP discovery, reads and anchored writes share the direct JSON-RPC reducer.
#[test]
fn mcp_tools_discover_read_and_write_through_the_same_reducer() {
    let scratch = Scratch::new("mcp");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (_, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    assert_local_mcp_catalog(&mut client);
    let anchor = read_mcp_anchor(&mut client);
    let mutation = insert(7, 0, &anchor, "X");
    let parsed = JsonValue::parse(&mutation).unwrap();
    let args = parsed.get("params").unwrap().serialize();
    let applied = tool_payload(&call(
        &mut client,
        &mcp_call(7, "document_apply_transaction", &args),
    ));
    assert_eq!(applied.get("revision").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(result_u64(&call(&mut client, INFO), "revision"), Some(1));
    let rejected = call(
        &mut client,
        &mcp_call(8, "document_apply_transaction", &args),
    );
    assert_eq!(error_code(&rejected), Some(1001), "{rejected}");
    let notification_args = args.replace("\"expected_revision\":0", "\"expected_revision\":1");
    let notification =
        mcp_call(9, "document_apply_transaction", &notification_args).replace("\"id\":9,", "");
    send_frame(&mut client, &notification);
    let ping = call(&mut client, r#"{"jsonrpc":"2.0","id":10,"method":"ping"}"#);
    assert_eq!(
        JsonValue::parse(&ping)
            .unwrap()
            .get("id")
            .and_then(JsonValue::as_u64),
        Some(10)
    );
    assert_eq!(
        result_u64(&call(&mut client, INFO), "revision"),
        Some(1),
        "a granted mutation notification must not commit"
    );
    drop(client);
    drop(handle);
    let state = editor.join().unwrap();
    assert_eq!(state.document.rope().to_bytes(), b"X# source\n");
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: F-017-UNW-01 - MCP envelopes do not bypass the process grant, and malformed/unknown tool calls never reach the UI.
#[test]
fn mcp_tool_calls_preserve_denial_and_validate_the_envelope() {
    let scratch = Scratch::new("mcpdeny");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).unwrap();
    let (sink, inbox) = mpsc::sync_channel(8);
    let grant = Arc::new(AtomicBool::new(false));
    // The production host has Editor policy even when its atomic grant is
    // false. ReadOnly policy alone would hide a missing atomic guard.
    let handle = IpcListener::start_with_policy_and_grant(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        granted(),
        Arc::clone(&grant),
    )
    .unwrap();
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let denied = call(
        &mut client,
        &mcp_call(1, "document_apply_transaction", "false"),
    );
    assert_eq!(error_code(&denied), Some(1003), "{denied}");
    for request in [
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{}}"#.to_owned(),
        mcp_call(3, "document_get_block", "false"),
        mcp_call(4, "document_get_block", "{}"),
        mcp_call(5, "editor_info", "false"),
        r#"{"jsonrpc":"2.0","id":501,"method":"editor.info","params":[]}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":502,"method":"editor.info","params":null}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":503,"method":"git.status","params":[]}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":504,"method":"git.status","params":null}"#.to_owned(),
        mcp_call(51, "editor_info", r#"{"unused":true}"#),
        mcp_call(52, "document_get_block", r#"{"block_id":"","unused":true}"#),
        mcp_call(53, "document_get_block", r#"{"block_id":""}"#),
        mcp_call(
            54,
            "document_get_block",
            &format!(r#"{{"block_id":"{}"}}"#, "x".repeat(129)),
        ),
    ] {
        let reply = call(&mut client, &request);
        assert_eq!(error_code(&reply), Some(-32602), "{reply}");
    }
    let unknown = call(&mut client, &mcp_call(6, "initialize", "{}"));
    assert_eq!(
        error_code(&unknown),
        Some(-32601),
        "tool name escaped to protocol dispatcher: {unknown}"
    );
    // The same connection remains usable after locally refused calls.
    let ping = call(&mut client, r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
    assert_eq!(
        JsonValue::parse(&ping)
            .unwrap()
            .get("id")
            .and_then(JsonValue::as_u64),
        Some(7)
    );
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    let info = tool_payload(&call(&mut client, &mcp_call(8, "editor_info", "{}")));
    assert_eq!(info.get("revision").and_then(JsonValue::as_u64), Some(0));
    for (block_id, expected) in [
        ("x".to_owned(), 1004),
        ("xx".to_owned(), 1004),
        ("x".repeat(127), 1004),
        ("x".repeat(128), 1004),
        ("x".repeat(129), -32602),
        ("é".repeat(64), 1004),
        ("é".repeat(65), -32602),
    ] {
        let reply = call(
            &mut client,
            &mcp_call(
                9,
                "document_get_block",
                &format!(r#"{{"block_id":"{block_id}"}}"#),
            ),
        );
        assert_eq!(error_code(&reply), Some(expected), "{reply}");
    }
    drop(client);
    drop(handle);
    let state = editor.join().unwrap();
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
}

// traceability: F-017-UNW-01 - explicit read capability masks apply equally to direct and MCP requests before reducer dispatch.
#[test]
fn mcp_and_direct_reads_respect_the_same_capability_mask() {
    let scratch = Scratch::new("mcpmask");
    let mut policy = granted();
    policy.explicit_mask = Some(editxr_ipc::capability::EditorCapability::APPLY_TRANSACTION);
    let (handle, inbox) = start(&scratch, Some(policy));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    for request in [
        INFO.to_owned(),
        mcp_call(1, "editor_info", "{}"),
        mcp_call(2, "document_outline", "{}"),
        mcp_call(3, "git_status", "{}"),
    ] {
        let reply = call(&mut client, &request);
        assert_eq!(error_code(&reply), Some(1003), "{reply}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    drop(client);
    drop(handle);
    let state = editor.join().unwrap();
    assert_eq!(state.document.revision().get(), 0);
}

// traceability: F-046-UNW-01 - direct and MCP block reads use registry byte bounds before the reducer.
#[test]
fn schema_registry_block_bounds_are_applied_on_both_socket_paths() {
    let scratch = Scratch::new("schema-read");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    for block_id in [String::new(), "x".repeat(129), "é".repeat(65)] {
        let arguments = format!(r#"{{"block_id":"{block_id}"}}"#);
        for request in [
            format!(
                r#"{{"jsonrpc":"2.0","id":71,"method":"document.get_block","params":{arguments}}}"#
            ),
            mcp_call(71, "document_get_block", &arguments),
        ] {
            let reply = call(&mut client, &request);
            let envelope = JsonValue::parse(&reply).unwrap();
            assert_eq!(error_code(&reply), Some(-32602), "{reply}");
            assert_eq!(envelope.get("id").and_then(JsonValue::as_u64), Some(71));
            assert!(envelope.get("result").is_none(), "{reply}");
            let message = envelope
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(JsonValue::as_str)
                .unwrap();
            assert!(
                message.contains("stable_block_id length"),
                "not registry diagnostic: {reply}"
            );
        }
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    for block_id in ["x".repeat(127), "x".repeat(128), "é".repeat(64)] {
        let arguments = format!(r#"{{"block_id":"{block_id}"}}"#);
        let reply = call(&mut client, &mcp_call(72, "document_get_block", &arguments));
        assert_eq!(
            error_code(&reply),
            Some(1004),
            "in-bounds unknown block: {reply}"
        );
    }
    drop(client);
    drop(handle);
    let state = editor.join().unwrap();
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
}

fn schema_mutation_arguments(operations: &str) -> String {
    format!(r#"{{"workspace_id":"ws-test","expected_revision":0,"operations":[{operations}]}}"#)
}

// traceability: F-046-UBI-01 - registry admission retains the single writer and one revision per accepted operation batch.
// traceability: F-046-UNW-01 - registry-invalid mutation fields/counts never reach the reducer on either envelope.
#[test]
fn schema_registry_mutation_errors_are_atomic_on_both_socket_paths() {
    let scratch = Scratch::new("schema-write");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let op = r#"{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"X"}"#;
    let valid = schema_mutation_arguments(op);
    let too_many = [op; 257].join(",");
    let cases = [
        (
            valid.replace("\"workspace_id\":\"ws-test\"", "\"workspace_id\":\"\""),
            -32602,
        ),
        (
            valid.replace("\"expected_revision\":0", "\"expected_revision\":1.5"),
            -32602,
        ),
        (valid.replacen('{', "{\"force\":true,", 1), -32602),
        (schema_mutation_arguments(""), -32602),
        (schema_mutation_arguments(&too_many), 1006),
        (
            schema_mutation_arguments(
                &op.replace("\"text\":\"X\"", "\"text\":\"X\",\"force\":true"),
            ),
            -32602,
        ),
    ];
    for (arguments, code) in cases {
        for request in [
            format!(
                r#"{{"jsonrpc":"2.0","id":81,"method":"document.apply_transaction","params":{arguments}}}"#
            ),
            mcp_call(81, "document_apply_transaction", &arguments),
        ] {
            let reply = call(&mut client, &request);
            assert_eq!(error_code(&reply), Some(code), "{reply}");
            let value = JsonValue::parse(&reply).unwrap();
            assert_eq!(value.get("id").and_then(JsonValue::as_u64), Some(81));
            assert!(value.get("result").is_none(), "{reply}");
        }
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "schema failures reached reducer"
    );
    for (revision, count) in [(0, 255), (1, 256)] {
        let arguments = schema_mutation_arguments(&vec![op; count].join(",")).replace(
            "\"expected_revision\":0",
            &format!("\"expected_revision\":{revision}"),
        );
        let reply = call(
            &mut client,
            &mcp_call(82, "document_apply_transaction", &arguments),
        );
        assert_eq!(
            error_code(&reply),
            None,
            "in-bounds {count}-operation batch: {reply}"
        );
        let payload = tool_payload(&reply);
        assert_eq!(
            payload.get("revision").and_then(JsonValue::as_u64),
            Some(revision + 1)
        );
    }
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    drop(client);
    drop(handle);
    let state = editor.join().unwrap();
    assert_eq!(state.document.revision().get(), 2);
    assert_eq!(
        state.document.rope().to_bytes(),
        format!("{}{SOURCE}", "X".repeat(511)).as_bytes()
    );
}

fn start_token_listener(
    scratch: &Scratch,
    grant: Arc<AtomicBool>,
) -> (IpcHandle, Receiver<IpcRequest>, JsonValue) {
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let handle = IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        granted(),
        grant,
    )
    .expect("authenticated listener");
    let tokens = JsonValue::parse(
        &fs::read_to_string(scratch.socket().with_extension("tokens")).expect("token file"),
    )
    .expect("token json");
    (handle, inbox, tokens)
}

fn role_handshake(stream: &mut UnixStream, role: &str, token: &str) -> JsonValue {
    let request = format!(
        r#"{{"jsonrpc":"2.0","id":90,"method":"session.authenticate","params":{{"role":"{role}","token":"{token}"}}}}"#
    );
    JsonValue::parse(&call(stream, &request)).expect("handshake reply")
}

fn assert_mcp_first_connections_cannot_upgrade(scratch: &Scratch, editor_token: &str) {
    for first in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#,
    ] {
        let mut anonymous = connect(scratch);
        let reply = JsonValue::parse(&call(&mut anonymous, first)).expect("MCP reply");
        assert!(reply.get("result").is_some());
        assert_eq!(
            role_handshake(&mut anonymous, "editor", editor_token)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003),
            "MCP-first connections cannot authenticate after use"
        );
        assert_eq!(
            error_code(&call(&mut anonymous, &insert(2, 0, "a1", "bad"))),
            Some(1003)
        );
    }
}

fn assert_authenticated_editor_respects_transport_ceiling() {
    let scratch = Scratch::new("transport-ceiling");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let mut policy = CapabilityPolicy::for_role(AgentRole::Reviewer);
    policy.explicit_mask = Some(editxr_ipc::capability::EditorCapability::ALL);
    let mut handle = IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        policy,
        Arc::new(AtomicBool::new(true)),
    )
    .expect("authenticated reviewer transport");
    let tokens = JsonValue::parse(
        &fs::read_to_string(scratch.socket().with_extension("tokens")).expect("token file"),
    )
    .expect("token json");
    let token = tokens.get("editor").and_then(JsonValue::as_str).unwrap();
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    assert_eq!(
        role_handshake(&mut client, "editor", token)
            .get("result")
            .and_then(|v| v.get("role"))
            .and_then(JsonValue::as_str),
        Some("editor")
    );
    let request = insert(1, 0, "a1", "bad");
    let arguments = JsonValue::parse(&request)
        .unwrap()
        .get("params")
        .unwrap()
        .serialize();
    for request in [
        request,
        mcp_call(2, "document_apply_transaction", &arguments),
    ] {
        assert_eq!(
            error_code(&call(&mut client, &request)),
            Some(1003),
            "authenticated Editor cannot bypass the Reviewer transport ceiling"
        );
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "denied work reached reducer"
    );
    drop(client);
    handle.shutdown();
    drop(handle);
    let state = editor.join().expect("editor");
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
}

// traceability: F-027-EVT-01 - Stop refuses an open connection's apply with 1010 on a listener that has no session tokens.
#[test]
fn stop_refuses_open_writers_with_1010_without_session_tokens() {
    let scratch = Scratch::new("revoke-plain");
    let (handle, inbox) = start(&scratch, Some(granted()));
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    let first = call(&mut client, &insert(1, 0, "a1", "A"));
    assert_eq!(error_code(&first), None, "{first}");
    handle.revoke_credentials();
    let denied = call(&mut client, &insert(2, 1, "a1", "B"));
    assert_eq!(error_code(&denied), Some(1010), "{denied}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        1,
        "denied work reached reducer"
    );
    drop(client);
    drop(handle);
    assert_eq!(editor.join().expect("editor").document.revision().get(), 1);
}

// traceability: F-027-EVT-01 - revoking the session credentials removes the token file, binds no new Editor, and refuses applies on open connections with 1010 before they reach the reducer.
#[test]
fn revoked_credentials_refuse_open_and_new_writers_with_1010() {
    let scratch = Scratch::new("revoke");
    let (handle, inbox, tokens) = start_token_listener(&scratch, Arc::new(AtomicBool::new(true)));
    let token = tokens
        .get("editor")
        .and_then(JsonValue::as_str)
        .expect("editor credential")
        .to_owned();
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut open = connect(&scratch);
    assert_eq!(
        role_handshake(&mut open, "editor", &token)
            .get("result")
            .and_then(|v| v.get("role"))
            .and_then(JsonValue::as_str),
        Some("editor")
    );
    let first = call(&mut open, &insert(1, 0, "a1", "A"));
    assert_eq!(error_code(&first), None, "{first}");

    handle.revoke_credentials();
    assert!(!scratch.socket().with_extension("tokens").exists());
    let denied = call(&mut open, &insert(2, 1, "a1", "B"));
    assert_eq!(error_code(&denied), Some(1010), "{denied}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        1,
        "denied work reached reducer"
    );
    let mut late = connect(&scratch);
    assert_eq!(
        role_handshake(&mut late, "editor", &token)
            .get("result")
            .and_then(|v| v.get("role"))
            .and_then(JsonValue::as_str),
        Some("reviewer"),
        "a revoked token binds no Editor"
    );
    let still_read = call(
        &mut open,
        r#"{"jsonrpc":"2.0","id":3,"method":"editor.info"}"#,
    );
    assert_eq!(
        error_code(&still_read),
        None,
        "reads continue: {still_read}"
    );
    drop(open);
    drop(late);
    drop(handle);
    let state = editor.join().expect("editor");
    assert_eq!(state.document.revision().get(), 1);
}

// traceability: F-023 - token-bound roles intersect the process grant on direct and MCP writes, without changing the reducer path (F-023-EVT-01, F-023-UBI-01, F-023-UNW-01).
#[test]
fn socket_token_roles_bind_once_and_intersect_the_process_write_grant() {
    let scratch = Scratch::new("roles");
    let grant = Arc::new(AtomicBool::new(true));
    let (mut handle, inbox, tokens) = start_token_listener(&scratch, Arc::clone(&grant));
    let editor_token = tokens
        .get("editor")
        .and_then(JsonValue::as_str)
        .expect("editor credential");
    let reviewer_token = tokens
        .get("reviewer")
        .and_then(JsonValue::as_str)
        .expect("reviewer credential");
    let (_, editor) = reducer_thread(inbox, opened_state());
    let longer_token = format!("{editor_token}0");
    for (claim, token) in [
        ("reviewer", reviewer_token),
        ("editor", reviewer_token),
        ("admin", editor_token),
        ("editor", "invalid"),
        ("editor", &editor_token[..63]),
        ("editor", longer_token.as_str()),
    ] {
        let mut client = connect(&scratch);
        assert_eq!(
            role_handshake(&mut client, claim, token)
                .get("result")
                .and_then(|v| v.get("role"))
                .and_then(JsonValue::as_str),
            Some("reviewer")
        );
        assert_eq!(
            error_code(&call(&mut client, &insert(1, 0, "a1", "bad"))),
            Some(1003)
        );
        let mcp = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{}}}}}"#,
            JsonValue::parse(&insert(1, 0, "a1", "bad"))
                .unwrap()
                .get("params")
                .unwrap()
                .serialize()
        );
        assert_eq!(error_code(&call(&mut client, &mcp)), Some(1003));
        // A second handshake cannot upgrade an already-bound connection.
        assert_eq!(
            role_handshake(&mut client, "editor", editor_token)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003)
        );
        assert_eq!(
            error_code(&call(&mut client, &insert(1, 0, "a1", "bad"))),
            Some(1003)
        );
        assert_eq!(result_u64(&call(&mut client, INFO), "revision"), Some(0));
    }
    {
        let mut anonymous = connect(&scratch);
        assert_eq!(result_u64(&call(&mut anonymous, INFO), "revision"), Some(0));
        assert_eq!(
            error_code(&call(&mut anonymous, &insert(1, 0, "a1", "bad"))),
            Some(1003)
        );
        assert_eq!(
            role_handshake(&mut anonymous, "editor", editor_token)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1003)
        );
    }
    assert_mcp_first_connections_cannot_upgrade(&scratch, editor_token);
    {
        let mut client = connect(&scratch);
        assert_eq!(
            role_handshake(&mut client, "editor", editor_token)
                .get("result")
                .and_then(|v| v.get("role"))
                .and_then(JsonValue::as_str),
            Some("editor")
        );
        assert_eq!(
            result_u64(&call(&mut client, &insert(1, 0, "a1", "X")), "revision"),
            Some(1)
        );
        grant.store(false, Ordering::SeqCst);
        assert_eq!(
            error_code(&call(&mut client, &insert(2, 1, "a1", "bad"))),
            Some(1003)
        );
        assert_eq!(result_u64(&call(&mut client, INFO), "revision"), Some(1));
    }
    handle.shutdown();
    drop(handle);
    let state = editor.join().expect("editor");
    assert_eq!(state.document.rope().to_bytes(), b"X# source\n");
    assert!(!scratch.socket().with_extension("tokens").exists());
    assert_authenticated_editor_respects_transport_ceiling();
}

// traceability: F-023 - malformed, duplicate and id-less handshakes cannot grant writes (F-023-UNW-01).
#[test]
fn socket_malformed_or_notification_handshakes_do_not_elevate() {
    let scratch = Scratch::new("bad-auth");
    let (mut handle, inbox, tokens) =
        start_token_listener(&scratch, Arc::new(AtomicBool::new(true)));
    let token = tokens.get("editor").unwrap().as_str().unwrap();
    for params in [
        "null".to_owned(),
        "[]".to_owned(),
        format!(r#"{{"role":"reviewer","role":"editor","token":"{token}"}}"#),
        format!(r#"{{"role":"editor","token":"{token}","token":"{token}"}}"#),
        format!(r#"{{"token":"{token}","token":"{token}"}}"#),
        r#"{"role":"editor","role":"editor"}"#.to_owned(),
        format!(r#"{{"role":"editor","token":"{token}","extra":true}}"#),
        r#"{"role":123,"token":false}"#.to_owned(),
    ] {
        let mut client = connect(&scratch);
        let request = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"session.authenticate","params":{params}}}"#
        );
        assert_eq!(error_code(&call(&mut client, &request)), Some(-32602));
        assert_eq!(
            error_code(&call(&mut client, &insert(2, 0, "a1", "bad"))),
            Some(1003)
        );
    }
    {
        let mut client = connect(&scratch);
        send_frame(
            &mut client,
            &format!(
                r#"{{"jsonrpc":"2.0","method":"session.authenticate","params":{{"role":"editor","token":"{token}"}}}}"#
            ),
        );
        assert_eq!(
            error_code(&call(&mut client, &insert(2, 0, "a1", "bad"))),
            Some(1003)
        );
    }
    assert!(inbox.try_recv().is_err(), "no unauthorized work queued");
    handle.shutdown();
}

// traceability: F-026 - submit stores bounded proposals without applying them; capability, schema, workspace and revision checks precede storage.
#[test]
fn socket_proposal_submit_is_bounded_non_mutating_and_authorized() {
    let scratch = Scratch::new("proposal");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let handle = IpcListener::start_with_policy_and_grant(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        CapabilityPolicy::for_role(AgentRole::Reviewer),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("start");
    let state = proposal_state_with_issued_anchor();
    let before_anchors = state.anchors.clone();
    let before_ipc_anchors = state.ipc_anchor_ids.clone();
    let (_, editor) = reducer_thread(inbox, state);
    let mut client = connect(&scratch);
    let submit =
        insert(1, 0, "a1", "proposed").replace("document.apply_transaction", "proposal.submit");
    let reply = call(&mut client, &submit);
    assert_eq!(result_u64(&reply, "revision"), Some(0), "{reply}");
    assert!(reply.contains("\"proposal_id\":1"), "{reply}");
    assert!(reply.contains("\"status\":\"pending\""), "{reply}");
    for (payload, code) in [
        (submit.replace("ws-test", "foreign"), 1002),
        (
            submit.replace("\"expected_revision\":0", "\"expected_revision\":1"),
            1001,
        ),
        (
            submit.replace("\"operations\":", "\"extra\":true,\"operations\":"),
            -32602,
        ),
        (submit.replace("a1", "unknown"), 1004),
        (insert(2, 0, "a1", "DIRECT"), 1003),
    ] {
        let reply = call(&mut client, &payload);
        assert_eq!(error_code(&reply), Some(code), "{reply}");
    }
    assert_proposal_ingress_boundaries(&mut client);
    // The two valid boundary submissions use ids 2 and 3; rejects consume none.
    for id in 4..=32 {
        let reply = call(&mut client, &submit);
        assert_eq!(result_u64(&reply, "proposal_id"), Some(id), "{reply}");
        assert_eq!(result_u64(&reply, "revision"), Some(0), "{reply}");
    }
    let reply = call(&mut client, &submit);
    assert_eq!(error_code(&reply), Some(1006), "{reply}");
    let reply = call(&mut client, INFO);
    assert_eq!(result_u64(&reply, "revision"), Some(0), "{reply}");
    drop(client);
    drop(handle);
    let mut state = editor.join().expect("editor");
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert!(state.document.is_clean());
    assert_eq!(state.anchors, before_anchors);
    assert_eq!(state.ipc_anchor_ids, before_ipc_anchors);
    assert_eq!(state.document.history().len(), 0);
    assert_eq!(state.agent_proposals.len(), 32);
    assert_eq!(state.agent_proposals[0].transaction.ops.len(), 1);
    assert_eq!(state.agent_proposals[0].workspace_id, "ws-test");
    assert_eq!(
        Some(state.agent_proposals[0].document_key),
        state.document_key
    );
    assert_eq!(state.agent_proposals[0].path_key, state.path_key);
    assert_proposal_reopen_scope(&mut state);

    let scratch = Scratch::new("proposal-deny");
    let (handle, inbox) = start(
        &scratch,
        Some(CapabilityPolicy::for_role(AgentRole::ReadOnly)),
    );
    let (seen, editor) = reducer_thread(inbox, opened_state());
    let mut client = connect(&scratch);
    for payload in denied_proposal_payloads(&submit) {
        let reply = call(&mut client, &payload);
        assert_eq!(error_code(&reply), Some(1003), "{reply}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor");
    assert!(state.agent_proposals.is_empty());
    assert_proposal_transport_ceiling(&submit);
}

fn assert_proposal_transport_ceiling(submit: &str) {
    let scratch = Scratch::new("proposal-ceiling");
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let mut policy = CapabilityPolicy::for_role(AgentRole::ReadOnly);
    policy.explicit_mask = Some(editxr_ipc::capability::EditorCapability::ALL);
    let handle = IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        policy,
        Arc::new(AtomicBool::new(true)),
    )
    .expect("start authenticated observer transport");
    let (seen, editor) = reducer_thread(inbox, opened_state());
    // An anonymous connection binds Reviewer on this authenticated listener.
    // Its proposal rights cannot exceed the ReadOnly transport ceiling.
    let mut client = connect(&scratch);
    for payload in denied_proposal_payloads(submit) {
        assert_eq!(error_code(&call(&mut client, &payload)), Some(1003));
    }
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor");
    assert!(state.agent_proposals.is_empty());
}

fn assert_proposal_reopen_scope(state: &mut EditorState) {
    let mut proposed = state.agent_proposals[0].transaction.clone();
    proposed.origin = editxr_document::MutationOrigin::Agent {
        client_id: editxr_document::ClientId("next-client".into()),
    };
    let anchors = opened_state().anchors;
    let _ = reduce(
        state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 7,
                open_generation: 2,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/next.md"),
                path_generation: 2,
            },
            identity: identity(),
            rope: DocumentRope::from_bytes(SOURCE.as_bytes()).expect("rope"),
            anchors,
            read_only: false,
        })),
    );
    assert!(
        state.agent_proposals.is_empty(),
        "successful open clears old proposals"
    );
    assert_eq!(state.agent_proposal_sequence, 32, "identities survive open");
    let effects = reduce(
        state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: editxr_document::ClientId("next-client".into()),
            request_id: "next".into(),
            request: editxr_core::command::RpcRequest::SubmitProposal {
                transaction: Box::new(proposed),
                workspace_id: "ws-test".into(),
            },
        }),
    );
    assert!(
        matches!(&effects[..], [Effect::SendRpc { body, .. }] if body.contains("\"proposal_id\":33"))
    );
    assert_eq!(state.agent_proposals[0].author.0, "next-client");
    assert_core_proposal_limits(state);
}

fn denied_proposal_payloads(submit: &str) -> [String; 3] {
    [
        submit.to_owned(),
        submit.replace("\"operations\":", "\"extra\":true,\"operations\":"),
        r#"{"jsonrpc":"2.0","id":7,"method":"proposal.submit","params":[]}"#.to_owned(),
    ]
}

fn assert_proposal_ingress_boundaries(client: &mut UnixStream) {
    let op = r#"{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"X"}"#;
    for count in [255_usize, 256, 257] {
        let operations = vec![op; count].join(",");
        let payload = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"proposal.submit","params":{{"workspace_id":"ws-test","expected_revision":0,"operations":[{operations}]}}}}"#
        );
        let reply = call(client, &payload);
        if count <= 256 {
            assert_eq!(
                result_u64(&reply, "proposal_id"),
                Some(u64::try_from(count - 253).unwrap()),
                "{reply}"
            );
            assert_eq!(result_u64(&reply, "revision"), Some(0));
        } else {
            assert_eq!(error_code(&reply), Some(1006), "{reply}");
        }
    }
    let reversed = r#"{"jsonrpc":"2.0","id":7,"method":"proposal.submit","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"delete_range","start":{"anchor_id":"a2","affinity":"after"},"end":{"anchor_id":"a1","affinity":"after"}}]}}"#;
    let reply = call(client, reversed);
    assert_eq!(error_code(&reply), Some(-32602), "{reply}");
}

fn core_proposal_reply(
    state: &mut EditorState,
    mut transaction: editxr_document::Transaction,
) -> String {
    let client_id = editxr_document::ClientId("limits".into());
    transaction.origin = editxr_document::MutationOrigin::Agent {
        client_id: client_id.clone(),
    };
    let effects = reduce(
        state,
        AppCommand::Rpc(RpcEnvelope {
            client_id,
            request_id: "limits".into(),
            request: editxr_core::command::RpcRequest::SubmitProposal {
                transaction: Box::new(transaction),
                workspace_id: "ws-test".into(),
            },
        }),
    );
    let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
        panic!("one reply")
    };
    body.clone()
}

fn assert_core_proposal_limits(state: &mut EditorState) {
    let transaction = state.agent_proposals[0].transaction.clone();
    let anchors = state.anchors.clone();
    let fifo = state.ipc_anchor_ids.clone();
    let mut too_many = transaction.clone();
    too_many.ops = vec![transaction.ops[0].clone(); 257];
    let reply = core_proposal_reply(state, too_many);
    assert!(reply.contains("\"code\":1006"), "{reply}");
    for bytes in [
        editxr_document::MAX_AGENT_TRANSACTION_BYTES - 1,
        editxr_document::MAX_AGENT_TRANSACTION_BYTES,
        editxr_document::MAX_AGENT_TRANSACTION_BYTES + 1,
    ] {
        let mut proposal = transaction.clone();
        let editxr_document::EditOp::InsertText { text, .. } = &mut proposal.ops[0] else {
            panic!("insert fixture")
        };
        *text = "X".repeat(bytes);
        let reply = core_proposal_reply(state, proposal);
        if bytes <= editxr_document::MAX_AGENT_TRANSACTION_BYTES {
            assert!(reply.contains("\"status\":\"pending\""), "{reply}");
        } else {
            assert!(reply.contains("\"code\":1006"), "{reply}");
        }
    }
    assert_eq!(state.agent_proposal_sequence, 35);
    assert_eq!(state.agent_proposals.len(), 3);
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.history().len(), 0);
    assert_eq!(state.anchors, anchors);
    assert_eq!(state.ipc_anchor_ids, fifo);
}

fn proposal_state_with_issued_anchor() -> EditorState {
    let mut state = opened_state();
    let _ = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: editxr_document::ClientId("seed".into()),
            request_id: "seed".into(),
            request: editxr_core::command::RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        }),
    );
    assert!(
        !state.ipc_anchor_ids.is_empty(),
        "fixture must seed an issued IPC anchor"
    );
    state
}
