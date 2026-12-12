//! Shipped-binary PTY witnesses for `Generate image` early refusals and consent
//! wording (`#1247`, partial `F-059`, `GEA1-01..04`).
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

const WITNESS_SCRIPT: &str = r#"import os
import re
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

SCRIPTS_DIR, BINARY_ARG, README_ARG, SELECT = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
sys.path.insert(0, SCRIPTS_DIR)

from deadline_scale import scaled_deadline  # noqa: E402
from pty_witness import Run, key, runnable  # noqa: E402

BINARY = Path(BINARY_ARG)
CANARY = "editxr-gea1-canary-secret-71b9e0-do-not-leak"
CTRL_P, ENTER, TAB, ESC = key("ctrl+p"), key("enter"), key("tab"), key("esc")
DISABLED = "live generation is disabled"
NO_KEY = "No key in OS keychain or EDITXR_IMAGE_API_KEY"
CONSENT = "Send this prompt to an image service?"
GEMINI_TERMS = (
    "Gemini direct. The provider may charge even if you cancel; cost is not guaranteed. "
    "Keychain first, EDITXR_IMAGE_API_KEY fallback. Only this prompt is sent. "
    "Editing during generation may require manual placement."
)
FIXTURE_COST = "Offline fixture; no network, no key, no charge. Returns one local image file."


class Unobserved(Exception):
    """The scenario did not happen (exit 2), as opposed to the product being wrong."""


class Wrong(Exception):
    """The product is wrong (exit 1)."""


def png_bytes(width=2, height=2):
    def chunk(kind, payload):
        return (struct.pack(">I", len(payload)) + kind + payload
                + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF))

    row = b"\x00" + b"\x80" * (width * 3)
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * height, 9)) + chunk(b"IEND", b""))


def isolated_env(home):
    for sub in ("config", "state", "data", "cache", "run", "tmp", "doc", "Library/Application Support"):
        (home / sub).mkdir(mode=0o700, parents=True, exist_ok=True)
    env = {name: None for name in os.environ if name.startswith("EDITXR_")}
    env.update({
        "HOME": str(home), "XDG_CONFIG_HOME": str(home / "config"), "XDG_STATE_HOME": str(home / "state"),
        "XDG_DATA_HOME": str(home / "data"), "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_RUNTIME_DIR": str(home / "run"), "TMPDIR": str(home / "tmp"),
        "EDITXR_DISABLE_FACTORY": "1", "NO_COLOR": None, "CLICOLOR_FORCE": None, "FORCE_COLOR": None,
        "COLORTERM": None, "KITTY_WINDOW_ID": None, "TMUX": None, "STY": None,
    })
    return env


def write_gemini_config(home):
    text = '[image_generation]\nprovider = "gemini"\n'
    for rel in ("config/editxr/config.toml", "Library/Application Support/editxr/config.toml"):
        path = home / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def process_env(overrides):
    env = dict(os.environ)
    for name, value in overrides.items():
        if value is None:
            env.pop(name, None)
        else:
            env[name] = value
    return env


def screen_text(run):
    return "\n".join(row.rstrip() for row in run.rows_text())


def until(run, predicate, timeout=15.0):
    end = time.monotonic() + scaled_deadline(timeout)
    while time.monotonic() < end:
        run.drain(0.05)
        if predicate():
            return True
        if run.reap() is not None:
            run.drain(0.1)
            return predicate()
    return predicate()


def need(run, predicate, what, timeout=15.0):
    if not until(run, predicate, timeout):
        raise Unobserved(f"{what}; screen:\n{screen_text(run)}")


def launch(home, overrides, rows, cols, text=b"alpha\nbeta\ngamma\n"):
    doc = home / "doc" / "p.md"
    doc.write_bytes(text)
    run = Run([str(BINARY), doc.name], rows=rows, cols=cols, env_overrides=overrides, cwd=str(doc.parent))
    run.start(4.0)
    need(run, lambda: "alpha" in screen_text(run), "the document never appeared")
    return run, doc


def run_generate_command(run):
    run.send(CTRL_P, settle=0.0)
    need(run, lambda: "─" * 10 in screen_text(run), "the palette never opened")
    run.send(b"Generate image", settle=0.0)
    need(run, lambda: "Generate image" in screen_text(run), "the palette never listed Generate image")
    run.send(ENTER, settle=0.0)


def open_prompt_and_consent(run, prompt, model):
    run_generate_command(run)
    need(run, lambda: f"Generate image ({model}" in screen_text(run) and "Enter: preview" in screen_text(run),
         "the prompt never opened")
    run.send(prompt.encode(), settle=0.0)
    need(run, lambda: prompt in screen_text(run), "the prompt text never rendered")
    run.send(ENTER, settle=0.0)
    need(run, lambda: CONSENT in screen_text(run) or "Review full terms" in screen_text(run),
         "the consent never opened")


def cost_text(rows):
    """The wrapped Cost block as one string with all whitespace removed (wrap rows may lose spaces)."""
    parts, inside = [], False
    for row in rows:
        stripped = row.strip()
        if stripped.startswith("Cost:"):
            inside = True
            parts.append(stripped[len("Cost:"):])
        elif inside:
            if stripped.startswith("Sent") or not stripped:
                break
            parts.append(stripped)
    return "".join("".join(parts).split())


def key_status(overrides):
    result = subprocess.run([str(BINARY), "image-key", "status"], env=process_env(overrides),
                            capture_output=True, text=True, timeout=60)
    return (result.stdout + result.stderr).strip()


def leaked(run, home):
    if CANARY.encode() in bytes(run.raw):
        return True
    for path in home.rglob("*"):
        try:
            if path.is_file() and CANARY.encode() in path.read_bytes():
                return True
        except OSError:
            pass
    return False


def gea1_01(tmp):
    """GEA1-01: disabled generation is reported at once; no prompt, no consent."""
    home = tmp / "g01"
    overrides = isolated_env(home)
    run, doc = launch(home, overrides, 30, 100)
    with run:
        run_generate_command(run)
        need(run, lambda: DISABLED in screen_text(run), "no 'disabled' notice at the command")
        text = screen_text(run)
        problems = []
        if "Generate image (" in text or CONSENT in text:
            problems.append(f"a prompt or consent opened for disabled generation:\n{text}")
        if sorted(p.name for p in doc.parent.iterdir()) != ["p.md"]:
            problems.append("a file appeared beside the document")
        return problems


def gea1_02(tmp):
    """GEA1-02: a missing key is refused before the prompt, naming both places."""
    home = tmp / "g02"
    overrides = isolated_env(home)
    write_gemini_config(home)
    overrides["EDITXR_IMAGE_API_KEY"] = None
    status = key_status(overrides)
    if "image key: set" in status or "locked" in status.lower() or "invalid" in status.lower():
        print("GEA1_SKIP: this machine's keychain holds an image key (or cannot answer); not reading it")
        return None
    run, doc = launch(home, overrides, 30, 100)
    with run:
        run_generate_command(run)
        need(run, lambda: NO_KEY in screen_text(run) or "Generate image (" in screen_text(run),
             "neither a refusal nor a prompt appeared")
        text = screen_text(run)
        problems = []
        if NO_KEY not in text:
            problems.append(f"no missing-key refusal at the command:\n{text}")
        if "Generate image (" in text or CONSENT in text or "Review full terms" in text:
            problems.append(f"a prompt or consent opened without a key:\n{text}")
        if "editxr image-key set" not in text:
            problems.append("the refusal does not say how to set a key")
        return problems


def gea1_02_control(tmp):
    """With a key in the environment the prompt does open (so the refusal depends on the key)."""
    home = tmp / "g02c"
    overrides = isolated_env(home)
    write_gemini_config(home)
    overrides["EDITXR_IMAGE_API_KEY"] = CANARY
    run, doc = launch(home, overrides, 40, 100)
    with run:
        open_prompt_and_consent(run, "a red ridge", "gemini")
        text = screen_text(run)
        problems = []
        match = re.search(r"Directory:\s*(.+?)\.\s*Attempts", cost_join_rows(run.rows_text()))
        if not match:
            problems.append(f"the live consent shows no Directory:\n{text}")
        else:
            shown = Path(match.group(1).replace(" ", ""))
            if shown.name != "assets" or shown.parent.resolve() != doc.parent.resolve():
                problems.append(f"live consent directory {shown} is not <doc dir>/assets")
        run.send(ESC, settle=0.0)
        if leaked(run, home):
            problems.append("the key leaked into the output or onto disk")
        return problems


def cost_join_rows(rows):
    """All rows of the consent between 'Cost:' (or the live terms) and the Sent/Prompt label, joined."""
    parts = []
    for row in rows:
        stripped = row.strip()
        if stripped:
            parts.append(stripped)
    return " ".join(parts)


def gea1_03(tmp):
    """GEA1-03: the consent names the directory the file lands in; README says the same place."""
    home = tmp / "g03"
    overrides = isolated_env(home)
    fixture = home / "fixture.png"
    fixture.write_bytes(png_bytes())
    overrides["EDITXR_IMAGE_FIXTURE"] = str(fixture)
    run, doc = launch(home, overrides, 30, 100)
    with run:
        open_prompt_and_consent(run, "red ridge", "offline-fixture")
        rows = run.rows_text()
        match = re.search(r"Directory:\s*(.+?)\.\s*Attempts", " ".join(r.strip() for r in rows if r.strip()))
        problems = []
        if not match:
            return [f"the consent shows no Directory:\n{screen_text(run)}"]
        shown = Path(match.group(1).replace(" ", ""))
        end = time.monotonic() + scaled_deadline(20.0)
        while "[ Allow ]" not in screen_text(run) and time.monotonic() < end:
            run.send(TAB, settle=0.0)
            until(run, lambda: "[ Allow ]" in screen_text(run), 0.4)
        while CONSENT in screen_text(run) and time.monotonic() < end:
            run.send(ENTER, settle=0.0)
            until(run, lambda: CONSENT not in screen_text(run), 0.4)
        written = []
        while not written and time.monotonic() < end:
            run.drain(0.1)
            written = [p for p in doc.parent.iterdir() if p.name != "p.md"]
        if len(written) != 1:
            return [f"expected one written file beside the document, found {sorted(p.name for p in written)}"]
        if written[0].parent.resolve() != shown.resolve():
            problems.append(f"the file landed in {written[0].parent.resolve()} but the consent said {shown}")
        readme = Path(README_ARG).read_text(encoding="utf-8")
        flat = " ".join(readme.split())
        if "directly beside the document" not in flat or "`assets` folder beside the document" not in flat:
            problems.append("README does not name both places the image is written")
        return problems


def gea1_04_labels(tmp):
    """GEA1-04: the palette's label is gone while the prompt and the consent are open."""
    home = tmp / "g04a"
    overrides = isolated_env(home)
    fixture = home / "fixture.png"
    fixture.write_bytes(png_bytes())
    overrides["EDITXR_IMAGE_FIXTURE"] = str(fixture)
    run, doc = launch(home, overrides, 30, 100)
    with run:
        problems = []
        run_generate_command(run)
        need(run, lambda: "Enter: preview" in screen_text(run), "the prompt never opened")
        if "Command Palette (" in screen_text(run):
            problems.append("the palette label is still on the status line under the prompt")
        run.send(b"x", settle=0.0)
        need(run, lambda: "Enter: preview" in screen_text(run), "prompt")
        run.send(ENTER, settle=0.0)
        need(run, lambda: CONSENT in screen_text(run), "the consent never opened")
        if "Command Palette (" in screen_text(run):
            problems.append("the palette label is still on the status line under the consent")
        return problems


def gea1_04_fixture_cost(tmp):
    """GEA1-04: the fixture consent shows its whole Cost line, wrapped at a narrow viewport."""
    home = tmp / "g04b"
    overrides = isolated_env(home)
    fixture = home / "fixture.png"
    fixture.write_bytes(png_bytes())
    overrides["EDITXR_IMAGE_FIXTURE"] = str(fixture)
    run, doc = launch(home, overrides, 40, 60)
    with run:
        open_prompt_and_consent(run, "x", "offline-fixture")
        rows = run.rows_text()
        flat = cost_text(rows)
        problems = []
        for want in ("".join(FIXTURE_COST.split()), "Options:16:9,1K.", "Attemptsremaining:"):
            if want not in flat:
                problems.append(f"the Cost line is cut: {want!r} missing from {flat!r}")
        if "full terms apply" in screen_text(run):
            problems.append("the Cost line wrapped completely yet the consent still claims it is cut")
        return problems


def gea1_04_gemini_wrap(tmp):
    """GEA1-04: the Gemini consent breaks at spaces at the viewport width; no word is split."""
    home = tmp / "g04c"
    overrides = isolated_env(home)
    write_gemini_config(home)
    overrides["EDITXR_IMAGE_API_KEY"] = CANARY
    run, doc = launch(home, overrides, 50, 50)
    with run:
        open_prompt_and_consent(run, "x", "gemini")
        rows = [row.rstrip() for row in run.rows_text()]
        tokens = {tok for row in rows for tok in row.split()}
        problems = []
        for word in GEMINI_TERMS.split():
            if word not in tokens:
                problems.append(f"the word {word!r} is split across rows or missing")
        if max((len(row) for row in rows), default=0) > 50:
            problems.append("a row is longer than the viewport")
        run.send(ESC, settle=0.0)
        if leaked(run, home):
            problems.append("the key leaked into the output or onto disk")
        return problems


SCENARIOS = (
    ("GEA1-01 disabled at once", gea1_01),
    ("GEA1-02 missing key refused before the prompt", gea1_02),
    ("GEA1-02 control: a key lets the prompt open, live directory is <doc>/assets", gea1_02_control),
    ("GEA1-03 consent directory is where the file lands", gea1_03),
    ("GEA1-04 palette label gone under prompt and consent", gea1_04_labels),
    ("GEA1-04 fixture consent shows the whole Cost line", gea1_04_fixture_cost),
    ("GEA1-04 Gemini consent breaks at spaces", gea1_04_gemini_wrap),
)


def main():
    if not runnable(BINARY):
        print(f"gea1: no verdict: not an executable: {BINARY}")
        return 2
    failed = ran = 0
    with tempfile.TemporaryDirectory(prefix="gea1-", dir="/tmp") as tmp_name:
        tmp = Path(tmp_name)
        for label, scenario in SCENARIOS:
            if not label.startswith(SELECT):
                continue
            try:
                problems = scenario(tmp)
            except Unobserved as error:
                print(f"gea1: no verdict: {label}: {error}")
                return 2
            if problems is None:
                print(f"  SKIP {label}")
                continue
            ran += 1
            print(f"  {'PASS' if not problems else 'FAIL'} {label}")
            for problem in problems:
                print(f"       {problem}")
            failed += bool(problems)
    if ran == 0 and not failed:
        print(f"gea1: no verdict: nothing matched {SELECT!r}")
        return 2
    if failed:
        print(f"gea1: {failed} of {ran} checks FAILED")
        return 1
    print(f"gea1: verified {ran} checks")
    return 0


raise SystemExit(main())
"#;

fn run_witness(select: &str) {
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
    let output = Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(WITNESS_SCRIPT)
        .arg(&scripts_dir)
        .arg(env!("CARGO_BIN_EXE_editxr"))
        .arg(repo_root.join("README.md"))
        .arg(select)
        .stdin(Stdio::null())
        .output()
        .expect("spawn python3 for the shipped-binary GEA1 witness");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("gea1: verified"),
        "GEA1 witness {select} failed (status {:?}):\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        !stdout.contains("editxr-gea1-canary-secret")
            && !stderr.contains("editxr-gea1-canary-secret"),
        "GEA1 witness {select} leaked the key canary"
    );
}

// traceability: untraced - #1247, partial F-059, GEA1-01 shipped-binary PTY witness: Generate image with no provider reports "live generation is disabled" at once and opens neither the prompt nor the consent; protected manifest outside Touches
// mutant: M1 (GEA1-01) move the live_disabled() check in start_image_generation (crates/editxr-app/src/editor/image_generation.rs) back behind the prompt so the notice only appears after Allow
#[test]
fn gea1_01_disabled_generation_is_reported_before_prompt_and_consent() {
    run_witness("GEA1-01");
}

// traceability: untraced - #1247, partial F-059, GEA1-02 shipped-binary PTY witness: provider gemini with no keychain key and no EDITXR_IMAGE_API_KEY is refused before the prompt, naming both places, and a key never prints; protected manifest outside Touches
// mutant: M2 (GEA1-02) drop the live_key_absent() refusal in start_image_generation (crates/editxr-app/src/editor/image_generation.rs) so the prompt and consent open without a key
#[test]
fn gea1_02_missing_key_is_refused_before_the_prompt_naming_both_places() {
    run_witness("GEA1-02");
}

// traceability: untraced - #1247, partial F-059, GEA1-03 shipped-binary PTY witness: the consent names the directory the generated file lands in and the README names the same places; protected manifest outside Touches
// mutant: M3 (GEA1-03) change the directory text in the consent (Capture.directory in crates/editxr-app/src/editor/image_generation.rs) without changing where the worker writes the file
#[test]
fn gea1_03_consent_directory_matches_where_the_file_is_written() {
    run_witness("GEA1-03");
}

// traceability: untraced - #1247, partial F-059, GEA1-04 shipped-binary PTY witness: no stale palette label under the prompt or consent, fixture Cost line wraps whole, Gemini consent breaks at spaces within the viewport; protected manifest outside Touches
// mutant: M4 (GEA1-04) remove the palette-label clearing and the cost/Gemini wrapping in crates/editxr-app/src/editor/image_generation.rs and image_consent.rs
#[test]
fn gea1_04_status_line_and_consent_wrap_within_the_viewport() {
    run_witness("GEA1-04");
}
