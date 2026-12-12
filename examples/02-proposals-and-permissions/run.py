#!/usr/bin/env python3
"""Example 02: Proposals, interactive human review, permission tightening, and audit trail.

Demonstrates:
  - F-023: Distinct Proposer role cannot commit directly (1003); monotonic
           ``agent.policy.tighten`` narrows privileges and refuses escalation
  - F-026: ``proposal.submit`` queues a pending diff without dirtying the buffer;
           ``Proposals: Review Pending`` accepts (``a``) into one undoable step
  - F-047: ``Help: Audit Trail`` displays recorded actions with zero token leakage
"""

from __future__ import annotations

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
PROPOSED_LINE = "Proposed addition approved by human.\n"


def run(binary: Path) -> str:
    original = FIXTURE.read_bytes()
    with temp_workspace("exr-02-") as root:
        doc = root / "work" / "document.md"
        doc.write_bytes(original)
        env = isolated_env(root)

        with PtyEditor(
            [str(binary), "open", str(doc), "--trust", "--allow-agent-writes"],
            env=env,
        ) as editor:
            if not editor.wait_for("Proposal Review Demo"):
                raise AssertionError(f"editor did not render document:\n{editor.screen_text()}")
            sock = wait_for_socket(editor, socket_path_for(editor))
            tokens = wait_for_tokens(editor, sock)

            # 1. Proposer agent cannot apply directly, but can submit a pending proposal.
            with IpcConnection(editor, sock) as proposer:
                if proposer.authenticate("proposer", tokens).get("result") != {"role": "proposer"}:
                    raise AssertionError("proposer authentication failed")

                outline = proposer.rpc("document.get_outline")["result"]
                summary = proposer.rpc(
                    "document.get_block", {"block_id": outline["headings"][1]["block_id"]}
                )["result"]
                tx = {
                    "workspace_id": outline["workspace_id"],
                    "expected_revision": 0,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": summary["anchor_id"], "affinity": "after"},
                            "text": PROPOSED_LINE,
                        }
                    ],
                }
                direct = proposer.rpc("document.apply_transaction", tx)
                if direct.get("error", {}).get("code") != 1003:
                    raise AssertionError(f"expected proposer direct write refusal 1003, got {direct!r}")

                submitted = proposer.rpc("proposal.submit", tx).get("result", {})
                if submitted.get("status") != "pending":
                    raise AssertionError(f"expected pending proposal status, got {submitted!r}")

                info_before = proposer.rpc("editor.info")["result"]
                if info_before.get("revision") != 0 or info_before.get("is_dirty") is not False:
                    raise AssertionError(f"pending proposal unexpectedly mutated buffer: {info_before!r}")

            # 2. Human reviews pending proposal in the TUI, accepts with 'a', saves, then undoes.
            editor.palette("Proposals: Review Pending", expect="Review Pending")
            if not editor.wait_for("Proposed addition approved"):
                raise AssertionError(f"proposal diff preview not shown:\n{editor.screen_text()}")
            editor.send_key("a")
            editor.send_key("ctrl+s")
            if not editor.wait_until(lambda: PROPOSED_LINE.encode("utf-8") in doc.read_bytes()):
                raise AssertionError(f"accepted proposal did not save to disk: {doc.read_bytes()!r}")

            editor.send_key("ctrl+z")
            editor.send_key("ctrl+s")
            if not editor.wait_until(lambda: doc.read_bytes() == original):
                raise AssertionError(f"Ctrl+Z did not restore original after proposal accept: {doc.read_bytes()!r}")

            # 3. Monotonic permission tightening: Editor narrows a second agent to Observer.
            with (
                IpcConnection(editor, sock) as controller,
                IpcConnection(editor, sock) as worker,
            ):
                if controller.authenticate("editor", tokens).get("result") != {"role": "editor"}:
                    raise AssertionError("controller auth failed")
                if worker.authenticate("editor", tokens).get("result") != {"role": "editor"}:
                    raise AssertionError("worker auth failed")
                worker_id = worker.rpc("agent.identity")["result"]["agent_id"]

                delegated = controller.rpc("agent.delegate", {"agent_id": worker_id, "role": "reviewer"})
                if delegated.get("result", {}).get("status") != "delegated":
                    raise AssertionError(f"unexpected delegate reply: {delegated!r}")
                tightened = controller.rpc("agent.policy.tighten", {"agent_id": worker_id, "role": "observer"})
                if tightened.get("result", {}).get("status") != "tightened":
                    raise AssertionError(f"unexpected tighten reply: {tightened!r}")
                # Attempting to broaden back to editor stays monotonically tightened.
                controller.rpc("agent.policy.tighten", {"agent_id": worker_id, "role": "editor"})

                cur_rev = worker.rpc("editor.info")["result"]["revision"]
                fresh_outline = worker.rpc("document.get_outline")["result"]
                fresh_block = worker.rpc(
                    "document.get_block", {"block_id": fresh_outline["headings"][1]["block_id"]}
                )["result"]
                tx_after = {
                    "workspace_id": fresh_outline["workspace_id"],
                    "expected_revision": cur_rev,
                    "operations": [
                        {
                            "op": "insert_text",
                            "at": {"anchor_id": fresh_block["anchor_id"], "affinity": "after"},
                            "text": "BLOCKED\n",
                        }
                    ],
                }
                if worker.rpc("proposal.submit", tx_after).get("error", {}).get("code") != 1003:
                    raise AssertionError("tightened observer was not refused proposal.submit with 1003")
                if worker.rpc("document.apply_transaction", tx_after).get("error", {}).get("code") != 1003:
                    raise AssertionError("tightened observer was not refused apply_transaction with 1003")

            # 4. Open Help: Audit Trail and verify entries exist without leaking credentials.
            editor.palette("Help: Audit Trail", expect="Audit Trail")
            if not (editor.wait_for("[Transaction] proposal.submit") and editor.wait_for("[Approved]")):
                raise AssertionError(f"Audit Trail entries not rendered:\n{editor.screen_text()}")
            raw_bytes = bytes(editor.raw)
            for secret in tokens.values():
                if secret.encode("utf-8") in raw_bytes:
                    raise AssertionError("session credential leaked into terminal output!")
            editor.send_key("esc")

            rc = editor.quit_clean()
            if rc != 0:
                raise AssertionError(f"expected clean exit 0, got {rc}")

    return "proposer submit/accept/undo verified, monotonic policy tighten enforced, Audit Trail clean with 0 leaks"


if __name__ == "__main__":
    run_example_main("02-proposals-and-permissions", run)
