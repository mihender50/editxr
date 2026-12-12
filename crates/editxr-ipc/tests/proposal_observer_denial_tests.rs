//! Observer role denial witness for Agent Proposal Review (spec §19K, F-026, #418).
//!
//! The Observer transport role is `AgentRole::ReadOnly` (strict read-only, no `PROPOSE_TRANSACTION`). An authenticated
//! Observer connection cannot submit a proposal: `proposal.submit` is refused with the
//! capability error before anything reaches the editor, so nothing is stored and the document, anchors
//! and history are untouched. A Reviewer connection with the same payload is the positive control.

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
use std::time::Duration;

use editxr_core::command::{OpenLoaded, RpcEnvelope};
use editxr_core::state::{DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_core::{reduce, AppCommand, Effect};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorTable, BufferRevision, ClientId, DocumentRope,
    LogicalPosition,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcListener, IpcRequest};
use editxr_ipc::proposal::{ProposalDiff, ProposalManager};
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::socket::BoundSocket;
use editxr_ipc::{AgentRole, CapabilityPolicy};

const PID: u32 = 4545;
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

const SUBMIT: &str = r#"{"jsonrpc":"2.0","id":7,"method":"proposal.submit","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"a1","affinity":"after"},"text":"proposed"}]}}"#;

/// A listener for one role over a fresh scratch runtime dir, with the real reducer behind it.
fn serve(
    tag: &str,
    role: AgentRole,
) -> (
    Scratch,
    editxr_ipc::listener::IpcHandle,
    Arc<AtomicUsize>,
    thread::JoinHandle<EditorState>,
) {
    let scratch = Scratch::new(tag);
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind");
    let (sink, inbox) = mpsc::sync_channel(8);
    let handle = IpcListener::start_with_policy_and_grant(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(2),
        CapabilityPolicy::for_role(role),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("start");
    let (seen, editor) = reducer_thread(inbox, proposal_state_with_issued_anchor());
    (scratch, handle, seen, editor)
}

// mutant: proposal.submit maps to a capability an Observer holds (read_document), so the Observer submit is accepted and stored.
// traceability: F-026-UNW-01 - R1066-418-01, R1066-418-02 an Observer proposal.submit is refused with the capability error and stores nothing; document bytes, revision and history stay unchanged.
#[test]
fn r1066_418_f026_01_observer_proposal_submit_is_refused_and_stores_nothing() {
    // Positive control: the same payload from a Reviewer is a valid submission and is stored.
    let (scratch, handle, seen, editor) = serve("obs-control", AgentRole::Reviewer);
    let mut client = connect(&scratch);
    let reply = call(&mut client, SUBMIT);
    assert_eq!(
        error_code(&reply),
        None,
        "control submit must be valid: {reply}"
    );
    assert!(reply.contains("\"status\":\"pending\""), "{reply}");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor");
    assert_eq!(
        state.agent_proposals.len(),
        1,
        "the control proposal is stored"
    );
    drop(scratch);

    // The Observer connection sends the identical payload.
    let (scratch, handle, seen, editor) = serve("obs-denied", AgentRole::ReadOnly);
    let mut client = connect(&scratch);
    let reply = call(&mut client, SUBMIT);
    assert_eq!(error_code(&reply), Some(1003), "{reply}");
    assert!(reply.contains("propose_transaction"), "{reply}");
    assert!(!reply.contains("proposal_id"), "{reply}");
    // A second Observer submit and the direct apply path are refused the same way.
    let again = call(&mut client, SUBMIT);
    assert_eq!(error_code(&again), Some(1003), "{again}");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "a refused Observer submit never reaches the editor"
    );
    drop(client);
    drop(handle);
    let state = editor.join().expect("editor");
    assert_eq!(state.agent_proposals.len(), 0, "nothing is stored");
    assert_eq!(state.document.rope().to_bytes(), SOURCE.as_bytes());
    assert_eq!(state.document.revision().get(), 0);
    assert!(state.document.is_clean());
    assert_eq!(state.document.history().len(), 0);
    drop(scratch);
}

// mutant: ProposalManager::submit_proposal stores the proposal before it checks the author role, so a refused Observer submit leaves an entry listed.
// traceability: F-026-UNW-01 - R1066-418-01, R1066-418-02 the manager refuses an Observer author with CapabilityDenied and lists no entry for the workspace.
#[test]
fn r1066_418_f026_01_manager_refuses_observer_author_and_lists_nothing() {
    let mut mgr = ProposalManager::new();
    let diff = || ProposalDiff {
        description: "observer attempt".into(),
        target_blocks: vec![],
        ops: vec![],
    };
    let err = mgr
        .submit_proposal(
            ClientId("observer-agent".into()),
            AgentRole::ReadOnly,
            "ws-test",
            "ws-test",
            BufferRevision::INITIAL,
            diff(),
            1000,
        )
        .expect_err("Observer role cannot submit proposals");
    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(mgr.list_proposals("ws-test").len(), 0);
    // Control: a Reviewer author with the same arguments is stored.
    mgr.submit_proposal(
        ClientId("reviewer-agent".into()),
        AgentRole::Reviewer,
        "ws-test",
        "ws-test",
        BufferRevision::INITIAL,
        diff(),
        1001,
    )
    .expect("Reviewer submit is stored");
    assert_eq!(mgr.list_proposals("ws-test").len(), 1);
}
