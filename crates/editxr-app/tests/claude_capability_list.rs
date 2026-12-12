//! R1067-412C: the read-only Claude stdio route lists only the capabilities it serves.
//! The real `editxr integrations claude mcp` binary over stdio pipes; temporary directories only.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::ndjson::{self, LineDecoder};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-claude-capabilities-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("workspace")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::write(root.join("workspace/doc.md"), b"# Title\n\nBody.\n").unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn replies(f: &Fixture, requests: &[String]) -> Vec<JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_editxr"))
        .current_dir(f.0.join("workspace"))
        .env("HOME", f.0.join("home"))
        .env("XDG_CONFIG_HOME", f.0.join("home"))
        .args(["integrations", "claude", "mcp", "--workspace"])
        .arg(f.0.join("workspace"))
        .arg(f.0.join("workspace/doc.md"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for request in requests {
            let encoded = ndjson::encode_line(request, Limits::default()).unwrap();
            stdin.write_all(&encoded).unwrap();
        }
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let mut bytes = output.stdout.as_slice();
    let mut decoder = LineDecoder::new(Limits::default());
    let mut out = Vec::new();
    while let Some(text) = decoder.next_line(&mut bytes).unwrap() {
        out.push(JsonValue::parse(&text).unwrap());
    }
    decoder.finish_eof().unwrap();
    out
}

fn tool_json(reply: &JsonValue) -> JsonValue {
    let text = reply
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("tool content in {reply:?}"));
    JsonValue::parse(text).unwrap()
}

// traceability: untraced - R1067-412C-01/02 the read-only Claude route advertises only what it serves.
// mutant: return the unfiltered InMemoryControlService capability list from ClaudeSessionService::editor_info.
#[test]
fn r1067_412c_01_claude_stdio_editor_info_omits_apply_transaction() {
    let f = Fixture::new();
    let workspace = f.0.join("workspace").display().to_string();
    let write = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{{"workspace_id":"{workspace}","expected_revision":0,"operations":[{{"op":"insert_text","at":{{"anchor_id":"anc_0","affinity":"before"}},"text":"MUTATED\n"}}]}}}}}}"#
    );
    let focus = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"editor_jump_to_heading","arguments":{"heading":"Title"}}}"#;
    let out = replies(
        &f,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#.into(),
            write,
            focus.into(),
        ],
    );
    assert_eq!(out.len(), 3, "{out:?}");
    let capabilities: Vec<String> = tool_json(&out[0])
        .get("capabilities")
        .and_then(JsonValue::as_array)
        .expect("capability list")
        .iter()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    assert!(
        !capabilities.iter().any(|c| c == "apply_transaction"),
        "a read-only route must not list apply_transaction: {capabilities:?}"
    );
    // The route refuses both the write and navigation, so neither is listed.
    for refused in &out[1..] {
        let code = refused
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64);
        assert_eq!(code, Some(1003), "{refused:?}");
    }
    assert!(
        !capabilities.iter().any(|c| c == "navigate_editor"),
        "navigation is refused with 1003, so it is not listed: {capabilities:?}"
    );
    assert_eq!(
        capabilities,
        [
            "read_document",
            "read_structure",
            "read_selection",
            "read_git_state",
            "read_diagnostics"
        ]
    );
}
