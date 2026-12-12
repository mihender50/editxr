#!/usr/bin/env python3
"""A-IM1..A-IM6: insert an image block with Alt+click and resize it, on the built binary.

Drives target/release/editxr in a scripted pty (issue #214, slices S3 and S4,
EARS F-055-EVT-12, EVT-13, EVT-14, UBI-05 and UNW-07). Every verdict reads
cells replayed from the recorded byte stream, the Kitty graphics commands in
that stream, and the bytes the editor saved. Nothing reads the editor's state.

  A-IM1  Alt+click inserts one default-sized reference before the clicked line.
         The block draws, and the saved bytes hold exactly one new line. A click
         with no modifier, Shift or Ctrl inserts nothing.
  A-IM2  Ctrl+Z removes the inserted line in one step.
  A-IM3  Alt+arrows resize by one cell per press, and stop at the lower bound.
  A-IM4  A drag from a block's bottom-right cell sets the footprint to the cell
         under the pointer. A drag that starts elsewhere inserts and resizes
         nothing.
  A-IM5  With a confirmed Kitty capability a resize deletes the placement and
         places it again at the new size. The PNG is transmitted once.
  A-IM6  A file over the 8 MiB transmission cap is never transmitted, at any
         footprint, and its block keeps the placeholder.

Exit 0: every requested check passed. Exit 1: a witnessed assertion failed.
Exit 2: no verdict (no pty, no binary, or a recording the model cannot read).

Scope. This drives one editor on an 80 by 24 pty. It does not witness an
unconfirmed terminal (F-055-EVT-03; scripts/check_kitty_display.py does), a
multiplexer, or Sixel. Mouse events are sent as SGR reports, the form the
editor asks the terminal for.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import time
from pathlib import Path

from check_kitty_display import (
    OK_REPLY,
    QUERY_RE,
    cup_immediately_before,
    parse_graphics_commands,
    png_bytes,
)
from check_line_numbers import BINARY, COLS, ROWS, InstrumentError, Screen

SAVE = b"\x13"  # Ctrl+S
UNDO = b"\x1a"  # Ctrl+Z
ALT_RIGHT = b"\x1b[1;3C"
ALT_LEFT = b"\x1b[1;3D"
ALT_DOWN = b"\x1b[1;3B"
ALT_UP = b"\x1b[1;3A"
CAP = 8 * 1024 * 1024  # IMAGE_TRANSMIT_CAP in crates/editxr-app/src/editor.rs
INSERTED = "![image](image.png){width=40c height=4c}"
PLAIN = "alpha\nbeta\ngamma\n"
SANDWICH = "before\n![a](x.png){width=10c height=4c}\nafter\n"
ENGAGED = "![a](x.png){width=10c height=4c}"


# SGR mouse reports. The button byte is 0 for left, +4 Shift, +8 Alt, +16 Ctrl,
# +32 for a motion event with the button held. Rows and columns are one-based.
def mouse(button: int, row: int, col: int, release: bool = False) -> bytes:
    return f"\x1b[<{button};{col + 1};{row + 1}{'m' if release else 'M'}".encode()


def alt_click(row: int, col: int = 0) -> bytes:
    return mouse(8, row, col)


def click(row: int, col: int = 0) -> bytes:
    return mouse(0, row, col)


def drag(row: int, col: int) -> bytes:
    return mouse(32, row, col)


def release(row: int, col: int) -> bytes:
    return mouse(0, row, col, release=True)


def snapshot(record: dict, phase: int) -> Screen:
    screen = Screen().feed(record["raw"][: record["marks"][phase]])
    screen.require_modelled()
    return screen


def border(width: int) -> str:
    return "+" + "-" * (width - 2) + "+"


# ---------------------------------------------------------------------------
# Verdicts. Pure functions of recorded data, so selftest can feed them bad data.
# ---------------------------------------------------------------------------


def saved_problems(tag: str, saved: bytes, want: str) -> list[str]:
    if saved == want.encode():
        return []
    return [f"{tag}: saved bytes {saved!r}, want {want.encode()!r}"]


def block_problems(tag: str, screen: Screen, top: int, width: int, height: int, caption: str | None) -> list[str]:
    """A bordered block of exactly width by height cells whose top row is `top`."""
    problems = []
    want = border(width)
    if screen.line(top)[:width] != want or screen.line(top)[width:width + 1] != "":
        problems.append(f"{tag}: row {top} is {screen.line(top)!r}, want a top border of exactly {width} cells")
    bottom = top + height - 1
    if screen.line(bottom)[:width] != want or screen.line(bottom)[width:width + 1] != "":
        problems.append(f"{tag}: row {bottom} is {screen.line(bottom)!r}, want a bottom border of exactly {width} cells")
    if top + height < ROWS - 1 and screen.line(top + height)[:1] == "+":
        problems.append(f"{tag}: row {top + height} still draws a border; the block is taller than {height}")
    if caption is not None and not any(caption in screen.line(row) for row in range(top + 1, bottom)):
        problems.append(f"{tag}: no interior row of the block holds {caption!r}")
    return problems


def insert_problems(screen: Screen, saved: bytes) -> list[str]:
    """A-IM1: the block draws before the clicked line and the file gained one line."""
    problems = saved_problems("A-IM1 saved bytes", saved, "alpha\n" + INSERTED + "\nbeta\ngamma\n")
    if screen.line(0) != "alpha":
        problems.append(f"A-IM1 row 0 is {screen.line(0)!r}, want 'alpha'")
    problems += block_problems("A-IM1", screen, 1, 40, 4, "image.png - unavailable")
    for row, text in ((5, "beta"), (6, "gamma")):
        if screen.line(row) != text:
            problems.append(f"A-IM1 row {row} is {screen.line(row)!r}, want {text!r}: the clicked line follows the block")
    return problems


def untouched_problems(tag: str, saved: bytes, want: str) -> list[str]:
    return saved_problems(tag, saved, want)


def graphics_problems(commands: list[dict], marks: list[int], raw: bytes, expect: list[tuple[str, int, int, str]]) -> list[str]:
    """A-IM5. `marks[0]` ends startup and `marks[i + 1]` ends the window of key i.

    Each `expect` entry is (kinds, c, r, label). kinds is the string of actions
    its window must hold, in order, drawn from T (transmit and place), p (place)
    and d (delete). The first placement in the window must sit at row 1, col 0
    and carry c columns and r rows.
    """
    problems = []
    sent = [c for c in commands if c["keys"].get("a") == "T"]
    if len(sent) != 1:
        problems.append(f"A-IM5 expected the PNG to be transmitted once over the run, got {len(sent)}")
    for index, (kinds, cols, rows, label) in enumerate(expect):
        lo, hi = marks[index], marks[index + 1]
        window = [c for c in commands if lo <= c["start"] < hi]
        got = "".join(c["keys"].get("a", "?") for c in window)
        if got != kinds:
            problems.append(f"A-IM5 {label}: graphics actions {got!r}, want {kinds!r}")
            continue
        placed = [c for c in window if c["keys"].get("a") in ("T", "p")]
        if not placed:
            continue
        at = cup_immediately_before(raw, placed[0]["start"])
        keys = placed[0]["keys"]
        if at != (1, 0) or keys.get("c") != str(cols) or keys.get("r") != str(rows):
            problems.append(f"A-IM5 {label}: placement at {at} keys={keys!r}, want row=1 col=0 {cols}x{rows}")
    return problems


def cap_problems(commands: list[dict], screen: Screen, saved: bytes, want: str) -> list[str]:
    problems = saved_problems("A-IM6 saved bytes", saved, want)
    if commands:
        actions = [c["keys"].get("a") for c in commands]
        problems.append(f"A-IM6 a file over the cap produced graphics commands {actions!r}, want none")
    if not any("image.png" in screen.line(row) and "unavailable" not in screen.line(row) for row in range(1, ROWS - 1)):
        problems.append("A-IM6 no placeholder row names image.png with its size")
    return problems


# ---------------------------------------------------------------------------
# Checks on the built binary
# ---------------------------------------------------------------------------


def run_pty(target: Path, keys: list[bytes], seconds: float, *, graphics: bool = False) -> dict:
    """Capture one stable phase per atomic input; optionally act as Kitty.

    BW1: each drain is a condition wait under the same upper bounds the shared
    helper used (`max(1.2, seconds)` startup, `0.45` per key). Return as soon
    as a short quiet follows observed output (or the bound elapses). A closed
    PTY fails with a named reason; a bare timeout never counts as success.
    """
    import fcntl
    import pty
    import select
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
    START_BOUND = max(1.2, seconds)
    KEY_BOUND = 0.45
    QUIET_S = 0.05

    def child_alive() -> bool:
        try:
            waited = os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            return False
        return waited == (0, 0)

    def drain(window: float) -> None:
        nonlocal answered, device_answered
        until = time.monotonic() + window
        saw_data = False
        while time.monotonic() < until:
            if not child_alive() and not select.select([master], [], [], 0)[0]:
                raise InstrumentError("pty closed before condition")
            remaining = max(0.0, until - time.monotonic())
            # After the first bytes, prefer the quiet settle; otherwise wait out
            # the remaining bound so a slow first frame is still observed.
            # Graphics sessions must keep reading until the Kitty query is
            # answered (or the bound elapses); quiet alone is not completion.
            # Non-graphics: quiet after first bytes is enough. Graphics keeps
            # the full bound so transmission/placement phases are not truncated
            # between keys (A-IM5 needs complete action letters in each mark).
            can_settle = saw_data and not graphics
            timeout = min(QUIET_S if can_settle else remaining, remaining)
            ready, _, _ = select.select([master], [], [], timeout)
            if not ready:
                if can_settle:
                    return  # quiet after evidence: condition met
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError as exc:
                raise InstrumentError("pty closed before condition") from exc
            if not chunk:
                raise InstrumentError("pty closed before condition")
            raw.extend(chunk)
            saw_data = True
            if not device_answered and b"\x1b[c" in raw:
                os.write(master, b"\x1b[?1;2c")
                device_answered = True
            if graphics and not answered and QUERY_RE.search(raw):
                os.write(master, OK_REPLY)
                answered = True

    try:
        drain(START_BOUND)
        if not raw:
            raise InstrumentError("pty closed before condition")
        marks.append(len(raw))
        for key in keys:
            os.write(master, key)
            before = len(raw)
            drain(KEY_BOUND)
            if len(raw) == before and not child_alive():
                raise InstrumentError("pty closed before condition")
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
        os.close(master)
        try:
            os.waitpid(pid, 0)
        except ChildProcessError:
            pass
    if not raw or (graphics and not answered):
        raise InstrumentError("no frame captured or Kitty query never answered")
    return {"raw": bytes(raw), "marks": marks, "answered": answered}


def run(doc: Path, text: str, keys: list[bytes], seconds: float, graphics: bool = False, files: dict | None = None) -> dict:
    for name, data in (files or {}).items():
        (doc.parent / name).write_bytes(data)
    doc.write_text(text, encoding="utf-8")
    return run_pty(doc, keys, seconds, graphics=graphics)


def check_insert(doc: Path, seconds: float) -> list[str]:
    record = run(doc, PLAIN, [alt_click(1), SAVE], seconds)
    problems = insert_problems(snapshot(record, 1), doc.read_bytes())
    # The controls: every left press that is not exactly Alt keeps its old meaning.
    for tag, button in (("plain click", 0), ("shift click", 4), ("ctrl click", 16)):
        run(doc, PLAIN, [mouse(button, 1, 0), b"x", SAVE], seconds)
        problems += untouched_problems(f"A-IM1 {tag} inserts nothing", doc.read_bytes(), "alpha\nxbeta\ngamma\n")
    # A row inside a block's footprint inserts before that block, not inside it.
    record = run(doc, SANDWICH, [alt_click(3), SAVE], seconds)
    problems += saved_problems("A-IM1 click inside a block", doc.read_bytes(), "before\n" + INSERTED + "\n![a](x.png){width=10c height=4c}\nafter\n")
    return problems


def check_undo(doc: Path, seconds: float) -> list[str]:
    record = run(doc, PLAIN, [alt_click(1), UNDO, SAVE], seconds)
    problems = saved_problems("A-IM2 saved bytes after undo", doc.read_bytes(), PLAIN)
    after = snapshot(record, 2)
    for row, text in enumerate(("alpha", "beta", "gamma")):
        if after.line(row) != text:
            problems.append(f"A-IM2 row {row} is {after.line(row)!r} after undo, want {text!r}")
    return problems


def check_keys(doc: Path, seconds: float) -> list[str]:
    keys = [alt_click(1), ALT_RIGHT, ALT_RIGHT, ALT_RIGHT, ALT_DOWN, ALT_DOWN, SAVE]
    record = run(doc, PLAIN, keys, seconds)
    problems = saved_problems("A-IM3 saved bytes", doc.read_bytes(), "alpha\n![image](image.png){width=43c height=6c}\nbeta\ngamma\n")
    screen = snapshot(record, 6)
    problems += block_problems("A-IM3", screen, 1, 43, 6, None)
    if screen.line(7) != "beta":
        problems.append(f"A-IM3 row 7 is {screen.line(7)!r}, want 'beta'")
    if not screen.line(ROWS - 1).startswith("IMG 43x6"):
        problems.append(f"A-IM3 status row is {screen.line(ROWS - 1)!r}, want it to start with 'IMG 43x6'")
    narrower = [alt_click(1), ALT_LEFT, ALT_UP, SAVE]
    run(doc, PLAIN, narrower, seconds)
    problems += saved_problems("A-IM3 narrower and shorter", doc.read_bytes(), "alpha\n![image](image.png){width=39c height=3c}\nbeta\ngamma\n")
    # The lower bound: height 4 steps to 3, and the next two presses change nothing.
    run(doc, PLAIN, [alt_click(1), ALT_UP, ALT_UP, ALT_UP, SAVE], seconds)
    problems += saved_problems("A-IM3 lower bound", doc.read_bytes(), "alpha\n![image](image.png){width=40c height=3c}\nbeta\ngamma\n")
    # No block selected and the caret on text: a resize key resizes nothing.
    run(doc, PLAIN, [ALT_RIGHT, b"x", SAVE], seconds)
    problems += saved_problems("A-IM3 nothing to resize", doc.read_bytes(), "xalpha\nbeta\ngamma\n")
    return problems


def check_drag(doc: Path, seconds: float) -> list[str]:
    # The block is 10 by 4 at rows 1..4, so its corner is row 4, column 9.
    keys = [click(4, 9), drag(6, 14), release(6, 14), SAVE]
    record = run(doc, SANDWICH, keys, seconds)
    problems = saved_problems("A-IM4 saved bytes", doc.read_bytes(), "before\n![a](x.png){width=15c height=6c}\nafter\n")
    screen = snapshot(record, 3)
    problems += block_problems("A-IM4", screen, 1, 15, 6, None)
    moved = (snapshot(record, 0).row, snapshot(record, 0).col)
    after_press = snapshot(record, 1)
    if (after_press.row, after_press.col) != moved:
        problems.append(f"A-IM4 the press on the corner moved the caret from {moved} to {(after_press.row, after_press.col)}")
    # A drag that starts inside the block but not on its corner resizes nothing.
    run(doc, SANDWICH, [click(2, 3), drag(6, 14), release(6, 14), SAVE], seconds)
    problems += saved_problems("A-IM4 drag from inside the block", doc.read_bytes(), SANDWICH)
    # A drag past the bounds stops at them: 3 by 3 is the least.
    run(doc, SANDWICH, [click(4, 9), drag(0, 0), release(0, 0), SAVE], seconds)
    problems += saved_problems("A-IM4 drag to the lower bound", doc.read_bytes(), "before\n![a](x.png){width=3c height=3c}\nafter\n")
    return problems


def check_graphics(doc: Path, seconds: float) -> list[str]:
    files = {"image.png": png_bytes(8, 8)}
    keys = [alt_click(1), ALT_RIGHT, ALT_RIGHT, SAVE]
    record = run(doc, PLAIN, keys, seconds, graphics=True, files=files)
    raw = record["raw"]
    commands = parse_graphics_commands(raw)
    expect = [("T", 40, 4, "insert"), ("dp", 41, 4, "first resize"), ("dp", 42, 4, "second resize")]
    return graphics_problems(commands, record["marks"], raw, expect)


def check_cap(doc: Path, seconds: float) -> list[str]:
    big = png_bytes(8, 8)
    big += b"\x00" * (CAP + 1 - len(big))
    keys = [alt_click(1), ALT_RIGHT, ALT_DOWN, SAVE]
    record = run(doc, PLAIN, keys, seconds, graphics=True, files={"image.png": big})
    commands = parse_graphics_commands(record["raw"])
    # Commands the editor sent after startup. The capability query is not a
    # transmission and is answered before the first key.
    sent = [c for c in commands if c["keys"].get("a") != "q"]
    want = "alpha\n![image](image.png){width=41c height=5c}\nbeta\ngamma\n"
    return cap_problems(sent, snapshot(record, 3), doc.read_bytes(), want)


# ---------------------------------------------------------------------------
# Selftest: the verdicts must fail on data that is wrong.
# ---------------------------------------------------------------------------


def screen_of(rows: dict[int, str]) -> Screen:
    raw = b"".join(f"\x1b[{row + 1};1H{text}".encode() for row, text in rows.items())
    screen = Screen().feed(raw)
    screen.require_modelled()
    return screen


def good_insert_screen() -> Screen:
    rows = {0: "alpha", 1: border(40), 2: "|image" + " " * 31 + "|", 3: "|image.png - unavailable" + " " * 13 + "|", 4: border(40), 5: "beta", 6: "gamma"}
    return screen_of(rows)


def selftest() -> int:
    checks: list[tuple[str, bool]] = []

    def expect(label: str, got, want) -> None:
        checks.append((label, got == want))
        if got != want:
            print(f"  FAIL {label}: {got!r}, want {want!r}", file=sys.stderr)

    saved_ok = ("alpha\n" + INSERTED + "\nbeta\ngamma\n").encode()
    expect("mouse report is one-based SGR", mouse(8, 1, 0), b"\x1b[<8;1;2M")
    expect("release report ends in m", release(2, 3), b"\x1b[<0;4;3m")

    # A-IM1 accepts the right frame and file, and rejects each wrong one.
    expect("A-IM1 accepts a faithful insert", insert_problems(good_insert_screen(), saved_ok), [])
    expect("A-IM1 rejects a file with no new line", bool(insert_problems(good_insert_screen(), PLAIN.encode())), True)
    expect("A-IM1 rejects two inserted lines", bool(insert_problems(good_insert_screen(), saved_ok.replace(INSERTED.encode() + b"\n", (INSERTED + "\n" + INSERTED + "\n").encode()))), True)
    wide = good_insert_screen()
    wide.feed(b"\x1b[2;41H+")
    expect("A-IM1 rejects a block wider than 40", bool(insert_problems(wide, saved_ok)), True)
    no_block = screen_of({0: "alpha", 1: "beta", 2: "gamma"})
    expect("A-IM1 rejects a frame with no block", bool(insert_problems(no_block, saved_ok)), True)
    in_place = screen_of({0: "alpha", 1: border(40), 2: "|image|", 3: "|image.png - unavailable|", 4: border(40), 5: "gamma", 6: "beta"})
    expect("A-IM1 rejects the clicked line in the wrong place", bool(insert_problems(in_place, saved_ok)), True)

    # A-IM3 and A-IM4 share the block oracle.
    tall = screen_of({1: border(15), 6: border(15)})
    expect("block oracle accepts 15 by 6", block_problems("t", tall, 1, 15, 6, None), [])
    expect("block oracle rejects a short block", bool(block_problems("t", tall, 1, 15, 5, None)), True)
    expect("block oracle rejects a narrow block", bool(block_problems("t", tall, 1, 14, 6, None)), True)
    expect("block oracle rejects a missing caption", bool(block_problems("t", tall, 1, 15, 6, "needle")), True)

    # A-IM5 verdict, on streams built from real graphics commands so that the
    # same parser and adjacency check run as on a recording.
    def apc(action: str, c: int = 0, r: int = 0) -> bytes:
        size = f",c={c},r={r}" if c else ""
        return f"\x1b_Ga={action},i=1,p=1{size};AAAA\x1b\\".encode()

    def stream(*windows: list[bytes]) -> tuple[bytes, list[int]]:
        raw, marks = b"", [0]
        for parts in windows:
            raw += b"".join(parts)
            marks.append(len(raw))
        return raw, marks

    at_origin = b"\x1b[2;1H"
    plan = [("T", 40, 4, "insert"), ("dp", 41, 4, "resize")]

    def verdict(*windows: list[bytes]) -> list[str]:
        raw, marks = stream(*windows)
        return graphics_problems(parse_graphics_commands(raw), marks, raw, plan)

    good = ([at_origin, apc("T", 40, 4)], [apc("d"), at_origin, apc("p", 41, 4)])
    expect("A-IM5 accepts transmit, then delete and re-place", verdict(*good), [])
    expect(
        "A-IM5 rejects a second transmission",
        bool(verdict(good[0], [apc("d"), at_origin, apc("T", 41, 4)])),
        True,
    )
    expect(
        "A-IM5 rejects place before delete",
        bool(verdict(good[0], [at_origin, apc("p", 41, 4), apc("d")])),
        True,
    )
    expect("A-IM5 rejects a resize that does not delete", bool(verdict(good[0], [at_origin, apc("p", 41, 4)])), True)
    expect("A-IM5 rejects no placement at all", bool(verdict([], [])), True)
    expect(
        "A-IM5 rejects the old size after a resize",
        bool(verdict(good[0], [apc("d"), at_origin, apc("p", 40, 4)])),
        True,
    )
    expect(
        "A-IM5 rejects a placement not adjacent to a cursor move",
        bool(verdict([at_origin, b"x", apc("T", 40, 4)], good[1])),
        True,
    )
    expect(
        "A-IM5 rejects a placement at the wrong row",
        bool(verdict([b"\x1b[5;1H", apc("T", 40, 4)], good[1])),
        True,
    )

    # A-IM6 verdict.
    placeholder = screen_of({1: border(41), 2: "|image|", 3: "|image.png - 8x8 px|", 4: border(41), 5: border(41)})
    want = "x"
    expect("A-IM6 accepts silence and a sized placeholder", cap_problems([], placeholder, b"x", want), [])
    expect("A-IM6 rejects a transmission", bool(cap_problems([{"keys": {"a": "T"}, "start": 5}], placeholder, b"x", want)), True)
    unavailable = screen_of({3: "|image.png - unavailable|"})
    expect("A-IM6 rejects a placeholder that names no size", bool(cap_problems([], unavailable, b"x", want)), True)
    expect("A-IM6 rejects other saved bytes", bool(cap_problems([], placeholder, b"y", want)), True)

    expect("saved bytes match", saved_problems("t", b"a", "a"), [])
    expect("saved bytes differ", bool(saved_problems("t", b"ab", "a")), True)
    for label, raw_bytes in (("unknown CSI", b"\x1b[5X"), ("unknown mode", b"\x1b[?9999h")):
        try:
            Screen().feed(raw_bytes).require_modelled()
            blocked = False
        except InstrumentError:
            blocked = True
        expect(f"{label} blocks a verdict", blocked, True)

    failed = [label for label, ok in checks if not ok]
    print(f"image insert selftest: {len(checks) - len(failed)} of {len(checks)} controls passed")
    return 1 if failed else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--check", choices=("all", "A-IM1", "A-IM2", "A-IM3", "A-IM4", "A-IM5", "A-IM6"), default="all")
    parser.add_argument("--seconds", type=float, default=1.2, help="initial PTY settling window")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if not hasattr(os, "openpty") or not BINARY.exists():
        print("image insert: no verdict -- requires a PTY and target/release/editxr", file=sys.stderr)
        return 2
    import tempfile

    problems: list[str] = []
    try:
        # HOME survives WSL restarts; the test creates no evidence in /tmp.
        with tempfile.TemporaryDirectory(prefix="ex-image-insert-", dir=Path.home()) as tmp:
            doc = Path(tmp) / "probe.md"
            checks = {
                "A-IM1": lambda: check_insert(doc, args.seconds),
                "A-IM2": lambda: check_undo(doc, args.seconds),
                "A-IM3": lambda: check_keys(doc, args.seconds),
                "A-IM4": lambda: check_drag(doc, args.seconds),
                "A-IM5": lambda: check_graphics(doc, args.seconds),
                "A-IM6": lambda: check_cap(doc, args.seconds),
            }
            for name, check in checks.items():
                if args.check in ("all", name):
                    failures = check()
                    problems.extend(failures)
                    print(f"{name}: {'FAILED' if failures else 'verified'}")
                    for failure in failures:
                        print(f"  FAIL {failure}", file=sys.stderr)
    except InstrumentError as error:
        print(f"image insert: no verdict -- {error}", file=sys.stderr)
        return 2
    if problems:
        print(f"image insert: FAILED -- {len(problems)} assertions", file=sys.stderr)
        return 1
    print(f"image insert: verified {args.check} (PTY cells, graphics commands and saved bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
