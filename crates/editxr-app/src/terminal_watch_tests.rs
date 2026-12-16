use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use editxr_document::DocumentRope;
use editxr_fs::recovery::read_recovery_envelope;
use editxr_fs::RecoveryEnvelopeHeader;

use super::*;
use crate::recovery_worker::{DrainOutcome, RecoveryHandle, RecoveryJob, RecoveryWorker};
use crate::testutil::ScratchDir;

const CHILD_ENV_KEY: &str = "EDITXR_TERM_WATCH_TEST_CHILD";

fn run_r1_child(mode: &str) {
    let ctrl_out_path = std::env::var("EDITXR_TERM_WATCH_CTRL_OUT").expect("ctrl_out env");
    let ctrl_in_path = std::env::var("EDITXR_TERM_WATCH_CTRL_IN").expect("ctrl_in env");
    let mut selected = select_probe_handle().expect("expected probe handle in R1 child");
    let expected_source = match mode {
        "slave" => ProbeSource::Stdin,
        "dev_tty" => ProbeSource::ControllingTty,
        other => panic!("unexpected R1 child mode: {other}"),
    };
    assert_eq!(selected.source, expected_source);

    let live = probe_file(&mut selected.file);
    let live_str = match live {
        Ok(n) => format!("Ok({n})"),
        Err(e) => format!("Err(os={:?})", e.raw_os_error()),
    };
    let mut out = OpenOptions::new()
        .write(true)
        .open(&ctrl_out_path)
        .expect("open ctrl_out");
    writeln!(out, "SOURCE:{:?}", selected.source).expect("write source");
    writeln!(out, "LIVE:{live_str}").expect("write live");
    out.flush().expect("flush live");

    let ctrl_in = File::open(&ctrl_in_path).expect("open ctrl_in");
    let mut signal_buf = String::new();
    let _ = io::BufReader::new(ctrl_in).read_line(&mut signal_buf);

    let dead = probe_file(&mut selected.file);
    let dead_str = match dead {
        Ok(n) => format!("Ok({n})"),
        Err(e) => format!("Err(os={:?})", e.raw_os_error()),
    };
    writeln!(out, "DEAD:{dead_str}").expect("write dead");
    out.flush().expect("flush dead");
}

fn run_r2_child(mode: &str) {
    let ctrl_out_path = std::env::var("EDITXR_TERM_WATCH_CTRL_OUT").expect("ctrl_out env");
    let ctrl_in_path = std::env::var("EDITXR_TERM_WATCH_CTRL_IN").ok();
    let mut out = OpenOptions::new()
        .write(true)
        .open(&ctrl_out_path)
        .expect("open ctrl_out");

    match select_probe_handle() {
        None => {
            writeln!(out, "SELECTED:None").expect("write none");
            out.flush().expect("flush none");
        }
        Some(mut selected) => {
            writeln!(out, "SELECTED:{:?}", selected.source).expect("write selected");
            out.flush().expect("flush selected");
            if mode == "mismatch_writable_stdin" {
                let ctrl_in =
                    File::open(ctrl_in_path.expect("ctrl_in for mismatch")).expect("open ctrl_in");
                let mut reader = io::BufReader::new(ctrl_in);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let after_tty_close = probe_file(&mut selected.file);
                writeln!(
                    out,
                    "AFTER_TTY_CLOSE:{}",
                    match after_tty_close {
                        Ok(n) => format!("Ok({n})"),
                        Err(e) => format!("Err(os={:?})", e.raw_os_error()),
                    }
                )
                .expect("write after_tty_close");
                out.flush().expect("flush after_tty_close");

                line.clear();
                let _ = reader.read_line(&mut line);
                let after_stdin_close = probe_file(&mut selected.file);
                writeln!(
                    out,
                    "AFTER_STDIN_CLOSE:{}",
                    match after_stdin_close {
                        Ok(n) => format!("Ok({n})"),
                        Err(e) => format!("Err(os={:?})", e.raw_os_error()),
                    }
                )
                .expect("write after_stdin_close");
                out.flush().expect("flush after_stdin_close");
            }
        }
    }
}

const R1_PYTHON_HARNESS: &str = r#"
import fcntl, os, select, signal, sys, tempfile, termios, time

exe, test_name = sys.argv[1], sys.argv[2]

def read_line_bounded(fd: int, buf: bytearray, pid: int, log_path: str, timeout: float = 10.0) -> str:
    deadline = time.monotonic() + timeout
    while True:
        nl = buf.find(b"\n")
        if nl >= 0:
            line = bytes(buf[:nl]).decode("utf-8", "replace").strip()
            del buf[: nl + 1]
            return line
        if time.monotonic() >= deadline:
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"timed out waiting for control line; child_log={child_log!r}")
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                chunk = os.read(fd, 4096)
                if chunk:
                    buf.extend(chunk)
                    continue
            except BlockingIOError:
                pass
        wpid, st = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            # Drain any bytes written right before exit.
            try:
                chunk = os.read(fd, 4096)
                if chunk:
                    buf.extend(chunk)
                    nl = buf.find(b"\n")
                    if nl >= 0:
                        line = bytes(buf[:nl]).decode("utf-8", "replace").strip()
                        del buf[: nl + 1]
                        return line
            except BlockingIOError:
                pass
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"R1 child exited early status={st}; buf={bytes(buf)!r}; child_log={child_log!r}")

def run_mode(mode: str):
    with tempfile.TemporaryDirectory(prefix=f"r1-{mode}-") as tmp:
        fifo_out = os.path.join(tmp, "out.fifo")
        fifo_in = os.path.join(tmp, "in.fifo")
        log_path = os.path.join(tmp, "child.log")
        os.mkfifo(fifo_out)
        os.mkfifo(fifo_in)
        ctrl_out_fd = os.open(fifo_out, os.O_RDWR | os.O_NONBLOCK)
        ctrl_in_fd = os.open(fifo_in, os.O_RDWR | os.O_NONBLOCK)
        log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
        master, slave = os.openpty()
        pipe_r = pipe_w = -1
        if mode == "dev_tty":
            pipe_r, pipe_w = os.pipe()
        env = dict(os.environ)
        env["EDITXR_TERM_WATCH_TEST_CHILD"] = f"r1:{mode}"
        env["EDITXR_TERM_WATCH_CTRL_OUT"] = fifo_out
        env["EDITXR_TERM_WATCH_CTRL_IN"] = fifo_in
        pid = os.fork()
        if pid == 0:
            try:
                os.close(ctrl_out_fd)
                os.close(ctrl_in_fd)
                os.close(master)
                if pipe_w >= 0:
                    os.close(pipe_w)
                signal.signal(signal.SIGHUP, signal.SIG_IGN)
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                os.dup2(pipe_r if mode == "dev_tty" else slave, 0)
                # Redirect stdout/stderr away from the PTY so libtest output never
                # touches the PTY master; only production File::write(&[]) probes it.
                os.dup2(log_fd, 1)
                os.dup2(log_fd, 2)
                if mode == "dev_tty":
                    # Keep the controlling PTY slave open across exec (as stdout/stderr
                    # or the interactive shell does in a real piped-stdin session).
                    os.set_inheritable(slave, True)
                elif slave > 2:
                    os.close(slave)
                for fd in (pipe_r, log_fd):
                    if fd > 2:
                        os.close(fd)
                os.execve(exe, [exe, test_name, "--exact", "--nocapture"], env)
            except BaseException as exc:
                os.write(2, f"r1 child failed: {exc}\n".encode())
                os._exit(125)
        os.close(slave)
        os.close(log_fd)
        if pipe_r >= 0:
            os.close(pipe_r)
        reaped = False
        buf = bytearray()
        try:
            src_line = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            live_line = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            # Confirm the zero-length probe emits no bytes to the PTY master.
            r, _, _ = select.select([master], [], [], 0.1)
            emitted = os.read(master, 1024) if r else b""
            assert emitted == b"", f"[{mode}] zero-length probe emitted bytes: {emitted!r}"
            os.close(master)
            master = -1
            os.write(ctrl_in_fd, b"CLOSED\n")
            dead_line = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            deadline = time.monotonic() + 10.0
            status = None
            while time.monotonic() < deadline:
                wpid, st = os.waitpid(pid, os.WNOHANG)
                if wpid == pid:
                    status = st
                    reaped = True
                    break
                time.sleep(0.01)
            assert status is not None and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, (
                f"[{mode}] child failed status={status}"
            )
            assert live_line == "LIVE:Ok(0)", f"[{mode}] expected LIVE:Ok(0), got {live_line!r}"
            assert dead_line == "DEAD:Err(os=Some(5))", f"[{mode}] expected DEAD:Err(os=Some(5)), got {dead_line!r}"
            print(f"R1_OK[{mode}] {src_line} {live_line} {dead_line}")
        finally:
            for fd in (ctrl_out_fd, ctrl_in_fd, master, pipe_w):
                if fd >= 0:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
            if not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
                try:
                    os.waitpid(pid, 0)
                except OSError:
                    pass

run_mode("slave")
run_mode("dev_tty")
"#;

const R2_PYTHON_HARNESS: &str = r#"
import fcntl, os, select, signal, sys, tempfile, termios, time

exe, test_name = sys.argv[1], sys.argv[2]

def read_line_bounded(fd: int, buf: bytearray, pid: int, log_path: str, timeout: float = 10.0) -> str:
    deadline = time.monotonic() + timeout
    while True:
        nl = buf.find(b"\n")
        if nl >= 0:
            line = bytes(buf[:nl]).decode("utf-8", "replace").strip()
            del buf[: nl + 1]
            return line
        if time.monotonic() >= deadline:
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"timed out waiting for R2 control line; child_log={child_log!r}")
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                chunk = os.read(fd, 4096)
                if chunk:
                    buf.extend(chunk)
                    continue
            except BlockingIOError:
                pass
        wpid, st = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            try:
                chunk = os.read(fd, 4096)
                if chunk:
                    buf.extend(chunk)
                    nl = buf.find(b"\n")
                    if nl >= 0:
                        line = bytes(buf[:nl]).decode("utf-8", "replace").strip()
                        del buf[: nl + 1]
                        return line
            except BlockingIOError:
                pass
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"R2 child exited early status={st}; buf={bytes(buf)!r}; child_log={child_log!r}")

def wait_child(pid: int, log_path: str) -> int:
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        wpid, st = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            return st
        time.sleep(0.01)
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        pass
    os.waitpid(pid, 0)
    child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
    raise AssertionError(f"R2 child timed out; child_log={child_log!r}")

def run_simple(mode: str, expected: str):
    with tempfile.TemporaryDirectory(prefix=f"r2-{mode}-") as tmp:
        fifo_out = os.path.join(tmp, "out.fifo")
        log_path = os.path.join(tmp, "child.log")
        os.mkfifo(fifo_out)
        ctrl_out_fd = os.open(fifo_out, os.O_RDWR | os.O_NONBLOCK)
        log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
        master_a = slave_a = master_b = slave_b = pipe_r = pipe_w = -1
        slave_a_name = None
        if mode == "stdin_pty":
            master_a, slave_a = os.openpty()
        elif mode == "piped_controlling_tty":
            master_b, slave_b = os.openpty()
            pipe_r, pipe_w = os.pipe()
        elif mode == "headless":
            pipe_r, pipe_w = os.pipe()
        elif mode == "mismatch_readonly_stdin":
            master_a, slave_a = os.openpty()
            master_b, slave_b = os.openpty()
            slave_a_name = os.ttyname(slave_a)
        env = dict(os.environ)
        env["EDITXR_TERM_WATCH_TEST_CHILD"] = f"r2:{mode}"
        env["EDITXR_TERM_WATCH_CTRL_OUT"] = fifo_out
        pid = os.fork()
        if pid == 0:
            try:
                os.close(ctrl_out_fd)
                for fd in (master_a, master_b, pipe_w):
                    if fd >= 0:
                        os.close(fd)
                signal.signal(signal.SIGHUP, signal.SIG_IGN)
                os.setsid()
                if mode == "stdin_pty":
                    fcntl.ioctl(slave_a, termios.TIOCSCTTY, 0)
                    os.dup2(slave_a, 0)
                    if slave_a > 2:
                        os.close(slave_a)
                elif mode == "piped_controlling_tty":
                    fcntl.ioctl(slave_b, termios.TIOCSCTTY, 0)
                    os.dup2(pipe_r, 0)
                    os.set_inheritable(slave_b, True)
                elif mode == "headless":
                    os.dup2(pipe_r, 0)
                elif mode == "mismatch_readonly_stdin":
                    # Controlling tty is PTY B, while stdin is read-only PTY A.
                    fcntl.ioctl(slave_b, termios.TIOCSCTTY, 0)
                    ro_a = os.open(slave_a_name, os.O_RDONLY | os.O_NOCTTY)
                    os.dup2(ro_a, 0)
                    if ro_a > 2:
                        os.close(ro_a)
                    if slave_a > 2:
                        os.close(slave_a)
                    os.set_inheritable(slave_b, True)
                os.dup2(log_fd, 1)
                os.dup2(log_fd, 2)
                for fd in (pipe_r, log_fd):
                    if fd > 2:
                        os.close(fd)
                os.execve(exe, [exe, test_name, "--exact", "--nocapture"], env)
            except BaseException as exc:
                os.write(2, f"r2 child failed: {exc}\n".encode())
                os._exit(125)
        os.close(log_fd)
        for fd in (slave_a, slave_b, pipe_r):
            if fd >= 0:
                os.close(fd)
        buf = bytearray()
        reaped = False
        try:
            got = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            st = wait_child(pid, log_path)
            reaped = True
            assert os.WIFEXITED(st) and os.WEXITSTATUS(st) == 0, f"[{mode}] status={st}"
            assert got == expected, f"[{mode}] expected {expected!r}, got {got!r}"
            print(f"R2_OK[{mode}] {got}")
        finally:
            for fd in (ctrl_out_fd, master_a, master_b, pipe_w):
                if fd >= 0:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
            if not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
                try:
                    os.waitpid(pid, 0)
                except OSError:
                    pass

def run_mismatch_writable():
    with tempfile.TemporaryDirectory(prefix="r2-mismatch-rw-") as tmp:
        fifo_out = os.path.join(tmp, "out.fifo")
        fifo_in = os.path.join(tmp, "in.fifo")
        log_path = os.path.join(tmp, "child.log")
        os.mkfifo(fifo_out)
        os.mkfifo(fifo_in)
        ctrl_out_fd = os.open(fifo_out, os.O_RDWR | os.O_NONBLOCK)
        ctrl_in_fd = os.open(fifo_in, os.O_RDWR | os.O_NONBLOCK)
        log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
        master_a, slave_a = os.openpty()
        master_b, slave_b = os.openpty()
        env = dict(os.environ)
        env["EDITXR_TERM_WATCH_TEST_CHILD"] = "r2:mismatch_writable_stdin"
        env["EDITXR_TERM_WATCH_CTRL_OUT"] = fifo_out
        env["EDITXR_TERM_WATCH_CTRL_IN"] = fifo_in
        pid = os.fork()
        if pid == 0:
            try:
                os.close(ctrl_out_fd)
                os.close(ctrl_in_fd)
                os.close(master_a)
                os.close(master_b)
                signal.signal(signal.SIGHUP, signal.SIG_IGN)
                os.setsid()
                # Controlling tty is PTY B, while stdin is writable PTY A.
                fcntl.ioctl(slave_b, termios.TIOCSCTTY, 0)
                os.dup2(slave_a, 0)
                os.dup2(log_fd, 1)
                os.dup2(log_fd, 2)
                if slave_a > 2:
                    os.close(slave_a)
                os.set_inheritable(slave_b, True)
                if log_fd > 2:
                    os.close(log_fd)
                os.execve(exe, [exe, test_name, "--exact", "--nocapture"], env)
            except BaseException as exc:
                os.write(2, f"r2 mismatch child failed: {exc}\n".encode())
                os._exit(125)
        os.close(log_fd)
        os.close(slave_a)
        os.close(slave_b)
        buf = bytearray()
        reaped = False
        try:
            sel = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            assert sel == "SELECTED:Stdin", f"expected SELECTED:Stdin, got {sel!r}"
            # Closing controlling PTY B must NOT make stdin PTY A dead.
            os.close(master_b)
            master_b = -1
            os.write(ctrl_in_fd, b"TTY_CLOSED\n")
            after_tty = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            assert after_tty == "AFTER_TTY_CLOSE:Ok(0)", f"unexpected {after_tty!r}"
            # Closing stdin PTY A MUST now yield EIO (os=5).
            os.close(master_a)
            master_a = -1
            os.write(ctrl_in_fd, b"STDIN_CLOSED\n")
            after_stdin = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
            assert after_stdin == "AFTER_STDIN_CLOSE:Err(os=Some(5))", f"unexpected {after_stdin!r}"
            st = wait_child(pid, log_path)
            reaped = True
            assert os.WIFEXITED(st) and os.WEXITSTATUS(st) == 0, f"mismatch status={st}"
            print(f"R2_OK[mismatch_writable_stdin] {sel} {after_tty} {after_stdin}")
        finally:
            for fd in (ctrl_out_fd, ctrl_in_fd, master_a, master_b):
                if fd >= 0:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
            if not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
                try:
                    os.waitpid(pid, 0)
                except OSError:
                    pass

run_simple("stdin_pty", "SELECTED:Stdin")
run_simple("piped_controlling_tty", "SELECTED:ControllingTty")
run_simple("headless", "SELECTED:None")
run_simple("mismatch_readonly_stdin", "SELECTED:None")
run_mismatch_writable()
"#;

// mutant: change probe_file in terminal_watch.rs to return Ok(0) unconditionally (or write a byte) -> dead PTY fails to return Err(os=Some(5)) or live master observes emitted bytes.
// traceability: untraced - term-eof1 R1 (#1323) production File::write(&[]) returns Ok(0) live with zero bytes emitted and EIO (raw OS error 5) dead on both writable slave and read-write /dev/tty, outside the v1 feature manifest.
#[test]
fn r1_production_probe_file_live_ok_zero_and_dead_eio_on_slave_and_dev_tty() {
    if let Ok(val) = std::env::var(CHILD_ENV_KEY) {
        if let Some(mode) = val.strip_prefix("r1:") {
            run_r1_child(mode);
            return;
        }
    }
    let exe = std::env::current_exe().expect("current test binary");
    let output = Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(R1_PYTHON_HARNESS)
        .arg(&exe)
        .arg("terminal_watch::tests::r1_production_probe_file_live_ok_zero_and_dead_eio_on_slave_and_dev_tty")
        .output()
        .expect("run R1 premise harness");
    assert!(
        output.status.success(),
        "R1 production probe test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("R1_OK[slave]"),
        "missing slave OK: {stdout}"
    );
    assert!(
        stdout.contains("R1_OK[dev_tty]"),
        "missing dev_tty OK: {stdout}"
    );
}

// mutant: fall back to /dev/tty when stdin_is_terminal is true and stdin probe fails (EBADF), or prefer /dev/tty over stdin -> mismatched readonly stdin silently watches PTY B or mismatched writable stdin watches PTY B instead of PTY A.
// traceability: untraced - term-eof1 R2 (#1323) probe handle selection across stdin-PTY, piped-stdin/controlling-tty, headless, and mismatched stdin/controlling-tty configurations, outside the v1 feature manifest.
#[test]
fn r2_handle_selection_covers_stdin_piped_headless_readonly_and_mismatched_tty() {
    if let Ok(val) = std::env::var(CHILD_ENV_KEY) {
        if let Some(mode) = val.strip_prefix("r2:") {
            run_r2_child(mode);
            return;
        }
    }

    // Unit-level verification of the selection seam and non-EIO error classification.
    let mut dev_tty_opened = false;
    let selected = select_probe_handle_with(
        true,
        || File::open("/dev/null"),
        || {
            dev_tty_opened = true;
            OpenOptions::new().read(true).write(true).open("/dev/null")
        },
        |file| probe_file(file).is_ok(),
    );
    assert!(
        selected.is_none(),
        "read-only stdin returning EBADF must not be selected"
    );
    assert!(
        !dev_tty_opened,
        "when stdin is a terminal, selection must not fall back to a possibly unrelated /dev/tty"
    );

    assert_eq!(classify_probe(Ok(0)), ProbeOutcome::Alive);
    assert_eq!(
        classify_probe(Err(io::Error::from_raw_os_error(5))),
        ProbeOutcome::Eio
    );
    assert_eq!(
        classify_probe(Err(io::Error::from_raw_os_error(9))),
        ProbeOutcome::OtherError(Some(9))
    );
    assert_eq!(
        classify_probe(Err(io::Error::from_raw_os_error(4))),
        ProbeOutcome::OtherError(Some(4))
    );
    assert_eq!(
        classify_probe(Err(io::Error::from_raw_os_error(11))),
        ProbeOutcome::OtherError(Some(11))
    );

    let exe = std::env::current_exe().expect("current test binary");
    let output = Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(R2_PYTHON_HARNESS)
        .arg(&exe)
        .arg("terminal_watch::tests::r2_handle_selection_covers_stdin_piped_headless_readonly_and_mismatched_tty")
        .output()
        .expect("run R2 selection harness");
    assert!(
        output.status.success(),
        "R2 selection harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for label in [
        "R2_OK[stdin_pty]",
        "R2_OK[piped_controlling_tty]",
        "R2_OK[headless]",
        "R2_OK[mismatch_readonly_stdin]",
        "R2_OK[mismatch_writable_stdin]",
    ] {
        assert!(stdout.contains(label), "missing {label} in:\n{stdout}");
    }
}

// mutant: set CONSECUTIVE_EIO_STRIKES to 1 or omit resetting consecutive_eio on Alive/OtherError in run_watch_loop -> declares loss on probe 1 or probe 3 instead of probe 4 (or on probe 3 instead of probe 8).
// traceability: untraced - term-eof1 R3 (#1323) two-strike EIO detection with reset on Alive/EBADF/EINTR/EAGAIN using fake clock and prompt watcher stop before RecoveryWorker drop, outside the v1 feature manifest.
#[test]
fn r3_two_consecutive_eio_strikes_reset_on_other_results_and_prompt_stop_joins() {
    assert_eq!(PROBE_PERIOD, Duration::from_millis(250));
    assert_eq!(RECOVERY_DRAIN_DEADLINE, Duration::from_secs(2));
    assert_eq!(EXIT_CODE_TERMINAL_LOST, 129);

    // Scenario: EIO, Alive, EIO, EIO -> terminal loss declared only after probes 3 and 4.
    let mut seq = VecDeque::from([
        ProbeOutcome::Eio,
        ProbeOutcome::Alive,
        ProbeOutcome::Eio,
        ProbeOutcome::Eio,
    ]);
    let mut waits = Vec::new();
    let mut exit_codes = Vec::new();
    let base_now = Instant::now();
    let unavailable = RecoveryWorker::unavailable_for_test();
    let result = run_watch_loop(
        PROBE_PERIOD,
        RECOVERY_DRAIN_DEADLINE,
        |period| {
            waits.push(period);
            false
        },
        || seq.pop_front().expect("probe outcome"),
        || base_now,
        unavailable.handle(),
        |code| exit_codes.push(code),
    );
    assert_eq!(
        result,
        WatchExit::TerminalLost {
            probes_run: 4,
            drain: DrainOutcome::Unavailable,
            exit_code: 129,
        }
    );
    assert_eq!(waits, vec![PROBE_PERIOD; 4]);
    assert_eq!(exit_codes, vec![129]);

    // Non-EIO errors (EBADF=9, EINTR=4, EAGAIN=11) also reset the strike count.
    let mut err_seq = VecDeque::from([
        ProbeOutcome::Eio,
        ProbeOutcome::OtherError(Some(9)),
        ProbeOutcome::Eio,
        ProbeOutcome::OtherError(Some(4)),
        ProbeOutcome::Eio,
        ProbeOutcome::OtherError(Some(11)),
        ProbeOutcome::Eio,
        ProbeOutcome::Eio,
    ]);
    let mut err_exit_codes = Vec::new();
    let err_result = run_watch_loop(
        PROBE_PERIOD,
        RECOVERY_DRAIN_DEADLINE,
        |_| false,
        || err_seq.pop_front().expect("error sequence outcome"),
        || base_now,
        unavailable.handle(),
        |code| err_exit_codes.push(code),
    );
    assert_eq!(
        err_result,
        WatchExit::TerminalLost {
            probes_run: 8,
            drain: DrainOutcome::Unavailable,
            exit_code: 129,
        }
    );
    assert_eq!(err_exit_codes, vec![129]);

    // Healthy shutdown stops the real watcher thread promptly and releases its sender
    // so RecoveryWorker::drop never deadlocks.
    let worker = RecoveryWorker::spawn();
    let devnull = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .expect("open /dev/null");
    let mut watch =
        TerminalWatch::spawn_with_file(devnull, worker.handle()).expect("spawn watcher");
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let shutdown = thread::spawn(move || {
        watch.stop();
        drop(worker);
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("watcher stop + RecoveryWorker drop must finish promptly without deadlock");
    shutdown.join().expect("shutdown thread");
}

fn r4_test_header(doc: PathBuf, rev: u64) -> RecoveryEnvelopeHeader {
    RecoveryEnvelopeHeader {
        session_id: "r4-session".into(),
        editor_version: "test".into(),
        schema_version: editxr_fs::CURRENT_SCHEMA_VERSION,
        canonical_path: doc,
        buffer_revision: rev,
        saved_revision: 0,
        base_disk_len: 0,
        base_disk_modified_secs: None,
        base_disk_checksum: None,
        base_disk_sha256: None,
        payload_bytes: 0,
        payload_checksum: String::new(),
        timestamp_ms: 0,
    }
}

// mutant: skip calling recovery.drain_until before on_dead or fail to call on_dead(129) when drain_until returns TimedOut/Unavailable -> queued writes are not flushed or full/stalled/unavailable worker prevents exit 129.
// traceability: untraced - term-eof1 R4/R5 (#1323) quiet exit 129 drains queued recovery writes before deadline and still exits 129 on full/stalled/unavailable recovery without misreporting timeout as success, outside the v1 feature manifest.
#[test]
fn r4_quiet_exit_129_drains_queued_writes_and_exits_on_full_stalled_or_unavailable_recovery() {
    // 1. Two queued writes complete before the 2 s deadline and on_dead receives 129.
    let dir = ScratchDir::new("r4-quiet-exit");
    let rec1 = dir.path().join("w1.exr");
    let rec2 = dir.path().join("w2.exr");
    let doc = dir.path().join("doc.md");

    let worker = RecoveryWorker::spawn();
    assert!(
        worker
            .try_submit(RecoveryJob::Write {
                path: rec1.clone(),
                header: Box::new(r4_test_header(doc.clone(), 1)),
                rope: DocumentRope::from_bytes(b"first").expect("first rope"),
            })
            .is_ok(),
        "submit w1"
    );
    assert!(
        worker
            .try_submit(RecoveryJob::Write {
                path: rec2.clone(),
                header: Box::new(r4_test_header(doc, 2)),
                rope: DocumentRope::from_bytes(b"second").expect("second rope"),
            })
            .is_ok(),
        "submit w2"
    );

    let mut codes = Vec::new();
    let res = run_watch_loop(
        PROBE_PERIOD,
        RECOVERY_DRAIN_DEADLINE,
        |_| false,
        || ProbeOutcome::Eio,
        Instant::now,
        worker.handle(),
        |code| codes.push(code),
    );
    assert_eq!(
        res,
        WatchExit::TerminalLost {
            probes_run: 2,
            drain: DrainOutcome::Completed,
            exit_code: 129,
        }
    );
    assert_eq!(codes, vec![129]);
    assert_eq!(
        read_recovery_envelope(&rec1).expect("w1 flushed").payload,
        b"first"
    );
    assert_eq!(
        read_recovery_envelope(&rec2).expect("w2 flushed").payload,
        b"second"
    );
    drop(worker);

    // 2. Full recovery queue + stalled worker: exits 129 by the shared deadline and
    // reports TimedOut (never misreported as Completed).
    let (tx, _stalled_rx) = mpsc::sync_channel::<RecoveryJob>(2);
    assert!(
        tx.try_send(RecoveryJob::Delete(PathBuf::from("slot-1")))
            .is_ok(),
        "fill 1"
    );
    assert!(
        tx.try_send(RecoveryJob::Delete(PathBuf::from("slot-2")))
            .is_ok(),
        "fill 2"
    );
    let full_handle = RecoveryHandle::from_sender_for_test(Some(tx));
    let budget = Duration::from_millis(80);
    let started = Instant::now();
    let mut stalled_codes = Vec::new();
    let stalled_res = run_watch_loop(
        PROBE_PERIOD,
        budget,
        |_| false,
        || ProbeOutcome::Eio,
        Instant::now,
        full_handle,
        |code| stalled_codes.push(code),
    );
    let elapsed = started.elapsed();
    assert_eq!(
        stalled_res,
        WatchExit::TerminalLost {
            probes_run: 2,
            drain: DrainOutcome::TimedOut,
            exit_code: 129,
        }
    );
    assert_eq!(stalled_codes, vec![129]);
    assert!(elapsed >= budget, "must allow full budget ({elapsed:?})");
    assert!(
        elapsed < Duration::from_secs(10),
        "must exit promptly after deadline ({elapsed:?})"
    );
}

fn run_r8_child(mode: &str) {
    let ctrl_out_path = std::env::var("EDITXR_TERM_WATCH_CTRL_OUT").expect("ctrl_out env");
    let mut out = OpenOptions::new()
        .write(true)
        .open(&ctrl_out_path)
        .expect("open ctrl_out");
    let worker = RecoveryWorker::spawn();
    match mode {
        "piped_controlling_tty" => {
            let _watch = TerminalWatch::start(worker.handle())
                .expect("TerminalWatch::start must succeed for piped stdin + controlling /dev/tty");
            writeln!(out, "WATCH_STARTED").expect("write started");
            out.flush().expect("flush started");
            // Park cleanly while the watchdog monitors /dev/tty and calls std::process::exit(129)
            // after master closure (bounded safety ceiling so an orphaned test child cannot linger).
            thread::sleep(Duration::from_secs(15));
            writeln!(out, "WATCH_DID_NOT_EXIT").expect("write timeout");
            out.flush().expect("flush timeout");
            std::process::exit(99);
        }
        "headless" => {
            let watch = TerminalWatch::start(worker.handle());
            assert!(
                watch.is_none(),
                "headless nonterminal stdin without controlling tty must start no watcher"
            );
            writeln!(out, "HEADLESS_NONE").expect("write headless");
            out.flush().expect("flush headless");
        }
        other => panic!("unexpected R8 child mode: {other}"),
    }
}

const R8_WATCHDOG_HARNESS: &str = r#"
import fcntl, os, select, signal, sys, tempfile, termios, time

exe, test_name = sys.argv[1], sys.argv[2]

def read_line_bounded(fd: int, buf: bytearray, pid: int, log_path: str, timeout: float = 10.0) -> str:
    deadline = time.monotonic() + timeout
    while True:
        nl = buf.find(b"\n")
        if nl >= 0:
            line = bytes(buf[:nl]).decode("utf-8", "replace").strip()
            del buf[: nl + 1]
            return line
        if time.monotonic() >= deadline:
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"timed out waiting for R8 control line; child_log={child_log!r}")
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            try:
                chunk = os.read(fd, 4096)
                if chunk:
                    buf.extend(chunk)
                    continue
            except BlockingIOError:
                pass
        wpid, st = os.waitpid(pid, os.WNOHANG)
        if wpid == pid:
            child_log = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
            raise AssertionError(f"R8 child exited early status={st}; child_log={child_log!r}")

# 1. Piped stdin + controlling /dev/tty: stays healthy for 1.0 s, then exits 129 on master close.
with tempfile.TemporaryDirectory(prefix="r8-piped-") as tmp:
    fifo_out = os.path.join(tmp, "out.fifo")
    log_path = os.path.join(tmp, "child.log")
    os.mkfifo(fifo_out)
    ctrl_out_fd = os.open(fifo_out, os.O_RDWR | os.O_NONBLOCK)
    log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
    master, slave = os.openpty()
    pipe_r, pipe_w = os.pipe()
    env = dict(os.environ)
    env["EDITXR_TERM_WATCH_TEST_CHILD"] = "r8:piped_controlling_tty"
    env["EDITXR_TERM_WATCH_CTRL_OUT"] = fifo_out
    pid = os.fork()
    if pid == 0:
        try:
            os.close(ctrl_out_fd)
            os.close(master)
            os.close(pipe_w)
            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            os.dup2(pipe_r, 0)
            os.dup2(log_fd, 1)
            os.dup2(log_fd, 2)
            os.set_inheritable(slave, True)
            for fd in (pipe_r, log_fd):
                if fd > 2:
                    os.close(fd)
            os.execve(exe, [exe, test_name, "--exact", "--nocapture"], env)
        except BaseException as exc:
            os.write(2, f"r8 piped child failed: {exc}\n".encode())
            os._exit(125)
    os.close(slave)
    os.close(log_fd)
    os.close(pipe_r)
    buf = bytearray()
    reaped = False
    try:
        started = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
        assert started == "WATCH_STARTED", f"unexpected: {started!r}"
        # Healthy controlling /dev/tty must remain alive across multiple 250 ms probe periods.
        healthy_end = time.monotonic() + 1.0
        while time.monotonic() < healthy_end:
            wpid, st = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                reaped = True
                raise AssertionError(f"piped/dev-tty watchdog exited while healthy: status={st}")
            time.sleep(0.05)
        t0 = time.monotonic()
        os.close(master)
        master = -1
        deadline = time.monotonic() + 5.0
        status = None
        while time.monotonic() < deadline:
            wpid, st = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                status = st
                reaped = True
                break
            time.sleep(0.01)
        elapsed = time.monotonic() - t0
        assert status is not None, f"piped/dev-tty watchdog did not exit within 5.0s ({elapsed:.2f}s)"
        assert os.WIFEXITED(status), f"expected WIFEXITED(129), got raw_status={status}"
        assert os.WEXITSTATUS(status) == 129, f"expected status 129, got {os.WEXITSTATUS(status)}"
        print(f"R8_WATCH_OK[piped_controlling_tty] code=129 elapsed={elapsed:.3f}s")
    finally:
        for fd in (ctrl_out_fd, master, pipe_w):
            if fd >= 0:
                try:
                    os.close(fd)
                except OSError:
                    pass
        if not reaped:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                os.waitpid(pid, 0)
            except OSError:
                pass

# 2. Headless (piped stdin, no controlling tty): starts no watcher and exits 0.
with tempfile.TemporaryDirectory(prefix="r8-headless-") as tmp:
    fifo_out = os.path.join(tmp, "out.fifo")
    log_path = os.path.join(tmp, "child.log")
    os.mkfifo(fifo_out)
    ctrl_out_fd = os.open(fifo_out, os.O_RDWR | os.O_NONBLOCK)
    log_fd = os.open(log_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
    pipe_r, pipe_w = os.pipe()
    env = dict(os.environ)
    env["EDITXR_TERM_WATCH_TEST_CHILD"] = "r8:headless"
    env["EDITXR_TERM_WATCH_CTRL_OUT"] = fifo_out
    pid = os.fork()
    if pid == 0:
        try:
            os.close(ctrl_out_fd)
            os.close(pipe_w)
            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            os.setsid()
            os.dup2(pipe_r, 0)
            os.dup2(log_fd, 1)
            os.dup2(log_fd, 2)
            for fd in (pipe_r, log_fd):
                if fd > 2:
                    os.close(fd)
            os.execve(exe, [exe, test_name, "--exact", "--nocapture"], env)
        except BaseException as exc:
            os.write(2, f"r8 headless child failed: {exc}\n".encode())
            os._exit(125)
    os.close(log_fd)
    os.close(pipe_r)
    buf = bytearray()
    reaped = False
    try:
        got = read_line_bounded(ctrl_out_fd, buf, pid, log_path)
        assert got == "HEADLESS_NONE", f"unexpected: {got!r}"
        deadline = time.monotonic() + 5.0
        status = None
        while time.monotonic() < deadline:
            wpid, st = os.waitpid(pid, os.WNOHANG)
            if wpid == pid:
                status = st
                reaped = True
                break
            time.sleep(0.01)
        assert status is not None and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, (
            f"headless child failed status={status}"
        )
        print("R8_WATCH_OK[headless] None code=0")
    finally:
        for fd in (ctrl_out_fd, pipe_w):
            if fd >= 0:
                try:
                    os.close(fd)
                except OSError:
                    pass
        if not reaped:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                os.waitpid(pid, 0)
            except OSError:
                pass
"#;

// mutant: skip /dev/tty selection in select_probe_handle or treat healthy /dev/tty as dead -> piped controlling-/dev/tty child fails to start watcher, exits early while healthy, or fails to exit 129 on master closure.
// traceability: untraced - term-eof1 R8 (#1323) production TerminalWatch::start stays healthy on piped-stdin controlling-/dev/tty, exits 129 after master closure, and starts no watcher when headless, outside the v1 feature manifest.
#[test]
fn r8_piped_stdin_controlling_tty_watchdog_stays_healthy_and_exits_129_on_loss() {
    if let Ok(val) = std::env::var(CHILD_ENV_KEY) {
        if let Some(mode) = val.strip_prefix("r8:") {
            run_r8_child(mode);
            return;
        }
    }
    let exe = std::env::current_exe().expect("current test binary");
    let output = Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(R8_WATCHDOG_HARNESS)
        .arg(&exe)
        .arg("terminal_watch::tests::r8_piped_stdin_controlling_tty_watchdog_stays_healthy_and_exits_129_on_loss")
        .output()
        .expect("run R8 watchdog harness");
    assert!(
        output.status.success(),
        "R8 watchdog harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("R8_WATCH_OK[piped_controlling_tty] code=129"),
        "missing piped_controlling_tty OK: {stdout}"
    );
    assert!(
        stdout.contains("R8_WATCH_OK[headless] None code=0"),
        "missing headless OK: {stdout}"
    );
}
