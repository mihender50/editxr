//! Binary CLI startup guard integration tests for `--web` / `--web-port` (`T-060-09`, `F-060`).

use std::process::{Command, Stdio};

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_editxr")
}

// traceability: F-060 - F-060-OPT-01, OPT-03, UNW-11, UNW-13, UNW-14 / S-WEB-01, S-WEB-04, S-WEB-06
// mutant: allow --web without a TTY, allow --web-port without --web, or activate web via EDITXR_WEB=1
#[test]
fn web_cli_binary_refuses_non_tty_and_invalid_flags_and_ignores_env() {
    let dir = test_tmp::temp_dir().join(format!("editxr-web-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let doc = dir.join("sample.md");
    std::fs::write(&doc, "hello\n").expect("write sample doc");

    // 1. --web with non-TTY stdin/stdout -> exit 2 (UNW-11).
    let out = Command::new(bin())
        .args(["open", doc.to_str().unwrap(), "--web"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run editxr --web non-tty");
    assert_eq!(
        out.status.code(),
        Some(2),
        "non-TTY --web must exit 2: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "non-TTY --web must print no browser link to stdout"
    );

    // 2. --web-port without --web -> exit 2 (OPT-03, UNW-13).
    let out = Command::new(bin())
        .args(["open", doc.to_str().unwrap(), "--web-port", "48123"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run editxr --web-port without --web");
    assert_eq!(out.status.code(), Some(2));

    // 3. Invalid --web-port values (0, 80, +48123) -> exit 2 (UNW-14).
    for bad in ["0", "80", "1023", "65536", "+48123", "abc"] {
        let out = Command::new(bin())
            .args(["open", doc.to_str().unwrap(), "--web", "--web-port", bad])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run editxr bad --web-port");
        assert_eq!(
            out.status.code(),
            Some(2),
            "bad --web-port {bad} must exit 2"
        );
    }

    // 4. EDITXR_WEB=1 without --web does NOT activate web mode (OPT-01).
    let out = Command::new(bin())
        .args(["open", doc.to_str().unwrap()])
        .env("EDITXR_WEB", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run editxr with EDITXR_WEB=1");
    assert_eq!(
        out.status.code(),
        Some(0),
        "EDITXR_WEB=1 must be ignored: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("http://127.0.0.1:"),
        "EDITXR_WEB=1 must never start web listener: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
