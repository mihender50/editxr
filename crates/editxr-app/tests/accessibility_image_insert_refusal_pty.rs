//! Shipped-binary PTY witness: image-reference insertion in a read-only document refuses atomically (F-049-UNW-01 precondition
//! failure, partial; Refs #432).
//!
//! The binary under test is the exact cargo-built `editxr` (`CARGO_BIN_EXE_editxr`), opened as `editxr open <file> --readonly` on a
//! real pty in a fresh private session per route. Two real input routes are compared: the ordinary Ctrl+G keyboard fallback
//! (0x07) and an SGR Alt+left-click press and release, decoded by the terminal reader. Only the existing PTY and status helpers
//! are imported, read-only; the row-specific witness is the inline Python below. No production code, mocked key handler
//! or runtime test hook is involved.
#![cfg(unix)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::path::Path;
use std::process::Command;

/// The inline witness. argv: 1 scripts dir, 2 binary, 3.. scenario names (`readonly-keyboard`, `readonly-mouse`,
/// `writable-keyboard`, `writable-mouse`). Every scenario must pass; any failure raises with the last frame.
const WITNESS: &str = r#"
import os, re, signal, sys, tempfile, time
from pathlib import Path
signal.alarm(170)  # a hard bound on the whole witness: the default SIGALRM action ends this interpreter
sys.path.insert(0, sys.argv[1])
from check_text_input import TextRun, first_frame
from check_image_insert import mouse, PLAIN, INSERTED
from deadline_scale import scaled_deadline

binary, scenarios = sys.argv[2], sys.argv[3:]
CTRL_G, CTRL_S, CTRL_Q = b"\x07", b"\x13", b"\x11"
NOTICE = "Cannot edit: document is read-only"
SOURCE = ["alpha", "beta", "gamma"]
EXPECTED = "alpha\n" + INSERTED + "\nbeta\ngamma\n"
DEADLINE = scaled_deadline(6.0)


def route(name):
    if name == "keyboard":
        return CTRL_G
    # SGR Alt+left press then release on beta (0-based screen row 1 after the caret is on beta), decoded by the real mouse reader
    return mouse(8, 1, 0) + mouse(8, 1, 0, release=True)


def status_of(frame):
    return frame[-1]


def position(frame):
    m = re.search(r"Ln (\d+), Col (\d+)", status_of(frame))
    return (int(m.group(1)), int(m.group(2))) if m else None


def revision(frame):
    m = re.search(r"\| r(\d+)(?=\s|$)", status_of(frame))
    return int(m.group(1)) if m else None


def dump(frame):
    return "\n".join("%2d|%s" % (i, l.rstrip()) for i, l in enumerate(frame) if l.strip())


def poll(run, ok, what):
    """Drain until `ok(frame)` holds; a bounded monotonic deadline, never a fixed sleep. A dead child fails here."""
    until = time.monotonic() + DEADLINE
    while True:
        run.drain(0.1)
        if run.reap() is not None:
            raise AssertionError("%s: the child exited with status %r\n%s" % (what, run.reap(), dump(run.lines())))
        frame = run.lines()
        if ok(frame):
            return frame
        if time.monotonic() >= until:
            raise AssertionError("%s: never observed within %.0f s\n%s" % (what, DEADLINE, dump(frame)))


def source_rows(frame):
    return [l.rstrip() for l in frame[:3]]


def only_source(frame, what):
    assert source_rows(frame) == SOURCE, "%s: source rows changed: %r\n%s" % (what, source_rows(frame), dump(frame))
    assert all(not l.strip() for l in frame[3:-1]), "%s: extra rows appeared\n%s" % (what, dump(frame))
    assert not any("image" in l for l in frame), "%s: an image reference or block appeared\n%s" % (what, dump(frame))


def private_env(tmp):
    home = tmp / "home"
    env = {}
    for name, sub in (("HOME", ""), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_DATA_HOME", "data"),
                      ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run"), ("TMPDIR", "tmp")):
        path = home / sub if sub else home
        path.mkdir(parents=True, exist_ok=True)
        os.chmod(path, 0o700)
        env[name] = str(path)
    return env


def launch(tmp, *extra):
    """Start the binary on a private pty with the document opened by its SHORT name from its own directory.

    The pty child inherits this cwd, so the 80-column status bar always reads `p.md | rN`: a long TMPDIR can no longer push the
    revision marker out of the row and make the verdict depend on the host's path length."""
    old = os.getcwd()
    os.chdir(tmp)
    try:
        return TextRun([binary, "open", "p.md", *extra], env_overrides=private_env(tmp))
    finally:
        os.chdir(old)


def readonly(kind):
    with tempfile.TemporaryDirectory(prefix="akif-ro-%s-" % kind) as tmp_s:
        tmp = Path(tmp_s)
        doc = tmp / "p.md"
        doc.write_text(PLAIN, encoding="utf-8")
        before = doc.read_bytes()
        assert before == PLAIN.encode(), "the private fixture is not the expected bytes"
        with launch(tmp, "--readonly") as run:
            assert first_frame(run, "alpha"), "startup: the document never appeared\n" + dump(run.lines())
            frame = poll(run, lambda f: revision(f) == 0 and position(f) == (1, 1), "startup status r0 Ln 1 Col 1 (the revision marker must be on screen)")
            assert status_of(frame).lstrip().startswith("p.md"), "the status bar must name the document by its short name\n" + dump(frame)
            only_source(frame, "startup")
            run.press("down")
            frame = poll(run, lambda f: position(f) == (2, 1), "navigation Down to beta")
            only_source(frame, "after Down")
            assert revision(frame) == 0 and "[+]" not in status_of(frame), "not clean r0 before the request\n" + dump(frame)
            assert not any(NOTICE in l for l in frame), "a stale refusal notice before the request\n" + dump(frame)
            assert doc.read_bytes() == before

            run.press(route(kind))
            frame = poll(run, lambda f: any(NOTICE in l for l in f), "%s: the new read-only refusal notice" % kind)
            only_source(frame, "%s refusal" % kind)
            assert position(frame) == (2, 1), "%s: the caret moved: %r\n%s" % (kind, position(frame), dump(frame))
            assert "[+]" not in status_of(frame), "%s: the buffer became dirty\n%s" % (kind, dump(frame))
            assert doc.read_bytes() == before, "%s: the on-disk bytes changed" % kind

            # Esc clears the notice so the revision is readable again: r0, clean, same caret, same source.
            run.press("esc")
            frame = poll(run, lambda f: not any(NOTICE in l for l in f) and revision(f) == 0, "%s: r0 after the notice clears" % kind)
            only_source(frame, "%s after Esc" % kind)
            assert position(frame) == (2, 1) and "[+]" not in status_of(frame), "%s: state changed\n%s" % (kind, dump(frame))

            # An ordered navigation key after the refusal proves a live editor, not an unchanged startup frame.
            run.press("right")
            frame = poll(run, lambda f: position(f) == (2, 2), "%s: Right moves the caret to Col 2" % kind)
            only_source(frame, "%s after Right" % kind)
            assert revision(frame) == 0 and "[+]" not in status_of(frame), "%s: edited by navigation\n%s" % (kind, dump(frame))
            assert doc.read_bytes() == before, "%s: the on-disk bytes changed after navigation" % kind

            run.press(CTRL_Q)
            code = run.wait_exit(scaled_deadline(8.0))
            assert code == 0, "%s: clean read-only quit expected status 0, got %r" % (kind, code)
            assert doc.read_bytes() == before, "%s: the on-disk bytes changed at exit" % kind
    print("readonly-%s ok" % kind)


def writable(kind):
    with tempfile.TemporaryDirectory(prefix="akif-rw-%s-" % kind) as tmp_s:
        tmp = Path(tmp_s)
        doc = tmp / "p.md"
        doc.write_text(PLAIN, encoding="utf-8")
        with launch(tmp) as run:
            assert first_frame(run, "alpha"), "startup: the document never appeared\n" + dump(run.lines())
            run.press("down")
            frame = poll(run, lambda f: position(f) == (2, 1) and revision(f) == 0, "writable control: caret on beta at r0")
            run.press(route(kind))
            frame = poll(run, lambda f: any("image.png" in l for l in f) and position(f) == (3, 1),
                         "writable %s control: one image block inserted and the caret displaced to beta" % kind)
            assert "[+]" in status_of(frame), "writable %s control: not dirty after insertion\n%s" % (kind, dump(frame))
            assert not any(NOTICE in l for l in frame), "writable control showed the read-only notice\n" + dump(frame)
            run.press("right")
            frame = poll(run, lambda f: revision(f) == 1 and position(f) == (3, 2), "writable %s control: r1 after one insertion" % kind)
            run.press(CTRL_S)
            until = time.monotonic() + DEADLINE
            while doc.read_bytes() != EXPECTED.encode():
                run.drain(0.1)
                if time.monotonic() >= until:
                    raise AssertionError("writable %s control: saved bytes %r, expected %r\n%s" % (kind, doc.read_bytes(), EXPECTED.encode(), dump(run.lines())))
            assert doc.read_bytes() == EXPECTED.encode()
            assert doc.read_bytes().count(b"![image](") == 1, "writable control inserted more than one reference"
            run.press(CTRL_Q)
            code = run.wait_exit(scaled_deadline(8.0))
            assert code == 0, "writable %s control: clean quit expected 0, got %r" % (kind, code)
    print("writable-%s ok" % kind)


for name in scenarios:
    mode, kind = name.split("-", 1)
    {"readonly": readonly, "writable": writable}[mode](kind)
"#;

fn run_witness(scenarios: &[&str]) {
    run_witness_in(scenarios, None);
}

/// Same witness with the Python parent's `TMPDIR` (and so every private fixture path) pointed at `tmpdir`.
fn run_witness_in(scenarios: &[&str], tmpdir: Option<&Path>) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let scripts_dir = {
        let primary = repo_root.join("scripts");
        if primary.is_dir() {
            primary
        } else {
            repo_root.join("test-support/pty")
        }
    };
    let binary = env!("CARGO_BIN_EXE_editxr");
    assert!(
        Path::new(binary).is_file(),
        "the cargo-built editxr binary is missing at {binary}"
    );
    let mut command = Command::new("python3");
    if let Some(dir) = tmpdir {
        command.env("TMPDIR", dir);
    }
    let output = command
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(WITNESS)
        .arg(&scripts_dir)
        .arg(binary)
        .args(scenarios)
        .output()
        .expect("run the shipped-binary PTY witness via python3");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "shipped-binary PTY witness failed (status {:?}):\nstdout: {stdout}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    for scenario in scenarios {
        assert!(
            stdout.contains(&format!("{scenario} ok")),
            "scenario {scenario} did not report success (an unexecuted route is not a pass):\nstdout: {stdout}"
        );
    }
}

// traceability: F-042-UNW-01 - shipped-binary keyboard and mouse mutations in a read-only session refuse visibly and leave source, revision, clean state, caret and disk bytes unchanged, then navigation proves a live editor
// mutant: delete the `if self.readonly { ... return; }` early return in image_edit.rs insert_image_at (M1) -> a read-only insertion edits the buffer; the source/revision/refusal assertion fails
// mutant: keep the refusal but suppress its "Cannot edit: document is read-only" notification (M2) -> the newly visible refusal notice is never observed
// mutant: move the caret (cursor_col or cursor_row) inside that read-only branch before returning (M3) -> the unchanged-caret assertion fails although bytes and revision are unchanged
#[test]
fn akif_01_readonly_keyboard_and_mouse_refuse_atomically_on_binary() {
    run_witness(&["readonly-keyboard", "readonly-mouse"]);
}

// traceability: untraced - #432, partial F-049-UNW-01, AKIF-03/04: a fresh writable session actually inserts one default image reference for each route, so a globally ignored input cannot satisfy the read-only refusal witness
// mutant: make only the ordinary Ctrl+G insert router arm in editor.rs a no-op (M4) -> the writable keyboard control sees no insertion and no r1, and the saved bytes stay unchanged
#[test]
fn akif_02_each_refused_route_has_a_writable_positive_control() {
    run_witness(&["writable-keyboard", "writable-mouse"]);
}

// traceability: untraced - #432, partial F-049-UNW-01, AKIF-04: the verdict must not depend on the host's TMPDIR length; a 150-character private temp directory must not push the status bar's revision marker off an 80-column row
// mutant: open the fixture by its absolute path again instead of its short name in the launch helper (M5) -> with this long TMPDIR the status bar truncates "| r0" and akif_03 fails at the startup status assertion
#[test]
fn akif_03_status_markers_survive_a_long_tmpdir() {
    let mut long = crate::test_tmp::temp_dir().join(format!("akif03-{}", std::process::id()));
    while long.as_os_str().len() < 150 {
        long.push("long-private-temp-segment");
    }
    std::fs::create_dir_all(&long).expect("create the long private TMPDIR");
    let outcome = std::panic::catch_unwind(|| {
        run_witness_in(
            &[
                "readonly-keyboard",
                "readonly-mouse",
                "writable-keyboard",
                "writable-mouse",
            ],
            Some(&long),
        );
    });
    let top = crate::test_tmp::temp_dir().join(format!("akif03-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
