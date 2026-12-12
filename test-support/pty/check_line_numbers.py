#!/usr/bin/env python3
"""A-LN1..A-LN4: real PTY cells, mouse edits, repaint bounds and Kitty placement.

Exit 0: all requested checks passed; 1: a witnessed assertion failed;
2: no verdict (missing binary/PTY or a recording the model cannot interpret).
--negative-control runs the same A-LN4 validator against source-line labels and
against deliberately wrong screen-row labels. Both outcomes are required.
"""

from __future__ import annotations

import argparse
import copy
import os
import re
import select
import struct
import sys
import threading
import time
import unicodedata
from pathlib import Path

from check_kitty_display import (
    OK_REPLY, QUERY_RE, cup_immediately_before, parse_graphics_commands, png_bytes,
)
from deadline_scale import SELFTEST_LOAD1, SELFTEST_NCPU, scaled_deadline

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target" / "release" / "editxr"
ROWS, COLS = 24, 80
CSI = re.compile(rb"\x1b\[([0-?]*)([ -/]*)([@-~])")
PARTIAL_ESC = re.compile(rb"\x1b(?:\[[0-?]*[ -/]*|\](?:52?)?|_)?\Z")


class InstrumentError(RuntimeError):
    """The recording cannot support a product verdict."""


class Screen:
    """Replay absolute cell output; reject unmodelled output before any verdict.

    SGR and known terminal mode controls do not affect glyph positions. Kitty
    APCs are parsed separately by A-LN4. UTF-8 is decoded as characters, never
    as individual bytes. Writes are counted even when they repeat existing text,
    because comparing final cells alone cannot detect a needless full repaint.
    """

    def __init__(self, rows: int = ROWS, cols: int = COLS) -> None:
        self.rows, self.cols = rows, cols
        self.grid = [[" "] * cols for _ in range(rows)]
        self.row = self.col = self.unknown = 0
        self.unknown_sequences: list[bytes] = []
        self.pending = b""
        self.writes: list[tuple[int, int]] = []
        self.paint_rows: list[set[int]] = []
        # OSC 52 clipboard writes (EX-253): they paint no cell, so they are
        # modelled and set aside rather than rejected. Any other OSC stays an
        # unmodelled sequence.
        self.clipboard_writes: list[bytes] = []

    def reject(self, sequence: bytes) -> None:
        self.unknown += 1
        self.unknown_sequences.append(sequence)

    def put(self, glyph: str, width: int = 1) -> None:
        if 0 <= self.row < self.rows and 0 <= self.col < self.cols:
            self.grid[self.row][self.col] = glyph
            self.writes.append((self.row, self.col))
            if self.paint_rows:
                self.paint_rows[-1].add(self.row)
            if width == 2 and self.col + 1 < self.cols:
                self.grid[self.row][self.col + 1] = ""
        self.col += width

    def feed(self, raw: bytes, fd: int | None = None, deadline: float | None = None) -> "Screen":
        if self.pending:
            raw = self.pending + raw
            self.pending = b""
        i = 0
        while i < len(raw):
            if raw[i] == 0x1B:
                match = CSI.match(raw, i)
                if match:
                    self._csi(match.group(1), match.group(2), match.group(3))
                    i = match.end()
                    continue
                if raw.startswith(b"\x1b]52;", i):
                    end = raw.find(b"\x07", i)
                    if end < 0:
                        self.pending = raw[i:]
                        break
                    self.clipboard_writes.append(raw[i + 5:end])
                    i = end + 1
                    continue
                if raw.startswith(b"\x1b_G", i):
                    end = raw.find(b"\x1b\\", i + 3)
                    if end < 0:
                        self.pending = raw[i:]
                        break
                    i = end + 2
                    continue
                if PARTIAL_ESC.match(raw, i):
                    self.pending = raw[i:]
                    break
                self.reject(raw[i:i + 2])
                i += 2
                continue
            end = raw.find(b"\x1b", i)
            end = len(raw) if end < 0 else end
            try:
                text = raw[i:end].decode("utf-8")
            except UnicodeDecodeError:
                self.reject(raw[i:end])
                i = end
                continue
            for glyph in text:
                if glyph == "\r":
                    self.col = 0
                elif glyph == "\n":
                    self.row += 1
                elif ord(glyph) < 32 or ord(glyph) == 127:
                    self.reject(glyph.encode())
                elif unicodedata.combining(glyph):
                    if 0 <= self.row < self.rows and 0 < self.col <= self.cols:
                        self.grid[self.row][self.col - 1] += glyph
                else:
                    self.put(glyph, 2 if unicodedata.east_asian_width(glyph) in "WF" else 1)
            i = end
        if self.pending and fd is not None and deadline is not None:
            self.complete_pending(fd, deadline)
        return self

    def complete_pending(
        self,
        fd: int | None,
        deadline: float,
        raw: bytearray | None = None,
        on_chunk=None,
    ) -> "Screen":
        while self.pending and fd is not None and time.monotonic() < deadline:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                ready, _, _ = select.select([fd], [], [], min(0.05, remaining))
            except (OSError, ValueError):
                break
            if not ready:
                continue
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                break
            if not chunk:
                break
            if raw is not None:
                raw.extend(chunk)
            if on_chunk is not None:
                on_chunk(chunk)
            self.feed(chunk)
        return self

    def _csi(self, params: bytes, intermediate: bytes, final: bytes) -> None:
        nums = [int(p) for p in params.split(b";") if p.isdigit()]
        mode = nums[0] if nums else 0
        if final in (b"H", b"f") and not intermediate:
            self.row = max(1, nums[0] if nums else 1) - 1
            self.col = max(1, nums[1] if len(nums) > 1 else 1) - 1
        elif final in (b"K", b"J") and mode in (0, 1, 2) and not intermediate:
            for row in range(self.rows):
                for col in range(self.cols):
                    here = (row, col)
                    eligible = row == self.row if final == b"K" else True
                    erase = mode == 2 or (mode == 0 and here >= (self.row, self.col)) or (mode == 1 and here <= (self.row, self.col))
                    if eligible and erase:
                        self.grid[row][col] = " "
                        self.writes.append(here)
                        if self.paint_rows:
                            self.paint_rows[-1].add(row)
        elif final == b"m" and not intermediate:
            pass  # style affects neither cell occupancy nor repaint counts
        elif final in (b"h", b"l") and not intermediate and params.startswith(b"?"):
            modes = params[1:].split(b";")
            known = {b"25", b"1000", b"1002", b"1003", b"1006", b"1015", b"1049", b"2004", b"2026"}
            if not set(modes) <= known:
                self.reject(b"\x1b[" + params + final)
            if b"2026" in modes and final == b"h":
                self.paint_rows.append(set())
        elif final == b"q" and intermediate == b" " and mode in range(7):
            pass  # DECSCUSR changes caret appearance, not its position
        elif final == b"u" and params[:1] in (b">", b"<"):
            pass  # push/pop keyboard enhancement flags (Kitty); no cell effect
        elif final == b"u" and params == b"?" and not intermediate:
            pass  # Kitty keyboard capability query; no cell effect
        elif final == b"c" and not params and not intermediate:
            pass  # primary device attributes query; no cell effect
        else:
            self.reject(b"\x1b[" + params + intermediate + final)

    def line(self, row: int) -> str:
        return "".join(self.grid[row]).rstrip()

    def require_modelled(self, fd: int | None = None, deadline: float | None = None) -> None:
        if self.pending and fd is not None and deadline is not None:
            self.complete_pending(fd, deadline)
        if self.unknown:
            raise InstrumentError(f"unmodelled terminal output: {self.unknown_sequences[:5]!r}")
        if self.pending:
            raise InstrumentError(f"incomplete sequence at deadline: {self.pending!r}")


def run_pty(target: Path, keys: list[bytes], seconds: float, *, graphics: bool = False) -> dict:
    """Capture one stable phase per atomic input; optionally act as Kitty."""
    import fcntl
    import pty
    import signal
    import termios

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    pid = os.fork()
    if pid == 0:
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
        for fd in (0, 1, 2):
            os.dup2(slave, fd)
        if slave > 2:
            os.close(slave)
        os.close(master)
        env = dict(os.environ)
        for key in ("EDITXR_GRAPHICS", "TMUX", "STY"):
            env.pop(key, None)
        os.execve(str(BINARY), [str(BINARY), str(target)], env)
        os._exit(127)
    os.close(slave)
    raw = bytearray()
    marks: list[int] = []
    answered = False
    device_answered = False

    def _on_chunk(_chunk: bytes) -> None:
        nonlocal answered, device_answered
        if not device_answered and b"\x1b[c" in raw:
            # The generic PTY models a legacy terminal: answer the device
            # query so capability detection does not stall the first frame.
            os.write(master, b"\x1b[?1;2c")
            device_answered = True
        if graphics and not answered and QUERY_RE.search(raw):
            os.write(master, OK_REPLY)
            answered = True

    def drain(window: float, deadline: float | None = None) -> None:
        until = time.monotonic() + window
        while time.monotonic() < until:
            ready, _, _ = select.select([master], [], [], min(0.05, max(0, until - time.monotonic())))
            if not ready:
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError:
                break
            if not chunk:
                break
            raw.extend(chunk)
            _on_chunk(chunk)
        screen = Screen().feed(bytes(raw))
        if screen.pending:
            step_deadline = deadline if deadline is not None else until + max(window, 0.5)
            screen.complete_pending(master, step_deadline, raw, _on_chunk)

    try:
        drain(max(1.2, seconds))
        marks.append(len(raw))
        for key in keys:
            os.write(master, key)
            drain(0.45)
            marks.append(len(raw))
    finally:
        try:
            os.write(master, b"\x11")
        except OSError:
            pass
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        # macOS: close(master) BEFORE waitpid. The killed child cannot finish exiting while it still has unread output on the pty (a tty close drains), so waiting first deadlocks.
        os.close(master)
        os.waitpid(pid, 0)
    if not raw or (graphics and not answered):
        raise InstrumentError("no frame captured or Kitty query never answered")
    return {"raw": bytes(raw), "marks": marks, "answered": answered}


def snapshot(record: dict, phase: int) -> Screen:
    screen = Screen().feed(record["raw"][:record["marks"][phase]])
    screen.require_modelled()
    return screen


def phase_writes(record: dict, before: int, after: int) -> Screen:
    screen = snapshot(record, before)
    screen.writes.clear()
    screen.paint_rows.clear()
    screen.feed(record["raw"][record["marks"][before]:record["marks"][after]])
    screen.require_modelled()
    return screen


def source_line_count(text: str) -> int:
    """Tree-sitter/Ropey logical rows: each LF starts another source line."""
    return text.count("\n") + 1


def gutter_width(total_lines: int) -> int:
    return len(str(total_lines)) + 1


def label_problems(screen: Screen, labels: list[int | None], width: int) -> list[str]:
    """The A-LN4 source-line oracle, also used by the negative control."""
    problems = []
    for row in range(ROWS - 1):
        label = labels[row] if row < len(labels) else None
        want = " " * width if label is None else f"{label:>{width - 1}} "
        got = "".join(screen.grid[row][:width])
        if got != want:
            problems.append(f"A-LN4 row {row}: gutter {got!r}, expected source label {want!r}")
    return problems


def negative_control() -> int:
    labels = [1, 2, None, None, None, 3, 4]
    correct = Screen()
    for row, label in enumerate(labels):
        if label is not None:
            correct.grid[row][:2] = list(f"{label} ")
    wrong = copy.deepcopy(correct)
    for row in range(len(labels)):
        wrong.grid[row][:2] = list(f"{row + 1} ")
    accepted = not label_problems(correct, labels, 2)
    rejected = label_problems(wrong, labels, 2)
    if not accepted or not rejected:
        print("line numbers negative control: FAILED -- A-LN4 oracle is not discriminating")
        return 1
    print(f"line numbers negative control: source labels accepted; screen-row numbering rejected ({rejected[0]})")
    return 0


def selftest() -> int:
    checks = []

    def expect(label: str, got, want) -> None:
        checks.append((label, got == want, got, want))

    for text, lines in (("", 1), ("one", 1), ("one\n", 2), ("one\ntwo\n", 3), ("one\r\ntwo\r\n", 3)):
        expect(f"logical source rows {text!r}", source_line_count(text), lines)
    for total, width in ((9, 2), (10, 3), (99, 3), (100, 4)):
        expect(f"width at {total}", gutter_width(total), width)
    expect("CUP", Screen(3, 10).feed(b"\x1b[2;3Hab").line(1), "  ab")
    expect("diff cells", Screen(2, 10).feed(b"\x1b[1;1Hx\x1b[1;2Hy\x1b[1;3Hz").line(0), "xyz")
    expect("erase line", Screen(2, 6).feed(b"abcdef\x1b[1;3H\x1b[K").line(0), "ab")
    expect("erase display", Screen(2, 6).feed(b"abcdef\x1b[1;3H\x1b[J").line(0), "ab")
    expect("full erase", Screen(2, 6).feed(b"abcdef\x1b[2J").line(0), "")
    expect("APC", Screen(2, 10).feed(b"x\x1b_Ga=T;AAAA\x1b\\y").line(0), "xy")
    expect("OSC 52 paints no cell and is recorded", (Screen(2, 10).feed(b"x\x1b]52;c;ZWxs\x07y").line(0), Screen(2, 10).feed(b"\x1b]52;c;ZWxs\x07").clipboard_writes), ("xy", [b"c;ZWxs"]))
    expect("UTF-8", Screen(2, 10).feed("café".encode()).line(0), "café")
    expect("wide UTF-8 occupies two cells", Screen(2, 10).feed("界x".encode()).col, 3)
    expect("unequal grids", Screen().feed(b"ab").grid == Screen().feed(b"ac").grid, False)
    expect("equal grids", Screen().feed(b"ab").grid == Screen().feed(b"ab").grid, True)
    expect("keyboard capability queries paint no cells", Screen().feed(b"x\x1b[?u\x1b[cy").line(0), "xy")
    expect("keyboard capability queries are modelled", Screen().feed(b"\x1b[?u\x1b[c").unknown, 0)
    for label, raw in (("unknown CSI", b"\x1b[5X"), ("unknown ESC", b"\x1bZ"), ("unknown mode", b"\x1b[?9999h"), ("truncated APC", b"\x1b_Ga=T"), ("truncated OSC 52", b"\x1b]52;c;ZW"), ("other OSC", b"\x1b]0;title\x07")):
        try:
            Screen().feed(raw).require_modelled()
            rejected = False
        except InstrumentError:
            rejected = True
        expect(label + " blocks a verdict", rejected, True)
    for label, raw in (("unknown CSI", b"\x1b[5X"), ("unknown ESC", b"\x1bZ"), ("unknown mode", b"\x1b[?9999h"), ("other OSC", b"\x1b]0;title\x07")):
        try:
            Screen().feed(raw).require_modelled()
            reason = ""
        except InstrumentError as exc:
            reason = str(exc)
        expect(label + " raises unmodelled terminal output", reason.startswith("unmodelled terminal output:"), True)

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

    # PPE-01 / PPE-03: 31-line-numbers 03:30 refusal capture ending [b'\x1b['].
    ln_head = b"\x1b[?2026h\x1b[1;1H1 before\x1b[2;1H2 ![cat](cat.png)\x1b[6;1H3 after\x1b["
    ln_tail = b"7;1H4 tail\x1b[?2026l"
    ln_partial = Screen().feed(ln_head)
    expect("31-line-numbers trailing ESC[ is pending, not unknown", (ln_partial.unknown, ln_partial.pending), (0, b"\x1b["))
    r_fd, worker = delayed_pipe(ln_tail, 0.05)
    try:
        ln_screen = Screen().feed(ln_head, fd=r_fd, deadline=time.monotonic() + scaled_deadline(0.3, SELFTEST_LOAD1, SELFTEST_NCPU))
        ln_screen.require_modelled()
        ln_verdict: object = label_problems(ln_screen, [1, 2, None, None, None, 3, 4], 2)
    except InstrumentError as exc:
        ln_verdict = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.2)
    expect("31-line-numbers 03:30 capture completes after 50 ms and passes A-LN4 oracle", ln_verdict, [])

    # PPE-01 / PPE-03 / Gherkin: 32-view-toggle 07:14 refusal capture ending [b'\x1b'].
    from check_view_toggle import StyledScreen, style_problems

    vt_head = b"\x1b[?2026h\x1b[1;1H\x1b"
    vt_tail = b"[38;5;8m# \x1b[39mHeading\x1b[?2026l"
    vt_partial = StyledScreen().feed(vt_head)
    expect("32-view-toggle lone trailing ESC is pending, not unknown", (vt_partial.unknown, vt_partial.pending), (0, b"\x1b"))
    r_fd, worker = delayed_pipe(vt_tail, 0.05)
    try:
        vt_screen = StyledScreen().feed(vt_head, fd=r_fd, deadline=time.monotonic() + scaled_deadline(0.3, SELFTEST_LOAD1, SELFTEST_NCPU))
        vt_screen.require_modelled()
        vt_verdict: object = style_problems(vt_screen, [("# Heading", {0, 1})])
    except InstrumentError as exc:
        vt_verdict = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.2)
    expect("32-view-toggle 07:14 capture completes after 50 ms and gives normal verdict", vt_verdict, [])

    # PPE-02 control: a trailing ESC that completes into an unknown sequence still raises unmodelled terminal output.
    r_fd, worker = delayed_pipe(b"[5X", 0.05)
    try:
        Screen().feed(vt_head, fd=r_fd, deadline=time.monotonic() + scaled_deadline(0.3, SELFTEST_LOAD1, SELFTEST_NCPU)).require_modelled()
        completed_unknown_reason = ""
    except InstrumentError as exc:
        completed_unknown_reason = str(exc)
    finally:
        os.close(r_fd)
        worker.join(0.2)
    expect("completed unknown sequence still raises unmodelled terminal output", completed_unknown_reason.startswith("unmodelled terminal output:"), True)

    # PPE-01 deadline control (and M3): a sequence still open at the deadline fails with 'incomplete sequence at deadline' and never reads past the deadline.
    for tag, head, tail in (("lone ESC", vt_head, vt_tail), ("ESC[", ln_head, ln_tail)):
        r_fd, worker = delayed_pipe(tail, scaled_deadline(0.09, SELFTEST_LOAD1, SELFTEST_NCPU))
        try:
            Screen().feed(head, fd=r_fd, deadline=time.monotonic() + scaled_deadline(0.03, SELFTEST_LOAD1, SELFTEST_NCPU)).require_modelled()
            deadline_reason = ""
        except InstrumentError as exc:
            deadline_reason = str(exc)
        finally:
            os.close(r_fd)
            worker.join(0.2)
        expect(f"{tag} open at deadline raises incomplete sequence at deadline", deadline_reason.startswith("incomplete sequence at deadline:"), True)

    known = Screen().feed(b"\x1b[?1049h\x1b[?1006h\x1b[?2026h\x1b[2 q\x1b[0m\x1b[1;1Hx\x1b[?2026l")
    expect("known controls accepted", known.unknown, 0)
    expect("synchronized writes measured", known.paint_rows, [{0}])
    repaint = Screen().feed(b"\x1b[?2026h\x1b[1;1Hx\x1b[1;1Hx\x1b[?2026l")
    expect("unchanged writes counted", len(repaint.writes), 2)
    expect("source-line negative control", negative_control(), 0)
    failed = [item for item in checks if not item[1]]
    for label, _, got, want in failed:
        print(f"  FAIL {label}: {got!r}, want {want!r}", file=sys.stderr)
    print(f"line numbers selftest: {len(checks) - len(failed)} of {len(checks)} controls passed")
    return 1 if failed else 0


PROBE = "# Heading\na paragraph\n- item one\n- item two\n\n```\nfn main() {}\n```\n\nthe last line\n"


def check_toggle(doc: Path, toggle: bytes, seconds: float, raw_view: bool) -> list[str]:
    doc.write_text(PROBE, encoding="utf-8")
    prefix = [b"\x12"] if raw_view else []
    record = run_pty(doc, prefix + [toggle, toggle], seconds)
    first = len(prefix)
    before, on, after = [snapshot(record, first + i) for i in range(3)]
    total = source_line_count(PROBE)
    width = gutter_width(total)
    problems = []
    for row in range(ROWS - 1):
        label = f"{row + 1:>{width - 1}} " if row < total else " " * width
        if "".join(on.grid[row][:width]) != label:
            problems.append(f"A-LN1 {'raw' if raw_view else 'rendered'} row {row}: gutter {on.grid[row][:width]!r}, want {label!r}")
        if on.grid[row][width:] != before.grid[row][:-width]:
            problems.append(f"A-LN1 row {row}: document cells did not shift by {width}")
    if after.grid[:-1] != before.grid[:-1]:
        problems.append("A-LN1 toggle-off did not restore the entire document frame")
    if (after.row, after.col) != (before.row, before.col):
        problems.append("A-LN1 toggle-off did not restore the caret")
    return problems


def mouse_click(row: int, col: int) -> bytes:
    return f"\x1b[<0;{col + 1};{row + 1}M".encode()


def check_mouse(doc: Path, toggle: bytes, seconds: float) -> list[str]:
    problems = []
    # Distinct projected/raw byte offsets plus a multibyte glyph before the
    # click. Expected bytes are independent of either product run.
    for raw_view, text, col, expected in (
        (False, "# café zebra\n", 5, "# café xzebra\n"),
        (True, "# café zebra\n", 7, "# café xzebra\n"),
    ):
        saved = []
        for enabled in (False, True):
            doc.write_text(text, encoding="utf-8")
            keys = ([b"\x12"] if raw_view else []) + ([toggle] if enabled else [])
            keys += [mouse_click(0, col + (2 if enabled else 0)), b"x", b"\x13"]
            record = run_pty(doc, keys, seconds)
            snapshot(record, len(keys))
            saved.append(doc.read_bytes())
        want = expected.encode()
        if saved != [want, want]:
            problems.append(f"A-LN2 {'raw' if raw_view else 'rendered'} saved bytes {saved!r}, want twice {want!r}")
    return problems


def check_dirty_rows(doc: Path, toggle: bytes, seconds: float) -> list[str]:
    # Enumerate observed writes over all frame rows, not just the caret. Edit
    # the last source row so the test also covers the worst visible row.
    probe = "\n".join(f"row {n}" for n in range(1, 10))
    assert source_line_count(probe) == 9
    doc.write_text(probe, encoding="utf-8")
    keys = [b"\x12", toggle, mouse_click(8, 2), b"x", b"\r", b"\x7f"]
    record = run_pty(doc, keys, seconds)
    problems = []
    typed = phase_writes(record, 3, 4)
    touched = {row for row, _ in typed.writes if row < ROWS - 1}
    if touched != {8}:
        problems.append(f"A-LN3 typing touched document rows {sorted(touched)}, want [8]")
    for before, after, count in ((4, 5, 10), (5, 6, 9)):
        painted = phase_writes(record, before, after)
        width = gutter_width(count)
        want = f"{1:>{width - 1}} "
        if "".join(painted.grid[0][:width]) != want:
            problems.append(f"A-LN3 {count}-line width is wrong: {painted.grid[0][:width]!r}, want {want!r}")
        full = sum(set(range(ROWS - 1)) <= rows for rows in painted.paint_rows)
        if full != 1:
            problems.append(f"A-LN3 width crossing to {count} lines produced {full} full document paints, want 1")
    return problems


def check_image(doc: Path, toggle: bytes, seconds: float) -> list[str]:
    (doc.parent / "cat.png").write_bytes(png_bytes(8, 8))
    doc.write_text("before\n![cat](cat.png){width=20c height=4c}\nafter\n", encoding="utf-8")
    record = run_pty(doc, [toggle, toggle], seconds, graphics=True)
    off, on, restored = [snapshot(record, i) for i in range(3)]
    problems = label_problems(on, [1, 2, None, None, None, 3, 4], 2)
    if restored.grid[:-1] != off.grid[:-1]:
        problems.append("A-LN4 toggle-off did not restore image document cells")
    raw = record["raw"]
    commands = parse_graphics_commands(raw)
    transmissions = [c for c in commands if c["keys"].get("a") == "T"]
    if len(transmissions) != 1:
        problems.append(f"A-LN4 expected one PNG transmission, got {len(transmissions)}")
    for phase, col in enumerate((0, 2, 0)):
        start = 0 if phase == 0 else record["marks"][phase - 1]
        end = record["marks"][phase]
        placements = [c for c in commands if start <= c["start"] < end and c["keys"].get("a") in ("T", "p")]
        if len(placements) != 1:
            problems.append(f"A-LN4 phase {phase}: {len(placements)} placements, want 1")
            continue
        command = placements[0]
        at = cup_immediately_before(raw, command["start"])
        if at != (1, col) or command["keys"].get("c") != "20" or command["keys"].get("r") != "4":
            problems.append(f"A-LN4 phase {phase}: rect at {at}, keys={command['keys']!r}; want row=1 col={col} 20x4")
        screen = (off, on, restored)[phase]
        if (screen.row, screen.col) != (0, col):
            problems.append(f"A-LN4 phase {phase}: post-graphics caret {(screen.row, screen.col)}, want {(0, col)}")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--negative-control", action="store_true")
    parser.add_argument("--check", choices=("all", "A-LN1", "A-LN2", "A-LN3", "A-LN4"), default="all")
    parser.add_argument("--key", default="\x14", help="hq-ruled ctrl+t (DC4)")
    parser.add_argument("--seconds", type=float, default=1.2, help="initial PTY settling window")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.negative_control:
        return negative_control()
    if not hasattr(os, "openpty") or not BINARY.exists():
        print("line numbers: no verdict -- requires a PTY and target/release/editxr", file=sys.stderr)
        return 2
    import tempfile

    toggle = args.key.encode("latin-1")
    problems = []
    try:
        # HOME survives WSL restarts; the test creates no evidence in /tmp.
        with tempfile.TemporaryDirectory(prefix="ex-line-numbers-", dir=Path.home()) as tmp:
            doc = Path(tmp) / "probe.md"
            checks = {
                "A-LN1": lambda: check_toggle(doc, toggle, args.seconds, False) + check_toggle(doc, toggle, args.seconds, True),
                "A-LN2": lambda: check_mouse(doc, toggle, args.seconds),
                "A-LN3": lambda: check_dirty_rows(doc, toggle, args.seconds),
                "A-LN4": lambda: check_image(doc, toggle, args.seconds),
            }
            for name, check in checks.items():
                if args.check in ("all", name):
                    failures = check()
                    problems.extend(failures)
                    print(f"{name}: {'FAILED' if failures else 'verified'}")
                    for failure in failures:
                        print(f"  FAIL {failure}", file=sys.stderr)
    except InstrumentError as error:
        print(f"line numbers: no verdict -- {error}", file=sys.stderr)
        return 2
    if problems:
        print(f"line numbers: FAILED -- {len(problems)} assertions", file=sys.stderr)
        return 1
    print(f"line numbers: verified {args.check} (PTY cells, saved bytes and graphics)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
