#!/usr/bin/env python3
"""Example 01: People and agents edit the same file safely over local IPC.

Demonstrates:
  - F-017 / F-018: Local Unix socket IPC and MCP ``tools/call`` dispatch
  - F-023: Private 0600 per-session role tokens and anonymous write denial (1003)
  - F-024: Semantic outline, block anchors, and ``document.changes_since`` deltas
  - F-025: Optimistic concurrency collision refusal (1001 REVISION_CONFLICT)
  - F-027: Human safety override (``Agent: Stop agent writes`` -> 1010) and Undo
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
    wait_for_tokens,
)

FIXTURE = Path(__file__).resolve().parent / "document.md"


def parse_mcp_text(reply: dict) -> dict:
    result = reply.get("result", {})
    content = result.get("content", [])
    if result.get("isError") is not False or len(content) != 1 or content[0].get("type") != "text":
        raise AssertionError(f"unexpected MCP tools/call envelope: {reply!r}")
    return json.loads(content[0]["text"])


def run(binary: Path) -> str:
    original = FIXTURE.read_bytes()
    with temp_workspace("exr-01-") as root:
        doc = root / "work" / "document.md"
        doc.write_bytes(original)
        env = isolated_env(root)

        with PtyEditor(
            [str(binary), "open", str(doc), "--trust", "--allow-agent-writes"],
            env=env,
        ) as editor:
            if not editor.wait_for("agent writes: on"):
                raise AssertionError(f"editor did not start with agent writes enabled:\n{editor.screen_text()}")
            sock = wait_for_socket(editor, socket_path_for(editor))
            tokens = wait_for_tokens(editor, sock)

            # 1. Anonymous client can read metadata but cannot mutate the document.
            with IpcConnection(editor, sock) as anon:
                info = anon.rpc("editor.info")["result"]
                if info.get("revision") != 0:
                    raise AssertionError(f"expected initial revision 0, got {info!r}")
                outline = anon.rpc("document.get_outline")["result"]
                status_block = anon.rpc("document.get_block", {"block_id": "blk_line_0"})["result"]
                anon_args = {
                    "workspace_id": outline["workspace_id"],
                    "expected_revision": 0,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": status_block["anchor_id"], "affinity": "before"},
                            "text": "[ANON] ",
                        }
                    ],
                }
                denied = anon.rpc("document.apply_transaction", anon_args)
                if denied.get("error", {}).get("code") != 1003:
                    raise AssertionError(f"expected anonymous write refusal 1003, got {denied!r}")

            # 2. Two authenticated Editor agents collaborate; stale revision is refused (1001).
            with (
                IpcConnection(editor, sock) as agent_a,
                IpcConnection(editor, sock) as agent_b,
            ):
                if agent_a.authenticate("editor", tokens).get("result") != {"role": "editor"}:
                    raise AssertionError("agent A editor authentication failed")
                if agent_b.authenticate("editor", tokens).get("result") != {"role": "editor"}:
                    raise AssertionError("agent B editor authentication failed")

                outline = agent_a.rpc("document.get_outline")["result"]
                status_block = agent_a.rpc("document.get_block", {"block_id": "blk_line_0"})["result"]
                edit_a = {
                    "workspace_id": outline["workspace_id"],
                    "expected_revision": 0,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": status_block["anchor_id"], "affinity": "before"},
                            "text": "[Agent A] ",
                        }
                    ],
                }
                applied_a = parse_mcp_text(agent_a.tool_call("document_apply_transaction", edit_a))
                if applied_a.get("revision") != 1:
                    raise AssertionError(f"expected revision 1 after Agent A edit, got {applied_a!r}")

                delta_reply = agent_a.rpc("document.changes_since", {"since_revision": 0})
                delta = delta_reply.get("result")
                if not delta or delta.get("current_revision") != 1 or "blk_line_0" not in delta.get("changed_blocks", []):
                    raise AssertionError(f"unexpected changes_since delta: {delta_reply!r}")

                # Agent B tries to apply against stale revision 0 -> 1001 REVISION_CONFLICT.
                stale_edit = {
                    "workspace_id": outline["workspace_id"],
                    "expected_revision": 0,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": status_block["anchor_id"], "affinity": "before"},
                            "text": "[Stale] ",
                        }
                    ],
                }
                conflict = agent_b.rpc("document.apply_transaction", stale_edit)
                if conflict.get("error", {}).get("code") != 1001:
                    raise AssertionError(f"expected stale revision refusal 1001, got {conflict!r}")

                # Agent B refreshes anchor/revision and retries cleanly -> revision 2.
                fresh_outline = agent_b.rpc("document.get_outline")["result"]
                highlights_block = agent_b.rpc(
                    "document.get_block", {"block_id": fresh_outline["headings"][1]["block_id"]}
                )["result"]
                retry_edit = {
                    "workspace_id": fresh_outline["workspace_id"],
                    "expected_revision": 1,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": highlights_block["anchor_id"], "affinity": "after"},
                            "text": "- Agent B retried cleanly.\n",
                        }
                    ],
                }
                applied_b = agent_b.rpc("document.apply_transaction", retry_edit)["result"]
                if applied_b.get("revision") != 2:
                    raise AssertionError(f"expected revision 2 after Agent B retry, got {applied_b!r}")

                # 3. Human saves and sees both edits on disk.
                editor.send_key("ctrl+s")
                if not editor.wait_until(lambda: b"Agent B retried cleanly." in doc.read_bytes()):
                    raise AssertionError(f"saved document missing agent edits: {doc.read_bytes()!r}")
                saved = doc.read_bytes()
                if b"[Agent A] Status: draft" not in saved:
                    raise AssertionError(f"saved document missing Agent A edit: {saved!r}")

                # 4. Human kills agent writes immediately via Command Palette -> 1010.
                editor.palette("Agent: Stop agent writes", expect="Stop agent writes")
                if not editor.wait_until(lambda: not sock.with_suffix(".tokens").exists()):
                    raise AssertionError("session token file remained after Stop agent writes")

                blocked_edit = dict(retry_edit, expected_revision=2)
                stopped = agent_a.rpc("document.apply_transaction", blocked_edit)
                if stopped.get("error", {}).get("code") != 1010:
                    raise AssertionError(f"expected 1010 after Stop agent writes, got {stopped!r}")

            # 5. Human undoes both agent transactions and restores exact original bytes.
            editor.send_key("ctrl+z")
            editor.send_key("ctrl+z")
            editor.send_key("ctrl+s")
            if not editor.wait_until(lambda: doc.read_bytes() == original):
                raise AssertionError(
                    f"Ctrl+Z x2 + Ctrl+S did not restore original bytes:\n"
                    f"got={doc.read_bytes()!r}\nwant={original!r}"
                )
            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

    return "anon denied (1003), rev 0->1->2 + changes_since + conflict (1001), stop writes (1010), Undo restored exact bytes"


if __name__ == "__main__":
    run_example_main("01-agents-ipc-collision", run)
