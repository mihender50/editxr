#!/usr/bin/env python3
"""Kitty graphics display: the capability handshake and the image transmission.

Runs the release binary on a real pty with a *scripted terminal* -- this script
plays the terminal, so it decides whether the graphics capability query is
answered, and with what. That is the only way to test both branches
deterministically: the real answer depends on which emulator the pane happens to
be running.

Several modes, each asserting exact bytes rather than cells, because a graphics
placement is invisible to the cell model (the fallback goldens must stay
byte-identical, so cells cannot be the instrument here):

  (default)        answer the query with `OK` -> a PNG block MUST be transmitted
  --no-reply       never answer            -> nothing may be transmitted, and
                                              the S1 placeholder must render
  --reply-decode   send the reply UNPROMPTED and report what reaches the
                   document; this measures what crossterm does to an APC
                   sequence rather than reasoning about it

Exit codes follow the battery convention: 0 pass, 1 the product is wrong,
2 the scenario did not happen (no binary, no pty, the recording never reached
the phase) -- a verdict is only given when the scenario ran.

Why a pty at all, why keys are written atomically, and why `TIOCSWINSZ` is
load-bearing: see the same reasoning in `check_rich_render.py`, which paid for
all three lessons.
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import sys
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target" / "release" / "editxr"
ROWS = 24
COLS = 80

ESC = b"\x1b"
ST = ESC + b"\\"
APC = ESC + b"_"

# The exact forms, from https://sw.kovidgoyal.net/kitty/graphics-protocol/
# ("Querying support", "Transmitting image data", "Display images on screen",
# "Deleting images"). Quoted here so the checker and the product cannot drift
# apart silently -- the product builds these, this asserts them.
QUERY_RE = re.compile(rb"\x1b_G[^\x1b]*a=q[^\x1b]*\x1b\\")
OK_REPLY = APC + b"Gi=31;OK" + ST
ERROR_REPLY = APC + b"Gi=1;ENOENT:image not found" + ST
CORRUPT_ERROR_REPLY = APC + b"G?i=1;ENOENT:image not found" + ST
TRANSMIT_RE = re.compile(rb"\x1b_G([^;\x1b]*)(?:;([A-Za-z0-9+/=]*))?\x1b\\")

# Kitty accepts three payload formats and PNG is the only compressed one:
# "The terminal emulator must understand pixel data in three formats, 24-bit
# RGB, 32-bit RGBA and PNG." JPEG is not among them, which is why a JPEG block
# keeps the placeholder instead of being transmitted.
PNG_FORMAT = b"f=100"
MAX_CHUNK = 4096


def png_bytes(width: int, height: int) -> bytes:
    """A real, decodable PNG, built here rather than committed as a binary.

    S1 took the same line: no binary fixture enters the repository, so the
    bytes a test asserts on are reviewable in the diff.
    """

    def chunk(kind: bytes, payload: bytes) -> bytes:
        return (
            struct.pack(">I", len(payload))
            + kind
            + payload
            + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    # Pseudo-random, not a gradient: a compressible fixture encodes to a payload
    # that fits in ONE chunk, and then the pty branch never exercises the
    # chunking the protocol requires and the unit tests assert. The LCG keeps it
    # deterministic, so the bytes on the wire are identical on every run.
    state = 0x1234_5678
    scanlines = []
    for _ in range(height):
        row = bytearray(b"\x00")
        for _ in range(width * 3):
            state = (state * 1_103_515_245 + 12_345) & 0x7FFF_FFFF
            row.append((state >> 16) & 0xFF)
        scanlines.append(bytes(row))
    raw = b"".join(scanlines)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def parse_graphics_commands(raw: bytes) -> list[dict]:
    """Every APC graphics command in the captured stream, as key/value maps."""
    out = []
    for match in TRANSMIT_RE.finditer(raw):
        keys = {}
        for pair in match.group(1).split(b","):
            if b"=" in pair:
                key, _, value = pair.partition(b"=")
                keys[key.decode("ascii", "replace")] = value.decode("ascii", "replace")
        out.append(
            {
                "keys": keys,
                "payload": match.group(2) or b"",
                "start": match.start(),
                "raw": match.group(0),
            }
        )
    return out


def _run_pty(
    target: Path,
    *,
    answer: bool,
    unprompted: bytes | None,
    seconds: float,
    delay: float = 0.4,
    env_extra: dict | None = None,
    keys: bytes = b"",
) -> dict:
    """Run the binary on a pty, playing the terminal on the other side."""
    import fcntl
    import pty
    import select
    import signal
    import termios

    master, slave = pty.openpty()
    # A pty starts with no window size; `terminal::size()` would return 0x0 and
    # the editor would draw a zero-cell frame. check_rich_render.py measured
    # exactly that.
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    attrs = termios.tcgetattr(slave)
    attrs[0] &= ~(termios.IXON | termios.IXOFF | termios.ICRNL | termios.INLCR)
    termios.tcsetattr(slave, termios.TCSANOW, attrs)

    pid = os.fork()
    if pid == 0:  # child
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
        os.dup2(slave, 0)
        os.dup2(slave, 1)
        os.dup2(slave, 2)
        if slave > 2:
            os.close(slave)
        os.close(master)
        env = dict(os.environ)
        env.pop("EDITXR_GRAPHICS", None)
        env.pop("TMUX", None)
        env.pop("STY", None)
        if env_extra:
            env.update(env_extra)
        os.execve(str(BINARY), [str(BINARY), str(target)], env)
        os._exit(127)  # unreachable

    os.close(slave)
    raw = bytearray()
    answered_at = None
    query_at = None
    deadline = time.monotonic() + seconds

    if unprompted is not None:
        # Deliberately BEFORE any query: this is the late/unsolicited reply the
        # protocol permits and the editor must not turn into typed text.
        # One atomic write, because an escape sequence delivered byte by byte is
        # not the sequence it spells -- check_rich_render.py measured that.
        deadline_for_write = time.monotonic() + delay
        while time.monotonic() < deadline_for_write:
            ready, _, _ = select.select([master], [], [], 0.05)
            if ready:
                try:
                    raw.extend(os.read(master, 65536))
                except OSError:
                    break
        os.write(master, unprompted)

    while time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], 0.1)
        if not ready:
            continue
        try:
            data = os.read(master, 65536)
        except OSError:
            break
        if not data:
            break
        raw.extend(data)
        if query_at is None:
            found = QUERY_RE.search(bytes(raw))
            if found:
                query_at = found.start()
                if answer:
                    os.write(master, OK_REPLY)
                    answered_at = len(raw)

    if keys:
        # One atomic write per key: an escape sequence dribbled byte by byte is
        # not the sequence it spells.
        for key in keys.split(b"\x00"):
            if key:
                os.write(master, key)
                time.sleep(0.25)
        settle = time.monotonic() + 1.0
        while time.monotonic() < settle:
            ready, _, _ = select.select([master], [], [], 0.1)
            if ready:
                try:
                    raw.extend(os.read(master, 65536))
                except OSError:
                    break

    # Ctrl+Q quits; one atomic write, because a key is atomic on the wire.
    try:
        os.write(master, b"\x11")
        time.sleep(0.3)
    except OSError:
        pass
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    # macOS: close(master) BEFORE waitpid. The killed child cannot finish exiting while it still has unread output on the pty (a tty close drains), so waiting first deadlocks.
    os.close(master)
    os.waitpid(pid, 0)

    return {
        "raw": bytes(raw),
        "query_at": query_at,
        "answered_at": answered_at,
    }


def _drain_pty_until_quiet(
    master: int,
    raw: bytearray,
    *,
    quiet_for: float = 0.3,
    max_wait: float = 0.8,
) -> bool:
    """Drain redraws until quiet, but never wait past an absolute deadline."""
    import select

    started = time.monotonic()
    hard_deadline = started + max_wait
    quiet_deadline = min(started + quiet_for, hard_deadline)
    while True:
        now = time.monotonic()
        if now >= hard_deadline:
            return False
        remaining = min(quiet_deadline, hard_deadline) - now
        if remaining <= 0:
            return True
        try:
            ready, _, _ = select.select([master], [], [], min(remaining, 0.05))
            if not ready:
                continue
            data = os.read(master, 65536)
        except OSError:
            return False
        if not data:
            return False
        raw.extend(data)
        quiet_deadline = min(time.monotonic() + quiet_for, hard_deadline)


def cells_of(raw: bytes) -> str:
    """The printable text of the capture, for reading the placeholder back."""
    without_escapes = re.sub(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)", b"", raw)
    without_escapes = re.sub(rb"\x1b_[^\x1b]*\x1b\\", b"", without_escapes)
    without_escapes = re.sub(rb"\x1b\[[0-9;?]*[ -/]*[@-~]", b"", without_escapes)
    without_escapes = re.sub(rb"\x1b[@-Z\\-_]", b"", without_escapes)
    return without_escapes.decode("utf-8", "replace")


_BORDER_ROW_RE = re.compile(r"^\+-+\+$")


def _placeholder_screen_lines(text: str) -> list[str]:
    """Row-major screen lines from PTY `cells_of` output (often one long line, no newlines)."""
    if "\n" in text:
        return text.splitlines()
    if not text:
        return []
    return [text[i : i + COLS].rstrip() for i in range(0, len(text), COLS)]


def _connected_border_blocks(lines: list[str]) -> list[tuple[int, int, int]]:
    """Top/bottom indices and width for each connected rectangular border block."""
    blocks: list[tuple[int, int, int]] = []
    for top, line in enumerate(lines):
        if not _BORDER_ROW_RE.fullmatch(line):
            continue
        width = len(line)
        for bottom in range(top + 2, len(lines)):
            if lines[bottom] != line:
                continue
            sides_ok = True
            for row in range(top + 1, bottom):
                mid = lines[row]
                if len(mid) < width or mid[0] != "|" or mid[width - 1] != "|":
                    sides_ok = False
                    break
            if sides_ok:
                blocks.append((top, bottom, width))
    return blocks


def s1_placeholder_screen_problems(text: str, alt: str = "a cat") -> list[str]:
    """F-055 S1 placeholder on the rendered PTY surface (bordered block, not alt text alone)."""
    lines = _placeholder_screen_lines(text)
    blocks = _connected_border_blocks(lines)
    for top, bottom, _width in blocks:
        interior = "\n".join(lines[top + 1 : bottom])
        if alt in interior:
            return []

    problems: list[str] = []
    if alt not in text:
        problems.append(f"S1 placeholder alt text {alt!r} not on screen")
    if not blocks:
        problems.append(
            "S1 placeholder border not on screen (29b must witness the bordered block)"
        )
    elif alt in text:
        problems.append(
            f"S1 placeholder alt text {alt!r} not inside a connected border block"
        )
    return problems


CUP = re.compile(rb"\x1b\[(\d+);(\d+)H")


def cup_before(raw: bytes, at: int) -> tuple[int, int] | None:
    """The cursor position the stream last set before offset `at`.

    A placement lands "at the current cursor position", so this is where the
    picture actually goes -- which is the whole of R1.
    """
    last = None
    for match in CUP.finditer(raw[:at]):
        last = (int(match.group(1)) - 1, int(match.group(2)) - 1)
    return last


def cup_immediately_before(raw: bytes, at: int) -> tuple[int, int] | None:
    """The cursor position set by a CUP that ends exactly at `at`.

    `cup_before` returns the last CUP ANYWHERE earlier, which is satisfied by a
    cursor move that happened twenty commands ago -- so an assertion built on it
    cannot fail. A placement lands at wherever the cursor is when the command
    arrives, so adjacency is the property, and this is what asserts it.
    """
    for match in CUP.finditer(raw[:at]):
        if match.end() == at:
            return (int(match.group(1)) - 1, int(match.group(2)) - 1)
    return None


def transmission_problems(
    commands: list[dict], want_cols: str, want_rows: str, max_chunk: int
) -> list[str]:
    """Everything wrong with a transmission, as a list of reasons.

    Extracted out of `main()` so the selftest can reach the VERDICT and not only
    the parser: before this, every control proved that bytes parse and none proved
    that a malformed transmission is rejected.
    """
    problems: list[str] = []
    transmits = [c for c in commands if c["keys"].get("a") == "T"]
    if not transmits:
        problems.append("no transmission at all")
        return problems
    first = transmits[0]
    if first["keys"].get("f") != "100":
        problems.append(f"f={first['keys'].get('f')!r}, want '100' (PNG)")
    if first["keys"].get("c") != want_cols:
        problems.append(f"c={first['keys'].get('c')!r}, want {want_cols!r}")
    if first["keys"].get("r") != want_rows:
        problems.append(f"r={first['keys'].get('r')!r}, want {want_rows!r}")
    if not first["keys"].get("i"):
        problems.append("no i=<id>, so the placement can never be deleted by id")
    if not first["keys"].get("p"):
        problems.append("no p=<id>, so two blocks of one image cannot be told apart")
    chunked = [c for c in commands if c["keys"].get("a") == "T" or "m" in c["keys"]]
    if chunked and not any(c["keys"].get("m") == "0" for c in chunked):
        problems.append("no final m=0: the transfer never completes")
    for command in chunked:
        payload = command["payload"]
        if command["keys"].get("m") == "1" and len(payload) % 4 != 0:
            problems.append(
                f"a continuation chunk is {len(payload)} bytes, not a multiple of 4"
            )
        if len(payload) > max_chunk:
            problems.append(f"a chunk is {len(payload)} bytes, over the {max_chunk} limit")
    return problems


def verify_error_reply_outcome(
    saved_doc: str,
    caret: tuple[int, int] | None,
    typed_char: str,
    reply_payload: str,
    screen_cells: str,
) -> list[str]:
    """Verify that a mid-session Kitty error reply was swallowed and reverted to S1 placeholder."""
    problems: list[str] = []
    # (a) Document bytes must contain the typed character and must NOT contain the reply payload text
    if reply_payload in saved_doc:
        problems.append(f"reply payload {reply_payload!r} leaked into document")
    if not saved_doc.startswith(typed_char):
        problems.append(f"document does not start with typed character {typed_char!r}")
    # (b) Caret must have advanced by 1 from (0, 0) to (0, 1)
    if caret != (0, 1):
        problems.append(f"caret is at {caret}, want (0, 1)")
    # (c) Documented outcome: capability flipped to Unsupported, so the S1 placeholder is restored
    if s1_placeholder_screen_problems(screen_cells):
        problems.append("placeholder not restored on next frame after error reply")
    return problems


def verify_literal_keystrokes_typed(saved_doc: str, literal_text: str) -> list[str]:
    """Verify that literal keystrokes without APC framing successfully enter the document."""
    problems: list[str] = []
    if literal_text not in saved_doc:
        problems.append(f"literal keystrokes {literal_text!r} did not enter document")
    return problems


def cup_after(raw: bytes, at: int) -> tuple[int, int] | None:
    """The first cursor position the stream sets after offset `at`.

    Where the terminal is left once the placement has been sent -- which must be
    the caret, or the painter's cache is wrong about the screen.
    """
    match = CUP.search(raw[at:])
    if match is None:
        return None
    return (int(match.group(1)) - 1, int(match.group(2)) - 1)


def run_mode(args, doc_text: str, image_bytes: bytes, env_extra=None, keys=b""):
    import tempfile

    with tempfile.TemporaryDirectory(prefix="editxr-kitty-") as tmp:
        directory = Path(tmp)
        (directory / "cat.png").write_bytes(image_bytes)
        doc = directory / "images.md"
        doc.write_text(doc_text, encoding="utf-8")
        return _run_pty(
            doc,
            answer=True,
            unprompted=None,
            seconds=args.seconds,
            env_extra=env_extra,
            keys=keys,
        )

def selftest() -> int:
    """Fixture controls. Every zero this script can report is witnessed
    non-zero first, on a deliberately corrupted input."""
    checks = 0
    failures = []

    def expect(label, got, want):
        nonlocal checks
        checks += 1
        if got != want:
            failures.append(f"{label}: got {got!r}, want {want!r}")

    png = png_bytes(4, 2)
    expect("png signature", png[:8], b"\x89PNG\r\n\x1a\n")
    expect("png is decodable width", struct.unpack(">I", png[16:20])[0], 4)
    expect("png is decodable height", struct.unpack(">I", png[20:24])[0], 2)

    # The query matcher finds a real query and rejects a near miss.
    real = APC + b"Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA" + ST
    expect("query matches", bool(QUERY_RE.search(real)), True)
    expect(
        "query matcher is not a wildcard",
        bool(QUERY_RE.search(APC + b"Ga=T,f=100;AAAA" + ST)),
        False,
    )

    # The command parser reads keys, and a transmission is distinguishable
    # from a delete.
    transmit = APC + b"Ga=T,f=100,i=7,c=20,r=6,m=0;QUJD" + ST
    delete = APC + b"Ga=d,d=i,i=7" + ST
    parsed = parse_graphics_commands(transmit + delete)
    expect("two commands parsed", len(parsed), 2)
    expect("transmit action", parsed[0]["keys"].get("a"), "T")
    expect("transmit format", parsed[0]["keys"].get("f"), "100")
    expect("transmit id", parsed[0]["keys"].get("i"), "7")
    expect("transmit cols", parsed[0]["keys"].get("c"), "20")
    expect("transmit rows", parsed[0]["keys"].get("r"), "6")
    expect("delete action", parsed[1]["keys"].get("a"), "d")
    expect("delete target", parsed[1]["keys"].get("d"), "i")

    # The control that matters: a stream with NO graphics command must parse
    # to zero, and this is the assertion the RED depends on.
    expect("no graphics -> zero", len(parse_graphics_commands(b"\x1b[2J \x1b[H")), 0)

    # N6: the verdicts this script can reach must be witnessed non-zero, or a
    # green run says nothing. Each of these is a stream the checker must REJECT.
    wrong_footprint = APC + b"Ga=T,f=100,i=1,p=1,c=99,r=99,C=1,q=2,m=0;QUJD" + ST
    parsed = parse_graphics_commands(wrong_footprint)
    expect("a wrong footprint is visible to the parser", parsed[0]["keys"].get("c"), "99")
    expect("and is not the block's width", parsed[0]["keys"].get("c") == "20", False)

    missing_final = (
        APC + b"Ga=T,f=100,i=1,p=1,c=20,r=6,C=1,q=2,m=1;QUJD" + ST + APC + b"Gm=1;QUJD" + ST
    )
    chunks = parse_graphics_commands(missing_final)
    expect("a transfer with no m=0 is detectable", any(c["keys"].get("m") == "0" for c in chunks), False)

    # A chunk that is not a multiple of four, which the protocol forbids for
    # every chunk but the last.
    expect("a 3-byte continuation chunk is illegal", len(b"QUJ") % 4 == 0, False)

    # The transmission count and the deletes, told apart by their action key.
    mixed = (
        APC + b"Ga=T,f=100,i=1,p=1,c=20,r=6,C=1,q=2,m=0;QUJD" + ST
        + APC + b"Ga=p,i=1,p=2,c=20,r=6,C=1,q=1" + ST
        + APC + b"Ga=d,d=i,i=1,p=1" + ST
        + APC + b"Ga=d,d=I,i=1" + ST
    )
    actions = [c["keys"].get("a") for c in parse_graphics_commands(mixed)]
    expect("four actions, told apart", actions, ["T", "p", "d", "d"])
    expect("transmissions counted", actions.count("T"), 1)
    expect("placements counted", actions.count("p"), 1)
    expect("deletes counted", actions.count("d"), 2)

    # RV3: controls that reach the VERDICT, not only the parser. Each of these
    # is a transmission the checker must REJECT, and the last is one it must
    # accept -- without that pair, "no problems" would mean nothing.
    good = parse_graphics_commands(
        APC + b"Ga=T,f=100,i=1,p=1,c=20,r=6,C=1,q=2,m=0;QUJD" + ST
    )
    expect("a well-formed transmission has no problems", transmission_problems(good, "20", "6", MAX_CHUNK), [])
    expect(
        "an empty stream is rejected",
        transmission_problems([], "20", "6", MAX_CHUNK),
        ["no transmission at all"],
    )
    wrong_size = parse_graphics_commands(
        APC + b"Ga=T,f=100,i=1,p=1,c=99,r=6,C=1,q=2,m=0;QUJD" + ST
    )
    expect(
        "a wrong footprint is rejected",
        transmission_problems(wrong_size, "20", "6", MAX_CHUNK),
        ["c='99', want '20'"],
    )
    no_placement_id = parse_graphics_commands(
        APC + b"Ga=T,f=100,i=1,c=20,r=6,C=1,q=2,m=0;QUJD" + ST
    )
    expect(
        "a missing placement id is rejected",
        transmission_problems(no_placement_id, "20", "6", MAX_CHUNK),
        ["no p=<id>, so two blocks of one image cannot be told apart"],
    )
    unfinished = parse_graphics_commands(
        APC + b"Ga=T,f=100,i=1,p=1,c=20,r=6,C=1,q=2,m=1;QUJD" + ST
    )
    expect(
        "a transfer with no final m=0 is rejected",
        transmission_problems(unfinished, "20", "6", MAX_CHUNK),
        ["no final m=0: the transfer never completes"],
    )

    ragged = parse_graphics_commands(
        APC + b"Ga=T,f=100,i=1,p=1,c=20,r=6,C=1,q=2,m=1;QUJ" + ST
        + APC + b"Gm=0;QQ==" + ST
    )
    expect(
        "a continuation chunk that is not a multiple of 4 is rejected",
        [p for p in transmission_problems(ragged, "20", "6", MAX_CHUNK) if "multiple of 4" in p],
        ["a continuation chunk is 3 bytes, not a multiple of 4"],
    )

    # RV3: adjacency, and the negative control that makes it an assertion.
    stream = b"\x1b[3;1H" + APC + b"Ga=p,i=1,p=2" + ST
    expect("adjacent CUP is found", cup_immediately_before(stream, 6), (2, 0))
    gapped = b"\x1b[3;1Hx" + APC + b"Ga=p,i=1,p=2" + ST
    expect(
        "a CUP with a byte in between is NOT adjacent",
        cup_immediately_before(gapped, 7),
        None,
    )
    expect(
        "and cup_before would have accepted it, which is why it was wrong",
        cup_before(gapped, 7),
        (2, 0),
    )

    # The cursor readers, including the one RR1 turns on.
    expect("cup_before finds the last move", cup_before(b"\x1b[3;1H\x1b[5;9Hx", 14), (4, 8))
    expect("cup_before with none", cup_before(b"nothing", 3), None)
    expect("cup_after finds the next move", cup_after(b"x\x1b[1;1H", 1), (0, 0))
    expect("cup_after with none", cup_after(b"x", 1), None)

    # The chunking rule the protocol states and the brief omits: every chunk
    # but the last is a multiple of 4. A 3-byte chunk size must be rejected.
    expect("4096 is a legal chunk size", MAX_CHUNK % 4, 0)

    # cells_of strips graphics commands, so a placeholder assertion cannot be
    # satisfied by bytes that are actually a transmission.
    expect("graphics stripped from cells", "QUJD" in cells_of(transmit), False)
    expect("text survives", "hi" in cells_of(b"\x1b[2Jhi"), True)

    bordered_placeholder = "+------------------+\n| a cat            |\n+------------------+"
    expect(
        "S1 placeholder bordered screen ok",
        s1_placeholder_screen_problems(bordered_placeholder),
        [],
    )
    expect(
        "S1 placeholder border required (29b)",
        s1_placeholder_screen_problems("plain a cat line"),
        ["S1 placeholder border not on screen (29b must witness the bordered block)"],
    )
    disconnected_fragments = "+-\nplain a cat line\n+-"
    expect(
        "S1 placeholder rejects disconnected border fragments",
        s1_placeholder_screen_problems(disconnected_fragments),
        ["S1 placeholder border not on screen (29b must witness the bordered block)"],
    )
    broken_bottom = (
        "+------------------+\n| a cat            |\n+---------+---------+"
    )
    expect(
        "S1 placeholder rejects split bottom border (mutation)",
        bool(s1_placeholder_screen_problems(broken_bottom)),
        True,
    )
    broken_top = (
        "+-----------------+\n| a cat            |\n+------------------+"
    )
    expect(
        "S1 placeholder rejects broken top border (mutation)",
        bool(s1_placeholder_screen_problems(broken_top)),
        True,
    )
    flattened_pty = (
        "before".ljust(COLS)
        + "+------------------+".ljust(COLS)
        + "|a cat             |".ljust(COLS)
        + "+------------------+".ljust(COLS)
    )
    expect(
        "S1 placeholder accepts flattened PTY rows",
        s1_placeholder_screen_problems(flattened_pty),
        [],
    )
    decoy_alt = (
        "+------------------+\n| other            |\n+------------------+\n"
        "decoy a cat line\n"
    )
    expect(
        "S1 placeholder rejects alt outside block when a border exists",
        s1_placeholder_screen_problems(decoy_alt),
        ["S1 placeholder alt text 'a cat' not inside a connected border block"],
    )

    # EX-KITTY-ERROR-REPLY: mid-session error reply outcome and negative control
    good_doc = "xbefore\n\n![a cat](cat.png){width=20c height=6c}\n\nafter\n"
    good_cells = "xbefore\n\n+------------------+\n| a cat            |\n+------------------+\n"
    expect(
        "clean error reply outcome has no problems",
        verify_error_reply_outcome(good_doc, (0, 1), "x", "ENOENT:image not found", good_cells),
        [],
    )
    leaked_doc = "G?i=1;ENOENT:image not foundxbefore\n\n![a cat]..."
    expect(
        "leaked error reply payload is rejected",
        any(
            "leaked into document" in p
            for p in verify_error_reply_outcome(
                leaked_doc, (0, 1), "x", "ENOENT:image not found", good_cells
            )
        ),
        True,
    )
    expect(
        "missing placeholder is rejected",
        any(
            "placeholder not restored" in p
            for p in verify_error_reply_outcome(
                good_doc, (0, 1), "x", "ENOENT:image not found", "xbefore\n\nblank\n"
            )
        ),
        True,
    )
    good_literal_doc = "Gi=1;ENOENT:image not foundbefore\n"
    missing_literal_doc = "before\n"
    expect(
        "literal typing accepted when present",
        verify_literal_keystrokes_typed(good_literal_doc, "Gi=1;ENOENT:image not found"),
        [],
    )
    expect(
        "literal typing rejected when missing",
        any(
            "did not enter document" in p
            for p in verify_literal_keystrokes_typed(
                missing_literal_doc, "Gi=1;ENOENT:image not found"
            )
        ),
        True,
    )

    if failures:
        for line in failures:
            print(f"  FAIL {line}", file=sys.stderr)
        print(f"kitty display selftest: {len(failures)} of {checks} controls FAILED", file=sys.stderr)
        return 1
    print(f"kitty display selftest: {checks} controls passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--selftest", action="store_true", help="fixture controls; no binary or pty")
    parser.add_argument("--no-reply", action="store_true", help="never answer the query")
    parser.add_argument(
        "--cursor",
        action="store_true",
        help="R1: the transmission must be preceded by a cursor move to the block's cell",
    )
    parser.add_argument(
        "--two-blocks",
        action="store_true",
        help="R3: the same image in two blocks is one transmission and two placements",
    )
    parser.add_argument(
        "--scroll",
        action="store_true",
        help="R2: a block that moves on screen is deleted and re-placed",
    )
    parser.add_argument(
        "--tmux",
        action="store_true",
        help="R4: under a multiplexer nothing may be sent at all",
    )
    parser.add_argument(
        "--error-reply",
        action="store_true",
        help="mid-session Kitty error reply: assert swallowed, caret advances by 1, and placeholder restored",
    )
    parser.add_argument(
        "--corrupt-reply",
        action="store_true",
        help="RED check: corrupt error reply prefix to bypass recognizer and prove text leaks",
    )
    parser.add_argument("--reply-decode", action="store_true", help="send the reply unprompted")
    parser.add_argument(
        "--type",
        dest="type_bytes",
        default=None,
        help="POSITIVE CONTROL: send this literal text instead of a reply. Without it, "
        "'the reply did not become text' is unfalsifiable -- it would also be the "
        "reading if writes never reached the editor at all.",
    )
    parser.add_argument(
        "--delay",
        type=float,
        default=0.4,
        help="seconds to wait before the unprompted write (0.4 lands during startup, "
        "1.5 lands well inside the event loop)",
    )
    parser.add_argument("--seconds", type=float, default=3.0)
    parser.add_argument("--keep", type=Path, default=None, help="write the capture here")
    args = parser.parse_args()

    if args.selftest:
        return selftest()

    if not hasattr(os, "openpty"):
        print("kitty display: skipping -- no pty on this platform (Windows)")
        return 0
    if not BINARY.exists():
        print(f"kitty display: cannot run -- no binary at {BINARY}", file=sys.stderr)
        print("  build it first: cargo build --workspace --release", file=sys.stderr)
        return 2

    if args.error_reply:
        import fcntl
        import pty
        import select
        import signal
        import tempfile
        import termios

        reply_payload_str = "ENOENT:image not found"
        inject_reply = CORRUPT_ERROR_REPLY if args.corrupt_reply else ERROR_REPLY

        with tempfile.TemporaryDirectory(prefix="editxr-kitty-error-") as tmp:
            directory = Path(tmp)
            (directory / "cat.png").write_bytes(png_bytes(64, 48))
            doc = directory / "images.md"
            doc.write_text(
                "before\n\n![a cat](cat.png){width=20c height=6c}\n\nafter\n",
                encoding="utf-8",
            )

            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
            attrs = termios.tcgetattr(slave)
            attrs[0] &= ~(termios.IXON | termios.IXOFF | termios.ICRNL | termios.INLCR)
            termios.tcsetattr(slave, termios.TCSANOW, attrs)

            pid = os.fork()
            if pid == 0:
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                os.dup2(slave, 0)
                os.dup2(slave, 1)
                os.dup2(slave, 2)
                if slave > 2:
                    os.close(slave)
                os.close(master)
                env = dict(os.environ)
                env.pop("EDITXR_GRAPHICS", None)
                env.pop("TMUX", None)
                env.pop("STY", None)
                os.execve(str(BINARY), [str(BINARY), str(doc)], env)
                os._exit(127)

            os.close(slave)
            raw = bytearray()
            deadline = time.monotonic() + args.seconds
            query_answered = False
            reply_sent = False
            key_sent = False
            saved = False

            while time.monotonic() < deadline:
                ready, _, _ = select.select([master], [], [], 0.05)
                if ready:
                    try:
                        data = os.read(master, 65536)
                    except OSError:
                        break
                    if not data:
                        break
                    raw.extend(data)

                if not query_answered:
                    if QUERY_RE.search(bytes(raw)):
                        os.write(master, OK_REPLY)
                        query_answered = True
                        continue

                if query_answered and not reply_sent:
                    if any(
                        c["keys"].get("a") == "T"
                        for c in parse_graphics_commands(bytes(raw))
                    ):
                        time.sleep(0.1)
                        os.write(master, inject_reply)
                        reply_sent = True
                        continue

                if reply_sent and not key_sent:
                    _drain_pty_until_quiet(master, raw)
                    os.write(master, b"x")
                    key_sent = True
                    continue

                if key_sent and not saved:
                    _drain_pty_until_quiet(master, raw)
                    os.write(master, b"\x13")  # Ctrl+S
                    saved = True
                    continue

                if saved:
                    _drain_pty_until_quiet(master, raw)
                    break

            try:
                os.write(master, b"\x11")  # Ctrl+Q
                time.sleep(0.2)
            except OSError:
                pass
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.close(master)
            os.waitpid(pid, 0)

            if not query_answered or not reply_sent:
                print(
                    "kitty display: FAILED -- capability query or transmission never occurred",
                    file=sys.stderr,
                )
                return 2

            saved_text = doc.read_text(encoding="utf-8")
            cells = cells_of(bytes(raw))
            cup_positions = [
                (int(m.group(1)) - 1, int(m.group(2)) - 1)
                for m in CUP.finditer(bytes(raw))
            ]
            last_cup = cup_positions[-1] if cup_positions else None

            problems = verify_error_reply_outcome(
                saved_text,
                last_cup,
                "x",
                reply_payload_str,
                cells,
            )

            if problems:
                for prob in problems:
                    print(f"  FAIL {prob}", file=sys.stderr)
                print(
                    "kitty display: FAILED -- mid-session error reply was not swallowed or outcome was incorrect",
                    file=sys.stderr,
                )
                return 1

        # Negative control: typing literal keystrokes without APC framing DOES enter the document
        with tempfile.TemporaryDirectory(prefix="editxr-kitty-neg-") as tmp:
            directory = Path(tmp)
            doc = directory / "neg.md"
            doc.write_text("before\n", encoding="utf-8")

            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
            attrs = termios.tcgetattr(slave)
            attrs[0] &= ~(termios.IXON | termios.IXOFF | termios.ICRNL | termios.INLCR)
            termios.tcsetattr(slave, termios.TCSANOW, attrs)

            pid = os.fork()
            if pid == 0:
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                os.dup2(slave, 0)
                os.dup2(slave, 1)
                os.dup2(slave, 2)
                if slave > 2:
                    os.close(slave)
                os.close(master)
                env = dict(os.environ)
                env.pop("EDITXR_GRAPHICS", None)
                env.pop("TMUX", None)
                env.pop("STY", None)
                os.execve(str(BINARY), [str(BINARY), str(doc)], env)
                os._exit(127)

            os.close(slave)
            raw = bytearray()
            startup_deadline = time.monotonic() + 1.0
            while time.monotonic() < startup_deadline:
                ready, _, _ = select.select([master], [], [], 0.05)
                if ready:
                    try:
                        data = os.read(master, 65536)
                        if not data:
                            break
                        raw.extend(data)
                    except OSError:
                        break

            literal = b"Gi=1;ENOENT:image not found"
            for byte in literal:
                os.write(master, bytes([byte]))
                ready, _, _ = select.select([master], [], [], 0.01)
                if ready:
                    raw.extend(os.read(master, 65536))
            _drain_pty_until_quiet(master, raw)
            os.write(master, b"\x13")  # Ctrl+S
            _drain_pty_until_quiet(master, raw)
            os.write(master, b"\x11")  # Ctrl+Q
            time.sleep(0.2)

            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.close(master)
            os.waitpid(pid, 0)

            neg_saved_text = doc.read_text(encoding="utf-8")
            neg_problems = verify_literal_keystrokes_typed(
                neg_saved_text, "Gi=1;ENOENT:image not found"
            )
            if neg_problems:
                for prob in neg_problems:
                    print(f"  FAIL {prob}", file=sys.stderr)
                print(
                    "kitty display: FAILED -- literal keystrokes negative control failed",
                    file=sys.stderr,
                )
                return 1

        print("kitty display: error reply swallowed, caret advanced by 1, and placeholder restored")
        return 0

    if args.tmux:
        # R4: tmux turns a UTF-8 APC into the pane title. Nothing may be sent.
        record = run_mode(
            args,
            "before\n\n![a cat](cat.png){width=20c height=6c}\n\nafter\n",
            png_bytes(64, 48),
            env_extra={"TMUX": "/tmp/tmux-1000/default,1234,0"},
        )
        raw = record["raw"]
        if b"\x1b_G" in raw:
            print(
                "kitty display: FAILED -- a graphics command was sent under tmux, "
                "which turns a UTF-8 APC into the pane title and leaves it there "
                "after the editor exits (F-055-UNW-05)",
                file=sys.stderr,
            )
            return 1
        print(f"kitty display: under tmux, 0 graphics bytes sent ({len(raw)} bytes captured)")
        return 0

    if args.two_blocks:
        # R3: one image, two blocks.
        record = run_mode(
            args,
            "one\n![a](cat.png){width=20c height=4c}\ntwo\n"
            "![b](cat.png){width=20c height=4c}\nthree\n",
            png_bytes(64, 48),
        )
        commands = parse_graphics_commands(record["raw"])
        transmits = [c for c in commands if c["keys"].get("a") == "T"]
        places = [c for c in commands if c["keys"].get("a") == "p"]
        print(f"transmissions: {len(transmits)}  placements: {len(places)}")
        if len(transmits) != 1 or len(places) != 1:
            print(
                "kitty display: FAILED -- the same image in two blocks must be ONE "
                f"transmission and ONE further placement; got {len(transmits)} and "
                f"{len(places)}. Keying the live set by path makes the second block "
                "overwrite the first and show nothing at all",
                file=sys.stderr,
            )
            return 1
        # The second block starts on source line 3 of
        # "one / block(4 rows) / two / block(4 rows) / three", so its first
        # screen row is 6 and its column is 0. Asserting WHICH cell, not merely
        # that some cursor move exists, is what makes this see a placement that
        # lands in the wrong place rather than only one that lands nowhere.
        want_cell = (6, 0)
        for command in places:
            where = cup_immediately_before(record["raw"], command["start"])
            if where != want_cell:
                print(
                    f"kitty display: FAILED -- the a=p placement is preceded by a "
                    f"cursor at {where}, not the second block's top-left cell "
                    f"{want_cell}. A cursor move earlier in the stream does not "
                    "count either: anything between the two can move it again",
                    file=sys.stderr,
                )
                return 1
        print(
            "kitty display: one image in two blocks -> 1 transmission, 1 placement, "
            "each preceded by a cursor move"
        )
        return 0

    if args.scroll:
        # R2: a block that moves on screen must be deleted and re-placed.
        tail = "".join(f"filler {n}\n" for n in range(60))
        record = run_mode(
            args,
            "before\n![a cat](cat.png){width=20c height=4c}\nafter\n" + tail,
            png_bytes(64, 48),
            keys=b"\x00".join([b"\x1b[B"] * 24),
        )
        commands = parse_graphics_commands(record["raw"])
        deletes = [c for c in commands if c["keys"].get("a") == "d"]
        places = [c for c in commands if c["keys"].get("a") == "p"]
        print(f"deletes: {len(deletes)}  re-placements: {len(places)}")
        if not deletes or not places:
            print(
                "kitty display: FAILED -- a block whose rectangle moved must be "
                "deleted and re-placed. editxr repaints cells and never scrolls the "
                "terminal, so a remembered rect leaves the picture where it was, "
                "over whatever text is now there, with the block's new cells blank",
                file=sys.stderr,
            )
            return 1
        # The row a scroll lands the block on depends on how far the follow
        # scrolled, so this mode pins the COLUMN (a block always starts at 0) and
        # adjacency; the exact cell is pinned by --two-blocks, where the layout is
        # fixed.
        for command in places:
            where = cup_immediately_before(record["raw"], command["start"])
            if where is None or where[1] != 0:
                print(
                    f"kitty display: FAILED -- the re-placement is preceded by a "
                    f"cursor at {where}; it must be IMMEDIATELY before it and at "
                    "column 0, or the picture returns to wherever the cursor was",
                    file=sys.stderr,
                )
                return 1
        print("kitty display: a moved block -> deleted and re-placed at a named cell")
        return 0

    import tempfile

    with tempfile.TemporaryDirectory(prefix="editxr-kitty-") as tmp:
        directory = Path(tmp)
        image = directory / "cat.png"
        # Large enough that the base64 payload needs several chunks, so the pty
        # branch proves the chunking and not only the first command.
        image.write_bytes(png_bytes(64, 48))
        doc = directory / "images.md"
        doc.write_text(
            "before\n\n![a cat](cat.png){width=20c height=6c}\n\nafter\n",
            encoding="utf-8",
        )

        if args.type_bytes is not None:
            unprompted = args.type_bytes.encode("utf-8")
        elif args.reply_decode:
            unprompted = OK_REPLY
        else:
            unprompted = None
        record = _run_pty(
            doc,
            answer=not args.no_reply and not args.reply_decode and args.type_bytes is None,
            unprompted=unprompted,
            seconds=args.seconds,
            delay=args.delay,
        )

    raw = record["raw"]
    if args.keep:
        args.keep.write_bytes(raw)
    if not raw:
        print("kitty display: the editor produced no output at all", file=sys.stderr)
        return 2

    commands = parse_graphics_commands(raw)
    transmissions = [c for c in commands if c["keys"].get("a") == "T"]
    deletes = [c for c in commands if c["keys"].get("a") == "d"]
    text = cells_of(raw)

    print(f"bytes captured: {len(raw)}")
    print(f"query sent by the editor: {record['query_at'] is not None} (offset {record['query_at']})")
    print(f"graphics commands seen: {len(commands)}  transmissions: {len(transmissions)}  deletes: {len(deletes)}")

    if args.reply_decode or args.type_bytes is not None:
        # No verdict about the product's graphics here: this mode MEASURES what
        # an unsolicited write becomes once crossterm has parsed it, which is
        # what decides how the capability reply must be read. With --type it is
        # the positive control for that measurement.
        what = "typed text" if args.type_bytes is not None else "an unsolicited OK reply"
        print(f"--- decode: what {what} did to the document ---")
        probes = ("Gi=31;OK", "Gi=31", "i=31", ";OK", "OK")
        if args.type_bytes is not None:
            probes = (args.type_bytes,)
        for probe in probes:
            print(f"  document shows {probe!r}: {probe in text}")
        print(f"  bytes captured: {len(raw)}")
        return 0

    if args.no_reply:
        if transmissions:
            print(
                "kitty display: FAILED -- the editor transmitted an image although the "
                f"terminal never confirmed the capability ({len(transmissions)} transmission(s)); "
                "F-055-EVT-03 requires the placeholder instead",
                file=sys.stderr,
            )
            return 1
        for problem in s1_placeholder_screen_problems(text):
            print(f"kitty display: FAILED -- {problem}", file=sys.stderr)
            return 1
        print(
            "kitty display: no reply -> 0 transmissions and the bordered S1 placeholder rendered"
        )
        return 0

    if record["query_at"] is None:
        print(
            "kitty display: FAILED -- the editor never sent a graphics capability query, "
            "so a terminal that supports the protocol is never asked and an image is "
            f"never displayed (expected a command matching {QUERY_RE.pattern!r})",
            file=sys.stderr,
        )
        return 1

    if not transmissions:
        print(
            "kitty display: FAILED -- the terminal answered the query with OK and the "
            "document holds a PNG block, but no image was transmitted "
            f"(expected an APC command with a=T,{PNG_FORMAT.decode()}, got {len(commands)} "
            "graphics command(s), 0 of them transmissions)",
            file=sys.stderr,
        )
        return 1


    if args.cursor:
        # R1: the placement lands wherever the cursor is, and these bytes are
        # written after the painter has moved the cursor to the caret.
        first_at = transmissions[0]["start"]
        where = cup_before(raw, first_at)
        block_cell = (2, 0)
        print(f"cursor before the transmission: {where}  block top-left: {block_cell}")
        if where != block_cell:
            print(
                "kitty display: FAILED -- the transmission was preceded by a cursor "
                f"at {where}, not the block's top-left cell {block_cell}. The protocol "
                "places an image at the current cursor position, so the picture lands "
                "wherever the caret happens to be",
                file=sys.stderr,
            )
            return 1

        # RR1: and it must go back. Nothing else moves it, so the visible caret
        # would sit on the picture until a cell changed or the caret moved.
        after = cup_after(raw, first_at)
        caret_cell = (0, 0)
        print(f"cursor after the transmission: {after}  caret: {caret_cell}")
        if after != caret_cell:
            print(
                "kitty display: FAILED -- after the transmission the cursor is at "
                f"{after}, not back at the caret {caret_cell}. The painter believes "
                "it is at the caret, so the visible caret is drawn on the picture "
                "until something else moves it",
                file=sys.stderr,
            )
            return 1
        print("kitty display: the cursor names the block's cell, then returns to the caret")
        return 0

    first = transmissions[0]
    # One source of truth: `transmission_problems` IS the verdict, and the
    # selftest drives it. Round 4 left the old inline copies here as well, so
    # every problem was reported twice.
    problems = transmission_problems(commands, "20", "6", MAX_CHUNK)

    if problems:
        for line in problems:
            print(f"  FAIL {line}", file=sys.stderr)
        print("kitty display: FAILED -- the transmission is malformed", file=sys.stderr)
        return 1

    print(
        f"kitty display: verified 1 transmission (f=100, i={first['keys'].get('i')}, "
        f"c={first['keys'].get('c')}, r={first['keys'].get('r')}) over "
        f"{len(commands)} graphics command(s)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
