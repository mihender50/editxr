//! R805-412 launch-only witnesses; no F-020 MCP/headless reach claim.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

#[cfg(unix)]
mod unix {
    use editxr_ipc::claude::ClaudeDoctor;
    use std::ffi::OsString;
    use std::fmt::Write as _;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    mod stub_writer {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test-support/stub_writer.rs"
        ));
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    static PATH_LOCK: Mutex<()> = Mutex::new(());

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = crate::test_tmp::temp_dir().join(format!(
                "editxr-claude-spawn-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            for dir in ["home", "workspace", "bin", "empty", "workspace/relative"] {
                fs::create_dir_all(root.join(dir)).unwrap();
            }
            fs::write(root.join("home/claude.json"), b"owner configuration").unwrap();
            fs::write(root.join("workspace/source.md"), b"canonical source").unwrap();
            Self(root)
        }

        fn executable(&self, relative: &str, label: &str, exit: u8) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            stub_writer::write_executable_stub(
                &path,
                format!(
                    "#!/bin/sh\nprintf 'selected={label}\\n'\nfor arg do printf '<%s>\\n' \"$arg\"; done\nexit {exit}\n"
                ),
            )
            .unwrap();
            path
        }

        fn run(&self, path: &std::ffi::OsStr, args: &[&str]) -> Output {
            Command::new(env!("CARGO_BIN_EXE_editxr"))
                .current_dir(self.0.join("workspace"))
                .env("HOME", self.0.join("home"))
                .env("XDG_CONFIG_HOME", self.0.join("home"))
                .env("PATH", path)
                .args(args)
                .output()
                .unwrap()
        }

        fn assert_owner_bytes(&self) {
            assert_eq!(
                fs::read(self.0.join("home/claude.json")).unwrap(),
                b"owner configuration"
            );
            assert_eq!(
                fs::read(self.0.join("workspace/source.md")).unwrap(),
                b"canonical source"
            );
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct RestorePath(Option<OsString>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            match self.0.take() {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }

    // traceability: untraced - R805-412 host evidence for the non-Unix launch refusal, not native non-Unix execution or F-020 MCP reach (EX-412).
    // mutant: return success from the non-Unix run_claude, or launch claude before refusing.
    #[test]
    fn claude_spawn_non_unix_body_refuses_without_launching_provider_on_host() {
        let _lock = PATH_LOCK.lock().unwrap();
        let f = Fixture::new();
        let source = include_str!("../src/main.rs");
        let signature = "#[cfg(not(unix))]\nfn run_claude(_args: &[String]) -> ExitCode {";
        let start = source
            .find(signature)
            .expect("locate the production non-Unix refusal; update this witness if it moves");
        let body = &source[start + "#[cfg(not(unix))]\n".len()..];
        let end = body.find("\n}\n").expect("complete refusal function") + 3;
        // Compile the verbatim production function, removing ONLY its cfg
        // selection. This is a host execution of that body, never a Windows
        // runtime receipt. The native-only CLI witness below stays in place.
        let harness = f.0.join("refusal.rs");
        fs::write(
            &harness,
            format!(
                "use std::process::ExitCode;\n{}\nfn main() -> ExitCode {{\n\
                 run_claude(&std::env::args().skip(1).collect::<Vec<_>>())\n}}\n",
                &body[..end]
            ),
        )
        .unwrap();
        let executable = f.0.join("refusal");
        let compiler = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg("--edition=2021")
            .arg(&harness)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(compiler.status.success(), "host compile: {compiler:?}");
        let provider = f.executable("bin/claude", "must-not-run", 0);
        fs::write(
            provider,
            "#!/bin/sh\nprintf invoked > provider-ran\nprintf 'provider ran\\n'\n",
        )
        .unwrap();
        // Prove the provider trap is executable before using its absence as
        // evidence. The marker catches even a launch with redirected output.
        let control = Command::new(f.0.join("bin/claude"))
            .current_dir(f.0.join("workspace"))
            .output()
            .unwrap();
        assert!(control.status.success());
        let marker = f.0.join("workspace/provider-ran");
        assert_eq!(fs::read(&marker).unwrap(), b"invoked");
        fs::remove_file(&marker).unwrap();
        for args in [vec![], vec!["--permission-mode", "plan", "two words", ""]] {
            let output = Command::new(&executable)
                .current_dir(f.0.join("workspace"))
                .env("HOME", f.0.join("home"))
                .env("XDG_CONFIG_HOME", f.0.join("home"))
                .env("PATH", f.0.join("bin"))
                .args(args)
                .output()
                .unwrap();
            assert!(!marker.exists(), "unsupported launch invoked a provider");
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert_eq!(
                output.stderr,
                b"editxr: Claude CLI spawn is supported on Unix only\n"
            );
            assert!(output.stdout.is_empty(), "{output:?}");
            f.assert_owner_bytes();
        }
    }

    // traceability: untraced - R805-412 process launch/argv is outside F-020 MCP/headless EARS (EX-412).
    // mutant: remove every argument separator instead of stripping at most one.
    #[test]
    fn claude_spawn_cli_forwards_arguments_and_provider_exit() {
        let f = Fixture::new();
        f.executable("bin/claude", "approved", 23);
        let cases: &[(&[&str], &[&str])] = &[
            (&[], &[]),
            (
                &["--permission-mode", "plan", "two words", ""],
                &["--permission-mode", "plan", "two words", ""],
            ),
            (
                &["--", "--permission-mode", "plan", "--", "two words", ""],
                &["--permission-mode", "plan", "--", "two words", ""],
            ),
        ];
        for (input, expected) in cases {
            let args: Vec<_> = ["integrations", "claude", "spawn"]
                .into_iter()
                .chain(input.iter().copied())
                .collect();
            let output = f.run(f.0.join("bin").as_os_str(), &args);
            assert_eq!(output.status.code(), Some(23), "{output:?}");
            let mut stdout = String::from("selected=approved\n");
            for arg in *expected {
                writeln!(stdout, "<{arg}>").unwrap();
            }
            assert_eq!(output.stdout, stdout.as_bytes());
            assert!(output.stderr.is_empty(), "{output:?}");
            f.assert_owner_bytes();
        }
    }

    // traceability: untraced - R805-412 doctor/launcher executable identity is a process-launch seam, not MCP behavior (EX-412).
    // mutant: resolve spawn with a fresh bare-name PATH lookup instead of the doctor-selected absolute candidate.
    #[test]
    fn claude_spawn_cli_uses_the_doctor_selected_absolute_executable() {
        let _lock = PATH_LOCK.lock().unwrap();
        let f = Fixture::new();
        f.executable("workspace/relative/claude", "relative-impostor", 41);
        let nonexec = f.executable("nonexec/claude", "nonexec", 42);
        fs::set_permissions(nonexec, fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir_all(f.0.join("directory/claude")).unwrap();
        let chosen = f.executable("first/claude", "first", 17);
        f.executable("second/claude", "second", 19);
        let paths = std::env::join_paths([
            PathBuf::from("relative"),
            f.0.join("nonexec"),
            f.0.join("directory"),
            f.0.join("first"),
            f.0.join("second"),
        ])
        .unwrap();
        // Only this test changes its process PATH. All sibling tests set child
        // PATH explicitly; the guard restores it even if an assertion panics.
        let _restore = RestorePath(std::env::var_os("PATH"));
        std::env::set_var("PATH", &paths);
        assert!(ClaudeDoctor::is_executable_available(Path::new("claude")));
        assert_eq!(
            ClaudeDoctor::resolve_executable(Path::new("claude")),
            Some(chosen.clone())
        );
        let output = f.run(&paths, &["integrations", "claude", "spawn"]);
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        assert_eq!(output.stdout, b"selected=first\n");
        assert!(chosen.is_absolute());
        f.assert_owner_bytes();
    }

    // traceability: untraced - R805-412 missing/non-executable launch and cwd refusal precede the F-020 MCP contract (EX-412).
    // mutant: execute the cwd claude when no absolute PATH executable was found.
    #[test]
    fn claude_spawn_cli_refuses_missing_nonexec_and_relative_path() {
        let f = Fixture::new();
        f.executable("workspace/claude", "cwd-impostor", 41);
        f.executable("workspace/relative/claude", "relative-impostor", 42);
        let nonexec = f.executable("nonexec/claude", "nonexec", 43);
        fs::set_permissions(nonexec, fs::Permissions::from_mode(0o644)).unwrap();
        for path in [
            f.0.join("empty").into_os_string(),
            f.0.join("nonexec").into_os_string(),
            OsString::from(""),
            OsString::from("."),
            OsString::from("relative"),
        ] {
            let output = f.run(&path, &["integrations", "claude", "spawn"]);
            assert_eq!(output.status.code(), Some(127), "{path:?}: {output:?}");
            assert!(output.stdout.is_empty(), "no impostor ran: {output:?}");
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("Claude executable not found on absolute PATH entries"));
            f.assert_owner_bytes();
        }
    }

    // traceability: untraced - R805-412 discoverability and unknown-verb syntax are CLI behavior, not F-020 MCP EARS (EX-412).
    // mutant: omit the Claude spawn command from help.
    #[test]
    fn claude_spawn_cli_help_and_invalid_verbs_are_explicit() {
        let f = Fixture::new();
        let paths = f.0.join("empty");
        let help = f.run(paths.as_os_str(), &["--help"]);
        assert_eq!(help.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&help.stdout)
            .contains("integrations claude spawn [-- ARGS...]"));
        assert!(String::from_utf8_lossy(&help.stdout).contains("integrations claude headless"));
        for args in [
            vec!["integrations", "claude"],
            vec!["integrations", "claude", "run"],
        ] {
            let output = f.run(paths.as_os_str(), &args);
            assert_eq!(output.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains("Claude integration command (expected spawn or headless)"));
        }
        f.assert_owner_bytes();
    }

    // traceability: untraced - R805-412 exec failure after PATH selection is a launch boundary outside MCP/headless EARS (EX-412).
    // mutant: retry through bare-name PATH lookup after the selected executable fails.
    #[test]
    fn claude_spawn_cli_reports_exec_failure_without_trying_another_provider() {
        let f = Fixture::new();
        let broken = f.executable("first/claude", "unused", 0);
        fs::write(
            &broken,
            format!("#!{}\n", f.0.join("missing-interpreter").display()),
        )
        .unwrap();
        f.executable("second/claude", "unselected", 29);
        let paths = std::env::join_paths([f.0.join("first"), f.0.join("second")]).unwrap();
        let output = f.run(&paths, &["integrations", "claude", "spawn"]);
        assert_eq!(output.status.code(), Some(127), "{output:?}");
        assert!(output.stdout.is_empty(), "unselected provider must not run");
        assert!(String::from_utf8_lossy(&output.stderr).contains("could not launch Claude"));
        f.assert_owner_bytes();
    }
}

// traceability: untraced - R805-412 platform refusal is a CLI process-launch guard, not a full F-020 integration witness (EX-412).
// mutant: claim successful launch on unsupported platforms.
#[cfg(not(unix))]
#[test]
fn claude_spawn_cli_reports_unsupported_platform_truthfully() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_editxr"))
        .args(["integrations", "claude", "spawn"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("Claude CLI spawn is supported on Unix only"));
}
