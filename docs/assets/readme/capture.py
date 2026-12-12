#!/usr/bin/env python3
"""Regenerate the README screenshots and GIFs from the real release binary.

Nothing here is drawn by hand. The script forks ``target/release/editxr`` on a
pseudo-terminal, writes the same keystrokes a person would press, replays the
bytes the editor actually emitted through a small terminal emulator (``pyte``),
and rasterises each resulting screen with a monospace font (``Pillow``). The
pictures therefore show what the editor painted, colours and attributes
included. The conflict capture replaces only its temporary absolute path with
the document basename before rasterising, so a machine path is not published.

No kitty graphics reply is sent, so an image reference shows the editor's text
placeholder, exactly as it does in a terminal without the kitty protocol.

Run from the repository root::

    cargo build --release -p editxr
    pip install pillow pyte
    python3 docs/assets/readme/capture.py

Outputs land next to this file. ``--binary`` and ``--out`` override the defaults;
``--only mermaid`` regenerates just ``mermaid-preview.png``; ``--only prompts``
regenerates the palette, dirty-quit, conflict and context-menu pictures.
``--only shipped`` adds only the image-reference palette, Open Document prompt,
link-policy, workspace-trust and typed-input trigger stills.
The sample documents are written to a temporary directory and deleted after the
capture; they live in this file so a regeneration needs nothing else.
"""
from __future__ import annotations

import argparse
import fcntl
import os
import pty
import re
import select
import shutil
import signal
import struct
import sys
import tempfile
import termios
import time
from pathlib import Path

try:
    import pyte
    from PIL import Image, ImageDraw, ImageFont
except ImportError as exc:  # pragma: no cover - a setup message, not a code path
    sys.exit(f"capture.py needs pyte and Pillow: pip install pillow pyte ({exc})")

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
COLS, ROWS = 100, 34
# The mermaid scene is taller: the preview reserves rows below the fence (#493), and this
# drawing needs about 35 of them, so the terminal must be tall enough to show them all.
MERMAID_ROWS = 44
SHOWCASE_ROWS = 40
MERMAID_FIXTURE = HERE / "mermaid-save-flow.mmd"
FRAME_MS = 400
LAST_FRAME_MS = 1500

# Keys as an xterm sends them. Names match the editor's own key vocabulary.
KEY = {
    "up": b"\x1b[A",
    "down": b"\x1b[B",
    "right": b"\x1b[C",
    "left": b"\x1b[D",
    "home": b"\x1b[H",
    "end": b"\x1b[F",
    "enter": b"\r",
    "esc": b"\x1b",
    "f1": b"\x1bOP",
    "ctrl+f": b"\x06",
    "ctrl+g": b"\x07",
    "ctrl+p": b"\x10",
    "ctrl+q": b"\x11",
    "ctrl+r": b"\x12",
    "ctrl+s": b"\x13",
    "ctrl+z": b"\x1a",
}

NOTES_MD = """\
# Release notes

A quick look at **bold**, *italic*, `code` and a [link](https://example.com).

## Checklist

- Build the workspace
- Run the battery
  - fmt, clippy, tests
- Ship it

## Crates

| Crate | Role | Tests |
|-------|------|-------|
| editxr-document | canonical rope & anchors | 212 |
| editxr-projection | viewport projection | 148 |
| editxr-core | single-writer reducer | 310 |

## Pipeline

```mermaid
graph LR
  A[rope] --> B[parser]
  B --> C[projection]
  C --> D[terminal]
```

```rust
fn main() {
    println!("hello, editxr");
}
```
"""

HEADINGS_MD = """\
# Heading level one

## Heading level two

### Heading level three

#### Heading level four

##### Heading level five

###### Heading level six

Body text sits underneath, so the six levels can be compared with it.
"""

SHOWCASE_MD = """\
## Projection tour ##

> A block quote with **bold**, *nested **emphasis** inside* and a [link](https://example.com).

***

- [ ] an open task
- [x] a finished task

- a spaced bullet

- another spaced bullet

1) an ordered item with a paren
2) and its sibling

Setext title
============

Escapes \\*stay literal\\*, entities &copy; &amp; &#35; draw their character, a [reference][ref] link,
a bare https://example.com/page URL and an inline ![icon](x.png){width=4c height=2c} image.

    indented code keeps its text

<div>an HTML block stays as written</div>

| Cell | Markup |
|------|--------|
| **bold** | `code` and [link](https://example.com) |

[ref]: https://example.com/docs
"""

MERMAID_MD = """\
# Diagram

A fenced mermaid block. The built-in text preview draws it; no external renderer is needed.

```mermaid
graph LR
  A[rope] --> B[parser]
  B --> C[projection]
  C --> D[terminal]
```
"""

IMAGES_MD = """\
# Images

Before the picture.

![a cat](cat.png){width=30c height=6c}

After the picture.
"""

# Colours. The editor paints with the terminal's own palette, so these are the
# palette of the terminal the pictures pretend to be, not editxr's choice.
BG = (24, 26, 32)
FG = (214, 218, 226)
ANSI = {
    "black": (40, 42, 54),
    "red": (224, 108, 117),
    "green": (152, 195, 121),
    "brown": (229, 192, 123),
    "blue": (97, 175, 239),
    "magenta": (198, 120, 221),
    "cyan": (86, 182, 194),
    "white": (214, 218, 226),
    "brightblack": (92, 99, 112),
    "brightred": (224, 108, 117),
    "brightgreen": (152, 195, 121),
    "brightbrown": (229, 192, 123),
    "brightblue": (97, 175, 239),
    "brightmagenta": (198, 120, 221),
    "brightcyan": (86, 182, 194),
    "brightwhite": (255, 255, 255),
}


# pyte reports the 16 base colours of `38;5;n` / `48;5;n` as xterm's stock hex
# values; a real terminal would paint them with its own palette, so map them
# onto the one above rather than drawing 1980s blue on a dark background.
BASE16 = dict(zip(pyte.graphics.FG_BG_256[:16], ANSI.values()))


def colour(name: str, fallback: tuple[int, int, int]) -> tuple[int, int, int]:
    if name == "default":
        return fallback
    if name in ANSI:
        return ANSI[name]
    if name in BASE16:
        return BASE16[name]
    if len(name) == 6:
        try:
            return tuple(int(name[i : i + 2], 16) for i in (0, 2, 4))  # type: ignore[return-value]
        except ValueError:
            pass
    return fallback


class Renderer:
    """Rasterises a pyte screen with a monospace font, keeping attributes."""

    def __init__(self, size: int = 15) -> None:
        regular, bold = find_fonts()
        self.font = ImageFont.truetype(regular, size)
        self.bold = ImageFont.truetype(bold, size)
        left, top, right, bottom = self.font.getbbox("M")
        ascent, descent = self.font.getmetrics()
        self.cw = right - left if right - left > 0 else size
        self.ch = ascent + descent + 2
        self.pad = self.cw

    def render(self, screen: pyte.Screen) -> Image.Image:
        cols, rows = screen.columns, screen.lines
        width = cols * self.cw + 2 * self.pad
        height = rows * self.ch + 2 * self.pad
        img = Image.new("RGB", (width, height), BG)
        draw = ImageDraw.Draw(img)
        cursor = (screen.cursor.x, screen.cursor.y) if not screen.cursor.hidden else None
        for y in range(rows):
            row = screen.buffer[y]
            for x in range(cols):
                ch = row[x]
                fg = colour(ch.fg, FG)
                bg = colour(ch.bg, BG)
                if ch.reverse:
                    fg, bg = bg, fg
                if cursor == (x, y):
                    fg, bg = bg, fg
                px = self.pad + x * self.cw
                py = self.pad + y * self.ch
                if bg != BG:
                    draw.rectangle([px, py, px + self.cw - 1, py + self.ch - 1], fill=bg)
                glyph = ch.data
                if glyph and glyph != " ":
                    draw.text((px, py), glyph, font=self.bold if ch.bold else self.font, fill=fg)
                if ch.underscore:
                    draw.line([px, py + self.ch - 2, px + self.cw - 1, py + self.ch - 2], fill=fg)
        return img


def find_fonts() -> tuple[str, str]:
    candidates = []
    if os.environ.get("EDITXR_CAPTURE_FONT_DIR"):  # a directory holding DejaVuSansMono(.ttf|-Bold.ttf)
        fonts = os.environ["EDITXR_CAPTURE_FONT_DIR"]
        candidates.append((f"{fonts}/DejaVuSansMono.ttf", f"{fonts}/DejaVuSansMono-Bold.ttf"))
    candidates += [
        ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
         "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"),
        ("/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
         "/usr/share/fonts/truetype/liberation/LiberationMono-Bold.ttf"),
        ("/usr/share/fonts/truetype/freefont/FreeMono.ttf",
         "/usr/share/fonts/truetype/freefont/FreeMonoBold.ttf"),
        ("/System/Library/Fonts/Menlo.ttc",
         "/System/Library/Fonts/Menlo.ttc"),
    ]
    for regular, bold in candidates:
        if Path(regular).exists() and Path(bold).exists():
            return regular, bold
    sys.exit("capture.py: no monospace TTF found (looked for DejaVu, Liberation, FreeMono, Menlo)")


class Session:
    """One editor process on a pty, plus the emulated screen it is painting."""

    def __init__(self, binary: Path, cwd: Path, document: str, renderer: Renderer,
                 rows: int = ROWS, home: Path | None = None,
                 trust: bool = False, private_path: Path | None = None) -> None:
        self.renderer = renderer
        self.frames: list[Image.Image] = []
        self.screen = pyte.Screen(COLS, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.pid, self.fd = pty.fork()
        if self.pid == 0:  # child: become the editor
            os.chdir(cwd)
            os.environ["TERM"] = "xterm-256color"
            # Truecolor, as a modern terminal advertises it: the prompt and
            # palette gradients (#490) are drawn only when this is set.
            os.environ["COLORTERM"] = "truecolor"
            for colour_override in ("NO_COLOR", "CLICOLOR_FORCE", "FORCE_COLOR"):
                os.environ.pop(colour_override, None)
            if home is not None:
                os.environ["HOME"] = str(home)
            if private_path is not None:
                os.environ["PATH"] = str(private_path)
            os.execv(str(binary), ["editxr", "open", document] + (["--trust"] if trust else []))
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, COLS, 0, 0))
        self.alive = True
        self.pump(1.0)

    def pump(self, seconds: float) -> None:
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            ready, _, _ = select.select([self.fd], [], [], 0.05)
            if not ready:
                continue
            try:
                data = os.read(self.fd, 65536)
            except OSError:
                self.alive = False
                return
            if not data:
                self.alive = False
                return
            self.stream.feed(data)

    def press(self, *keys: str, wait: float = 0.35) -> None:
        """Send keys (names from KEY, or literal text) and let the editor repaint."""
        payload = b"".join(KEY.get(k, k.encode()) for k in keys)
        if not self.alive:
            raise RuntimeError(f"editor exited before {keys!r}")
        os.write(self.fd, payload)
        self.pump(wait)
        done, _ = os.waitpid(self.pid, os.WNOHANG)
        if done:
            self.alive = False

    def snap(self) -> Image.Image:
        frame = self.renderer.render(self.screen)
        self.frames.append(frame)
        return frame

    def text(self) -> str:
        return "\n".join(self.screen.display)

    def close(self) -> None:
        if self.alive:
            try:
                os.kill(self.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(self.pid, 0)
        os.close(self.fd)


def save_png(frame: Image.Image, path: Path) -> None:
    frame.convert("P", palette=Image.Palette.ADAPTIVE, colors=64).save(path, optimize=True)
    print(f"wrote {path.name} ({path.stat().st_size // 1024} KB)")


def save_gif(frames: list[Image.Image], path: Path) -> None:
    pal = [f.convert("P", palette=Image.Palette.ADAPTIVE, colors=64) for f in frames]
    durations = [FRAME_MS] * (len(pal) - 1) + [LAST_FRAME_MS]
    pal[0].save(path, save_all=True, append_images=pal[1:], duration=durations, loop=0,
                optimize=True, disposal=1)
    print(f"wrote {path.name} ({len(pal)} frames, {path.stat().st_size // 1024} KB)")


def expect(session: Session, needle: str, what: str) -> None:
    """A frame is only worth publishing if the screen shows what the caption says."""
    if needle not in session.text():
        raise SystemExit(f"capture.py: expected {what} ({needle!r}) but the screen shows:\n{session.text()}")


def redact_conflict_capture_path(session: Session) -> None:
    """Keep the real conflict frame but omit its temporary machine path."""
    for y, line in enumerate(session.screen.display):
        start = line.find("/")
        leaf = line.find("/conflict.md", start)
        if start < 0 or leaf < 0:
            continue
        path = line[start : leaf + len("/conflict.md")]
        for x, glyph in enumerate("conflict.md".ljust(len(path)), start):
            cell = session.screen.buffer[y][x]
            session.screen.buffer[y][x] = cell._replace(data=glyph)
        return
    raise SystemExit("capture.py: conflict path line missing from the real frame")


MERMAID_DOC = """\
# Save flow

How a save travels through editxr, drawn by the built-in mermaid preview:

```mermaid
{diagram}```

Below the diagram.
"""


def capture_mermaid(binary: Path, out: Path, renderer: Renderer) -> None:
    """The built-in flowchart preview: boxes, routed arrows, labels and a subgraph.

    Runs under a throwaway HOME and a short owned /tmp/eddemo-XXXX directory so no
    machine-specific path or config reaches the picture.
    """
    demo = Path(tempfile.mkdtemp(prefix="eddemo-", dir="/tmp"))  # owned; never a shared path
    try:
        (demo / "save-flow.md").write_text(
            MERMAID_DOC.format(diagram=MERMAID_FIXTURE.read_text(encoding="utf-8")), encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="editxr-home-") as home:
            s = Session(binary, demo, "save-flow.md", renderer, rows=MERMAID_ROWS, home=Path(home))
            s.pump(1.5)  # the preview renders on a worker thread
            # The fence source stays visible and the drawing is painted below it (#493), so move the
            # caret to the end of the document to scroll the drawing into the viewport.
            s.press(*(["down"] * 90), wait=1.0)
            expect(s, "Below the diagram.", "the end of the document")
            for needle, what in (("< Identity ok? >", "the decision node"), ("Save worker", "the subgraph title"),
                                 ("│ Reload from disk │", "the loop back node")):
                expect(s, needle, what)
            save_png(s.snap(), out / "mermaid-preview.png")
            s.press("ctrl+q", wait=0.6)
            s.close()
    finally:
        shutil.rmtree(demo, ignore_errors=True)


def capture_prompts(binary: Path, out: Path, renderer: Renderer) -> None:
    """The themed prompts and menus (#470, #490): palette, dirty-quit, conflict, context menu.

    Runs under a throwaway HOME with every file under a short owned /tmp/eddemo-XXXX directory, so no machine
    path reaches a picture; COLORTERM=truecolor makes the gradient visible.
    """
    demo = Path(tempfile.mkdtemp(prefix="eddemo-", dir="/tmp"))  # owned; never a shared path
    try:
        (demo / "notes.md").write_text(NOTES_MD, encoding="utf-8")
        (demo / "conflict.md").write_text("# Conflict\n\nOriginal text.\n", encoding="utf-8")
        with tempfile.TemporaryDirectory(prefix="editxr-home-") as home:
            s = Session(binary, demo, "notes.md", renderer, home=Path(home))
            s.press("ctrl+p")
            for ch in "doc":
                s.press(ch)
            expect(s, "Integration Doctor", "the filtered palette")
            save_png(s.snap(), out / "command-palette.png")
            s.press("esc")
            s.press("end", "!")
            expect(s, "[+]", "the dirty marker")
            s.press("ctrl+q", wait=0.6)
            expect(s, "UNSAVED CHANGES", "the dirty-quit prompt")
            save_png(s.snap(), out / "dirty-quit-prompt.png")
            s.press("c", wait=0.5)
            # A right click (SGR mouse press and release) opens the context menu.
            s.press("\x1b[<2;12;4M\x1b[<2;12;4m", wait=0.6)
            expect(s, "Copy", "the context menu")
            save_png(s.snap(), out / "context-menu.png")
            s.press("esc")
            s.press("ctrl+q", wait=0.6)
            s.press("d", wait=0.6)
            s.close()
            s = Session(binary, demo, "conflict.md", renderer, home=Path(home))
            s.press("end", "!")
            expect(s, "[+]", "the dirty marker")
            (demo / "conflict.md").write_text("# Conflict\n\nChanged on disk by another program.\n", encoding="utf-8")
            s.pump(6.0)
            expect(s, "Overwrite disk", "the conflict modal")
            redact_conflict_capture_path(s)
            save_png(s.snap(), out / "conflict-modal.png")
            s.close()
    finally:
        shutil.rmtree(demo, ignore_errors=True)


def verify_readme_assets(readme: Path = ROOT / "docs" / "SCREENSHOTS.md", out: Path | None = None) -> None:
    """Verify that docs/SCREENSHOTS.md embeds trust-prompt.png and typed-trigger.png and all docs/assets/readme/* links resolve."""
    text = readme.read_text(encoding="utf-8")
    if "not demonstrated in this update" in text:
        raise SystemExit("capture.py: docs/SCREENSHOTS.md still says the typed-input trigger is not demonstrated")
    refs = re.findall(r"(?:docs/)?assets/readme/([A-Za-z0-9_.-]+\.(?:png|gif|py|mmd))", text)
    for required in ("trust-prompt.png", "typed-trigger.png"):
        if required not in refs:
            raise SystemExit(f"capture.py: docs/SCREENSHOTS.md does not reference docs/assets/readme/{required}")
    for name in sorted(set(refs)):
        cand = (out / name) if (out is not None and (out / name).is_file()) else (HERE / name)
        if not cand.is_file() or cand.stat().st_size == 0:
            raise SystemExit(f"capture.py: missing or empty README asset docs/assets/readme/{name}")
        if name.endswith(".png") and not cand.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"):
            raise SystemExit(f"capture.py: invalid PNG header in docs/assets/readme/{name}")


def capture_shipped(binary: Path, out: Path, renderer: Renderer) -> None:
    """Capture shipped additions: image palette, Open Document, link policy, workspace trust and typed trigger."""
    with tempfile.TemporaryDirectory(prefix="xr-scene-") as tmp:
        cwd = Path(tmp)
        home = cwd / "home"
        home.mkdir(mode=0o700)
        (cwd / "image-reference.md").write_text("# Image reference\n\nA local illustration belongs here.\n", encoding="utf-8")
        s = Session(binary, cwd, "image-reference.md", renderer, home=home)
        try:
            s.press("ctrl+p", "Insert Image Reference")
            expect(s, "Insert Image Reference [ctrl+shift+i]", "shipped image reference palette result and shortcut")
            save_png(s.snap(), out / "image-reference-palette.png")
            s.press("esc")
        finally:
            s.close()

        # Open Document is a real in-editor prompt. Keep this scene in its own
        # session so the palette capture and prompt state cannot contaminate it.
        (cwd / "open-document.md").write_text("# Open Document demo\n\nA sample file.\n", encoding="utf-8")
        s = Session(binary, cwd, "open-document.md", renderer, home=home)
        try:
            s.press("ctrl+p", "Open Document", "enter")
            for needle, what in (
                ("Open Document", "Open Document prompt title"),
                ("> _", "empty editable path field"),
                ("Enter open", "prompt open control"),
                ("Esc cancel", "prompt cancel control"),
                ("Ctrl+PageUp/PageDown switch tabs", "prompt tab-switch controls"),
            ):
                expect(s, needle, what)
            save_png(s.snap(), out / "open-document-prompt.png")
            s.press("esc")
            if "Enter open" in s.text():
                raise SystemExit("capture.py: Esc did not dismiss Open Document prompt")
        finally:
            s.close()

        # Defence in depth: never launch a browser, even if a future keybinding changes.
        # These absolute-interpreter stubs only record an unexpected opener invocation.
        tools = cwd / "tools"
        tools.mkdir(mode=0o700)
        marker = cwd / "opener-called"
        for name in ("open", "xdg-open"):
            stub = tools / name
            stub.write_text(f"#!{sys.executable}\nfrom pathlib import Path\nPath({str(marker)!r}).touch()\n", encoding="utf-8")
            stub.chmod(0o700)
        (cwd / "link-policy.md").write_text("[Inspect this link](https://example.com/readme-demo)\n", encoding="utf-8")
        s = Session(binary, cwd, "link-policy.md", renderer, home=home, trust=True, private_path=tools)
        try:
            s.press("ctrl+p", "Open Link", "enter")
            for needle in ("https://example.com/readme-demo", "Open this link?", "Enter confirms", "Ctrl+Enter confirms", "Esc cancels"):
                expect(s, needle, "first-open link policy confirmation")
            save_png(s.snap(), out / "link-policy-prompt.png")
            s.press("esc")
            if "Open this link?" in s.text():
                raise SystemExit("capture.py: Esc did not dismiss link confirmation")
        finally:
            s.close()
        if marker.exists():
            raise SystemExit("capture.py: capture unexpectedly invoked a link opener")

        # Workspace trust prompt on startup when .editxr/config.toml is present without --trust.
        trust_cwd = cwd / "workspace-trust"
        (trust_cwd / ".editxr").mkdir(parents=True, mode=0o700)
        (trust_cwd / ".editxr" / "config.toml").write_text("tab_width = 8\n", encoding="utf-8")
        (trust_cwd / "workspace-trust.md").write_text(
            "# Project notes\n\nA project with a workspace configuration.\n",
            encoding="utf-8",
        )
        s = Session(binary, trust_cwd, "workspace-trust.md", renderer, home=home, trust=False)
        try:
            for needle, what in (
                ("Workspace trust", "workspace trust prompt title"),
                (".editxr/config.toml controls workspace settings.", "workspace config path explanation"),
                ("Restricted ignores workspace keymap overrides,", "restricted keymap explanation"),
                ("enable_lsp, enable_agent_writes, enable_treesitter.", "restricted capability flags"),
                ("Esc/n: stay Restricted (default)", "stay restricted control"),
                ("Enter/y: trust for this session and reload config", "grant session trust control"),
            ):
                expect(s, needle, what)
            save_png(s.snap(), out / "trust-prompt.png")
            s.press("esc")
            if "Workspace trust" in s.text():
                raise SystemExit("capture.py: Esc did not dismiss workspace trust prompt")
            expect(s, "Workspace remains Restricted", "stay-restricted status notification")
        finally:
            s.close()

        # Typed-input trigger mode: typing `# ` then `Title` at block start in an empty document
        # converts the row to a heading with its `# ` marker hidden even while the caret remains
        # on the line (canonical source `# Title`, 7 per-key transactions `r7`, caret at `Ln 1, Col 8`).
        (cwd / "typed-trigger.md").write_text("", encoding="utf-8")
        s = Session(binary, cwd, "typed-trigger.md", renderer, home=home)
        try:
            for ch in "# ":
                s.press(ch)
            for ch in "Title":
                s.press(ch)
            for needle, what in (
                ("Title", "converted heading row after typing '# ' and 'Title'"),
                ("typed-trigger.md [+] | r7", "status bar dirty marker and seven per-key transactions"),
                ("Ln 1, Col 8", "status bar caret column accounting for the hidden '# ' prefix"),
            ):
                expect(s, needle, what)
            if "# Title" in s.text():
                raise SystemExit(f"capture.py: typed-trigger row still shows raw '# Title':\n{s.text()}")
            save_png(s.snap(), out / "typed-trigger.png")
        finally:
            s.close()
        verify_readme_assets(ROOT / "docs" / "SCREENSHOTS.md", out)


def capture(binary: Path, out: Path, only: str | None = None) -> None:
    renderer = Renderer()
    out.mkdir(parents=True, exist_ok=True)
    if only == "shipped":
        capture_shipped(binary, out, renderer)
        return
    if only == "mermaid":
        capture_mermaid(binary, out, renderer)
        return
    if only == "prompts":
        capture_prompts(binary, out, renderer)
        return
    with tempfile.TemporaryDirectory(prefix="editxr-readme-") as tmp:
        cwd = Path(tmp)
        (cwd / "notes.md").write_text(NOTES_MD, encoding="utf-8")
        (cwd / "headings.md").write_text(HEADINGS_MD, encoding="utf-8")
        (cwd / "showcase.md").write_text(SHOWCASE_MD, encoding="utf-8")
        (cwd / "diagram.md").write_text(MERMAID_MD, encoding="utf-8")
        (cwd / "conflict.md").write_text("# Conflict\n\nOriginal text.\n", encoding="utf-8")
        (cwd / "images.md").write_text(IMAGES_MD, encoding="utf-8")
        Image.new("RGB", (64, 48), (90, 140, 200)).save(cwd / "cat.png")

        # 1. Rendered projection, then the raw source toggle (two stills + a GIF).
        s = Session(binary, cwd, "notes.md", renderer)
        expect(s, "Release notes", "the rendered heading")
        save_png(s.snap(), out / "rendered-view.png")
        s.press("ctrl+r")
        expect(s, "# Release notes", "raw source after ctrl+r")
        save_png(s.snap(), out / "raw-source.png")
        s.press("ctrl+r")
        s.snap()
        for _ in range(2):
            s.press("down", "down")
            s.snap()
        expect(s, "## Checklist", "the caret line revealing its syntax")
        save_png(s.frames[-1], out / "caret-reveals-syntax.png")
        s.press("ctrl+p")
        s.snap()
        for ch in "doc":
            s.press(ch)
            s.snap()
        expect(s, "Integration Doctor", "the filtered palette")
        save_png(s.frames[-1], out / "command-palette.png")
        s.press("down", "down")
        s.snap()
        s.press("esc")
        s.snap()
        s.press("ctrl+q", wait=0.6)
        save_gif(s.frames, out / "views-and-palette.gif")
        s.close()

        # 2. An editing session: move, type, save, undo, and the dirty-quit prompt.
        s = Session(binary, cwd, "notes.md", renderer)
        s.snap()
        for _ in range(3):
            s.press("down", "down")
            s.snap()
        s.press("end")
        s.snap()
        for chunk in (" (r", "ele", "ase", ")"):
            s.press(chunk)
            s.snap()
        expect(s, "Build the workspace (release)", "the typed text")
        expect(s, "[+]", "the dirty marker")
        save_png(s.frames[-1], out / "editing.png")
        s.press("ctrl+s", wait=0.6)
        s.snap()
        expect(s, "Saved successfully", "the save notification")
        s.press("ctrl+z", wait=0.5)
        s.snap()
        s.press("ctrl+q", wait=0.6)
        s.snap()
        print("--- screen after ctrl+q on a dirty document ---")
        print(s.text())
        if s.alive:
            save_png(s.frames[-1], out / "dirty-quit-prompt.png")
        save_gif(s.frames, out / "editing-session.gif")
        s.close()

        # 3a. Headings H1 to H6 in the rendered view.
        s = Session(binary, cwd, "headings.md", renderer)
        expect(s, "Heading level six", "all six heading levels")
        save_png(s.snap(), out / "headings.png")
        s.press("ctrl+q", wait=0.6)
        s.close()

        # 3a2. The markdown constructs the rendered view projects (links, quotes, rules, task boxes,
        # spaced bullets, closing hashes, nested emphasis, table cell markup, setext headings,
        # escapes, entities, reference links, bare URLs, inline images). The caret goes to the last
        # line so no line of the tour is revealed as raw source (it sits on the empty line after the last definition, which draws nothing).
        s = Session(binary, cwd, "showcase.md", renderer, rows=SHOWCASE_ROWS)
        expect(s, "Projection tour", "the showcase heading")
        s.press(*(["down"] * 60), wait=0.8)
        for needle, what in (("Projection tour", "the heading without its closing hashes"),
                             ("Setext title", "the setext heading"), ("an open task", "the task items"),
                             ("indented code keeps its text", "the indented code")):
            expect(s, needle, what)
        screen_text = s.text()
        # Projected, not raw: the syntax the projection hides must be absent and its result present.
        for raw in ("##", "[ ]", "[x]", "====", "&copy;", "](", "***", "\\*", "{width"):
            if raw in screen_text:
                raise SystemExit(f"capture.py: showcase still shows raw syntax {raw!r}:\n{screen_text}")
        expect(s, "\u00a9", "the &copy; entity drawn as its character")
        expect(s, "*stay literal*", "the escaped stars drawn literally")
        save_png(s.snap(), out / "projection-showcase.png")
        s.press("ctrl+q", wait=0.6)
        s.close()

        # 3b. Mermaid block: the editor's built-in text preview.
        s = Session(binary, cwd, "diagram.md", renderer)
        expect(s, "[rope]", "the built-in mermaid preview")
        print("--- mermaid scene ---")
        print(s.text())
        save_png(s.snap(), out / "mermaid-preview.png")
        s.press("ctrl+q", wait=0.6)
        s.close()

        # 3c. External write to an open, dirty file: the conflict modal.
        # Short fixed path so the modal shows no machine-specific temp directory.
        with tempfile.TemporaryDirectory(prefix="editxr-conflict-", dir="/tmp") as demo_dir:
            demo = Path(demo_dir)
            (demo / "conflict.md").write_text("# Conflict\n\nOriginal text.\n", encoding="utf-8")
            s = Session(binary, demo, "conflict.md", renderer)
            s.press("end", "!")
            expect(s, "[+]", "the dirty marker")
            (demo / "conflict.md").write_text("# Conflict\n\nChanged on disk by another program.\n", encoding="utf-8")
            s.pump(6.0)
            print("--- conflict scene ---")
            print(s.text())
            redact_conflict_capture_path(s)
            save_png(s.snap(), out / "conflict-modal.png")
            s.close()

        # 4. An image reference without kitty graphics: the text placeholder.
        s = Session(binary, cwd, "images.md", renderer)
        expect(s, "64x48 px", "the image placeholder")
        save_png(s.snap(), out / "image-placeholder.png")
        s.press("ctrl+q", wait=0.6)
        s.close()

        # 5. Ctrl+G inserts an image reference line; the unfiltered palette; the Find prompt.
        (cwd / "insert.md").write_text(NOTES_MD, encoding="utf-8")  # fresh name: no leftover recovery record
        s = Session(binary, cwd, "insert.md", renderer)
        print("--- insert scene ---")
        print(s.text())
        s.press("down", "down", "down")
        s.press("ctrl+g", wait=0.6)
        expect(s, "image.png - unavailable", "the inserted image reference")
        expect(s, "[+]", "the dirty marker")
        save_png(s.snap(), out / "image-insert.png")
        s.press("ctrl+p")
        for needle, what in (("Find", "the Find entry"), ("Undo", "the Undo entry"),
                             ("Redo", "the Redo entry"), ("Quit", "the Quit entry")):
            expect(s, needle, what)
        save_png(s.snap(), out / "palette-all.png")
        s.press("esc")
        s.press("ctrl+f", wait=0.6)
        expect(s, "Search:", "the Find prompt")
        save_png(s.snap(), out / "find-prompt.png")
        s.close()

    # 4. The built-in mermaid flowchart preview and shipped additions.
    capture_mermaid(binary, out, renderer)
    capture_shipped(binary, out, renderer)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, default=ROOT / "target" / "release" / "editxr")
    parser.add_argument("--out", type=Path, default=HERE)
    parser.add_argument("--only", choices=["mermaid", "prompts", "shipped"], help="regenerate just one scene")
    args = parser.parse_args()
    if not args.binary.exists():
        sys.exit(f"capture.py: {args.binary} not found; run `cargo build --release -p editxr`")
    # Never touch the real recovery records: run the editor with a throwaway HOME.
    with tempfile.TemporaryDirectory(prefix="editxr-home-") as home:
        os.environ["HOME"] = home
        capture(args.binary.resolve(), args.out.resolve(), args.only)


if __name__ == "__main__":
    main()
