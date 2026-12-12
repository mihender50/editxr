//! Shipped-binary PTY witness for `Generate image` per-request consent refusal
//! and disabled-stub non-mutation (`#851`, partial `F-059`, `IGW-01..04`).
#![cfg(unix)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CAPTURE_BYTES: usize = 512 * 1024;
const WITNESS_TIMEOUT: Duration = Duration::from_secs(120);
/// After the witness is killed, how long its output pipes get to reach EOF before the run is reported as stuck.
const READER_GRACE: Duration = Duration::from_secs(5);

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What one witness process left behind. `status` is `None` when the process outlived its timeout and was killed.
/// `pipes_held_open` is true when a reader still had no EOF after the grace period: some process outside the
/// killed child (a detached grandchild) still holds the child's stdout or stderr write end.
struct WitnessRun {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    pipes_held_open: bool,
}

/// A reader thread's capture so far. The thread appends as bytes arrive, so a run that is abandoned with the pipe still open
/// keeps everything it printed, and `done` reports the end (EOF, the size cap, or a read error) when there is one.
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<std::io::Result<()>>,
}

impl Capture {
    /// Waits until `until` for the stream to end. Returns what was read and whether the stream ended.
    fn finish(&self, until: Instant) -> (Vec<u8>, bool) {
        let ended = match self
            .done
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            Ok(result) => {
                result.expect("read bounded witness output");
                true
            }
            Err(_) => false,
        };
        (self.bytes.lock().expect("capture lock").clone(), ended)
    }
}

fn read_bounded<R: Read + Send + 'static>(stream: R) -> Capture {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let (tx, done) = mpsc::channel();
    let sink = Arc::clone(&bytes);
    thread::spawn(move || {
        let mut limited = stream.take((MAX_CAPTURE_BYTES + 1) as u64);
        let mut chunk = [0u8; 8192];
        let result = loop {
            match limited.read(&mut chunk) {
                Ok(0) => break Ok(()),
                Ok(n) => sink
                    .lock()
                    .expect("capture lock")
                    .extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        let _ = tx.send(result);
    });
    Capture { bytes, done }
}

/// Runs `command` with piped output, kills it when `timeout` passes, and returns what it printed. It never waits past
/// `timeout + grace`: the readers are not joined without a deadline, because a process outside the killed child (a detached
/// descendant, an orphan) can hold the pipe write ends for as long as it lives, and a join on them then outlives the timeout.
fn run_witness_process(mut command: Command, timeout: Duration, grace: Duration) -> WitnessRun {
    let mut spawned = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn isolated python3 for shipped-binary Generate consent PTY witness");

    let stdout_pipe = spawned.stdout.take().expect("piped stdout");
    let stderr_pipe = spawned.stderr.take().expect("piped stderr");
    let stdout_reader = read_bounded(stdout_pipe);
    let stderr_reader = read_bounded(stderr_pipe);
    let mut guard = OwnedChild(Some(spawned));

    let deadline = Instant::now() + timeout;
    let status = loop {
        let child = guard.0.as_mut().expect("owned child present");
        match child.try_wait().expect("poll python3 witness child") {
            Some(status) => {
                let _ = guard.0.take();
                break Some(status);
            }
            None if Instant::now() >= deadline => {
                drop(guard);
                break None;
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };

    let until = Instant::now() + grace;
    let (stdout, stdout_ended) = stdout_reader.finish(until);
    let (stderr, stderr_ended) = stderr_reader.finish(until);
    WitnessRun {
        status,
        stdout,
        stderr,
        pipes_held_open: !(stdout_ended && stderr_ended),
    }
}

fn run_python_witness(mode: &str) {
    run_python_witness_in(mode, None);
}

fn run_python_witness_in(mode: &str, tmpdir: Option<&Path>) {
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
    let binary_path = env!("CARGO_BIN_EXE_editxr");

    let mut command = Command::new("python3");
    if let Some(dir) = tmpdir {
        command.env("TMPDIR", dir);
    }
    command
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(WITNESS_SCRIPT)
        .arg(&scripts_dir)
        .arg(binary_path)
        .arg(mode);
    let WitnessRun {
        status,
        stdout,
        stderr,
        pipes_held_open,
    } = run_witness_process(command, WITNESS_TIMEOUT, READER_GRACE);
    let stdout_text = String::from_utf8_lossy(&stdout);
    let stderr_text = String::from_utf8_lossy(&stderr);

    assert!(
        stdout.len() <= MAX_CAPTURE_BYTES && stderr.len() <= MAX_CAPTURE_BYTES,
        "witness output exceeded {MAX_CAPTURE_BYTES}-byte limit for {mode}:\nstdout({}): {stdout_text}\nstderr({}): {stderr_text}",
        stdout.len(),
        stderr.len()
    );

    let exit_status = status.unwrap_or_else(|| {
        let held = if pipes_held_open {
            format!("\n(its output pipes were still open {READER_GRACE:?} after the kill: a detached descendant holds them)")
        } else {
            String::new()
        };
        panic!(
            "shipped-binary Generate consent PTY witness timed out after {WITNESS_TIMEOUT:?} in mode {mode}:{held}\nstdout: {stdout_text}\nstderr: {stderr_text}"
        )
    });

    assert!(
        exit_status.success(),
        "shipped-binary Generate consent PTY witness failed in mode {mode} (status {:?}):\nstdout: {stdout_text}\nstderr: {stderr_text}",
        exit_status.code()
    );
    let expected_marker = format!("IGW_OK mode={mode}");
    assert!(
        stdout_text.contains(&expected_marker),
        "witness exited 0 without completion marker {expected_marker:?}:\nstdout: {stdout_text}\nstderr: {stderr_text}"
    );
    assert!(
        !stdout_text.contains("editxr-igw-canary-secret-9f42c1")
            && !stderr_text.contains("editxr-igw-canary-secret-9f42c1"),
        "witness output leaked EDITXR_IMAGE_API_KEY canary in mode {mode}"
    );
}

const WITNESS_SCRIPT: &str = r#"
import os
import re
import sys
import tempfile
import time
from pathlib import Path


class InstrumentFailure(Exception):
    """Missing binary, PTY helper import, startup, or unmodelled terminal sequence."""


class WitnessFailure(Exception):
    """IGW-01..04 semantic consent, non-mutation, or canary isolation failure."""


if len(sys.argv) != 4:
    raise SystemExit("instrumentation failure: expected <scripts_dir> <binary> <mode>")

SCRIPTS_DIR, BINARY_ARG, MODE = sys.argv[1], sys.argv[2], sys.argv[3]
if not hasattr(os, "openpty"):
    print("instrumentation failure: os.openpty is unavailable", file=sys.stderr)
    raise SystemExit(2)

sys.path.insert(0, SCRIPTS_DIR)
try:
    from check_line_numbers import InstrumentError, Screen
    from deadline_scale import load_scale
    from pty_witness import Run, complete_prefix, key, runnable
except Exception as exc:
    print(f"instrumentation failure: helper import failed: {exc!r}", file=sys.stderr)
    raise SystemExit(2)

PTY_ROWS = 32
PTY_COLS = 100
TIMEOUT = 20.0
EXIT_TIMEOUT = 10.0
DISABLED_SETTLE_BOUND = 6.0
CAPTURE_LIMIT = 2 * 1024 * 1024

CTRL_P = key("ctrl+p")
CTRL_S = key("ctrl+s")
CTRL_Z = key("ctrl+z")
CTRL_Q = key("ctrl+q")
ENTER = key("enter")
ESC = key("esc")
TAB = key("tab")
RIGHT = key("right")
LEFT = key("left")

API_KEY_CANARY = "editxr-igw-canary-secret-9f42c1-do-not-leak"
API_KEY_FRAGMENT = b"9f42c1-do-not-leak"
CONSENT_TITLE = "Send this prompt to an image service?"
STUB_HOST = "stub.invalid"
STUB_MODEL = "disabled-stub"
DISABLED_MSG = "live generation is disabled"
ORIG_BYTES = b"alpha\nbeta\ngamma\n"

POSITION_RE = re.compile(r"Ln (\d+), Col (\d+)")
REVISION_RE = re.compile(r"\| r(\d+)\b")


def private_temp_base() -> str | None:
    explicit = os.environ.get("TMPDIR")
    if explicit and Path(explicit).is_dir() and os.access(explicit, os.W_OK | os.X_OK):
        return explicit
    return None


def ensure_runnable_binary(binary: Path) -> None:
    if not runnable(binary):
        raise InstrumentFailure(f"binary missing or not executable: {binary}")


def isolated_env(home: Path) -> dict[str, str | None]:
    for sub in ("config", "state", "data", "cache", "run", "tmp", "doc"):
        (home / sub).mkdir(mode=0o700, parents=True, exist_ok=True)
    overrides: dict[str, str | None] = {
        name: None for name in os.environ if name.startswith("EDITXR_")
    }
    overrides.update({
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_STATE_HOME": str(home / "state"),
        "XDG_DATA_HOME": str(home / "data"),
        "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_RUNTIME_DIR": str(home / "run"),
        "TMPDIR": str(home / "tmp"),
        "EDITXR_DISABLE_FACTORY": "1",
        "EDITXR_IMAGE_API_KEY": API_KEY_CANARY,
        "NO_COLOR": None,
        "CLICOLOR_FORCE": None,
        "FORCE_COLOR": None,
        "COLORTERM": None,
        "KITTY_WINDOW_ID": None,
        "TMUX": None,
        "STY": None,
    })
    return overrides


def launch_short_doc(
    argv: list[str],
    doc: Path,
    env_overrides: dict[str, str | None],
) -> Run:
    old_cwd = os.getcwd()
    os.chdir(doc.parent)
    try:
        return Run(
            argv + [doc.name],
            rows=PTY_ROWS,
            cols=PTY_COLS,
            env_overrides=env_overrides,
        )
    finally:
        os.chdir(old_cwd)


SYNC_BEGIN = b"\x1b[?2026h"
SYNC_END = b"\x1b[?2026l"


def completed_raw(raw: bytes) -> bytes:
    """`raw` up to the last completed terminal frame.

    The shipped binary paints each frame between CSI ?2026h and CSI ?2026l, and the
    PTY can deliver that paint in pieces. An unfinished synchronized update, and an
    escape or UTF-8 sequence cut by a read, are not yet a screen: the observer keeps
    the preceding completed screen until the rest arrives (#253).
    """
    begin = raw.rfind(SYNC_BEGIN)
    if begin >= 0 and raw.rfind(SYNC_END) < begin:
        raw = raw[:begin]
    return complete_prefix(raw)


def completed_rows(run: Run) -> list[str]:
    """Rows of the last completed frame, replayed once per raw length."""
    cached = getattr(run, "_igw_completed_rows", None)
    if cached is not None and cached[0] == len(run.raw):
        return cached[1]
    raw = completed_raw(bytes(run.raw))
    screen = Screen(run.rows, run.cols).feed(raw)
    if screen.pending:
        screen = Screen(run.rows, run.cols).feed(raw[: len(raw) - len(screen.pending)])
    screen.require_modelled()
    rows = [screen.line(r) for r in range(run.rows)]
    run._igw_completed_rows = (len(run.raw), rows)
    return rows


def screen_text(run: Run) -> str:
    return "\n".join(r.rstrip() for r in completed_rows(run))


def status_info(run: Run) -> tuple[int | None, tuple[int, int] | None, bool, str]:
    for row in completed_rows(run):
        pos = POSITION_RE.search(row)
        rev = REVISION_RE.search(row)
        if pos and rev and "p.md" in row:
            return int(rev.group(1)), (int(pos.group(1)), int(pos.group(2))), (" [+]" in row), row
    return None, None, False, ""


def plain_three_lines(run: Run) -> bool:
    rows = completed_rows(run)
    return [rows[0].rstrip(), rows[1].rstrip(), rows[2].rstrip()] == ["alpha", "beta", "gamma"]


def default_deny_focused(consent_screen: str) -> bool:
    return "[ Deny ]" in consent_screen and "[ Allow ]" not in consent_screen


def require_default_deny_focus(label: str, consent_screen: str) -> None:
    if not default_deny_focused(consent_screen):
        raise WitnessFailure(
            f"{label}: consent dialog did not default focus to [ Deny ]:\n{consent_screen}"
        )


def doc_dir_names(doc: Path) -> list[str]:
    return sorted(entry.name for entry in doc.parent.iterdir())


def assert_no_canary_leak(run: Run, home: Path, label: str) -> None:
    raw_bytes = bytes(run.raw)
    if API_KEY_CANARY.encode("utf-8") in raw_bytes or API_KEY_FRAGMENT in raw_bytes:
        raise WitnessFailure(f"{label}: EDITXR_IMAGE_API_KEY canary leaked to PTY stream")
    if API_KEY_CANARY in screen_text(run) or "9f42c1-do-not-leak" in screen_text(run):
        raise WitnessFailure(f"{label}: EDITXR_IMAGE_API_KEY canary rendered on screen")
    for root, _dirs, files in os.walk(home):
        for fname in files:
            fpath = Path(root) / fname
            try:
                data = fpath.read_bytes()
            except OSError:
                continue
            if API_KEY_CANARY.encode("utf-8") in data or API_KEY_FRAGMENT in data:
                raise WitnessFailure(f"{label}: EDITXR_IMAGE_API_KEY canary written to disk at {fpath}")


def poll_until(run: Run, predicate, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while True:
        run.drain(0.025)
        if len(run.raw) > CAPTURE_LIMIT:
            raise InstrumentFailure("PTY stream exceeded 2 MiB capture bound")
        _ = completed_rows(run)
        if run.reap() is not None:
            return False
        if predicate():
            return True
        if time.monotonic() >= deadline:
            return False


def require_instrument(run: Run, predicate, timeout: float, detail: str) -> None:
    try:
        ok = poll_until(run, predicate, timeout)
    except InstrumentError as exc:
        raise InstrumentFailure(f"{detail}: {exc}") from exc
    if not ok:
        raise InstrumentFailure(
            f"{detail}; status={status_info(run)!r}; screen={screen_text(run)!r}; exit={run.reap()}"
        )


def require_semantic(run: Run, predicate, timeout: float, detail: str) -> None:
    try:
        ok = poll_until(run, predicate, timeout)
    except InstrumentError as exc:
        raise InstrumentFailure(f"{detail}: {exc}") from exc
    if not ok:
        raise WitnessFailure(
            f"{detail}; status={status_info(run)!r}; screen={screen_text(run)!r}; exit={run.reap()}"
        )


def open_generate_and_submit_prompt(
    run: Run, doc: Path, home: Path, prompt: str, label: str, expected_names: list[str] | None = None
) -> dict:
    """Drive Ctrl+P -> Generate image -> Enter -> prompt -> Enter, returning IGW-01 observations."""
    run.send(CTRL_P, settle=0.0)
    require_semantic(
        run,
        lambda: "─" * 20 in screen_text(run),
        TIMEOUT,
        f"{label}: Ctrl+P did not open command palette",
    )

    run.send(b"Generate image", settle=0.0)
    require_semantic(
        run,
        lambda: "Generate image" in screen_text(run),
        TIMEOUT,
        f"{label}: 'Generate image' did not appear in filtered command palette",
    )

    run.send(ENTER, settle=0.0)
    require_semantic(
        run,
        lambda: f"Generate image ({STUB_MODEL})" in screen_text(run)
        and "Enter: preview" in screen_text(run),
        TIMEOUT,
        f"{label}: selecting 'Generate image' did not open prompt modal",
    )

    run.send(prompt.encode("utf-8"), settle=0.0)
    require_semantic(
        run,
        lambda: prompt in screen_text(run),
        TIMEOUT,
        f"{label}: typed prompt {prompt!r} did not render in prompt modal",
    )

    # Submit prompt with Enter and verify Phase::Consent renders BEFORE any worker action (IGW-01 / M2).
    pre_submit_raw_len = len(run.raw)
    run.send(ENTER, settle=0.0)

    early_worker_dispatched = False

    def consent_or_bypass() -> bool:
        nonlocal early_worker_dispatched
        txt = screen_text(run)
        recent_raw = bytes(run.raw[pre_submit_raw_len:])
        if CONSENT_TITLE in txt:
            return True
        if (
            DISABLED_MSG in txt
            or b"Preparing image request" in recent_raw
            or b"Generating image" in recent_raw
            or DISABLED_MSG.encode("utf-8") in recent_raw
        ):
            early_worker_dispatched = True
            return True
        return False

    require_semantic(
        run,
        consent_or_bypass,
        TIMEOUT,
        f"{label}: prompt Enter neither rendered Phase::Consent nor dispatched",
    )
    if early_worker_dispatched and CONSENT_TITLE not in screen_text(run):
        raise WitnessFailure(
            f"{label}: IGW-01 violated — prompt Enter bypassed Phase::Consent dialog and dispatched worker directly: {screen_text(run)!r}"
        )

    txt = screen_text(run)
    for required_term in (CONSENT_TITLE, STUB_HOST, STUB_MODEL, prompt):
        if required_term not in txt:
            raise WitnessFailure(
                f"{label}: IGW-01 consent dialog missing {required_term!r}:\n{txt}"
            )
    if DISABLED_MSG in txt or DISABLED_MSG.encode("utf-8") in bytes(run.raw[pre_submit_raw_len:]):
        raise WitnessFailure(f"{label}: worker ran before consent decision:\n{txt}")
    if doc_dir_names(doc) != (expected_names or [doc.name]):
        raise WitnessFailure(f"{label}: extra files created before consent decision: {doc_dir_names(doc)!r}")
    assert_no_canary_leak(run, home, f"{label}:consent-open")

    return {
        "default_deny_focused": default_deny_focused(txt),
        "consent_screen": txt,
        "pre_decision_raw_len": len(run.raw),
    }


def send_consent_key_until_closed(run: Run, key_bytes: bytes, label: str) -> None:
    """Send a consent decision key after Phase::Consent rendered, retrying if sent during the post-paint flush microsecond."""
    deadline = time.monotonic() + TIMEOUT
    slice_s = min(1.5, 0.35 * load_scale())
    while time.monotonic() < deadline:
        run.send(key_bytes, settle=0.0)
        if poll_until(run, lambda: CONSENT_TITLE not in screen_text(run), slice_s):
            return
    raise WitnessFailure(f"{label}: consent dialog did not close on decision key:\n{screen_text(run)}")


def focus_allow_in_consent(run: Run, label: str) -> None:
    """Move focus from default [ Deny ] to [ Allow ] with Tab, retrying only if the post-paint flush ate an early Tab."""
    deadline = time.monotonic() + TIMEOUT
    slice_s = min(1.5, 0.35 * load_scale())
    while time.monotonic() < deadline:
        if "[ Allow ]" in screen_text(run):
            return
        run.send(TAB, settle=0.0)
        if poll_until(run, lambda: "[ Allow ]" in screen_text(run), slice_s):
            return
    raise WitnessFailure(f"{label}: Tab did not move consent focus to [ Allow ]:\n{screen_text(run)}")


def fifo_roundtrip_barrier(run: Run, want_rev: int, row: int, start_col: int, want_dirty: bool, label: str) -> None:
    """Round-trip Right then Left through the PTY loop so any queued background ticket is polled deterministically."""
    run.send(RIGHT, settle=0.0)
    require_semantic(
        run,
        lambda: status_info(run)[:3] == (want_rev, (row, start_col + 1), want_dirty),
        TIMEOUT,
        f"{label}: FIFO Right barrier did not advance caret to ({row}, {start_col + 1})",
    )
    run.send(LEFT, settle=0.0)
    require_semantic(
        run,
        lambda: status_info(run)[:3] == (want_rev, (row, start_col), want_dirty),
        TIMEOUT,
        f"{label}: FIFO Left barrier did not restore caret to ({row}, {start_col})",
    )


def run_igw_01_refusal(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="igw01-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        # The offline fixture provider: the disabled default stub refuses at the
        # command now (GEA1-01), before any prompt or consent exists to refuse.
        env_overrides, _png, doc = start_fixture_session(home)

        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_01: initial frame/r0/caret (1, 1) never appeared",
            )
            assert_no_canary_leak(run, home, "igw_01:startup")

            # 1. Refusal via default Enter on Deny (no focus change).
            obs_deny = open_generate_and_submit_prompt(
                run, doc, home, "watercolor lighthouse dusk", "igw_01/default-enter"
            )
            send_consent_key_until_closed(run, ENTER, "igw_01/default-enter")
            fifo_roundtrip_barrier(run, 0, 1, 1, False, "igw_01/default-enter")
            run.drain(0.15)

            post_enter_raw = bytes(run.raw[obs_deny["pre_decision_raw_len"]:])
            if (
                DISABLED_MSG in screen_text(run)
                or DISABLED_MSG.encode("utf-8") in post_enter_raw
                or b"Preparing image request" in post_enter_raw
                or b"Generating image" in post_enter_raw
            ):
                raise WitnessFailure(
                    f"igw_01/default-enter: default Enter dispatched image worker instead of denying "
                    f"(default_deny_focused={obs_deny['default_deny_focused']}):\n{screen_text(run)}"
                )
            require_default_deny_focus("igw_01/default-enter", obs_deny["consent_screen"])
            if doc.read_bytes() != ORIG_BYTES or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(
                    f"igw_01/default-enter: document or directory mutated: names={doc_dir_names(doc)!r}"
                )
            assert_no_canary_leak(run, home, "igw_01/default-enter:after")

            # 2. Refusal via explicit Esc (both from default Deny and after Tab moves focus to Allow).
            obs_esc1 = open_generate_and_submit_prompt(
                run, doc, home, "ink harbor twilight", "igw_01/esc-default"
            )
            require_default_deny_focus("igw_01/esc-default", obs_esc1["consent_screen"])
            send_consent_key_until_closed(run, ESC, "igw_01/esc-default")
            fifo_roundtrip_barrier(run, 0, 1, 1, False, "igw_01/esc-default")

            obs_esc2 = open_generate_and_submit_prompt(
                run, doc, home, "charcoal canyon mist", "igw_01/esc-from-allow"
            )
            focus_allow_in_consent(run, "igw_01/esc-from-allow")
            send_consent_key_until_closed(run, ESC, "igw_01/esc-from-allow")
            fifo_roundtrip_barrier(run, 0, 1, 1, False, "igw_01/esc-from-allow")
            run.drain(0.15)

            post_esc_raw = bytes(run.raw[obs_esc1["pre_decision_raw_len"]:])
            if (
                DISABLED_MSG in screen_text(run)
                or DISABLED_MSG.encode("utf-8") in post_esc_raw
                or b"Preparing image request" in post_esc_raw
                or b"Generating image" in post_esc_raw
            ):
                raise WitnessFailure(f"igw_01/esc: Esc refusal unexpectedly dispatched worker:\n{screen_text(run)}")
            if doc.read_bytes() != ORIG_BYTES or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(f"igw_01/esc: disk mutated: {doc_dir_names(doc)!r}")
            assert_no_canary_leak(run, home, "igw_01/esc:after")

            # 3. Subsequent typing + Ctrl+S + Ctrl+Z + Ctrl+S saves byte-exact expected source.
            run.send(b"!", settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (1, (1, 2), True)
                and completed_rows(run)[0].rstrip() == "!alpha",
                TIMEOUT,
                "igw_01/edit: typing '!' after refusal did not advance to r1 dirty",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (1, (1, 2), False),
                TIMEOUT,
                "igw_01/save1: Ctrl+S did not clear dirty state at r1",
            )
            if doc.read_bytes() != b"!alpha\nbeta\ngamma\n" or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(
                    f"igw_01/save1: unexpected saved bytes {doc.read_bytes()!r} or files {doc_dir_names(doc)!r}"
                )

            run.send(CTRL_Z, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (2, (1, 1), True) and plain_three_lines(run),
                TIMEOUT,
                "igw_01/undo: Ctrl+Z did not restore original three lines at r2 dirty",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (2, (1, 1), False),
                TIMEOUT,
                "igw_01/save2: Ctrl+S after Undo did not clear dirty state at r2",
            )
            if doc.read_bytes() != ORIG_BYTES or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(
                    f"igw_01/save2: saved bytes {doc.read_bytes()!r} != {ORIG_BYTES!r} or files {doc_dir_names(doc)!r}"
                )
            assert_no_canary_leak(run, home, "igw_01/final")

            run.send(CTRL_Q, settle=0.0)
            exit_code = run.wait_exit(TIMEOUT)
            if exit_code != 0:
                raise WitnessFailure(f"igw_01: Ctrl+Q exited with {exit_code!r}")
            if doc.read_bytes() != ORIG_BYTES or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure("igw_01: quit altered document or created sidecar files")
            assert_no_canary_leak(run, home, "igw_01/post-exit")


def run_igw_02_disabled_reported_at_once(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="igw02-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides = isolated_env(home)
        doc = home / "doc" / "p.md"
        doc.write_bytes(ORIG_BYTES)

        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_02: initial frame/r0/caret (1, 1) never appeared",
            )

            # Seed one saved edit in undo history ('+' at (1,1) -> r1 clean) so we can prove
            # explicit Allow on the disabled stub preserves exact document bytes AND undo state.
            run.send(b"+", settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (1, (1, 2), True)
                and completed_rows(run)[0].rstrip() == "+alpha",
                TIMEOUT,
                "igw_02/seed: '+' edit did not reach r1 dirty",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (1, (1, 2), False),
                TIMEOUT,
                "igw_02/seed-save: Ctrl+S did not settle at r1 clean",
            )
            seeded_bytes = b"+alpha\nbeta\ngamma\n"
            if doc.read_bytes() != seeded_bytes:
                raise WitnessFailure(f"igw_02/seed-save: unexpected bytes {doc.read_bytes()!r}")

            # GEA1-01: Generate image on the shipping stub says "disabled" at once; no prompt, no consent.
            run.send(CTRL_P, settle=0.0)
            require_semantic(
                run,
                lambda: "─" * 20 in screen_text(run),
                TIMEOUT,
                "igw_02/palette: Ctrl+P did not open command palette",
            )
            run.send(b"Generate image", settle=0.0)
            require_semantic(
                run,
                lambda: "Generate image" in screen_text(run),
                TIMEOUT,
                "igw_02/palette: 'Generate image' did not appear in filtered command palette",
            )
            run.send(ENTER, settle=0.0)
            surfaced = poll_until(
                run,
                lambda: DISABLED_MSG in status_info(run)[3],
                DISABLED_SETTLE_BOUND,
            )
            if not surfaced:
                raise WitnessFailure(
                    f"igw_02/disabled: Generate image on the shipping stub did not surface {DISABLED_MSG!r} "
                    f"on the status row at once; status={status_info(run)!r}; screen={screen_text(run)!r}"
                )
            if CONSENT_TITLE in screen_text(run) or f"Generate image ({STUB_MODEL})" in screen_text(run):
                raise WitnessFailure(
                    f"igw_02/disabled: a prompt or consent opened for disabled generation: {screen_text(run)!r}"
                )

            # Verify zero files created beside p.md, zero document/revision/dirty mutation, and zero canary leak.
            if status_info(run)[:3] != (1, (1, 2), False):
                raise WitnessFailure(
                    f"igw_02/disabled: disabled stub mutated status/revision/dirty: {status_info(run)!r}"
                )
            if completed_rows(run)[0].rstrip() != "+alpha" or [r.rstrip() for r in completed_rows(run)[1:3]] != ["beta", "gamma"]:
                raise WitnessFailure(f"igw_02/disabled: disabled stub mutated rendered buffer: {completed_rows(run)[:5]!r}")
            if doc.read_bytes() != seeded_bytes or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(
                    f"igw_02/disabled: disabled stub mutated disk bytes {doc.read_bytes()!r} or files {doc_dir_names(doc)!r}"
                )
            assert_no_canary_leak(run, home, "igw_02/allow:after")

            # Prove pre-existing undo state is preserved intact (single Ctrl+Z undoes '+' back to ORIG_BYTES at r2).
            run.send(CTRL_Z, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (2, (1, 1), True) and plain_three_lines(run),
                TIMEOUT,
                "igw_02/undo: single Ctrl+Z after disabled stub did not restore original lines at r2 dirty",
            )

            # Prove subsequent editing and Ctrl+S save remain responsive.
            run.send(b"~", settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (3, (1, 2), True)
                and completed_rows(run)[0].rstrip() == "~alpha",
                TIMEOUT,
                "igw_02/post-edit: typing '~' after disabled stub did not reach r3 dirty",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[:3] == (3, (1, 2), False),
                TIMEOUT,
                "igw_02/post-save: Ctrl+S after disabled stub did not settle at r3 clean",
            )
            if doc.read_bytes() != b"~alpha\nbeta\ngamma\n" or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure(
                    f"igw_02/post-save: unexpected bytes {doc.read_bytes()!r} or files {doc_dir_names(doc)!r}"
                )
            assert_no_canary_leak(run, home, "igw_02/final")

            run.send(CTRL_Q, settle=0.0)
            exit_code = run.wait_exit(TIMEOUT)
            if exit_code != 0:
                raise WitnessFailure(f"igw_02: Ctrl+Q exited with {exit_code!r}")
            if doc.read_bytes() != b"~alpha\nbeta\ngamma\n" or doc_dir_names(doc) != ["p.md"]:
                raise WitnessFailure("igw_02: quit altered saved bytes or created sidecar files")
            assert_no_canary_leak(run, home, "igw_02/post-exit")


def make_fixture_png() -> bytes:
    import struct
    import zlib

    width = height = 8
    raw = b"".join(b"\x00" + bytes([200, 60, 40, 255]) * width for _ in range(height))

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


FIXTURE_MODEL = "offline-fixture"
FIXTURE_TERMS = "Offline fixture; no network, no key, no charge."
REFERENCE_RE = re.compile(rb"!\[Generated image\]\(([^)\n]+)\)")


def start_fixture_session(home: Path) -> tuple[dict, bytes, Path]:
    """Isolated env with EDITXR_IMAGE_FIXTURE naming a valid PNG, plus a three-line document."""
    global STUB_MODEL
    STUB_MODEL = FIXTURE_MODEL
    env_overrides = isolated_env(home)
    fixture = home / "fixture.png"
    png = make_fixture_png()
    fixture.write_bytes(png)
    env_overrides["EDITXR_IMAGE_FIXTURE"] = str(fixture)
    doc = home / "doc" / "p.md"
    doc.write_bytes(ORIG_BYTES)
    return env_overrides, png, doc


def generate_and_insert_one(
    run: Run, doc: Path, home: Path, png: bytes, prompt: str, label: str, prior: tuple[Path, ...] = ()
) -> Path:
    """Consent Allow for `prompt`, then wait for the inserted reference at revision 1 + len(prior);
    returns the newly written asset (the only file beside the document that is not in `prior`)."""
    revision = 1 + len(prior)
    prior_names = sorted(["p.md", *[a.name for a in prior]])
    obs = open_generate_and_submit_prompt(run, doc, home, prompt, label, prior_names if prior else None)
    require_default_deny_focus(label, obs["consent_screen"])
    if "no network" not in obs["consent_screen"] or "disabled" in obs["consent_screen"].lower():
        raise WitnessFailure(f"{label}: consent did not show the offline fixture terms:\n{obs['consent_screen']}")
    focus_allow_in_consent(run, label)
    run.send(ENTER, settle=0.0)
    require_semantic(
        run,
        lambda: CONSENT_TITLE not in screen_text(run) and status_info(run)[0] == revision,
        TIMEOUT,
        f"{label}/insert: Allow did not insert a generated image reference at r{revision}",
    )
    require_semantic(
        run,
        lambda: "Generated image reference inserted" in screen_text(run),
        TIMEOUT,
        f"{label}/insert: the inserted-reference notice never rendered",
    )
    run.drain(0.2)
    assets = [n for n in doc_dir_names(doc) if n != "p.md" and n not in {a.name for a in prior}]
    if len(assets) != 1 or not assets[0].endswith(".png"):
        raise WitnessFailure(f"{label}/insert: expected exactly one new generated .png beside the document, got {doc_dir_names(doc)!r}")
    for earlier in prior:
        if earlier.read_bytes() != png:
            raise WitnessFailure(f"{label}/insert: earlier asset {earlier.name!r} was overwritten")
    asset = doc.parent / assets[0]
    if asset.read_bytes() != png:
        raise WitnessFailure(f"{label}/insert: generated asset bytes differ from the fixture image")
    if status_info(run)[2] is not True:
        raise WitnessFailure(f"{label}/insert: document not dirty after insertion: {status_info(run)!r}")
    assert_no_canary_leak(run, home, f"{label}/insert")
    return asset


def run_igw_05_fixture_generation_inserts_and_undoes(binary: Path) -> None:
    """F-059 reach: the shipped binary, offline fixture provider, consent Allow -> one generated image file
    beside the document, one inserted reference (one undo step), asset kept after undo, no key touched."""
    with tempfile.TemporaryDirectory(prefix="igw05-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides, png, doc = start_fixture_session(home)
        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_05: initial frame/r0/caret (1, 1) never appeared",
            )
            asset = generate_and_insert_one(run, doc, home, png, "cedar ridge sunrise", "igw_05/allow")

            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 1 and status_info(run)[2] is False,
                TIMEOUT,
                "igw_05/save: Ctrl+S did not clear dirty state",
            )
            saved = doc.read_bytes()
            match = REFERENCE_RE.search(saved)
            if not match or not saved.endswith(ORIG_BYTES) or saved.count(b"![") != 1:
                raise WitnessFailure(f"igw_05/save: saved document lacks exactly one generated reference before the original text: {saved!r}")
            if match.group(1).decode("utf-8").removeprefix("./") != asset.name:
                raise WitnessFailure(f"igw_05/save: reference {match.group(1)!r} does not name the written asset {asset.name!r}")

            run.send(CTRL_Z, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 2 and plain_three_lines(run),
                TIMEOUT,
                "igw_05/undo: one Ctrl+Z did not remove the inserted reference",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 2 and status_info(run)[2] is False,
                TIMEOUT,
                "igw_05/undo-save: Ctrl+S after undo did not settle clean",
            )
            if doc.read_bytes() != ORIG_BYTES:
                raise WitnessFailure(f"igw_05/undo-save: undo did not restore the original bytes: {doc.read_bytes()!r}")
            if asset.read_bytes() != png or doc_dir_names(doc) != sorted(["p.md", asset.name]):
                raise WitnessFailure("igw_05/undo-save: Undo must keep the written asset and create nothing else")
            assert_no_canary_leak(run, home, "igw_05/final")

            run.send(CTRL_Q, settle=0.0)
            exit_code = run.wait_exit(TIMEOUT)
            if exit_code != 0:
                raise WitnessFailure(f"igw_05: Ctrl+Q exited with {exit_code!r}")
            assert_no_canary_leak(run, home, "igw_05/post-exit")


def run_igw_08_generated_reference_renders(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="igw08-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides, png, doc = start_fixture_session(home)
        original = b"\n" + ORIG_BYTES
        doc.write_bytes(original)
        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: completed_rows(run)[:4] == ["", "alpha", "beta", "gamma"]
                and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_08: blank insertion line and initial document never appeared",
            )
            asset = generate_and_insert_one(run, doc, home, png, "cedar ridge sunrise", "igw_08")
            border = "+" + "-" * 38 + "+"
            caption = f"{asset.name} - 8x8 px"
            require_semantic(
                run,
                lambda: completed_rows(run)[0] == border
                and "Generated image" in completed_rows(run)[1]
                and caption in completed_rows(run)[2]
                and completed_rows(run)[3] == border,
                TIMEOUT,
                "igw_08: generated reference did not render as a bordered image placeholder",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(run, lambda: status_info(run)[0] == 1 and not status_info(run)[2],
                             TIMEOUT, "igw_08: save did not complete")
            match = REFERENCE_RE.search(doc.read_bytes())
            if not match or match.group(1).decode("utf-8").removeprefix("./") != asset.name:
                raise WitnessFailure("igw_08: saved reference does not name the rendered asset")
            run.send(CTRL_Z, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 2 and completed_rows(run)[:4] == ["", "alpha", "beta", "gamma"],
                TIMEOUT,
                "igw_08: Undo did not restore the blank insertion line",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(run, lambda: status_info(run)[0] == 2 and not status_info(run)[2],
                             TIMEOUT, "igw_08: save after Undo did not complete")
            if doc.read_bytes() != original or asset.read_bytes() != png:
                raise WitnessFailure("igw_08: Undo failed to restore the document or preserve the asset")
            run.send(CTRL_Q, settle=0.0)
            if run.wait_exit(TIMEOUT) != 0:
                raise WitnessFailure("igw_08: editor did not exit cleanly")


def run_igw_09_consent_theme(binary: Path) -> None:
    from check_view_toggle import StyledScreen

    for no_color in (False, True):
        with tempfile.TemporaryDirectory(prefix="igw09-", dir=private_temp_base()) as tmp_str:
            home = Path(tmp_str).resolve()
            env_overrides, _, doc = start_fixture_session(home)
            env_overrides["TERM"] = "xterm-256color"
            env_overrides["NO_COLOR"] = "1" if no_color else None
            with launch_short_doc([str(binary)], doc, env_overrides) as run:
                require_instrument(run, lambda: plain_three_lines(run), TIMEOUT,
                                   "igw_09: initial document never appeared")
                obs = open_generate_and_submit_prompt(run, doc, home, "cedar ridge sunrise", "igw_09")
                require_default_deny_focus("igw_09", obs["consent_screen"])
                screen = StyledScreen(run.rows, run.cols).feed(completed_raw(bytes(run.raw)))
                screen.require_modelled()
                for text in (CONSENT_TITLE, "Service: stub.invalid", "[ Deny ]"):
                    locations = [(row, screen.line(row).find(text)) for row in range(run.rows)
                                 if text in screen.line(row)]
                    if len(locations) != 1:
                        raise WitnessFailure(f"igw_09: missing unique consent text {text!r}")
                    row, col = locations[0]
                    expected = None if no_color else 188
                    if screen.fg_grid[row][col] != expected:
                        raise WitnessFailure(
                            f"igw_09: {text!r} foreground {screen.fg_grid[row][col]!r}, expected {expected!r}"
                        )
                send_consent_key_until_closed(run, ESC, "igw_09")
                run.send(CTRL_Q, settle=0.0)
                if run.wait_exit(TIMEOUT) != 0:
                    raise WitnessFailure("igw_09: editor did not exit cleanly")


def run_igw_10_reference_splits_line(binary: Path) -> None:
    for column in (0, 2):
        with tempfile.TemporaryDirectory(prefix="igw10-", dir=private_temp_base()) as tmp:
            home = Path(tmp).resolve()
            env, png, doc = start_fixture_session(home)
            with launch_short_doc([str(binary)], doc, env) as run:
                require_instrument(run, lambda: plain_three_lines(run), TIMEOUT, "igw_10: no initial document")
                for _ in range(column):
                    run.send(RIGHT, settle=0.0)
                require_semantic(run, lambda: status_info(run)[1] == (1, column + 1), TIMEOUT,
                                 "igw_10: caret did not reach insertion position")
                asset = generate_and_insert_one(run, doc, home, png, "cedar ridge sunrise", "igw_10")
                require_semantic(
                    run, lambda: any(f"{asset.name} - 8x8 px" in row for row in completed_rows(run))
                    and "+" + "-" * 38 + "+" in completed_rows(run),
                    TIMEOUT, "igw_10: generated image block did not render",
                )
                run.send(CTRL_S, settle=0.0)
                require_semantic(run, lambda: status_info(run)[0] == 1 and not status_info(run)[2],
                                 TIMEOUT, "igw_10: save did not complete")
                saved = doc.read_bytes()
                match = REFERENCE_RE.search(saved)
                if not match:
                    raise WitnessFailure(f"igw_10: no generated reference: {saved!r}")
                ref = match.group(0)
                prefix = b"al\n" if column else b""
                suffix = b"pha\nbeta\ngamma\n" if column else ORIG_BYTES
                if saved != prefix + ref + b"\n" + suffix:
                    raise WitnessFailure(f"igw_10: reference did not split line at {column}: {saved!r}")
                run.send(CTRL_Z, settle=0.0)
                require_semantic(run, lambda: status_info(run)[0] == 2 and plain_three_lines(run),
                                 TIMEOUT, "igw_10: one Undo did not restore original document")
                run.send(CTRL_S, settle=0.0)
                require_semantic(run, lambda: status_info(run)[0] == 2 and not status_info(run)[2],
                                 TIMEOUT, "igw_10: save after Undo did not complete")
                if doc.read_bytes() != ORIG_BYTES or asset.read_bytes() != png:
                    raise WitnessFailure("igw_10: Undo changed source or asset")
                run.send(CTRL_Q, settle=0.0)
                if run.wait_exit(TIMEOUT) != 0:
                    raise WitnessFailure("igw_10: editor did not exit cleanly")


def run_igw_11_key_prompt_theme(binary: Path) -> None:
    from check_view_toggle import StyledScreen

    for no_color in (False, True):
        with tempfile.TemporaryDirectory(prefix="igw11-", dir=private_temp_base()) as tmp:
            home = Path(tmp).resolve()
            env = isolated_env(home)
            env["TERM"] = "xterm-256color"
            env["NO_COLOR"] = "" if no_color else None
            with Run([str(binary), "image-key", "set"], rows=PTY_ROWS, cols=PTY_COLS,
                     env_overrides=env) as run:
                if not run.wait_for("Image API key"):
                    raise InstrumentFailure("igw_11: key prompt never appeared")
                screen = StyledScreen(PTY_ROWS, PTY_COLS).feed(bytes(run.raw))
                screen.require_modelled()
                if "Image API key (input is hidden):" not in screen.line(0):
                    raise WitnessFailure("igw_11: key prompt text is missing")
                expected = None if no_color else 188
                if screen.fg_grid[0][0] != expected:
                    raise WitnessFailure(f"igw_11: prompt foreground {screen.fg_grid[0][0]!r}, expected {expected!r}")
                run.send(ENTER, settle=0.0)
                if run.wait_exit(TIMEOUT) != 1:
                    raise WitnessFailure("igw_11: empty key was not refused")


def run_igw_06_changed_request_declined_after_a_generation(binary: Path) -> None:
    """F-059 state edge: after one generated insertion, a second Generate with a changed prompt asks for fresh
    consent showing the new prompt; declining it changes nothing (document, revision, files, first asset)."""
    with tempfile.TemporaryDirectory(prefix="igw06-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides, png, doc = start_fixture_session(home)
        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_06: initial frame/r0/caret (1, 1) never appeared",
            )
            asset = generate_and_insert_one(run, doc, home, png, "a blue tile", "igw_06/first")
            before_rows = completed_rows(run)[:6]
            before_status = status_info(run)[:3]
            obs = open_generate_and_submit_prompt(
                run, doc, home, "a red tile", "igw_06/second", sorted(["p.md", asset.name])
            )
            require_default_deny_focus("igw_06/second", obs["consent_screen"])
            if "a red tile" not in obs["consent_screen"] or "a blue tile" in obs["consent_screen"]:
                raise WitnessFailure(f"igw_06/second: consent did not show the changed prompt only:\n{obs['consent_screen']}")
            send_consent_key_until_closed(run, ESC, "igw_06/second")
            run.drain(0.3)
            if status_info(run)[:3] != before_status or [r.rstrip() for r in completed_rows(run)[:6]] != [r.rstrip() for r in before_rows]:
                raise WitnessFailure(f"igw_06/decline: declining changed the document: {status_info(run)!r}")
            if doc_dir_names(doc) != sorted(["p.md", asset.name]) or asset.read_bytes() != png:
                raise WitnessFailure(f"igw_06/decline: files changed: {doc_dir_names(doc)!r}")
            assert_no_canary_leak(run, home, "igw_06/final")
            run.send(CTRL_Q, settle=0.0)
            require_semantic(
                run,
                lambda: "UNSAVED CHANGES" in screen_text(run),
                TIMEOUT,
                "igw_06/quit: Ctrl+Q on dirty buffer did not open unsaved-changes prompt",
            )
            run.send(b"d", settle=0.0)
            require_semantic(
                run,
                lambda: "DISCARD UNSAVED CHANGES?" in screen_text(run),
                TIMEOUT,
                "igw_06/quit: 'd' did not open discard confirmation prompt",
            )
            run.send(b"y", settle=0.0)
            exit_code = run.wait_exit(EXIT_TIMEOUT)
            if exit_code != 0:
                raise WitnessFailure(f"igw_06: dirty discard quit exited with {exit_code!r}")


def run_igw_07_second_generation_same_prompt_never_overwrites(binary: Path) -> None:
    """F-059 target safety: accepting the same request twice writes two distinct assets (noclobber, the
    second name is suffixed), inserts two references naming them, and one Undo removes only the newest."""
    with tempfile.TemporaryDirectory(prefix="igw07-", dir=private_temp_base()) as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides, png, doc = start_fixture_session(home)
        with launch_short_doc([str(binary)], doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                "igw_07: initial frame/r0/caret (1, 1) never appeared",
            )
            first = generate_and_insert_one(run, doc, home, png, "same tile", "igw_07/first")
            second = generate_and_insert_one(run, doc, home, png, "same tile", "igw_07/second", (first,))
            if second.name == first.name or not second.name.endswith("-2.png"):
                raise WitnessFailure(f"igw_07/second: expected a suffixed new name, got {second.name!r} after {first.name!r}")
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 2 and status_info(run)[2] is False,
                TIMEOUT,
                "igw_07/save: Ctrl+S did not clear dirty state",
            )
            saved = doc.read_bytes()
            names = [m.decode("utf-8").removeprefix("./") for m in REFERENCE_RE.findall(saved)]
            if sorted(names) != sorted([first.name, second.name]) or saved.count(b"![") != 2 or not saved.endswith(ORIG_BYTES):
                raise WitnessFailure(f"igw_07/save: saved document does not hold one reference per asset: {saved!r}")
            run.send(CTRL_Z, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 3,
                TIMEOUT,
                "igw_07/undo: one Ctrl+Z did not remove one reference",
            )
            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 3 and status_info(run)[2] is False,
                TIMEOUT,
                "igw_07/undo-save: Ctrl+S after undo did not settle clean",
            )
            left = doc.read_bytes()
            left_names = [m.decode("utf-8").removeprefix("./") for m in REFERENCE_RE.findall(left)]
            if left_names != [first.name] or left.count(b"![") != 1:
                raise WitnessFailure(f"igw_07/undo-save: undo must remove only the newest reference: {left!r}")
            if first.read_bytes() != png or second.read_bytes() != png or doc_dir_names(doc) != sorted(["p.md", first.name, second.name]):
                raise WitnessFailure("igw_07/undo-save: Undo must keep both assets and create nothing else")
            assert_no_canary_leak(run, home, "igw_07/final")
            run.send(CTRL_Q, settle=0.0)
            if run.wait_exit(TIMEOUT) != 0:
                raise WitnessFailure("igw_07: Ctrl+Q did not exit cleanly")


def verify_harness_controls() -> None:
    try:
        ensure_runnable_binary(Path("/nonexistent/editxr-igw-missing-bin"))
    except InstrumentFailure:
        pass
    else:
        raise WitnessFailure("missing-binary instrumentation control unexpectedly passed")

    with tempfile.TemporaryDirectory(prefix="igw-canary-ctl-", dir=private_temp_base()) as ctl_tmp:
        home = Path(ctl_tmp).resolve()
        env_overrides = isolated_env(home)
        leaked = home / "doc" / "leaked.txt"
        leaked.write_text(API_KEY_CANARY, encoding="utf-8")
        with Run([sys.executable, "-I", "-c", "import sys; sys.exit(0)"], rows=PTY_ROWS, cols=PTY_COLS, env_overrides=env_overrides) as dummy:
            try:
                assert_no_canary_leak(dummy, home, "canary-disk-control")
            except WitnessFailure:
                pass
            else:
                raise WitnessFailure("canary-disk-control unexpectedly ignored leaked canary on disk")


OBSERVER_STUB = r"""
import os, sys, time, tty
tty.setraw(0)
MODE = sys.argv[1]
BEGIN = b"\x1b[?2026h"
END = b"\x1b[?2026l"
TITLE = "Send this prompt to an image service?"
PROMPT = "cedar ridge sunrise"
CTRL_P = b"\x10"
DOC_ROWS = [(1, "alpha"), (2, "beta"), (3, "gamma")]
MODAL_ROWS = [(5, "Generate image (disabled-stub)"), (30, "Enter: preview")]


def cup(row, text):
    return ("\x1b[%d;1H%s" % (row, text)).encode("utf-8")


def paint(rows, end=True):
    body = BEGIN + b"\x1b[2J" + b"".join(cup(r, t) for r, t in rows)
    os.write(1, body + (END if end else b""))


def wait_go():
    while True:
        data = os.read(0, 64)
        if not data:
            sys.exit(0)
        if data == b"g":
            return


def consent(prompt, focus, delay):
    top = [(5, TITLE), (7, "Service: stub.invalid"), (8, "Model: disabled-stub"), (10, "Prompt: " + prompt)]
    buttons = "[ Deny ]   Allow  " if focus == "deny" else "  Deny    [ Allow ]"
    if delay:
        paint(top, end=False)
        time.sleep(delay)
        os.write(1, cup(30, buttons) + END)
    else:
        paint(top + [(30, buttons)])


def keyed(focus, delay):
    state = 0
    typed = ""
    paint(DOC_ROWS)
    while True:
        data = os.read(0, 4096)
        if not data:
            return
        if state == 0 and data == CTRL_P:
            state = 1
            paint(DOC_ROWS + [(10, "─" * 30)])
        elif state == 1 and data != b"\r":
            typed += data.decode("utf-8")
            paint(DOC_ROWS + [(10, "─" * 30), (11, "> " + typed)])
        elif state == 1:
            state, typed = 2, ""
            paint(MODAL_ROWS)
        elif state == 2 and data != b"\r":
            typed += data.decode("utf-8")
            paint(MODAL_ROWS + [(7, typed)])
        elif state == 2:
            state = 3
            consent(typed, focus, delay)


if MODE == "keyed-allow":
    keyed("allow", 0.0)
elif MODE == "keyed-deny-split":
    keyed("deny", 0.5)
else:
    paint(MODAL_ROWS + [(7, PROMPT)])
    if MODE == "split":
        paint([(5, TITLE), (7, "Service: stub.invalid"), (8, "Model: disabled-stub"), (10, "Prompt: " + PROMPT)], end=False)
        wait_go()
        os.write(1, cup(30, "[ Deny ]   Allow  ") + b"\x1b[31;1H" + "─".encode("utf-8")[:2])
        wait_go()
        os.write(1, "─".encode("utf-8")[2:] + END)
        while os.read(0, 64):
            pass
    elif MODE == "incomplete":
        paint([(5, TITLE), (7, "Service: stub.invalid"), (10, "Prompt: " + PROMPT)], end=False)
        while os.read(0, 64):
            pass
    elif MODE == "tail":
        os.write(1, b"\x1b[10;1H" + "─".encode("utf-8")[:2])
        wait_go()
        os.write(1, "─".encode("utf-8")[2:] + b"\x1b[?20")
        wait_go()
        os.write(1, b"26h\x1b[2J" + cup(5, TITLE) + cup(30, "[ Deny ]   Allow  ") + END)
        while os.read(0, 64):
            pass
"""


def launch_stub(mode: str, home: Path) -> Run:
    return Run(
        [sys.executable, "-I", "-c", OBSERVER_STUB, mode],
        rows=PTY_ROWS,
        cols=PTY_COLS,
        env_overrides=isolated_env(home),
    )


def raw_wait(run: Run, predicate, detail: str) -> None:
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        run.drain(0.025)
        if predicate(bytes(run.raw)):
            return
    raise InstrumentFailure(f"observer control: {detail}; raw tail={bytes(run.raw[-200:])!r}")


def control_screen_text(run: Run, label: str) -> str:
    try:
        return screen_text(run)
    except InstrumentError as exc:
        raise WitnessFailure(f"{label}: observer rejected a split but well-formed stream: {exc}") from exc


def require_prompt_screen_retained(run: Run, label: str) -> None:
    txt = control_screen_text(run, label)
    if CONSENT_TITLE in txt or "Enter: preview" not in txt or "cedar ridge sunrise" not in txt:
        raise WitnessFailure(f"{label}: incomplete consent frame replaced the completed prompt screen:\n{txt}")


def control_title_before_buttons() -> None:
    label = "control/title-before-buttons"
    with tempfile.TemporaryDirectory(prefix="igw-ctl-split-", dir=private_temp_base()) as tmp:
        with launch_stub("split", Path(tmp).resolve()) as run:
            raw_wait(run, lambda raw: CONSENT_TITLE.encode() in raw, "partial consent title never arrived")
            require_prompt_screen_retained(run, f"{label}/after-title")
            run.send(b"g", settle=0.0)
            raw_wait(run, lambda raw: raw.endswith(b"\xe2\x94"), "buttons and split UTF-8 tail never arrived")
            require_prompt_screen_retained(run, f"{label}/inside-utf8")
            run.send(b"g", settle=0.0)
            require_semantic(
                run,
                lambda: "[ Deny ]" in screen_text(run),
                TIMEOUT,
                f"{label}: completed frame never showed default Deny",
            )
            txt = screen_text(run)
            if CONSENT_TITLE not in txt or "Enter: preview" in txt or "─" not in txt:
                raise WitnessFailure(f"{label}: completed consent frame not observed whole:\n{txt}")
            require_default_deny_focus(label, txt)


def control_incomplete_only_stream_fails() -> None:
    label = "control/incomplete-only"
    with tempfile.TemporaryDirectory(prefix="igw-ctl-incomplete-", dir=private_temp_base()) as tmp:
        with launch_stub("incomplete", Path(tmp).resolve()) as run:
            raw_wait(run, lambda raw: CONSENT_TITLE.encode() in raw, "partial consent title never arrived")
            try:
                require_semantic(
                    run,
                    lambda: CONSENT_TITLE in screen_text(run),
                    1.0,
                    f"{label}: consent title expected",
                )
            except WitnessFailure:
                pass
            else:
                raise WitnessFailure(f"{label}: incomplete-only stream satisfied the consent wait")
            require_prompt_screen_retained(run, label)


def control_partial_escape_tail() -> None:
    label = "control/partial-escape-tail"
    with tempfile.TemporaryDirectory(prefix="igw-ctl-tail-", dir=private_temp_base()) as tmp:
        with launch_stub("tail", Path(tmp).resolve()) as run:
            raw_wait(run, lambda raw: raw.endswith(b"\xe2\x94"), "cut UTF-8 sequence never arrived")
            require_prompt_screen_retained(run, f"{label}/utf8")
            run.send(b"g", settle=0.0)
            raw_wait(run, lambda raw: raw.endswith(b"\x1b[?20"), "partial sync marker never arrived")
            require_prompt_screen_retained(run, f"{label}/escape")
            run.send(b"g", settle=0.0)
            require_semantic(
                run,
                lambda: CONSENT_TITLE in screen_text(run),
                TIMEOUT,
                f"{label}: completed frame after split marker never observed",
            )


def control_completed_wrong_focus_rejected() -> None:
    label = "control/wrong-focus"
    with tempfile.TemporaryDirectory(prefix="igw-ctl-focus-", dir=private_temp_base()) as tmp:
        home = Path(tmp).resolve()
        (home / "doc").mkdir(mode=0o700)
        doc = home / "doc" / "p.md"
        doc.write_bytes(ORIG_BYTES)
        with launch_stub("keyed-allow", home) as run:
            raw_wait(run, lambda raw: b"gamma" in raw, "stub document frame never arrived")
            obs = open_generate_and_submit_prompt(run, doc, home, "cedar ridge sunrise", label)
        if obs["default_deny_focused"] or "[ Allow ]" not in obs["consent_screen"]:
            raise WitnessFailure(f"{label}: completed Allow-focused frame accepted as default Deny:\n{obs['consent_screen']}")
        try:
            require_default_deny_focus(label, obs["consent_screen"])
        except WitnessFailure:
            pass
        else:
            raise WitnessFailure(f"{label}: wrong completed focus was not rejected")


def control_split_consent_through_real_open() -> None:
    label = "control/split-consent-open"
    with tempfile.TemporaryDirectory(prefix="igw-ctl-open-", dir=private_temp_base()) as tmp:
        home = Path(tmp).resolve()
        (home / "doc").mkdir(mode=0o700)
        doc = home / "doc" / "p.md"
        doc.write_bytes(ORIG_BYTES)
        with launch_stub("keyed-deny-split", home) as run:
            raw_wait(run, lambda raw: b"gamma" in raw, "stub document frame never arrived")
            obs = open_generate_and_submit_prompt(run, doc, home, "cedar ridge sunrise", label)
        require_default_deny_focus(label, obs["consent_screen"])


def run_observer_controls() -> None:
    control_title_before_buttons()
    control_incomplete_only_stream_fails()
    control_partial_escape_tail()
    control_completed_wrong_focus_rejected()
    control_split_consent_through_real_open()


def main() -> int:
    binary = Path(BINARY_ARG).resolve()
    ensure_runnable_binary(binary)
    if MODE == "igw_01":
        run_igw_01_refusal(binary)
        verify_harness_controls()
    elif MODE == "igw_02":
        run_igw_02_disabled_reported_at_once(binary)
    elif MODE == "observer_controls":
        run_observer_controls()
    elif MODE == "igw_05":
        run_igw_05_fixture_generation_inserts_and_undoes(binary)
    elif MODE == "igw_06":
        run_igw_06_changed_request_declined_after_a_generation(binary)
    elif MODE == "igw_07":
        run_igw_07_second_generation_same_prompt_never_overwrites(binary)
    elif MODE == "igw_08":
        run_igw_08_generated_reference_renders(binary)
    elif MODE == "igw_09":
        run_igw_09_consent_theme(binary)
    elif MODE == "igw_10":
        run_igw_10_reference_splits_line(binary)
    elif MODE == "igw_11":
        run_igw_11_key_prompt_theme(binary)
    elif MODE == "igw_03":
        run_igw_01_refusal(binary)
        run_igw_02_disabled_reported_at_once(binary)
    else:
        raise InstrumentFailure(f"unknown mode {MODE!r}")
    print(f"IGW_OK mode={MODE}")
    return 0


try:
    raise SystemExit(main())
except InstrumentFailure as exc:
    print(f"IGW instrumentation failure: {exc}", file=sys.stderr)
    raise SystemExit(2)
except WitnessFailure as exc:
    print(f"IGW semantic failure: {exc}", file=sys.stderr)
    raise SystemExit(1)
"#;

// traceability: untraced - #851, partial F-059, IGW-01/IGW-02/IGW-04 shipped-binary PTY witness for Generate image per-request consent notice (stub.invalid, disabled-stub, prompt preview, default Deny focus) and refusal via default Enter and Esc without dispatch, sidecars, mutation, or EDITXR_IMAGE_API_KEY leakage; protected manifest outside Touches
// mutant: M1 change ImageConsentDialog::open default focus in crates/editxr-app/src/editor/image_consent.rs from ConsentFocus::Deny to ConsentFocus::Allow so default Enter grants consent and dispatches the request
#[test]
fn igw_01_shipped_binary_consent_refusal_default_deny_and_esc() {
    run_python_witness("igw_01");
}

// traceability: untraced - #1247, partial F-059, GEA1-01 shipped-binary PTY witness: Generate image on the default disabled stub reports "live generation is disabled" at once, opens neither prompt nor consent, and preserves document bytes, undo state, directory cleanliness, and subsequent edit/save responsiveness; protected manifest outside Touches
// mutant: M1 (GEA1-01) start_image_generation opens the prompt for the disabled default stub again, so the disabled notice only appears after Allow (remove the live_disabled() branch in crates/editxr-app/src/editor/image_generation.rs)
#[test]
fn igw_02_shipped_binary_explicit_allow_reports_disabled_without_mutation() {
    run_python_witness("igw_02");
}

// traceability: untraced - #851, partial F-059, IGW-01..04 shipped-binary PTY witness proving Phase::Consent preview precedes worker dispatch and status/refusal/disabled assertions hold under a >=165-character TMPDIR; protected manifest outside Touches
// mutant: M2 bypass Phase::Consent in EditorApp::generation_prompt_key ("enter") in crates/editxr-app/src/editor/image_generation.rs and jump directly to worker.confirmed without presenting the consent dialog
#[test]
fn igw_03_shipped_binary_consent_preview_precedes_dispatch_under_long_tmpdir() {
    let root_parent = crate::test_tmp::temp_dir();
    let root = root_parent.join(format!("igw03-{}", std::process::id()));
    let mut long_tmp = root.clone();
    while long_tmp.as_os_str().len() < 165 {
        long_tmp.push("long-private-temp-segment");
    }
    std::fs::create_dir_all(&long_tmp).expect("create long private TMPDIR");
    let outcome = std::panic::catch_unwind(|| {
        run_python_witness_in("igw_03", Some(&long_tmp));
    });
    let _ = std::fs::remove_dir_all(&root);
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

// traceability: untraced - #253, IGWFL-01/IGWFL-03 deterministic observer regression controls: a consent frame split after its title or inside a UTF-8/escape sequence never replaces the completed prompt screen, a completed Allow-focused frame is still rejected, and an incomplete-only stream cannot satisfy the consent wait; protected manifest outside Touches
// mutant: M4 make completed_raw return the raw stream without dropping an unfinished synchronized update, so the split-after-title control observes the consent title before the buttons arrive
#[test]
fn igw_04_observer_controls_reject_partial_frames_and_completed_wrong_focus() {
    run_python_witness("observer_controls");
}

// traceability: untraced - #851, F-059 reach: the shipped binary with the offline fixture provider (EDITXR_IMAGE_FIXTURE) takes Generate image through consent Allow to one generated asset beside the document, one inserted reference, Save, and one Undo that keeps the asset
// mutant: M5 skip insert_generated_reference in EditorApp::poll_image_generation (Ok(Saved)) so the asset is written but no reference is inserted
#[test]
fn igw_05_shipped_binary_offline_fixture_generates_inserts_and_undoes() {
    run_python_witness("igw_05");
}

// traceability: untraced - #851, F-059 state edge: after one generated insertion a second Generate with a changed prompt shows fresh consent for the new prompt, and declining it leaves the document, revision, files and first asset unchanged
// mutant: M6 make notice() in crates/editxr-app/src/editor/image_generation.rs show a fixed earlier prompt instead of capture.binding.prompt (run: igw_06 fails)
#[test]
fn igw_06_shipped_binary_declined_changed_request_after_a_generation_changes_nothing() {
    run_python_witness("igw_06");
}

// traceability: untraced - #851, F-059 target safety: two accepted generations of the same request write two distinct assets (the second name suffixed, nothing overwritten), insert one reference each, and one Undo removes only the newest reference
// mutant: M7 make candidate() in crates/editxr-imagegen/src/output.rs always return the first-choice name so the second write collides instead of taking the suffixed name (run: igw_07 fails)
#[test]
fn igw_07_shipped_binary_second_generation_of_same_request_never_overwrites() {
    run_python_witness("igw_07");
}

// traceability: F-059 - consent through generated image placeholder, save and Undo.
// mutant: render generated image references as plain text rather than image blocks.
#[test]
fn igw_08_shipped_binary_generated_reference_renders_as_image_block() {
    run_python_witness("igw_08");
}

// traceability: F-059 - consent prompt uses the modal body theme and honors NO_COLOR.
// mutant: render consent text without the modal body foreground.
#[test]
fn igw_09_shipped_binary_consent_prompt_theme_and_no_color() {
    run_python_witness("igw_09");
}

// traceability: F-059 - generated block splits at start and inside a line and one Undo restores it.
// mutant: insert a bare reference inline without line separators.
#[test]
fn igw_10_generated_block_splits_start_and_middle_and_undoes() {
    run_python_witness("igw_10");
}

// traceability: F-059 - key-entry prompt uses modal body style and respects NO_COLOR.
// mutant: use an unstyled prompt in all terminal modes.
#[test]
fn igw_11_image_key_prompt_theme_and_no_color() {
    run_python_witness("igw_11");
}

// traceability: untraced - Z1-F22a witness runner bound: the runner must fail inside its own timeout (plus a short grace) even when a
// process outside the killed child still holds the child's output pipes, instead of waiting on the reader threads for as long as that
// process lives (Z1 run 9: igw_09/igw_10 sat 27 minutes past WITNESS_TIMEOUT at 0% CPU with no child).
// mutant: join the reader threads without a deadline after the kill.
#[test]
fn witness_runner_fails_inside_its_timeout_when_a_detached_descendant_holds_the_pipes() {
    // The child detaches a grandchild (own session, same stdout/stderr pipes) that lives 30 s, then sleeps far past the timeout.
    const STUB: &str = "import os, subprocess, time\n\
subprocess.Popen(['sleep', '30'], preexec_fn=os.setsid)\n\
print('stub started', flush=True)\n\
time.sleep(600)\n";
    let mut command = Command::new("python3");
    command.arg("-I").arg("-B").arg("-c").arg(STUB);
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let run = run_witness_process(command, Duration::from_secs(2), Duration::from_secs(1));
        let _ = tx.send(run);
    });
    let run = rx.recv_timeout(Duration::from_secs(12)).unwrap_or_else(|_| {
        panic!(
            "run_witness_process was still waiting {:?} after a 2 s timeout + 1 s grace: it blocks on a pipe held by a detached descendant",
            started.elapsed()
        )
    });
    assert!(
        run.status.is_none(),
        "the stub never exits by itself, so the runner must report a timeout: {:?}",
        run.status
    );
    assert!(
        run.pipes_held_open,
        "the detached grandchild still holds the pipes: the runner must say so"
    );
    assert!(
        String::from_utf8_lossy(&run.stdout).contains("stub started"),
        "partial output must survive the kill"
    );
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "returned after {:?}, not within timeout + grace",
        started.elapsed()
    );
}
