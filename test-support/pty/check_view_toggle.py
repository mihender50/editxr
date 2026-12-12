#!/usr/bin/env python3
"""A-VT1..A-VT5: the raw-source / rendered view toggle, on the built binary.

Drives target/release/editxr in a scripted pty. Ctrl+R switches the whole
document between the rendered projection and raw source (issue #236, EARS
F-057). Every verdict reads cells and styles replayed from the recorded byte
stream, plus the bytes the editor saved. Nothing reads the editor's own state.

  A-VT1  raw source draws every line verbatim; toggling back restores the
         rendered document cells and styles, and the caret.
  A-VT2  the caret keeps its byte offset across each toggle: the same typed
         edit saves the same bytes, and the caret column does not move.
  A-VT3  the toggle costs one frame: one synchronized-update pair, no full
         clear, no more bytes than one full paint, every changed row written,
         and no document byte changed.
  A-VT4  a placed image is deleted in raw source and placed again on return,
         without a second PNG transmission.
  A-VT5  each delimiter cell carries the delimiter colour and no text cell
         does. --negative-control shows the oracle rejecting hidden delimiters.

Exit 0: every requested check passed. Exit 1: a witnessed assertion failed.
Exit 2: no verdict (no pty, no binary, or a recording the model cannot read).

Scope. Ctrl+R toggles one editor session. The binary engages the caret's line
on every key and click, so a caret line is always drawn raw. The hidden-syntax
screen column of an un-engaged caret line is therefore witnessed by the app
unit test view_toggle_a_vt2_caret_byte_invariance_and_screen_remapping and
not here. A-VT2 here checks the byte offset through saved edits and the caret
column through the replayed cursor.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

from check_kitty_display import cup_immediately_before, parse_graphics_commands, png_bytes
from check_line_numbers import BINARY, COLS, ROWS, InstrumentError, Screen, run_pty

DELIMITER_FG = 8  # DELIMITER_FG in crates/editxr-core/src/markdown_projection.rs
TOGGLE = b"\x12"  # Ctrl+R
SAVE = b"\x13"  # Ctrl+S
BEGIN_SYNC = b"\x1b[?2026h"
END_SYNC = b"\x1b[?2026l"
CLEAR_ALL = b"\x1b[2J"
DOC_ROWS = ROWS - 1  # rows 0..22 hold the document; row 23 is the status bar

# One construct per line. The second element is the set of columns the
# delimiter style must cover. Every line is ASCII, so a column is a byte index.
PROBE: list[tuple[str, set[int]]] = [
    ("# Heading", {0, 1}),
    ("plain **strong** text", {6, 7, 14, 15}),
    ("plain *emph* text", {6, 11}),
    ("plain `code` text", {6, 11}),
    ("- item one", {0, 1}),
    ("1. item two", {0, 1, 2}),
    ("```rust", set(range(7))),
    ("let x = 1;", set()),
    ("```", {0, 1, 2}),
    ("the last line", set()),
]
PROBE_TEXT = "".join(line + "\n" for line, _ in PROBE)
# What the rendered view shows for the first rows: delimiters hidden.
RENDERED_HEAD = ["Heading", "plain strong text", "plain emph text", "plain code text"]


class StyledScreen(Screen):
    """The line-number checker's grid replay, plus the foreground of each cell.

    Only the foreground is tracked, because the delimiter style is a foreground
    colour. Erasing a cell forgets its colour. Anything the base class cannot
    model still raises through require_modelled().
    """

    def __init__(self, rows: int = ROWS, cols: int = COLS) -> None:
        super().__init__(rows, cols)
        self.fg: object = None
        self.fg_grid: list[list[object]] = [[None] * cols for _ in range(rows)]

    def put(self, glyph: str, width: int = 1) -> None:
        if 0 <= self.row < self.rows and 0 <= self.col < self.cols:
            self.fg_grid[self.row][self.col] = self.fg
        super().put(glyph, width)

    def _csi(self, params: bytes, intermediate: bytes, final: bytes) -> None:
        if final == b"m" and not intermediate:
            self._sgr(params)
            return
        mark = len(self.writes)
        super()._csi(params, intermediate, final)
        if final in (b"K", b"J") and not intermediate:
            for row, col in self.writes[mark:]:
                self.fg_grid[row][col] = None

    def _sgr(self, params: bytes) -> None:
        nums = [int(p) if p.isdigit() else 0 for p in params.split(b";")] if params else [0]
        i = 0
        while i < len(nums):
            n = nums[i]
            if n in (0, 39):
                self.fg = None
            elif 30 <= n <= 37:
                self.fg = n - 30
            elif 90 <= n <= 97:
                self.fg = n - 90 + 8
            elif n == 38 and i + 2 < len(nums) and nums[i + 1] == 5:
                self.fg = nums[i + 2]
                i += 2
            elif n == 38 and i + 4 < len(nums) and nums[i + 1] == 2:
                self.fg = ("rgb", nums[i + 2], nums[i + 3], nums[i + 4])
                i += 4
            i += 1


def replay(raw: bytes) -> StyledScreen:
    screen = StyledScreen().feed(raw)
    screen.require_modelled()
    return screen


def snapshot(record: dict, phase: int) -> StyledScreen:
    return replay(record["raw"][: record["marks"][phase]])


def window(record: dict, before: int, after: int) -> bytes:
    return record["raw"][record["marks"][before] : record["marks"][after]]


def written_rows(record: dict, before: int, after: int) -> set[int]:
    """Rows the bytes between two phases wrote, counting repeated writes."""
    screen = snapshot(record, before)
    screen.writes.clear()
    screen.feed(window(record, before, after))
    screen.require_modelled()
    return {row for row, _ in screen.writes}


def changed_rows(before: Screen, after: Screen) -> set[int]:
    """Rows whose text or foreground differ, enumerated over every frame row."""
    return {
        row
        for row in range(ROWS)
        if before.line(row) != after.line(row) or before.fg_grid[row] != after.fg_grid[row]  # type: ignore[attr-defined]
    }


def full_paint_length(startup: bytes) -> int:
    """Bytes of the first full paint: its synchronized-update pair, if it has one.

    The startup recording also holds terminal mode setup. When the first paint
    is not wrapped in a pair, the whole startup recording is the bound. That is
    a looser bound, never a tighter one.
    """
    begin = startup.find(BEGIN_SYNC)
    end = startup.find(END_SYNC, begin + 1) if begin >= 0 else -1
    if begin >= 0 and end >= 0:
        return end + len(END_SYNC) - begin
    return len(startup)


# ---------------------------------------------------------------------------
# Verdicts. Pure functions of recorded data, so selftest can feed them bad data.
# ---------------------------------------------------------------------------


def style_problems(screen: StyledScreen, spec: list[tuple[str, set[int]]] = PROBE) -> list[str]:
    """A-VT1 text and A-VT5 style oracle for raw source."""
    problems = []
    for row, (line, delimiter_cols) in enumerate(spec):
        if screen.line(row) != line:
            problems.append(f"A-VT5 row {row}: text {screen.line(row)!r}, want verbatim {line!r}")
            continue
        for col in range(len(line)):
            has = screen.fg_grid[row][col] == DELIMITER_FG
            want = col in delimiter_cols
            if has != want:
                kind = "delimiter" if want else "text"
                problems.append(
                    f"A-VT5 row {row} col {col} ({line[col]!r}): {kind} cell "
                    f"{'lacks' if want else 'carries'} the delimiter colour; fg={screen.fg_grid[row][col]!r}"
                )
    return problems


def roundtrip_problems(rendered: StyledScreen, raw: StyledScreen, back: StyledScreen) -> list[str]:
    problems = style_problems(raw)
    for row, want in enumerate(RENDERED_HEAD):
        if rendered.line(row) != want:
            problems.append(f"A-VT1 rendered row {row}: {rendered.line(row)!r}, want {want!r}; the rendered view must hide delimiters")
    for row in range(DOC_ROWS):
        if back.line(row) != rendered.line(row) or back.fg_grid[row] != rendered.fg_grid[row]:
            problems.append(f"A-VT1 row {row}: toggling back did not restore the rendered cells or styles")
    if (back.row, back.col) != (rendered.row, rendered.col):
        problems.append(f"A-VT1 caret {(back.row, back.col)} after the round trip, want {(rendered.row, rendered.col)}")
    return problems


def one_frame_problems(
    label: str, emitted: bytes, full_paint: int, changed: set[int], written: set[int]
) -> list[str]:
    """A-VT3 verdict for one toggle: the bytes it emitted and the rows it wrote."""
    problems = []
    begins, ends = emitted.count(BEGIN_SYNC), emitted.count(END_SYNC)
    if (begins, ends) != (1, 1):
        problems.append(f"A-VT3 {label}: {begins} sync begin / {ends} sync end, want exactly one pair (one frame)")
    if emitted.count(CLEAR_ALL):
        problems.append(f"A-VT3 {label}: {emitted.count(CLEAR_ALL)} full-screen clear, want 0")
    if not emitted:
        problems.append(f"A-VT3 {label}: the toggle emitted nothing")
    if len(emitted) > full_paint:
        problems.append(f"A-VT3 {label}: emitted {len(emitted)} bytes, more than one full paint ({full_paint})")
    if len(changed) < 2:
        problems.append(f"A-VT3 {label}: only rows {sorted(changed)} differ, so the frame count measures no real change")
    missing = changed - written
    if missing:
        problems.append(f"A-VT3 {label}: rows {sorted(missing)} differ but were not written")
    return problems


def saved_problems(tag: str, saved: bytes, want: bytes) -> list[str]:
    if saved == want:
        return []
    return [f"{tag}: saved bytes {saved!r}, want {want!r}"]


def image_problems(commands: list[dict], marks: list[int], screens: dict, source_line: str) -> list[str]:
    """A-VT4 verdict: marks[0..2] are the end of startup, raw and rendered phases."""
    problems = []

    def in_phase(lo: int, hi: int, *actions: str) -> list[dict]:
        return [c for c in commands if lo <= c["start"] < hi and c["keys"].get("a") in actions]

    placed = [c for c in commands if c["keys"].get("a") == "T"]
    if len(placed) != 1:
        problems.append(f"A-VT4 expected one PNG transmission over the whole run, got {len(placed)}")
    if len(in_phase(0, marks[0], "T", "p")) != 1:
        problems.append("A-VT4 startup did not place the image exactly once")
    if not in_phase(marks[0], marks[1], "d"):
        problems.append("A-VT4 entering raw source did not delete the placement")
    if in_phase(marks[0], marks[1], "T", "p"):
        problems.append("A-VT4 raw source placed an image")
    back = in_phase(marks[1], marks[2], "T", "p")
    if [c["keys"].get("a") for c in back] != ["p"]:
        problems.append(f"A-VT4 return placed {[c['keys'].get('a') for c in back]!r}, want exactly one a=p and no transmission")
    if screens["raw"].line(1) != source_line:
        problems.append(f"A-VT4 raw row 1 {screens['raw'].line(1)!r}, want the verbatim image source")
    if screens["raw"].line(2) != "after":
        problems.append(f"A-VT4 raw row 2 {screens['raw'].line(2)!r}, want 'after'")
    return problems


# ---------------------------------------------------------------------------
# Checks on the built binary
# ---------------------------------------------------------------------------


def mouse_click(row: int, col: int) -> bytes:
    return f"\x1b[<0;{col + 1};{row + 1}M".encode()


def check_verbatim_roundtrip(doc: Path, seconds: float) -> list[str]:
    doc.write_text(PROBE_TEXT, encoding="utf-8")
    record = run_pty(doc, [TOGGLE, TOGGLE], seconds)
    rendered, raw, back = (snapshot(record, i) for i in range(3))
    return roundtrip_problems(rendered, raw, back)


def check_highlight(doc: Path, seconds: float) -> list[str]:
    doc.write_text(PROBE_TEXT, encoding="utf-8")
    record = run_pty(doc, [TOGGLE], seconds)
    return style_problems(snapshot(record, 1))


def check_caret(doc: Path, seconds: float) -> list[str]:
    # "café" holds a two-byte glyph, so a screen column and a byte offset differ
    # on this line. The expected bytes come from the text, not from a product run.
    text = "# café zebra\n**bold** tail\n"
    want = "# café xzebra\n**bold** tail\n".encode()
    click_rendered = mouse_click(0, 5)  # before 'z' in "café zebra"
    click_raw = mouse_click(0, 7)  # before 'z' in "# café zebra"
    cases = {
        "no toggle": ([click_rendered, b"x", SAVE], {1: (0, 7)}),
        "toggle after click": ([click_rendered, TOGGLE, b"x", SAVE], {1: (0, 7), 2: (0, 7)}),
        "click in raw": ([TOGGLE, click_raw, b"x", SAVE], {2: (0, 7)}),
        "two toggles": ([click_rendered, TOGGLE, TOGGLE, b"x", SAVE], {1: (0, 7), 2: (0, 7), 3: (0, 7)}),
    }
    problems = []
    for tag, (keys, carets) in cases.items():
        doc.write_text(text, encoding="utf-8")
        record = run_pty(doc, keys, seconds)
        problems += saved_problems(f"A-VT2 {tag}", doc.read_bytes(), want)
        for phase, expected in carets.items():
            screen = snapshot(record, phase)
            if (screen.row, screen.col) != expected:
                problems.append(f"A-VT2 {tag}: caret {(screen.row, screen.col)} at phase {phase}, want {expected}")
    return problems


def check_one_frame(doc: Path, seconds: float) -> list[str]:
    doc.write_text(PROBE_TEXT, encoding="utf-8")
    # 'x' makes the document dirty first, so the saved bytes can show whether a
    # toggle added or removed anything. The caret opens over 'H' of "Heading".
    record = run_pty(doc, [b"x", TOGGLE, TOGGLE, SAVE], seconds)
    want = PROBE_TEXT.replace("# Heading", "# xHeading", 1).encode()
    problems = saved_problems("A-VT3 saved bytes after two toggles", doc.read_bytes(), want)
    full = full_paint_length(record["raw"][: record["marks"][0]])
    for label, phase in (("to raw", 2), ("to rendered", 3)):
        before, after = snapshot(record, phase - 1), snapshot(record, phase)
        problems += one_frame_problems(
            label,
            window(record, phase - 1, phase),
            full,
            changed_rows(before, after),
            written_rows(record, phase - 1, phase),
        )
    return problems


def check_image(doc: Path, seconds: float) -> list[str]:
    source_line = "![cat](cat.png){width=20c height=4c}"
    (doc.parent / "cat.png").write_bytes(png_bytes(8, 8))
    doc.write_text(f"before\n{source_line}\nafter\n", encoding="utf-8")
    record = run_pty(doc, [TOGGLE, TOGGLE], seconds, graphics=True)
    commands = parse_graphics_commands(record["raw"])
    screens = {"start": snapshot(record, 0), "raw": snapshot(record, 1), "back": snapshot(record, 2)}
    problems = image_problems(commands, record["marks"], screens, source_line)
    for row in range(DOC_ROWS):
        if screens["back"].line(row) != screens["start"].line(row):
            problems.append(f"A-VT4 row {row}: toggling back did not restore the rendered cells")
    back = [c for c in commands if record["marks"][1] <= c["start"] < record["marks"][2] and c["keys"].get("a") == "p"]
    if back:
        at = cup_immediately_before(record["raw"], back[0]["start"])
        if at != (1, 0) or back[0]["keys"].get("c") != "20" or back[0]["keys"].get("r") != "4":
            problems.append(f"A-VT4 re-placement at {at} keys={back[0]['keys']!r}; want row=1 col=0 20x4")
    return problems


# ---------------------------------------------------------------------------
# Negative control and selftest
# ---------------------------------------------------------------------------


def build_screen(rows: list[tuple[str, set[int]]], hide: bool = False, uniform: bool = False) -> StyledScreen:
    """Replay a synthetic recording of PROBE-shaped rows through the real parser.

    hide=True is the rendered view: delimiter cells are not drawn at all.
    uniform=True paints every cell in the delimiter colour.
    """
    raw = b""
    for row, (line, cols) in enumerate(rows):
        raw += f"\x1b[{row + 1};1H".encode()
        for col, glyph in enumerate(line):
            if hide and col in cols:
                continue
            on = uniform or col in cols
            raw += (f"\x1b[38;5;{DELIMITER_FG}m" if on else "\x1b[39m").encode() + glyph.encode()
    screen = StyledScreen().feed(raw)
    screen.require_modelled()
    return screen


def negative_control() -> int:
    correct = build_screen(PROBE)
    hidden = build_screen(PROBE, hide=True)
    accepted = not style_problems(correct)
    rejected = style_problems(hidden)
    if not accepted or not rejected:
        print("view toggle negative control: FAILED -- the A-VT5 oracle is not discriminating")
        return 1
    print(f"view toggle negative control: styled delimiters accepted; hidden delimiters rejected ({rejected[0]})")
    return 0


def selftest() -> int:
    checks: list[tuple[str, bool]] = []

    def expect(label: str, got, want) -> None:
        checks.append((label, got == want))
        if got != want:
            print(f"  FAIL {label}: {got!r}, want {want!r}", file=sys.stderr)

    # The grid and style replay.
    s = StyledScreen(2, 10).feed(b"\x1b[38;5;8mab\x1b[0mcd\x1b[39me\x1b[90mf\x1b[31mg")
    expect("fg of indexed 8", s.fg_grid[0][0:2], [8, 8])
    expect("fg after reset", s.fg_grid[0][2:5], [None, None, None])
    expect("fg of bright black 90", s.fg_grid[0][5], 8)
    expect("fg of red 31", s.fg_grid[0][6], 1)
    expect("fg of rgb", StyledScreen(2, 4).feed(b"\x1b[38;2;1;2;3mx").fg_grid[0][0], ("rgb", 1, 2, 3))
    expect("erase forgets the colour", StyledScreen(2, 6).feed(b"\x1b[38;5;8mabc\x1b[1;2H\x1b[K").fg_grid[0], [8, None, None, None, None, None])
    expect("text replay", StyledScreen(2, 10).feed(b"\x1b[38;5;8mab").line(0), "ab")
    for label, raw in (("unknown CSI", b"\x1b[5X"), ("unknown mode", b"\x1b[?9999h"), ("truncated APC", b"\x1b_Ga=T")):
        try:
            StyledScreen().feed(raw).require_modelled()
            blocked = False
        except InstrumentError:
            blocked = True
        expect(f"{label} blocks a verdict", blocked, True)

    # A-VT5 and A-VT1 oracle: accepts the right grid, rejects each wrong one.
    correct = build_screen(PROBE)
    expect("A-VT5 accepts styled delimiters", style_problems(correct), [])
    expect("A-VT5 rejects hidden delimiters", bool(style_problems(build_screen(PROBE, hide=True))), True)
    expect("A-VT5 rejects an all-delimiter-colour grid", bool(style_problems(build_screen(PROBE, uniform=True))), True)
    flat = build_screen([(line, set()) for line, _ in PROBE])
    expect("A-VT5 rejects an unstyled grid", bool(style_problems(flat)), True)
    swapped = build_screen([(line, {c for c in range(len(line)) if c not in cols}) for line, cols in PROBE])
    expect("A-VT5 rejects delimiter colour on text cells", bool(style_problems(swapped)), True)
    expect("negative control passes", negative_control(), 0)

    # A-VT1 round trip.
    rendered = build_screen([(t, set()) for t in RENDERED_HEAD])
    expect("A-VT1 accepts a faithful round trip", roundtrip_problems(rendered, correct, rendered), [])
    changed_back = build_screen([("x" + t, set()) for t in RENDERED_HEAD])
    expect("A-VT1 rejects a round trip that changes a cell", any("toggling back" in p for p in roundtrip_problems(rendered, correct, changed_back)), True)
    expect("A-VT1 rejects a rendered view that shows delimiters", any("hide delimiters" in p for p in roundtrip_problems(correct, correct, correct)), True)

    # A-VT3 verdict.
    one = BEGIN_SYNC + b"\x1b[1;1Hx" + END_SYNC
    rows = {0, 23}
    expect("A-VT3 accepts one frame", one_frame_problems("t", one, 5000, rows, rows), [])
    expect("A-VT3 rejects two frames", bool(one_frame_problems("t", one + one, 5000, rows, rows)), True)
    expect("A-VT3 rejects a full clear", bool(one_frame_problems("t", BEGIN_SYNC + CLEAR_ALL + END_SYNC, 5000, rows, rows)), True)
    expect("A-VT3 rejects more than a full paint", bool(one_frame_problems("t", one, 5, rows, rows)), True)
    expect("A-VT3 rejects an empty toggle", bool(one_frame_problems("t", b"", 5000, rows, rows)), True)
    expect("A-VT3 rejects an unwritten changed row", bool(one_frame_problems("t", one, 5000, rows, {0})), True)
    expect("A-VT3 rejects a toggle that changes nothing", bool(one_frame_problems("t", one, 5000, {0}, {0})), True)
    expect("full paint length is one pair", full_paint_length(b"modes" + one + b"tail"), len(one))
    expect("full paint length falls back to the startup recording", full_paint_length(b"abc"), 3)
    expect("saved bytes match", saved_problems("t", b"a", b"a"), [])
    expect("saved bytes differ", bool(saved_problems("t", b"ab", b"a")), True)

    # A-VT4 verdict.
    def cmd(action: str, start: int) -> dict:
        return {"keys": {"a": action}, "start": start}

    marks = [100, 200, 300]
    good = [cmd("T", 10), cmd("d", 150), cmd("p", 250)]
    raw_screen = StyledScreen(4, 40).feed(b"\x1b[1;1Hbefore\x1b[2;1Hsrc\x1b[3;1Hafter")
    screens = {"raw": raw_screen}
    expect("A-VT4 accepts delete then re-place", image_problems(good, marks, screens, "src"), [])
    expect("A-VT4 rejects a missing delete", bool(image_problems([cmd("T", 10), cmd("p", 250)], marks, screens, "src")), True)
    expect("A-VT4 rejects a retransmission on return", bool(image_problems([cmd("T", 10), cmd("d", 150), cmd("T", 250)], marks, screens, "src")), True)
    expect("A-VT4 rejects a placement in raw source", bool(image_problems([cmd("T", 10), cmd("d", 150), cmd("p", 160), cmd("p", 250)], marks, screens, "src")), True)
    expect("A-VT4 rejects a missing re-place", bool(image_problems([cmd("T", 10), cmd("d", 150)], marks, screens, "src")), True)
    expect("A-VT4 rejects a placeholder in place of the source", bool(image_problems(good, marks, screens, "other")), True)

    failed = [label for label, ok in checks if not ok]
    print(f"view toggle selftest: {len(checks) - len(failed)} of {len(checks)} controls passed")
    return 1 if failed else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--negative-control", action="store_true")
    parser.add_argument("--check", choices=("all", "A-VT1", "A-VT2", "A-VT3", "A-VT4", "A-VT5"), default="all")
    parser.add_argument("--seconds", type=float, default=1.2, help="initial PTY settling window")
    args = parser.parse_args()
    if args.selftest:
        return selftest()
    if args.negative_control:
        return negative_control()
    if not hasattr(os, "openpty") or not BINARY.exists():
        print("view toggle: no verdict -- requires a PTY and target/release/editxr", file=sys.stderr)
        return 2
    import tempfile

    problems: list[str] = []
    try:
        # HOME survives WSL restarts; the test creates no evidence in /tmp.
        with tempfile.TemporaryDirectory(prefix="ex-view-toggle-", dir=Path.home()) as tmp:
            doc = Path(tmp) / "probe.md"
            checks = {
                "A-VT1": lambda: check_verbatim_roundtrip(doc, args.seconds),
                "A-VT2": lambda: check_caret(doc, args.seconds),
                "A-VT3": lambda: check_one_frame(doc, args.seconds),
                "A-VT4": lambda: check_image(doc, args.seconds),
                "A-VT5": lambda: check_highlight(doc, args.seconds),
            }
            for name, check in checks.items():
                if args.check in ("all", name):
                    failures = check()
                    problems.extend(failures)
                    print(f"{name}: {'FAILED' if failures else 'verified'}")
                    for failure in failures:
                        print(f"  FAIL {failure}", file=sys.stderr)
    except InstrumentError as error:
        print(f"view toggle: no verdict -- {error}", file=sys.stderr)
        return 2
    if problems:
        print(f"view toggle: FAILED -- {len(problems)} assertions", file=sys.stderr)
        return 1
    print(f"view toggle: verified {args.check} (PTY cells, styles, saved bytes and graphics)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
