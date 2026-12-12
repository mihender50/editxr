#!/usr/bin/env python3
"""Example 05: Rich Markdown editing, front matter, tables, Find, Undo/Redo, and BOM/CRLF preservation.

Demonstrates:
  - F-003..F-009 / F-011 / F-034 / F-036..F-040: Rich rendered Markdown, tables,
    task lists, code fences, front matter editing, Find (Ctrl+F), Undo/Redo
  - F-043: Exact UTF-8 BOM and CRLF line-ending preservation across edits and save
  - F-056 / F-057: Line-number gutter toggle (Ctrl+T) and raw/rendered toggle (Ctrl+R)
"""

from __future__ import annotations

from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    PtyEditor,
    isolated_env,
    run_example_main,
    temp_workspace,
)

FIXTURE = Path(__file__).resolve().parent / "sample.md"


def run(binary: Path) -> str:
    source = FIXTURE.read_bytes()
    with temp_workspace("exr-05-") as root:
        doc = root / "work" / "sample.md"
        doc.write_bytes(source)
        env = isolated_env(root)

        # 1. Rich view, raw toggle (Ctrl+R), line numbers (Ctrl+T), front matter edit, Find, Undo/Redo.
        with PtyEditor([str(binary), "open", str(doc)], env=env) as editor:
            if not editor.wait_for("Release Checklist"):
                raise AssertionError(f"sample.md did not render:\n{editor.screen_text()}")
            # In rendered view, literal `# Release Checklist` markdown prefix is hidden.
            rendered_lines = editor.screen_lines()
            if any(line.strip().startswith("# Release Checklist") for line in rendered_lines):
                raise AssertionError(f"rendered view did not hide heading marker:\n{editor.screen_text()}")

            # Toggle Raw view (Ctrl+R): literal `# Release Checklist` and `---` appear.
            editor.send_key("ctrl+r")
            if not editor.wait_for("# Release Checklist"):
                raise AssertionError(f"raw view toggle did not reveal `# Release Checklist`:\n{editor.screen_text()}")

            # Toggle Line Numbers (Ctrl+T) on and back off.
            editor.send_key("ctrl+t")
            if not editor.wait_until(lambda: any("1" in ln and "---" in ln for ln in editor.screen_lines())):
                raise AssertionError(f"Ctrl+T did not show line-number gutter:\n{editor.screen_text()}")
            editor.send_key("ctrl+t")
            editor.send_key("ctrl+r")  # back to rendered view

            # Edit front matter via Command Palette -> jumps to line 2 (`title: Release Checklist`).
            editor.palette("Edit front matter", expect="Edit front matter")
            if not editor.wait_for("Ln 2, Col 1"):
                raise AssertionError(f"Edit front matter did not jump to Ln 2, Col 1:\n{editor.screen_text()}")
            editor.send_key("end")
            editor.send(b"!")
            editor.send_key("ctrl+s")
            expected_edited = source.replace(b"title: Release Checklist\n", b"title: Release Checklist!\n", 1)
            if not editor.wait_until(lambda: doc.read_bytes() == expected_edited):
                raise AssertionError(
                    f"front matter save mismatch:\ngot={doc.read_bytes()!r}\nwant={expected_edited!r}"
                )

            # Undo (Ctrl+Z) then Redo (Ctrl+Y) then Undo back to original.
            editor.send_key("ctrl+z")
            editor.send_key("ctrl+s")
            if not editor.wait_until(lambda: doc.read_bytes() == source):
                raise AssertionError("Undo + Save did not restore original front matter")
            editor.send_key("ctrl+y")
            editor.send_key("ctrl+s")
            if not editor.wait_until(lambda: doc.read_bytes() == expected_edited):
                raise AssertionError("Redo + Save did not reapply front matter edit")

            # Find (Ctrl+F) locates a table entry.
            editor.send_key("ctrl+f")
            editor.send(b"Export")
            if not editor.wait_for("Export"):
                raise AssertionError(f"Find did not highlight Export:\n{editor.screen_text()}")
            editor.send_key("esc")

            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

        # 2. UTF-8 BOM + CRLF preservation across edits and save.
        bom_doc = root / "work" / "crlf-bom.md"
        bom_initial = b"\xef\xbb\xbfalpha\r\nbeta\r\n"
        bom_doc.write_bytes(bom_initial)
        with PtyEditor([str(binary), "open", str(bom_doc)], env=env) as editor:
            if not editor.wait_for("alpha"):
                raise AssertionError("BOM+CRLF document did not open")
            editor.send(b"!")
            editor.send_key("ctrl+s")
            expected_bom = b"\xef\xbb\xbf!alpha\r\nbeta\r\n"
            if not editor.wait_until(lambda: bom_doc.read_bytes() == expected_bom):
                raise AssertionError(
                    f"BOM+CRLF not preserved:\ngot={bom_doc.read_bytes()!r}\nwant={expected_bom!r}"
                )
            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected exit 0 on BOM+CRLF file, got {rc}")

    return "rich/raw/line-number toggles, front matter edit, Undo/Redo, Find, and UTF-8 BOM+CRLF preservation"


if __name__ == "__main__":
    run_example_main("05-editing-tables-lists-frontmatter", run)
