# Runnable Examples

Every directory under `examples/` is a self-contained, runnable end-to-end
example driven against the real `editxr` release binary on a live PTY. All
scripts use only the Python 3 standard library so they run identically in CI
and in local checkouts with no third-party dependencies.

## Quick start

Build the release binary once and run the full suite:

```bash
cargo build --release
python3 -B examples/run_examples.py --binary ./target/release/editxr
```

Run a single example or list available examples:

```bash
python3 -B examples/run_examples.py --list
python3 -B examples/run_examples.py --only 01-agents-ipc-collision --binary ./target/release/editxr
python3 -B examples/01-agents-ipc-collision/run.py --binary ./target/release/editxr
```

## Example catalogue

| Example | Feature groups exercised | What it proves |
|---|---|---|
| [`01-agents-ipc-collision`](01-agents-ipc-collision/run.py) | Local IPC, MCP tools, role tokens, semantic anchors, collision guard, safety stop (`F-017`, `F-018`, `F-023`, `F-024`, `F-025`, `F-027`) | Anonymous write denied (`1003`); Editor agent edits via `tools/call` (`0 -> 1`) and queries `changes_since`; stale second agent refused (`1001`) and retries (`1 -> 2`); human saves, invokes `Agent: Stop agent writes` (`1010`), and restores original bytes with `Ctrl+Z`. |
| [`02-proposals-and-permissions`](02-proposals-and-permissions/run.py) | Proposer role, review overlay, monotonic policy tightening, Audit Trail (`F-023`, `F-026`, `F-047`) | Proposer direct write denied (`1003`), queues pending proposal while buffer stays clean; human reviews and accepts (`a`) into one undoable step; `agent.policy.tighten` narrows privileges monotonically; `Help: Audit Trail` logs actions with zero token leakage. |
| [`03-a2a-delegation`](03-a2a-delegation/run.py) | Local Agent-to-Agent delegation (`F-022`) | Anonymous `a2a.agent_card` advertises 4 local skills (`network: false`); anonymous delegation refused (`1003`); authenticated delegation runs skills with metadata-only artifact retention, workspace/skill refusals (`1002`/`1003`), and `a2a.disconnect` / `a2a.reconnect`. |
| [`04-crash-recovery-and-conflict`](04-crash-recovery-and-conflict/run.py) | External reload, dirty conflict modal, atomic save, crash recovery (`F-013`, `F-014`, `F-015`) | Clean buffer auto-reloads external edits; dirty save raises conflict protection without clobbering disk; SIGKILL after dirty edit leaves a `0600` `.exr` checkpoint that offers `Recover`, diff (`v`), restore (`r`), save, and cleanup. |
| [`05-editing-tables-lists-frontmatter`](05-editing-tables-lists-frontmatter/run.py) | Rich rendering, tables, task lists, front matter, Find, Undo/Redo, BOM/CRLF, gutter & raw toggles (`F-003`..`F-009`, `F-011`, `F-034`, `F-036`..`F-040`, `F-043`, `F-056`, `F-057`) | Rendered view hides `# ` markers; `Ctrl+R` raw toggle and `Ctrl+T` line numbers work; `Edit front matter` jumps to line 2 and saves exact bytes; Undo/Redo and `Ctrl+F` Find work; UTF-8 BOM + CRLF line endings survive edits unchanged. |
| [`06-git-tabs-export`](06-git-tabs-export/run.py) | Read-only Git diff/blame, multi-tab management, offline PDF/DOCX export (`F-016`, `F-028`, `F-029`, `F-033`) | `Ctrl+D` opens the `HEAD` diff overlay; `Git: Blame Current Line` shows commit author metadata; `File: Open Document`, `Alt+1`, and `File: Close Tabs to Right` manage tabs; offline export writes valid `%PDF-1.4` and OOXML `.docx` archives. |
| [`07-browser-editing-web`](07-browser-editing-web/run.py) | Opt-in loopback browser companion (`F-060`) | `--web` binds `127.0.0.1` only with a `#t=` fragment token URL; `GET /` serves self-contained offline HTML with a `Content-Security-Policy` header; `Web: End browser session` ends the session and `Help: Audit Trail` records start/end without leaking tokens. |
| [`08-config-trust-themes-images`](08-config-trust-themes-images/run.py) | Config migration, CLI flags, workspace trust, themes/`NO_COLOR`, byte credits, offline AI image consent, Doctor (`F-030`, `F-032`, `F-041`, `F-042`, `F-045`, `F-049`, `F-051`, `F-053`, `F-058`, `F-059`) | `migrate-config` upgrades `0.9 -> 1.0` and refuses `2.0`; oversized `EDITXR_BYTE_CREDIT_LIMITS` exits `2`; `--readonly --line 3` enforces read-only jump; `high_contrast` and `NO_COLOR=1` honour colour rules; untrusted `.editxr/config.toml` triggers trust prompt; `EDITXR_IMAGE_FIXTURE` runs consent preview -> Allow -> Undo; `F1` opens Integration Doctor. |
