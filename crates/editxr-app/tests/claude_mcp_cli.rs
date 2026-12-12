//! End-to-end tests for `editxr integrations claude mcp [--workspace DIR] FILE` (F-020, #412, ruling 1093).
//!
//! Exercises the real `editxr` binary over stdio pipes using fake Claude clients and temporary
//! directories only; never invokes real Claude, never makes network calls, and never writes user
//! or project configuration.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use editxr_ipc::claude::{
    ClaudeCodeAdapter, ClaudeMcpProfile, ClaudePermissionProfile, ClaudeProgressReport,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::ndjson::{self, LineDecoder};
use editxr_ipc::service::InMemoryControlService;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(doc_bytes: &[u8]) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-claude-mcp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in ["home", "workspace", "xdg_runtime", "bin"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("xdg_runtime"), fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        fs::write(root.join("home/claude.json"), b"owner configuration").unwrap();
        fs::write(root.join("workspace/doc.md"), doc_bytes).unwrap();
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn workspace(&self) -> PathBuf {
        self.root.join("workspace")
    }

    fn xdg_runtime(&self) -> PathBuf {
        self.root.join("xdg_runtime")
    }

    fn doc(&self) -> PathBuf {
        self.workspace().join("doc.md")
    }

    fn spawn_mcp(&self, extra_args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_editxr"))
            .current_dir(self.workspace())
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home())
            .env("XDG_RUNTIME_DIR", self.xdg_runtime())
            .args(["integrations", "claude", "mcp"])
            .args(extra_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn editxr integrations claude mcp")
    }

    fn run_mcp(&self, extra_args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_editxr"))
            .current_dir(self.workspace())
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home())
            .env("XDG_RUNTIME_DIR", self.xdg_runtime())
            .args(["integrations", "claude", "mcp"])
            .args(extra_args)
            .stdin(Stdio::null())
            .output()
            .expect("run editxr integrations claude mcp")
    }

    fn assert_user_config_untouched(&self) {
        assert_eq!(
            fs::read(self.home().join("claude.json")).unwrap(),
            b"owner configuration",
            "user configuration must never be modified"
        );
        let home_entries: Vec<_> = fs::read_dir(self.home())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            home_entries,
            vec![std::ffi::OsString::from("claude.json")],
            "no extra files may be written to HOME: {home_entries:?}"
        );
        let xdg_entries: Vec<_> = fs::read_dir(self.xdg_runtime())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            xdg_entries.is_empty(),
            "stdio MCP session must not create socket or token files in XDG_RUNTIME_DIR: {xdg_entries:?}"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn send_frame(stdin: &mut impl Write, payload: &str) {
    let encoded = ndjson::encode_line(payload, Limits::default()).expect("encode NDJSON MCP line");
    stdin.write_all(&encoded).expect("write NDJSON MCP line");
    stdin.flush().expect("flush NDJSON MCP line");
}

fn decode_all_frames(mut bytes: &[u8]) -> Vec<JsonValue> {
    let mut decoder = LineDecoder::new(Limits::default());
    let mut out = Vec::new();
    while let Some(line_str) = decoder
        .next_line(&mut bytes)
        .expect("stdout must contain only valid NDJSON MCP lines")
    {
        let parsed = JsonValue::parse(&line_str)
            .unwrap_or_else(|e| panic!("invalid JSON in MCP line: {e:?}: {line_str:?}"));
        out.push(parsed);
    }
    decoder
        .finish_eof()
        .expect("no unterminated trailing bytes allowed on stdout");
    out
}

fn tool_result_json(response: &JsonValue) -> JsonValue {
    let text = response
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("expected MCP tool content text in {response:?}"));
    JsonValue::parse(text).unwrap_or_else(|e| panic!("invalid tool result JSON {e:?}: {text:?}"))
}

fn assert_ephemeral_mcp_profile(f: &Fixture) {
    let profile = ClaudeMcpProfile::stdio_session(f.workspace(), f.doc());
    let snippet = profile
        .generate_mcp_config_json()
        .expect("ephemeral stdio MCP profile generates config JSON");
    let parsed_cfg = JsonValue::parse(&snippet).expect("valid MCP config JSON");
    let editxr_srv = parsed_cfg
        .get("mcpServers")
        .and_then(|m| m.get("editxr"))
        .expect("mcpServers.editxr entry");
    assert_eq!(
        editxr_srv.get("command").and_then(JsonValue::as_str),
        Some("editxr")
    );
    let cfg_args: Vec<&str> = editxr_srv
        .get("args")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(
        cfg_args,
        vec![
            "integrations",
            "claude",
            "mcp",
            "--workspace",
            &f.workspace().display().to_string(),
            &f.doc().display().to_string(),
        ]
    );
}

fn assert_read_session_replies(f: &Fixture, replies: &[JsonValue]) {
    assert_eq!(replies.len(), 7, "expected 7 MCP replies: {replies:?}");
    assert_eq!(
        replies[0]
            .get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get("name"))
            .and_then(JsonValue::as_str),
        Some("editxr")
    );
    let tools = replies[1]
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .expect("tools array");
    let tool_names: Vec<&str> = tools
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

    let info = tool_result_json(&replies[2]);
    assert_eq!(
        info.get("workspace_id").and_then(JsonValue::as_str),
        Some(f.workspace().to_str().unwrap())
    );
    assert_eq!(info.get("revision").and_then(JsonValue::as_i64), Some(0));
    assert_eq!(
        info.get("is_dirty").and_then(JsonValue::as_bool),
        Some(false)
    );
    let active_file = info
        .get("active_file")
        .and_then(JsonValue::as_str)
        .expect("active_file");
    assert_eq!(
        Path::new(active_file),
        fs::canonicalize(f.doc()).unwrap().as_path()
    );

    let outline = tool_result_json(&replies[3]);
    assert_eq!(
        outline.get("workspace_id").and_then(JsonValue::as_str),
        Some(f.workspace().to_str().unwrap())
    );
    let headings = outline
        .get("headings")
        .and_then(JsonValue::as_array)
        .expect("headings");
    assert_eq!(headings.len(), 1);
    assert_eq!(
        headings[0].get("title").and_then(JsonValue::as_str),
        Some("Architecture")
    );
    assert_eq!(
        headings[0].get("block_id").and_then(JsonValue::as_str),
        Some("blk_head_0")
    );

    let block = tool_result_json(&replies[4]);
    assert_eq!(
        block.get("content").and_then(JsonValue::as_str),
        Some("# Architecture\n")
    );
    assert_eq!(block.get("revision").and_then(JsonValue::as_i64), Some(0));

    let res_text = replies[5]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .expect("resource text");
    let doc_res = JsonValue::parse(res_text).expect("resource JSON");
    assert_eq!(
        doc_res.get("content").and_then(JsonValue::as_str),
        Some("# Architecture\n\nSemantic body paragraph.\n")
    );
    assert_eq!(doc_res.get("revision").and_then(JsonValue::as_i64), Some(0));

    assert_eq!(
        replies[6]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32602)
    );
}

// traceability: untraced #412 - F020R-01 F020R-02 Scenario: Claude reads through the configured MCP server.
// mutant: omit `integrations claude mcp` route or return InMemoryControlService instead of the opened document in active workspace.
#[test]
fn f020r_01_02_claude_reads_through_configured_mcp_server_in_active_workspace() {
    let doc_content = b"# Architecture\n\nSemantic body paragraph.\n";
    let f = Fixture::new(doc_content);

    // F020R-01 / Q3: Ephemeral Claude MCP profile points at `editxr integrations claude mcp --workspace <dir> <file>`
    // without touching user or project config on disk.
    assert_ephemeral_mcp_profile(&f);

    let mut child = f.spawn_mcp(&[
        "--workspace",
        f.workspace().to_str().unwrap(),
        f.doc().to_str().unwrap(),
    ]);
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"document_outline","arguments":{}}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"document_get_block","arguments":{"block_id":"blk_head_0"}}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"editxr://document"}}"#,
        );
        // F020R-02: schema validation before dispatch (missing required block_id argument).
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"document_get_block","arguments":{}}}"#,
        );
    }
    drop(child.stdin.take());

    let started = Instant::now();
    let output = child.wait_with_output().expect("wait for mcp session");
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "session must shut down promptly on EOF"
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "clean session must write no stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let replies = decode_all_frames(&output.stdout);
    assert_read_session_replies(&f, &replies);

    assert_eq!(fs::read(f.doc()).unwrap(), doc_content);
    f.assert_user_config_untouched();
}

// traceability: untraced #412 - F020R-02 F020R-03 Scenario: denied mutation remains denied.
// mutant: grant Editor role instead of ReadOnly on the stdio MCP route or allow document_apply_transaction to mutate the buffer.
#[test]
fn f020r_02_03_denied_mutation_remains_denied_and_preserves_source_and_revision() {
    let original = b"# Immutable Title\n\nOriginal paragraph.\n";
    let f = Fixture::new(original);

    let mut child = f.spawn_mcp(&[
        "--workspace",
        f.workspace().to_str().unwrap(),
        f.doc().to_str().unwrap(),
    ]);
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        // Attempt mutation via MCP tools/call
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_0","affinity":"before"},"text":"MUTATED\n"}]}}}"#,
        );
        // Attempt mutation via direct JSON-RPC method
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":2,"method":"document.apply_transaction","params":{"expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"anc_0","affinity":"before"},"text":"MUTATED\n"}]}}"#,
        );
        // Verify revision and source after refused mutations
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#,
        );
        send_frame(
            stdin,
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"editxr://document"}}"#,
        );
    }
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("wait for mcp session");
    assert_eq!(output.status.code(), Some(0));
    let replies = decode_all_frames(&output.stdout);
    assert_eq!(replies.len(), 4, "{replies:?}");

    // Both mutation attempts must fail with CAPABILITY_DENIED (1003).
    for denied in &replies[0..2] {
        let err = denied.get("error").expect("mutation must return error");
        assert_eq!(err.get("code").and_then(JsonValue::as_i64), Some(1003));
        let msg = err.get("message").and_then(JsonValue::as_str).unwrap_or("");
        assert!(
            msg.contains("CAPABILITY_DENIED"),
            "expected CAPABILITY_DENIED in {msg:?}"
        );
    }

    // Revision and buffer content remain unchanged.
    let info = tool_result_json(&replies[2]);
    assert_eq!(info.get("revision").and_then(JsonValue::as_i64), Some(0));
    assert_eq!(
        info.get("is_dirty").and_then(JsonValue::as_bool),
        Some(false)
    );

    let res_text = replies[3]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .expect("resource text");
    let doc_res = JsonValue::parse(res_text).expect("resource JSON");
    assert_eq!(
        doc_res.get("content").and_then(JsonValue::as_str),
        Some("# Immutable Title\n\nOriginal paragraph.\n")
    );
    assert_eq!(doc_res.get("revision").and_then(JsonValue::as_i64), Some(0));

    assert_eq!(fs::read(f.doc()).unwrap(), original);
    f.assert_user_config_untouched();
}

// traceability: untraced #412 - F020R-03 F020R-05 Scenario: startup or transport failure is explicit.
// mutant: fall back to InMemoryControlService when FILE cannot open, write error text to stdout, or ignore framing errors.
#[test]
fn f020r_03_05_startup_or_transport_failure_is_explicit_and_releases_resources() {
    let original = b"# Canonical\n";
    let f = Fixture::new(original);

    // 1. Missing document fails explicitly with exit 1 and empty stdout.
    let missing = f.workspace().join("does-not-exist.md");
    let out_missing = f.run_mcp(&[missing.to_str().unwrap()]);
    assert_eq!(out_missing.status.code(), Some(1), "{out_missing:?}");
    assert!(
        out_missing.stdout.is_empty(),
        "protocol stdout must stay empty on open failure"
    );
    assert!(!out_missing.stderr.is_empty());

    // 2. Directory as FILE fails explicitly with exit 1 and empty stdout.
    let out_dir = f.run_mcp(&[f.workspace().to_str().unwrap()]);
    assert_eq!(out_dir.status.code(), Some(1), "{out_dir:?}");
    assert!(out_dir.stdout.is_empty());
    assert!(!out_dir.stderr.is_empty());

    // 3. Non-existent or non-directory --workspace fails explicitly with exit 1 and empty stdout.
    let bad_ws = f.workspace().join("missing-ws");
    let out_bad_ws = f.run_mcp(&[
        "--workspace",
        bad_ws.to_str().unwrap(),
        f.doc().to_str().unwrap(),
    ]);
    assert_eq!(out_bad_ws.status.code(), Some(1), "{out_bad_ws:?}");
    assert!(out_bad_ws.stdout.is_empty());
    assert!(!out_bad_ws.stderr.is_empty());

    let file_as_ws = f.run_mcp(&[
        "--workspace",
        f.doc().to_str().unwrap(),
        f.doc().to_str().unwrap(),
    ]);
    assert_eq!(file_as_ws.status.code(), Some(1), "{file_as_ws:?}");
    assert!(file_as_ws.stdout.is_empty());

    // 4. Usage errors (missing file, missing --workspace value, ungranted flag) exit 2 with empty stdout.
    for bad_args in [
        vec![],
        vec!["--workspace"],
        vec!["--workspace", f.workspace().to_str().unwrap()],
        vec!["--allow-mutate", f.doc().to_str().unwrap()],
        vec![f.doc().to_str().unwrap(), "extra.md"],
    ] {
        let out = f.run_mcp(&bad_args);
        assert_eq!(out.status.code(), Some(2), "{bad_args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{bad_args:?}: stdout must be empty");
        assert!(
            !out.stderr.is_empty(),
            "{bad_args:?}: stderr must explain error"
        );
    }

    // 5. Transport framing errors (unterminated binary bytes, invalid UTF-8 line, and oversized
    // >1 MiB line) each fail explicitly (exit 1), write nothing to stdout, emit one bounded line
    // on stderr, release resources, and preserve canonical document bytes.
    let oversized_line = {
        let mut v = vec![b'a'; Limits::default().max_request_bytes + 1];
        v.push(b'\n');
        v
    };
    for (label, bad_input) in [
        ("unterminated_binary", vec![0xFF, 0xFF, 0xFF, 0xFF]),
        ("invalid_utf8_line", vec![0xFF, b'\n']),
        ("oversized_line", oversized_line),
    ] {
        let mut child = f.spawn_mcp(&[f.doc().to_str().unwrap()]);
        {
            let stdin = child.stdin.as_mut().expect("child stdin");
            let _ = stdin.write_all(&bad_input);
            let _ = stdin.flush();
        }
        drop(child.stdin.take());
        let started = Instant::now();
        let out_frame = child.wait_with_output().expect("wait after bad frame");
        assert!(started.elapsed() < Duration::from_secs(120), "{label}");
        assert_eq!(out_frame.status.code(), Some(1), "{label}: {out_frame:?}");
        assert!(
            out_frame.stdout.is_empty(),
            "{label}: malformed frame must not emit non-protocol bytes to stdout"
        );
        let stderr_str = String::from_utf8_lossy(&out_frame.stderr);
        assert!(
            !stderr_str.is_empty()
                && stderr_str.len() < 512
                && stderr_str.trim_end().lines().count() == 1,
            "{label}: expected 1 bounded stderr line, got {stderr_str:?}"
        );
    }

    assert_eq!(fs::read(f.doc()).unwrap(), original);
    f.assert_user_config_untouched();
}

// traceability: untraced #412 - F020R-04 F020R-01 F020R-05 normalized completion and degraded progress do not synthesize events from text.
// mutant: parse unstructured text into synthetic progress events or alter provider argv in headless mode.
#[test]
fn f020r_04_unstructured_progress_and_headless_normalization_stay_intact_without_text_scraping() {
    use std::sync::{Arc, RwLock};

    use editxr_app::{parse_cli_args, CliCommand, CliError};
    use editxr_document::{BufferRevision, ClientId};
    use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode};
    use editxr_ipc::service::EditorControlService;

    let f = Fixture::new(b"# Spec Heading\n\nBody.\n");
    let mut adapter = ClaudeCodeAdapter::new(
        PathBuf::from("claude"),
        f.workspace().display().to_string(),
        ClaudeMcpProfile::stdio_session(f.workspace(), f.doc()),
        ClaudePermissionProfile::for_role(editxr_ipc::AgentRole::ReadOnly),
        Arc::new(RwLock::new(InMemoryControlService::new(
            "# Spec Heading\n\nBody.\n",
            Some(f.workspace().display().to_string()),
        ))),
    );
    assert!(EditorControlService::editor_info(&adapter).is_ok());
    let denied = EditorControlService::document_apply_transaction(
        &mut adapter,
        "ws",
        BufferRevision::from_u64(0),
        vec![],
        ClientId("claude".into()),
    )
    .expect_err("read-only adapter must refuse mutation");
    assert_eq!(
        denied.code,
        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied)
    );
    assert_eq!(
        parse_cli_args(["integrations", "claude", "mcp", "doc.md"].map(String::from)).unwrap(),
        CliCommand::ClaudeMcp {
            workspace: None,
            file: PathBuf::from("doc.md"),
        }
    );
    assert_eq!(
        parse_cli_args(["integrations", "claude", "mcp"].map(String::from)).unwrap_err(),
        CliError::MissingArgument("claude mcp requires a file path".into())
    );

    // F020R-04: Unstructured output chunks are wrapped as DegradedText without synthesizing stage or percent.
    for chunk in [
        "50% complete: indexing workspace...",
        "{\"percent\":90,\"stage\":\"fake\"}",
        "plain unstructured line\n",
    ] {
        assert_eq!(
            adapter.ingest_progress(chunk),
            ClaudeProgressReport::DegradedText {
                raw_output: chunk.to_string(),
            }
        );
    }

    // Verify help output advertises `integrations claude mcp`.
    let help = Command::new(env!("CARGO_BIN_EXE_editxr"))
        .arg("--help")
        .output()
        .expect("run --help");
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("integrations claude mcp"),
        "help must list integrations claude mcp: {help_text}"
    );
    f.assert_user_config_untouched();
}

// traceability: untraced #1265 - R-MCP-001/002/003/004/005 S-MCP-01/02/03 real MCP stdio NDJSON initialize + notifications/initialized + tools/list exchange on both claude and copilot routes (manifest edit deferred).
// mutant: keep 4-byte length-prefixed LocalTransport on claude_mcp/copilot_mcp instead of NDJSON StdioTransport.
#[test]
fn s_mcp_01_02_03_real_ndjson_initialize_and_tools_list_on_claude_and_copilot() {
    let f = Fixture::new(b"# NDJSON Spec\n\nBody.\n");
    let ndjson_input = concat!(
        "\n",
        "\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"real-mcp-client\",\"version\":\"1.0\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\r\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/roots/list_changed\"}\n",
        "Content-Length: 42\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\r\n",
    );
    for route in ["claude", "copilot"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_editxr"))
            .current_dir(f.workspace())
            .env("HOME", f.home())
            .env("XDG_CONFIG_HOME", f.home())
            .env("XDG_RUNTIME_DIR", f.xdg_runtime())
            .args(["integrations", route, "mcp", "--workspace"])
            .arg(f.workspace())
            .arg(f.doc())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stdio mcp route");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(ndjson_input.as_bytes())
            .unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{route}: expected exit 0 on NDJSON input, got {:?}; stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{route}: clean NDJSON session must emit empty stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = std::str::from_utf8(&output.stdout).expect("UTF-8 stdout");
        assert!(
            stdout.ends_with('\n'),
            "{route}: NDJSON stdout must end with LF: {stdout:?}"
        );
        let lines: Vec<&str> = stdout.split('\n').filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines.len(),
            3,
            "{route}: expected 3 replies (initialize, -32700 parse error, tools/list; 0 for notifications/empty lines), got: {lines:?}"
        );
        for line in &lines {
            assert!(!line.contains('\r'), "{route}: raw CR forbidden: {line:?}");
        }
        let init = JsonValue::parse(lines[0]).unwrap();
        assert_eq!(init.get("id").and_then(JsonValue::as_i64), Some(1));
        assert_eq!(
            init.get("result")
                .and_then(|r| r.get("serverInfo"))
                .and_then(|s| s.get("name"))
                .and_then(JsonValue::as_str),
            Some("editxr")
        );
        let parse_err = JsonValue::parse(lines[1]).unwrap();
        assert_eq!(
            parse_err
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32700),
            "{route}: Content-Length line must produce -32700: {parse_err:?}"
        );
        let tools_reply = JsonValue::parse(lines[2]).unwrap();
        assert_eq!(tools_reply.get("id").and_then(JsonValue::as_i64), Some(2));
        let tool_names: Vec<&str> = tools_reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .expect("tools array")
            .iter()
            .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
            .collect();
        assert_eq!(tool_names.len(), 9, "{route}: {tool_names:?}");
    }
    f.assert_user_config_untouched();
}
