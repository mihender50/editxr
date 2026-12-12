//! Shipped-binary PTY witness for the inline image fit (editxr #1246, IMF1-01..05).
//!
//! The embedded script plays the terminal on a real pty: it answers the Kitty
//! graphics query, reports a cell pixel size through the window-size ioctl and
//! reads the `c` and `r` keys of the transmission. A cell grid cannot show an
//! image's aspect, so the bytes are the instrument. It runs against the binary
//! cargo built for this crate and fails when the box is the fixed 40x4 (M1),
//! has width and height swapped (M2), ignores the cell pixel size (M3) or drops
//! the row bound for a tall image (M4).
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

// traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
// mutant: the editor draws every bare reference at the fixed 40x4 box
#[test]
fn bare_image_reference_keeps_its_aspect_on_the_shipped_binary() {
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
    let output = Command::new("python3")
        .arg("-I")
        .arg("-B")
        .arg("-c")
        .arg(WITNESS_SCRIPT)
        .arg(&scripts_dir)
        .arg(env!("CARGO_BIN_EXE_editxr"))
        .stdin(Stdio::null())
        .output()
        .expect("spawn python3 for the image fit witness");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "image fit witness failed (status {:?}):\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("image fit: verified 6 checks"),
        "witness exited 0 without its completion line:\nstdout: {stdout}\nstderr: {stderr}"
    );
}

const WITNESS_SCRIPT: &str = r#"
import fcntl
import os
import struct
import sys
import tempfile
import termios
import time
import zlib
from fractions import Fraction
from pathlib import Path

SCRIPTS_DIR, BINARY_ARG = sys.argv[1], sys.argv[2]
sys.path.insert(0, SCRIPTS_DIR)

from check_kitty_display import OK_REPLY, QUERY_RE, parse_graphics_commands  # noqa: E402
from deadline_scale import scaled_deadline  # noqa: E402
from pty_witness import Run, runnable  # noqa: E402

BINARY = Path(BINARY_ARG)

FALLBACK_CELL = (8, 16)  # image_ref::FALLBACK_CELL_PIXELS
MAX_FIT_ROWS = 20  # image_ref::MAX_FIT_ROWS
DEFAULT_BOX = (40, 4)  # the box the fix replaces


class Unobserved(Exception):
    """The scenario did not happen (exit 2), as opposed to the product being wrong."""


def solid_png(width: int, height: int) -> bytes:
    """A valid, tiny PNG of the given pixel size (zeros compress to almost nothing)."""

    def chunk(kind: bytes, payload: bytes) -> bytes:
        return (struct.pack(">I", len(payload)) + kind + payload
                + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF))

    row = b"\x00" + b"\x80" * (width * 3)
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * height, 9))
            + chunk(b"IEND", b""))


def expected_box(pixels, cell, max_cols, max_rows):
    """The box IMF1 specifies, computed independently of the product (exact fractions)."""
    width, height = pixels
    cell_w, cell_h = cell
    scale = min(Fraction(1), Fraction(max_cols * cell_w, width), Fraction(max_rows * cell_h, height))

    def cells(extent, size):
        value = extent * scale / size
        return max(1, int(value + Fraction(1, 2)))  # round half up

    return (min(cells(width, cell_w), max_cols), min(cells(height, cell_h), max_rows)), scale < 1


def aspect_problems(box, pixels, cell):
    """IMF1-01: cols*cell_w : rows*cell_h equals width : height, to within one cell."""
    cols, rows = box
    width, height = pixels
    off = abs(cols * cell[0] * height - rows * cell[1] * width)
    allowed = cell[0] * height + cell[1] * width
    if off > allowed:
        return [f"box {cols}x{rows} on {cell[0]}x{cell[1]} px cells is not the aspect of "
                f"{width}x{height} px (off by {off}, one cell is {allowed})"]
    return []


def placement_of(raw: bytes):
    """The `(c, r)` of the last transmission or placement in the stream, or None."""
    boxes = []
    for command in parse_graphics_commands(raw):
        keys = command["keys"]
        if keys.get("a") in ("T", "p") and "c" in keys and "r" in keys:
            boxes.append((int(keys["c"]), int(keys["r"])))
    return boxes[-1] if boxes else None


def run_case(binary, name, doc_text, png, rows, cols, cell_pixels):
    """Open the document, answer the graphics query, return the settled box and screen."""
    with tempfile.TemporaryDirectory(prefix="imf1-", dir="/tmp") as tmp:
        root = Path(tmp)
        (root / "pic.png").write_bytes(png)
        doc = root / "doc.md"
        doc.write_text(doc_text, encoding="utf-8")
        env = {"EDITXR_GRAPHICS": None, "TMUX": None, "STY": None, "HOME": str(root)}
        with Run([str(binary), str(doc)], rows=rows, cols=cols, env_overrides=env) as run:
            # The terminal's answer to "how big is a cell": the pixel fields of the window size.
            fcntl.ioctl(run.master, termios.TIOCSWINSZ, struct.pack(
                "HHHH", rows, cols, cols * cell_pixels[0], rows * cell_pixels[1]))
            until = time.monotonic() + scaled_deadline(20.0)
            answered = False
            while time.monotonic() < until and run.reap() is None:
                run.drain(0.1)
                if not answered and QUERY_RE.search(bytes(run.raw)):
                    os.write(run.master, OK_REPLY)
                    answered = True
                if answered and placement_of(bytes(run.raw)) is not None:
                    break
            if not answered:
                raise Unobserved(f"{name}: the editor never asked the graphics query")
            quiet_size = -1
            while time.monotonic() < until and quiet_size != len(run.raw):
                quiet_size = len(run.raw)
                run.drain(0.3)
            box = placement_of(bytes(run.raw))
            if box is None:
                raise Unobserved(f"{name}: no image was transmitted")
            return box, run.rows_text()


def verdict_for(label, got, want):
    return [] if got == want else [f"{label}: got {got!r}, want {want!r}"]


def check_fitted(binary, label, pixels, cell, rows, cols, doc_text="![pic](pic.png)\n"):
    box, screen = run_case(binary, label, doc_text, solid_png(*pixels), rows, cols, cell)
    reported = cell if all(cell) else FALLBACK_CELL
    max_cols = cols
    max_rows = min(MAX_FIT_ROWS, rows - 1)
    want, scaled = expected_box(pixels, reported, max_cols, max_rows)
    problems = verdict_for(f"{label} box", box, want)
    problems += aspect_problems(box, pixels, reported)
    if box == DEFAULT_BOX and want != DEFAULT_BOX:
        problems.append(f"{label}: the fixed {DEFAULT_BOX[0]}x{DEFAULT_BOX[1]} box is back")
    said = any("Image fitted" in line for line in screen)
    if scaled and not said:
        problems.append(f"{label}: scaled down but the status row does not say so")
    if not scaled and said:
        problems.append(f"{label}: said fitted for an image drawn at its natural size")
    return problems, box, screen


def scenarios(binary):
    """(label, problems) for every scenario; raises Unobserved when one did not run."""
    results = []
    cell = (10, 20)
    for label, pixels in (("square 512x512", (512, 512)), ("wide 1024x256", (1024, 256)),
                          ("tall 256x1024", (256, 1024))):
        problems, box, _ = check_fitted(binary, f"IMF1-01 {label}", pixels, cell, 30, 80)
        results.append((f"IMF1-01 {label} -> {box[0]}x{box[1]}", problems))
    problems, box, _ = check_fitted(binary, "IMF1-03 no pixel size", (256, 256), (0, 0), 30, 80)
    results.append((f"IMF1-03 terminal reports no cell size -> {box[0]}x{box[1]}", problems))
    problems, box, screen = check_fitted(binary, "IMF1-04 tall, small row bound",
                                         (256, 1024), cell, 10, 80)
    problems += verdict_for("IMF1-04 rows equal the bound", box[1], 9)
    results.append((f"IMF1-04 tall image, 9-row bound -> {box[0]}x{box[1]}", problems))
    box, _ = run_case(binary, "IMF1-05", "![pic](pic.png){width=30c height=6c}\n",
                      solid_png(512, 512), 30, 80, cell)
    results.append(("IMF1-05 explicit cells win -> 30x6", verdict_for("IMF1-05 box", box, (30, 6))))
    return results


def main():
    if not runnable(BINARY):
        print(f"image fit: no verdict: not an executable: {BINARY}")
        return 2
    try:
        results = scenarios(BINARY)
    except Unobserved as error:
        print(f"image fit: no verdict: {error}")
        return 2
    failed = 0
    for label, problems in results:
        print(f"  {'PASS' if not problems else 'FAIL'} {label}")
        for problem in problems:
            print(f"       {problem}")
        failed += bool(problems)
    if failed:
        print(f"image fit: {failed} of {len(results)} checks FAILED")
        return 1
    print(f"image fit: verified {len(results)} checks")
    return 0


raise SystemExit(main())
"#;
