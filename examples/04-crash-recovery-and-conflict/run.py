#!/usr/bin/env python3
"""Example 04: External reload, dirty-buffer conflict protection, and crash recovery.

Demonstrates:
  - F-013: Clean buffer auto-reloads external disk changes; dirty buffer refuses
           silent overwrite and offers explicit Conflict resolution
  - F-014: Atomic save integrity on disk
  - F-015: Periodic private 0600 ``.exr`` crash-recovery checkpoint, ``Recover``
           prompt after SIGKILL, diff inspection (``v``), recovery (``r``), save,
           and automatic cleanup of the obsolete checkpoint
"""

from __future__ import annotations

import os
from pathlib import Path
import stat
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    PtyEditor,
    isolated_env,
    run_example_main,
    temp_workspace,
)

FIXTURE = Path(__file__).resolve().parent / "document.md"


def run(binary: Path) -> str:
    with temp_workspace("exr-04-") as root:
        doc = root / "work" / "document.md"
        doc.write_bytes(FIXTURE.read_bytes())
        env = isolated_env(root)
        recovery_dir = Path(env["XDG_STATE_HOME"]) / "editxr" / "recovery"

        # 1. Clean reload + dirty conflict protection.
        with PtyEditor([str(binary), "open", str(doc)], env=env) as editor:
            if not editor.wait_for("Baseline paragraph on disk."):
                raise AssertionError(f"document did not open:\n{editor.screen_text()}")

            # External write while buffer is clean -> auto-reloads cleanly.
            reloaded_bytes = b"# Recovery and External Sync Demo\n\nUpdated cleanly on disk.\n"
            doc.write_bytes(reloaded_bytes)
            if not editor.wait_for("Updated cleanly on disk."):
                raise AssertionError(f"clean buffer did not auto-reload external change:\n{editor.screen_text()}")

            # Make buffer dirty, then externally modify disk -> save triggers conflict modal.
            editor.send(b"LOCAL-")
            if not editor.wait_for("LOCAL-"):
                raise AssertionError(f"local edit did not appear:\n{editor.screen_text()}")

            external_bytes = b"# Recovery and External Sync Demo\n\nExternal writer won on disk.\n"
            doc.write_bytes(external_bytes)
            editor.send_key("ctrl+s")
            if not editor.wait_for("R Reload"):
                raise AssertionError(f"dirty conflict modal did not appear:\n{editor.screen_text()}")
            if doc.read_bytes() != external_bytes:
                raise AssertionError("dirty save silently clobbered external disk bytes!")

            # Resolve conflict explicitly by reloading from disk (retry once if a late watcher event invalidated the read).
            def _reload_done() -> bool:
                screen = editor.screen_text()
                if "External writer won on disk." in screen and "R Reload" not in screen:
                    return True
                if "R Reload" in screen:
                    editor.send_key("r", settle=0.15)
                return "External writer won on disk." in editor.screen_text() and "R Reload" not in editor.screen_text()

            if not editor.wait_until(_reload_done, timeout=10.0):
                raise AssertionError(f"conflict reload did not load external bytes:\n{editor.screen_text()}")
            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0 after conflict reload, got {rc}")

        # 2. Crash recovery: dirty edit -> .exr checkpoint -> SIGKILL -> reopen -> v -> r -> save.
        base_bytes = b"base\n"
        doc.write_bytes(base_bytes)
        with PtyEditor([str(binary), "open", str(doc)], env=env) as crashed:
            if not crashed.wait_for("base"):
                raise AssertionError("document did not open for crash scenario")
            crashed.send(b"unsaved-")
            if not crashed.wait_for("unsaved-base"):
                raise AssertionError(f"unsaved edit not visible:\n{crashed.screen_text()}")
            if not crashed.wait_until(
                lambda: recovery_dir.is_dir() and len(list(recovery_dir.glob("*.exr"))) == 1,
                timeout=10.0,
            ):
                raise AssertionError(f"recovery checkpoint not written under {recovery_dir}")
            crashed.crash_kill()

        records = list(recovery_dir.glob("*.exr"))
        if len(records) != 1:
            raise AssertionError(f"expected 1 recovery record, found {records!r}")
        record = records[0]
        if stat.S_IMODE(recovery_dir.stat().st_mode) != 0o700:
            raise AssertionError(f"recovery dir mode not 0700: {oct(stat.S_IMODE(recovery_dir.stat().st_mode))}")
        if stat.S_IMODE(record.stat().st_mode) != 0o600:
            raise AssertionError(f"recovery file mode not 0600: {oct(stat.S_IMODE(record.stat().st_mode))}")
        if doc.read_bytes() != base_bytes:
            raise AssertionError("crash altered base file on disk unexpectedly")

        with PtyEditor([str(binary), "open", str(doc)], env=env) as reopened:
            if not reopened.wait_for("Recover"):
                raise AssertionError(f"reopen after crash did not offer Recover:\n{reopened.screen_text()}")
            reopened.send_key("v")
            if not (reopened.wait_for("- base") and reopened.wait_for("+ unsaved-base")):
                raise AssertionError(f"recovery diff view missing expected lines:\n{reopened.screen_text()}")
            reopened.send_key("r")
            if not reopened.wait_for("unsaved-base"):
                raise AssertionError(f"Recover did not restore buffer text:\n{reopened.screen_text()}")
            reopened.send_key("ctrl+s")
            if not reopened.wait_until(lambda: doc.read_bytes() == b"unsaved-base\n"):
                raise AssertionError(f"saved bytes after Recover mismatch: {doc.read_bytes()!r}")
            if not reopened.wait_until(lambda: not record.exists()):
                raise AssertionError("verified save left obsolete recovery checkpoint behind")
            rc = reopened.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected exit 0 after recovery save, got {rc}")

    return "clean auto-reload, dirty conflict protection, 0600 .exr crash recovery + diff + save cleanup"


if __name__ == "__main__":
    run_example_main("04-crash-recovery-and-conflict", run)
