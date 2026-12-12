//! R413M: real process, private files, and a fake framed MCP client; no provider.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_ipc::json::JsonValue;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-copilot-mcp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        for dir in ["home", "runtime", "empty-path"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(root.join("doc.md"), "# Session\n\nOriginal text.\n").unwrap();
        Self(root)
    }

    fn run(&self, policy: Option<&str>, doc: &str, requests: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_editxr"));
        cmd.current_dir(&self.0)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", &self.0)
            .env("XDG_RUNTIME_DIR", self.0.join("runtime"))
            .env("PATH", self.0.join("empty-path"))
            .args(["integrations", "copilot", "mcp"]);
        if let Some(policy) = policy {
            fs::write(self.0.join("policy.json"), policy).unwrap();
            cmd.args(["--policy", "policy.json"]);
        }
        cmd.args(["--workspace", ".", doc])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            let mut input = child.stdin.take().unwrap();
            for request in requests {
                let line =
                    editxr_ipc::ndjson::encode_line(request, editxr_ipc::limits::Limits::default())
                        .unwrap();
                // Refused routes can close stdin before this fake client writes.
                if input.write_all(&line).is_err() {
                    break;
                }
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("R413M-11: stdin EOF did not stop the session within 2 seconds");
            }
            std::thread::yield_now();
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(fs::read_dir(self.0.join("runtime")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(self.0.join("home")).unwrap().count(), 0);
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn replies(output: &Output) -> Vec<JsonValue> {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    let mut bytes = output.stdout.as_slice();
    let mut decoder = editxr_ipc::ndjson::LineDecoder::new(editxr_ipc::limits::Limits::default());
    let mut out = Vec::new();
    while let Some(line) = decoder
        .next_line(&mut bytes)
        .expect("stdout must contain only valid NDJSON lines")
    {
        out.push(JsonValue::parse(&line).unwrap());
    }
    decoder
        .finish_eof()
        .expect("stdout must end with newline and contain no trailing noise");
    out
}

fn payload(reply: &JsonValue) -> JsonValue {
    JsonValue::parse(
        reply
            .get("result")
            .unwrap()
            .get("content")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap()
}

const INFO: &str =
    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"editor_info"}}"#;

// traceability: untraced #413 - R413M-01/02/06/10; mapping deferred by the slice's protected-manifest scope.
// mutant: remove the copilot mcp parser arm.
#[test]
fn r413m_01_02_06_10_allowing_and_default_policy_serve_opened_document() {
    let fixture = Fixture::new();
    for policy in [
        None,
        Some(r#"{"mcp_allowed":true}"#),
        Some(r#"{"allowed_registries":[]}"#),
    ] {
        let output = fixture.run(policy, "doc.md", &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            INFO,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"document_outline"}}"#,
        ]);
        let frames = replies(&output);
        assert_eq!(frames.len(), 4);
        assert_eq!(
            frames[0]
                .get("result")
                .unwrap()
                .get("serverInfo")
                .unwrap()
                .get("name")
                .unwrap()
                .as_str(),
            Some("editxr")
        );
        let tools = frames[1]
            .get("result")
            .unwrap()
            .get("tools")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(tools.len(), 9);
        let info = payload(&frames[2]);
        assert_eq!(info.get("revision").unwrap().as_u64(), Some(0));
        assert_eq!(
            PathBuf::from(info.get("active_file").unwrap().as_str().unwrap()),
            fixture.0.join("doc.md").canonicalize().unwrap()
        );
        assert_eq!(
            PathBuf::from(info.get("workspace_id").unwrap().as_str().unwrap()),
            fixture.0.canonicalize().unwrap()
        );
        let outline = payload(&frames[3]);
        assert_eq!(
            outline.get("headings").unwrap().as_array().unwrap()[0]
                .get("title")
                .unwrap()
                .as_str(),
            Some("Session")
        );
    }
}

// traceability: untraced #413 - R413M-03; mapping deferred by protected-manifest scope.
// mutant: use Editor instead of ReadOnly for the session capability role.
#[test]
fn r413m_03_mutations_are_denied_without_revision_or_disk_changes() {
    let fixture = Fixture::new();
    let output = fixture.run(None, "doc.md", &[
        INFO,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"document.apply_transaction","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"editor_focus_block","arguments":{"block_id":"missing"}}}"#,
        INFO,
    ]);
    let frames = replies(&output);
    assert_eq!(frames.len(), 5);
    for frame in &frames[1..4] {
        assert_eq!(
            frame.get("error").unwrap().get("code").unwrap().as_u64(),
            Some(1003)
        );
    }
    assert_eq!(payload(&frames[0]), payload(&frames[4]));
    assert_eq!(
        fs::read_to_string(fixture.0.join("doc.md")).unwrap(),
        "# Session\n\nOriginal text.\n"
    );
}

// traceability: untraced #413 - R413M-04/05/08; mapping deferred by protected-manifest scope.
// mutant: invert the mcp_allowed check, or change denied exit 3 to 1.
#[test]
fn r413m_04_05_08_denial_precedes_open_and_reports_organization_and_reason() {
    let fixture = Fixture::new();
    for (policy, expected) in [
        (
            r#"{"mcp_allowed":false,"organization_id":"org-1","denial_reason":"blocked by org-1"}"#,
            "blocked by org-1",
        ),
        (
            r#"{"mcp_allowed":false,"organization_id":"org-1","denial_reason":"   "}"#,
            "disallows external MCP server registration.",
        ),
        (
            r#"{"allowed_registries":["other"],"organization_id":"org-1"}"#,
            "org-1",
        ),
    ] {
        let out = fixture.run(Some(policy), "does-not-exist.md", &[]);
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        assert!(out.stdout.is_empty());
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("org-1"), "{error}");
        assert_eq!(error.lines().count(), 1);
        assert!(!error.trim_end().ends_with(':'));
    }
}

// traceability: untraced #413 - R413M-07; mapping deferred by protected-manifest scope.
// mutant: fall back to default on policy parse errors.
#[test]
fn r413m_07_bad_policy_fails_closed() {
    let fixture = Fixture::new();
    for policy in [
        "not json",
        "[]",
        r#"{"unknown":true}"#,
        r#"{"mcp_allowed":"true"}"#,
        r#"{"allowed_registries":[1]}"#,
        r#"{"organization_id":false}"#,
        r#"{"denial_reason":5}"#,
        r#"{"mcp_allowed":false,"mcp_allowed":true}"#,
    ] {
        let out = fixture.run(Some(policy), "doc.md", &[]);
        assert_eq!(out.status.code(), Some(2), "{policy}: {out:?}");
        assert!(out.stdout.is_empty(), "{policy}: {out:?}");
        assert_eq!(String::from_utf8(out.stderr).unwrap().lines().count(), 1);
    }
}

// traceability: untraced #413 - R413M-07/08 boundaries; mapping deferred by protected-manifest scope.
// mutant: accept MAX_POLICY_BYTES+1 or MAX_REGISTRIES+1.
#[test]
fn r413m_07_08_policy_size_and_registry_boundaries() {
    let fixture = Fixture::new();
    for size in [65535, 65536, 65537] {
        let policy = format!("{{}}{}", " ".repeat(size - 2));
        let out = fixture.run(Some(&policy), "doc.md", &[]);
        assert_eq!(
            out.status.code(),
            Some(if size <= 65536 { 0 } else { 2 }),
            "{size}: {out:?}"
        );
        assert!(out.stdout.is_empty());
    }
    for count in [0, 1, 63, 64, 65] {
        let policy = format!(
            r#"{{"allowed_registries":[{}]}}"#,
            vec!["\"local\""; count].join(",")
        );
        let out = fixture.run(Some(&policy), "doc.md", &[]);
        assert_eq!(
            out.status.code(),
            Some(if count <= 64 { 0 } else { 2 }),
            "{count}: {out:?}"
        );
    }
}

// traceability: untraced #413 - R413M-09/10; mapping deferred by protected-manifest scope.
// mutant: print the open failure diagnostic to stdout.
#[test]
fn r413m_09_10_missing_document_has_only_a_stderr_diagnostic() {
    let fixture = Fixture::new();
    let out = fixture.run(None, "missing\nfile.md", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(String::from_utf8(out.stderr).unwrap().lines().count(), 1);
}

// traceability: untraced #413 - R413M-12; mapping deferred by protected-manifest scope.
// mutant: omit the copilot mcp usage line.
#[test]
fn r413m_12_help_lists_the_new_route() {
    let out = Command::new(env!("CARGO_BIN_EXE_editxr"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("integrations copilot mcp [--policy FILE] [--workspace DIR] FILE"));
}
