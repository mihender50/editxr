//! Shipped-binary PTY parity and single-step Undo/Redo witness for keyboard (`Ctrl+G`)
//! and mouse (`SGR Alt+left-click`) image insertion (`#432`, partial `F-049-UBI-01`, `AKIP-01..04`).
#![cfg(unix)]

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CAPTURE_BYTES: usize = 512 * 1024;
const WITNESS_TIMEOUT: Duration = Duration::from_secs(120);

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_bounded<R: Read + Send + 'static>(
    stream: R,
) -> thread::JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut limited = stream.take((MAX_CAPTURE_BYTES + 1) as u64);
        limited.read_to_end(&mut buf)?;
        Ok(buf)
    })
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
    let mut spawned = command
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(WITNESS_SCRIPT)
        .arg(&scripts_dir)
        .arg(binary_path)
        .arg(mode)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn isolated python3 for shipped-binary PTY witness");

    let stdout_pipe = spawned.stdout.take().expect("piped stdout");
    let stderr_pipe = spawned.stderr.take().expect("piped stderr");
    let stdout_reader = read_bounded(stdout_pipe);
    let stderr_reader = read_bounded(stderr_pipe);
    let mut guard = OwnedChild(Some(spawned));

    let deadline = Instant::now() + WITNESS_TIMEOUT;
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

    let stdout = stdout_reader
        .join()
        .expect("join stdout reader")
        .expect("read bounded stdout");
    let stderr = stderr_reader
        .join()
        .expect("join stderr reader")
        .expect("read bounded stderr");
    let stdout_text = String::from_utf8_lossy(&stdout);
    let stderr_text = String::from_utf8_lossy(&stderr);

    assert!(
        stdout.len() <= MAX_CAPTURE_BYTES && stderr.len() <= MAX_CAPTURE_BYTES,
        "witness output exceeded {MAX_CAPTURE_BYTES}-byte cap for {mode}:\nstdout({}): {stdout_text}\nstderr({}): {stderr_text}",
        stdout.len(),
        stderr.len()
    );

    let exit_status = status.unwrap_or_else(|| {
        panic!(
            "shipped-binary PTY witness timed out after {WITNESS_TIMEOUT:?} in mode {mode}:\nstdout: {stdout_text}\nstderr: {stderr_text}"
        )
    });

    assert!(
        exit_status.success(),
        "shipped-binary PTY witness failed in mode {mode} (status {:?}):\nstdout: {stdout_text}\nstderr: {stderr_text}",
        exit_status.code()
    );
    let expected_marker = format!("AKIP_OK mode={mode}");
    assert!(
        stdout_text.contains(&expected_marker),
        "witness exited 0 without completion marker {expected_marker:?}:\nstdout: {stdout_text}\nstderr: {stderr_text}"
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
    """AKIP-04: missing binary, PTY, helper import, startup, model or route."""

class WitnessFailure(Exception):
    """AKIP-01..03: semantic product or parity expectation failed."""

if len(sys.argv) != 4:
    raise SystemExit("instrumentation failure: expected <scripts_dir> <binary> <mode>")

SCRIPTS_DIR, BINARY_ARG, MODE = sys.argv[1], sys.argv[2], sys.argv[3]
if not hasattr(os, "openpty"):
    print("instrumentation failure: os.openpty is unavailable", file=sys.stderr)
    raise SystemExit(2)

sys.path.insert(0, SCRIPTS_DIR)
try:
    from check_line_numbers import InstrumentError, Screen
    from pty_witness import Run, key, runnable
except Exception as exc:
    print(f"instrumentation failure: helper import failed: {exc!r}", file=sys.stderr)
    raise SystemExit(2)

PTY_ROWS = 24
PTY_COLS = 160
TIMEOUT = 15.0
MUTATION_SETTLE_BOUND = 6.0
CAPTURE_LIMIT = 2 * 1024 * 1024
CTRL_G = b"\x07"
CTRL_S = b"\x13"
CTRL_Z = b"\x1a"
CTRL_Y = b"\x19"
CTRL_Q = b"\x11"
INSERTED_LINE = "![image](image.png){width=40c height=4c}"
BORDER_40 = "+" + "-" * 38 + "+"
POSITION_RE = re.compile(r"Ln (\d+), Col (\d+)")
REVISION_RE = re.compile(r"\| r(\d+)\b")
GRAPHICS_TX_RE = re.compile(rb"\x1b_G[^;\x1b]*a=[Tp]")

# In CRLF-dominant documents, AppCommand::SemanticEdit normalises the requested
# "{inserted_reference()}\n" terminator to the document's dominant "\r\n" (u12 /
# F-043, crates/editxr-document/src/lib.rs::normalise_inserted_line_endings), while
# preserving every original CRLF byte. Neither fixture normalises the saved output.
FIXTURES = (
    (
        "lf",
        b"alpha\nbeta\ngamma\n",
        b"alpha\n![image](image.png){width=40c height=4c}\nbeta\ngamma\n",
    ),
    (
        "crlf",
        b"alpha\r\nbeta\r\ngamma\r\n",
        b"alpha\r\n![image](image.png){width=40c height=4c}\r\nbeta\r\ngamma\r\n",
    ),
)
EXPECTED_ROUTES = ("keyboard", "mouse")

STUB_LATE_INSERT = """
import os, sys, time, tty
tty.setraw(0)
out = sys.stdout.buffer
out.write(b"\\x1b[2J\\x1b[Halpha\\r\\nbeta\\r\\ngamma\\r\\n\\x1b[24;1H p.md | r0   Ln 2, Col 1")
out.flush()
buf = b""
while True:
    chunk = os.read(0, 64)
    if not chunk:
        break
    buf += chunk
    while buf:
        if buf.startswith(b"\\x07"):
            buf = buf[1:]
            time.sleep(0.12)
            out.write(b"\\x1b[24;1H\\x1b[2K p.md [+] | r1   Ln 3, Col 1")
            out.flush()
        elif buf.startswith(b"\\x1b[C"):
            buf = buf[3:]
            out.write(b"\\x1b[24;1H\\x1b[2K p.md [+] | r1   Ln 3, Col 2")
            out.flush()
        elif buf.startswith(b"\\x1b[D"):
            buf = buf[3:]
            out.write(b"\\x1b[24;1H\\x1b[2K p.md [+] | r1   Ln 3, Col 1")
            out.flush()
        elif buf.startswith(b"\\x11"):
            raise SystemExit(0)
        else:
            break
"""


def ensure_runnable_binary(binary: Path) -> None:
    if not runnable(binary):
        raise InstrumentFailure(f"binary missing or not executable: {binary}")


def sgr_alt_left_click(row: int, col: int = 0) -> tuple[bytes, bytes]:
    press = f"\x1b[<8;{col + 1};{row + 1}M".encode("ascii")
    release = f"\x1b[<8;{col + 1};{row + 1}m".encode("ascii")
    return press, release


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
    """Open `doc` by its short relative filename from `doc.parent`.

    The PTY child inherits `cwd = doc.parent`, so the 160-column status bar always
    renders `p.md | rN` regardless of how long the host's `TMPDIR` path is.
    """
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


def status_info(run: Run) -> tuple[int | None, tuple[int, int] | None, bool, str]:
    for row in run.rows_text():
        pos = POSITION_RE.search(row)
        rev = REVISION_RE.search(row)
        if pos and rev and "p.md" in row:
            return int(rev.group(1)), (int(pos.group(1)), int(pos.group(2))), (" [+]" in row), row
    return None, None, False, ""


def plain_three_lines(run: Run) -> bool:
    rows = run.rows_text()
    return (
        [rows[0].rstrip(), rows[1].rstrip(), rows[2].rstrip()] == ["alpha", "beta", "gamma"]
        and rows[3].rstrip() == ""
        and not any(r.startswith("+---") for r in rows[:8])
    )


def rendered_inserted_block(run: Run) -> bool:
    rows = run.rows_text()
    if rows[0].rstrip() != "alpha":
        return False
    if rows[1][:40] != BORDER_40 or rows[1][40:].rstrip() != "":
        return False
    if rows[4][:40] != BORDER_40 or rows[4][40:].rstrip() != "":
        return False
    interior = "\n".join(rows[2:4])
    if "image" not in interior or "image.png - unavailable" not in interior:
        return False
    return rows[5].rstrip() == "beta" and rows[6].rstrip() == "gamma" and rows[7].rstrip() == ""


def redo_restored_lines(run: Run) -> bool:
    rows = run.rows_text()
    # apply_history focuses the first changed line (line 1), engaging the restored
    # 4-row image reference line per F-055-UBI-03 so its literal syntax draws on
    # row 1 above its 3 blank layout-preserving rows, followed by beta and gamma.
    return [r.rstrip() for r in rows[:8]] == [
        "alpha",
        INSERTED_LINE,
        "",
        "",
        "",
        "beta",
        "gamma",
        "",
    ]


def poll_until(run: Run, predicate, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while True:
        run.drain(0.025)
        if len(run.raw) > CAPTURE_LIMIT:
            raise InstrumentFailure("PTY stream exceeded 2 MiB capture cap")
        _ = run.screen()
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
            f"{detail}; status={status_info(run)!r}; rows={run.rows_text()[:8]!r}; exit={run.reap()}"
        )


def require_semantic(run: Run, predicate, timeout: float, detail: str) -> None:
    try:
        ok = poll_until(run, predicate, timeout)
    except InstrumentError as exc:
        raise InstrumentFailure(f"{detail}: {exc}") from exc
    if not ok:
        raise WitnessFailure(
            f"{detail}; status={status_info(run)!r}; rows={run.rows_text()[:8]!r}; exit={run.reap()}"
        )


def require_revision_or_fifo_semantic_failure(
    run: Run,
    doc: Path,
    want_rev: int,
    probe_caret: tuple[int, int],
    label: str,
    action_desc: str,
    want_bytes: bytes,
    settle_bound: float = MUTATION_SETTLE_BOUND,
) -> None:
    try:
        advanced = poll_until(
            run,
            lambda: status_info(run)[0] == want_rev and status_info(run)[2] is True,
            settle_bound,
        )
    except InstrumentError as exc:
        raise InstrumentFailure(f"{label}: {exc}") from exc
    if advanced:
        return

    # Non-mutating FIFO liveness probe: send ONLY Right first so a valid edit that
    # merely arrived after `settle_bound` under heavy load is recovered without saving
    # or raising a false semantic failure, whereas a suppressed edit reaches `probe_caret`
    # with `revision != want_rev` and fails semantically rather than hanging.
    run.send(key("right"), settle=0.0)

    def probe_settled() -> bool:
        rev, pos, _, _ = status_info(run)
        if pos is None:
            return False
        if rev == want_rev and pos[1] == 2:
            return True
        return rev != want_rev and pos == probe_caret

    require_instrument(
        run,
        probe_settled,
        TIMEOUT,
        f"{label}: editor unresponsive after {action_desc}",
    )
    got_rev, got_pos, _, _ = status_info(run)
    if got_rev == want_rev and got_pos is not None:
        row_after = got_pos[0]
        run.send(key("left"), settle=0.0)
        require_instrument(
            run,
            lambda: status_info(run)[:3] == (want_rev, (row_after, 1), True),
            TIMEOUT,
            f"{label}: failed restoring Col 1 after late {action_desc}",
        )
        return

    # Confirmed semantic failure past FIFO Right barrier: flush buffer via Save + Left
    # so `saved_bytes` reflects exact in-memory document state in the failure diagnostic.
    run.send(CTRL_S + key("left"), settle=0.0)
    require_instrument(
        run,
        lambda: status_info(run)[1] == (probe_caret[0], 1) and status_info(run)[2] is False,
        TIMEOUT,
        f"{label}: Save probe did not settle after suppressed {action_desc}",
    )
    got_rev, _, got_dirty, _ = status_info(run)
    got_bytes = doc.read_bytes()
    raise WitnessFailure(
        f"{label}: {action_desc} failed expected byte/revision assertion "
        f"(revision={got_rev!r} want {want_rev}, dirty={got_dirty!r}, "
        f"saved_bytes={got_bytes!r} want {want_bytes!r}; "
        f"FIFO liveness confirmed at caret {probe_caret!r})"
    )


def validate_insert_observation_literal(
    label: str,
    obs: dict,
    orig_bytes: bytes,
    want_inserted_bytes: bytes,
) -> None:
    if obs["pre_save_disk"] != orig_bytes:
        raise WitnessFailure(f"{label}: disk mutated before Save: {obs['pre_save_disk']!r}")
    if obs["saved_inserted"] != want_inserted_bytes:
        raise WitnessFailure(
            f"{label}: literal full-file expected bytes failed: saved {obs['saved_inserted']!r} != expected {want_inserted_bytes!r}"
        )
    rev, caret, dirty = obs["post_insert_status"]
    if rev != 1 or dirty is not True:
        raise WitnessFailure(
            f"{label}: post-insert revision/dirty {obs['post_insert_status']!r}, want r1 dirty=True"
        )
    if caret != (3, 1):
        raise WitnessFailure(
            f"{label}: post-insert caret assertion failed: caret {caret!r} != expected (3, 1) on displaced beta line"
        )
    if not obs["block_drawn"]:
        raise WitnessFailure(
            f"{label}: expected 40x4 placeholder block before displaced beta: {obs['body_rows']!r}"
        )
    if obs["body_rows"][0] != "alpha" or obs["body_rows"][5] != "beta" or obs["body_rows"][6] != "gamma":
        raise WitnessFailure(f"{label}: unexpected post-insert body rows: {obs['body_rows']!r}")
    if obs["post_save_status"] != (1, (3, 1), False):
        raise WitnessFailure(
            f"{label}: post-save status {obs['post_save_status']!r}, want (1, (3, 1), False)"
        )
    if obs["graphics_transmitted"]:
        raise WitnessFailure(f"{label}: unexpected graphics transmit/place without capability reply")


def compare_executed_routes(results: dict[str, dict], label: str) -> None:
    if tuple(results.keys()) != EXPECTED_ROUTES:
        raise InstrumentFailure(
            f"{label}: expected executed routes {EXPECTED_ROUTES!r}, got {tuple(results.keys())!r}"
        )
    if results["keyboard"] != results["mouse"]:
        raise WitnessFailure(
            f"{label}: route mismatch after independent checks:\n"
            f"  keyboard={results['keyboard']!r}\n"
            f"  mouse={results['mouse']!r}"
        )


def exercise_route(
    argv: list[str],
    nl_tag: str,
    route: str,
    orig_bytes: bytes,
    want_inserted_bytes: bytes,
    with_history: bool,
) -> dict:
    label = f"{nl_tag}/{route}"
    with tempfile.TemporaryDirectory(prefix=f"akip-{nl_tag[:2]}-{route[:1]}-") as tmp_str:
        home = Path(tmp_str).resolve()
        env_overrides = isolated_env(home)
        doc = home / "doc" / "p.md"
        doc.write_bytes(orig_bytes)
        with launch_short_doc(argv, doc, env_overrides) as run:
            require_instrument(
                run,
                lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (1, 1), False),
                TIMEOUT,
                f"{label}: initial frame/r0/caret (1, 1) never appeared",
            )
            startup_status_row = status_info(run)[3]
            if not startup_status_row.lstrip().startswith(doc.name):
                raise InstrumentFailure(
                    f"{label}: status bar did not render short relative name {doc.name!r}: {startup_status_row!r}"
                )
            if doc.read_bytes() != orig_bytes:
                raise WitnessFailure(f"{label}: startup altered disk bytes")

            if route == "keyboard":
                run.send(key("down"), settle=0.0)
                require_semantic(
                    run,
                    lambda: plain_three_lines(run) and status_info(run)[:3] == (0, (2, 1), False),
                    TIMEOUT,
                    f"{label}: Down did not place caret at beta (2, 1) at r0",
                )
                run.send(CTRL_G, settle=0.0)
                probe_caret = (2, 2)
                action_desc = "independent keyboard Ctrl+G insert"
            elif route == "mouse":
                beta_rows = [idx for idx, line in enumerate(run.rows_text()) if line.rstrip() == "beta"]
                if beta_rows != [1]:
                    raise InstrumentFailure(f"{label}: could not uniquely locate plain beta row: {beta_rows!r}")
                press, release = sgr_alt_left_click(beta_rows[0], 0)
                run.send(press, settle=0.0)
                run.send(release, settle=0.0)
                probe_caret = (1, 2)
                action_desc = "independent mouse SGR Alt+left-click insert"
            else:
                raise InstrumentFailure(f"unsupported route {route!r}")

            require_revision_or_fifo_semantic_failure(
                run, doc, 1, probe_caret, label, action_desc, want_inserted_bytes
            )
            pre_save_disk = doc.read_bytes()
            post_insert_status = status_info(run)[:3]
            body_rows = [line.rstrip() for line in run.rows_text()[:8]]
            block_drawn = rendered_inserted_block(run)

            run.send(CTRL_S, settle=0.0)
            require_semantic(
                run,
                lambda: status_info(run)[0] == 1 and status_info(run)[2] is False,
                TIMEOUT,
                f"{label}: Save after insert must clear dirty flag without adding a revision",
            )
            saved_inserted = doc.read_bytes()
            post_save_status = status_info(run)[:3]

            obs = {
                "pre_save_disk": pre_save_disk,
                "post_insert_status": post_insert_status,
                "block_drawn": block_drawn,
                "body_rows": body_rows,
                "saved_inserted": saved_inserted,
                "post_save_status": post_save_status,
                "graphics_transmitted": bool(GRAPHICS_TX_RE.search(bytes(run.raw))),
            }
            validate_insert_observation_literal(label, obs, orig_bytes, want_inserted_bytes)

            if with_history:
                # One Undo restores the complete original at r2; Save writes exact original bytes with no revision.
                run.send(CTRL_Z, settle=0.0)
                require_revision_or_fifo_semantic_failure(
                    run, doc, 2, (3, 2), label, "single Undo after insert", orig_bytes
                )
                undo_rows = [line.rstrip() for line in run.rows_text()[:4]]
                undo_status = status_info(run)[:3]
                undo_plain = plain_three_lines(run)

                run.send(CTRL_S, settle=0.0)
                require_semantic(
                    run,
                    lambda: status_info(run)[0] == 2 and status_info(run)[2] is False,
                    TIMEOUT,
                    f"{label}: Save after Undo must clear dirty flag at r2 without adding a revision",
                )
                saved_after_undo = doc.read_bytes()
                undo_save_status = status_info(run)[:3]

                if saved_after_undo != orig_bytes:
                    raise WitnessFailure(
                        f"{label}: single Undo exact original-byte assertion failed: saved {saved_after_undo!r} != original {orig_bytes!r}"
                    )
                if not undo_plain or undo_status != (2, (2, 1), True) or undo_save_status != (2, (2, 1), False):
                    raise WitnessFailure(
                        f"{label}: Undo frame/status mismatch: plain={undo_plain}, undo_status={undo_status!r}, save_status={undo_save_status!r}"
                    )

                # One Redo restores the complete insertion at r3; Save writes exact inserted bytes with no revision.
                run.send(CTRL_Y, settle=0.0)
                require_revision_or_fifo_semantic_failure(
                    run, doc, 3, (2, 2), label, "single Redo after Undo", want_inserted_bytes
                )
                redo_rows = [line.rstrip() for line in run.rows_text()[:8]]
                redo_status = status_info(run)[:3]
                redo_ok = redo_restored_lines(run)

                run.send(CTRL_S, settle=0.0)
                require_semantic(
                    run,
                    lambda: status_info(run)[0] == 3 and status_info(run)[2] is False,
                    TIMEOUT,
                    f"{label}: Save after Redo must clear dirty flag at r3 without adding a revision",
                )
                saved_after_redo = doc.read_bytes()
                redo_save_status = status_info(run)[:3]

                if saved_after_redo != want_inserted_bytes:
                    raise WitnessFailure(
                        f"{label}: single Redo exact inserted-byte assertion failed: saved {saved_after_redo!r} != expected {want_inserted_bytes!r}"
                    )
                if not redo_ok or redo_status != (3, (2, 1), True) or redo_save_status != (3, (2, 1), False):
                    raise WitnessFailure(
                        f"{label}: Redo frame/status mismatch: redo_ok={redo_ok}, redo_status={redo_status!r}, save_status={redo_save_status!r}, rows={redo_rows!r}"
                    )

                obs.update({
                    "undo_rows": undo_rows,
                    "undo_status": undo_status,
                    "saved_after_undo": saved_after_undo,
                    "undo_save_status": undo_save_status,
                    "redo_rows": redo_rows,
                    "redo_status": redo_status,
                    "saved_after_redo": saved_after_redo,
                    "redo_save_status": redo_save_status,
                })

            run.send(CTRL_Q, settle=0.0)
            exit_code = run.wait_exit(TIMEOUT)
            if exit_code != 0:
                raise WitnessFailure(f"{label}: clean quit exited with {exit_code!r}")
            if doc.read_bytes() != want_inserted_bytes:
                raise WitnessFailure(f"{label}: exit altered saved bytes on disk")
            obs["exit_code"] = exit_code
            return obs


def verify_fixture_controls() -> None:
    orig_lf, want_lf = FIXTURES[0][1], FIXTURES[0][2]
    good_obs = {
        "pre_save_disk": orig_lf,
        "post_insert_status": (1, (3, 1), True),
        "block_drawn": True,
        "body_rows": ["alpha", BORDER_40, "|image|", "|image.png - unavailable|", BORDER_40, "beta", "gamma", ""],
        "saved_inserted": want_lf,
        "post_save_status": (1, (3, 1), False),
        "graphics_transmitted": False,
        "exit_code": 0,
    }
    validate_insert_observation_literal("control-good", good_obs, orig_lf, want_lf)

    # AKIP-03 control: two routes agreeing on wrong bytes, wrong revision, or wrong caret still fail.
    wrong_cases = (
        ("wrong-bytes-both-agree", {**good_obs, "saved_inserted": b"alpha\nbeta\n" + INSERTED_LINE.encode("ascii") + b"\ngamma\n"}),
        ("wrong-rev-both-agree", {**good_obs, "post_insert_status": (2, (3, 1), True)}),
        ("wrong-caret-both-agree", {**good_obs, "post_insert_status": (1, (2, 1), True)}),
        ("save-adds-revision", {**good_obs, "post_save_status": (2, (3, 1), False)}),
    )
    for tag, bad_obs in wrong_cases:
        try:
            validate_insert_observation_literal(tag, bad_obs, orig_lf, want_lf)
        except WitnessFailure:
            pass
        else:
            raise WitnessFailure(f"AKIP-03 control {tag} unexpectedly passed independent literal oracle")

    # AKIP-04 controls: missing binary, unexecuted route, unmodelled sequence, dead startup.
    try:
        ensure_runnable_binary(Path("/nonexistent/editxr-akip-missing-bin"))
    except InstrumentFailure:
        pass
    else:
        raise WitnessFailure("AKIP-04 missing-binary control unexpectedly passed")

    try:
        compare_executed_routes({"keyboard": dict(good_obs)}, "unexecuted-mouse-control")
    except InstrumentFailure:
        pass
    else:
        raise WitnessFailure("AKIP-04 unexecuted-route control unexpectedly passed")

    try:
        bad_screen = Screen().feed(b"\x1b[?9999h")
        if not bad_screen.unknown:
            raise WitnessFailure("AKIP-04 Screen failed to flag unmodelled mode")
    except InstrumentError:
        pass

    with tempfile.TemporaryDirectory(prefix="akip-dead-") as dead_tmp:
        home = Path(dead_tmp).resolve()
        env_overrides = isolated_env(home)
        with Run([sys.executable, "-I", "-c", "import sys; sys.exit(0)"], rows=PTY_ROWS, cols=PTY_COLS, env_overrides=env_overrides) as dead_run:
            try:
                require_instrument(
                    dead_run,
                    lambda: plain_three_lines(dead_run) and status_info(dead_run)[:3] == (0, (1, 1), False),
                    0.4,
                    "dead-startup-control",
                )
            except InstrumentFailure:
                pass
            else:
                raise WitnessFailure("AKIP-04 dead-startup control unexpectedly passed")

    # Load-resilience control (R2 P3-1): a valid insertion arriving after `settle_bound`
    # recovers to Col 1 dirty without touching disk or raising a false semantic failure.
    with tempfile.TemporaryDirectory(prefix="akip-late-") as late_tmp:
        home = Path(late_tmp).resolve()
        env_overrides = isolated_env(home)
        doc = home / "doc" / "p.md"
        doc.write_bytes(orig_lf)
        with launch_short_doc([sys.executable, "-I", "-c", STUB_LATE_INSERT], doc, env_overrides) as late_run:
            require_instrument(
                late_run,
                lambda: plain_three_lines(late_run) and status_info(late_run)[:3] == (0, (2, 1), False),
                5.0,
                "late-insert-control-startup",
            )
            late_run.send(CTRL_G, settle=0.0)
            require_revision_or_fifo_semantic_failure(
                late_run,
                doc,
                1,
                (2, 2),
                "late-insert-control",
                "delayed insert",
                want_lf,
                settle_bound=0.04,
            )
            if status_info(late_run)[:3] != (1, (3, 1), True):
                raise WitnessFailure(
                    f"late-insert-control did not restore (1, (3, 1), True): {status_info(late_run)!r}"
                )
            if doc.read_bytes() != orig_lf:
                raise WitnessFailure("late-insert-control unexpectedly wrote to disk")
            late_run.send(CTRL_Q, settle=0.0)
            if late_run.wait_exit(5.0) != 0:
                raise InstrumentFailure("late-insert-control stub did not exit 0")


def main() -> int:
    if MODE not in ("akip_01", "akip_02"):
        raise InstrumentFailure(f"unknown check mode {MODE!r}")
    binary = Path(BINARY_ARG).resolve()
    ensure_runnable_binary(binary)
    with_history = (MODE == "akip_02")

    for nl_tag, orig_bytes, want_inserted_bytes in FIXTURES:
        results: dict[str, dict] = {}
        for route in EXPECTED_ROUTES:
            results[route] = exercise_route(
                [str(binary)],
                nl_tag,
                route,
                orig_bytes,
                want_inserted_bytes,
                with_history=with_history,
            )
        compare_executed_routes(results, f"{MODE}:{nl_tag}")

    verify_fixture_controls()
    print(f"AKIP_OK mode={MODE} fixtures={[f[0] for f in FIXTURES]} routes={list(EXPECTED_ROUTES)}")
    return 0


try:
    raise SystemExit(main())
except InstrumentFailure as exc:
    print(f"AKIP instrumentation failure: {exc}", file=sys.stderr)
    raise SystemExit(2)
except WitnessFailure as exc:
    print(f"AKIP semantic failure: {exc}", file=sys.stderr)
    raise SystemExit(1)
"#;

// traceability: untraced - #432, partial F-049-UBI-01, AKIP-01/AKIP-03/AKIP-04 shipped-binary Ctrl+G and SGR Alt+left-click image-insert parity witness; canonical manifest is outside this unprotected slice
// mutant: M1 making only the ordinary "ctrl+g" image-insert router arm a no-op in crates/editxr-app/src/editor.rs (retaining "ctrl+shift+i") fails akip_01's independent keyboard expected-reference/revision assertion
// mutant: M2 inserting at line + 1 instead of line in crates/editxr-app/src/editor/image_edit.rs::insert_image_at fails akip_01's literal full-file expected bytes even when both routes agree
// mutant: M3 setting self.cursor_row = line instead of line + 1 in crates/editxr-app/src/editor/image_edit.rs::insert_image_at fails akip_01's post-insert caret assertion on the displaced beta line
#[test]
fn akip_01_keyboard_and_mouse_insert_match_on_binary() {
    run_python_witness("akip_01");
}

// traceability: untraced - #432, partial F-049-UBI-01, AKIP-02/AKIP-03/AKIP-04 shipped-binary single-step Undo/Redo and zero-revision Save witness across Ctrl+G and SGR Alt+left-click routes; canonical manifest is outside this unprotected slice
// mutant: M4 suppressing HistoryIntent::Undo in the ordinary history router arm in crates/editxr-app/src/editor.rs fails akip_02's exact original-byte and revision assertion after one Undo
#[test]
fn akip_02_each_route_is_one_undo_redo_unit() {
    run_python_witness("akip_02");
}

// traceability: untraced - #432, partial F-049-UBI-01, AKIP-01..04 shipped-binary witness verdict does not depend on host TMPDIR length when >=160 chars
// mutant: M5 open the private fixture by its full absolute path str(doc) without chdir(doc.parent) -> under a >=160-char TMPDIR the status bar truncates "| r0" and akip_03 fails at startup readiness
#[test]
fn akip_03_status_markers_survive_a_long_tmpdir() {
    let root = crate::test_tmp::temp_dir().join(format!("akip03-{}", std::process::id()));
    let mut long_tmp = root.clone();
    while long_tmp.as_os_str().len() < 165 {
        long_tmp.push("long-private-temp-segment");
    }
    std::fs::create_dir_all(&long_tmp).expect("create long private TMPDIR");
    let outcome = std::panic::catch_unwind(|| {
        run_python_witness_in("akip_01", Some(&long_tmp));
        run_python_witness_in("akip_02", Some(&long_tmp));
    });
    let _ = std::fs::remove_dir_all(&root);
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
