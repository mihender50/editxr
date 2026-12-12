//! Explicit Command Palette local IPC resume and unsupported-cancellation tests (F-027 / #419).

#![cfg(unix)]

use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use editxr_core::command_palette::{PaletteContext, RESUME_AGENT_WRITES_COMMAND_TITLE};
use editxr_ipc::json::JsonValue;

use super::tests::create_test_app;
use super::EditorApp;
use crate::ipc_host::IpcHost;

struct Runtime(PathBuf);

impl Runtime {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let pid = std::process::id();
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("exr-app-{pid}-{seq}");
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

fn live_host(runtime: &Runtime, writes: bool) -> IpcHost {
    IpcHost::start_for_runtime(
        Some(runtime.0.clone()),
        std::process::id(),
        writes,
        false,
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

fn connect(runtime: &Runtime) -> UnixStream {
    UnixStream::connect(runtime.socket()).expect("connect to private listener")
}

fn exchange_with_app(app: &mut EditorApp, stream: &mut UnixStream, body: &[u8]) -> JsonValue {
    let len = u32::try_from(body.len()).expect("small IPC frame");
    stream.write_all(&len.to_be_bytes()).expect("write header");
    stream.write_all(body).expect("write payload");
    stream
        .set_read_timeout(Some(Duration::from_millis(10)))
        .expect("short poll read timeout");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut header = [0u8; 4];
    loop {
        app.drain_ipc_requests();
        match stream.read_exact(&mut header) {
            Ok(()) => break,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) && Instant::now() < deadline =>
            {
                thread::yield_now();
            }
            Err(err) => panic!("failed reading IPC response header: {err}"),
        }
    }
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("body read timeout");
    let size = usize::try_from(u32::from_be_bytes(header)).expect("frame len");
    let mut reply = vec![0u8; size];
    stream.read_exact(&mut reply).expect("read IPC body");
    let text = String::from_utf8(reply).expect("JSON-RPC UTF-8");
    JsonValue::parse(&text).expect("valid JSON-RPC response")
}

fn authenticate_role(
    app: &mut EditorApp,
    stream: &mut UnixStream,
    role: &str,
    tok: &str,
) -> Option<String> {
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"session.authenticate","params":{{"role":"{role}","token":"{tok}"}}}}"#
    );
    exchange_with_app(app, stream, req.as_bytes())
        .get("result")
        .and_then(|r| r.get("role"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn first_heading_anchor(app: &mut EditorApp, stream: &mut UnixStream) -> (String, String) {
    let outline = exchange_with_app(
        app,
        stream,
        br#"{"jsonrpc":"2.0","id":2,"method":"document.get_outline"}"#,
    );
    let workspace = outline
        .get("result")
        .and_then(|r| r.get("workspace_id"))
        .and_then(JsonValue::as_str)
        .expect("workspace_id")
        .to_owned();
    let block_id = outline
        .get("result")
        .and_then(|r| r.get("headings"))
        .and_then(JsonValue::as_array)
        .and_then(|h| h.first())
        .and_then(|h| h.get("block_id"))
        .and_then(JsonValue::as_str)
        .expect("heading block_id");
    let block_req = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"document.get_block","params":{{"block_id":"{block_id}"}}}}"#
    );
    let anchor_id = exchange_with_app(app, stream, block_req.as_bytes())
        .get("result")
        .and_then(|r| r.get("anchor_id"))
        .and_then(JsonValue::as_str)
        .expect("anchor_id")
        .to_owned();
    (workspace, anchor_id)
}

fn apply_insert(
    app: &mut EditorApp,
    stream: &mut UnixStream,
    id: u32,
    workspace: &str,
    expected_revision: u64,
    anchor_id: &str,
    text: &str,
) -> JsonValue {
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"document.apply_transaction","params":{{"workspace_id":"{workspace}","expected_revision":{expected_revision},"operations":[{{"op":"insert_text","at":{{"anchor_id":"{anchor_id}","affinity":"after"}},"text":"{text}"}}]}}}}"#
    );
    exchange_with_app(app, stream, req.as_bytes())
}

fn assert_cancellation_refused(app: &mut EditorApp, stream: &mut UnixStream) {
    for cancel_req in [
        r#"{"jsonrpc":"2.0","id":60,"method":"$/cancelRequest","params":{"id":5}}"#,
        r#"{"jsonrpc":"2.0","id":61,"method":"agent.cancel","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{"name":"agent_cancel","arguments":{}}}"#,
    ] {
        let reply = exchange_with_app(app, stream, cancel_req.as_bytes());
        assert_eq!(
            reply
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32601),
            "cancellation request must be refused: {reply:?}"
        );
    }
}

fn run_palette_query(app: &mut EditorApp, query: &str) {
    app.open_command_palette();
    app.command_palette.set_query(query);
    app.handle_command_palette_key("enter");
}

// traceability: F-027 - Command Palette explicit resume installs a fresh authenticated IPC generation after Stop, preserves committed edits and pending proposals, refuses unsupported cancellation RPCs, rejects revoked tokens, and stops again cleanly
// mutant: EditorApp::handle_command_palette_key omits "agent.resume_writes" dispatch or EditorApp::resume_agents leaves writes disabled / reuses revoked credentials
#[test]
fn f027_explicit_ipc_resume_palette_action_installs_fresh_generation_and_re_stops() {
    let runtime = Runtime::new();
    let (mut app, _dir) = create_test_app("# Heading\nbody\n");
    app.attach_ipc(live_host(&runtime, true));
    assert!(app.status_line(120).0.contains("agent writes: on"));

    let gen1_editor = token(&runtime.tokens(), "editor");
    let gen1_proposer = token(&runtime.tokens(), "proposer");

    // Pre-stop resume via Command Palette is an explicit no-op without rotating tokens.
    run_palette_query(&mut app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(
        app.notification.as_deref(),
        Some("Agent writes already active")
    );
    assert!(app.ipc.as_ref().unwrap().writes_enabled());
    assert_eq!(token(&runtime.tokens(), "editor"), gen1_editor);

    // Generation 1 writer commits one transaction; proposer stores one pending proposal.
    let mut writer1 = connect(&runtime);
    assert_eq!(
        authenticate_role(&mut app, &mut writer1, "editor", &gen1_editor).as_deref(),
        Some("editor")
    );
    let (workspace, anchor_id) = first_heading_anchor(&mut app, &mut writer1);

    let mut proposer1 = connect(&runtime);
    assert_eq!(
        authenticate_role(&mut app, &mut proposer1, "proposer", &gen1_proposer).as_deref(),
        Some("proposer")
    );
    let proposal_payload = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"proposal.submit","params":{{"workspace_id":"{workspace}","expected_revision":0,"operations":[{{"op":"insert_text","at":{{"anchor_id":"{anchor_id}","affinity":"after"}},"text":"Proposed\n"}}]}}}}"#
    );
    let proposal_reply = exchange_with_app(&mut app, &mut proposer1, proposal_payload.as_bytes());
    assert_eq!(
        proposal_reply
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(JsonValue::as_str),
        Some("pending")
    );
    assert_eq!(app.editor_state.agent_proposals.len(), 1);

    let tx1_res = apply_insert(
        &mut app,
        &mut writer1,
        5,
        &workspace,
        0,
        &anchor_id,
        "Gen1\n",
    );
    assert_eq!(
        tx1_res
            .get("result")
            .and_then(|r| r.get("revision"))
            .and_then(JsonValue::as_u64),
        Some(1)
    );
    assert_cancellation_refused(&mut app, &mut writer1);

    // Human invokes Global Stop via normative chord; held writer fails closed with 1010.
    app.handle_key("ctrl+shift+esc");
    assert_eq!(app.notification.as_deref(), Some("Agent writes stopped"));
    assert!(!app.status_line(120).0.contains("agent writes: on"));
    assert!(!runtime.tokens().exists());
    assert!(app.ipc.as_ref().unwrap().can_resume_agent_writes());
    assert_cancellation_refused(&mut app, &mut writer1);
    let stopped_res = apply_insert(&mut app, &mut writer1, 6, &workspace, 1, &anchor_id, "No\n");
    assert_eq!(
        stopped_res
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1010)
    );
    assert_eq!(app.editor_state.document.revision().get(), 1);
    assert_eq!(app.editor_state.agent_proposals.len(), 1);

    // Human explicitly restarts agent access via Command Palette.
    run_palette_query(&mut app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(app.notification.as_deref(), Some("Agent writes resumed"));
    assert!(app.status_line(120).0.contains("agent writes: on"));
    assert!(!app.ipc.as_ref().unwrap().can_resume_agent_writes());
    let gen2_editor = token(&runtime.tokens(), "editor");
    assert_ne!(gen2_editor, gen1_editor, "resume must mint fresh tokens");

    verify_post_resume_and_second_stop(
        &mut app,
        &runtime,
        &workspace,
        &anchor_id,
        &gen1_editor,
        &gen2_editor,
    );
}

fn verify_post_resume_and_second_stop(
    app: &mut EditorApp,
    runtime: &Runtime,
    workspace: &str,
    gen1_anchor: &str,
    gen1_editor: &str,
    gen2_editor: &str,
) {
    // Old revoked token binds only reviewer on the new generation and cannot write.
    let mut stale_client = connect(runtime);
    assert_eq!(
        authenticate_role(app, &mut stale_client, "editor", gen1_editor).as_deref(),
        Some("reviewer")
    );
    let stale_res = apply_insert(
        app,
        &mut stale_client,
        7,
        workspace,
        1,
        gen1_anchor,
        "Stale\n",
    );
    assert_eq!(
        stale_res
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1003)
    );

    // Fresh generation writer authenticates with new token and commits transaction #2.
    let mut writer2 = connect(runtime);
    assert_eq!(
        authenticate_role(app, &mut writer2, "editor", gen2_editor).as_deref(),
        Some("editor")
    );
    let (_, anchor2_id) = first_heading_anchor(app, &mut writer2);
    let tx2_res = apply_insert(app, &mut writer2, 10, workspace, 1, &anchor2_id, "Gen2\n");
    assert_eq!(
        tx2_res
            .get("result")
            .and_then(|r| r.get("revision"))
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    let text = String::from_utf8(app.editor_state.document.rope().to_bytes()).unwrap();
    assert!(
        text.contains("Gen1\n") && text.contains("Gen2\n"),
        "{text:?}"
    );
    assert_eq!(app.editor_state.agent_proposals.len(), 1);

    // A second Stop via Command Palette revokes the resumed generation cleanly.
    run_palette_query(app, "agent");
    assert_eq!(app.notification.as_deref(), Some("Agent writes stopped"));
    assert!(!app.status_line(120).0.contains("agent writes: on"));
    assert!(!runtime.tokens().exists());
    let tx3_res = apply_insert(app, &mut writer2, 11, workspace, 2, &anchor2_id, "No\n");
    assert_eq!(
        tx3_res
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(1010)
    );
}

// traceability: F-027 - explicit Command Palette resume refuses ungranted hosts, missing listeners, read-only buffers, pending shutdown, and higher-priority modal input owners
// mutant: EditorApp::resume_agents skips readonly or non_palette_modal_owns_input check or widens originally write-disabled hosts
#[test]
fn f027_explicit_ipc_resume_refuses_readonly_ungranted_shutdown_and_modal_owners() {
    // 1. No IPC host attached.
    let (mut no_ipc_app, _dir1) = create_test_app("Alpha\n");
    run_palette_query(&mut no_ipc_app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(
        no_ipc_app.notification.as_deref(),
        Some("cannot resume agent writes without a live local IPC listener")
    );

    // 2. Host originally started with writes disabled cannot be widened by Stop + Resume.
    let ungranted_rt = Runtime::new();
    let (mut ungranted_app, _dir2) = create_test_app("Alpha\n");
    ungranted_app.attach_ipc(live_host(&ungranted_rt, false));
    ungranted_app.handle_key("ctrl+shift+esc");
    run_palette_query(&mut ungranted_app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(
        ungranted_app.notification.as_deref(),
        Some("cannot resume agent writes: host was started with writes disabled")
    );
    assert!(!ungranted_app.ipc.as_ref().unwrap().writes_enabled());
    assert!(!ungranted_app
        .status_line(120)
        .0
        .contains("agent writes: on"));

    // 3. Read-only buffer refuses resume even on a stopped originally write-enabled host.
    let ro_rt = Runtime::new();
    let (mut ro_app, _dir3) = create_test_app("Alpha\n");
    ro_app.attach_ipc(live_host(&ro_rt, true));
    ro_app.handle_key("ctrl+shift+esc");
    ro_app.readonly = true;
    run_palette_query(&mut ro_app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(
        ro_app.notification.as_deref(),
        Some("Cannot resume agent writes: document is read-only")
    );
    assert!(!ro_app.ipc.as_ref().unwrap().writes_enabled());
    assert!(!ro_rt.tokens().exists());

    // 4. Higher-priority modal input owner blocks direct palette dispatch.
    ro_app.readonly = false;
    ro_app.tabs.open_prompt = Some(String::new());
    ro_app.command_palette.open(PaletteContext {
        agent_permitted: true,
        active_capabilities: vec!["agent_control".into()],
        ..PaletteContext::default()
    });
    ro_app
        .command_palette
        .set_query(RESUME_AGENT_WRITES_COMMAND_TITLE);
    ro_app.handle_command_palette_key("enter");
    assert!(
        !ro_app.ipc.as_ref().unwrap().writes_enabled(),
        "higher-priority modal owner must block direct resume dispatch"
    );
    assert!(!ro_rt.tokens().exists());

    // Clearing the modal owner allows explicit resume.
    ro_app.tabs.open_prompt = None;
    run_palette_query(&mut ro_app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(ro_app.notification.as_deref(), Some("Agent writes resumed"));
    assert!(ro_app.ipc.as_ref().unwrap().writes_enabled());

    // 5. Shutdown/stop_accepting blocks any subsequent resume.
    ro_app.ipc.as_mut().unwrap().stop_accepting();
    run_palette_query(&mut ro_app, RESUME_AGENT_WRITES_COMMAND_TITLE);
    assert_eq!(
        ro_app.notification.as_deref(),
        Some("cannot resume agent writes after shutdown has begun")
    );
    assert!(!ro_app.ipc.as_ref().unwrap().writes_enabled());
}
