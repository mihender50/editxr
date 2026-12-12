//! R1051-412: the headless Claude route passes the real provider completion to the normalizer.
//! A fake `claude` shell script on an absolute PATH entry stands in for the provider; no real
//! provider, socket or user configuration is touched.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

#[cfg(unix)]
mod unix {
    use editxr_ipc::json::JsonValue;
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    mod stub_writer {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test-support/stub_writer.rs"
        ));
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = crate::test_tmp::temp_dir().join(format!(
                "editxr-claude-headless-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            for dir in ["home", "workspace", "bin"] {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            Self(root)
        }

        /// A fake provider: records its arguments one per line in `argv.txt`, then runs `body`.
        fn provider(&self, body: &str) {
            let path = self.0.join("bin/claude");
            stub_writer::write_executable_stub(
                &path,
                format!(
                    "#!/bin/sh\ndir=${{0%/*}}/..\nfor arg do printf '<%s>\\n' \"$arg\" >> \"$dir/argv.txt\"; done\n: >> \"$dir/argv.txt\"\n{body}\n"
                ),
            )
            .unwrap();
        }

        fn run(&self, args: &[&str]) -> Output {
            Command::new(env!("CARGO_BIN_EXE_editxr"))
                .current_dir(self.0.join("workspace"))
                .env("HOME", self.0.join("home"))
                .env("XDG_CONFIG_HOME", self.0.join("home"))
                .env("PATH", self.path())
                .args(["integrations", "claude", "headless"])
                .args(args)
                .output()
                .unwrap()
        }

        /// Absolute entries only: the fake provider first, then the system tools it calls.
        fn path(&self) -> String {
            format!("{}:/usr/bin:/bin", self.0.join("bin").display())
        }

        fn argv(&self) -> Option<String> {
            fs::read_to_string(self.0.join("argv.txt")).ok()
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

    fn text<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
        value.get(key).and_then(JsonValue::as_str)
    }

    // traceability: untraced - R412H-01/03/04/05 headless success, structured completion (EX-412).
    // mutant: report success regardless of the provider exit code, or drop the structured result.
    #[test]
    fn headless_success_normalizes_a_structured_completion() {
        let f = Fixture::new();
        f.provider("printf '{\"result\":\"ok\"}\\n'");
        let output = f.run(&["--task-id", "t1", "--", "--print", "do it"]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let r = result(&output);
        assert_eq!(text(&r, "task_id"), Some("t1"));
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(r.get("exit_code").and_then(JsonValue::as_i64), Some(0));
        assert_eq!(r.get("degraded").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(
            r.get("structured")
                .and_then(|s| s.get("result"))
                .and_then(JsonValue::as_str),
            Some("ok")
        );
        assert!(r
            .get("termination")
            .is_some_and(|t| matches!(t, JsonValue::Null)));
        assert_eq!(f.argv().as_deref(), Some("<--print>\n<do it>\n"));
    }

    // traceability: untraced - R412H-03/04/05 headless error completion keeps the provider exit code (EX-412).
    // mutant: map every nonzero provider exit to the route's own code, or treat non-JSON output as structured.
    #[test]
    fn headless_error_completion_is_a_degraded_failure_with_the_provider_exit_code() {
        let f = Fixture::new();
        f.provider("printf 'boom\\n'; exit 3");
        let output = f.run(&[]);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let r = result(&output);
        assert_eq!(text(&r, "task_id"), Some("headless"));
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(r.get("exit_code").and_then(JsonValue::as_i64), Some(3));
        assert_eq!(r.get("degraded").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(text(&r, "raw_output"), Some("boom\n"));
    }

    // traceability: untraced - R412H-02/08 a provider permission denial stays the provider's decision (EX-412).
    // mutant: inject a permission flag into the provider arguments, or send stderr into the normalized output.
    #[test]
    fn headless_permission_denial_is_forwarded_and_arguments_are_untouched() {
        let f = Fixture::new();
        f.provider("echo 'permission denied: Edit is not allowed' >&2; exit 1");
        let output = f.run(&["--", "--permission-mode", "plan", "two words", ""]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "permission denied: Edit is not allowed\n"
        );
        let r = result(&output);
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(text(&r, "raw_output"), Some(""));
        assert_eq!(
            f.argv().as_deref(),
            Some("<--permission-mode>\n<plan>\n<two words>\n<>\n")
        );
    }

    // traceability: untraced - R412H-08 the provider's standard input is empty (EX-412).
    // mutant: inherit the route's standard input into the provider.
    #[test]
    fn headless_provider_standard_input_is_empty() {
        let f = Fixture::new();
        f.provider("cat");
        let mut child = Command::new(env!("CARGO_BIN_EXE_editxr"))
            .current_dir(f.0.join("workspace"))
            .env("HOME", f.0.join("home"))
            .env("PATH", f.path())
            .args(["integrations", "claude", "headless"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write as _;
            let mut stdin = child.stdin.take().unwrap();
            let _ = stdin.write_all(b"leak me");
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(text(&result(&output), "raw_output"), Some(""), "{output:?}");
    }

    // traceability: untraced - R412H-06 a provider past the timeout is killed even when a descendant holds the pipes (EX-412).
    // mutant: do not kill on the timeout, or join the output readers without a bound.
    #[test]
    fn headless_timeout_kills_the_provider_and_returns_promptly() {
        let f = Fixture::new();
        f.provider("(sleep 300 &) ; exec sleep 300");
        let started = Instant::now();
        let output = f.run(&["--timeout-secs", "1"]);
        let elapsed = started.elapsed();
        assert_eq!(output.status.code(), Some(124), "{output:?}");
        assert!(elapsed < Duration::from_secs(120), "waited {elapsed:?}");
        let r = result(&output);
        assert_eq!(text(&r, "termination"), Some("timeout"));
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert!(r
            .get("exit_code")
            .is_some_and(|c| matches!(c, JsonValue::Null)));
    }

    // traceability: untraced - R412H-07 output past the limit kills the provider (EX-412).
    // mutant: remove child.kill(); the provider writes its survival marker and this test fails.
    #[test]
    fn headless_output_limit_kills_the_provider() {
        let f = Fixture::new();
        f.provider("exec perl -e '$|=1; print \"a\" x 1048577; select(undef, undef, undef, 300); open(my $f, \">\", $ARGV[0]) or die $!; print {$f} \"survived\";' \"$dir/provider_survived_output_limit\"");
        let output = f.run(&["--timeout-secs", "60"]);
        assert_eq!(output.status.code(), Some(125), "{:?}", output.status);
        let r = result(&output);
        assert_eq!(text(&r, "termination"), Some("output_limit"));
        assert_eq!(r.get("success").and_then(JsonValue::as_bool), Some(false));
        assert!(
            !f.0.join("provider_survived_output_limit").exists(),
            "provider continued after output-limit termination"
        );
    }

    // traceability: untraced - R412H-07 the output limit is exact: 1 MiB is kept, one byte more is killed (EX-412).
    // mutant: compare the captured size with >= instead of > the limit.
    #[test]
    fn headless_output_at_the_limit_is_kept_and_one_byte_over_is_killed() {
        let f = Fixture::new();
        f.provider("head -c 1048576 /dev/zero | tr '\\0' a");
        let at = f.run(&[]);
        assert_eq!(at.status.code(), Some(0), "{:?}", at.status);
        let r = result(&at);
        assert!(r
            .get("termination")
            .is_some_and(|t| matches!(t, JsonValue::Null)));
        assert_eq!(text(&r, "raw_output").map(str::len), Some(1_048_576));

        f.provider("head -c 1048577 /dev/zero | tr '\\0' a; exec sleep 300");
        let over = f.run(&["--timeout-secs", "60"]);
        assert_eq!(over.status.code(), Some(125), "{:?}", over.status);
        assert_eq!(text(&result(&over), "termination"), Some("output_limit"));
    }

    // traceability: untraced - R412H-09 a bad option never starts the provider (EX-412).
    // mutant: start the provider before validating the options.
    #[test]
    fn headless_usage_errors_never_start_the_provider() {
        let f = Fixture::new();
        f.provider("exit 0");
        let long_id = "x".repeat(129);
        for args in [
            vec!["--timeout-secs", "0"],
            vec!["--timeout-secs", "3601"],
            vec!["--timeout-secs", "soon"],
            vec!["--task-id", ""],
            vec!["--task-id", long_id.as_str()],
            vec!["--task-id"],
        ] {
            let output = f.run(&args);
            assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
            assert_eq!(f.argv(), None, "{args:?}: the provider must not start");
        }
    }

    // traceability: untraced - R412H-05 a missing provider is exit 127 (EX-412).
    // mutant: report a missing provider as a normalized task result.
    #[test]
    fn headless_missing_provider_exits_127_without_a_result() {
        let f = Fixture::new();
        let output = f.run(&[]);
        assert_eq!(output.status.code(), Some(127), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Claude executable not found"));
    }
}
