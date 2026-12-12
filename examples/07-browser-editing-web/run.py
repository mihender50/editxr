#!/usr/bin/env python3
"""Example 07: Opt-in loopback browser editing (``--web``).

Demonstrates (F-060):
  - ``editxr open <file> --web`` binds loopback ``127.0.0.1`` only and prints a
    single fragment-token URL ``http://127.0.0.1:<port>/#t=<token>`` (never a query param)
  - ``GET /`` returns 200 with self-contained offline HTML and a strict
    ``Content-Security-Policy`` header (zero external CDN requests)
  - ``POST /exchange`` exchanges the one-time token for a session secret and
    ``GET /ws`` upgrades to a WebSocket that authenticates and receives the live
    document snapshot
  - ``Web: End browser session`` closes the WebSocket with close code ``4002``
  - ``Help: Audit Trail`` records ``web:session_started`` and ``web:session_ended``
    with zero token or secret leakage
"""

from __future__ import annotations

import base64
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import socket
import struct
import sys
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    PtyEditor,
    isolated_env,
    run_example_main,
    strip_ansi,
    temp_workspace,
)

FIXTURE = Path(__file__).resolve().parent / "document.md"
LINK_RE = re.compile(r"http://127\.0\.0\.1:(\d+)/#t=([A-Za-z0-9_-]{16,})")


class LoopbackWs:
    """Minimal stdlib RFC 6455 client for local loopback WebSocket frames."""

    def __init__(self, port: int, timeout: float = 5.0) -> None:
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
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.sock.sendall(req)
        self._buf = bytearray()
        while b"\r\n\r\n" not in self._buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise AssertionError("WebSocket closed during HTTP upgrade")
            self._buf.extend(chunk)
        head, rest = bytes(self._buf).split(b"\r\n\r\n", 1)
        self._buf = bytearray(rest)
        status_line = head.split(b"\r\n", 1)[0].decode("ascii", errors="replace")
        if " 101 " not in status_line:
            self.sock.close()
            raise AssertionError(f"expected HTTP 101 WebSocket upgrade, got {status_line!r}")

    def __enter__(self) -> "LoopbackWs":
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def _read_exact(self, n: int) -> bytes:
        while len(self._buf) < n:
            chunk = self.sock.recv(max(4096, n - len(self._buf)))
            if not chunk:
                raise AssertionError(f"WebSocket closed early ({len(self._buf)}/{n} bytes)")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_json(self, obj: dict) -> None:
        payload = json.dumps(obj).encode("utf-8")
        mask = os.urandom(4)
        header = bytearray([0x81])
        length = len(payload)
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack(">H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack(">Q", length))
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + mask + masked)

    def recv_frame(self) -> tuple[int, bytes]:
        b0, b1 = self._read_exact(2)
        opcode = b0 & 0x0F
        length = b1 & 0x7F
        if length == 126:
            length = struct.unpack(">H", self._read_exact(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self._read_exact(8))[0]
        payload = self._read_exact(length)
        return opcode, payload


def _call_draining(editor: PtyEditor, fn):
    with ThreadPoolExecutor(max_workers=1) as pool:
        fut = pool.submit(fn)
        while not fut.done():
            editor.drain(0.02)
        return fut.result()


def run(binary: Path) -> str:
    expected_text = FIXTURE.read_text(encoding="utf-8")
    with temp_workspace("exr-07-") as root:
        doc = root / "work" / "document.md"
        doc.write_text(expected_text, encoding="utf-8")
        env = isolated_env(root)

        with PtyEditor([str(binary), "open", str(doc), "--web"], env=env) as editor:
            matched: re.Match[str] | None = None

            def _find_link() -> bool:
                nonlocal matched
                matched = LINK_RE.search(strip_ansi(bytes(editor.raw)))
                return matched is not None

            if not editor.wait_until(_find_link, timeout=10.0):
                raise AssertionError(f"did not observe loopback --web URL:\n{strip_ansi(bytes(editor.raw))!r}")
            assert matched is not None
            port = int(matched.group(1))
            token = matched.group(2)

            if not editor.wait_for("web: on"):
                raise AssertionError(f"status bar missing 'web: on':\n{editor.screen_text()}")

            # 1. Fetch embedded local web editor page over loopback.
            def _fetch_root():
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=5.0) as resp:
                    headers = {k.lower(): v for k, v in resp.headers.items()}
                    return resp.status, headers, resp.read().decode("utf-8", errors="replace")

            status, headers, body = _call_draining(editor, _fetch_root)
            if status != 200 or not headers.get("content-security-policy"):
                raise AssertionError(f"unexpected root HTTP response: status={status} headers={headers!r}")
            if "<html" not in body.lower() or "https://cdn." in body.lower() or "unpkg.com" in body.lower():
                raise AssertionError("web root response was not self-contained offline HTML")

            # 2. Exchange one-time bootstrap token for a browser session secret.
            def _exchange():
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
                    return resp.status, json.loads(resp.read().decode("utf-8"))

            ex_status, ex_body = _call_draining(editor, _exchange)
            secret = ex_body.get("secret", "")
            if ex_status != 200 or not isinstance(secret, str) or len(secret) < 16:
                raise AssertionError(f"token exchange failed: status={ex_status}")

            # 3. Authenticate over WebSocket, receive document snapshot, then end session from TUI.
            with LoopbackWs(port) as ws:
                def _auth_and_snapshot():
                    ws.send_json({"type": "auth", "secret": secret})
                    opcode, payload = ws.recv_frame()
                    if opcode != 1:
                        raise AssertionError(f"expected text snapshot frame (opcode 1), got {opcode}")
                    return json.loads(payload.decode("utf-8"))

                snap = _call_draining(editor, _auth_and_snapshot)
                if snap.get("text") != expected_text:
                    raise AssertionError(f"WebSocket snapshot mismatch: {snap!r}")

                editor.palette("Web: End browser session", expect="End browser session")
                if not editor.wait_for("Browser session ended"):
                    raise AssertionError(f"missing 'Browser session ended' notice:\n{editor.screen_text()}")

                def _read_close_code():
                    opcode, payload = ws.recv_frame()
                    if opcode != 8 or len(payload) < 2:
                        raise AssertionError(f"expected WebSocket close frame (opcode 8), got opcode={opcode}")
                    return struct.unpack(">H", payload[:2])[0]

                close_code = _call_draining(editor, _read_close_code)
                if close_code != 4002:
                    raise AssertionError(f"expected close code 4002 on session end, got {close_code}")

            # 4. Verify Audit Trail logged session start/end without leaking token or secret.
            editor.palette("Help: Audit Trail", expect="Audit Trail")
            if not (editor.wait_for("web:session_started") and editor.wait_for("web:session_ended")):
                raise AssertionError(f"Audit Trail missing web session entries:\n{editor.screen_text()}")
            audit_screen = editor.screen_text()
            for sensitive in (token, secret):
                if sensitive in audit_screen:
                    raise AssertionError("web credential leaked into Help: Audit Trail!")
            editor.send_key("esc")

            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

    return f"loopback 127.0.0.1:{port} offline HTML+CSP, /exchange + /ws snapshot, close 4002, secret-free Audit Trail"


if __name__ == "__main__":
    run_example_main("07-browser-editing-web", run)
