#!/usr/bin/env python3
"""Regenerate README and docs/SCREENSHOTS.md visuals using real Kitty and `kitten @ screenshot`.

Runs a single Kitty instance per terminal background palette (dark Pantera, light, and
high-contrast), drives the release `editxr` binary across isolated tabs via
`kitten @ --to unix:<socket>`, verifies screen text before every capture, pauses between
frames, and writes window-only PNGs and multi-frame GIFs into `docs/assets/readme/`.

Works identically on Linux (including headless Xvfb with Mesa `llvmpipe`) and macOS
(when an interactive Aqua desktop session is active).
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import json
import math
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request
import zlib
from pathlib import Path
from typing import Iterator

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
MERMAID_FIXTURE = HERE / "mermaid-save-flow.mmd"
DEFAULT_FRAME_PAUSE = 0.20
FRAME_MS = 450
LAST_FRAME_MS = 1600
LINK_RE = re.compile(r"http://127\.0\.0\.1:(\d+)/#t=([A-Za-z0-9_-]{16,})")

NOTES_MD = """\
# Release notes

A quick look at **bold**, *italic*, `code` and a [link](https://example.com).

## Checklist

- [ ] Build the workspace
- [ ] Run the battery
  - fmt, clippy, tests
- [x] Ship single-writer core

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

MERMAID_DOC = """\
# Save flow

How a save travels through editxr, drawn by the built-in mermaid preview:

```mermaid
{diagram}```

Below the diagram.
"""

FRONTMATTER_GUTTER_MD = """\
---
title: Release Architecture
owners: [editor-core, protocol]
status: active
---

# Line Gutter and Selection

Toggle the line-number gutter with `Ctrl+T` and select ranges with `Shift+Arrows`.

- Revision-checked transactions keep human and agent edits ordered.
- YAML and TOML front matter stays byte-accurate on disk.
"""


def plain_screen(ansi: str) -> str:
    without_osc66 = re.sub(r"\x1b\]66;[^;\x07\x1b]*;([^\x07\x1b]*)(?:\x07|\x1b\\)", r"\1", ansi)
    without_osc = re.sub(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)", "", without_osc66)
    return re.sub(r"\x1b\[[0-9;:<?>=]*[ -/]*[@-~]", "", without_osc)


def find_kitty() -> str | None:
    for candidate in (
        shutil.which("kitty"),
        "/Applications/kitty.app/Contents/MacOS/kitty",
        "/Applications/Kitty.app/Contents/MacOS/kitty",
    ):
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    return None


def find_kitten(kitty: str | None = None) -> str | None:
    candidates: list[str | None] = []
    if kitty:
        kp = Path(kitty)
        candidates.append(str(kp.parent / "kitten"))
        try:
            candidates.append(str(kp.resolve().parent / "kitten"))
        except OSError:
            pass
    candidates.extend(
        (
            shutil.which("kitten"),
            "/Applications/kitty.app/Contents/MacOS/kitten",
            "/Applications/Kitty.app/Contents/MacOS/kitten",
        )
    )
    for candidate in candidates:
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    return None


def has_macos_gui_session() -> bool:
    if sys.platform != "darwin":
        return True
    try:
        import ctypes

        cg = ctypes.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
        cg.CGSessionCopyCurrentDictionary.restype = ctypes.c_void_p
        return bool(cg.CGSessionCopyCurrentDictionary())
    except Exception:
        return False


def gui_session_active() -> tuple[bool, str]:
    if sys.platform == "darwin":
        pgrep = shutil.which("pgrep") or "/usr/bin/pgrep"
        dock = subprocess.run(
            [pgrep, "-x", "-u", str(os.getuid()), "Dock"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=5,
            check=False,
        )
        if dock.returncode != 0 or not dock.stdout.strip():
            return False, "no active macOS GUI session (Dock is not running; log in to desktop)"
        if not has_macos_gui_session():
            return False, "no active macOS Aqua GUI session (WindowServer session inactive)"
        return True, ""
    if not (os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")):
        return False, "no active GUI display session (DISPLAY and WAYLAND_DISPLAY are unset)"
    return True, ""


def _require_pil():
    try:
        from PIL import Image, ImageDraw
        from PIL.Image import open as open_image

        return Image, ImageDraw, open_image
    except ImportError as exc:  # pragma: no cover - setup message
        sys.exit(f"capture_kitty.py live GIF/card capture requires Pillow (`python3-pil` or `pip install pillow`): {exc}")


def write_solid_png(dest: Path, width: int, height: int, rgb: tuple[int, int, int]) -> None:
    """Write a valid RGB PNG using only Python stdlib `struct` and `zlib`."""
    def chunk(tag: bytes, payload: bytes) -> bytes:
        crc = zlib.crc32(tag + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", crc)

    row = b"\x00" + bytes(rgb) * width
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    raw = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(row * height)) + chunk(b"IEND", b"")
    dest.write_bytes(raw)


def png_dimensions(path: Path) -> tuple[int, int]:
    data = path.read_bytes()
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError(f"invalid PNG header in {path}")
    width, height = struct.unpack(">II", data[16:24])
    return int(width), int(height)


def save_gif(frame_paths: list[Path], out_path: Path) -> None:
    image_mod, _draw_mod, open_image = _require_pil()
    images = [open_image(p).convert("P", palette=image_mod.Palette.ADAPTIVE, colors=128) for p in frame_paths]
    durations = [FRAME_MS] * (len(images) - 1) + [LAST_FRAME_MS]
    images[0].save(
        out_path,
        save_all=True,
        append_images=images[1:],
        duration=durations,
        loop=0,
        optimize=True,
        disposal=1,
    )
    print(f"wrote {out_path.name} ({len(images)} frames, {out_path.stat().st_size // 1024} KB)", flush=True)


def build_inline_graphic_card(dest: Path) -> None:
    """Create a clean multi-panel PNG card to demonstrate Kitty inline graphics (F-055)."""
    width, height = 480, 150
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        write_solid_png(dest, width, height, (28, 27, 36))
        return
    img = Image.new("RGB", (width, height), (28, 27, 36))
    draw = ImageDraw.Draw(img)
    draw.rectangle([2, 2, width - 3, height - 3], outline=(107, 80, 255), width=2)
    boxes = [
        (24, 38, 150, 112, (0, 164, 255), "Markdown"),
        (178, 38, 304, 112, (139, 117, 255), "Single Writer"),
        (332, 38, 456, 112, (0, 255, 178), "Kitty GPU"),
    ]
    for x0, y0, x1, y1, color, label in boxes:
        draw.rectangle([x0, y0, x1, y1], fill=(42, 40, 54), outline=color, width=3)
        draw.rectangle([x0, y0, x1, y0 + 10], fill=color)
        draw.text((x0 + 16, y0 + 32), label, fill=(245, 245, 250))
    for ax in (154, 308):
        draw.line([ax, 75, ax + 20, 75], fill=(255, 135, 215), width=3)
        draw.polygon([(ax + 20, 75), (ax + 13, 69), (ax + 13, 81)], fill=(255, 135, 215))
    img.save(dest, format="PNG")


class LocalIpcClient:
    """4-byte big-endian length-prefixed JSON-RPC client for editxr's local Unix socket."""

    def __init__(self, sock_path: Path) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5.0)
        self.sock.connect(str(sock_path))
        self._next_id = 1

    def __enter__(self) -> "LocalIpcClient":
        return self

    def __exit__(self, *_exc: object) -> None:
        self.sock.close()

    def _recv_exact(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise RuntimeError("IPC socket closed early")
            buf.extend(chunk)
        return bytes(buf)

    def rpc(self, method: str, params: dict | None = None) -> dict:
        req_id = self._next_id
        self._next_id += 1
        body = json.dumps(
            {"jsonrpc": "2.0", "id": req_id, "method": method, "params": params or {}}
        ).encode("utf-8")
        self.sock.sendall(struct.pack(">I", len(body)) + body)
        (resp_len,) = struct.unpack(">I", self._recv_exact(4))
        return json.loads(self._recv_exact(resp_len).decode("utf-8"))


class LoopbackWs:
    """Minimal stdlib RFC 6455 client for local loopback `--web` sessions."""

    def __init__(self, port: int) -> None:
        ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
        req = (
            "GET /ws HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{port}\r\n"
            f"Origin: http://127.0.0.1:{port}\r\n"
            "Sec-Fetch-Site: same-origin\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {ws_key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        ).encode("ascii")
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=5.0)
        self.sock.settimeout(5.0)
        self.sock.sendall(req)
        buf = bytearray()
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("WebSocket closed during upgrade")
            buf.extend(chunk)
        head, rest = bytes(buf).split(b"\r\n\r\n", 1)
        if b" 101 " not in head.split(b"\r\n", 1)[0]:
            self.sock.close()
            raise RuntimeError(f"WebSocket upgrade failed: {head!r}")
        self._buf = bytearray(rest)

    def __enter__(self) -> "LoopbackWs":
        return self

    def __exit__(self, *_exc: object) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def _read_exact(self, n: int) -> bytes:
        while len(self._buf) < n:
            chunk = self.sock.recv(max(4096, n - len(self._buf)))
            if not chunk:
                raise RuntimeError("WebSocket closed early")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_json(self, payload_obj: dict) -> None:
        payload = json.dumps(payload_obj).encode("utf-8")
        mask = os.urandom(4)
        header = bytearray([0x81])
        if len(payload) < 126:
            header.append(0x80 | len(payload))
        else:
            header.append(0x80 | 126)
            header.extend(struct.pack(">H", len(payload)))
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + mask + masked)

    def recv_json(self) -> dict:
        b0, b1 = self._read_exact(2)
        length = b1 & 0x7F
        if length == 126:
            (length,) = struct.unpack(">H", self._read_exact(2))
        elif length == 127:
            (length,) = struct.unpack(">Q", self._read_exact(8))
        data = self._read_exact(length)
        if (b0 & 0x0F) != 1:
            raise RuntimeError(f"unexpected WebSocket opcode {b0 & 0x0F}")
        return json.loads(data.decode("utf-8"))


class KittyTab:
    def __init__(self, harness: "KittyHarness", win_id: int, cols: int, rows: int) -> None:
        self.harness = harness
        self.win_id = win_id
        self.match = f"id:{win_id}"
        self.cols = cols
        self.rows = rows

    def send_key(self, *keys: str, delay: float = 0.08) -> None:
        for key in keys:
            self.harness.remote("send-key", "--match", self.match, key)
            if delay > 0:
                time.sleep(delay)

    def send_text(self, text: str, delay: float = 0.08) -> None:
        self.harness.remote("send-text", "--match", self.match, text)
        if delay > 0:
            time.sleep(delay)

    def screen_text(self) -> str:
        ansi = self.harness.remote("get-text", "--match", self.match, "--ansi")
        return plain_screen(ansi)

    def wait_text(self, needle: str, timeout: float = 15.0) -> str:
        deadline = time.monotonic() + timeout
        last = ""
        while time.monotonic() < deadline:
            last = self.screen_text()
            if needle in last:
                return last
            time.sleep(0.08)
        raise RuntimeError(f"Kitty window {self.match} did not show {needle!r}; last screen:\n{last}")

    def wait_gone(self, needle: str, timeout: float = 15.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if needle not in self.screen_text():
                return
            time.sleep(0.08)
        raise RuntimeError(f"Kitty window {self.match} did not dismiss {needle!r}")

    def palette_open(self, query: str = "", expect: str | None = None) -> None:
        self.send_key("ctrl+p", delay=0.12)
        self.wait_text("Quit")
        if query:
            self.send_text(query, delay=0.12)
        if expect:
            self.wait_text(expect)

    def palette_run(self, query: str, expect: str | None = None) -> None:
        self.send_key("ctrl+p", delay=0.12)
        self.wait_text(">")
        self.send_text(query, delay=0.12)
        self.wait_text(expect or query)
        self.send_key("enter", delay=0.15)

    def child_pid(self) -> int:
        win = self.harness.window_info(self.win_id)
        pid = win.get("pid")
        if type(pid) is not int:
            raise RuntimeError(f"missing child pid on window {win!r}")
        return pid

    def repaint(self) -> None:
        for target_cols in (self.cols + 1, self.cols):
            self.harness.remote(
                "resize-os-window",
                "--match",
                f"id:{self.harness.anchor_id}",
                "--unit=cells",
                f"--width={target_cols}",
                f"--height={self.rows}",
            )
            self.harness.wait_size((target_cols, self.rows), window_id=self.win_id)
        time.sleep(0.12)

    def snap(self, dest: Path, settle: float = 0.12) -> Path:
        self.harness.remote("focus-window", "--match", self.match)
        self.harness.wait_size((self.cols, self.rows), window_id=self.win_id)
        if settle > 0:
            time.sleep(settle)
        self.harness.remote("screenshot", "--match", self.match, str(dest))
        width, height = png_dimensions(dest)
        deadline = time.monotonic() + 2.0
        while (width % self.cols != 0 or height % self.rows != 0) and time.monotonic() < deadline:
            time.sleep(0.06)
            self.harness.remote("screenshot", "--match", self.match, str(dest))
            width, height = png_dimensions(dest)
        print(f"wrote {dest.name} ({width}x{height} px, {dest.stat().st_size // 1024} KB)", flush=True)
        if self.harness.frame_pause > 0:
            time.sleep(self.harness.frame_pause)
        return dest


class KittyHarness:
    def __init__(
        self,
        kitty: str,
        kitten: str,
        work: Path,
        *,
        frame_pause: float = DEFAULT_FRAME_PAUSE,
        extra_overrides: tuple[str, ...] = (),
    ) -> None:
        self.kitty = kitty
        self.kitten = kitten
        self.work = work
        self.frame_pause = frame_pause
        self.extra_overrides = extra_overrides
        self.session_dir: Path | None = None
        self.socket: Path | None = None
        self.process: subprocess.Popen[str] | None = None
        self.anchor_id: int = 1

    def __enter__(self) -> "KittyHarness":
        sock_root = Path("/tmp") if Path("/tmp").is_dir() else self.work
        self.session_dir = Path(tempfile.mkdtemp(prefix="ekd-", dir=sock_root))
        self.socket = self.session_dir / "kitty.sock"
        khome = Path(tempfile.mkdtemp(prefix="khome-", dir=self.work))
        os.chmod(khome, 0o700)
        kcaches = self.work / "kitty-caches"
        kcaches.mkdir(mode=0o700, exist_ok=True)
        env = dict(
            os.environ,
            HOME=str(khome),
            XDG_CONFIG_HOME=str(khome / ".config"),
            XDG_STATE_HOME=str(khome / ".local" / "state"),
            XDG_DATA_HOME=str(khome / ".local" / "share"),
            XDG_CACHE_HOME=str(kcaches),
        )
        env.pop("NO_COLOR", None)
        cmd = [
            self.kitty,
            "--config",
            "NONE",
            "--session",
            "none",
            "--listen-on",
            f"unix:{self.socket}",
            "--title",
            "editxr docs capture",
            "-o",
            "allow_remote_control=socket-only",
            "-o",
            "remember_window_size=no",
            "-o",
            "tab_bar_style=hidden",
            "-o",
            "confirm_os_window_close=0",
            "-o",
            "macos_hide_from_tasks=yes",
            "-o",
            "font_size=11.0",
            "-o",
            "initial_window_width=100c",
            "-o",
            "initial_window_height=34c",
        ]
        if sys.platform != "darwin" and os.environ.get("DISPLAY") and not os.environ.get("WAYLAND_DISPLAY"):
            cmd.extend(["-o", "linux_display_server=x11"])
        for ov in self.extra_overrides:
            cmd.extend(["-o", ov])
        cmd.extend([sys.executable, "-c", "import time; time.sleep(86400)"])
        self.process = subprocess.Popen(
            cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            env=env,
        )
        deadline = time.monotonic() + 30.0
        while not self.socket.exists() and self.process.poll() is None and time.monotonic() < deadline:
            time.sleep(0.05)
        if not self.socket.exists():
            raise RuntimeError("Kitty remote-control socket did not appear")
        wins = self.list_windows()
        if len(wins) != 1:
            raise RuntimeError(f"expected 1 initial Kitty anchor window, got {len(wins)}")
        self.anchor_id = int(wins[0]["id"])
        return self

    def __exit__(self, *_exc: object) -> None:
        try:
            if self.process is not None and self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=5)
        finally:
            if self.session_dir is not None:
                shutil.rmtree(self.session_dir, ignore_errors=True)

    def remote(self, *args: str) -> str:
        assert self.socket is not None
        res = subprocess.run(
            [self.kitten, "@", "--to", f"unix:{self.socket}", *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
            check=False,
        )
        if res.returncode != 0:
            raise RuntimeError(f"kitten @ {' '.join(args)} failed ({res.returncode}): {res.stderr.strip()}")
        return res.stdout

    def list_windows(self) -> list[dict]:
        tree = json.loads(self.remote("ls"))
        return [w for osw in tree for tab in osw["tabs"] for w in tab["windows"]]

    def window_info(self, window_id: int) -> dict:
        matches = [w for w in self.list_windows() if w.get("id") == window_id]
        if len(matches) != 1:
            raise RuntimeError(f"expected window id:{window_id}, found {len(matches)}")
        return matches[0]

    def wait_size(self, expected: tuple[int, int], *, window_id: int, timeout: float = 20.0) -> None:
        deadline = time.monotonic() + timeout
        actual = None
        while time.monotonic() < deadline:
            info = self.window_info(window_id)
            actual = (info["columns"], info["lines"])
            if actual == expected:
                return
            time.sleep(0.08)
        raise RuntimeError(f"window id:{window_id} size {actual} != expected {expected}")

    def wait_window_closed(self, window_id: int, timeout: float = 15.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if all(w.get("id") != window_id for w in self.list_windows()):
                return
            time.sleep(0.05)
        raise RuntimeError(f"window id:{window_id} did not close")

    @contextlib.contextmanager
    def open_tab(
        self,
        cmd_args: list[str],
        *,
        cwd: Path,
        cols: int = 100,
        rows: int = 34,
        home: Path | None = None,
        extra_env: dict[str, str | None] | None = None,
    ) -> Iterator[KittyTab]:
        tab_home = home or Path(tempfile.mkdtemp(prefix="thome-", dir=self.work))
        tab_home.mkdir(parents=True, exist_ok=True)
        os.chmod(tab_home, 0o700)
        rt_dir = Path(tempfile.mkdtemp(prefix="ekrt-", dir="/tmp"))
        os.chmod(rt_dir, 0o700)
        self.remote(
            "resize-os-window",
            "--match",
            f"id:{self.anchor_id}",
            "--unit=cells",
            f"--width={cols}",
            f"--height={rows}",
        )
        self.wait_size((cols, rows), window_id=self.anchor_id)
        env_map: dict[str, str | None] = {
            "HOME": str(tab_home),
            "XDG_CONFIG_HOME": str(tab_home / ".config"),
            "XDG_STATE_HOME": str(tab_home / ".local" / "state"),
            "XDG_DATA_HOME": str(tab_home / ".local" / "share"),
            "XDG_RUNTIME_DIR": str(rt_dir),
            "COLORTERM": "truecolor",
            "NO_COLOR": None,
        }
        if extra_env:
            env_map.update(extra_env)
        launch_cmd = ["launch", "--type=tab", f"--cwd={cwd}"]
        for key, val in env_map.items():
            if val is None:
                launch_cmd.append(f"--env={key}")
            else:
                launch_cmd.append(f"--env={key}={val}")
        launch_cmd.extend(cmd_args)
        win_id = int(self.remote(*launch_cmd).strip())
        tab = KittyTab(self, win_id, cols, rows)
        try:
            self.wait_size((cols, rows), window_id=win_id)
            yield tab
        finally:
            try:
                self.remote("close-window", "--ignore-no-match", "--match", f"id:{win_id}")
                self.wait_window_closed(win_id)
            finally:
                shutil.rmtree(rt_dir, ignore_errors=True)


def write_fake_lsp_server(dest: Path) -> Path:
    script = dest / "demo_lsp.py"
    body = """\
#!/usr/bin/env python3
import json, sys

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("ascii", "replace").strip()
        if not s:
            break
        if ":" in s:
            k, v = s.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    if n <= 0:
        return None
    return json.loads(sys.stdin.buffer.read(n).decode("utf-8", "replace"))

def send_msg(obj):
    raw = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\\r\\n\\r\\n".encode("ascii") + raw)
    sys.stdout.buffer.flush()

SYMBOLS = [
    {
        "name": "SingleWriterEngine",
        "kind": 23,
        "range": {"start": {"line": 2, "character": 0}, "end": {"line": 5, "character": 1}},
        "selectionRange": {"start": {"line": 2, "character": 11}, "end": {"line": 2, "character": 29}},
    },
    {
        "name": "open_workspace_document",
        "kind": 12,
        "range": {"start": {"line": 7, "character": 0}, "end": {"line": 10, "character": 1}},
        "selectionRange": {"start": {"line": 7, "character": 7}, "end": {"line": 7, "character": 30}},
    },
    {
        "name": "apply_verified_transaction",
        "kind": 12,
        "range": {"start": {"line": 12, "character": 0}, "end": {"line": 15, "character": 1}},
        "selectionRange": {"start": {"line": 12, "character": 7}, "end": {"line": 12, "character": 33}},
    },
    {
        "name": "project_markdown_viewport",
        "kind": 12,
        "range": {"start": {"line": 17, "character": 0}, "end": {"line": 20, "character": 1}},
        "selectionRange": {"start": {"line": 17, "character": 7}, "end": {"line": 17, "character": 32}},
    },
]

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method", "")
    if method == "initialize":
        send_msg({"jsonrpc": "2.0", "id": msg.get("id"), "result": {"capabilities": {"documentSymbolProvider": True}}})
    elif method == "textDocument/documentSymbol":
        send_msg({"jsonrpc": "2.0", "id": msg.get("id"), "result": SYMBOLS})
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": msg.get("id"), "result": None})
    elif method == "exit":
        break
"""
    script.write_text(body, encoding="utf-8")
    script.chmod(0o755)
    return script


def run_git(repo: Path, *args: str) -> None:
    env = dict(os.environ, GIT_AUTHOR_NAME="Example Author", GIT_AUTHOR_EMAIL="author@example.com",
               GIT_COMMITTER_NAME="Example Author", GIT_COMMITTER_EMAIL="author@example.com")
    subprocess.run(
        ["git", "-C", str(repo), *args],
        env=env,
        check=True,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=15,
    )


def check_glx_llvmpipe() -> tuple[bool, str]:
    glxinfo = shutil.which("glxinfo")
    if not glxinfo:
        return False, "glxinfo executable not found on PATH"
    res = subprocess.run(
        [glxinfo, "-B"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=10,
        check=False,
    )
    if res.returncode != 0:
        return False, f"glxinfo -B failed ({res.returncode}): {res.stderr.strip()}"
    if "llvmpipe" not in res.stdout.lower():
        return False, f"glxinfo -B renderer is not llvmpipe:\n{res.stdout.strip()}"
    return True, res.stdout


def verify_docs_assets(assets_dir: Path, doc_paths: tuple[Path, ...]) -> list[str]:
    problems: list[str] = []
    referenced: set[str] = set()
    ref_re = re.compile(r"(?:docs/)?assets/readme/([A-Za-z0-9_.-]+\.(?:png|gif|jpg|jpeg))")
    for doc in doc_paths:
        if not doc.is_file():
            problems.append(f"missing doc file: {doc}")
            continue
        referenced.update(ref_re.findall(doc.read_text(encoding="utf-8")))
    for name in sorted(referenced):
        asset = assets_dir / name
        if not asset.is_file() or asset.stat().st_size == 0:
            problems.append(f"referenced asset missing or empty: {asset}")
            continue
        head = asset.read_bytes()[:8]
        if name.endswith(".png") and head != b"\x89PNG\r\n\x1a\n":
            problems.append(f"invalid PNG signature: {asset}")
        elif name.endswith(".gif") and not head.startswith((b"GIF87a", b"GIF89a")):
            problems.append(f"invalid GIF signature: {asset}")
        elif name.endswith((".jpg", ".jpeg")) and not head.startswith(b"\xff\xd8\xff"):
            problems.append(f"invalid JPEG signature: {asset}")
    present = {
        p.name
        for p in assets_dir.iterdir()
        if p.is_file() and p.suffix.lower() in {".png", ".gif", ".jpg", ".jpeg"}
    }
    for orphan in sorted(present - referenced):
        problems.append(f"unreferenced visual asset in {assets_dir}: {orphan}")
    return problems


def _alloc_demo_base() -> Path:
    preferred = Path("/tmp/demo")
    try:
        preferred.mkdir(mode=0o700, exist_ok=False)
        return preferred
    except OSError:
        base = Path(tempfile.mkdtemp(prefix="demo-", dir="/tmp"))
        os.chmod(base, 0o700)
        return base


def capture_all(
    binary: Path,
    out: Path,
    kitty: str,
    kitten: str,
    frame_pause: float,
    *,
    skip_existing: bool = False,
) -> None:
    out.mkdir(parents=True, exist_ok=True)
    demo_base = _alloc_demo_base()
    try:
        with tempfile.TemporaryDirectory(prefix="editxr-kcap-") as work_tmp:
            work = Path(work_tmp)
            gif_tmp = work / "gif-frames"
            gif_tmp.mkdir()

            # Shared clean demo workspace with short neutral paths.
            demo = demo_base / "workspace"
            demo.mkdir(parents=True)
            (demo / "notes.md").write_text(NOTES_MD, encoding="utf-8")
            (demo / "headings.md").write_text(HEADINGS_MD, encoding="utf-8")
            (demo / "showcase.md").write_text(SHOWCASE_MD, encoding="utf-8")
            (demo / "save-flow.md").write_text(
                MERMAID_DOC.format(diagram=MERMAID_FIXTURE.read_text(encoding="utf-8")),
                encoding="utf-8",
            )
            (demo / "frontmatter.md").write_text(FRONTMATTER_GUTTER_MD, encoding="utf-8")
            write_solid_png(demo / "cat.png", 64, 48, (90, 140, 200))
            (demo / "images.md").write_text(
                "# Images\n\nBefore the picture.\n\n![Diagram placeholder](missing-diagram.png){width=38c height=5c}\n\nAfter the picture.\n",
                encoding="utf-8",
            )
            build_inline_graphic_card(demo / "pipeline-card.png")
            (demo / "inline-kitty.md").write_text(
                "# Kitty Inline Graphics\n\n"
                "Images render directly inside Kitty via the graphics protocol:\n\n"
                "![Pipeline card](pipeline-card.png){width=54c height=9c}\n\n"
                "Terminals without graphics fall back to a sized text placeholder.\n",
                encoding="utf-8",
            )

            def need(*names: str) -> bool:
                return not skip_existing or any(not (out / n).is_file() for n in names)

            with KittyHarness(kitty, kitten, work, frame_pause=frame_pause) as kh:
                # 1. Rendered projection, raw source toggle, caret reveal, filtered command palette + GIF.
                if need("rendered-view.png", "raw-source.png", "caret-reveals-syntax.png", "command-palette.png", "views-and-palette.gif"):
                    vp_frames: list[Path] = []
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=38) as tab:
                        tab.wait_text("Release notes")
                        tab.wait_text("editxr-projection")
                        tab.snap(out / "rendered-view.png")
                        vp_frames.append(out / "rendered-view.png")

                        tab.send_key("ctrl+r", delay=0.15)
                        tab.wait_text("# Release notes")
                        tab.repaint()
                        tab.snap(out / "raw-source.png")
                        vp_frames.append(out / "raw-source.png")

                        tab.send_key("ctrl+r", delay=0.15)
                        tab.wait_text("editxr-projection")
                        vp_frames.append(tab.snap(gif_tmp / "vp-02.png"))

                        for idx in range(2):
                            tab.send_key("down", "down", delay=0.08)
                            vp_frames.append(tab.snap(gif_tmp / f"vp-move-{idx}.png"))
                        tab.wait_text("## Checklist")
                        tab.snap(out / "caret-reveals-syntax.png")
                        vp_frames.append(out / "caret-reveals-syntax.png")

                        tab.palette_open()
                        vp_frames.append(tab.snap(gif_tmp / "vp-pal-0.png"))
                        for idx, ch in enumerate("doc"):
                            tab.send_text(ch, delay=0.10)
                            vp_frames.append(tab.snap(gif_tmp / f"vp-pal-{idx + 1}.png"))
                        tab.wait_text("Help: Integration Doctor")
                        tab.snap(out / "command-palette.png")
                        vp_frames.append(out / "command-palette.png")

                        tab.send_key("down", "down", delay=0.08)
                        vp_frames.append(tab.snap(gif_tmp / "vp-pal-nav.png"))
                        tab.send_key("esc", delay=0.12)
                        vp_frames.append(tab.snap(gif_tmp / "vp-end.png"))
                    save_gif(vp_frames, out / "views-and-palette.gif")

                # 2. Editing session: move, type, save, undo, dirty-quit prompt + GIF.
                if need("editing.png", "dirty-quit-prompt.png", "editing-session.gif"):
                    (demo / "notes.md").write_text(NOTES_MD, encoding="utf-8")
                    ed_frames: list[Path] = []
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=38) as tab:
                        tab.wait_text("Build the workspace")
                        ed_frames.append(tab.snap(gif_tmp / "ed-00.png"))
                        for idx in range(3):
                            tab.send_key("down", "down", delay=0.08)
                            ed_frames.append(tab.snap(gif_tmp / f"ed-mv-{idx}.png"))
                        tab.send_key("end", delay=0.10)
                        ed_frames.append(tab.snap(gif_tmp / "ed-end.png"))
                        for idx, chunk in enumerate((" (r", "ele", "ase", ")")):
                            tab.send_text(chunk, delay=0.08)
                            ed_frames.append(tab.snap(gif_tmp / f"ed-ty-{idx}.png"))
                        tab.wait_text("Build the workspace (release)")
                        tab.wait_text("[+]")
                        tab.snap(out / "editing.png")
                        ed_frames.append(out / "editing.png")

                        tab.send_key("ctrl+s", delay=0.25)
                        tab.wait_text("Saved successfully")
                        ed_frames.append(tab.snap(gif_tmp / "ed-saved.png"))

                        tab.send_key("ctrl+z", delay=0.20)
                        tab.wait_text("[+]")
                        ed_frames.append(tab.snap(gif_tmp / "ed-undo.png"))

                        tab.send_key("ctrl+q", delay=0.20)
                        tab.wait_text("UNSAVED CHANGES")
                        tab.snap(out / "dirty-quit-prompt.png")
                        ed_frames.append(out / "dirty-quit-prompt.png")
                    save_gif(ed_frames, out / "editing-session.gif")
                    (demo / "notes.md").write_text(NOTES_MD, encoding="utf-8")

                # 3. Headings H1..H6 & Projection Showcase & Mermaid Save Flow.
                if need("headings.png"):
                    with kh.open_tab([str(binary), "open", "headings.md"], cwd=demo, cols=100, rows=24) as tab:
                        tab.wait_text("Heading level six")
                        tab.send_key(*(["down"] * 16), delay=0.03)
                        tab.snap(out / "headings.png")

                if need("projection-showcase.png"):
                    with kh.open_tab([str(binary), "open", "showcase.md"], cwd=demo, cols=100, rows=40) as tab:
                        tab.wait_text("Projection tour")
                        tab.send_key(*(["down"] * 45), delay=0.03)
                        tab.wait_text("Setext title")
                        tab.snap(out / "projection-showcase.png")

                if need("mermaid-preview.png"):
                    with kh.open_tab([str(binary), "open", "save-flow.md"], cwd=demo, cols=100, rows=44) as tab:
                        tab.wait_text("Save flow")
                        time.sleep(0.8)
                        tab.send_key(*(["down"] * 85), delay=0.02)
                        tab.wait_text("Below the diagram.")
                        tab.wait_text("Save worker")
                        tab.snap(out / "mermaid-preview.png")

                # 4. External-change conflict modal (clean /tmp/demo path, triggered naturally via watcher).
                if need("conflict-modal.png"):
                    (demo / "conflict.md").write_text("# Conflict\n\nOriginal text on disk.\n", encoding="utf-8")
                    with kh.open_tab([str(binary), "open", "conflict.md"], cwd=demo, cols=100, rows=26) as tab:
                        tab.wait_text("Original text on disk.")
                        tab.send_key("down", "down", "end", delay=0.08)
                        tab.send_text(" (local edit)", delay=0.10)
                        tab.wait_text("[+]")
                        (demo / "conflict.md").write_text("# Conflict\n\nChanged on disk by another writer.\n", encoding="utf-8")
                        try:
                            tab.wait_text("Overwrite disk", timeout=5.0)
                        except RuntimeError:
                            tab.send_key("ctrl+s", delay=0.25)
                            tab.wait_text("Overwrite disk")
                        tab.snap(out / "conflict-modal.png")

                # 5. Shipped prompts: image-reference palette, Open Document, link-policy, workspace trust, typed trigger.
                if need("image-reference-palette.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=26) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_open("Insert Image Reference", expect="Insert Image Reference [ctrl+shift+i]")
                        tab.snap(out / "image-reference-palette.png")

                if need("open-document-prompt.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=26) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_run("File: Open Document", expect="File: Open Document")
                        tab.wait_text("Enter open")
                        tab.snap(out / "open-document-prompt.png")

                if need("link-policy-prompt.png"):
                    tools = work / "safe-openers"
                    tools.mkdir(mode=0o700)
                    for opener in ("open", "xdg-open"):
                        sp = tools / opener
                        sp.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                        sp.chmod(0o755)
                    (demo / "link-policy.md").write_text(
                        "# Link Policy\n\n[Inspect external documentation](https://example.com/readme-demo)\n",
                        encoding="utf-8",
                    )
                    with kh.open_tab(
                        [str(binary), "open", "link-policy.md", "--trust"],
                        cwd=demo,
                        cols=100,
                        rows=26,
                        extra_env={"PATH": f"{tools}:{os.environ.get('PATH', '')}"},
                    ) as tab:
                        tab.wait_text("Inspect external documentation")
                        tab.send_key("down", "down", delay=0.08)
                        tab.palette_run("Open Link", expect="Open Link")
                        tab.wait_text("https://example.com/readme-demo")
                        tab.wait_text("Open this link?")
                        tab.snap(out / "link-policy-prompt.png")

                if need("trust-prompt.png"):
                    trust_ws = demo_base / "trusted-demo"
                    (trust_ws / ".editxr").mkdir(parents=True)
                    (trust_ws / ".editxr" / "config.toml").write_text("tab_width = 4\n", encoding="utf-8")
                    (trust_ws / "project.md").write_text("# Workspace Project\n\nRepository notes.\n", encoding="utf-8")
                    with kh.open_tab([str(binary), "open", "project.md"], cwd=trust_ws, cols=100, rows=26) as tab:
                        tab.wait_text("Workspace trust")
                        tab.wait_text("Esc/n: stay Restricted")
                        tab.snap(out / "trust-prompt.png")

                if need("typed-trigger.png"):
                    (demo / "typed-trigger.md").write_text("", encoding="utf-8")
                    with kh.open_tab([str(binary), "open", "typed-trigger.md"], cwd=demo, cols=100, rows=22) as tab:
                        tab.wait_text("typed-trigger.md")
                        for ch in "# Title":
                            tab.send_text(ch, delay=0.06)
                        tab.wait_text("typed-trigger.md [+] | r7")
                        tab.wait_text("Ln 1, Col 8")
                        tab.snap(out / "typed-trigger.png")

                # 6. F-055 Images: fallback text placeholder, Ctrl+G insert, AND real Kitty inline graphics!
                if need("image-placeholder.png"):
                    with kh.open_tab([str(binary), "open", "images.md"], cwd=demo, cols=100, rows=24) as tab:
                        tab.wait_text("missing-diagram.png")
                        tab.wait_text("unavailable")
                        tab.snap(out / "image-placeholder.png")

                if need("inline-image-kitty.png"):
                    with kh.open_tab([str(binary), "open", "inline-kitty.md"], cwd=demo, cols=100, rows=26) as tab:
                        tab.wait_text("Kitty Inline Graphics")
                        tab.wait_text("Terminals without graphics")
                        time.sleep(0.6)
                        tab.snap(out / "inline-image-kitty.png")

                if need("image-insert.png", "find-prompt.png"):
                    (demo / "insert.md").write_text(NOTES_MD, encoding="utf-8")
                    with kh.open_tab([str(binary), "open", "insert.md"], cwd=demo, cols=100, rows=38) as tab:
                        tab.wait_text("Release notes")
                        tab.send_key("down", "down", "down", delay=0.08)
                        tab.send_key("ctrl+g", delay=0.20)
                        tab.wait_text("image.png")
                        tab.wait_text("unavailable")
                        tab.snap(out / "image-insert.png")

                        tab.send_key("esc", delay=0.08)
                        tab.send_key("ctrl+f", delay=0.15)
                        tab.wait_text("Search:")
                        tab.send_text("Checklist", delay=0.12)
                        tab.wait_text("Checklist")
                        tab.snap(out / "find-prompt.png")

                # 7. F-029 Full Command Palette (all 53 built-in rows — 50 standard + 3 --web — in one tall 100x64 Kitty window!).
                if need("palette-all.png"):
                    with kh.open_tab(
                        [str(binary), "open", "notes.md", "--trust", "--allow-agent-writes", "--web"],
                        cwd=demo,
                        cols=100,
                        rows=64,
                    ) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_open(expect="Agent: Stop agent writes")
                        tab.wait_text("IPC: Resume stopped writes")
                        tab.wait_text("Web: End browser session")
                        tab.snap(out / "palette-all.png")

                # 8. F-059 AI Image Generation consent preview modal.
                if need("image-consent-preview.png"):
                    img_demo = demo_base / "image-consent"
                    img_demo.mkdir()
                    (img_demo / "article.md").write_text(
                        "# Release Architecture\n\nGenerate an inline diagram banner with explicit per-request consent.\n",
                        encoding="utf-8",
                    )
                    with kh.open_tab(
                        [str(binary), "open", "article.md"],
                        cwd=img_demo,
                        cols=104,
                        rows=28,
                        extra_env={"EDITXR_IMAGE_FIXTURE": str(demo / "pipeline-card.png")},
                    ) as tab:
                        tab.wait_text("Release Architecture")
                        tab.palette_run("Generate image", expect="Generate image")
                        tab.wait_text("Enter: preview")
                        tab.send_text("architecture pipeline card", delay=0.12)
                        tab.send_key("enter", delay=0.20)
                        tab.wait_text("[ Deny ]")
                        tab.snap(out / "image-consent-preview.png")

                # 9. F-060 Browser Editing (--web): active WebSocket client + Web: Show browser link modal.
                if need("browser-editing-web.png"):
                    web_demo = demo_base / "web-demo"
                    web_demo.mkdir()
                    (web_demo / "collab.md").write_text(
                        "# Loopback Browser Editing\n\n"
                        "Terminal and local CodeMirror 6 browser tab share one single-writer revision history.\n",
                        encoding="utf-8",
                    )
                    with kh.open_tab(
                        [str(binary), "open", "collab.md", "--web", "--trust"],
                        cwd=web_demo,
                        cols=108,
                        rows=26,
                    ) as tab:
                        tab.wait_text("web: on")
                        tab.palette_run("Web: Show browser link", expect="Web: Show browser link")
                        modal_screen = tab.wait_text("Browser Editing Link")
                        m = LINK_RE.search(modal_screen)
                        if not m:
                            raise RuntimeError(f"missing loopback URL in modal:\n{modal_screen}")
                        port, token = int(m.group(1)), m.group(2)
                        tab.send_key("esc", delay=0.12)
                        req = urllib.request.Request(
                            f"http://127.0.0.1:{port}/exchange",
                            data=json.dumps({"token": token}).encode("utf-8"),
                            method="POST",
                            headers={
                                "Origin": f"http://127.0.0.1:{port}",
                                "Sec-Fetch-Site": "same-origin",
                                "Content-Type": "application/json",
                            },
                        )
                        with urllib.request.urlopen(req, timeout=5.0) as resp:
                            secret = json.loads(resp.read().decode("utf-8"))["secret"]
                        with LoopbackWs(port) as ws:
                            ws.send_json({"type": "auth", "secret": secret})
                            snap = ws.recv_json()
                            if "Loopback Browser Editing" not in snap.get("text", ""):
                                raise RuntimeError(f"unexpected ws snapshot: {snap!r}")
                            tab.wait_text("1 clients")
                            tab.palette_run("Web: Show browser link", expect="Web: Show browser link")
                            tab.wait_text("Browser Editing Link")
                            tab.snap(out / "browser-editing-web.png")
                            tab.send_key("esc", delay=0.12)

                # 10. F-016 Git view: git:main status bar, Ctrl+D HEAD diff, and Git: Blame Current Line.
                if need("git-diff-view.png", "git-blame.png"):
                    git_demo = demo_base / "git-repo"
                    git_demo.mkdir()
                    (git_demo / "notes.md").write_text(
                        "# Git Worktree View\n\n"
                        "Committed baseline paragraph tracked on main.\n"
                        "Original throughput target: 120 ops/sec.\n",
                        encoding="utf-8",
                    )
                    (git_demo / "blame.md").write_text(
                        "# Line Provenance\n\n"
                        "Single-writer revision checks keep terminal and agent edits ordered.\n"
                        "Read-only Git blame queries never mutate repository state.\n",
                        encoding="utf-8",
                    )
                    run_git(git_demo, "init", "-q", "--template=", "-b", "main")
                    run_git(git_demo, "add", "notes.md", "blame.md")
                    run_git(git_demo, "commit", "-q", "-m", "docs: add throughput baseline and provenance guide")
                    if need("git-diff-view.png"):
                        (git_demo / "notes.md").write_text(
                            "# Git Worktree View\n\n"
                            "Committed baseline paragraph tracked on main.\n"
                            "Updated throughput target: 450 ops/sec with single-writer batching.\n",
                            encoding="utf-8",
                        )
                        with kh.open_tab([str(binary), "open", "notes.md"], cwd=git_demo, cols=104, rows=28) as tab:
                            tab.wait_text("git:main")
                            tab.send_key("ctrl+d", delay=0.25)
                            tab.wait_text("Updated throughput target")
                            tab.snap(out / "git-diff-view.png")
                    if need("git-blame.png"):
                        with kh.open_tab([str(binary), "open", "blame.md"], cwd=git_demo, cols=104, rows=28) as tab:
                            tab.wait_text("git:main")
                            tab.send_key("down", "down", delay=0.08)
                            tab.palette_run("Git: Blame Current Line", expect="Blame Current Line")
                            tab.wait_text("Git blame: line 3")
                            tab.wait_text("Author: Example Author")
                            tab.snap(out / "git-blame.png")

                # 11. F-015 Crash recovery modal (`R` Recover, `D` Discard, `V` View Diff).
                if need("crash-recovery-modal.png"):
                    rec_demo = demo_base / "recovery-demo"
                    rec_demo.mkdir()
                    rec_home = work / "recovery-home"
                    rec_home.mkdir(mode=0o700)
                    (rec_demo / "draft.md").write_text(
                        "# Architecture Draft\n\nBaseline saved paragraph.\n",
                        encoding="utf-8",
                    )
                    with kh.open_tab(
                        [str(binary), "open", "draft.md"],
                        cwd=rec_demo,
                        cols=100,
                        rows=26,
                        home=rec_home,
                    ) as crashed_tab:
                        crashed_tab.wait_text("Baseline saved paragraph.")
                        crashed_tab.send_key("down", "down", "end", delay=0.08)
                        crashed_tab.send_text(" Unsaved checkpointed sentence before crash.", delay=0.10)
                        rec_dir = rec_home / ".local" / "state" / "editxr" / "recovery"
                        if sys.platform == "darwin":
                            rec_dir = rec_home / "Library" / "Application Support" / "editxr" / "recovery"
                        deadline = time.monotonic() + 12.0
                        while time.monotonic() < deadline:
                            if rec_dir.is_dir() and list(rec_dir.glob("*.exr")):
                                break
                            time.sleep(0.15)
                        else:
                            raise RuntimeError(f"no .exr checkpoint written in {rec_dir}")
                        os.kill(crashed_tab.child_pid(), signal.SIGKILL)
                        time.sleep(0.2)

                    with kh.open_tab(
                        [str(binary), "open", "draft.md"],
                        cwd=rec_demo,
                        cols=100,
                        rows=26,
                        home=rec_home,
                    ) as rec_tab:
                        rec_tab.wait_text("Crash recovery found")
                        rec_tab.wait_text("Recover")
                        rec_tab.snap(out / "crash-recovery-modal.png")

                # 12. F-026 Proposal Review modal + F-030 Integration Doctor + F-047 Audit Trail.
                if need("proposal-review-modal.png", "audit-trail.png", "integration-doctor.png"):
                    prop_demo = demo_base / "proposals"
                    prop_demo.mkdir()
                    (prop_demo / "spec.md").write_text(
                        "# Multi-Agent Proposal Review\n\n"
                        "## Summary\n\n"
                        "Human and coding agents collaborate through one revision-checked writer.\n",
                        encoding="utf-8",
                    )
                    prop_rt = Path(tempfile.mkdtemp(prefix="ekpr-", dir="/tmp"))
                    os.chmod(prop_rt, 0o700)
                    try:
                        with kh.open_tab(
                            [str(binary), "open", "spec.md", "--trust", "--allow-agent-writes"],
                            cwd=prop_demo,
                            cols=104,
                            rows=28,
                            extra_env={"XDG_RUNTIME_DIR": str(prop_rt)},
                        ) as tab:
                            tab.wait_text("Multi-Agent Proposal Review")
                            sock_dir = prop_rt / "editxr"
                            deadline = time.monotonic() + 10.0
                            sock_path: Path | None = None
                            tokens: dict[str, str] = {}
                            while time.monotonic() < deadline:
                                socks = list(sock_dir.glob("*.sock")) if sock_dir.is_dir() else []
                                if socks and socks[0].with_suffix(".tokens").is_file():
                                    try:
                                        raw_tok = json.loads(
                                            socks[0].with_suffix(".tokens").read_text(encoding="utf-8")
                                        )
                                        cand = raw_tok.get("tokens", raw_tok) if isinstance(raw_tok, dict) else {}
                                        if isinstance(cand, dict) and isinstance(cand.get("proposer"), str):
                                            sock_path = socks[0]
                                            tokens = cand
                                            break
                                    except (OSError, json.JSONDecodeError):
                                        pass
                                time.sleep(0.08)
                            if sock_path is None:
                                raise RuntimeError("local IPC socket/tokens did not appear")
                            with LocalIpcClient(sock_path) as ipc:
                                auth = ipc.rpc(
                                    "session.authenticate",
                                    {"role": "proposer", "token": tokens["proposer"]},
                                )
                                if auth.get("result", {}).get("role") != "proposer":
                                    raise RuntimeError(f"proposer auth failed: {auth!r}")
                                outline = ipc.rpc("document.get_outline")["result"]
                                block = ipc.rpc(
                                    "document.get_block",
                                    {"block_id": outline["headings"][1]["block_id"]},
                                )["result"]
                                sub = ipc.rpc(
                                    "proposal.submit",
                                    {
                                        "workspace_id": outline["workspace_id"],
                                        "expected_revision": 0,
                                        "operations": [
                                            {
                                                "op": "insert_text",
                                                "at": {"anchor_id": block["anchor_id"], "affinity": "after"},
                                                "text": "Agent proposal: enforce NDJSON stdio framing on MCP adapters.\n",
                                            }
                                        ],
                                    },
                                )
                                if sub.get("result", {}).get("status") != "pending":
                                    raise RuntimeError(f"proposal.submit failed: {sub!r}")

                            tab.palette_run("Proposals: Review Pending", expect="Review Pending")
                            tab.wait_text("Agent proposal: enforce NDJSON")
                            tab.snap(out / "proposal-review-modal.png")

                            tab.send_key("a", delay=0.20)
                            tab.palette_run("Help: Audit Trail", expect="Help: Audit Trail")
                            tab.wait_text("[Transaction] proposal.submit")
                            tab.wait_text("[Approved]")
                            tab.snap(out / "audit-trail.png")

                            tab.send_key("esc", delay=0.15)
                            tab.send_key("f1", delay=0.20)
                            tab.wait_text("EditXR Integration Doctor")
                            tab.snap(out / "integration-doctor.png")
                    finally:
                        shutil.rmtree(prop_rt, ignore_errors=True)

                # 13. F-056 Line-number gutter + F-040 YAML front matter + F-006 selection highlight.
                if need("line-gutter-selection.png"):
                    with kh.open_tab([str(binary), "open", "frontmatter.md"], cwd=demo, cols=100, rows=28) as tab:
                        tab.wait_text("Line Gutter and Selection")
                        tab.send_key("ctrl+t", delay=0.15)
                        tab.send_key(*(["down"] * 8), delay=0.04)
                        tab.send_key(*(["shift+right"] * 24), delay=0.03)
                        tab.wait_text("1 ")
                        tab.snap(out / "line-gutter-selection.png")

                # 14. F-010 Context menu (`Shift+F10` on a checklist task item).
                if need("context-menu.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=38) as tab:
                        tab.wait_text("Build the workspace")
                        tab.send_key(*(["down"] * 6), delay=0.05)
                        tab.send_key("shift+f10", delay=0.20)
                        tab.wait_text("Mark Complete")
                        tab.wait_text("Convert to Bullet List")
                        tab.snap(out / "context-menu.png")

                # 15. Multi-tab strip + File: Switch Tab picker + Untitled tab (F-033).
                if need("tab-switcher.png"):
                    tabs_demo = demo_base / "tabs-demo"
                    tabs_demo.mkdir()
                    (tabs_demo / "notes.md").write_text("# Sprint Notes\n\nPrimary workspace tab.\n", encoding="utf-8")
                    (tabs_demo / "roadmap.md").write_text("# Q4 Roadmap\n\nDraft milestone checklist.\n", encoding="utf-8")
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=tabs_demo, cols=100, rows=26) as tab:
                        tab.wait_text("Sprint Notes")
                        tab.palette_run("File: Open Document", expect="File: Open Document")
                        tab.wait_text("Enter open")
                        tab.send_text("roadmap.md", delay=0.10)
                        tab.send_key("enter", delay=0.20)
                        tab.wait_text("Q4 Roadmap")
                        tab.send_key("end", delay=0.06)
                        tab.send_text(" *", delay=0.08)
                        tab.palette_run("File: New Tab", expect="File: New Tab")
                        tab.send_text("# Scratch Tab", delay=0.08)
                        tab.repaint()
                        tab.palette_run("File: Switch Tab", expect="File: Switch Tab")
                        tab.wait_text("roadmap.md")
                        tab.snap(out / "tab-switcher.png")

                # 16. Read-only stdio LSP Document Outline picker.
                if need("lsp-outline.png"):
                    lsp_demo = demo_base / "lsp-demo"
                    lsp_demo.mkdir()
                    lsp_srv = write_fake_lsp_server(lsp_demo)
                    (lsp_demo / "engine.rs").write_text(
                        "//! Single-writer engine module.\n\n"
                        "pub struct SingleWriterEngine {\n    revision: u64,\n}\n\n"
                        "pub fn open_workspace_document() {}\n\n"
                        "pub fn apply_verified_transaction() {}\n\n"
                        "pub fn project_markdown_viewport() {}\n",
                        encoding="utf-8",
                    )
                    lsp_home = work / "lsp-home"
                    lsp_cfg = lsp_home / ".config" / "editxr"
                    lsp_cfg.mkdir(parents=True)
                    if sys.platform == "darwin":
                        mac_cfg = lsp_home / "Library" / "Application Support" / "editxr"
                        mac_cfg.mkdir(parents=True)
                        (mac_cfg / "config.toml").write_text(
                            f'[lsp]\nlanguage_id = "rust"\ncommand = "{lsp_srv}"\n',
                            encoding="utf-8",
                        )
                    (lsp_cfg / "config.toml").write_text(
                        f'[lsp]\nlanguage_id = "rust"\ncommand = "{lsp_srv}"\n',
                        encoding="utf-8",
                    )
                    with kh.open_tab(
                        [str(binary), "open", "engine.rs"],
                        cwd=lsp_demo,
                        cols=100,
                        rows=26,
                        home=lsp_home,
                    ) as tab:
                        tab.wait_text("SingleWriterEngine")
                        time.sleep(0.6)
                        tab.palette_run("LSP: Document Outline", expect="LSP: Document Outline")
                        tab.wait_text("apply_verified_transaction")
                        tab.send_key("down", delay=0.10)
                        tab.snap(out / "lsp-outline.png")

                # 17. Modal editing subset (Visual selection) & Emacs-style subset (Alt+S literal search).
                if need("modal-editing.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=34) as tab:
                        tab.wait_text("Release notes")
                        tab.send_key("ctrl+r", delay=0.15)
                        tab.wait_text("# Release notes")
                        tab.repaint()
                        tab.palette_run("Edit: Toggle modal editing subset", expect="Toggle modal editing subset")
                        tab.send_key("j", "j", "v", "W", "W", "e", delay=0.08)
                        tab.snap(out / "modal-editing.png")

                if need("emacs-editing.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=34) as tab:
                        tab.wait_text("Release notes")
                        tab.send_key("ctrl+r", delay=0.15)
                        tab.wait_text("# Release notes")
                        tab.repaint()
                        tab.palette_run("Edit: Toggle Emacs-style subset", expect="Toggle Emacs-style subset")
                        tab.send_key("alt+s", delay=0.15)
                        tab.send_text("Checklist", delay=0.12)
                        tab.wait_text("Emacs literal search: Checklist")
                        tab.snap(out / "emacs-editing.png")

                # 18. Offline PDF / DOCX export destination prompt.
                if need("export-pdf-prompt.png"):
                    with kh.open_tab([str(binary), "open", "notes.md"], cwd=demo, cols=100, rows=38) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_run("Export current document to PDF", expect="Export current document to PDF")
                        tab.wait_text("Destination:")
                        tab.send_text("release-notes.pdf", delay=0.10)
                        tab.wait_text("release-notes.pdf")
                        tab.snap(out / "export-pdf-prompt.png")

                # 19. F-049 / F-058 NO_COLOR=1 accessible monochrome rendering.
                if need("theme-no-color.png"):
                    with kh.open_tab(
                        [str(binary), "open", "notes.md"],
                        cwd=demo,
                        cols=100,
                        rows=38,
                        extra_env={"NO_COLOR": "1"},
                    ) as tab:
                        tab.wait_text("Release notes")
                        tab.send_key("down", "down", "end", delay=0.08)
                        tab.send_text("!", delay=0.08)
                        tab.send_key("ctrl+q", delay=0.20)
                        tab.wait_text("UNSAVED CHANGES")
                        tab.snap(out / "theme-no-color.png")

            # 20. F-058 High-contrast theme on pure black/white Kitty canvas.
            if need("theme-high-contrast.png"):
                hc_home = work / "hc-home"
                for cfg_root in (
                    hc_home / ".config" / "editxr",
                    hc_home / "Library" / "Application Support" / "editxr",
                ):
                    cfg_root.mkdir(parents=True, exist_ok=True)
                    (cfg_root / "config.toml").write_text('theme = "high_contrast"\n', encoding="utf-8")
                with KittyHarness(
                    kitty,
                    kitten,
                    work,
                    frame_pause=frame_pause,
                    extra_overrides=("background=#000000", "foreground=#ffffff"),
                ) as hc_kh:
                    with hc_kh.open_tab(
                        [str(binary), "open", "notes.md"],
                        cwd=demo,
                        cols=100,
                        rows=38,
                        home=hc_home,
                    ) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_open("doc", expect="Help: Integration Doctor")
                        tab.snap(out / "theme-high-contrast.png")

            # 21. F-058 Light theme on matching warm-light Kitty canvas (#faf8f5 / #1f1e24).
            if need("theme-light.png"):
                light_home = work / "light-home"
                for cfg_root in (
                    light_home / ".config" / "editxr",
                    light_home / "Library" / "Application Support" / "editxr",
                ):
                    cfg_root.mkdir(parents=True, exist_ok=True)
                    (cfg_root / "config.toml").write_text('theme = "light"\n', encoding="utf-8")
                with KittyHarness(
                    kitty,
                    kitten,
                    work,
                    frame_pause=frame_pause,
                    extra_overrides=(
                        "background=#faf8f5",
                        "foreground=#1f1e24",
                        "cursor=#1f1e24",
                        "cursor_text_color=#faf8f5",
                    ),
                ) as light_kh:
                    with light_kh.open_tab(
                        [str(binary), "open", "notes.md"],
                        cwd=demo,
                        cols=100,
                        rows=38,
                        home=light_home,
                    ) as tab:
                        tab.wait_text("Release notes")
                        tab.palette_open("doc", expect="Help: Integration Doctor")
                        tab.snap(out / "theme-light.png")
    finally:
        shutil.rmtree(demo_base, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, default=ROOT / "target" / "release" / "editxr")
    parser.add_argument("--out", type=Path, default=HERE)
    parser.add_argument("--frame-pause", type=float, default=DEFAULT_FRAME_PAUSE)
    parser.add_argument("--require-llvmpipe", action="store_true")
    parser.add_argument("--skip-existing", action="store_true")
    parser.add_argument("--verify-only", action="store_true")
    parser.add_argument("--kitty")
    parser.add_argument("--kitten")
    args = parser.parse_args()
    if not math.isfinite(args.frame_pause) or args.frame_pause < 0:
        parser.error("--frame-pause must be a non-negative finite number")
    out_dir = args.out.resolve()
    doc_targets = (ROOT / "README.md", ROOT / "docs" / "SCREENSHOTS.md")
    if args.verify_only:
        problems = verify_docs_assets(out_dir, doc_targets)
        if problems:
            for problem in problems:
                print(f"capture_kitty.py: {problem}", file=sys.stderr)
            return 1
        print(f"capture_kitty.py: verified {out_dir} against README.md and docs/SCREENSHOTS.md", flush=True)
        return 0
    binary = args.binary.resolve()
    if not binary.is_file() or not os.access(binary, os.X_OK):
        print(f"capture_kitty.py: missing executable binary: {binary}", file=sys.stderr)
        return 2
    kitty = args.kitty or find_kitty()
    kitten = args.kitten or find_kitten(kitty)
    for label, exe in (("Kitty", kitty), ("kitten", kitten)):
        if not exe or not Path(exe).is_file() or not os.access(exe, os.X_OK):
            print(f"capture_kitty.py: {label} executable unavailable: {exe}", file=sys.stderr)
            return 2
    gui_ok, gui_reason = gui_session_active()
    if not gui_ok:
        print(f"capture_kitty.py: {gui_reason}", file=sys.stderr)
        return 2
    if args.require_llvmpipe:
        ll_ok, ll_info = check_glx_llvmpipe()
        if not ll_ok:
            print(f"capture_kitty.py: {ll_info}", file=sys.stderr)
            return 2
    assert kitty is not None and kitten is not None
    capture_all(binary, out_dir, kitty, kitten, args.frame_pause, skip_existing=args.skip_existing)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
