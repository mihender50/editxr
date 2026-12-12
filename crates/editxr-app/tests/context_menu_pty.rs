//! Shipped-binary PTY witness for right-click outside selection (F-010-EVT-11, Refs #253).
#![cfg(unix)]

// traceability: F-010-EVT-11 - shipped-binary PTY witness driving SGR mouse drag on row 0, menu Copy, exclusive-end (0, 4) right-click boundary, outside right-click on row 1 with menu Paste, and single Ctrl+Z undo.
// mutant: replacing (start..end).contains(&click_offset) with (start..=end).contains(&click_offset) in handle_right_click fails at exclusive selection end (0, 4) on the shipped binary PTY
// mutant: move refuse_if_agent_writes_blocked before the no-session guard in take_authorized_codex_mutation; human Copy/Paste emits an App Server refusal marker.
#[test]
fn context_menu_right_click_outside_selection_moves_caret_on_pty() {
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let scripts_dir = {
        let primary = repo_root.join("scripts");
        if primary.is_dir() {
            primary
        } else {
            repo_root.join("test-support/pty")
        }
    };
    let script = r#"
import sys, tempfile
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from check_text_input import (
    DOC, drag, first_frame, menu_shown, open_run, right_click, row_is, verdict
)

binary = sys.argv[2]
with tempfile.TemporaryDirectory(prefix="253-oq7-pty-") as tmp_str:
    tmp = Path(tmp_str)
    with open_run([binary], tmp, "oq7", DOC) as run:
        assert first_frame(run, "hello"), "document never appeared on PTY"

        # 1. Select [1, 4) ("ell") on row 0 via SGR mouse drag, right-click inside at (0, 2), and Copy from menu.
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press(right_click(0, 2), "down", "enter")
        rows = run.lines()
        assert not any("CODEX_APP_SERVER_" in row for row in rows), (
            f"human Copy without an App Server session must not emit App Server markers: {rows[:2]!r}"
        )
        assert row_is(rows, 0, "hello") and row_is(rows, 1, "second"), f"after Copy: {rows[:2]!r}"
        assert run.clipboard_payloads() == ["ell"], f"OSC 52 payloads: {run.clipboard_payloads()!r}"

        # 2. Exclusive-end boundary: with [1, 4) still selected, right-click at (0, 4) moves caret to (0, 4) and ends selection.
        run.press(right_click(0, 4))
        assert menu_shown(run.lines()), "menu did not open at exclusive end (0, 4)"
        run.press("esc", "X")
        rows = run.lines()
        assert row_is(rows, 0, "hellXo") and row_is(rows, 1, "second"), (
            f"exclusive end (0, 4) must insert at col 4 instead of replacing selection: {rows[:2]!r}"
        )
        run.press(b"\x1a")
        rows = run.lines()
        assert row_is(rows, 0, "hello") and row_is(rows, 1, "second"), f"after undo of X: {rows[:2]!r}"

        # 3. Re-select [1, 4) on row 0, right-click outside on row 1 col 3, and run Paste from the context menu.
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press(right_click(1, 3))
        assert menu_shown(run.lines()), "menu did not open on outside right-click at (1, 3)"
        run.press("down", "down", "enter")
        rows = run.lines()
        assert not any("CODEX_APP_SERVER_" in row for row in rows), (
            f"human Paste without an App Server session must not emit App Server markers: {rows[:2]!r}"
        )
        assert row_is(rows, 0, "hello"), f"row 0 must stay unchanged after Paste at row 1: {rows[:2]!r}"
        assert row_is(rows, 1, "secellond"), f"Paste must insert at clicked cell (1, 3): {rows[:2]!r}"

        # 4. Single Ctrl+Z undo restores row 1 to "second" while row 0 stays "hello".
        run.press(b"\x1a")
        rows = run.lines()
        assert row_is(rows, 0, "hello") and row_is(rows, 1, "second"), f"after single undo: {rows[:2]!r}"

        ok, detail = verdict(True, "outside right-click Paste and single undo verified on PTY", run)
        assert ok, detail
        print(detail)
"#;
    let output = std::process::Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(script)
        .arg(&scripts_dir)
        .arg(env!("CARGO_BIN_EXE_editxr"))
        .output()
        .expect("run shipped-binary PTY witness via python3");
    assert!(
        output.status.success(),
        "shipped-binary PTY witness failed (status {:?}):\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
