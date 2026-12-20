//! Real private-socket tests for explicit local IPC resume (F-027 / #419).

use super::*;
use editxr_core::command::{OpenLoaded, RpcRequest};
use editxr_core::state::{DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget};
use editxr_core::{reduce, AppCommand, Effect};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, BufferRevision, DocumentRope, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};
use editxr_ipc::json::JsonValue;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

const INITIAL_SOURCE: &str = "# source\n";

struct Runtime(PathBuf);

impl Runtime {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let pid = std::process::id();
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("exr-{pid}-{seq}");
        let preferred = crate::test_tmp::temp_dir().join(&name);
        let sample_socket = preferred.join("editxr").join(format!("{pid}.sock"));
        let path = if sample_socket.as_os_str().len() <= 96 {
            preferred
        } else {
            Path::new("/tmp").join(name)
        };
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .expect("private runtime directory");
        Self(path)
    }

    fn socket(&self) -> PathBuf {
        self.0
            .join("editxr")
            .join(format!("{}.sock", std::process::id()))
    }

    fn tokens(&self) -> PathBuf {
        self.socket().with_extension("tokens")
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live_host(runtime: &Runtime, writes: bool, reviewer_proposals: bool) -> IpcHost {
    IpcHost::start_for_runtime(
        Some(runtime.0.clone()),
        std::process::id(),
        writes,
        reviewer_proposals,
        Duration::from_secs(2),
    )
    .expect("start authenticated local IPC host")
}

fn token(path: &Path, name: &str) -> String {
    let raw = fs::read_to_string(path).expect("token file");
    let JsonValue::Object(fields) = JsonValue::parse(&raw).expect("token JSON") else {
        panic!("token object");
    };
    fields
        .into_iter()
        .find_map(|(key, value)| {
            (key == name).then(|| match value {
                JsonValue::String(tok) => tok,
                _ => panic!("token string"),
            })
        })
        .expect("token field")
}

fn send_frame(stream: &mut UnixStream, body: &[u8]) -> io::Result<()> {
    let len = u32::try_from(body.len()).expect("small IPC frame");
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(body)
}

fn read_frame(stream: &mut UnixStream) -> io::Result<String> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let size = usize::try_from(u32::from_be_bytes(header)).expect("frame len");
    let mut reply = vec![0; size];
    stream.read_exact(&mut reply)?;
    Ok(String::from_utf8(reply).expect("JSON-RPC UTF-8"))
}

fn exchange(stream: &mut UnixStream, body: &[u8]) -> io::Result<String> {
    send_frame(stream, body)?;
    read_frame(stream)
}

fn authenticate_role(stream: &mut UnixStream, role: &str, tok: &str) -> String {
    let request = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session.authenticate\",\"params\":{{\"role\":\"{role}\",\"token\":\"{tok}\"}}}}"
    );
    exchange(stream, request.as_bytes()).expect("authentication response")
}

fn connect(runtime: &Runtime) -> UnixStream {
    let stream = UnixStream::connect(runtime.socket()).expect("connect to private listener");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    stream
}

fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::yield_now();
    }
    condition()
}

fn doc_text(state: &EditorState) -> String {
    String::from_utf8(state.document.rope().to_bytes()).expect("document UTF-8")
}

fn opened_state() -> EditorState {
    let mut anchors = AnchorTable::new();
    for (id, offset) in [("a1", 0), ("a2", INITIAL_SOURCE.len())] {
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
            identity: DiskIdentity {
                len: u64::try_from(INITIAL_SOURCE.len()).expect("len"),
                modified: None,
                unix_ids: None,
                content_sha256: Some([1; 32]),
            },
            rope: DocumentRope::from_bytes(INITIAL_SOURCE.as_bytes()).expect("rope"),
            anchors,
            read_only: false,
        })),
    );
    assert!(effects.is_empty());
    state.workspace_id = Some("ws-test".into());
    state
}

fn apply_direct(id: u32, workspace: &str, revision: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"document.apply_transaction","params":{{"workspace_id":"{workspace}","expected_revision":{revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"a2","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

fn apply_direct_alias(id: u32, workspace: &str, revision: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"document_apply_transaction","params":{{"workspace_id":"{workspace}","expected_revision":{revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"a2","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

fn apply_mcp_tool(id: u32, workspace: &str, revision: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{{"workspace_id":"{workspace}","expected_revision":{revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"a2","affinity":"after"}},"text":"{text}"}}]}}}}}}"#
    )
}

fn submit_proposal(id: u32, workspace: &str, revision: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"proposal.submit","params":{{"workspace_id":"{workspace}","expected_revision":{revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"a2","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

fn error_code(reply: &str) -> Option<i64> {
    JsonValue::parse(reply)
        .ok()?
        .get("error")?
        .get("code")?
        .as_i64()
}

fn assert_refused_or_closed(outcome: &io::Result<String>, context: &str) {
    if let Ok(reply) = outcome {
        assert!(error_code(reply).is_some(), "{context}: {reply}");
    }
}

fn drain_host_into_reducer(host: &mut IpcHost, state: &mut EditorState) -> usize {
    let mut reduced = 0;
    loop {
        let batch = host.take_batch();
        if batch.is_empty() {
            break;
        }
        for envelope in batch {
            let client_id = envelope.client_id.clone();
            let request_id = envelope.request_id.clone();
            if matches!(envelope.request, RpcRequest::ApplyTransaction { .. })
                && !host.writes_enabled()
            {
                let body = host.write_denial_body(&client_id);
                host.route_send_rpc(&client_id, &request_id, body);
                host.finish(&client_id, &request_id);
                continue;
            }
            reduced += 1;
            let effects = reduce(state, AppCommand::Rpc(envelope));
            for effect in effects {
                if let Effect::SendRpc {
                    client_id,
                    request_id,
                    body,
                } = effect
                {
                    host.route_send_rpc(&client_id, &request_id, &body);
                }
            }
            host.finish(&client_id, &request_id);
        }
    }
    reduced
}

fn run_client_while_draining(
    host: &mut IpcHost,
    state: &mut EditorState,
    mut stream: UnixStream,
    payload: String,
) -> (UnixStream, io::Result<String>) {
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let result = exchange(&mut stream, payload.as_bytes());
        let _ = done_tx.try_send(());
        (stream, result)
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let _ = drain_host_into_reducer(host, state);
        if done_rx.try_recv().is_ok() {
            break;
        }
        thread::yield_now();
    }
    handle.join().expect("client thread")
}

fn write_counting_app_server_stub(dir: &Path, counter_file: &Path) -> PathBuf {
    let stub = dir.join("fake-codex-app-server");
    let script = format!(
        "#!/bin/sh\nprintf 'spawn\\n' >> '{}'\nprintf '%s\\n' '{{\"event\":\"thread.started\",\"thread_id\":\"th-srg04\"}}'\nprintf '%s\\n' '{{\"event\":\"approval.requested\",\"thread_id\":\"th-srg04\",\"request_id\":\"req-srg04\",\"category\":\"edit\",\"intent\":\"ins\"}}'\nsleep 30\n",
        counter_file.display()
    );
    stub_writer::write_executable_stub(&stub, script).expect("write stub");
    stub
}

fn assert_running_repeat_resume_keeps_tokens(host: &mut IpcHost, runtime: &Runtime) {
    let before_bytes = fs::read(runtime.tokens()).expect("token bytes before");
    let before_meta = fs::symlink_metadata(runtime.tokens()).expect("token meta before");
    assert_eq!(host.resume_agent_writes(), Ok(false));
    assert!(host.writes_enabled());
    assert_eq!(
        fs::read(runtime.tokens()).expect("token bytes after"),
        before_bytes
    );
    let after_meta = fs::symlink_metadata(runtime.tokens()).expect("token meta after");
    assert_eq!(
        (after_meta.dev(), after_meta.ino()),
        (before_meta.dev(), before_meta.ino()),
        "running repeat resume must not rotate credentials"
    );
}

fn assert_fresh_role_and_guard_controls(
    host: &mut IpcHost,
    state: &mut EditorState,
    runtime: &Runtime,
) {
    let new_reviewer = token(&runtime.tokens(), "reviewer");
    let new_proposer = token(&runtime.tokens(), "proposer");
    let new_editor = token(&runtime.tokens(), "editor");

    let mut reviewer = connect(runtime);
    assert!(authenticate_role(&mut reviewer, "reviewer", &new_reviewer)
        .contains("\"role\":\"reviewer\""));
    for payload in [
        apply_direct(20, "ws-test", 0, "REV_DIRECT\n"),
        apply_mcp_tool(21, "ws-test", 0, "REV_MCP\n"),
    ] {
        let reply = exchange(&mut reviewer, payload.as_bytes()).expect("reviewer refusal");
        assert_eq!(error_code(&reply), Some(1003), "{reply}");
    }

    let mut proposer = connect(runtime);
    assert!(authenticate_role(&mut proposer, "proposer", &new_proposer)
        .contains("\"role\":\"proposer\""));
    for payload in [
        apply_direct(22, "ws-test", 0, "PROP_DIRECT\n"),
        apply_mcp_tool(23, "ws-test", 0, "PROP_MCP\n"),
    ] {
        let reply = exchange(&mut proposer, payload.as_bytes()).expect("proposer refusal");
        assert_eq!(error_code(&reply), Some(1003), "{reply}");
    }
    let (_proposer, prop_reply) = run_client_while_draining(
        host,
        state,
        proposer,
        submit_proposal(24, "ws-test", 0, "PROPOSED\n"),
    );
    assert!(error_code(&prop_reply.expect("proposal submit reply")).is_none());
    assert_eq!(state.agent_proposals.len(), 1);
    assert_eq!(state.document.revision().get(), 0);

    let mut editor = connect(runtime);
    assert!(authenticate_role(&mut editor, "editor", &new_editor).contains("\"role\":\"editor\""));

    let (editor, stale_rev_reply) = run_client_while_draining(
        host,
        state,
        editor,
        apply_direct(30, "ws-test", 999, "STALE_REV\n"),
    );
    assert_eq!(
        error_code(&stale_rev_reply.expect("stale rev reply")),
        Some(1001)
    );
    assert_eq!(state.document.revision().get(), 0);

    let (editor, foreign_ws_reply) = run_client_while_draining(
        host,
        state,
        editor,
        apply_direct(31, "ws-foreign", 0, "FOREIGN_WS\n"),
    );
    assert_eq!(
        error_code(&foreign_ws_reply.expect("foreign ws reply")),
        Some(1002)
    );
    assert_eq!(state.document.revision().get(), 0);

    let (editor, direct_ok) = run_client_while_draining(
        host,
        state,
        editor,
        apply_direct(32, "ws-test", 0, "DIRECT\n"),
    );
    assert!(error_code(&direct_ok.expect("direct ok")).is_none());
    assert_eq!(state.document.revision().get(), 1);

    let (editor, mcp_ok) = run_client_while_draining(
        host,
        state,
        editor,
        apply_mcp_tool(33, "ws-test", 1, "MCP\n"),
    );
    assert!(error_code(&mcp_ok.expect("mcp ok")).is_none());
    assert_eq!(state.document.revision().get(), 2);

    let (_editor, alias_ok) = run_client_while_draining(
        host,
        state,
        editor,
        apply_direct_alias(34, "ws-test", 2, "ALIAS\n"),
    );
    assert!(error_code(&alias_ok.expect("alias ok")).is_none());
    assert_eq!(state.document.revision().get(), 3);
    assert_eq!(doc_text(state), "# source\nDIRECT\nMCP\nALIAS\n");
}

fn assert_token_collision_and_bind_failures_stay_closed(client: &ClientId) {
    // Colliding symlink and mode-0600 regular file at token path refuse and preserve bytes.
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let old_editor = token(&runtime.tokens(), "editor");
    host.stop_agent_writes();
    assert!(!runtime.tokens().exists());

    let victim = runtime.0.join("victim");
    fs::write(&victim, b"victim-intact").expect("write victim");
    symlink(&victim, runtime.tokens()).expect("symlink token collision");
    let link_before = fs::symlink_metadata(runtime.tokens()).expect("link meta");
    let err = host
        .resume_agent_writes()
        .expect_err("symlink at token path must refuse");
    assert!(!err.contains(&old_editor));
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(client).contains("\"code\":1010"));
    let link_after = fs::symlink_metadata(runtime.tokens()).expect("link meta after");
    assert!(link_after.file_type().is_symlink());
    assert_eq!(
        (link_after.dev(), link_after.ino()),
        (link_before.dev(), link_before.ino())
    );
    assert_eq!(fs::read(&victim).expect("victim bytes"), b"victim-intact");

    fs::remove_file(runtime.tokens()).expect("remove symlink");
    fs::write(runtime.tokens(), b"foreign-0600-bytes").expect("write foreign 0600");
    fs::set_permissions(runtime.tokens(), Permissions::from_mode(0o600)).expect("chmod 0600");
    let foreign_before = fs::symlink_metadata(runtime.tokens()).expect("foreign meta");
    let err = host
        .resume_agent_writes()
        .expect_err("foreign mode-0600 token file must refuse");
    assert!(!err.contains(&old_editor));
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(client).contains("\"code\":1010"));
    let foreign_after = fs::symlink_metadata(runtime.tokens()).expect("foreign meta after");
    assert_eq!(
        (foreign_after.dev(), foreign_after.ino()),
        (foreign_before.dev(), foreign_before.ino())
    );
    assert_eq!(
        fs::read(runtime.tokens()).expect("foreign bytes"),
        b"foreign-0600-bytes"
    );
    host.shutdown();

    // Failed listener recreation: foreign regular file at socket path and missing runtime dir.
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let old_editor = token(&runtime.tokens(), "editor");
    host.stop_agent_writes();
    fs::remove_file(runtime.socket()).expect("unlink stopped socket");
    fs::write(runtime.socket(), b"foreign-socket-bytes").expect("write foreign socket entry");
    let sock_before = fs::symlink_metadata(runtime.socket()).expect("foreign sock meta");
    let err = host
        .resume_agent_writes()
        .expect_err("foreign file at socket path must refuse bind");
    assert!(!err.contains(&old_editor));
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(client).contains("\"code\":1010"));
    assert!(!host.can_resume_agent_writes());
    assert!(!runtime.tokens().exists());
    let sock_after = fs::symlink_metadata(runtime.socket()).expect("foreign sock meta after");
    assert_eq!(
        (sock_after.dev(), sock_after.ino()),
        (sock_before.dev(), sock_before.ino())
    );
    assert_eq!(
        fs::read(runtime.socket()).expect("foreign sock bytes"),
        b"foreign-socket-bytes"
    );
    host.shutdown();

    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    host.stop_agent_writes();
    fs::remove_dir_all(&runtime.0).expect("remove runtime dir");
    assert!(host.resume_agent_writes().is_err());
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(client).contains("\"code\":1010"));
    assert!(!host.can_resume_agent_writes());
    host.shutdown();
}

fn assert_reviewer_proposals_disabled(runtime: &Runtime, id: u32, revision: u64) {
    let rev_tok = token(&runtime.tokens(), "reviewer");
    let mut rev = connect(runtime);
    assert!(authenticate_role(&mut rev, "reviewer", &rev_tok).contains("\"role\":\"reviewer\""));
    let reply = exchange(
        &mut rev,
        submit_proposal(id, "ws-test", revision, "REV_DISALLOWED\n").as_bytes(),
    )
    .expect("reviewer proposal denied");
    assert_eq!(error_code(&reply), Some(1003), "{reply}");
    assert!(reply.contains("REVIEWER_PROPOSALS_DISABLED"), "{reply}");
}

fn apply_human_insert(state: &mut EditorState, base_rev: u64, text: &str) -> SourceTarget {
    let target = SourceTarget {
        document_key: state.document_key.expect("document_key"),
        path_key: state.path_key.clone().expect("path_key"),
    };
    let tx = Transaction {
        id: TransactionId("human:1".into()),
        origin: MutationOrigin::HumanInput,
        base_revision: BufferRevision::from_u64(base_rev),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("a2".into()),
                affinity: Affinity::After,
            },
            text: text.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let _ = reduce(
        state,
        AppCommand::SemanticEdit {
            target: target.clone(),
            transaction: tx,
            anchors: Vec::new(),
        },
    );
    target
}

// traceability: untraced - F-027-STA-01 #419 explicit resume installs a fresh authenticated local IPC generation and refuses old credentials and held connections (SRG-01, SRG-02); spec/ears/requirements.yaml untouched per slice scope.
// mutant: M1 re-enable old grant or reuse old credentials without replacing the authenticated generation
#[test]
fn srg_01_fresh_generation_accepts_only_new_credentials() {
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let mut state = opened_state();
    let old_editor = token(&runtime.tokens(), "editor");
    let old_proposer = token(&runtime.tokens(), "proposer");
    assert!(host.writes_enabled());
    assert!(!host.can_resume_agent_writes());

    let mut old_open = connect(&runtime);
    assert!(authenticate_role(&mut old_open, "editor", &old_editor).contains("\"role\":\"editor\""));

    host.stop_agent_writes();
    assert!(!host.writes_enabled());
    assert!(host.can_resume_agent_writes());
    assert!(!runtime.tokens().exists(), "Stop removes old credentials");
    assert!(host
        .write_denial_body(&ClientId("ipc_1".into()))
        .contains("\"code\":1010"));

    let stopped_apply = exchange(
        &mut old_open,
        apply_direct(2, "ws-test", 0, "STOPPED").as_bytes(),
    )
    .expect("stopped apply reply");
    assert_eq!(error_code(&stopped_apply), Some(1010), "{stopped_apply}");
    let (mut old_open, read_reply) = run_client_while_draining(
        &mut host,
        &mut state,
        old_open,
        r#"{"jsonrpc":"2.0","id":3,"method":"editor.info"}"#.to_owned(),
    );
    assert!(read_reply
        .expect("read succeeds while stopped")
        .contains("\"workspace_id\":\"ws-test\""));

    assert_eq!(host.resume_agent_writes(), Ok(true));
    assert!(host.writes_enabled());
    assert!(!host.can_resume_agent_writes());

    // 1. Old already-open Editor connection from the stopped generation is closed.
    let old_open_after = exchange(
        &mut old_open,
        apply_direct(4, "ws-test", 0, "OLD_OPEN").as_bytes(),
    );
    assert!(
        old_open_after.is_err(),
        "old open connection must be closed after resume: {old_open_after:?}"
    );
    assert_eq!(drain_host_into_reducer(&mut host, &mut state), 0);
    assert_eq!(state.document.revision().get(), 0);

    // 2. Old credentials remain invalid on fresh connections.
    let mut stale_editor = connect(&runtime);
    let stale_reply = authenticate_role(&mut stale_editor, "editor", &old_editor);
    assert!(
        stale_reply.contains("\"role\":\"reviewer\""),
        "old editor token must remain revoked: {stale_reply}"
    );
    let stale_apply = exchange(
        &mut stale_editor,
        apply_direct(5, "ws-test", 0, "STALE_TOK").as_bytes(),
    )
    .expect("stale token refusal");
    assert_eq!(error_code(&stale_apply), Some(1003), "{stale_apply}");

    let mut stale_proposer = connect(&runtime);
    let stale_prop_reply = authenticate_role(&mut stale_proposer, "proposer", &old_proposer);
    assert!(
        stale_prop_reply.contains("\"role\":\"reviewer\""),
        "old proposer token must remain revoked: {stale_prop_reply}"
    );

    // 3. New generation credentials are private (0600) and admit a fresh Editor mutation.
    assert_eq!(
        fs::metadata(runtime.tokens())
            .expect("new tokens meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let new_editor = token(&runtime.tokens(), "editor");
    let mut fresh = connect(&runtime);
    let fresh_auth = authenticate_role(&mut fresh, "editor", &new_editor);
    assert!(
        fresh_auth.contains("\"role\":\"editor\""),
        "fresh credentials must bind Editor: {fresh_auth}"
    );
    let (_fresh, commit_reply) = run_client_while_draining(
        &mut host,
        &mut state,
        fresh,
        apply_direct(6, "ws-test", 0, "FRESH\n"),
    );
    assert!(error_code(&commit_reply.expect("fresh apply reply")).is_none());
    assert_eq!(state.document.revision().get(), 1);
    assert_eq!(doc_text(&state), "# source\nFRESH\n");
    host.shutdown();
}

// traceability: untraced - F-027-UNW-01 #419 open connections and queued mutations from a stopped generation never reach the reducer after resume, while fresh authorized Editor mutations enforce direct/MCP aliases, role ceilings, and revision/workspace guards (SRG-02, SRG-05); spec/ears/requirements.yaml untouched per slice scope.
// mutant: M4 retain or replay old inbox requests across resume
#[test]
fn srg_02_old_open_and_queued_requests_never_revive() {
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let mut state = opened_state();
    let old_editor = token(&runtime.tokens(), "editor");

    let mut old_open = connect(&runtime);
    assert!(authenticate_role(&mut old_open, "editor", &old_editor).contains("\"role\":\"editor\""));

    let mut old_queued = connect(&runtime);
    assert!(
        authenticate_role(&mut old_queued, "editor", &old_editor).contains("\"role\":\"editor\"")
    );
    let queued_thread = thread::spawn(move || {
        exchange(
            &mut old_queued,
            apply_direct(10, "ws-test", 0, "OLD_QUEUED\n").as_bytes(),
        )
    });
    assert!(
        wait_until(|| host.has_outstanding()),
        "queued generation-1 mutation must arrive in flight before Stop"
    );
    thread::yield_now();

    host.stop_agent_writes();
    assert_eq!(host.resume_agent_writes(), Ok(true));
    assert!(
        host.last_resume_discarded_inbox() >= 1,
        "causal barrier must prove a real queued gen-1 request was discarded on resume"
    );

    let queued_outcome = queued_thread.join().expect("queued thread joined");
    assert_refused_or_closed(&queued_outcome, "queued gen-1 mutation must not succeed");

    assert_eq!(
        drain_host_into_reducer(&mut host, &mut state),
        0,
        "no stopped-generation request may reach the reducer after resume"
    );
    assert_eq!(state.document.revision().get(), 0);
    assert_eq!(doc_text(&state), INITIAL_SOURCE);

    for payload in [
        apply_direct(11, "ws-test", 0, "OLD_OPEN_DIRECT\n"),
        apply_mcp_tool(12, "ws-test", 0, "OLD_OPEN_MCP\n"),
    ] {
        let outcome = exchange(&mut old_open, payload.as_bytes());
        assert_refused_or_closed(&outcome, "old open connection must never commit");
    }
    assert_eq!(drain_host_into_reducer(&mut host, &mut state), 0);
    assert_eq!(state.document.revision().get(), 0);

    assert_fresh_role_and_guard_controls(&mut host, &mut state, &runtime);
    assert!(!doc_text(&state).contains("OLD_QUEUED"));
    assert!(!doc_text(&state).contains("OLD_OPEN"));
    host.shutdown();
}

// traceability: untraced - F-027-STA-01 #419 originally write-disabled, listener-less, shutting-down, or colliding/failing hosts refuse resume, stay denied, and preserve foreign entries without leaking credentials (SRG-03, SRG-05); spec/ears/requirements.yaml untouched per slice scope.
// mutant: M2 set grant or clear stop before failed bind; M3 accept resume on an originally writes=false host
#[test]
fn srg_03_initial_authority_and_restart_failure_stay_closed() {
    let client = ClientId("ipc_1".into());

    // Originally write-disabled host cannot acquire write authority (kills M3).
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, false, true);
    let old_editor = token(&runtime.tokens(), "editor");
    assert!(!host.writes_enabled());
    assert!(!host.can_resume_agent_writes());
    let pre_err = host
        .resume_agent_writes()
        .expect_err("write-disabled host must refuse before stop");
    assert!(!pre_err.contains(&old_editor));
    assert!(!host.writes_enabled());
    host.stop_agent_writes();
    assert!(!host.can_resume_agent_writes());
    let post_err = host
        .resume_agent_writes()
        .expect_err("write-disabled host must refuse after stop");
    assert!(!post_err.contains(&old_editor));
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));
    assert!(!runtime.tokens().exists());
    host.shutdown();

    // Host with no real listener refuses resume.
    let (_sink, inbox) = mpsc::sync_channel(1);
    let mut host = IpcHost::new(None, inbox);
    host.stop_agent_writes();
    assert!(!host.can_resume_agent_writes());
    assert!(host.resume_agent_writes().is_err());
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));

    // Shutting-down hosts (stop_accepting and shutdown) refuse resume.
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    host.stop_accepting();
    assert!(!host.can_resume_agent_writes());
    assert!(host.resume_agent_writes().is_err());
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));
    assert!(!runtime.tokens().exists());
    host.shutdown();

    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    host.shutdown();
    assert!(!host.can_resume_agent_writes());
    assert!(host.resume_agent_writes().is_err());
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));
    assert!(!runtime.tokens().exists());

    assert_token_collision_and_bind_failures_stay_closed(&client);
}

fn assert_second_stop_and_resume_cycle(
    host: &mut IpcHost,
    state: &mut EditorState,
    runtime: &Runtime,
    client: &ClientId,
    gen1_editor: &str,
    target: SourceTarget,
) {
    assert_running_repeat_resume_keeps_tokens(host, runtime);
    assert_reviewer_proposals_disabled(runtime, 10, 2);
    let gen2_editor = token(&runtime.tokens(), "editor");

    let mut ed2 = connect(runtime);
    assert!(authenticate_role(&mut ed2, "editor", &gen2_editor).contains("\"role\":\"editor\""));
    host.stop_agent_writes();
    assert!(!host.writes_enabled());
    assert!(!runtime.tokens().exists());
    assert!(host.write_denial_body(client).contains("\"code\":1010"));
    let ed2_stopped = exchange(
        &mut ed2,
        apply_direct(12, "ws-test", 2, "STOPPED_GEN2\n").as_bytes(),
    )
    .expect("gen2 stopped apply");
    assert_eq!(error_code(&ed2_stopped), Some(1010), "{ed2_stopped}");

    assert_eq!(host.resume_agent_writes(), Ok(true));
    let gen3_editor = token(&runtime.tokens(), "editor");
    for stale_tok in [gen1_editor, gen2_editor.as_str()] {
        let mut old_client = connect(runtime);
        assert!(authenticate_role(&mut old_client, "editor", stale_tok)
            .contains("\"role\":\"reviewer\""));
    }
    let mut ed3 = connect(runtime);
    assert!(authenticate_role(&mut ed3, "editor", &gen3_editor).contains("\"role\":\"editor\""));
    let (_ed3, ed3_ok) =
        run_client_while_draining(host, state, ed3, apply_direct(13, "ws-test", 2, "GEN3\n"));
    assert!(error_code(&ed3_ok.expect("gen3 edit")).is_none());
    assert_eq!(doc_text(state), "# source\nGEN1\nHUMAN\nGEN3\n");

    let _ = reduce(state, AppCommand::SemanticUndo { target });
    assert_eq!(doc_text(state), "# source\nGEN1\nHUMAN\n");
    assert_eq!(state.agent_proposals.len(), 1);
}

// traceability: untraced - F-027-STA-01 #419 running repeat resume does not rotate credentials, second Stop/resume revokes with 1010 and rotates cleanly, reviewer_proposals=false and editor state/proposals/history/human authority are preserved, and stopped vendor sessions stay disconnected (SRG-04, SRG-05); spec/ears/requirements.yaml untouched per slice scope.
// mutant: M5 restart vendor link or restore a stopped approval on resume
#[test]
fn srg_04_repeat_resume_and_second_stop_preserve_state() {
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, false);
    let mut state = opened_state();
    let client = ClientId("ipc_1".into());

    assert_running_repeat_resume_keeps_tokens(&mut host, &runtime);
    let gen1_editor = token(&runtime.tokens(), "editor");
    let gen1_proposer = token(&runtime.tokens(), "proposer");

    assert_reviewer_proposals_disabled(&runtime, 1, 0);
    let mut prop1 = connect(&runtime);
    assert!(
        authenticate_role(&mut prop1, "proposer", &gen1_proposer).contains("\"role\":\"proposer\"")
    );
    let (_prop1, prop_ok) = run_client_while_draining(
        &mut host,
        &mut state,
        prop1,
        submit_proposal(2, "ws-test", 0, "KEPT_PROPOSAL\n"),
    );
    assert!(error_code(&prop_ok.expect("proposer ok")).is_none());
    assert_eq!(state.agent_proposals.len(), 1);

    let mut ed1 = connect(&runtime);
    assert!(authenticate_role(&mut ed1, "editor", &gen1_editor).contains("\"role\":\"editor\""));
    let (_ed1, edit1_ok) = run_client_while_draining(
        &mut host,
        &mut state,
        ed1,
        apply_direct(3, "ws-test", 0, "GEN1\n"),
    );
    assert!(error_code(&edit1_ok.expect("gen1 edit")).is_none());
    assert_eq!(state.document.revision().get(), 1);

    let counter_file = runtime.0.join("vendor-spawns.log");
    let stub = write_counting_app_server_stub(&runtime.0, &counter_file);
    host.connect_codex_app_server(&stub, &[], false)
        .expect("connect stub");
    assert!(wait_until(|| {
        let _ = host.take_batch();
        host.codex_app_server_pending_approval().is_some()
    }));
    assert_eq!(
        fs::read_to_string(&counter_file)
            .expect("spawn count")
            .lines()
            .count(),
        1
    );

    host.stop_agent_writes();
    host.stop_agent_writes();
    assert!(!host.writes_enabled());
    assert!(host.codex_app_server_disconnected());
    assert!(host.codex_app_server_pending_approval().is_none());
    let target = apply_human_insert(&mut state, 1, "HUMAN\n");
    assert_eq!(state.document.revision().get(), 2);
    assert_eq!(doc_text(&state), "# source\nGEN1\nHUMAN\n");

    assert_eq!(host.resume_agent_writes(), Ok(true));
    assert!(host.writes_enabled());
    assert_eq!(doc_text(&state), "# source\nGEN1\nHUMAN\n");
    assert_eq!(state.document.revision().get(), 2);
    assert_eq!(state.agent_proposals.len(), 1);
    assert!(host.codex_app_server_disconnected());
    assert!(
        host.codex_app_server_pending_approval().is_none(),
        "resume must not restore or replay stopped approval"
    );
    assert_eq!(
        host.serve_codex_app_server_request("probe")
            .expect_err("vendor stays disconnected")
            .reason,
        "thread-disconnected"
    );
    assert_eq!(
        fs::read_to_string(&counter_file)
            .expect("spawn count after resume")
            .lines()
            .count(),
        1
    );

    assert_second_stop_and_resume_cycle(
        &mut host,
        &mut state,
        &runtime,
        &client,
        &gen1_editor,
        target,
    );
    host.shutdown();
}

// traceability: untraced - F-027-STA-01 #419 pending trusted IPC shutdown in host.inbox or host.pending is never bypassed by stop_agent_writes + resume_agent_writes (SRG-03, SRG-05); spec/ears/requirements.yaml untouched per slice scope.
// mutant: M6 omit ShutdownService / post-shutdown shutdown_requested refusal in take_batch and resume_agent_writes
#[test]
fn srg_03_pending_ipc_shutdown_never_resumes() {
    let client = ClientId("ipc_shutdown".into());

    // 1. Trusted IPC shutdown still queued in host.inbox before take_batch().
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let old_editor = token(&runtime.tokens(), "editor");
    let mut conn = connect(&runtime);
    assert!(authenticate_role(&mut conn, "editor", &old_editor).contains("\"role\":\"editor\""));
    let shutdown_thread = thread::spawn(move || {
        exchange(
            &mut conn,
            br#"{"jsonrpc":"2.0","id":91,"method":"shutdown"}"#,
        )
    });
    assert!(
        wait_until(|| !host.writes_enabled() && host.has_outstanding()),
        "trusted shutdown must revoke write_grant and queue ShutdownService in inbox"
    );
    host.stop_agent_writes();
    let err = host
        .resume_agent_writes()
        .expect_err("pending ShutdownService in inbox must refuse resume");
    assert!(err.contains("shutdown"), "{err}");
    assert!(!err.contains(&old_editor));
    let _ = shutdown_thread.join();
    assert!(!host.writes_enabled());
    assert!(!host.can_resume_agent_writes());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));
    assert!(!runtime.tokens().exists());
    assert!(host.resume_agent_writes().is_err());
    host.shutdown();

    // 2. Trusted IPC shutdown already moved into host.pending by take_batch() before route_send_rpc().
    let runtime = Runtime::new();
    let mut host = live_host(&runtime, true, true);
    let old_editor = token(&runtime.tokens(), "editor");
    let mut conn = connect(&runtime);
    assert!(authenticate_role(&mut conn, "editor", &old_editor).contains("\"role\":\"editor\""));
    let shutdown_thread = thread::spawn(move || {
        exchange(
            &mut conn,
            br#"{"jsonrpc":"2.0","id":92,"method":"shutdown"}"#,
        )
    });
    assert!(
        wait_until(|| !host.writes_enabled() && host.has_outstanding()),
        "trusted shutdown must queue ShutdownService"
    );
    // One take_batch() can return an empty batch on a loaded host before the
    // queued request is visible, so collect batches until the request is seen or
    // the wait_until deadline ends (SRG03-FLK-01).
    let mut batch = Vec::new();
    let surfaced = wait_until(|| {
        batch.extend(host.take_batch());
        batch
            .iter()
            .any(|envelope| matches!(envelope.request, RpcRequest::ShutdownService))
    });
    assert!(surfaced, "take_batch must surface ShutdownService");
    host.stop_agent_writes();
    assert!(
        !host.can_resume_agent_writes(),
        "can_resume_agent_writes must be false once take_batch observes ShutdownService"
    );
    let err = host
        .resume_agent_writes()
        .expect_err("pending ShutdownService after take_batch must refuse resume");
    assert!(err.contains("shutdown"), "{err}");
    assert!(!err.contains(&old_editor));
    assert!(!host.writes_enabled());
    assert!(host.write_denial_body(&client).contains("\"code\":1010"));
    assert!(!runtime.tokens().exists());
    host.shutdown();
    let _ = shutdown_thread.join();
}
