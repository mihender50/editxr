//! Tests for F-041 CLI Contract.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_app::{parse_cli_args, CliCommand, CliError, Session};
use editxr_core::{ConfigLayer, ConfigSourceLayer, Theme};
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFixture {
    path: PathBuf,
}

impl TempFixture {
    fn new(content: &[u8]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = crate::test_tmp::temp_dir()
            .join(format!("editxr-cli-test-{}-{nanos}-{n}", process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("test.md");
        fs::write(&path, content).expect("write temp fixture");
        Self { path }
    }

    fn file_path(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn cli_contract_preserves_canonical_source_and_revision() {
    // F-041-UBI-01: The system shall implement CLI Contract without bypassing
    // the canonical rope, workspace identity, capability policy, revision
    // checks, or single-writer reducer.
    let fixture = TempFixture::new(b"# CLI Test Document\nLine 2\nLine 3\n");
    let path_str = fixture.file_path().to_str().expect("valid path str");

    let cmd = parse_cli_args([
        "open",
        path_str,
        "--readonly",
        "--line",
        "2",
        "--workspace",
        ".",
    ])
    .expect("parse args");

    match cmd {
        CliCommand::Open {
            options: opts,
            trust,
            ..
        } => {
            assert_eq!(trust, editxr_core::WorkspaceTrust::Restricted);
            assert_eq!(opts.path, *fixture.file_path());
            assert!(opts.readonly);
            assert_eq!(opts.line, Some(2));
            assert_eq!(opts.workspace_root, Some(PathBuf::from(".")));

            // Open session through canonical Session pipeline
            let (_session, document) = Session::open(&opts.path).expect("open session");
            let rope = document.rope();
            assert_eq!(
                rope.to_bytes(),
                b"# CLI Test Document\nLine 2\nLine 3\n".as_slice()
            );
            assert_eq!(document.revision().get(), 0);
            assert_eq!(document.saved_revision().get(), 0);
            assert!(document.is_clean());
        }
        other => panic!("expected Open command, got {other:?}"),
    }
}

#[test]
fn cli_contract_failed_preconditions_preserves_canonical_state() {
    // F-041-UNW-01: If CLI Contract cannot complete its preconditions or
    // external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.

    // 1. Unrecognized argument
    let err_unrecognized = parse_cli_args(["--bogus-option"]);
    assert!(matches!(
        err_unrecognized,
        Err(CliError::UnrecognizedArgument(_))
    ));

    // 2. Missing argument for open
    let err_missing = parse_cli_args(["open"]);
    assert!(matches!(err_missing, Err(CliError::MissingArgument(_))));

    // 3. Invalid line number: 0 is not 1-indexed line
    let err_line_zero = parse_cli_args(["open", "doc.md", "--line", "0"]);
    assert!(matches!(
        err_line_zero,
        Err(CliError::InvalidOptionValue { .. })
    ));

    // 4. Invalid line number: non-numeric
    let err_line_alpha = parse_cli_args(["open", "doc.md", "--line", "abc"]);
    assert!(matches!(
        err_line_alpha,
        Err(CliError::InvalidOptionValue { .. })
    ));

    // 5. Missing value after --workspace
    let err_ws = parse_cli_args(["open", "doc.md", "--workspace"]);
    assert!(matches!(err_ws, Err(CliError::MissingArgument(_))));
}

#[test]
fn cli_contract_parses_options_and_flags() {
    // Version
    assert_eq!(parse_cli_args(["--version"]).unwrap(), CliCommand::Version);
    assert_eq!(parse_cli_args(["-V"]).unwrap(), CliCommand::Version);

    // Help
    assert_eq!(parse_cli_args(["--help"]).unwrap(), CliCommand::Help);
    assert_eq!(parse_cli_args(["-h"]).unwrap(), CliCommand::Help);
    assert_eq!(parse_cli_args([] as [&str; 0]).unwrap(), CliCommand::New);

    // Direct file open syntax
    let direct = parse_cli_args(["notes.md", "--readonly"]).unwrap();
    match direct {
        CliCommand::Open {
            options: opts,
            trust,
            ..
        } => {
            assert_eq!(trust, editxr_core::WorkspaceTrust::Restricted);
            assert_eq!(opts.path, PathBuf::from("notes.md"));
            assert!(opts.readonly);
            assert_eq!(opts.line, None);
        }
        other => panic!("expected Open, got {other:?}"),
    }
}

// traceability: F-041 - binary help truth regression for issue 263
#[test]
fn cli_help_describes_available_editor() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_editxr"))
        .arg("--help")
        .output()
        .expect("run help");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("UTF-8 help");
    assert!(!help.contains("not available yet"), "stale help: {help}");
}

// traceability: F-045-UBI-01 - CLI opens default to restricted trust and require an explicit trusted opt-in.
#[test]
fn cli_open_is_restricted_unless_trust_is_explicit() {
    let fixture = TempFixture::new(b"# Trust probe\n");
    let binary = env!("CARGO_BIN_EXE_editxr");
    let path = fixture.file_path();

    let trusted = std::process::Command::new(binary)
        .args(["open", path.to_str().unwrap(), "--trust"])
        .output()
        .expect("run trusted open");
    assert!(trusted.status.success(), "{trusted:?}");
    assert!(
        String::from_utf8_lossy(&trusted.stdout).contains("workspace trust selected trusted"),
        "explicit trust selection must be visible without claiming policy activation: {trusted:?}"
    );

    let restricted = std::process::Command::new(binary)
        .args(["open", path.to_str().unwrap()])
        .output()
        .expect("run default open");
    assert!(restricted.status.success(), "{restricted:?}");
    assert!(
        String::from_utf8_lossy(&restricted.stdout).contains("workspace trust selected restricted"),
        "CLI open must select restricted trust without claiming policy activation: {restricted:?}"
    );

    assert!(matches!(
        parse_cli_args(["open", path.to_str().unwrap(), "--trust-level", "trusted"]),
        Err(CliError::UnrecognizedArgument(flag)) if flag == "--trust-level"
    ));
}

// traceability: F-032-EVT-01 F-032-STA-01 - binary startup loads and validates user config before activation.
#[test]
fn cli_open_loads_user_config_and_reports_invalid_field_without_losing_defaults() {
    let fixture = TempFixture::new(b"# Config probe\n");
    let root = fixture.file_path().parent().unwrap();
    let config_dir = if cfg!(target_os = "macos") {
        root.join("Library/Application Support/editxr")
    } else if cfg!(windows) {
        root.join("AppData/Roaming/editxr")
    } else {
        root.join(".config/editxr")
    };
    fs::create_dir_all(&config_dir).unwrap();
    let config = config_dir.join("config.toml");
    fs::write(&config, "theme = \"light\"\n").unwrap();
    let run = || {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_editxr"));
        cmd.args(["open", fixture.file_path().to_str().unwrap()])
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("APPDATA", root.join("AppData/Roaming"))
            .env_remove("XDG_CONFIG_HOME");
        cmd.output().unwrap()
    };
    let loaded = run();
    assert!(loaded.status.success(), "{loaded:?}");
    assert!(
        String::from_utf8_lossy(&loaded.stdout).contains("  theme          Light"),
        "on-disk config must affect production open: {loaded:?}"
    );

    fs::write(&config, "tab_width = 0\n").unwrap();
    let invalid = run();
    assert!(
        invalid.status.success(),
        "safe defaults must remain usable: {invalid:?}"
    );
    assert!(String::from_utf8_lossy(&invalid.stdout).contains("  theme          Dark"));
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("tab_width"),
        "invalid field needs an actionable diagnostic: {invalid:?}"
    );
}

// traceability: F-045-UBI-01 - the binary applies an on-disk workspace layer only after explicit trust.
#[test]
fn cli_trust_controls_on_disk_workspace_configuration() {
    let fixture = TempFixture::new(b"# Workspace config probe\n");
    let root = fixture.file_path().parent().unwrap();
    let config_dir = root.join(".editxr");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("config.toml"), "theme = \"light\"\n").unwrap();
    let run = |trusted: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_editxr"));
        cmd.args(["open", fixture.file_path().to_str().unwrap()]);
        if trusted {
            cmd.arg("--trust");
        }
        cmd.env("HOME", root.join("no-user-config"))
            .env("USERPROFILE", root.join("no-user-config"))
            .env("APPDATA", root.join("no-user-config"))
            .env_remove("XDG_CONFIG_HOME");
        cmd.output().unwrap()
    };
    let restricted = run(false);
    let trusted = run(true);
    assert!(restricted.status.success() && trusted.status.success());
    assert!(
        String::from_utf8_lossy(&restricted.stdout).contains("  theme          Dark"),
        "default CLI open must ignore the workspace theme: {restricted:?}"
    );
    assert!(
        String::from_utf8_lossy(&trusted.stdout).contains("  theme          Light"),
        "explicit --trust must activate the workspace theme: {trusted:?}"
    );
}

// traceability: F-045-UBI-01 - the selected tier controls the prerequisite resolver when supplied workspace layers.
#[test]
fn cli_trust_selection_resolves_supplied_workspace_layers() {
    let layers = [(
        ConfigSourceLayer::Workspace,
        ConfigLayer {
            theme: Some(Theme::Light),
            a2a_network_listener: Some(true),
            ..Default::default()
        },
    )];

    for (args, expected_theme, expected_a2a) in [
        (vec!["open", "doc.md"], Theme::Dark, false),
        (vec!["open", "doc.md", "--trust"], Theme::Light, true),
    ] {
        let CliCommand::Open { options, trust, .. } = parse_cli_args(args).unwrap() else {
            panic!("expected open command");
        };
        let manager = editxr_app::cli::resolve_open_configuration(&options, trust, &layers)
            .expect("resolve selected trust tier");
        assert_eq!(manager.active().theme, expected_theme);
        assert_eq!(manager.active().a2a_network_listener, expected_a2a);
    }
}

// traceability: F-045-UBI-01 - a bare relative open path yields a nonempty identity in blocked-setting diagnostics.
#[test]
fn relative_cli_open_uses_nonempty_workspace_diagnostic() {
    let CliCommand::Open { options, trust, .. } = parse_cli_args(["open", "doc.md"]).unwrap()
    else {
        panic!("expected open command");
    };
    let layers = [(
        ConfigSourceLayer::Workspace,
        ConfigLayer {
            theme: Some(Theme::Light),
            ..Default::default()
        },
    )];
    let manager = editxr_app::cli::resolve_open_configuration(&options, trust, &layers).unwrap();
    assert_eq!(manager.security_diagnostics().len(), 1);
    assert_eq!(
        manager.security_diagnostics()[0].workspace_id,
        "unknown-workspace"
    );
}

// traceability: untraced #409 - F-017 agent writes are an explicit CLI opt-in, not a default.
#[test]
fn agent_write_opt_in_is_explicit_for_named_and_direct_open() {
    for args in [
        vec!["open", "doc.md", "--trust", "--allow-agent-writes"],
        vec!["doc.md", "--allow-agent-writes", "--trust"],
    ] {
        let CliCommand::Open {
            trust,
            allow_agent_writes,
            ..
        } = parse_cli_args(args).unwrap()
        else {
            panic!("expected open");
        };
        assert_eq!(trust, editxr_core::WorkspaceTrust::Trusted);
        assert!(allow_agent_writes);
    }
    let CliCommand::Open {
        allow_agent_writes, ..
    } = parse_cli_args(["open", "doc.md"]).unwrap()
    else {
        panic!("expected open");
    };
    assert!(!allow_agent_writes);
}

// traceability: untraced #409 - F-017 process grant requires both trust and explicit opt-in on every platform.
#[test]
fn agent_write_grant_requires_trust_and_opt_in() {
    use editxr_app::write_grant_allowed;
    use editxr_core::WorkspaceTrust;
    assert!(!write_grant_allowed(WorkspaceTrust::Restricted, false));
    assert!(!write_grant_allowed(WorkspaceTrust::Restricted, true));
    assert!(!write_grant_allowed(WorkspaceTrust::Default, true));
    assert!(!write_grant_allowed(WorkspaceTrust::Trusted, false));
    assert!(write_grant_allowed(WorkspaceTrust::Trusted, true));
}

// traceability: F-051-UBI-01 - the shipping binary migrates a config to a new file and refuses to overwrite it.
#[test]
fn migrate_config_cli_writes_new_file_and_refuses_overwrite() {
    let fixture = TempFixture::new(b"theme = \"dark\"\n");
    let input = fixture.file_path().clone();
    let output = input.with_file_name("migrated.toml");
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_editxr"))
            .args(["migrate-config", "--from-version", "0.9"])
            .arg(&input)
            .arg(&output)
            .output()
            .expect("run migrate-config")
    };

    let first = run();
    assert!(first.status.success(), "{first:?}");
    let migrated = fs::read(&output).expect("migrated output");
    assert!(
        String::from_utf8_lossy(&migrated).contains("tab_width = 4"),
        "migrated config must carry the current schema"
    );
    assert_eq!(fs::read(&input).unwrap(), b"theme = \"dark\"\n");

    let second = run();
    assert!(!second.status.success(), "{second:?}");
    assert_eq!(fs::read(&output).unwrap(), migrated);
}

// traceability: F-041-UBI-01 - the shipped CLI reports exact logical lines and words for empty, newline, Markdown, BOM and CRLF inputs.
#[test]
fn cli_open_prints_logical_lines_and_words_lines_in_order() {
    let binary = env!("CARGO_BIN_EXE_editxr");
    for (content, lines, words) in [
        (&b"a\nb\n"[..], 2, 2),
        (&b""[..], 0, 0),
        (&b"# Title here\n\n**bold** text\n"[..], 3, 5),
        (&b"\xEF\xBB\xBFhello\r\n"[..], 1, 1),
    ] {
        let fixture = TempFixture::new(content);
        let out = std::process::Command::new(binary)
            .args(["open", fixture.file_path().to_str().unwrap()])
            .output()
            .expect("run open");
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let l = format!("  lines          {lines}\n  words          {words}\n");
        assert!(stdout.contains(&l), "{content:?}: {stdout}");
        let bytes_at = stdout.find("  bytes ").unwrap();
        let lines_at = stdout.find("  lines ").unwrap();
        let enc_at = stdout.find("  encoding ").unwrap();
        assert!(bytes_at < lines_at && lines_at < enc_at, "{stdout}");
    }
}

// traceability: untraced - R935-STATS-04 live in the slice spec; spec/ manifests are outside Touches
#[test]
fn cli_open_statistics_other_lines_unchanged() {
    let fixture = TempFixture::new(b"a\nb\n");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_editxr"))
        .args(["open", fixture.file_path().to_str().unwrap()])
        .output()
        .expect("run open");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let labels: Vec<&str> = stdout.lines().skip(1).map(str::trim_start).collect();
    let want = [
        "bytes          4",
        "lines          2",
        "words          2",
        "encoding       UTF-8, BOM absent",
        "line endings   LF",
        "revision       r0",
        "saved revision r0",
        "workspace trust selected restricted",
        "config files   0",
    ];
    for (got, w) in labels.iter().zip(want) {
        assert!(got.starts_with(w), "{got:?} vs {w:?}\n{stdout}");
    }
    assert!(labels.len() >= want.len(), "{stdout}");
}
