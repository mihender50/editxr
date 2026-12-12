#!/usr/bin/env python3
"""A scripted pty for the reach witnesses (editxr #240).

Not a check by itself. check_dirty_exit.py, check_context_menu.py,
check_status_bar.py and check_encoding_preservation.py import it.

What it gives them: spawn a program on a real pty, send one atomic input at a
time, replay the output into a cell grid, and read the exit status of the
process itself. The cell replay is check_line_numbers.Screen, which rejects any
terminal output it cannot model instead of guessing.

A program that is not the shipped binary can be spawned the same way. That is
how each check proves it can fail: the check runs against a stub that behaves
wrongly, and the verdict must be a failure.
"""

from __future__ import annotations

import argparse
import copy
import errno
import fcntl
import os
import pty
import re
import select
import signal
import struct
import sys
import termios
import threading
import time
from pathlib import Path

from check_line_numbers import COLS, ROWS, InstrumentError, Screen
from deadline_scale import load_scale

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target" / "release" / "editxr"
PENDING_ESCAPE_TIMEOUT = 5.0
# Quiet window after a key before a send returns early (editxr #708). The editor wakes at least every 100 ms
# (IDLE_POLL), so the window stays above one wake plus a repaint.
QUIET_SETTLE = 0.15
# Quiet window after a program's first output before start() returns early; wider than a key's, since a
# launch can paint in more than one step.
START_QUIET = 0.4

KEYS = {
    "up": b"\x1b[A", "down": b"\x1b[B", "right": b"\x1b[C", "left": b"\x1b[D",
    "home": b"\x1b[H", "end": b"\x1b[F", "enter": b"\r", "esc": b"\x1b",
    "backspace": b"\x7f", "tab": b"\t",
}

# Kitty keyboard-protocol probes the child may write; answer so CSI-u keys work on a pty.
_KEYBOARD_PUSH = b"\x1b[>1u"
_KEYBOARD_QUERY = b"\x1b[?u"
_DEVICE_QUERY = b"\x1b[c"
_ACK_FLAGS = b"\x1b[?1u"
_ACK_DEVICE = b"\x1b[?1;2c"


def key(name: str) -> bytes:
    """One named key as the bytes a terminal sends. ctrl+x and single glyphs too."""
    if name in KEYS:
        return KEYS[name]
    if name.startswith("ctrl+") and len(name) == 6:
        return bytes([ord(name[5]) & 0x1F])
    if len(name) == 1:
        return name.encode()
    raise ValueError(f"unknown key {name!r}")


def mouse(button: int, row: int, col: int) -> list[bytes]:
    """SGR mouse press and release at a 0-based screen cell. Button 0 left, 2 right."""
    return [
        f"\x1b[<{button};{col + 1};{row + 1}M".encode(),
        f"\x1b[<{button};{col + 1};{row + 1}m".encode(),
    ]


_PARTIAL_ESCAPE_TAIL = re.compile(rb"\x1b(?:\[[0-9;:?<>=! ]*|\][^\x07\x1b]*|[()O_]?)$")


def _utf8_complete_prefix(raw: bytes) -> bytes:
    for back in range(1, 4):
        if len(raw) < back:
            break
        byte = raw[-back]
        if byte >= 0xC0:
            need = 2 if byte < 0xE0 else 3 if byte < 0xF0 else 4
            if need > back:
                raw = raw[:-back]
            break
        if byte < 0x80:
            break
    return raw


def complete_prefix(raw: bytes) -> bytes:
    """`raw` without a trailing escape sequence or UTF-8 character that a read cut in half.

    A read can end inside a sequence the child is still writing. The remainder
    arrives with the next read, so the cut tail is not an unmodelled sequence.
    Trade-off: a sequence the child never finishes is also hidden at the very end
    of the stream. check_reflow.py --selftest pins this function's behaviour.
    """
    tail = _PARTIAL_ESCAPE_TAIL.search(raw)
    if tail:
        raw = raw[:tail.start()]
    return _utf8_complete_prefix(raw)


class Run:
    """One program on one pty. Use as a context manager so the child never leaks."""

    def __init__(self, argv: list[str], rows: int = ROWS, cols: int = COLS,
                 env_overrides: dict[str, str | None] | None = None,
                 cwd: str | None = None) -> None:
        self.rows, self.cols = rows, cols
        self.raw = bytearray()
        self._base: Screen | None = None
        self.status: int | None = None
        self._closed = False
        self._deadline: float | None = None
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        pid = os.fork()
        if pid == 0:
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            for fd in (0, 1, 2):
                os.dup2(slave, fd)
            if slave > 2:
                os.close(slave)
            os.close(master)
            # A harness started in the background (`cmd &`, nohup, a job runner) inherits
            # SIGINT and SIGQUIT as ignored, and an ignored signal stays ignored across
            # exec: the child (and any shell it runs) can then never trap a ^C typed on
            # this pty. Witnessed programs get the default dispositions a real terminal
            # session gives them (editxr T7: copilot spawn interrupt failed only when the
            # battery ran in the background).
            for ignored in (signal.SIGINT, signal.SIGQUIT):
                signal.signal(ignored, signal.SIG_DFL)
            env = dict(os.environ, TERM="xterm-256color")
            # COLORTERM is dropped too: a developer shell that exports truecolor made the
            # A13 repaint bound fail (3867 B against 700 B) on every head; a row that needs
            # truecolor sets it through env_overrides, which is applied after this.
            for name in ("EDITXR_GRAPHICS", "EDITXR_KITTY_KEYBOARD", "KITTY_WINDOW_ID", "TMUX", "STY", "COLORTERM"):
                env.pop(name, None)
            for name, value in (env_overrides or {}).items():
                if value is None:
                    env.pop(name, None)  # None removes an ambient variable, so a default arm is truly default
                else:
                    env[name] = value
            try:
                if cwd is not None:
                    os.chdir(cwd)
                os.execve(argv[0], argv, env)
            finally:
                os._exit(127)
        os.close(slave)
        self.pid, self.master = pid, master

    def __enter__(self) -> "Run":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def _keyboard_protocol_replies(self, chunk: bytes) -> None:
        """Simulate a terminal that supports progressive keyboard enhancement."""
        if self.reap() is not None:
            return
        try:
            if _KEYBOARD_PUSH in chunk or _KEYBOARD_QUERY in chunk:
                os.write(self.master, _ACK_FLAGS)
            if _DEVICE_QUERY in chunk:
                os.write(self.master, _ACK_DEVICE)
        except OSError:
            pass

    def drain(self, window: float, deadline: float | None = None) -> None:
        """Read everything the program writes for `window` seconds."""
        now = time.monotonic()
        until = now + max(0.0, window)
        if deadline is not None:
            until = min(until, deadline)
            self._deadline = deadline
        else:
            self._deadline = until + max(window, PENDING_ESCAPE_TIMEOUT)
        while time.monotonic() < until:
            ready, _, _ = select.select([self.master], [], [], min(0.05, max(0.0, until - time.monotonic())))
            if not ready or time.monotonic() >= until:
                continue
            try:
                chunk = os.read(self.master, 65536)
            except OSError:
                break
            if not chunk:
                break
            self.raw.extend(chunk)
            self._keyboard_protocol_replies(chunk)

    def reap(self) -> int | None:
        """The process's own exit status once it has exited, else None."""
        if self.status is None:
            done, status = os.waitpid(self.pid, os.WNOHANG)
            if done:
                self.status = os.waitstatus_to_exitcode(status)
        return self.status

    def start(self, seconds: float = 1.5) -> None:
        """Let the program start: drain until its first output has gone quiet, never longer than `seconds`.

        The old fixed drain was idle wall time for every launch (editxr #708). Returning needs output to have
        arrived, so a program that has not drawn yet is still waited on for the whole `seconds`, as before.
        A program that never writes is waited on for the full `seconds`.
        """
        quiet = START_QUIET * load_scale()
        if quiet >= seconds:
            self.drain(seconds)
            return
        began = last = time.monotonic()
        size = len(self.raw)
        while time.monotonic() - began < seconds:
            self.drain(min(0.02, max(0.0, seconds - (time.monotonic() - began))))
            if self.reap() is not None:
                return
            if len(self.raw) != size:
                size, last = len(self.raw), time.monotonic()
            elif size and time.monotonic() - last >= quiet:
                return

    def wait_for(self, text: str, timeout: float = 10.0) -> bool:
        """Drain until `text` is on the modelled screen. False if it never shows.

        A fixed start delay races a slow start: a key sent before the first frame
        can be lost. The first frame is drawn after the program is in raw mode.
        """
        until = time.monotonic() + timeout
        self._deadline = until
        if any(text in line for line in self.rows_text(deadline=until)):
            return True
        while time.monotonic() < until:
            remaining = until - time.monotonic()
            if remaining <= 0:
                break
            self.drain(min(0.1, remaining), deadline=until)
            if any(text in line for line in self.rows_text(deadline=until)):
                return True
            if self.reap() is not None:
                # The program has exited and everything it wrote has been read: the text can no longer
                # appear, so the answer is final now rather than at the deadline (editxr #708).
                self.drain(0.0, deadline=until)
                return any(text in line for line in self.rows_text(deadline=until))
        return False

    def settle_quiet(self, cap: float) -> None:
        """Drain until the program has been silent for the load-scaled quiet window, never longer than `cap`.

        A fixed `drain(cap)` after every key is idle wall time on a program that answers in milliseconds
        (editxr #708). The quiet window is QUIET_SETTLE seconds times the load scale the battery's other
        deadlines use; it restarts at every byte the program writes and starts at the write of the key.
        `cap` is the old fixed wait and stays the upper bound. A program that stays silent is therefore
        waited on for one quiet window, not for `cap`: the editor answers a key within one wake (IDLE_POLL,
        100 ms) plus a repaint, and the window is longer than that. A window that would not fit under `cap`
        (a high load scale, or a short explicit settle) falls back to the old fixed drain.
        """
        quiet = QUIET_SETTLE * load_scale()
        if quiet >= cap:
            self.drain(cap)
            return
        start = last = time.monotonic()
        size = len(self.raw)
        while time.monotonic() - start < cap:
            self.drain(min(0.02, max(0.0, cap - (time.monotonic() - start))))
            if self.reap() is not None:
                return
            if len(self.raw) != size:
                size, last = len(self.raw), time.monotonic()
            elif time.monotonic() - last >= quiet:
                return

    def send(self, data: bytes, settle: float = 0.45) -> None:
        try:
            os.write(self.master, data)
        except OSError as exc:
            if exc.errno != errno.EIO or self.reap() is None:
                raise
        self.settle_quiet(settle)

    def send_all(self, parts: list[bytes], settle: float = 0.45) -> None:
        for part in parts:
            self.send(part, settle)

    def wait_exit(self, timeout: float = 3.0) -> int | None:
        # The editor's exit under machine load takes longer than on an idle host; the deadline scales with the
        # same load factor as every other wait in this file (editxr #1249). It still returns the moment the
        # child exits, so an idle host waits no longer than before.
        until = time.monotonic() + timeout * load_scale()
        self._deadline = until
        if self.reap() is not None:
            remaining = until - time.monotonic()
            if remaining > 0:
                self.drain(min(0.2, remaining), deadline=until)
            return self.status
        while time.monotonic() < until:
            remaining = until - time.monotonic()
            if remaining <= 0:
                break
            self.drain(min(0.05, remaining), deadline=until)
            if time.monotonic() >= until:
                break
            if self.reap() is not None:
                remaining = until - time.monotonic()
                if remaining > 0:
                    self.drain(min(0.2, remaining), deadline=until)
                return self.status
        return self.status

    def resize(self, rows: int, cols: int) -> None:
        """Resize the pty as a terminal does: new window size, then SIGWINCH.

        Cells the child drew stay where they are, clipped or padded to the new
        size; nothing is reflowed for it. The child must repaint what it wants.
        """
        old = self.screen()
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        base = Screen(rows, cols)
        for r in range(min(rows, old.rows)):
            for c in range(min(cols, old.cols)):
                base.grid[r][c] = old.grid[r][c]
        self._base = base
        self.rows, self.cols = rows, cols
        # Keep a sequence a read cut in half: its remainder arrives with the next read.
        self.raw = bytearray(self.raw[len(complete_prefix(bytes(self.raw))):])
        if self.reap() is None:
            os.kill(self.pid, signal.SIGWINCH)

    def screen(self, deadline: float | None = None) -> Screen:
        limit = deadline if deadline is not None else (
            self._deadline if self._deadline is not None else time.monotonic() + PENDING_ESCAPE_TIMEOUT
        )
        while True:
            start = copy.deepcopy(self._base) if self._base is not None else Screen(self.rows, self.cols)
            raw_bytes = bytes(self.raw)
            prefix = _utf8_complete_prefix(raw_bytes)
            screen = start.feed(prefix)
            if (not screen.pending and len(prefix) == len(raw_bytes)) or time.monotonic() >= limit:
                break
            remaining = limit - time.monotonic()
            if remaining <= 0:
                break
            try:
                ready, _, _ = select.select([self.master], [], [], min(0.05, remaining))
            except (OSError, ValueError):
                break
            if not ready or time.monotonic() >= limit:
                continue
            try:
                chunk = os.read(self.master, 65536)
            except OSError:
                break
            if not chunk:
                break
            self.raw.extend(chunk)
            self._keyboard_protocol_replies(chunk)
        screen.require_modelled()
        return screen

    def rows_text(self, deadline: float | None = None) -> list[str]:
        screen = self.screen(deadline=deadline)
        return [screen.line(r) for r in range(self.rows)]

    def close(self) -> None:
        # Idempotent (editxr #1249): a row registers close() as a cleanup closer AND leaves the `with Run` block,
        # so close() runs twice. The first call may have to kill a child that has not exited; its own waitpid
        # then reaps it, and a second waitpid on the same pid is ECHILD. The second call used to raise that
        # at reap(), and the row printed "no verdict" instead of its result.
        if self._closed:
            return
        self._closed = True
        # macOS: close the master BEFORE waiting. A killed child cannot finish exiting while it still has
        # unread output on the pty (closing a tty drains it), so waiting first deadlocks.
        try:
            alive = self.reap() is None
        except ChildProcessError:
            # Somebody else already collected this child: nothing left to kill or wait for. This is the wait
            # in cleanup only; reap() itself stays strict for every other caller (a lost child is a failure).
            alive = False
        try:
            os.close(self.master)
        except OSError:
            pass
        if alive:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            try:
                _, status = os.waitpid(self.pid, 0)
            except ChildProcessError:
                pass
            else:
                # Keep the exit status of the kill: a child that had to be killed did not exit cleanly, so
                # a verdict that asks for status == 0 stays false and the tolerance hides nothing.
                self.status = os.waitstatus_to_exitcode(status)


def program(binary: Path, stub: Path | None, target: Path) -> list[str]:
    """argv for the shipped binary, or for a stub standing in for it."""
    if stub is not None:
        return [sys.executable, str(stub), str(target)]
    return [str(binary), str(target)]


def runnable(binary: Path) -> bool:
    return binary.is_file() and os.access(binary, os.X_OK)


def selftest() -> int:
    checks: list[tuple[str, bool, object, object]] = []

    def expect(label: str, got, want) -> None:
        checks.append((label, got == want, got, want))

    expect("complete_prefix partial CSI", complete_prefix(b"ab\x1b[38;5;"), b"ab")
    expect("complete_prefix partial OSC 52", complete_prefix(b"ab\x1b]52;c"), b"ab")
    expect("complete_prefix partial UTF-8", complete_prefix("é".encode()[:1]), b"")
    expect("complete_prefix complete CSI", complete_prefix(b"ab\x1b[1;2H"), b"ab\x1b[1;2H")

    def make_run(initial: bytes, fd: int, deadline: float | None = None) -> Run:
        run = Run.__new__(Run)
        run.rows, run.cols = ROWS, COLS
        run.raw = bytearray(initial)
        run._base = None
        run.status = 0
        run._deadline = deadline
        run.pid = -1
        run.master = fd
        return run

    def delayed_pipe(tail: bytes, delay: float) -> tuple[int, threading.Thread]:
        r_fd, w_fd = os.pipe()

        def _writer() -> None:
            try:
                time.sleep(delay)
                os.write(w_fd, tail)
            except OSError:
                pass
            finally:
                try:
                    os.close(w_fd)
                except OSError:
                    pass

        worker = threading.Thread(target=_writer, daemon=True)
        worker.start()
        return r_fd, worker

    # PPE-01 / PPE-03: 31-line-numbers 03:30 capture ending [b'\x1b['] completes 50 ms later.
    ln_head = b"\x1b[?2026h\x1b[1;1H1 before\x1b[2;1H2 ![cat](cat.png)\x1b[6;1H3 after\x1b["
    ln_tail = b"7;1H4 tail\x1b[?2026l"
    r_fd, worker = delayed_pipe(ln_tail, 0.05)
    try:
        ln_got = make_run(ln_head, r_fd).screen(deadline=time.monotonic() + 0.3).line(6)
    except InstrumentError as exc:
        ln_got = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.2)
    expect("Run.screen completes 31-line-numbers 03:30 trailing ESC[", ln_got, "4 tail")

    # PPE-01 / PPE-03 / Gherkin: 32-view-toggle 07:14 capture ending [b'\x1b'] completes 50 ms later.
    vt_head = b"\x1b[?2026h\x1b[1;1H\x1b"
    vt_tail = b"[38;5;8m# \x1b[39mHeading\x1b[?2026l"
    r_fd, worker = delayed_pipe(vt_tail, 0.05)
    try:
        vt_got = make_run(vt_head, r_fd).screen(deadline=time.monotonic() + 0.3).line(0)
    except InstrumentError as exc:
        vt_got = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.2)
    expect("Run.screen completes 32-view-toggle 07:14 lone trailing ESC", vt_got, "# Heading")

    # BW1 / #708 controls: quiet-window waits return early on a fast child and still bound a chatty one.
    def bw1_run(code: str) -> Run:
        return Run([sys.executable, "-u", "-c", code], rows=ROWS, cols=COLS)

    real_scale = globals()["load_scale"]
    globals()["load_scale"] = lambda *a, **k: 1.0  # a fixed reading: the control never depends on real load
    try:
        with bw1_run("import sys,time\nsys.stdout.write('hello')\nsys.stdout.flush()\ntime.sleep(30)") as fast:
            began = time.monotonic()
            fast.start(3.0)
            started_in = time.monotonic() - began
            began = time.monotonic()
            fast.send(b"x", 3.0)
            sent_in = time.monotonic() - began
        expect("Run.start returns once the first output went quiet, well before its cap", started_in < 1.5, True)
        expect("Run.send returns after the quiet window, well before its cap", sent_in < 1.0, True)
        with bw1_run("import sys,time\nwhile True:\n    sys.stdout.write('.')\n    sys.stdout.flush()\n    time.sleep(0.02)") as chatty:
            began = time.monotonic()
            chatty.send(b"x", 0.6)
            chatty_in = time.monotonic() - began
        expect("Run.send on a program that keeps writing waits out its cap", 0.55 <= chatty_in < 1.2, True)
        with bw1_run("import time\ntime.sleep(30)") as silent:
            began = time.monotonic()
            silent.start(0.8)
            silent_in = time.monotonic() - began
        expect("Run.start on a program that never writes waits out its cap", silent_in >= 0.75, True)
        with bw1_run("import sys\nsys.exit(0)") as gone:
            began = time.monotonic()
            found = gone.wait_for("never drawn", timeout=6.0)
            gone_in = time.monotonic() - began
        expect("Run.wait_for fails at once when the child exited without the text", (found, gone_in < 2.0), (False, True))
    finally:
        globals()["load_scale"] = real_scale

    # PPE-02 control: complete unknown sequence still raises unmodelled terminal output.
    for tag, raw in (("unknown CSI", b"\x1b[5X"), ("unknown ESC", b"\x1bZ"), ("unknown mode", b"\x1b[?9999h")):
        r_fd, w_fd = os.pipe()
        os.close(w_fd)
        try:
            make_run(raw, r_fd).screen(deadline=time.monotonic() + 0.1)
            reason = ""
        except InstrumentError as exc:
            reason = str(exc)
        finally:
            os.close(r_fd)
        expect(f"Run.screen {tag} raises unmodelled terminal output", reason.startswith("unmodelled terminal output:"), True)

    # PPE-01 deadline control (and M3): sequence still open at deadline raises incomplete sequence at deadline.
    for tag, head, tail in (("lone ESC", vt_head, vt_tail), ("ESC[", ln_head, ln_tail)):
        r_fd, worker = delayed_pipe(tail, 0.09)
        try:
            make_run(head, r_fd).screen(deadline=time.monotonic() + 0.03)
            deadline_reason = ""
        except InstrumentError as exc:
            deadline_reason = str(exc)
        finally:
            os.close(r_fd)
            worker.join(0.2)
        expect(f"Run.screen {tag} open at deadline raises incomplete sequence at deadline", deadline_reason.startswith("incomplete sequence at deadline:"), True)

    # 52-link-open load-stall reproduction: poll-style drain(0.05) + rows_text() without explicit deadline
    # must tolerate >0.5s OS scheduler preemption mid-CSI without raising incomplete sequence at deadline,
    # and wait_for(timeout=...) must propagate its outer deadline rather than clamping to 0.5s.
    lo_head = b"\x1b[?2026h\x1b["
    lo_tail = b"1;1HLink launch handed off\x1b[?2026l"
    r_fd, worker = delayed_pipe(lo_tail, 0.65)
    try:
        lo_run = make_run(lo_head, r_fd)
        lo_run.drain(0.05)
        lo_got = lo_run.rows_text()[0]
    except InstrumentError as exc:
        lo_got = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.3)
    expect("Run.drain(0.05) + rows_text completes 52-link-open trailing ESC[ across >0.5s load stall", lo_got, "Link launch handed off")

    r_fd, worker = delayed_pipe(lo_tail, 0.65)
    try:
        wf_run = make_run(lo_head, r_fd)
        wf_got: object = wf_run.wait_for("Link launch handed off", timeout=2.0)
    except InstrumentError as exc:
        wf_got = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.3)
    expect("Run.wait_for propagates timeout past >0.5s mid-CSI load stall", wf_got, True)

    # P2-1 controls: explicit caller deadlines in wait_for, drain, and wait_exit must never be extended
    # by PENDING_ESCAPE_TIMEOUT or an unclamped poll slice, while suffixes before deadline still succeed.
    r_fd, worker = delayed_pipe(b"1;1HOn time\x1b[?2026l", 0.05)
    try:
        wf_early_got: object = make_run(lo_head, r_fd).wait_for("On time", timeout=0.35)
    except InstrumentError as exc:
        wf_early_got = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.3)
    expect("Run.wait_for accepts pending-escape suffix arriving before short caller deadline", wf_early_got, True)

    r_fd, worker = delayed_pipe(b"1;1HLate text\x1b[?2026l", 0.45)
    try:
        wf_late_esc_run = make_run(lo_head, r_fd)
        wf_late_esc: object = ("returned", wf_late_esc_run.wait_for("Late text", timeout=0.15))
    except InstrumentError as exc:
        wf_late_esc = "incomplete" if str(exc).startswith("incomplete sequence at deadline:") else str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.5)
    expect("Run.wait_for rejects pending-escape suffix arriving after caller deadline", wf_late_esc, "incomplete")

    r_fd, worker = delayed_pipe(b"\x1b[?2026h\x1b[1;1HLate frame\x1b[?2026l", 0.16)
    try:
        wf_late_frame = make_run(b"\x1b[?2026h\x1b[1;1HEarly\x1b[?2026l", r_fd).wait_for("Late frame", timeout=0.12)
    finally:
        os.close(r_fd)
        worker.join(0.3)
    expect("Run.wait_for rejects complete frame arriving after caller deadline", wf_late_frame, False)

    r_fd, worker = delayed_pipe(b"late-bytes", 0.14)
    try:
        dr_run = make_run(b"", r_fd)
        dr_run.drain(0.35, deadline=time.monotonic() + 0.04)
        dr_raw = bytes(dr_run.raw)
    finally:
        os.close(r_fd)
        worker.join(0.3)
    expect("Run.drain clamps read window to explicit caller deadline", dr_raw, b"")

    def make_exit_fixture(initial: bytes, tail: bytes, delay: float, code: int = 0) -> tuple[Run, int, threading.Thread]:
        er_fd, ew_fd = os.pipe()
        erun = make_run(initial, er_fd)
        erun.status = None
        state: dict[str, int | None] = {"code": None}

        def _reap() -> int | None:
            if state["code"] is not None:
                erun.status = state["code"]
            return erun.status

        erun.reap = _reap  # type: ignore[method-assign]

        def _exit_writer() -> None:
            try:
                time.sleep(delay)
                if tail:
                    os.write(ew_fd, tail)
                state["code"] = code
            except OSError:
                pass
            finally:
                try:
                    os.close(ew_fd)
                except OSError:
                    pass

        eworker = threading.Thread(target=_exit_writer, daemon=True)
        eworker.start()
        return erun, er_fd, eworker

    we_ok_run, er_fd, eworker = make_exit_fixture(b"", b"\x1b[?2026h\x1b[1;1Hbye\x1b[?2026l", 0.04, 0)
    try:
        we_ok = (we_ok_run.wait_exit(timeout=0.5), we_ok_run.rows_text()[0])
    finally:
        os.close(er_fd)
        eworker.join(0.3)
    expect("Run.wait_exit returns status and drains final output before caller deadline", we_ok, (0, "bye"))

    we_late_run, er_fd, eworker = make_exit_fixture(lo_head, b"1;1Hlate-bye\x1b[?2026l", 0.45, 0)
    try:
        we_late_status = we_late_run.wait_exit(timeout=0.12)
        try:
            we_late_rows: object = ("returned", we_late_run.rows_text()[0])
        except InstrumentError as exc:
            we_late_rows = "incomplete" if str(exc).startswith("incomplete sequence at deadline:") else str(exc)
    finally:
        os.close(er_fd)
        eworker.join(0.5)
    expect("Run.wait_exit preserves caller deadline and rejects late pending-escape suffix", (we_late_status, we_late_rows), (None, "incomplete"))

    we_slice_run, er_fd, eworker = make_exit_fixture(b"", b"", 0.08, 0)
    try:
        we_slice_status = we_slice_run.wait_exit(timeout=0.03)
    finally:
        os.close(er_fd)
        eworker.join(0.3)
    expect("Run.wait_exit does not reap exit occurring after caller deadline", we_slice_status, None)

    # Pending escape followed by a chunk split mid-UTF-8 multibyte character must hold back the partial UTF-8 lead byte.
    utf8_r, utf8_w = os.pipe()

    def _utf8_split_writer() -> None:
        try:
            time.sleep(0.02)
            os.write(utf8_w, b"1;1Hopen \xe2")
            time.sleep(0.03)
            os.write(utf8_w, b"\x80\x94 ok\x1b[?2026l")
        except OSError:
            pass
        finally:
            try:
                os.close(utf8_w)
            except OSError:
                pass

    utf8_worker = threading.Thread(target=_utf8_split_writer, daemon=True)
    utf8_worker.start()
    try:
        utf8_got = make_run(b"\x1b[?2026h\x1b[", utf8_r).screen(deadline=time.monotonic() + 0.5).line(0)
    except InstrumentError as exc:
        utf8_got = str(exc)
    finally:
        os.close(utf8_r)
        utf8_worker.join(0.2)
    expect("Run.screen completing pending escape across mid-UTF-8 chunk boundary preserves glyph", utf8_got, "open \u2014 ok")

    # Large paste across a chunk boundary that splits an escape sequence must not stall Run.drain.
    import tty

    master, slave = pty.openpty()
    tty.setraw(slave)
    paste_payload = b"\x1b[200~" + (b"a" * 262144) + b"\x1b[201~"
    paste_done = threading.Event()
    peer_ready = threading.Event()

    def _paste_peer() -> None:
        try:
            # Emit a split escape prefix before reading the large paste, then complete it only after the paste arrives.
            os.write(slave, b"\x1b[?2026h\x1b[2J\x1b[")
            peer_ready.set()
            received = 0
            stop_at = time.monotonic() + 5.0
            while received < len(paste_payload) and time.monotonic() < stop_at and not paste_done.is_set():
                ready, _, _ = select.select([slave], [], [], 0.05)
                if not ready:
                    continue
                chunk = os.read(slave, 65536)
                if not chunk:
                    break
                received += len(chunk)
            if received == len(paste_payload):
                os.write(slave, b"1;1Hpaste-ok\x1b[?2026l")
        except OSError:
            pass
        finally:
            peer_ready.set()
            try:
                os.close(slave)
            except OSError:
                pass

    peer = threading.Thread(target=_paste_peer, daemon=True)
    peer.start()
    peer_ready.wait(1.0)
    paste_run = make_run(b"\x1b[?2026h\x1b[1;1Hseed" * 200, master)
    paste_run.reap = lambda: None  # type: ignore[method-assign]
    remaining = memoryview(paste_payload)
    paste_deadline = time.monotonic() + 2.0
    paste_err = ""
    paste_line = ""
    os.set_blocking(master, False)
    try:
        while remaining:
            if time.monotonic() >= paste_deadline:
                paste_err = f"paste timed out with {len(remaining)} bytes unwritten"
                break
            _, writable, _ = select.select([], [master], [], 0.05)
            if writable:
                try:
                    written = os.write(master, remaining[:8192])
                    remaining = remaining[written:]
                except BlockingIOError:
                    pass
            paste_run.drain(0.001)
        if not paste_err:
            os.set_blocking(master, True)
            paste_line = paste_run.screen(deadline=time.monotonic() + 1.0).line(0)
    except InstrumentError as exc:
        paste_err = str(exc)
    finally:
        paste_done.set()
        try:
            os.close(master)
        except OSError:
            pass
        peer.join(0.5)
    expect("large paste with split escape at chunk boundary drains in time and completes screen", (paste_err, paste_line), ("", "paste-ok"))

    failed = [item for item in checks if not item[1]]
    for label, _, got, want in failed:
        print(f"  FAIL {label}: {got!r}, want {want!r}", file=sys.stderr)
    print(f"pty witness selftest: {len(checks) - len(failed)} of {len(checks)} controls passed")
    return 1 if failed else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    return 0


if __name__ == "__main__":
    sys.exit(main())
