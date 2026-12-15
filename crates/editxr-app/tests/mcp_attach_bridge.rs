//! Integration tests for `editxr mcp --attach` stdio MCP bridge (R1–R9, #1321).

#![cfg(unix)]
#![allow(clippy::missing_panics_doc)]

use std::fs::{self, DirBuilder, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use editxr_app::{parse_cli_args, CliCommand, McpAttachRole};
use editxr_core::command::{OpenLoaded, RpcEnvelope};
use editxr_core::state::{DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_core::{reduce, AppCommand, Effect};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, ClientId, DocumentRope, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::listener::{IpcHandle, IpcListener, IpcRequest};
use editxr_ipc::protocol::{jsonrpc_error, jsonrpc_success, ProtocolError};
use editxr_ipc::socket::BoundSocket;
use editxr_ipc::{AgentRole, CapabilityPolicy};

const SOURCE: &str = "# source\n";

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = Path::new("/tmp").join(format!("exmcp-{tag}-{}-{id}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create scratch runtime dir: {error}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn socket_path(&self, pid: u32) -> PathBuf {
        self.0.join("editxr").join(format!("{pid}.sock"))
    }

    fn tokens_path(&self, pid: u32) -> PathBuf {
        self.0.join("editxr").join(format!("{pid}.tokens"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn opened_state(target_revision: u64) -> EditorState {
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
                editor_instance_id: 11,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/doc.md"),
                path_generation: 1,
            },
            identity: DiskIdentity {
                len: SOURCE.len() as u64,
                modified: None,
                unix_ids: None,
                content_sha256: Some([3; 32]),
            },
            rope: DocumentRope::from_bytes(SOURCE.as_bytes()).expect("rope"),
            anchors,
            read_only: false,
        })),
    );
    assert!(effects.is_empty());
    state.workspace_id = Some("ws-bridge".into());
    for step in 0..target_revision {
        let rev = state.document.revision();
        let client_id = ClientId("setup".into());
        let transaction = Transaction {
            id: TransactionId(format!("setup-{step}")),
            origin: MutationOrigin::Agent {
                client_id: client_id.clone(),
            },
            base_revision: rev,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("a2".into()),
                    affinity: Affinity::After,
                },
                text: (step % 10).to_string(),
            }],
            metadata: TransactionMetadata::default(),
        };
        let _ = reduce(
            &mut state,
            AppCommand::Rpc(RpcEnvelope {
                client_id,
                request_id: format!("setup-{step}"),
                request: editxr_core::command::RpcRequest::ApplyTransaction {
                    transaction: Box::new(transaction),
                    workspace_id: Some("ws-bridge".into()),
                    expected_revision: Some(rev),
                },
            }),
        );
    }
    assert_eq!(state.document.revision().get(), target_revision);
    state
}

fn start_reducer(
    inbox: Receiver<IpcRequest>,
    state: EditorState,
) -> thread::JoinHandle<EditorState> {
    thread::spawn(move || {
        let mut state = state;
        for request in inbox {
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
    })
}

fn start_authenticated_listener(
    scratch: &Scratch,
    pid: u32,
    write_grant: bool,
    target_revision: u64,
) -> (IpcHandle, thread::JoinHandle<EditorState>) {
    let bound = BoundSocket::bind_xdg(scratch.path(), pid).expect("bind xdg socket");
    let (sink, inbox) = mpsc::sync_channel(16);
    let handle = IpcListener::start_authenticated(
        bound,
        Limits::default(),
        sink,
        Duration::from_secs(5),
        CapabilityPolicy::for_role(AgentRole::Editor),
        Arc::new(AtomicBool::new(write_grant)),
    )
    .expect("start authenticated listener");
    let reducer = start_reducer(inbox, opened_state(target_revision));
    (handle, reducer)
}

fn read_all_tokens(tokens_path: &Path) -> Vec<String> {
    let text = fs::read_to_string(tokens_path).expect("read tokens file");
    let parsed = JsonValue::parse(text.trim()).expect("parse tokens json");
    ["editor", "reviewer", "proposer"]
        .into_iter()
        .filter_map(|role| {
            parsed
                .get(role)
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        })
        .collect()
}

fn run_bridge(xdg: Option<&Path>, args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_editxr"));
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match xdg {
        Some(dir) => {
            cmd.env("XDG_RUNTIME_DIR", dir);
        }
        None => {
            cmd.env_remove("XDG_RUNTIME_DIR");
        }
    }
    let mut child = cmd.spawn().expect("spawn editxr");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(stdin_bytes);
    }
    child.wait_with_output().expect("wait editxr")
}

fn assert_single_line_stderr(stderr: &[u8]) -> String {
    let text = String::from_utf8(stderr.to_vec()).expect("stderr utf-8");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one stderr line, got {}: {text:?}",
        lines.len()
    );
    text
}

fn assert_no_tokens_in_output(output: &Output, tokens: &[String]) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for token in tokens {
        assert!(!token.is_empty());
        assert!(
            !stdout.contains(token.as_str()),
            "token leaked to stdout: {stdout:?}"
        );
        assert!(
            !stderr.contains(token.as_str()),
            "token leaked to stderr: {stderr:?}"
        );
    }
}

fn read_socket_frame(stream: &mut UnixStream) -> Option<String> {
    let mut header = [0_u8; 4];
    match stream.read_exact(&mut header) {
        Ok(()) => {}
        Err(_) => return None,
    }
    let len = u32::from_be_bytes(header) as usize;
    let mut body = vec![0_u8; len];
    stream.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

fn write_socket_frame(stream: &mut UnixStream, payload: &str) {
    let len = u32::try_from(payload.len()).expect("frame len");
    stream.write_all(&len.to_be_bytes()).expect("write len");
    stream.write_all(payload.as_bytes()).expect("write body");
    stream.flush().expect("flush socket");
}

fn write_fake_tokens(tokens_path: &Path, token: &str, mode: u32) {
    if let Some(parent) = tokens_path.parent() {
        fs::create_dir_all(parent).expect("create tokens parent");
    }
    let content = format!(
        "{{\"editor\":\"{token}-ed\",\"reviewer\":\"{token}-rv\",\"proposer\":\"{token}-pr\"}}\n"
    );
    fs::write(tokens_path, content).expect("write fake tokens");
    fs::set_permissions(tokens_path, Permissions::from_mode(mode)).expect("chmod fake tokens");
}

// mutant: emit a stdout line for notifications or default role to editor instead of reviewer
// traceability: untraced #1321 - R1 R2 R3 R4 R5 R6 live-socket relay, default reviewer role, notifications, token secrecy
#[test]
fn r1_r3_r5_relay_auth_and_notifications_over_live_socket() {
    let scratch = Scratch::new("relay");
    let pid = 41_001;
    let (handle, reducer) = start_authenticated_listener(&scratch, pid, true, 0);
    let tokens = read_all_tokens(&scratch.tokens_path(pid));

    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"1\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"editor_info\",\"arguments\":{}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"document_apply_transaction\",\"arguments\":{\"workspace_id\":\"ws-bridge\",\"expected_revision\":0,\"operations\":[{\"op\":\"insert_text\",\"at\":{\"anchor_id\":\"a2\",\"affinity\":\"after\"},\"text\":\"x\"}]}}}\n"
    );
    let output = run_bridge(Some(scratch.path()), &["mcp", "--attach"], input.as_bytes());
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}, stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_no_tokens_in_output(&output, &tokens);

    let stdout = String::from_utf8(output.stdout).expect("stdout utf-8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "notification must produce no output line; got {} lines: {stdout:?}",
        lines.len()
    );

    let r1 = JsonValue::parse(lines[0]).expect("reply 1");
    assert_eq!(r1.get("id").and_then(JsonValue::as_u64), Some(1));
    assert!(r1.get("result").is_some(), "initialize reply: {}", lines[0]);

    let r2 = JsonValue::parse(lines[1]).expect("reply 2");
    assert_eq!(r2.get("id").and_then(JsonValue::as_u64), Some(2));
    assert!(r2.get("result").and_then(|r| r.get("tools")).is_some());

    let r3 = JsonValue::parse(lines[2]).expect("reply 3");
    assert_eq!(r3.get("id").and_then(JsonValue::as_u64), Some(3));
    assert_eq!(
        r3.get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    // Default role is reviewer, so document_apply_transaction returns 1003 unchanged.
    let r4 = JsonValue::parse(lines[3]).expect("reply 4");
    assert_eq!(r4.get("id").and_then(JsonValue::as_u64), Some(4));
    assert_eq!(
        r4.get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1003)
    );

    drop(handle);
    let final_state = reducer.join().expect("reducer join");
    assert_eq!(final_state.document.revision().get(), 0);
}

// mutant: pick the first socket when multiple live sockets exist instead of exiting 1 listing all pids
// traceability: untraced #1321 - R2 zero live, stale socket, two live sockets list both pids, explicit --socket selects one
#[test]
fn r2_discovery_zero_and_multiple_live_sockets_refused() {
    let scratch = Scratch::new("disc");

    // Zero sockets under XDG_RUNTIME_DIR -> exit 1, 1-line stderr.
    let none = run_bridge(Some(scratch.path()), &["mcp", "--attach"], b"");
    assert_eq!(none.status.code(), Some(1));
    assert!(none.stdout.is_empty());
    let _ = assert_single_line_stderr(&none.stderr);

    // One stale (unbound) socket alone -> exit 1, 1-line stderr.
    let xdg_editxr = scratch.path().join("editxr");
    fs::create_dir_all(&xdg_editxr).expect("mkdir editxr");
    let stale_sock = scratch.socket_path(41_099);
    let stale_listener = UnixListener::bind(&stale_sock).expect("bind stale");
    drop(stale_listener);
    let only_stale = run_bridge(Some(scratch.path()), &["mcp", "--attach"], b"");
    assert_eq!(only_stale.status.code(), Some(1));
    assert!(only_stale.stdout.is_empty());
    let _ = assert_single_line_stderr(&only_stale.stderr);

    // Two live sockets (plus the stale socket above) -> exit 1, lists both live PIDs, never guesses.
    let pid_a = 41_111;
    let pid_b = 41_222;
    let (handle_a, reducer_a) = start_authenticated_listener(&scratch, pid_a, false, 0);
    let (handle_b, reducer_b) = start_authenticated_listener(&scratch, pid_b, false, 2);

    let multi = run_bridge(Some(scratch.path()), &["mcp", "--attach"], b"");
    assert_eq!(multi.status.code(), Some(1));
    assert!(multi.stdout.is_empty());
    let stderr = assert_single_line_stderr(&multi.stderr);
    assert!(
        stderr.contains(&pid_a.to_string()) && stderr.contains(&pid_b.to_string()),
        "stderr must list both live pids ({pid_a}, {pid_b}): {stderr:?}"
    );

    // Explicit --socket selects pid_b and sees its revision 2.
    let sock_b = scratch.socket_path(pid_b);
    let sock_b_str = sock_b.to_string_lossy().into_owned();
    let ping = "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"editor_info\",\"arguments\":{}}}\n";
    let explicit = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_b_str],
        ping.as_bytes(),
    );
    assert!(
        explicit.status.success(),
        "explicit --socket failed: {}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    let out = String::from_utf8(explicit.stdout).expect("utf8");
    assert!(
        out.contains("\\\"revision\\\":2"),
        "expected pid_b rev 2: {out}"
    );

    drop(handle_a);
    drop(handle_b);
    let _ = reducer_a.join();
    let _ = reducer_b.join();
}

// mutant: skip mode 0600 check on tokens file or print token in authentication error line
// traceability: untraced #1321 - R3 R4 tokens file permissions 0600, symlink refusal, missing file, bad token, no token leakage
#[test]
fn r3_r4_tokens_file_mode_symlink_and_no_token_leakage() {
    let scratch = Scratch::new("tok");
    let pid = 41_301;
    let (handle, reducer) = start_authenticated_listener(&scratch, pid, true, 0);
    let tokens_path = scratch.tokens_path(pid);
    let tokens = read_all_tokens(&tokens_path);
    let sock_str = scratch.socket_path(pid).to_string_lossy().into_owned();

    // Mode 0644 refused without leaking token.
    fs::set_permissions(&tokens_path, Permissions::from_mode(0o644)).expect("chmod 0644");
    let world = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_str],
        b"",
    );
    assert_eq!(world.status.code(), Some(1));
    assert!(world.stdout.is_empty());
    let _ = assert_single_line_stderr(&world.stderr);
    assert_no_tokens_in_output(&world, &tokens);

    // Mode 0640 refused without leaking token.
    fs::set_permissions(&tokens_path, Permissions::from_mode(0o640)).expect("chmod 0640");
    let group = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_str],
        b"",
    );
    assert_eq!(group.status.code(), Some(1));
    assert!(group.stdout.is_empty());
    assert_no_tokens_in_output(&group, &tokens);

    // Symlink tokens file pointing to a mode-0600 real file is refused.
    let saved_content = fs::read_to_string(&tokens_path).expect("read original tokens");
    let real_copy = scratch.path().join("real.tokens");
    fs::write(&real_copy, &saved_content).expect("write real copy");
    fs::set_permissions(&real_copy, Permissions::from_mode(0o600)).expect("chmod 0600");
    fs::remove_file(&tokens_path).expect("remove tokens");
    symlink(&real_copy, &tokens_path).expect("symlink tokens");
    let sym = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_str],
        b"",
    );
    assert_eq!(sym.status.code(), Some(1));
    assert!(sym.stdout.is_empty());
    let _ = assert_single_line_stderr(&sym.stderr);
    assert_no_tokens_in_output(&sym, &tokens);

    // Wrong editor token is refused and NEVER printed to stderr/stdout.
    fs::remove_file(&tokens_path).expect("remove symlink");
    let secret_wrong = "SECRET_WRONG_TOKEN_9f8e7d6c5b4a";
    write_fake_tokens(&tokens_path, secret_wrong, 0o600);
    let wrong = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_str, "--role", "editor"],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
    );
    assert_eq!(wrong.status.code(), Some(1));
    assert!(wrong.stdout.is_empty());
    let _ = assert_single_line_stderr(&wrong.stderr);
    assert_no_tokens_in_output(&wrong, &[secret_wrong.to_owned()]);
    assert_no_tokens_in_output(&wrong, &tokens);

    // Corrupt JSON tokens file containing a secret never echoes the secret.
    let secret_corrupt = "SECRET_CORRUPT_PAYLOAD_1a2b3c4d";
    fs::write(&tokens_path, format!("not json {{{secret_corrupt}")).expect("write corrupt");
    fs::set_permissions(&tokens_path, Permissions::from_mode(0o600)).expect("chmod 0600");
    let corrupt = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--socket", &sock_str],
        b"",
    );
    assert_eq!(corrupt.status.code(), Some(1));
    assert!(corrupt.stdout.is_empty());
    let _ = assert_single_line_stderr(&corrupt.stderr);
    assert_no_tokens_in_output(&corrupt, &[secret_corrupt.to_owned()]);

    // Restore original so listener cleanup succeeds cleanly.
    fs::write(&tokens_path, &saved_content).expect("restore tokens");
    fs::set_permissions(&tokens_path, Permissions::from_mode(0o600)).expect("chmod 0600");
    drop(handle);
    let _ = reducer.join();
}

// mutant: skip session.authenticate frame so role stays reviewer and writes are refused
// traceability: untraced #1321 - R3 editor role authenticates and mutates when granted; ungranted editor gets socket refusal
#[test]
fn r3_editor_role_authenticates_and_respects_socket_write_grant() {
    let apply_call = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"document_apply_transaction\",\"arguments\":{\"workspace_id\":\"ws-bridge\",\"expected_revision\":0,\"operations\":[{\"op\":\"insert_text\",\"at\":{\"anchor_id\":\"a2\",\"affinity\":\"after\"},\"text\":\"hello\\n\"}]}}}\n";

    // Case 1: writes allowed -> editor role mutates live document.
    let scratch_ok = Scratch::new("edok");
    let (handle_ok, reducer_ok) = start_authenticated_listener(&scratch_ok, 41_401, true, 0);
    let tokens_ok = read_all_tokens(&scratch_ok.tokens_path(41_401));
    let out_ok = run_bridge(
        Some(scratch_ok.path()),
        &["mcp", "--attach", "--role", "editor"],
        apply_call.as_bytes(),
    );
    assert!(
        out_ok.status.success(),
        "editor attach failed: {}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    assert_no_tokens_in_output(&out_ok, &tokens_ok);
    let reply_ok = JsonValue::parse(std::str::from_utf8(&out_ok.stdout).expect("utf8").trim())
        .expect("json reply");
    assert_eq!(
        reply_ok
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(false),
        "expected successful tool result: {reply_ok:?}"
    );
    drop(handle_ok);
    let final_ok = reducer_ok.join().expect("reducer ok");
    assert_eq!(final_ok.document.revision().get(), 1);
    assert!(String::from_utf8_lossy(&final_ok.document.rope().to_bytes()).contains("hello"));

    // Case 2: editor lacks write grant -> bridge does not raise privilege; socket returns 1003.
    let scratch_ro = Scratch::new("edro");
    let (handle_ro, reducer_ro) = start_authenticated_listener(&scratch_ro, 41_402, false, 0);
    let out_ro = run_bridge(
        Some(scratch_ro.path()),
        &["mcp", "--attach", "--role", "editor"],
        apply_call.as_bytes(),
    );
    assert!(
        out_ro.status.success(),
        "bridge should relay socket refusal cleanly: {}",
        String::from_utf8_lossy(&out_ro.stderr)
    );
    let reply_ro = JsonValue::parse(std::str::from_utf8(&out_ro.stdout).expect("utf8").trim())
        .expect("json reply");
    assert_eq!(
        reply_ro
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1003),
        "expected socket 1003 refusal: {reply_ro:?}"
    );
    drop(handle_ro);
    let final_ro = reducer_ro.join().expect("reducer ro");
    assert_eq!(final_ro.document.revision().get(), 0);

    // Case 3: proposer role authenticates as proposer and cannot apply transactions.
    let scratch_pr = Scratch::new("edpr");
    let (handle_pr, reducer_pr) = start_authenticated_listener(&scratch_pr, 41_403, true, 0);
    let pr_input =
        format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agent.identity\"}}\n{apply_call}");
    let out_pr = run_bridge(
        Some(scratch_pr.path()),
        &["mcp", "--attach", "--role", "proposer"],
        pr_input.as_bytes(),
    );
    assert!(
        out_pr.status.success(),
        "proposer attach failed: {}",
        String::from_utf8_lossy(&out_pr.stderr)
    );
    let pr_stdout = String::from_utf8(out_pr.stdout).expect("utf8");
    let pr_lines: Vec<&str> = pr_stdout.lines().collect();
    assert_eq!(pr_lines.len(), 2);
    let id_reply = JsonValue::parse(pr_lines[0]).expect("identity reply");
    assert_eq!(
        id_reply
            .get("result")
            .and_then(|r| r.get("role"))
            .and_then(JsonValue::as_str),
        Some("proposer")
    );
    let write_reply = JsonValue::parse(pr_lines[1]).expect("write reply");
    assert_eq!(
        write_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1003)
    );
    drop(handle_pr);
    let _ = reducer_pr.join();
}

// mutant: drop notifications before writing to the socket instead of forwarding them
// traceability: untraced #1321 - R5 notification is actually forwarded to the socket and produces zero stdout bytes
#[test]
fn r5_notification_is_forwarded_to_socket_with_zero_stdout() {
    let scratch = Scratch::new("notif");
    let sock_dir = scratch.path().join("editxr");
    fs::create_dir_all(&sock_dir).expect("mkdir editxr");
    let sock_path = scratch.socket_path(41_450);
    write_fake_tokens(&scratch.tokens_path(41_450), "tok-notif", 0o600);
    let listener = UnixListener::bind(&sock_path).expect("bind fake peer");

    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let auth_req = read_socket_frame(&mut stream).expect("auth req");
        let auth_id = JsonValue::parse(&auth_req)
            .expect("auth json")
            .get("id")
            .cloned();
        let auth_reply = jsonrpc_success(
            auth_id.as_ref(),
            &JsonValue::Object(vec![("role".into(), JsonValue::String("reviewer".into()))]),
        );
        write_socket_frame(&mut stream, &auth_reply);

        let mut received = Vec::new();
        while let Some(frame) = read_socket_frame(&mut stream) {
            received.push(frame);
        }
        received
    });

    let notif = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
    let output = run_bridge(Some(scratch.path()), &["mcp", "--attach"], notif.as_bytes());
    let received = peer.join().expect("peer join");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "notification must emit zero bytes on stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        received,
        vec!["{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"],
        "notification must be forwarded verbatim to the socket"
    );
}

// mutant: pass tools/call 1001 REVISION_CONFLICT through unchanged instead of rewriting to isError tool result
// traceability: untraced #1321 - R6 stale revision on tools/call becomes isError tool result naming expected and actual revisions; direct RPC passes through
#[test]
fn r6_stale_revision_on_tools_call_becomes_is_error_tool_result() {
    let scratch = Scratch::new("rev");
    let (handle, reducer) = start_authenticated_listener(&scratch, 41_501, true, 7);

    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{\"name\":\"document_apply_transaction\",\"arguments\":{\"workspace_id\":\"ws-bridge\",\"expected_revision\":3,\"operations\":[{\"op\":\"insert_text\",\"at\":{\"anchor_id\":\"a2\",\"affinity\":\"after\"},\"text\":\"stale\"}]}}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"document.apply_transaction\",\"params\":{\"workspace_id\":\"ws-bridge\",\"expected_revision\":3,\"operations\":[{\"op\":\"insert_text\",\"at\":{\"anchor_id\":\"a2\",\"affinity\":\"after\"},\"text\":\"stale\"}]}}\n"
    );
    let output = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--role", "editor"],
        input.as_bytes(),
    );
    assert!(
        output.status.success(),
        "stale rev test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 lines: {stdout:?}");

    // Line 1: tools/call 1001 rewritten to MCP tool error naming expected 3, current 7, and retry hint.
    let tool_reply = JsonValue::parse(lines[0]).expect("tool reply");
    assert_eq!(tool_reply.get("id").and_then(JsonValue::as_u64), Some(10));
    assert!(
        tool_reply.get("error").is_none(),
        "tools/call 1001 must not stay a bare JSON-RPC error: {}",
        lines[0]
    );
    let result = tool_reply.get("result").expect("result object");
    assert_eq!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(true),
        "isError must be true: {}",
        lines[0]
    );
    let text = result
        .get("content")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .expect("tool content text");
    assert!(
        text.contains('3') && text.contains('7'),
        "tool error text must name expected 3 and current 7: {text:?}"
    );
    assert!(
        text.to_ascii_lowercase().contains("retry"),
        "tool error text must carry a retry hint: {text:?}"
    );

    // Line 2: direct JSON-RPC document.apply_transaction 1001 passes through unchanged.
    let direct_reply = JsonValue::parse(lines[1]).expect("direct reply");
    assert_eq!(direct_reply.get("id").and_then(JsonValue::as_u64), Some(11));
    assert_eq!(
        direct_reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1001),
        "non-tools/call 1001 must pass through unchanged: {}",
        lines[1]
    );

    drop(handle);
    let _ = reducer.join();
}

// mutant: ignore error.data.expected_revision and error.data.actual_revision when rewriting tools/call 1001
// traceability: untraced #1321 - R6 data.expected_revision and data.actual_revision shape on tools/call 1001
#[test]
fn r6_protocol_error_data_revision_conflict_shape_is_rewritten() {
    let scratch = Scratch::new("revdata");
    let sock_dir = scratch.path().join("editxr");
    fs::create_dir_all(&sock_dir).expect("mkdir editxr");
    let sock_path = scratch.socket_path(41_502);
    let tokens_path = scratch.tokens_path(41_502);
    write_fake_tokens(&tokens_path, "tok-data", 0o600);
    let listener = UnixListener::bind(&sock_path).expect("bind fake peer");

    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let auth_req = read_socket_frame(&mut stream).expect("auth req");
        let auth_id = JsonValue::parse(&auth_req)
            .expect("auth json")
            .get("id")
            .cloned();
        let auth_reply = jsonrpc_success(
            auth_id.as_ref(),
            &JsonValue::Object(vec![("role".into(), JsonValue::String("editor".into()))]),
        );
        write_socket_frame(&mut stream, &auth_reply);

        let call_req = read_socket_frame(&mut stream).expect("call req");
        let call_id = JsonValue::parse(&call_req)
            .expect("call json")
            .get("id")
            .cloned();
        let conflict = jsonrpc_error(call_id.as_ref(), &ProtocolError::revision_conflict(3, 7));
        write_socket_frame(&mut stream, &conflict);
    });

    let req = "{\"jsonrpc\":\"2.0\",\"id\":\"rev-1\",\"method\":\"tools/call\",\"params\":{\"name\":\"document_apply_transaction\",\"arguments\":{}}}\n";
    let output = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach", "--role", "editor"],
        req.as_bytes(),
    );
    peer.join().expect("peer join");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = String::from_utf8(output.stdout).expect("utf8");
    let parsed = JsonValue::parse(line.trim()).expect("reply json");
    assert_eq!(parsed.get("id").and_then(JsonValue::as_str), Some("rev-1"));
    assert_eq!(
        parsed
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let text = parsed
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .expect("content text");
    assert!(text.contains('3') && text.contains('7'), "text: {text:?}");
}

// mutant: raise bridge_limits above 1 MiB or skip finish_eof unterminated-line check
// traceability: untraced #1321 - R7 1 MiB input/reply bounds, invalid UTF-8, unterminated EOF line fail closed
#[test]
fn r7_1mib_bounds_invalid_utf8_and_unterminated_eof_fail_closed() {
    let scratch = Scratch::new("lim");
    let (handle, reducer) = start_authenticated_listener(&scratch, 41_601, false, 0);

    // Oversized input line (1 MiB + 1).
    let mut oversized = vec![b'a'; 1024 * 1024 + 1];
    oversized.push(b'\n');
    let out_over = run_bridge(Some(scratch.path()), &["mcp", "--attach"], &oversized);
    assert_eq!(out_over.status.code(), Some(1));
    assert!(out_over.stdout.is_empty());
    let over_err = assert_single_line_stderr(&out_over.stderr);
    assert!(
        over_err.to_ascii_lowercase().contains("limit")
            || over_err.to_ascii_lowercase().contains("long")
            || over_err.to_ascii_lowercase().contains("large"),
        "oversized input stderr should report size limit: {over_err:?}"
    );

    // Invalid UTF-8 on stdin.
    let out_utf8 = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach"],
        b"{\"jsonrpc\":\"2.0\"\xff}\n",
    );
    assert_eq!(out_utf8.status.code(), Some(1));
    assert!(out_utf8.stdout.is_empty());
    let _ = assert_single_line_stderr(&out_utf8.stderr);

    // Unterminated line at stdin EOF.
    let out_eof = run_bridge(
        Some(scratch.path()),
        &["mcp", "--attach"],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}",
    );
    assert_eq!(out_eof.status.code(), Some(1));
    assert!(out_eof.stdout.is_empty());
    let _ = assert_single_line_stderr(&out_eof.stderr);

    drop(handle);
    let _ = reducer.join();

    // Oversized complete reply (1 MiB + 1) from peer must fail closed (not default 4 MiB).
    let scratch_reply = Scratch::new("limrep");
    let sock_dir = scratch_reply.path().join("editxr");
    fs::create_dir_all(&sock_dir).expect("mkdir editxr");
    let sock_path = scratch_reply.socket_path(41_602);
    write_fake_tokens(&scratch_reply.tokens_path(41_602), "tok-lim", 0o600);
    let listener = UnixListener::bind(&sock_path).expect("bind fake peer");

    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let auth_req = read_socket_frame(&mut stream).expect("auth");
        let auth_id = JsonValue::parse(&auth_req)
            .expect("auth json")
            .get("id")
            .cloned();
        let auth_reply = jsonrpc_success(
            auth_id.as_ref(),
            &JsonValue::Object(vec![("role".into(), JsonValue::String("reviewer".into()))]),
        );
        write_socket_frame(&mut stream, &auth_reply);

        let _ = read_socket_frame(&mut stream);
        // Send a complete valid JSON reply of exact size 1 MiB + 1 bytes.
        let prefix = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"";
        let suffix = "\"}";
        let pad_len = (1024 * 1024 + 1) - prefix.len() - suffix.len();
        let mut big = String::with_capacity(1024 * 1024 + 1);
        big.push_str(prefix);
        big.extend(std::iter::repeat_n('x', pad_len));
        big.push_str(suffix);
        assert_eq!(big.len(), 1024 * 1024 + 1);
        let declared = u32::try_from(big.len()).expect("u32");
        let _ = stream.write_all(&declared.to_be_bytes());
        let _ = stream.write_all(big.as_bytes());
        let _ = stream.flush();
    });

    let out_big_reply = run_bridge(
        Some(scratch_reply.path()),
        &["mcp", "--attach"],
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
    );
    peer.join().expect("peer join");
    assert_eq!(out_big_reply.status.code(), Some(1));
    assert!(out_big_reply.stdout.is_empty());
    let rep_err = assert_single_line_stderr(&out_big_reply.stderr);
    assert!(
        rep_err.to_ascii_lowercase().contains("limit")
            || rep_err.to_ascii_lowercase().contains("large")
            || rep_err.to_ascii_lowercase().contains("exceed"),
        "oversized reply stderr should report size limit: {rep_err:?}"
    );
}

// mutant: exit 0 instead of 1 when the editor socket closes before or mid-reply
// traceability: untraced #1321 - R8 peer socket close before or mid-reply exits 1 with no partial or invented output
#[test]
fn r8_editor_socket_close_exits_1_without_partial_or_invented_reply() {
    for truncate_mid_frame in [false, true] {
        let scratch = Scratch::new(if truncate_mid_frame {
            "eofmid"
        } else {
            "eofimm"
        });
        let sock_dir = scratch.path().join("editxr");
        fs::create_dir_all(&sock_dir).expect("mkdir editxr");
        let sock_path = scratch.socket_path(41_701);
        write_fake_tokens(&scratch.tokens_path(41_701), "tok-eof", 0o600);
        let listener = UnixListener::bind(&sock_path).expect("bind fake peer");

        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let auth_req = read_socket_frame(&mut stream).expect("auth");
            let auth_id = JsonValue::parse(&auth_req)
                .expect("auth json")
                .get("id")
                .cloned();
            let auth_reply = jsonrpc_success(
                auth_id.as_ref(),
                &JsonValue::Object(vec![("role".into(), JsonValue::String("reviewer".into()))]),
            );
            write_socket_frame(&mut stream, &auth_reply);

            let _ = read_socket_frame(&mut stream);
            if truncate_mid_frame {
                // Declare 64 bytes, write only 10 bytes, then drop/close.
                let _ = stream.write_all(&64_u32.to_be_bytes());
                let _ = stream.write_all(b"{\"jsonrpc\"");
                let _ = stream.flush();
            }
            drop(stream);
        });

        let out = run_bridge(
            Some(scratch.path()),
            &["mcp", "--attach"],
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
        );
        peer.join().expect("peer join");
        assert_eq!(out.status.code(), Some(1));
        assert!(
            out.stdout.is_empty(),
            "must print no partial or invented reply: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        let _ = assert_single_line_stderr(&out.stderr);
    }
}

// mutant: route bare `editxr mcp` to McpAttach instead of Open
// traceability: untraced #1321 - R9 bare `editxr mcp` parses as opening file `mcp`; extra args on `mcp --attach` are usage errors
#[test]
fn r9_cli_bare_mcp_is_file_and_attach_rejects_extra_args() {
    match parse_cli_args(["mcp"]) {
        Ok(CliCommand::Open { options, .. }) => assert_eq!(options.path, PathBuf::from("mcp")),
        other => panic!("bare `editxr mcp` must parse as opening file `mcp`, got {other:?}"),
    }
    assert_eq!(
        parse_cli_args(["mcp", "--attach"]),
        Ok(CliCommand::McpAttach {
            socket: None,
            role: McpAttachRole::Reviewer,
        })
    );
    assert_eq!(
        parse_cli_args([
            "mcp",
            "--attach",
            "--role",
            "proposer",
            "--socket",
            "/tmp/a.sock"
        ]),
        Ok(CliCommand::McpAttach {
            socket: Some(PathBuf::from("/tmp/a.sock")),
            role: McpAttachRole::Proposer,
        })
    );
    assert!(parse_cli_args(["mcp", "--attach", "unexpected"]).is_err());
    assert!(parse_cli_args(["mcp", "--attach", "--unknown"]).is_err());
    assert!(parse_cli_args(["mcp", "--attach", "--role", "admin"]).is_err());

    for bad_args in [
        &["mcp", "--attach", "--unknown"][..],
        &["mcp", "--attach", "extra.md"][..],
        &["mcp", "--attach", "--role", "admin"][..],
    ] {
        let out = run_bridge(None, bad_args, b"");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected usage error exit 2 for {bad_args:?}"
        );
        assert!(
            out.stdout.is_empty(),
            "mcp --attach usage error must keep stdout empty: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        let _ = assert_single_line_stderr(&out.stderr);
    }
}
