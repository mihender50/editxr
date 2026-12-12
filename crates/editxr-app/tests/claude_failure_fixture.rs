//! R1066-412: a failing Claude child leaves the document untouched and the read-only route denied.
//! A fake `claude` shell script on an absolute PATH entry stands in for the provider; no real
//! provider, network or user configuration is touched.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

#[cfg(unix)]
mod unix {
    use editxr_ipc::json::JsonValue;
    use editxr_ipc::limits::Limits;
    use editxr_ipc::ndjson::{self, LineDecoder};
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Output, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    mod stub_writer {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test-support/stub_writer.rs"
        ));
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    const ORIGINAL: &[u8] = b"# Failure fixture\n\nOriginal paragraph.\n";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = crate::test_tmp::temp_dir().join(format!(
                "editxr-claude-failure-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            for dir in ["home", "workspace", "bin"] {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            fs::write(root.join("workspace/doc.md"), ORIGINAL).unwrap();
            Self(root)
        }

        fn workspace(&self) -> PathBuf {
            self.0.join("workspace")
        }

        fn doc(&self) -> PathBuf {
            self.0.join("workspace/doc.md")
        }

        fn provider(&self, body: &str) {
            let path = self.0.join("bin/claude");
            stub_writer::write_executable_stub(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        }

        fn command(&self) -> Command {
            let mut command = Command::new(env!("CARGO_BIN_EXE_editxr"));
            command
                .current_dir(self.0.join("workspace"))
                .env("HOME", self.0.join("home"))
                .env("XDG_CONFIG_HOME", self.0.join("home"))
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.0.join("bin").display()),
                );
            command
        }

        fn headless(&self, args: &[&str]) -> Output {
            self.command()
                .args(["integrations", "claude", "headless"])
                .args(args)
                .output()
                .unwrap()
        }

        /// The document's bytes and modification time, which a failing child must not move.
        fn document_state(&self) -> (Vec<u8>, std::time::SystemTime) {
            let meta = fs::metadata(self.doc()).unwrap();
            (fs::read(self.doc()).unwrap(), meta.modified().unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn result(output: &Output) -> JsonValue {
        let text = String::from_utf8(output.stdout.clone()).unwrap();
        assert_eq!(
            text.trim_end().lines().count(),
            1,
            "one JSON line: {text:?}"
        );
        JsonValue::parse(text.trim_end()).unwrap_or_else(|e| panic!("{e:?}: {text:?}"))
    }

    /// Two refused mutations plus the revision and source afterwards, over the read-only route.
    fn assert_route_still_denies_writes(f: &Fixture) {
        let mut child = f
            .command()
            .args(["integrations", "claude", "mcp", "--workspace"])
            .arg(f.workspace())
            .arg(f.doc())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            // A well-formed write: it names the route's workspace, so an Admin route would accept it.
            let write = format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"document_apply_transaction","arguments":{{"workspace_id":"{}","expected_revision":0,"operations":[{{"op":"insert_text","at":{{"anchor_id":"anc_0","affinity":"before"}},"text":"MUTATED\n"}}]}}}}}}"#,
                f.workspace().display()
            );
            for payload in [
                write.as_str(),
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"editor_info","arguments":{}}}"#,
            ] {
                let encoded = ndjson::encode_line(payload, Limits::default()).unwrap();
                stdin.write_all(&encoded).unwrap();
            }
        }
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let mut bytes = output.stdout.as_slice();
        let mut decoder = LineDecoder::new(Limits::default());
        let mut replies = Vec::new();
        while let Some(text) = decoder.next_line(&mut bytes).unwrap() {
            replies.push(JsonValue::parse(&text).unwrap());
        }
        decoder.finish_eof().unwrap();
        assert_eq!(replies.len(), 2, "{replies:?}");
        let denied = replies[0].get("error").expect("mutation must be refused");
        assert_eq!(denied.get("code").and_then(JsonValue::as_i64), Some(1003));
        let info = replies[1]
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(JsonValue::as_str)
            .map(|t| JsonValue::parse(t).unwrap())
            .expect("editor_info content");
        assert_eq!(info.get("revision").and_then(JsonValue::as_i64), Some(0));
    }

    // traceability: F-020-UNW-01 - failing Claude child leaves source bytes and revision untouched.
    // mutant: ignore the provider exit status (report success), or let the route start grant a write.
    #[test]
    fn r1066_412_f020_01_failing_claude_child_leaves_document_untouched() {
        let f = Fixture::new();
        let before = f.document_state();

        // The provider closes its output and exits non-zero.
        f.provider("exec >&-; exit 3");
        let output = f.headless(&["--task-id", "fail1"]);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let r = result(&output);
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(r.get("exit_code").and_then(JsonValue::as_i64), Some(3));
        assert_eq!(r.get("degraded").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(
            r.get("raw_output").and_then(JsonValue::as_str),
            Some(""),
            "closed output is a bounded, empty failure"
        );
        assert!(r
            .get("termination")
            .is_some_and(|t| matches!(t, JsonValue::Null)));
        assert_eq!(f.document_state(), before);
        assert_route_still_denies_writes(&f);

        // The provider closes its output and then hangs: the route ends it at the timeout.
        f.provider("exec >&-; exec sleep 300");
        let started = Instant::now();
        let hung = f.headless(&["--task-id", "fail2", "--timeout-secs", "1"]);
        assert!(started.elapsed() < Duration::from_secs(120));
        assert_eq!(hung.status.code(), Some(124), "{hung:?}");
        let r = result(&hung);
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(
            r.get("termination").and_then(JsonValue::as_str),
            Some("timeout")
        );
        assert_eq!(f.document_state(), before);
        assert_route_still_denies_writes(&f);
    }
}
