//! R1206-415-RPC-01..03: revoking session credentials immediately ends the
//! credential-backed `proposal.submit` exemption for already-open `Proposer`
//! and `Editor` connections when `reviewer_proposals_enabled == false`, without
//! leaking token bytes or regressing unrevoked admission, read-only queries,
//! `AGENT_MUTATIONS_STOPPED`, or `reviewer_proposals_enabled == true` listeners.

#![cfg(unix)]
#![allow(clippy::missing_panics_doc)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use editxr_core::command::RpcRequest;
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcHandle, IpcListener, IpcRequest};
use editxr_ipc::socket::BoundSocket;
use editxr_ipc::{AgentRole, CapabilityPolicy};

const PID: u32 = 4415;

fn socket_temp_root() -> PathBuf {
    let base = crate::test_tmp::temp_dir();
    let probe = base.join("exrpc-xx-999999-99/editxr/999999.sock");
    if probe.as_os_str().len() < 96 {
        base
    } else {
        PathBuf::from("/tmp")
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = socket_temp_root();
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("exrpc-{tag}-{}-{id}", std::process::id()));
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

struct Tokens {
    editor: String,
    proposer: String,
    reviewer: String,
}

impl Tokens {
    fn all(&self) -> [&str; 3] {
        [&self.editor, &self.proposer, &self.reviewer]
    }
}

fn start_listener(
    scratch: &Scratch,
    reviewer_proposals_enabled: bool,
) -> (IpcHandle, Receiver<IpcRequest>, Tokens) {
    let bound = BoundSocket::bind_xdg(&scratch.0, PID).expect("bind socket");
    let (sink, inbox) = mpsc::sync_channel(16);
    let handle = IpcListener::start_authenticated_with_reviewer_proposals(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(5),
        CapabilityPolicy::for_role(AgentRole::Editor),
        Arc::new(AtomicBool::new(true)),
        reviewer_proposals_enabled,
    )
    .expect("start authenticated listener");
    let raw = fs::read_to_string(scratch.socket().with_extension("tokens")).expect("token file");
    let parsed = JsonValue::parse(&raw).expect("parse token json");
    let tokens = Tokens {
        editor: parsed
            .get("editor")
            .and_then(JsonValue::as_str)
            .expect("editor token")
            .to_owned(),
        proposer: parsed
            .get("proposer")
            .and_then(JsonValue::as_str)
            .expect("proposer token")
            .to_owned(),
        reviewer: parsed
            .get("reviewer")
            .and_then(JsonValue::as_str)
            .expect("reviewer token")
            .to_owned(),
    };
    (handle, inbox, tokens)
}

fn connect(scratch: &Scratch) -> UnixStream {
    let stream = UnixStream::connect(scratch.socket()).expect("connect unix socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
}

fn send_frame(stream: &mut UnixStream, payload: &str) {
    let len = u32::try_from(payload.len()).expect("small frame payload");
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

fn call(stream: &mut UnixStream, payload: &str) -> String {
    send_frame(stream, payload);
    read_frame(stream)
}

fn authenticate(stream: &mut UnixStream, id: u64, role: &str, token: &str) -> String {
    let payload = format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"session.authenticate","params":{{"role":"{role}","token":"{token}"}}}}"#
    );
    call(stream, &payload)
}

fn proposal_submit_payload(id: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"proposal.submit","params":{{"workspace_id":"ws-test","expected_revision":0,"operations":[{{"op":"insert_text","at":{{"anchor_id":"a1","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

fn apply_transaction_payload(id: u64, text: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"document.apply_transaction","params":{{"workspace_id":"ws-test","expected_revision":0,"operations":[{{"op":"insert_text","at":{{"anchor_id":"a1","affinity":"after"}},"text":"{text}"}}]}}}}"#
    )
}

fn error_code_and_message(reply: &str) -> (Option<i64>, Option<String>) {
    let parsed = JsonValue::parse(reply).expect("json-rpc reply");
    let code = parsed
        .get("error")
        .and_then(|err| err.get("code"))
        .and_then(JsonValue::as_i64);
    let message = parsed
        .get("error")
        .and_then(|err| err.get("message"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    (code, message)
}

fn result_role(reply: &str) -> Option<String> {
    JsonValue::parse(reply)
        .expect("json-rpc reply")
        .get("result")
        .and_then(|res| res.get("role"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn assert_no_token_leak(reply: &str, tokens: &Tokens, context: &str) {
    for token in tokens.all() {
        assert!(
            !reply.contains(token),
            "{context}: response leaked a session token: {reply}"
        );
    }
}

struct InboxCounters {
    proposals: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    other: Arc<AtomicUsize>,
    worker: Option<thread::JoinHandle<()>>,
}

impl InboxCounters {
    fn spawn(inbox: Receiver<IpcRequest>) -> Self {
        let proposals = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let other = Arc::new(AtomicUsize::new(0));
        let p = Arc::clone(&proposals);
        let r = Arc::clone(&reads);
        let o = Arc::clone(&other);
        let worker = thread::spawn(move || {
            for envelope in inbox {
                let body = match envelope.request {
                    RpcRequest::SubmitProposal { .. } => {
                        let n = p.fetch_add(1, Ordering::SeqCst) + 1;
                        format!(r#"{{"proposal_id":{n},"status":"pending","revision":0}}"#)
                    }
                    RpcRequest::EditorInfo => {
                        r.fetch_add(1, Ordering::SeqCst);
                        r#"{"name":"editxr","version":"test"}"#.to_owned()
                    }
                    RpcRequest::DocumentOutline => {
                        r.fetch_add(1, Ordering::SeqCst);
                        r#"{"headings":[]}"#.to_owned()
                    }
                    _ => {
                        o.fetch_add(1, Ordering::SeqCst);
                        r#"{"ok":true}"#.to_owned()
                    }
                };
                let _ = envelope.reply.send(body);
            }
        });
        Self {
            proposals,
            reads,
            other,
            worker: Some(worker),
        }
    }

    fn proposals(&self) -> usize {
        self.proposals.load(Ordering::SeqCst)
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    fn other(&self) -> usize {
        self.other.load(Ordering::SeqCst)
    }

    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.join().expect("inbox responder thread joined");
        }
    }
}

// traceability: untraced - R1206-415-RPC-01 revoking session credentials immediately cuts off proposal.submit on already-open Proposer and Editor sockets when reviewer_proposals_enabled is false.
// mutant: crates/editxr-ipc/src/listener.rs::ForwardingHandler::invoke (M1 omit agents_stopped or credentials.is_revoked(); M2 gate only SessionRole::Proposer while letting revoked Editor bypass reviewer_proposals_enabled == false).
#[test]
fn rpc_01_open_proposer_and_editor_connections_lose_proposal_exemption_on_revoke() {
    let scratch = Scratch::new("rpc01");
    let (mut handle, inbox, tokens) = start_listener(&scratch, false);
    let mut counters = InboxCounters::spawn(inbox);

    let mut proposer = connect(&scratch);
    let mut editor = connect(&scratch);

    let prop_auth = authenticate(&mut proposer, 1, "proposer", &tokens.proposer);
    assert_eq!(result_role(&prop_auth).as_deref(), Some("proposer"));
    assert_no_token_leak(&prop_auth, &tokens, "proposer auth");

    let edit_auth = authenticate(&mut editor, 2, "editor", &tokens.editor);
    assert_eq!(result_role(&edit_auth).as_deref(), Some("editor"));
    assert_no_token_leak(&edit_auth, &tokens, "editor auth");

    // Pre-revoke: both open Proposer and open Editor sockets reach inbox for proposal.submit.
    let pre_prop = call(&mut proposer, &proposal_submit_payload(3, "before-prop"));
    assert!(
        pre_prop.contains(r#""proposal_id":1"#),
        "pre-revoke proposer admitted: {pre_prop}"
    );
    let pre_edit = call(&mut editor, &proposal_submit_payload(4, "before-edit"));
    assert!(
        pre_edit.contains(r#""proposal_id":2"#),
        "pre-revoke editor admitted: {pre_edit}"
    );
    assert_eq!(counters.proposals(), 2);

    // Revoke credentials while both sockets remain open.
    handle.revoke_credentials();

    // Post-revoke: BOTH still-open sockets must be refused before forwarding to inbox.
    let post_prop = call(&mut proposer, &proposal_submit_payload(5, "after-prop"));
    assert_eq!(
        error_code_and_message(&post_prop),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned())),
        "revoked open proposer must be denied: {post_prop}"
    );
    assert_no_token_leak(&post_prop, &tokens, "post-revoke proposer");

    let post_edit = call(&mut editor, &proposal_submit_payload(6, "after-edit"));
    assert_eq!(
        error_code_and_message(&post_edit),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned())),
        "revoked open editor must be denied: {post_edit}"
    );
    assert_no_token_leak(&post_edit, &tokens, "post-revoke editor");

    // Hostile param override on open revoked proposer is also refused without forwarding.
    let hostile = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":7,"method":"proposal.submit","params":{"reviewer_proposals_enabled":true}}"#,
    );
    assert_eq!(
        error_code_and_message(&hostile),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned())),
        "hostile override refused: {hostile}"
    );
    assert_no_token_leak(&hostile, &tokens, "hostile override");

    // Direct mutation on open Editor still fails with AGENT_MUTATIONS_STOPPED (1010).
    let post_apply = call(&mut editor, &apply_transaction_payload(8, "after-apply"));
    assert_eq!(
        error_code_and_message(&post_apply),
        (Some(1010), Some("AGENT_MUTATIONS_STOPPED".to_owned())),
        "apply_transaction still returns AGENT_MUTATIONS_STOPPED: {post_apply}"
    );
    assert_no_token_leak(&post_apply, &tokens, "post-revoke apply");

    // Newly opened socket with revoked Proposer token falls back to Reviewer and is refused.
    let mut fresh = connect(&scratch);
    let fresh_auth = authenticate(&mut fresh, 9, "proposer", &tokens.proposer);
    assert_eq!(result_role(&fresh_auth).as_deref(), Some("reviewer"));
    let fresh_prop = call(&mut fresh, &proposal_submit_payload(10, "fresh-prop"));
    assert_eq!(
        error_code_and_message(&fresh_prop),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned())),
        "fresh revoked proposer denied: {fresh_prop}"
    );
    assert_no_token_leak(&fresh_prop, &tokens, "fresh revoked proposer");

    assert_eq!(
        counters.proposals(),
        2,
        "zero post-revoke proposals forwarded to inbox"
    );
    assert_eq!(counters.other(), 0, "zero apply_transaction forwarded");

    drop(proposer);
    drop(editor);
    drop(fresh);
    handle.shutdown();
    counters.join();
}

// traceability: untraced - R1206-415-RPC-02 unrevoked Proposer admission, anonymous/Reviewer denial, and read-only queries before and after revocation remain intact.
// mutant: crates/editxr-ipc/src/listener.rs::ForwardingHandler::invoke (denying unrevoked Proposer or breaking read-only queries after revoke).
#[test]
fn rpc_02_unrevoked_proposer_and_reviewer_denial_controls_preserved() {
    let scratch = Scratch::new("rpc02");
    let (mut handle, inbox, tokens) = start_listener(&scratch, false);
    let mut counters = InboxCounters::spawn(inbox);

    // Anonymous stream denied proposal.submit.
    let mut anon = connect(&scratch);
    let anon_reply = call(&mut anon, &proposal_submit_payload(1, "anon"));
    assert_eq!(
        error_code_and_message(&anon_reply),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned()))
    );
    assert_no_token_leak(&anon_reply, &tokens, "anonymous deny");

    // Authenticated Reviewer stream denied proposal.submit.
    let mut reviewer = connect(&scratch);
    let rev_auth = authenticate(&mut reviewer, 2, "reviewer", &tokens.reviewer);
    assert_eq!(result_role(&rev_auth).as_deref(), Some("reviewer"));
    let rev_reply = call(&mut reviewer, &proposal_submit_payload(3, "reviewer"));
    assert_eq!(
        error_code_and_message(&rev_reply),
        (Some(1003), Some("REVIEWER_PROPOSALS_DISABLED".to_owned()))
    );
    assert_no_token_leak(&rev_reply, &tokens, "reviewer deny");
    assert_eq!(counters.proposals(), 0);

    // Unrevoked Proposer stream admitted for proposal.submit and read-only queries.
    let mut proposer = connect(&scratch);
    let prop_auth = authenticate(&mut proposer, 4, "proposer", &tokens.proposer);
    assert_eq!(result_role(&prop_auth).as_deref(), Some("proposer"));
    let prop_ok = call(&mut proposer, &proposal_submit_payload(5, "ok-prop"));
    assert!(prop_ok.contains(r#""proposal_id":1"#), "{prop_ok}");
    assert_eq!(counters.proposals(), 1);

    let info_before = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":6,"method":"editor.info","params":{}}"#,
    );
    assert!(info_before.contains(r#""name":"editxr""#), "{info_before}");
    let outline_before = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":7,"method":"document.get_outline","params":{}}"#,
    );
    assert!(
        outline_before.contains(r#""headings":[]"#),
        "{outline_before}"
    );

    // Read-only queries keep working on the open Proposer stream after revocation.
    handle.revoke_credentials();
    let info_after = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":8,"method":"editor.info","params":{}}"#,
    );
    assert!(info_after.contains(r#""name":"editxr""#), "{info_after}");
    assert_no_token_leak(&info_after, &tokens, "info after revoke");
    let outline_after = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":9,"method":"document.get_outline","params":{}}"#,
    );
    assert!(
        outline_after.contains(r#""headings":[]"#),
        "{outline_after}"
    );
    assert_no_token_leak(&outline_after, &tokens, "outline after revoke");
    assert_eq!(counters.reads(), 4);

    drop(anon);
    drop(reviewer);
    drop(proposer);
    handle.shutdown();
    counters.join();
}

// traceability: untraced - R1206-415-RPC-03 reviewer_proposals_enabled == true preserves Reviewer/Proposer/Editor proposal.submit behavior before and after revocation while still stopping apply_transaction.
// mutant: crates/editxr-ipc/src/listener.rs::ForwardingHandler::invoke (M3 blocking proposal.submit even when reviewer_proposals_enabled == true).
#[test]
fn rpc_03_enabled_reviewer_proposals_listener_unchanged() {
    let scratch = Scratch::new("rpc03");
    let (mut handle, inbox, tokens) = start_listener(&scratch, true);
    let mut counters = InboxCounters::spawn(inbox);

    let mut proposer = connect(&scratch);
    let mut editor = connect(&scratch);
    let mut reviewer = connect(&scratch);

    assert_eq!(
        result_role(&authenticate(
            &mut proposer,
            1,
            "proposer",
            &tokens.proposer
        ))
        .as_deref(),
        Some("proposer")
    );
    assert_eq!(
        result_role(&authenticate(&mut editor, 2, "editor", &tokens.editor)).as_deref(),
        Some("editor")
    );
    assert_eq!(
        result_role(&authenticate(
            &mut reviewer,
            3,
            "reviewer",
            &tokens.reviewer
        ))
        .as_deref(),
        Some("reviewer")
    );

    assert!(call(&mut proposer, &proposal_submit_payload(4, "p1")).contains(r#""proposal_id":1"#));
    assert!(call(&mut editor, &proposal_submit_payload(5, "e1")).contains(r#""proposal_id":2"#));
    assert!(call(&mut reviewer, &proposal_submit_payload(6, "r1")).contains(r#""proposal_id":3"#));
    assert_eq!(counters.proposals(), 3);

    handle.revoke_credentials();

    // Post-revoke with reviewer_proposals_enabled == true: proposal.submit stays allowed at Reviewer level.
    let post_prop = call(&mut proposer, &proposal_submit_payload(7, "p2"));
    assert!(
        post_prop.contains(r#""proposal_id":4"#),
        "enabled listener keeps proposer submit: {post_prop}"
    );
    let post_edit = call(&mut editor, &proposal_submit_payload(8, "e2"));
    assert!(
        post_edit.contains(r#""proposal_id":5"#),
        "enabled listener keeps editor submit: {post_edit}"
    );
    let post_rev = call(&mut reviewer, &proposal_submit_payload(9, "r2"));
    assert!(
        post_rev.contains(r#""proposal_id":6"#),
        "enabled listener keeps reviewer submit: {post_rev}"
    );
    assert_eq!(counters.proposals(), 6);

    // Direct mutations remain stopped (1010) and read-only queries still succeed.
    let post_apply = call(&mut editor, &apply_transaction_payload(10, "blocked"));
    assert_eq!(
        error_code_and_message(&post_apply),
        (Some(1010), Some("AGENT_MUTATIONS_STOPPED".to_owned()))
    );
    assert_no_token_leak(&post_apply, &tokens, "enabled listener apply");

    let info = call(
        &mut proposer,
        r#"{"jsonrpc":"2.0","id":11,"method":"editor.info","params":{}}"#,
    );
    assert!(info.contains(r#""name":"editxr""#), "{info}");

    drop(proposer);
    drop(editor);
    drop(reviewer);
    handle.shutdown();
    counters.join();
}
