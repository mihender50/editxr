//! The CLI's controlling-terminal hand-back contract (411b).
#![cfg(unix)]

fn check_exit(mode: &str) {
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/foreground_group.py"
        ))
        .arg(env!("CARGO_BIN_EXE_editxr"))
        .arg(mode)
        .output()
        .expect("run the fixture-only PTY supervisor");
    assert!(
        output.status.success(),
        "PTY fixture failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"stopped\": false"));
}

// traceability: untraced - 411B-01/02 CLI hand-back is outside F-019 App Server EARS (EX-411b).
#[test]
fn codex_normal_exit_restores_foreground_without_sigttou_stop() {
    check_exit("normal");
}

// traceability: untraced - 411B-01/02 CLI hand-back is outside F-019 App Server EARS (EX-411b).
#[test]
fn codex_error_exit_restores_foreground_without_sigttou_stop() {
    check_exit("error");
}

// traceability: untraced - 411B-01/02 CLI hand-back is outside F-019 App Server EARS (EX-411b).
#[test]
fn codex_signal_exit_restores_foreground_without_sigttou_stop() {
    check_exit("signal");
}
