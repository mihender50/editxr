//! Real-binary PTY tests for dead-terminal exit (term-eof1, #1323: R6, R7, R8).
//!
//! Each test spawns the real `editxr` binary in a new session (`setsid` + `TIOCSCTTY`)
//! with `SIGHUP` ignored across `exec` and private `HOME` / XDG state directories,
//! bounds every wait, and kills + reaps the child on any failure.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_fs::recovery::{checksum, read_recovery_envelope};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "editxr-term-eof1-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create isolated temp dir");
        let canonical = std::fs::canonicalize(&root).expect("canonicalize temp dir");
        Self { path: canonical }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn recovery_record_path_for(home: &Path, xdg_state: &Path, canonical_doc: &Path) -> PathBuf {
    let state_root = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        xdg_state.to_path_buf()
    };
    let key = checksum(canonical_doc.to_string_lossy().as_bytes());
    state_root
        .join("editxr/recovery")
        .join(format!("{key:016x}.exr"))
}

const PTY_HARNESS: &str = r#"
import fcntl
import os
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time

ANSI_RE = re.compile(rb"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|_[^\x1b]*\x1b\\)")


def strip_ansi(data: bytes) -> bytes:
    return ANSI_RE.sub(b"", data)


def parse_ps_time(text: str) -> float:
    text = text.strip()
    if not text:
        return 0.0
    days = 0
    if "-" in text:
        d_part, text = text.split("-", 1)
        days = int(d_part)
    parts = text.split(":")
    if len(parts) == 2:
        mins, secs = int(parts[0]), float(parts[1])
        hours = 0
    elif len(parts) == 3:
        hours, mins, secs = int(parts[0]), int(parts[1]), float(parts[2])
    else:
        return 0.0
    return days * 86400.0 + hours * 3600.0 + mins * 60.0 + secs


def child_cpu_seconds(pid: int) -> float:
    stat_path = f"/proc/{pid}/stat"
    if os.path.exists(stat_path):
        try:
            with open(stat_path, "r", encoding="utf-8") as f:
                raw = f.read()
            fields = raw.rsplit(")", 1)[1].split()
            utime = int(fields[11])
            stime = int(fields[12])
            ticks = os.sysconf("SC_CLK_TCK")
            return (utime + stime) / float(ticks)
        except Exception:
            return 0.0
    try:
        out = subprocess.check_output(
            ["/bin/ps", "-p", str(pid), "-o", "time="],
            text=True,
            timeout=5.0,
        )
        return parse_ps_time(out)
    except Exception:
        return 0.0


def set_winsize(fd: int, rows: int = 24, cols: int = 80) -> None:
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


def spawn_in_pty(binary: str, doc_path: str, home: str, xdg_state: str, piped_stdin: bool):
    master, slave = os.openpty()
    set_winsize(slave, 24, 80)
    pipe_r = pipe_w = -1
    if piped_stdin:
        pipe_r, pipe_w = os.pipe()

    env = dict(os.environ)
    env["HOME"] = home
    env["XDG_STATE_HOME"] = xdg_state
    env["XDG_CONFIG_HOME"] = os.path.join(home, ".config")
    env["XDG_CACHE_HOME"] = os.path.join(home, ".cache")
    env["XDG_RUNTIME_DIR"] = os.path.join(home, ".runtime")
    env["TERM"] = "xterm-256color"
    env.pop("EDITXR_IPC_SOCKET", None)
    os.makedirs(env["XDG_RUNTIME_DIR"], exist_ok=True)

    pid = os.fork()
    if pid == 0:
        try:
            os.close(master)
            if pipe_w >= 0:
                os.close(pipe_w)
            # Ignore SIGHUP before acquiring the controlling terminal so closure
            # cannot satisfy the test via default SIGHUP signal termination.
            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            stdin_src = pipe_r if piped_stdin else slave
            os.dup2(stdin_src, 0)
            os.dup2(slave, 1)
            os.dup2(slave, 2)
            if slave > 2:
                os.close(slave)
            if pipe_r > 2:
                os.close(pipe_r)
            os.execve(binary, [binary, doc_path], env)
        except BaseException as exc:
            try:
                os.write(2, f"child exec failed: {exc}\n".encode("utf-8"))
            except OSError:
                pass
            os._exit(125)

    os.close(slave)
    if pipe_r >= 0:
        os.close(pipe_r)
    return pid, master, pipe_w


def read_until(master: int, needle: bytes, timeout: float, pid: int) -> bytearray:
    buf = bytearray()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        wpid, status = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            raise AssertionError(
                f"child exited early before {needle!r}: raw_status={status} buf={bytes(buf[-400:])!r}"
            )
        remaining = max(0.01, min(0.05, deadline - time.monotonic()))
        r, _, _ = select.select([master], [], [], remaining)
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                chunk = b""
            if chunk:
                buf.extend(chunk)
                if needle in strip_ansi(bytes(buf)):
                    return buf
    raise AssertionError(
        f"timed out after {timeout}s waiting for {needle!r}; last plain={strip_ansi(bytes(buf[-1200:]))!r}"
    )


def drain_quiet(master: int, quiet_secs: float, max_secs: float, pid: int) -> None:
    start = time.monotonic()
    last_rx = start
    while time.monotonic() - start < max_secs:
        wpid, status = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            raise AssertionError(f"child exited unexpectedly during quiet wait: status={status}")
        r, _, _ = select.select([master], [], [], 0.05)
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                chunk = b""
            if chunk:
                last_rx = time.monotonic()
                continue
        if time.monotonic() - last_rx >= quiet_secs:
            return


def wait_for_exit_status(pid: int, timeout: float, drain_fd: int = -1):
    deadline = time.monotonic() + timeout
    drained = bytearray()
    while time.monotonic() < deadline:
        wpid, status, rusage = os.wait4(pid, os.WNOHANG)
        if wpid == pid:
            return status, rusage, bytes(drained)
        if drain_fd >= 0:
            r, _, _ = select.select([drain_fd], [], [], 0.01)
            if r:
                try:
                    chunk = os.read(drain_fd, 4096)
                    if chunk:
                        drained.extend(chunk)
                except OSError:
                    pass
        else:
            time.sleep(0.01)
    return None, None, bytes(drained)


def cleanup(pid: int, master: int, pipe_w: int, reaped: bool) -> None:
    if master >= 0:
        try:
            os.close(master)
        except OSError:
            pass
    if pipe_w >= 0:
        try:
            os.close(pipe_w)
        except OSError:
            pass
    if pid > 0 and not reaped:
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            os.waitpid(pid, 0)
        except OSError:
            pass


mode = sys.argv[1]
binary = sys.argv[2]
doc_path = sys.argv[3]
home = sys.argv[4]
xdg_state = sys.argv[5]
rec_path = sys.argv[6]

if mode == "idle_loss_with_recovery":
    pid, master, pipe_w = spawn_in_pty(binary, doc_path, home, xdg_state, piped_stdin=False)
    reaped = False
    try:
        read_until(master, b"term_eof1_seed", 15.0, pid)
        drain_quiet(master, 0.25, 2.0, pid)
        # Type dirty text so recovery creates a checkpoint, then poll the exact record_path.
        marker = b"TYPED_MARKER_1323"
        os.write(master, marker)
        rec_deadline = time.monotonic() + 12.0
        rec_found = False
        while time.monotonic() < rec_deadline:
            # Drain master so the PTY buffer never blocks rendering.
            r, _, _ = select.select([master], [], [], 0.05)
            if r:
                try:
                    os.read(master, 4096)
                except OSError:
                    pass
            if os.path.isfile(rec_path):
                with open(rec_path, "rb") as f:
                    if marker in f.read():
                        rec_found = True
                        break
        assert rec_found, f"recovery checkpoint {rec_path} never appeared with typed marker before close"
        # Quiet idle interval so editxr is parked inside crossterm's idle poll wait.
        drain_quiet(master, 0.5, 2.0, pid)
        pre_cpu = child_cpu_seconds(pid)
        t0 = time.monotonic()
        os.close(master)
        master = -1
        status, rusage, _ = wait_for_exit_status(pid, 5.0)
        elapsed = time.monotonic() - t0
        if status is None:
            post_cpu_sample = max(0.0, child_cpu_seconds(pid) - pre_cpu)
            raise AssertionError(
                f"editxr hung past 5.0s after PTY master close (elapsed={elapsed:.2f}s, "
                f"pre_cpu={pre_cpu:.2f}s, post_cpu_sample={post_cpu_sample:.2f}s)"
            )
        reaped = True
        assert os.WIFEXITED(status), (
            f"expected normal exit (WIFEXITED), got signaled={os.WIFSIGNALED(status)} "
            f"sig={os.WTERMSIG(status) if os.WIFSIGNALED(status) else None} raw={status}"
        )
        code = os.WEXITSTATUS(status)
        assert code == 129, f"expected exit status 129, got {code}"
        final_cpu = rusage.ru_utime + rusage.ru_stime
        post_cpu = max(0.0, final_cpu - pre_cpu)
        assert elapsed <= 5.0, f"exit exceeded 5.0s wall bound: {elapsed:.3f}s"
        assert post_cpu <= 3.0, (
            f"post-close CPU exceeded 3.0s: post_cpu={post_cpu:.3f}s "
            f"(final={final_cpu:.3f}s pre={pre_cpu:.3f}s)"
        )
        print(
            f"OK_R6_R7 code={code} elapsed={elapsed:.3f}s pre_cpu={pre_cpu:.3f}s "
            f"final_cpu={final_cpu:.3f}s post_cpu={post_cpu:.3f}s"
        )
    finally:
        cleanup(pid, master, pipe_w, reaped)

elif mode == "healthy_4s_then_quit":
    pid, master, pipe_w = spawn_in_pty(binary, doc_path, home, xdg_state, piped_stdin=False)
    reaped = False
    try:
        read_until(master, b"term_eof1_seed", 15.0, pid)
        # Keep the PTY healthy for at least 4.2 s and verify editxr stays running throughout.
        hold_end = time.monotonic() + 4.2
        while time.monotonic() < hold_end:
            wpid, status = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                reaped = True
                raise AssertionError(f"healthy PTY session exited prematurely: raw_status={status}")
            r, _, _ = select.select([master], [], [], 0.1)
            if r:
                try:
                    os.read(master, 4096)
                except OSError:
                    pass
        # Ordinary quit (Ctrl+Q) must exit 0 promptly without a watcher/recovery deadlock.
        os.write(master, b"\x11")
        t0 = time.monotonic()
        status, _, drained = wait_for_exit_status(pid, 5.0, drain_fd=master)
        elapsed = time.monotonic() - t0
        if status is None:
            raise AssertionError(
                f"healthy quit hung past 5.0s (elapsed={elapsed:.2f}s, drained={strip_ansi(drained[-400:])!r})"
            )
        reaped = True
        assert os.WIFEXITED(status), f"expected normal quit exit, got raw_status={status}"
        code = os.WEXITSTATUS(status)
        assert code == 0, f"expected healthy quit status 0, got {code}"
        print(f"OK_R8_HEALTHY code={code} quit_elapsed={elapsed:.3f}s")
    finally:
        cleanup(pid, master, pipe_w, reaped)

elif mode == "piped_stdin_controlling_tty_loss":
    pid, master, pipe_w = spawn_in_pty(binary, doc_path, home, xdg_state, piped_stdin=True)
    reaped = False
    try:
        read_until(master, b"term_eof1_seed", 15.0, pid)
        # Stay healthy for 1.0 s (must not reject controlling /dev/tty on POLLNVAL or healthy probes).
        hold_end = time.monotonic() + 1.0
        while time.monotonic() < hold_end:
            wpid, status = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                reaped = True
                raise AssertionError(
                    f"piped-stdin/controlling-tty session exited prematurely while healthy: status={status}"
                )
            r, _, _ = select.select([master], [], [], 0.05)
            if r:
                try:
                    os.read(master, 4096)
                except OSError:
                    pass
        pre_cpu = child_cpu_seconds(pid)
        t0 = time.monotonic()
        os.close(master)
        master = -1
        status, rusage, _ = wait_for_exit_status(pid, 5.0)
        elapsed = time.monotonic() - t0
        if status is None:
            raise AssertionError(f"piped-stdin /dev/tty session hung past 5.0s after master close")
        reaped = True
        assert os.WIFEXITED(status), f"expected WIFEXITED(129), got raw_status={status}"
        code = os.WEXITSTATUS(status)
        assert code == 129, f"expected exit status 129 on controlling /dev/tty loss, got {code}"
        final_cpu = rusage.ru_utime + rusage.ru_stime
        post_cpu = max(0.0, final_cpu - pre_cpu)
        assert post_cpu <= 3.0, f"post-close CPU exceeded 3.0s: {post_cpu:.3f}s"
        print(f"OK_R8_PIPED code={code} elapsed={elapsed:.3f}s post_cpu={post_cpu:.3f}s")
    finally:
        cleanup(pid, master, pipe_w, reaped)
else:
    raise AssertionError(f"unknown mode: {mode}")
"#;

fn run_harness(
    mode: &str,
    doc: &Path,
    home: &Path,
    xdg_state: &Path,
    rec_path: &Path,
) -> std::process::Output {
    Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(PTY_HARNESS)
        .arg(mode)
        .arg(env!("CARGO_BIN_EXE_editxr"))
        .arg(doc)
        .arg(home)
        .arg(xdg_state)
        .arg(rec_path)
        .output()
        .expect("run dead_terminal_pty python3 harness")
}

// mutant: omit starting TerminalWatch in editor::run_interactive_with_config_and_trust_and_web (or do not exit 129 on dead terminal) -> editxr hangs in crossterm's idle read loop past 5.0s and fails this test.
// traceability: untraced - term-eof1 R6/R7 (#1323) post-v1 dead-terminal watchdog real-binary PTY exit-129, CPU bound, and recovery preservation, outside the v1 feature manifest.
#[test]
fn r6_r7_dead_pty_exits_129_without_spin_and_preserves_recovery_checkpoint() {
    let dir = TempDirGuard::new("r6-r7");
    let home = dir.path().join("home");
    let xdg_state = dir.path().join("xdg_state");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&xdg_state).expect("mkdir xdg_state");

    let doc = dir.path().join("note.md");
    let seed = b"term_eof1_seed\nsecond line\n";
    std::fs::write(&doc, seed).expect("write seed document");
    let canonical_doc = std::fs::canonicalize(&doc).expect("canonicalize doc");
    let rec_path = recovery_record_path_for(&home, &xdg_state, &canonical_doc);

    let out = run_harness(
        "idle_loss_with_recovery",
        &doc,
        &home,
        &xdg_state,
        &rec_path,
    );
    assert!(
        out.status.success(),
        "R6/R7 dead-terminal PTY test failed (status {:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("OK_R6_R7 code=129"),
        "unexpected stdout: {stdout}"
    );

    // R7: document on disk stays byte-identical and recovery record preserves typed text.
    assert_eq!(
        std::fs::read(&doc).expect("read doc after dead-terminal exit"),
        seed,
        "document on disk must remain byte-identical"
    );
    let record = read_recovery_envelope(&rec_path)
        .expect("recovery envelope must remain valid and readable after exit 129");
    let payload = String::from_utf8_lossy(&record.payload);
    assert!(
        payload.contains("TYPED_MARKER_1323"),
        "recovery payload must contain typed text, got: {payload:?}"
    );
}

// mutant: trigger terminal loss on healthy Ok(0) probes, skip /dev/tty fallback when stdin is piped, or keep watcher's cloned recovery sender alive past RecoveryWorker::drop -> healthy session exits early, hangs on quit, or piped-stdin /dev/tty loss hangs past 5.0s.
// traceability: untraced - term-eof1 R8 (#1323) post-v1 healthy 4s PTY stay-alive + clean quit 0 and piped-stdin controlling-/dev/tty loss exit-129, outside the v1 feature manifest.
#[test]
fn r8_healthy_pty_quits_0_and_piped_stdin_controlling_tty_exits_129_on_loss() {
    let dir = TempDirGuard::new("r8");
    let home = dir.path().join("home");
    let xdg_state = dir.path().join("xdg_state");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&xdg_state).expect("mkdir xdg_state");

    let doc = dir.path().join("healthy.md");
    std::fs::write(&doc, b"term_eof1_seed\n").expect("write healthy doc");
    let canonical_doc = std::fs::canonicalize(&doc).expect("canonicalize doc");
    let rec_path = recovery_record_path_for(&home, &xdg_state, &canonical_doc);

    let out_healthy = run_harness("healthy_4s_then_quit", &doc, &home, &xdg_state, &rec_path);
    assert!(
        out_healthy.status.success(),
        "R8 healthy PTY test failed (status {:?}):\nstdout: {}\nstderr: {}",
        out_healthy.status.code(),
        String::from_utf8_lossy(&out_healthy.stdout),
        String::from_utf8_lossy(&out_healthy.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out_healthy.stdout).contains("OK_R8_HEALTHY code=0"),
        "unexpected healthy stdout: {}",
        String::from_utf8_lossy(&out_healthy.stdout)
    );

    // On macOS, crossterm 0.29.0 registers /dev/tty with kqueue (mio.rs:46) which
    // returns EINVAL before the interactive loop starts ("Failed to initialize input reader").
    // The production TerminalWatch::start piped-stdin + controlling-/dev/tty healthy and
    // exit-129 lifecycle is exercised on both macOS and Linux in terminal_watch_tests.rs;
    // on Linux, also exercise the full editxr binary with piped stdin + controlling /dev/tty.
    #[cfg(not(target_os = "macos"))]
    {
        let out_piped = run_harness(
            "piped_stdin_controlling_tty_loss",
            &doc,
            &home,
            &xdg_state,
            &rec_path,
        );
        assert!(
            out_piped.status.success(),
            "R8 piped-stdin controlling-/dev/tty test failed (status {:?}):\nstdout: {}\nstderr: {}",
            out_piped.status.code(),
            String::from_utf8_lossy(&out_piped.stdout),
            String::from_utf8_lossy(&out_piped.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out_piped.stdout).contains("OK_R8_PIPED code=129"),
            "unexpected piped stdout: {}",
            String::from_utf8_lossy(&out_piped.stdout)
        );
    }
}
