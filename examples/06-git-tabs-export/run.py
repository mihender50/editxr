#!/usr/bin/env python3
"""Example 06: Read-only Git status/diff/blame, multi-tab management, and offline PDF/DOCX export.

Demonstrates:
  - F-016: Git status in the bar, HEAD diff overlay (``Ctrl+D``), and
           ``Git: Blame Current Line``
  - F-028 / F-029: Multi-tab open (``File: Open Document``), tab jump (``Alt+1``),
                   and ``File: Close Tabs to Right``
  - F-033: Offline export to PDF (``%PDF-1.4``) and DOCX (valid OOXML ZIP)
"""

from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    PtyEditor,
    isolated_env,
    run_example_main,
    temp_workspace,
)

FIXTURE_DIR = Path(__file__).resolve().parent


def run_git(repo: Path, env: dict[str, str], *args: str) -> None:
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=Example Author",
            "-c",
            "user.email=author@example.com",
            "-C",
            str(repo),
            *args,
        ],
        env=env,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=15,
    )


def run(binary: Path) -> str:
    with temp_workspace("exr-06-") as root:
        repo = root / "work" / "repo"
        repo.mkdir(parents=True)
        env = isolated_env(root)

        notes = repo / "notes.md"
        second = repo / "second.md"
        notes.write_bytes((FIXTURE_DIR / "notes.md").read_bytes())
        second.write_bytes((FIXTURE_DIR / "second.md").read_bytes())

        run_git(repo, env, "init", "-q", "--template=", "-b", "main")
        run_git(repo, env, "add", "notes.md", "second.md")
        run_git(repo, env, "commit", "-q", "-m", "initial example commit")

        # Modify notes.md so working tree differs from HEAD.
        notes.write_text(
            "# Project Notes\n\nFirst committed line for git blame.\nModified line visible in HEAD diff.\n",
            encoding="utf-8",
        )

        pdf_out = root / "work" / "notes.pdf"
        docx_out = root / "work" / "notes.docx"

        with PtyEditor([str(binary), "open", str(notes)], env=env, cwd=repo) as editor:
            if not editor.wait_for("First committed line for git blame."):
                raise AssertionError(f"notes.md did not render:\n{editor.screen_text()}")

            # 1. Open HEAD diff overlay with Ctrl+D on modified notes.md and verify diff content.
            editor.send_key("ctrl+d")
            if not editor.wait_for("Modified line visible in HEAD diff."):
                raise AssertionError(f"Ctrl+D HEAD diff overlay missing modified line:\n{editor.screen_text()}")
            editor.send_key("esc")

            # 2. Open clean committed second.md in a second tab and run Git: Blame Current Line.
            editor.palette("File: Open Document", expect="Open Document")
            editor.send(str(second).encode("utf-8"))
            editor.send_key("enter")
            if not editor.wait_for("Companion Tab"):
                raise AssertionError(f"second.md did not open in new tab:\n{editor.screen_text()}")
            editor.palette("Git: Blame Current Line", expect="Blame Current Line")
            if not editor.wait_for("Example Author"):
                raise AssertionError(f"Git blame overlay did not show committed author:\n{editor.screen_text()}")
            editor.send_key("esc")

            # 3. Jump back to tab 1 (notes.md) and close tabs to right.
            editor.send_key("alt+1")
            if not editor.wait_for("First committed line for git blame."):
                raise AssertionError(f"Alt+1 did not return to notes.md tab:\n{editor.screen_text()}")
            editor.palette("File: Close Tabs to Right", expect="Close Tabs to Right")
            if not editor.wait_gone("second.md"):
                raise AssertionError(f"Close Tabs to Right did not close second.md tab:\n{editor.screen_text()}")

            # 4. Offline export to PDF and DOCX.
            editor.palette("Export current document to PDF", expect="PDF")
            editor.send(str(pdf_out).encode("utf-8"))
            editor.send_key("enter")
            if not editor.wait_until(lambda: pdf_out.is_file() and pdf_out.stat().st_size > 0):
                raise AssertionError(f"PDF export did not write {pdf_out}:\n{editor.screen_text()}")
            pdf_bytes = pdf_out.read_bytes()
            if not pdf_bytes.startswith(b"%PDF-1.4\n") or b"Project Notes" not in pdf_bytes:
                raise AssertionError(f"unexpected PDF output ({len(pdf_bytes)} bytes)")

            editor.palette("Export current document to DOCX", expect="DOCX")
            editor.send(str(docx_out).encode("utf-8"))
            editor.send_key("enter")
            if not editor.wait_until(lambda: docx_out.is_file() and docx_out.stat().st_size > 0):
                raise AssertionError(f"DOCX export did not write {docx_out}:\n{editor.screen_text()}")
            docx_bytes = docx_out.read_bytes()
            if not docx_bytes.startswith(b"PK\x03\x04"):
                raise AssertionError(f"DOCX output is not a ZIP container: {docx_bytes[:16]!r}")
            with zipfile.ZipFile(docx_out, "r") as zf:
                xml_body = zf.read("word/document.xml").decode("utf-8")
                if "Project Notes" not in xml_body:
                    raise AssertionError("DOCX word/document.xml missing document heading")

            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

    return f"Git diff + blame verified, multi-tab open/close verified, offline PDF ({len(pdf_bytes)}B) & DOCX ({len(docx_bytes)}B)"


if __name__ == "__main__":
    run_example_main("06-git-tabs-export", run)
