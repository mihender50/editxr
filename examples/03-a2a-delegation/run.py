#!/usr/bin/env python3
"""Example 03: Local Agent-to-Agent (A2A) card discovery, delegation, and disconnect.

Demonstrates (F-022):
  - Anonymous ``a2a.agent_card`` advertises 4 skills with ``network: false``
  - Anonymous ``a2a.delegate_task`` is refused (1003)
  - Authenticated delegation executes ``navigate_document``, ``review_markdown_document``,
    and ``validate_document_specification`` with metadata-only artifact retention
  - Unadvertised skill (1003) and foreign workspace_id (1002) are refused
  - ``a2a.disconnect`` disables delegation while local ``editor.info`` stays responsive;
    ``a2a.reconnect`` restores delegation
"""

from __future__ import annotations

import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from _harness import (  # noqa: E402
    IpcConnection,
    PtyEditor,
    isolated_env,
    run_example_main,
    socket_path_for,
    temp_workspace,
    wait_for_socket,
)

FIXTURE = Path(__file__).resolve().parent / "spec.md"
EXPECTED_SKILLS = [
    "navigate_document",
    "propose_document_transaction",
    "review_markdown_document",
    "validate_document_specification",
]


def run(binary: Path) -> str:
    with temp_workspace("exr-03-") as root:
        doc = root / "work" / "spec.md"
        doc.write_bytes(FIXTURE.read_bytes())
        env = isolated_env(root)

        with PtyEditor([str(binary), "open", str(doc)], env=env) as editor:
            if not editor.wait_for("Architecture Specification"):
                raise AssertionError(f"editor did not render spec.md:\n{editor.screen_text()}")
            sock = wait_for_socket(editor, socket_path_for(editor))

            # 1. Anonymous client can inspect the local Agent Card, but cannot delegate.
            with IpcConnection(editor, sock) as anon:
                card = anon.rpc("a2a.agent_card").get("result", {})
                if card.get("name") != "editxr" or card.get("network") is not False:
                    raise AssertionError(f"unexpected A2A agent card: {card!r}")
                skills = sorted(s.get("id") for s in card.get("skills", []))
                if skills != EXPECTED_SKILLS:
                    raise AssertionError(f"unexpected A2A skills: {skills!r}")
                refused = anon.rpc(
                    "a2a.delegate_task",
                    {
                        "task_id": "task-anon",
                        "sender_id": "example:coordinator",
                        "skill_id": "navigate_document",
                        "workspace_id": "unknown",
                    },
                )
                if refused.get("error", {}).get("code") != 1003:
                    raise AssertionError(f"expected anonymous A2A refusal 1003, got {refused!r}")

            # 2. Authenticated Editor delegates tasks and checks privacy/scope invariants.
            with IpcConnection(editor, sock) as conn:
                if conn.authenticate("editor").get("result") != {"role": "editor"}:
                    raise AssertionError("editor auth failed for A2A connection")
                workspace = conn.rpc("editor.info")["result"]["workspace_id"]

                def delegate(task_id: str, skill_id: str, **extra) -> dict:
                    params = {
                        "task_id": task_id,
                        "sender_id": "example:coordinator",
                        "skill_id": skill_id,
                        "workspace_id": workspace,
                    }
                    params.update(extra)
                    return conn.rpc("a2a.delegate_task", params)

                nav = delegate("task-nav", "navigate_document")
                if "error" in nav:
                    raise AssertionError(f"navigate_document failed: {nav!r}")
                headings = [h.get("title") for h in nav["result"]["output"].get("headings", [])]
                if headings != ["Architecture Specification", "Security Boundary"]:
                    raise AssertionError(f"unexpected headings from navigate_document: {headings!r}")
                if "Confidential body text" in json.dumps(nav["result"]["task"]):
                    raise AssertionError("document body leaked into A2A task record")

                review = delegate("task-review", "review_markdown_document")
                if review.get("result", {}).get("task", {}).get("status") != "completed":
                    raise AssertionError(f"review_markdown_document failed: {review!r}")

                secret_note = "PRIVATE-ARTIFACT-BODY"
                validated = delegate(
                    "task-validate",
                    "validate_document_specification",
                    artifacts=[{"name": "notes.txt", "text": secret_note}],
                )
                stored = conn.rpc("a2a.get_task", {"task_id": "task-validate"}).get("result", {})
                if stored.get("artifacts") != [{"name": "notes.txt", "bytes": len(secret_note)}]:
                    raise AssertionError(f"expected metadata-only artifact record, got {stored!r}")
                if secret_note in json.dumps(stored):
                    raise AssertionError("artifact text leaked into stored A2A task")

                # Unadvertised skill -> 1003; foreign workspace -> 1002.
                if delegate("task-bad-skill", "delete_repository").get("error", {}).get("code") != 1003:
                    raise AssertionError("expected unadvertised skill refusal 1003")
                foreign = conn.rpc(
                    "a2a.delegate_task",
                    {
                        "task_id": "task-foreign",
                        "sender_id": "example:coordinator",
                        "skill_id": "navigate_document",
                        "workspace_id": "foreign-workspace",
                    },
                )
                if foreign.get("error", {}).get("code") != 1002:
                    raise AssertionError(f"expected foreign workspace refusal 1002, got {foreign!r}")

                # Disconnect disables A2A delegation while local editor.info keeps answering.
                if conn.rpc("a2a.disconnect").get("result", {}).get("connected") is not False:
                    raise AssertionError("a2a.disconnect did not report connected=false")
                down = delegate("task-down", "navigate_document")
                if "A2A_DISCONNECTED" not in down.get("error", {}).get("message", ""):
                    raise AssertionError(f"expected A2A_DISCONNECTED after disconnect, got {down!r}")
                if conn.rpc("editor.info")["result"]["workspace_id"] != workspace:
                    raise AssertionError("editor.info stopped answering after a2a.disconnect")

                if conn.rpc("a2a.reconnect").get("result", {}).get("connected") is not True:
                    raise AssertionError("a2a.reconnect did not report connected=true")
                up = delegate("task-up", "navigate_document")
                if up.get("result", {}).get("task", {}).get("status") != "completed":
                    raise AssertionError(f"delegation did not recover after a2a.reconnect: {up!r}")

            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

    return "4 local skills verified (network=false), metadata-only artifacts, scope/skill refusals, disconnect/reconnect"


if __name__ == "__main__":
    run_example_main("03-a2a-delegation", run)
