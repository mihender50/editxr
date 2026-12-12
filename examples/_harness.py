"""Shared stdlib-only PTY and local-IPC harness for runnable editxr examples.

Every script under ``examples/`` uses only the Python standard library and this
module so the examples run identically from a development checkout or a public
release tree with zero third-party packages.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import socket
import stat
import struct
import sys
import tempfile
import termios
import time
import unicodedata
import zlib

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BINARY = REPO_ROOT / "target" / "release" / "editxr"

KEYS: dict[str, bytes] = {
    "up": b"\x1b[A",
    "down": b"\x1b[B",
    "right": b"\x1b[C",
    "left": b"\x1b[D",
    "home": b"\x1b[H",
    "end": b"\x1b[F",
    "enter": b"\r",
    "esc": b"\x1b",
    "backspace": b"\x7f",
    "tab": b"\t",
    "f1": b"\x1bOP",
    "shift+right": b"\x1b[1;2C",
    "shift+left": b"\x1b[1;2D",
    "alt+1": b"\x1b1",
    "alt+2": b"\x1b2",
    "alt+n": b"\x1bn",
    "alt+p": b"\x1bp",
}

_KEYBOARD_PUSH = b"\x1b[>1u"
_KEYBOARD_QUERY = b"\x1b[?u"
_DEVICE_QUERY = b"\x1b[c"
_ACK_FLAGS = b"\x1b[?1u"
_ACK_DEVICE = b"\x1b[?1;2c"

_ANSI_STRIP_RE = re.compile(
    rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    rb"|\x1b[_P^X][^\x1b]*\x1b\\"
    rb"|\x1b\[[0-9;:?<>=! ]*[A-Za-z@`~]"
    rb"|\x1b[()][0-9A-Za-z]"
    rb"|\x1b[=>c78DEHM]"
)

_SCREEN_TOKEN_RE = re.compile(
    rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    rb"|\x1b[_P^X][^\x1b]*\x1b\\"
    rb"|\x1b\[([0-9;:?<>=! ]*)([A-Za-z@`~])"
    rb"|\x1b[()][0-9A-Za-z]"
    rb"|\x1b[=>c78DEHM]"
    rb"|(\r|\n|\x08|\t)"
    rb"|([\x20-\x7e]|[\xc2-\xf4][\x80-\xbf]+)"
)

_PARTIAL_TAIL_RE = re.compile(
    rb"\x1b(?:\[[0-9;:?<>=! ]*|\][^\x07\x1b]*|[_P^X][^\x1b]*|[()O]?)$"
)

COLOUR_SGR_RE = re.compile(rb"\x1b\[[0-9;]*(?:^|;|\[)(38|48|3[0-7]|4[0-7]|9[0-7]|10[0-7])(?:;|m)")


def key(name: str) -> bytes:
    """Return terminal byte sequence for a named key or ``ctrl+<letter>``."""
    lower = name.lower()
    if lower in KEYS:
        return KEYS[lower]
    if lower.startswith("ctrl+") and len(lower) == 6 and "a" <= lower[5] <= "z":
        return bytes([ord(lower[5]) & 0x1F])
    if len(name) == 1:
        return name.encode("utf-8")
    raise ValueError(f"unsupported key name: {name!r}")


def strip_ansi(data: bytes) -> str:
    """Strip terminal escape sequences and decode UTF-8."""
    return _ANSI_STRIP_RE.sub(b"", data).decode("utf-8", errors="replace")


def has_colour_sgr(raw: bytes) -> bool:
    """Return True if any ANSI foreground/background colour SGR appears in ``raw``."""
    for match in re.finditer(rb"\x1b\[([0-9;]*)m", raw):
        params = [p for p in match.group(1).split(b";") if p]
        idx = 0
        while idx < len(params):
            code = int(params[idx])
            if code in (38, 48) or 30 <= code <= 37 or 40 <= code <= 47 or 90 <= code <= 97 or 100 <= code <= 107:
                return True
            idx += 1
    return False


_SYNC_BEGIN = b"\x1b[?2026h"
_SYNC_END = b"\x1b[?2026l"


def _complete_prefix(raw: bytes) -> bytes:
    begin = raw.rfind(_SYNC_BEGIN)
    if begin >= 0 and raw.rfind(_SYNC_END) < begin:
        raw = raw[:begin]
    tail = _PARTIAL_TAIL_RE.search(raw)
    if tail:
        raw = raw[: tail.start()]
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


class MiniScreen:
    """Compact terminal cell grid for verifying rendered editxr frames."""

    def __init__(self, rows: int, cols: int) -> None:
        self.rows = rows
        self.cols = cols
        self.grid: list[list[str]] = [[" "] * cols for _ in range(rows)]
        self.row = 0
        self.col = 0

    def _clear_all(self) -> None:
        self.grid = [[" "] * self.cols for _ in range(self.rows)]

    def _clamp(self) -> None:
        self.row = max(0, min(self.rows - 1, self.row))
        self.col = max(0, min(self.cols - 1, self.col))

    def feed(self, raw: bytes) -> "MiniScreen":
        data = _complete_prefix(raw)
        for m in _SCREEN_TOKEN_RE.finditer(data):
            params_b, final_b, ctrl_b, glyph_b = m.group(1), m.group(2), m.group(3), m.group(4)
            if glyph_b is not None:
                text = glyph_b.decode("utf-8", errors="replace")
                for ch in text:
                    width = 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
                    if self.col < self.cols:
                        self.grid[self.row][self.col] = ch
                        if width == 2 and self.col + 1 < self.cols:
                            self.grid[self.row][self.col + 1] = ""
                        self.col += width
                continue
            if ctrl_b is not None:
                if ctrl_b == b"\r":
                    self.col = 0
                elif ctrl_b == b"\n":
                    if self.row + 1 < self.rows:
                        self.row += 1
                    else:
                        self.grid.pop(0)
                        self.grid.append([" "] * self.cols)
                elif ctrl_b == b"\x08":
                    self.col = max(0, self.col - 1)
                elif ctrl_b == b"\t":
                    self.col = min(self.cols - 1, ((self.col // 8) + 1) * 8)
                continue
            if final_b is None:
                continue
            params_s = params_b.decode("ascii", errors="ignore")
            final = final_b.decode("ascii", errors="ignore")
            if params_s.startswith("?"):
                if final in ("h", "l") and ("1049" in params_s or "47" in params_s):
                    self._clear_all()
                    self.row = 0
                    self.col = 0
                continue
            nums = [int(p) if p.isdigit() else 0 for p in params_s.split(";")] if params_s else []
            if final in ("H", "f"):
                self.row = (nums[0] if len(nums) >= 1 and nums[0] else 1) - 1
                self.col = (nums[1] if len(nums) >= 2 and nums[1] else 1) - 1
                self._clamp()
            elif final == "J":
                mode = nums[0] if nums else 0
                if mode in (2, 3):
                    self._clear_all()
                elif mode == 0:
                    for c in range(self.col, self.cols):
                        self.grid[self.row][c] = " "
                    for r in range(self.row + 1, self.rows):
                        self.grid[r] = [" "] * self.cols
            elif final == "K":
                mode = nums[0] if nums else 0
                if mode == 0:
                    for c in range(self.col, self.cols):
                        self.grid[self.row][c] = " "
                elif mode == 1:
                    for c in range(0, min(self.col + 1, self.cols)):
                        self.grid[self.row][c] = " "
                elif mode == 2:
                    self.grid[self.row] = [" "] * self.cols
            elif final == "A":
                self.row -= nums[0] if nums and nums[0] else 1
                self._clamp()
            elif final == "B":
                self.row += nums[0] if nums and nums[0] else 1
                self._clamp()
            elif final == "C":
                self.col += nums[0] if nums and nums[0] else 1
                self._clamp()
            elif final == "D":
                self.col -= nums[0] if nums and nums[0] else 1
                self._clamp()
            elif final == "G":
                self.col = (nums[0] if nums and nums[0] else 1) - 1
                self._clamp()
            elif final == "d":
                self.row = (nums[0] if nums and nums[0] else 1) - 1
                self._clamp()
        return self

    def lines(self) -> list[str]:
        return ["".join(row).rstrip() for row in self.grid]

    def text(self) -> str:
        return "\n".join(self.lines())


def isolated_env(root: Path, overrides: dict[str, str | None] | None = None) -> dict[str, str]:
    """Build an isolated environment under ``root`` that works identically on Linux and macOS."""
    home = root / "home"
    runtime = root / "rt"
    state_dir = home / "Library/Application Support"
    for path in (
        home,
        home / "config",
        state_dir,
        home / "data",
        home / "cache",
        home / "tmp",
        runtime,
    ):
        path.mkdir(parents=True, exist_ok=True)
        os.chmod(path, 0o700)

    env = dict(os.environ)
    for name in list(env):
        if name.startswith(("EDITXR_", "GIT_")):
            env.pop(name, None)
    for name in (
        "NO_COLOR",
        "CLICOLOR_FORCE",
        "FORCE_COLOR",
        "COLORTERM",
        "KITTY_WINDOW_ID",
        "TMUX",
        "STY",
    ):
        env.pop(name, None)

    env.update(
        {
            "TERM": "xterm-256color",
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / "config"),
            "XDG_STATE_HOME": str(state_dir),
            "XDG_DATA_HOME": str(home / "data"),
            "XDG_CACHE_HOME": str(home / "cache"),
            "XDG_RUNTIME_DIR": str(runtime),
            "TMPDIR": str(home / "tmp"),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
    )
    for name, value in (overrides or {}).items():
        if value is None:
            env.pop(name, None)
        else:
            env[name] = value
    return env


@contextmanager
def temp_workspace(prefix: str = "exr-"):
    """Create a short-path temporary workspace safe for Unix socket ``sun_path`` limits."""
    base = Path("/tmp").resolve() if Path("/tmp").is_dir() else Path(tempfile.gettempdir()).resolve()
    with tempfile.TemporaryDirectory(prefix=prefix, dir=str(base)) as tmp:
        root = Path(tmp).resolve()
        (root / "work").mkdir(parents=True, exist_ok=True)
        yield root


class PtyEditor:
    """Drive ``editxr`` on a real POSIX PTY with deterministic teardown."""

    def __init__(
        self,
        argv: list[str],
        *,
        env: dict[str, str],
        rows: int = 36,
        cols: int = 120,
        cwd: Path | None = None,
    ) -> None:
        self.argv = argv
        self.env = env
        self.rows = rows
        self.cols = cols
        self.cwd = cwd
        self.raw = bytearray()
        self.status: int | None = None
        self._closed = False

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
            for sig in (signal.SIGINT, signal.SIGQUIT):
                signal.signal(sig, signal.SIG_DFL)
            try:
                if cwd is not None:
                    os.chdir(str(cwd))
                os.execve(argv[0], argv, env)
            finally:
                os._exit(127)
        os.close(slave)
        self.pid = pid
        self.master = master

    def __enter__(self) -> "PtyEditor":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def _reply_terminal_probes(self, chunk: bytes) -> None:
        if self.reap() is not None:
            return
        try:
            if _KEYBOARD_PUSH in chunk or _KEYBOARD_QUERY in chunk:
                os.write(self.master, _ACK_FLAGS)
            if _DEVICE_QUERY in chunk:
                os.write(self.master, _ACK_DEVICE)
        except OSError:
            pass

    def reap(self) -> int | None:
        if self.status is None:
            try:
                done, status = os.waitpid(self.pid, os.WNOHANG)
            except ChildProcessError:
                return self.status
            if done:
                self.status = os.waitstatus_to_exitcode(status)
        return self.status

    def drain(self, seconds: float = 0.05) -> None:
        until = time.monotonic() + max(0.0, seconds)
        while True:
            remaining = until - time.monotonic()
            timeout = min(0.05, max(0.0, remaining))
            try:
                ready, _, _ = select.select([self.master], [], [], timeout)
            except (OSError, ValueError):
                break
            if ready:
                try:
                    chunk = os.read(self.master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                self.raw.extend(chunk)
                self._reply_terminal_probes(chunk)
            if time.monotonic() >= until:
                break

    def screen(self) -> MiniScreen:
        return MiniScreen(self.rows, self.cols).feed(bytes(self.raw))

    def screen_lines(self) -> list[str]:
        return self.screen().lines()

    def screen_text(self) -> str:
        return self.screen().text()

    def send(self, payload: bytes, settle: float = 0.08) -> None:
        os.write(self.master, payload)
        if settle > 0:
            self.drain(settle)

    def send_key(self, name: str, settle: float = 0.08) -> None:
        self.send(key(name), settle=settle)

    def wait_until(self, predicate, timeout: float = 10.0) -> bool:
        deadline = time.monotonic() + timeout
        while True:
            if predicate():
                return True
            if time.monotonic() >= deadline:
                return False
            self.drain(min(0.06, max(0.0, deadline - time.monotonic())))
            if self.reap() is not None:
                self.drain(0.02)
                return bool(predicate())

    def wait_for(self, needle: str, timeout: float = 10.0) -> bool:
        return self.wait_until(lambda: needle in self.screen_text(), timeout=timeout)

    def wait_gone(self, needle: str, timeout: float = 10.0) -> bool:
        return self.wait_until(lambda: needle not in self.screen_text(), timeout=timeout)

    def wait_raw(self, needle: bytes, timeout: float = 10.0) -> bool:
        return self.wait_until(lambda: needle in self.raw, timeout=timeout)

    def palette(self, query: str, expect: str | None = None, timeout: float = 10.0) -> None:
        """Open Command Palette, filter for ``query``, wait for the item, and press Enter."""
        self.send_key("ctrl+p", settle=0.05)
        if not self.wait_until(
            lambda: "> _" in self.screen_text() or "Command Palette" in self.screen_text(),
            timeout=timeout,
        ):
            raise AssertionError(f"Command Palette did not open:\n{self.screen_text()}")
        self.send(query.encode("utf-8"), settle=0.05)
        target = expect or query
        if not self.wait_for(target, timeout=timeout):
            raise AssertionError(f"Palette item {target!r} not visible for query {query!r}:\n{self.screen_text()}")
        self.send_key("enter", settle=0.08)

    def wait_exit(self, timeout: float = 10.0) -> int | None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            code = self.reap()
            if code is not None:
                return code
            self.drain(0.05)
        return self.reap()

    def quit_clean(self, timeout: float = 10.0) -> int:
        self.send_key("ctrl+q", settle=0.05)
        code = self.wait_exit(timeout=timeout)
        if code is None:
            raise AssertionError(f"editor did not exit after Ctrl+Q:\n{self.screen_text()}")
        return code

    def crash_kill(self) -> None:
        """Simulate an abrupt process crash via SIGKILL without clean shutdown."""
        try:
            os.killpg(self.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.wait_exit(timeout=5.0)

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if self.reap() is None:
            try:
                os.killpg(self.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            if self.wait_exit(timeout=1.5) is None:
                try:
                    os.killpg(self.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.wait_exit(timeout=2.0)
        try:
            os.close(self.master)
        except OSError:
            pass


def socket_path_for(editor: PtyEditor) -> Path:
    return Path(editor.env["XDG_RUNTIME_DIR"]) / "editxr" / f"{editor.pid}.sock"


def wait_for_socket(editor: PtyEditor, path: Path, timeout: float = 10.0) -> Path:
    if not editor.wait_until(path.exists, timeout=timeout):
        raise AssertionError(f"IPC socket did not appear at {path}")
    return path


def wait_for_tokens(editor: PtyEditor, sock_path: Path, timeout: float = 10.0) -> dict[str, str]:
    """Wait until the private 0600 session token file is ready. Never log raw tokens."""
    token_path = sock_path.with_suffix(".tokens")
    deadline = time.monotonic() + timeout
    while True:
        try:
            data = json.loads(token_path.read_text(encoding="utf-8"))
            if isinstance(data, dict) and all(
                isinstance(data.get(role), str) and len(data[role]) == 64
                for role in ("editor", "reviewer", "proposer")
            ):
                mode = stat.S_IMODE(token_path.stat().st_mode)
                if mode != 0o600:
                    raise AssertionError(f"expected 0600 token file permissions, got {oct(mode)}")
                return data
        except (FileNotFoundError, json.JSONDecodeError, UnicodeDecodeError):
            pass
        if time.monotonic() >= deadline:
            raise AssertionError("session credentials did not become ready")
        editor.drain(0.05)


def _recv_exact(conn: socket.socket, size: int) -> bytes:
    buf = bytearray()
    while len(buf) < size:
        chunk = conn.recv(size - len(buf))
        if not chunk:
            raise AssertionError(f"IPC socket closed after {len(buf)} of {size} bytes")
        buf.extend(chunk)
    return bytes(buf)


class IpcConnection:
    """Persistent 4-byte big-endian length-prefixed JSON-RPC client over Unix socket."""

    def __init__(self, editor: PtyEditor, sock_path: Path, timeout: float = 5.0) -> None:
        self.editor = editor
        self.sock_path = sock_path
        self.conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.conn.settimeout(timeout)
        self.conn.connect(str(sock_path))
        self._next_id = 0

    def __enter__(self) -> "IpcConnection":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def close(self) -> None:
        try:
            self.conn.close()
        except OSError:
            pass

    def rpc(self, method: str, params: dict | None = None) -> dict:
        self._next_id += 1
        req: dict[str, object] = {"jsonrpc": "2.0", "id": self._next_id, "method": method}
        if params is not None:
            req["params"] = params
        payload = json.dumps(req).encode("utf-8")

        def _exchange() -> dict:
            self.conn.sendall(len(payload).to_bytes(4, "big") + payload)
            length = int.from_bytes(_recv_exact(self.conn, 4), "big")
            if length > 4 * 1024 * 1024:
                raise AssertionError(f"IPC reply too large: {length} bytes")
            return json.loads(_recv_exact(self.conn, length).decode("utf-8"))

        with ThreadPoolExecutor(max_workers=1) as pool:
            fut = pool.submit(_exchange)
            while not fut.done():
                self.editor.drain(0.02)
            return fut.result()

    def authenticate(self, role: str = "editor", tokens: dict[str, str] | None = None) -> dict:
        creds = tokens if tokens is not None else wait_for_tokens(self.editor, self.sock_path)
        return self.rpc("session.authenticate", {"role": role, "token": creds[role]})

    def tool_call(self, name: str, arguments: dict | None = None) -> dict:
        return self.rpc("tools/call", {"name": name, "arguments": arguments or {}})


def make_png_1x1() -> bytes:
    """Return a minimal valid 1x1 RGB PNG image using stdlib zlib."""
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0)
    idat = zlib.compress(b"\x00\x20\x80\xff")
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def resolve_binary(cli_binary: str | None) -> Path:
    """Resolve and verify the editxr executable path (raises SystemExit(2) when unavailable)."""
    candidate = Path(cli_binary or os.environ.get("EDITXR_BINARY") or DEFAULT_BINARY).resolve()
    if not candidate.is_file() or not os.access(candidate, os.X_OK):
        print(
            f"error: editxr binary not found or not executable: {candidate}\n"
            "Build it first with `cargo build --release` or pass --binary /path/to/editxr.",
            file=sys.stderr,
        )
        raise SystemExit(2)
    return candidate


def run_example_main(title: str, fn) -> None:
    """Standard CLI wrapper for each standalone ``examples/<name>/run.py``."""
    parser = argparse.ArgumentParser(description=title)
    parser.add_argument(
        "--binary",
        default=None,
        help="Path to the editxr release binary (default: ./target/release/editxr or $EDITXR_BINARY)",
    )
    args = parser.parse_args()
    binary = resolve_binary(args.binary)
    summary = fn(binary)
    print(f"PASS {title}: {summary}")
