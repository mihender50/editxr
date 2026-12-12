#!/usr/bin/env python3
"""A-TI1..A-TI15: typing, Delete, selection, clipboard and the context menu on the shipped binary (EX-253 lane A).

The binary runs on a real pty and receives the bytes a terminal sends. Every
verdict reads the cells the user sees, the escape sequences the program writes,
and the process itself (alive, exit status). Nothing is asked of the code under
test through a back door.

  A-TI1   plus and Space type in the document
  A-TI2   plus and Space type in the command palette query
  A-TI3   plus and Space type in the intent prompt
  A-TI4   Space (and plus) type in the Find prompt
  A-TI5   Space (and plus) type in the Save As prompt
  A-TI6   Delete removes the character after the caret, joins lines at a line
          end, and takes a multi-byte character whole (e-acute, then the
          three-byte euro sign; a CJK character is left to the unit tests,
          because the painter leaves a stale cell after ANY edit that removes a
          wide character, Backspace included, and that is not this lane's)
  A-TI7   typing over a mouse-dragged selection replaces exactly the dragged
          span (`ell` of `hello`: the cell under the pointer at the end is not
          in the span)
  A-TI8   typing over a Shift+Right selection replaces it
  A-TI9   Ctrl+X removes the selection and puts it on the clipboard
  A-TI10  Ctrl+C leaves the document alone, hands the terminal an OSC 52
          sequence carrying the span, and Ctrl+V pastes at the caret
  A-TI11  closed-menu oracle: with the context menu open, z, plus, Space,
          Backspace, Delete and Down leave every row unchanged and the menu
          open, and Enter closes it with the rows still unchanged
  A-TI12  after Esc closes the menu, z types
  A-TI13  liveness: the child is alive after the steps, a canary key changes
          the frame, and Ctrl+Q on a clean document exits with status 0
  A-TI14  a Find jump ends the selection: Shift+Right x2 selects `he`, Ctrl+F
          bar Enter Esc moves the caret to the match, and Z inserts there
          instead of replacing everything from the old anchor to the match
  A-TI15  a right-click keeps the selection, and the menu's Cut and Copy act on
          it (Cut removes `ell` and puts it on the clipboard, Copy sends it
          through OSC 52 and leaves the row); with nothing selected they say so

Every check begins by reading the frame the document opens with, so a program
that draws the same screen whatever it is sent cannot pass: each check ends with
a canary key that must change the frame (or, for the menu, close it).

Exit 0: all checks passed. 1: a check failed. 2: no verdict (no pty, no binary,
or output the cell model cannot read).

--selftest      verdict functions on wrong screens, a stub that is right (all
                checks pass) and one stub per defect direction (each fails the
                check that names it).
--negative-control
                an always-pass stub that draws every expected string and
                ignores input, a stub that fixes only the menu's Enter key and
                still leaks the other keys, and a stub that dies, must all be
                rejected.
"""

from __future__ import annotations

import argparse
import base64
import re
import sys
import tempfile
import time
from pathlib import Path

from check_line_numbers import InstrumentError, Screen
from deadline_scale import load_scale
from pty_witness import BINARY, Run, mouse, runnable

ESC = b"\x1b"
KEYS = {
    "enter": b"\r", "esc": ESC, "backspace": b"\x7f", "tab": b"\t", "space": b" ",
    "delete": ESC + b"[3~", "down": ESC + b"[B", "up": ESC + b"[A",
    "right": ESC + b"[C", "left": ESC + b"[D", "end": ESC + b"[F", "home": ESC + b"[H",
    "shift+right": ESC + b"[1;2C", "shift+left": ESC + b"[1;2D",
    "ctrl+p": b"\x10", "ctrl+f": b"\x06", "ctrl+q": b"\x11",
    "ctrl+x": b"\x18", "ctrl+c": b"\x03", "ctrl+v": b"\x16",
    # A stock terminal sends Ctrl+I as Tab and cannot tell Ctrl+Shift+S from
    # Ctrl+S, so these two only arrive in the CSI-u form.
    "ctrl+i": ESC + b"[105;5u", "ctrl+shift+s": ESC + b"[115;6u",
}
OSC52 = re.compile(rb"\x1b\]52;c;([A-Za-z0-9+/=]*)\x07")
QUIET = 0.15  # seconds without output that count as "the program has settled"; multiplied by the load scale (editxr #708)
CAP = 6.0     # no step waits longer than this


class TextRun(Run):
    """A pty run that also reads OSC 52 clipboard sequences.

    An OSC 52 write is exactly the clipboard hand-off the product is meant to
    make. `Screen` models it as a write that paints no cell, and the payloads are
    read here from the raw bytes for the verdicts.
    """

    def clipboard_payloads(self) -> list[str]:
        return [base64.b64decode(m).decode("utf-8", "replace") for m in OSC52.findall(bytes(self.raw))]

    def settle(self, quiet: float | None = None, cap: float = CAP) -> None:
        """Drain until the program has been silent for `quiet` seconds (default QUIET times the load scale)."""
        if quiet is None:
            quiet = QUIET * load_scale()
        start = last = time.monotonic()
        size = len(self.raw)
        while time.monotonic() - start < cap:
            self.drain(0.05)
            if len(self.raw) != size:
                size, last = len(self.raw), time.monotonic()
            elif time.monotonic() - last >= quiet:
                return

    def press(self, *names: str | bytes) -> None:
        for name in names:
            data = name if isinstance(name, bytes) else KEYS.get(name, name.encode())
            self.send(data, settle=0.0)
            self.settle()

    def lines(self) -> list[str]:
        """The rows on screen (`rows` is already the pty height)."""
        return self.rows_text()


def drag(row: int, col_from: int, col_to: int) -> bytes:
    """A left press, one drag report and the release, on 0-based screen cells."""
    r = row + 1
    return (f"\x1b[<0;{col_from + 1};{r}M\x1b[<32;{col_to + 1};{r}M\x1b[<0;{col_to + 1};{r}m").encode()


def right_click(row: int, col: int) -> bytes:
    return b"".join(mouse(2, row, col))


# --- verdict functions: pure, so the selftest can feed them wrong screens -----

def row_is(rows: list[str], index: int, want: str) -> bool:
    return index < len(rows) and rows[index].rstrip() == want


def prompt_line(rows: list[str], marker: str) -> str:
    return next((line.strip() for line in rows if marker in line), "")


def palette_query(rows: list[str], typed: str = "a") -> str:
    """The query line: the first row that begins `> ` and the first typed character."""
    return next((line.strip() for line in rows if line.lstrip().startswith("> " + typed)), "")


def menu_shown(rows: list[str]) -> bool:
    cleaned = {line.strip() for line in rows}
    return {"Cut", "Copy", "Paste"} <= cleaned


def notice_shown(rows: list[str], text: str) -> bool:
    """Whether some row of the screen carries `text` (a status-bar notice)."""
    return any(text in line for line in rows)


def span_replaced(rows: list[str]) -> bool:
    """`ell` of `hello` replaced by Z leaves `hZo`; `hellZo` and `Zo` are wrong."""
    return row_is(rows, 0, "hZo") and row_is(rows, 1, "second")


# --- the run harness ---------------------------------------------------------

DOC = "hello\nsecond\n"
MENU_DOC = "hello world\nsecond line\n"

Result = tuple[bool, str]
ARGV = tuple[list[str], str]  # (argv prefix, label)


def open_run(argv_prefix: list[str], directory: Path, name: str, text: str) -> TextRun:
    doc = directory / f"{name}.md"
    doc.write_text(text, encoding="utf-8")
    # The child runs inside `directory` and gets the bare file name: the status row
    # shows the path as given, and a long temp path (a deeply nested TMPDIR, or a macOS
    # /var/folders one) squeezed the prompt and notice text out of the row, so A-TI3
    # and A-TI15 failed on every head for a reason that was not the product.
    run = TextRun([*argv_prefix, doc.name], cwd=str(directory))
    return run


def first_frame(run: TextRun, want: str) -> bool:
    """Wait for the document's first row to be drawn."""
    return run.wait_for(want, timeout=CAP * 2)


def responsive(run: TextRun, canary: str = "Q") -> Result:
    """The child is alive and a canary key changes the frame."""
    if run.reap() is not None:
        return False, f"the child exited with status {run.reap()} before the canary"
    before = run.lines()
    run.press(canary)
    if run.reap() is not None:
        return False, f"the child exited with status {run.reap()} on the canary"
    after = run.lines()
    if before == after:
        return False, "the canary key changed nothing: the frame is not live"
    return True, "alive, and the canary changed the frame"


def verdict(ok: bool, detail: str, run: TextRun, canary: str = "Q") -> Result:
    live_ok, live = responsive(run, canary)
    return ok and live_ok, f"{detail}; {live}"


# --- the checks ---------------------------------------------------------------

def a_ti1(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti1", "hello\n") as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("a", "+", "space", "b")
        row = run.lines()[0].rstrip()
        return verdict(row == "a+ bhello", f"typed a + SPACE b; row 0 reads {row!r}", run)


def a_ti2(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti2", "hello\n") as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("ctrl+p", "a", "+", "space", "b")
        query = palette_query(run.lines())
        ok = query.startswith("> a+ b")
        return verdict(ok, f"palette query after a + SPACE b reads {query!r}", run)


def a_ti3(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti3", "hello\n") as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("ctrl+i", "a", "+", "space", "b")
        line = prompt_line(run.lines(), "Intent prompt:")
        return verdict("Intent prompt: a+ b" in line, f"intent prompt after a + SPACE b reads {line!r}", run)


def a_ti4(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti4", "a b+\n") as run:
        if not first_frame(run, "a b+"):
            return False, "the document never appeared"
        run.press("ctrl+f", "a", "space", "b", "+")
        line = prompt_line(run.lines(), "Search:")
        return verdict("Search: a b+" in line, f"find prompt after a SPACE b + reads {line!r}", run)


def a_ti5(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti5", "hello\n") as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("ctrl+shift+s", "a", "space", "b", "+")
        line = prompt_line(run.lines(), "Destination:")
        return verdict("Destination: a b+" in line, f"save-as prompt after a SPACE b + reads {line!r}", run)


def a_ti6(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti6", "hello\nsecond\n") as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("delete")
        first = run.lines()[0].rstrip()
        run.press("end", "delete")
        joined = run.lines()[0].rstrip()
        okay = first == "ello" and joined == "ellosecond"
        detail = f"Delete at column 1 -> {first!r}; at the line end -> {joined!r}"
    with open_run(argv, tmp, "ti6b", "a\u00e9\u20acb\n") as run:
        if not first_frame(run, "a\u00e9"):
            return False, "the multi-byte document never appeared"
        run.press("right", "delete")
        after = run.lines()[0].rstrip()
        run.press("delete")
        after2 = run.lines()[0].rstrip()
        okay = okay and after == "a\u20acb" and after2 == "ab"
        detail += f"; over e-acute -> {after!r}, over the three-byte euro sign -> {after2!r}"
        return verdict(okay, detail, run)


def a_ti7(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti7", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press("Z")
        rows = run.lines()
        return verdict(span_replaced(rows), f"dragged over 'ell', typed Z; rows 0-1 read {rows[0].rstrip()!r}, {rows[1].rstrip()!r}", run)


def a_ti8(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti8", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press("right", "shift+right", "shift+right", "shift+right", "Z")
        rows = run.lines()
        return verdict(span_replaced(rows), f"Right, Shift+Right x3, Z; row 0 reads {rows[0].rstrip()!r}", run)


def a_ti9(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti9", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press("ctrl+x")
        cut = run.lines()[0].rstrip()
        run.press("down", "end", "ctrl+v")
        rows = run.lines()
        okay = cut == "ho" and row_is(rows, 1, "secondell")
        return verdict(okay, f"dragged over 'ell', Ctrl+X -> row 0 {cut!r}; Down, End, Ctrl+V -> row 1 {rows[1].rstrip()!r}", run)


def a_ti10(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti10", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press("ctrl+c")
        copied = run.lines()[0].rstrip()
        payloads = run.clipboard_payloads()
        run.press("down", "end", "ctrl+v")
        rows = run.lines()
        okay = copied == "hello" and payloads == ["ell"] and row_is(rows, 1, "secondell")
        return verdict(okay, f"Ctrl+C left row 0 {copied!r}, OSC 52 payloads {payloads!r}; Ctrl+V -> row 1 {rows[1].rstrip()!r}", run)


def a_ti11(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti11", MENU_DOC) as run:
        if not first_frame(run, "hello world"):
            return False, "the document never appeared"
        baseline = run.lines()[:2]
        run.press(right_click(1, 3))
        if not menu_shown(run.lines()):
            return False, "a right-click did not show the Cut/Copy/Paste menu"
        details = []
        for name in ("z", "+", "space", "backspace", "delete", "down"):
            run.press(name)
            rows = run.lines()
            if rows[:2] != baseline:
                return False, f"with the menu open, {name!r} changed the document: rows 0-1 read {rows[:2]!r}"
            if not menu_shown(rows):
                return False, f"with the menu open, {name!r} closed it"
            details.append(name)
        run.press("enter")
        rows = run.lines()
        closed = not menu_shown(rows)
        unchanged = rows[:2] == baseline
        return verdict(closed and unchanged,
                       f"menu kept through {details}; Enter closed it {closed}, rows unchanged {unchanged}", run)


def a_ti12(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti12", MENU_DOC) as run:
        if not first_frame(run, "hello world"):
            return False, "the document never appeared"
        run.press(right_click(1, 3), "esc")
        if menu_shown(run.lines()):
            return False, "Esc did not close the menu"
        run.press("z")
        row = run.lines()[1].rstrip()
        return verdict(row == "seczond line", f"after Esc, z typed: row 1 reads {row!r}", run)


def a_ti13(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti13", MENU_DOC) as run:
        if not first_frame(run, "hello world"):
            return False, "the document never appeared"
        run.press(right_click(1, 3), "down", "esc")
        alive = run.reap() is None
        # The canary opens the palette: it changes the frame without editing,
        # so the document stays clean and Ctrl+Q can exit.
        live_ok, live = responsive(run, "ctrl+p")
        run.press("esc", "ctrl+q")
        status = run.wait_exit(timeout=5.0)
        return (alive and live_ok and status == 0,
                f"alive after the menu steps {alive}; {live}; Ctrl+Q exit status {status!r}")


FIND_DOC = "hello world\nfoo bar\n"


def a_ti14(argv: list[str], tmp: Path) -> Result:
    with open_run(argv, tmp, "ti14", FIND_DOC) as run:
        if not first_frame(run, "hello world"):
            return False, "the document never appeared"
        run.press("shift+right", "shift+right", "ctrl+f", "b", "a", "r", "enter", "esc", "Z")
        rows = run.lines()
        okay = row_is(rows, 0, "hello world") and row_is(rows, 1, "foo Zbar")
        return verdict(okay, f"Shift+Right x2, Ctrl+F bar Enter Esc, Z; rows 0-1 read {rows[0].rstrip()!r}, {rows[1].rstrip()!r}", run)


def a_ti15(argv: list[str], tmp: Path) -> Result:
    details = []
    with open_run(argv, tmp, "ti15a", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press(right_click(0, 2))
        if not menu_shown(run.lines()):
            return False, "a right-click over a selection did not show the menu"
        run.press("enter")
        rows = run.lines()
        cut_ok = row_is(rows, 0, "ho") and row_is(rows, 1, "second") and run.clipboard_payloads() == ["ell"]
        details.append(f"Cut: row 0 {rows[0].rstrip()!r}, OSC 52 {run.clipboard_payloads()!r}")
        if not cut_ok:
            return False, "; ".join(details)
    with open_run(argv, tmp, "ti15b", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.send(drag(0, 1, 4), settle=0.0)
        run.settle()
        run.press(right_click(0, 2), "down", "enter")
        rows = run.lines()
        copy_ok = row_is(rows, 0, "hello") and run.clipboard_payloads() == ["ell"]
        details.append(f"Copy: row 0 {rows[0].rstrip()!r}, OSC 52 {run.clipboard_payloads()!r}")
        if not copy_ok:
            return False, "; ".join(details)
    with open_run(argv, tmp, "ti15c", DOC) as run:
        if not first_frame(run, "hello"):
            return False, "the document never appeared"
        run.press(right_click(0, 2), "enter")
        cut_rows = run.lines()
        cut_said = notice_shown(cut_rows, "Nothing selected to cut")
        run.press(right_click(0, 2), "down", "enter")
        rows = run.lines()
        copy_said = notice_shown(rows, "Nothing selected to copy")
        unchanged = row_is(rows, 0, "hello") and row_is(rows, 1, "second")
        details.append(f"no selection: Cut says so {cut_said}, Copy says so {copy_said}, rows unchanged {unchanged}")
        return verdict(cut_said and copy_said and unchanged, "; ".join(details), run)


CHECKS = {
    "A-TI1": a_ti1, "A-TI2": a_ti2, "A-TI3": a_ti3, "A-TI4": a_ti4, "A-TI5": a_ti5,
    "A-TI6": a_ti6, "A-TI7": a_ti7, "A-TI8": a_ti8, "A-TI9": a_ti9, "A-TI10": a_ti10,
    "A-TI11": a_ti11, "A-TI12": a_ti12, "A-TI13": a_ti13, "A-TI14": a_ti14, "A-TI15": a_ti15,
}
TITLES = {
    "A-TI1": "plus and Space type in the document",
    "A-TI2": "plus and Space type in the palette query",
    "A-TI3": "plus and Space type in the intent prompt",
    "A-TI4": "Space and plus type in the Find prompt",
    "A-TI5": "Space and plus type in the Save As prompt",
    "A-TI6": "Delete removes the next character, joins lines, takes a multi-byte character whole",
    "A-TI7": "typing replaces exactly the dragged span `ell`",
    "A-TI8": "typing replaces a Shift+Right selection",
    "A-TI9": "Ctrl+X cuts the selection and Ctrl+V pastes it",
    "A-TI10": "Ctrl+C copies through OSC 52 without touching the document, Ctrl+V pastes",
    "A-TI11": "an open context menu keeps z, plus, Space, Backspace, Delete and Down out of the document",
    "A-TI12": "after Esc closes the menu z types",
    "A-TI13": "the child stays alive, answers a canary, and Ctrl+Q exits 0",
    "A-TI14": "a Find jump ends the selection, so Z inserts at the match",
    "A-TI15": "a right-click keeps the selection and the menu's Cut and Copy act on it",
}


def run_checks(argv: list[str], only: list[str] | None = None) -> list[tuple[str, bool, str]]:
    results = []
    with tempfile.TemporaryDirectory(prefix="editxr-ti-") as tmp:
        for name, check in CHECKS.items():
            if only is not None and name not in only:
                continue
            ok, detail = check(argv, Path(tmp))
            results.append((f"{name} {TITLES[name]}", ok, detail))
    return results


def report(results: list[tuple[str, bool, str]], label: str) -> int:
    for name, ok, detail in results:
        print(f"  {'PASS' if ok else 'FAIL'}  {name} -- {detail}")
    failed = [name for name, ok, _ in results if not ok]
    if failed:
        print(f"text input: {len(failed)} of {len(results)} checks FAILED ({label})")
        return 1
    print(f"text input: verified {len(results)} checks on the pty ({label})")
    return 0


# --- stubs: a model editor with one switch per defect --------------------------

STUB = r'''
import base64, os, re, sys, tty
mode, path = sys.argv[1], sys.argv[2]
tty.setraw(0)
lines = open(path, encoding="utf-8").read().split("\n")
if lines and lines[-1] == "":
    lines.pop()
r = c = 0
anchor = None
clip = ""
menu = None          # highlighted row of the open menu, or None
captured = False     # menu-stuck: keys stay swallowed after the menu closes
prompt = None        # (kind, text)
dirty = False
note = ""            # the status-bar notice, cleared by the next key
out = sys.stdout

def draw():
    s = "\x1b[2J"
    for i, line in enumerate(lines[:22]):
        s += "\x1b[%d;1H%s" % (i + 1, line)
    if prompt and prompt[0] == "pal":
        s += "\x1b[5;1H> %s_" % prompt[1]
    if prompt and prompt[0] == "find":
        s += "\x1b[23;1HSearch: %s" % prompt[1]
    if prompt and prompt[0] == "save":
        s += "\x1b[23;1HDestination: %s" % prompt[1]
    if menu is not None:
        for i, label in enumerate(("Cut", "Copy", "Paste")):
            s += "\x1b[%d;31H%s" % (11 + i, label)
    status = "[Intent prompt: %s\u2588]" % prompt[1] if prompt and prompt[0] == "intent" else (note or "stub")
    s += "\x1b[24;1H" + status
    s += "\x1b[%d;%dH" % (r + 1, c + 1)
    out.write(s); out.flush()

def pos():
    return (r, c)

def span():
    if anchor is None or anchor == pos():
        return None
    return (min(anchor, pos()), max(anchor, pos()))

def text_between(a, b):
    if a[0] == b[0]:
        return lines[a[0]][a[1]:b[1]]
    return "\n".join([lines[a[0]][a[1]:]] + lines[a[0] + 1:b[0]] + [lines[b[0]][:b[1]]])

def remove(a, b):
    global r, c, anchor
    head, tail = lines[a[0]][:a[1]], lines[b[0]][b[1]:]
    lines[a[0]:b[0] + 1] = [head + tail]
    r, c = a
    anchor = None

def insert(text):
    global r, c, anchor, dirty
    sp = span()
    if sp and mode not in ("no-replace",):
        remove(*sp)
    anchor = None
    parts = text.split("\n")
    head, tail = lines[r][:c], lines[r][c:]
    if len(parts) == 1:
        lines[r] = head + text + tail
        c += len(text)
    else:
        lines[r:r + 1] = [head + parts[0]] + parts[1:-1] + [parts[-1] + tail]
        r += len(parts) - 1
        c = len(parts[-1])
    dirty = True

def osc(text):
    out.write("\x1b]52;c;%s\x07" % base64.b64encode(text.encode()).decode()); out.flush()

def do_copy(cut):
    global dirty, clip, note
    sp = span()
    if not sp:
        note = "Nothing selected to cut" if cut else "Nothing selected to copy"
        return
    clip = text_between(*sp)
    osc(clip)
    if cut and mode != "no-cut":
        remove(*sp)
        dirty = True

def type_char(ch):
    global prompt, dirty
    if ch == "+" and mode == "drop-plus":
        return
    if prompt:
        if ch == " " and prompt[0] in ("find", "save") and mode == "drop-space-prompts":
            return
        prompt = (prompt[0], prompt[1] + ch)
    else:
        insert(ch)

def menu_action(idx):
    global dirty
    if idx == 0:
        do_copy(True)
    elif idx == 1:
        do_copy(False)
    elif idx == 2 and mode != "no-paste":
        insert(clip)

def find_jump(query):
    global r, c, anchor
    if not query:
        return
    spots = [(rr, cc) for rr in range(len(lines)) for cc in range(len(lines[rr]) + 1)]
    after = [p for p in spots if p > (r, c)] + [p for p in spots if p <= (r, c)]
    for rr, cc in after:
        if lines[rr].startswith(query, cc):
            r, c = rr, cc
            if mode != "find-keeps":
                anchor = None     # a Find jump moves the caret, which ends the selection
            return

def key(tok):
    global r, c, anchor, menu, prompt, captured, dirty, note
    kind = tok[0]
    if kind == "mouse":
        _, b, col, row, final = tok
        if final == "m":
            return
        row = min(row, len(lines) - 1); col = min(col, len(lines[row]))
        if b == 2:
            if mode == "crash":
                sys.exit(7)
            if span() and mode != "rclick-clears":
                menu = 0          # a right-click keeps the selection and the caret
            else:
                r, c = row, col; anchor = None; menu = 0
        elif b == 0:
            menu = None if mode not in ("menu-leak",) else menu
            r, c = row, col; anchor = None
        elif b == 32:
            if anchor is None:
                anchor = pos()
            r, c = row, col
        return
    name = tok[1]
    note = ""
    if menu is not None:
        if mode == "menu-leak":
            if name == "esc":
                menu = None
                return
        elif mode == "menu-enter-only":
            if name == "enter":
                menu = None
                return
        else:
            if name == "esc":
                menu = None
                if mode == "menu-stuck":
                    captured = True
            elif name == "down":
                menu = (menu + 1) % 3
            elif name == "up":
                menu = (menu - 1) % 3
            elif name == "enter":
                idx, menu = menu, None
                menu_action(idx)
            return
    if captured:
        return
    if prompt:
        if name == "esc":
            prompt = None
        elif name == "backspace":
            prompt = (prompt[0], prompt[1][:-1])
        elif name == "enter":
            if prompt[0] == "find":
                find_jump(prompt[1])      # the Find prompt stays open, Esc closes it
            else:
                prompt = None
        elif name == "space":
            type_char(" ")
        elif len(name) == 1:
            type_char(name)
        return
    if name == "ctrl+q":
        sys.exit(0)
    elif name == "ctrl+p":
        prompt = ("pal", "")
    elif name == "ctrl+f":
        prompt = ("find", "")
    elif name == "ctrl+i":
        prompt = ("intent", "")
    elif name == "ctrl+shift+s":
        prompt = ("save", "")
    elif name == "ctrl+x":
        do_copy(True)
    elif name == "ctrl+c":
        do_copy(False)
    elif name == "ctrl+v":
        if mode != "no-paste":
            insert(clip)
    elif name == "delete":
        if mode == "no-delete":
            return
        sp = span()
        if sp:
            remove(*sp)
        elif c < len(lines[r]):
            lines[r] = lines[r][:c] + lines[r][c + 1:]
        elif r + 1 < len(lines):
            lines[r:r + 2] = [lines[r] + lines[r + 1]]
        dirty = True
    elif name == "backspace":
        sp = span()
        if sp:
            remove(*sp)
        elif c > 0:
            lines[r] = lines[r][:c - 1] + lines[r][c:]; c -= 1
        dirty = True
    elif name == "right":
        anchor = None
        if c < len(lines[r]):
            c += 1
    elif name == "left":
        anchor = None
        c = max(0, c - 1)
    elif name == "down":
        anchor = None
        r = min(r + 1, len(lines) - 1); c = min(c, len(lines[r]))
    elif name == "end":
        anchor = None
        c = len(lines[r])
    elif name == "shift+right":
        if anchor is None:
            anchor = pos()
        c = min(c + 1, len(lines[r]))
    elif name == "enter":
        insert("\n")
    elif name == "space":
        type_char(" ")
    elif len(name) == 1:
        type_char(name)

NAMES = {"A": "up", "B": "down", "C": "right", "D": "left", "F": "end", "H": "home"}

def tokens(data):
    text = data.decode("utf-8", "replace")
    i = 0
    while i < len(text):
        ch = text[i]
        if ch == "\x1b":
            m = re.match(r"\x1b\[<(\d+);(\d+);(\d+)([Mm])", text[i:])
            if m:
                yield ("mouse", int(m[1]), int(m[2]) - 1, int(m[3]) - 1, m[4]); i += m.end(); continue
            m = re.match(r"\x1b\[([0-9;]*)([A-Za-z~])", text[i:])
            if m:
                params, final = m[1], m[2]
                if final == "u":
                    code = params.split(";")[0]
                    yield ("key", {"105": "ctrl+i", "115": "ctrl+shift+s"}.get(code, "?")); i += m.end(); continue
                if final == "~":
                    yield ("key", "delete" if params == "3" else "?"); i += m.end(); continue
                name = NAMES.get(final, "?")
                yield ("key", ("shift+" + name) if params.endswith(";2") else name); i += m.end(); continue
            yield ("key", "esc"); i += 1; continue
        if ch == "\r":
            yield ("key", "enter")
        elif ch == "\x7f":
            yield ("key", "backspace")
        elif ch == " ":
            yield ("key", "space")
        elif ch == "\x10":
            yield ("key", "ctrl+p")
        elif ch == "\x06":
            yield ("key", "ctrl+f")
        elif ch == "\x11":
            yield ("key", "ctrl+q")
        elif ch == "\x18":
            yield ("key", "ctrl+x")
        elif ch == "\x03":
            yield ("key", "ctrl+c")
        elif ch == "\x16":
            yield ("key", "ctrl+v")
        elif ord(ch) >= 32:
            yield ("key", ch)
        i += 1

if mode == "frozen":
    # The always-pass stub: every string a check looks for, on screen, for ever.
    out.write("\x1b[2J\x1b[1;1Ha+ bhello\x1b[2;1Hsecond\x1b[5;1H> a+ b_\x1b[23;1HSearch: a b+  Destination: a b+"
              "\x1b[24;1H[Intent prompt: a+ b\u2588]\x1b[11;31HCut\x1b[12;31HCopy\x1b[13;31HPaste")
    out.flush()
    while True:
        os.read(0, 4096)
draw()
while True:
    data = os.read(0, 4096)
    if not data:
        sys.exit(0)
    for tok in tokens(data):
        key(tok)
    draw()
'''

# Mode -> the checks that must fail when the stub has that defect.
DEFECTS = {
    "drop-plus": ["A-TI1", "A-TI2", "A-TI3"],
    "drop-space-prompts": ["A-TI4", "A-TI5"],
    "no-delete": ["A-TI6"],
    "no-replace": ["A-TI7", "A-TI8"],
    "no-cut": ["A-TI9"],
    "no-paste": ["A-TI9", "A-TI10"],
    "menu-leak": ["A-TI11"],
    "menu-enter-only": ["A-TI11"],
    "menu-stuck": ["A-TI12"],
    "crash": ["A-TI11", "A-TI13"],
    "find-keeps": ["A-TI14"],
    "rclick-clears": ["A-TI15"],
}


def stub_argv(stub: Path, mode: str) -> list[str]:
    return [sys.executable, str(stub), mode]


def selftest() -> int:
    controls: list[tuple[str, bool]] = []

    def expect(label: str, got: object, want: object) -> None:
        controls.append((label, got == want))
        if got != want:
            print(f"  FAIL {label}: got {got!r}, want {want!r}", file=sys.stderr)

    # Verdict functions, on screens that are right and screens that are wrong.
    expect("the replaced span is accepted", span_replaced(["hZo", "second"]), True)
    expect("the off-by-one span `hellZo` is rejected", span_replaced(["hellZo", "second"]), False)
    expect("the span `Zo` (one cell too many) is rejected", span_replaced(["Zo", "second"]), False)
    expect("an untouched row is rejected", span_replaced(["hello", "second"]), False)
    expect("the menu is seen", menu_shown(["x", "      Cut", "      Copy", "      Paste"]), True)
    expect("a menu glued to text is not seen", menu_shown(["x Cut", "Copy", "Paste"]), False)
    expect("a missing entry is not a menu", menu_shown(["Cut", "Copy"]), False)
    expect("the palette query is read", palette_query(["x", "> a+ b_"]), "> a+ b_")
    expect("no query line reads as empty", palette_query(["x", "y"]), "")
    expect("a list row for another entry is not the query", palette_query(["> Help: Doctor", "> a+ b_"]), "> a+ b_")
    expect("row_is trims trailing blanks", row_is(["ab   "], 0, "ab"), True)
    expect("row_is rejects a longer row", row_is(["abc"], 0, "ab"), False)
    expect("a notice is found on any row", notice_shown(["a", "  Nothing selected to cut  "], "Nothing selected to cut"), True)
    expect("a missing notice is not found", notice_shown(["a", "Nothing selected"], "Nothing selected to cut"), False)
    expect("an OSC 52 payload is decoded", base64.b64decode(OSC52.findall(b"\x1b]52;c;ZWxs\x07")[0]), b"ell")

    with tempfile.TemporaryDirectory(prefix="editxr-ti-self-") as tmp:
        stub = Path(tmp) / "stub.py"
        stub.write_text(STUB, encoding="utf-8")
        results = run_checks(stub_argv(stub, "good"))
        failing = sorted(name.split()[0] for name, ok, _ in results if not ok)
        expect("the right stub passes every check", failing, [])
        for mode, must_fail in DEFECTS.items():
            results = run_checks(stub_argv(stub, mode), only=must_fail)
            passed = sorted(name.split()[0] for name, ok, _ in results if ok)
            expect(f"stub '{mode}' fails {must_fail}", passed, [])
    bad = [label for label, ok in controls if not ok]
    print(f"text input selftest: {len(controls) - len(bad)} of {len(controls)} controls passed")
    return 1 if bad else 0


def negative_control() -> int:
    """Stubs that cheat or half-fix must be rejected by the whole check."""
    problems: list[str] = []
    with tempfile.TemporaryDirectory(prefix="editxr-ti-neg-") as tmp:
        stub = Path(tmp) / "stub.py"
        stub.write_text(STUB, encoding="utf-8")
        for mode, label in (("frozen", "always-pass"), ("menu-enter-only", "partial-menu"), ("crash", "crashing")):
            results = run_checks(stub_argv(stub, mode))
            failed = [name.split()[0] for name, ok, _ in results if not ok]
            if mode == "frozen" and len(failed) != len(results):
                problems.append(f"{label} stub passed {sorted(set(CHECKS) - set(failed))}")
            if mode == "menu-enter-only" and "A-TI11" not in failed:
                problems.append(f"{label} stub passed A-TI11")
            if mode == "crash" and "A-TI13" not in failed:
                problems.append(f"{label} stub passed A-TI13")
            print(f"  {label} stub: rejected by {sorted(failed)}")
    if problems:
        print("text input negative control FAILED: " + "; ".join(problems), file=sys.stderr)
        return 1
    print("text input negative control: always-pass, partial-menu and crashing stubs rejected")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--negative-control", action="store_true")
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--check", choices=["all", *CHECKS], default="all")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.negative_control:
        return negative_control()
    if not runnable(args.binary):
        print(f"text input: no verdict, {args.binary} is not an executable (build it first)", file=sys.stderr)
        return 2
    only = None if args.check == "all" else [args.check]
    try:
        return report(run_checks([str(args.binary)], only), str(args.binary))
    except InstrumentError as exc:
        print(f"text input: no verdict -- {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
