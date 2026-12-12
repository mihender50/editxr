//! F-021 Copilot failure fixture (Refs #413, r1066-413-f021-copilot-failure-fixture-and-reach).
//! Real `editxr integrations copilot mcp` process, private files, a fake framed
//! MCP client and a fake `copilot` executable on PATH that must never run.
//! No clock, terminal or network.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_ipc::json::JsonValue;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

static NEXT: AtomicU64 = AtomicU64::new(0);
const DOC: &str = "# Session\n\nOriginal text.\n";
const INFO: &str =
    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"editor_info"}}"#;
const WRITE: &str = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{}}}"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-copilot-fail-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        for dir in ["home", "runtime", "bin"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(root.join("doc.md"), DOC).unwrap();
        // A found-but-failing `copilot`: if anything ever runs it, the marker appears.
        let script = root.join("bin").join("copilot");
        stub_writer::write_executable_stub(
            &script,
            format!(
                "#!/bin/sh\necho ran > '{}'\nexit 7\n",
                root.join("ran").display()
            ),
        )
        .unwrap();
        Self(root)
    }

    fn run(&self, raw_input: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_editxr"))
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", &self.0)
            .env("XDG_RUNTIME_DIR", self.0.join("runtime"))
            .env("PATH", self.0.join("bin"))
            .args([
                "integrations",
                "copilot",
                "mcp",
                "--workspace",
                ".",
                "doc.md",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut input = child.stdin.take().unwrap();
            // The session may close stdin before this fake client finishes writing.
            let _ = input.write_all(raw_input);
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            !self.0.join("ran").exists(),
            "the copilot executable must never run"
        );
        assert_eq!(fs::read_dir(self.0.join("runtime")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(self.0.join("home")).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(self.0.join("doc.md")).unwrap(), DOC);
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn frame(request: &str) -> Vec<u8> {
    editxr_ipc::ndjson::encode_line(request, editxr_ipc::limits::Limits::default()).unwrap()
}

fn replies(output: &Output) -> Vec<JsonValue> {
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
        .expect("stdout must end with newline and contain no partial frame");
    out
}

fn error_code(reply: &JsonValue) -> Option<u64> {
    reply
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(JsonValue::as_u64)
}

// traceability: untraced #413 - R1066-413-01/02; the manifest edit is a separate protected row.
// mutant: ignore a malformed handshake frame, or serve the write after it.
#[test]
fn r1066_413_f021_01_failing_copilot_session_leaves_document_untouched() {
    let fixture = Fixture::new();
    let mut input = frame("{not json");
    input.extend(frame(r#"{"jsonrpc":"2.0","id":1,"method":"initialize""#));
    input.extend(frame(INFO));
    input.extend(frame(WRITE));
    input.extend(frame(INFO));
    let output = fixture.run(&input);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let frames = replies(&output);
    assert_eq!(frames.len(), 5, "one reply per frame");
    for bad in &frames[..2] {
        let code = bad.get("error").unwrap().get("code").unwrap();
        assert!(code.as_i64().is_some_and(|c| c < 0), "{bad:?}");
    }
    assert!(frames[2].get("result").is_some());
    assert_eq!(error_code(&frames[3]), Some(1003), "write stays denied");
    assert_eq!(
        frames[2].get("result"),
        frames[4].get("result"),
        "revision unchanged"
    );
}

// traceability: untraced #413 - R1066-413-01/02; the manifest edit is a separate protected row.
// mutant: continue reading after an oversize frame header, or print the failure to stdout.
#[test]
fn r1066_413_f021_02_oversize_or_garbage_header_fails_closed_with_bounded_status() {
    let fixture = Fixture::new();
    let output = fixture.run(b"garbage not a frame at all");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        output.stdout.is_empty(),
        "failure goes to stderr only: {output:?}"
    );
    let status = String::from_utf8(output.stderr.clone()).unwrap();
    assert!(status.starts_with("editxr: MCP transport: "), "{status}");
    assert!(
        status.len() < 512 && status.trim_end().lines().count() == 1,
        "{status}"
    );
    // A valid write request that follows a fatal framing error (invalid UTF-8 or >1 MiB line) is never admitted.
    let mut invalid_utf8_then_write = vec![0xFF, b'\n'];
    invalid_utf8_then_write.extend(frame(WRITE));
    let mut oversize_then_write =
        vec![b'a'; editxr_ipc::limits::Limits::default().max_request_bytes + 1];
    oversize_then_write.push(b'\n');
    oversize_then_write.extend(frame(WRITE));
    for input in [invalid_utf8_then_write, oversize_then_write] {
        let output = fixture.run(&input);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let err_line = String::from_utf8(output.stderr.clone()).unwrap();
        assert!(
            err_line.starts_with("editxr: MCP transport: ")
                && err_line.len() < 512
                && err_line.trim_end().lines().count() == 1,
            "{err_line:?}"
        );
    }
}
