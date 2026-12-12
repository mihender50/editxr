# Crash recovery

<!-- issue: #481 -->
<!-- status: active -->
<!-- owner: recovery -->

## Purpose

Document how editxr's crash recovery works: where recovery records are stored,
when they are written, when the editor offers recovery, and known behaviours.
All symbols below are verified against the current workspace source.

## Recovery record location

The recovery record path is computed by `record_path` in
`crates/editxr-app/src/recovery_worker.rs`:

```
<state_root>/editxr/recovery/<FNV1a(path)>.exr
```

Where `<state_root>` is platform-specific (see `state_root` in
`crates/editxr-app/src/recovery_worker.rs`):

| Platform | State root |
|----------|------------|
| Windows | `%LOCALAPPDATA%` or `%USERPROFILE%\AppData\Local` |
| macOS | `~/Library/Application Support` |
| Linux/other | `$XDG_STATE_HOME` or `~/.local/state` |

The key is FNV-1a of the canonical file path (lowercased on Windows).

## Recovery envelope format

Defined in `crates/editxr-fs/src/recovery.rs`:

- Magic: `EXRREC01` (8 bytes)
- Schema version: `1` (`CURRENT_SCHEMA_VERSION`)
- Fixed 64 KiB header region (`HEADER_REGION_SIZE = 65536`) containing JSON metadata
- Raw payload (source bytes) follows header
- Atomic write via temp file + rename (`write_recovery_envelope` in `crates/editxr-fs/src/recovery.rs`)

Header fields (`RecoveryEnvelopeHeader` in `crates/editxr-fs/src/recovery.rs`):

- `session_id`: editor session UUID
- `editor_version`: `CARGO_PKG_VERSION`
- `schema_version`: 1
- `canonical_path`: absolute path of the edited file
- `buffer_revision`: editor buffer revision at checkpoint
- `saved_revision`: last saved revision at checkpoint
- `base_disk_len` / `base_disk_modified_secs` / `base_disk_checksum`: disk identity at base
- `payload_bytes` / `payload_checksum`: payload size and FNV-1a checksum
- `timestamp_ms`: epoch ms when written

## When recovery records are written

In `crates/editxr-app/src/editor.rs` (`EditorApp`):

1. **On open** (`EditorApp::discover_recovery`): reads existing record if present.
2. **Periodic checkpoint** (`EditorApp::tick_recovery`): writes a checkpoint when:
   - Document is dirty (`!is_clean()`)
   - Revision has advanced since last submitted checkpoint (`revision != recovery_observed_revision`)
   - Either 750 ms since last change OR 5 s since first change since last checkpoint
   - No checkpoint already pending (`recovery_pending.is_none()`)
   - Not in a recovery modal, and no preserved stale recovery record (`recovery_disposition != Preserve`)
3. **On dirty exit** (not a recovery write, but `ExitPhase::DirtyExit` / `EditorApp::handle_dirty_exit_key` handles unsaved work).

The worker is a fixed-lifetime thread (`RecoveryWorker::spawn` in
`crates/editxr-app/src/recovery_worker.rs`) with a bounded channel (capacity 2).

## When the editor offers recovery

On startup, `EditorApp::discover_recovery` runs before the first interactive frame:

1. If no recovery record path → return.
2. Read envelope; on `NotFound` → return; on `IncompatibleSchema` / corruption / path mismatch / revision not advanced → preserve record, show notification, set `recovery_disposition = Preserve`.
3. If `buffer_revision <= saved_revision` → no unsaved work, return silently.
4. Compare disk identity (len, mtime, FNV-1a checksum) against `base_disk_*` in header.
5. If matches → present recovery modal with recovered content vs current disk content.

The modal (`RecoveryModal` in `crates/editxr-core/src/state.rs`) contains:
- `recovered_content`: from recovery envelope payload
- `disk_content`: current file on disk (UTF-8 if valid)
- `canonical_path`, `recovered_revision`, `base_disk_identity`, `current_disk_identity`

## Recovery modal keybindings

In `EditorApp::route_key` (`crates/editxr-app/src/editor.rs`), when `recovery_modal.is_some()`:

| Key | Action |
|-----|--------|
| `r` | `RecoveryChoice::Recover` — apply recovered content |
| `d` | `RecoveryChoice::Discard` — discard recovery, keep disk |
| `v` | `RecoveryChoice::ViewDiff` — toggle diff view |
| `esc` / `ctrl+g` / `ctrl+c` / `ctrl+[` (in diff view) | Return to prompt |
| `up`/`down`/`pageup`/`pagedown` | Scroll diff view |
| Any other key | Swallowed (no fall-through) |

The diff view (`RecoveryView::Diff`) supports `up`/`down`/`pageup`/`pagedown` for scrolling; `esc` returns to prompt.

## Stale-record first-key swallow (known issue)

When a stale/incompatible recovery record is found (schema mismatch, corruption, path mismatch, revision not advanced, UTF-8 decode failure, disk identity mismatch, or `buffer_revision <= saved_revision`), the record is **preserved** (`recovery_disposition = Preserve`) and a notification is shown in `EditorApp::discover_recovery`.

The first key press after this notification is **swallowed** by `self.recovery_diagnostic.take().is_some()` in `EditorApp::try_priority_modal_key` (called from `EditorApp::route_key`). This is a known behaviour: the first key after the diagnostic dismisses the notification but performs no action. The modal is not shown; the stale record remains on disk with `recovery_disposition = Preserve` until manually deleted or the user opens the file again with a matching path.

## Recovery record lifecycle

- **Created**: on first periodic checkpoint after first dirty change (`EditorApp::tick_recovery`).
- **Updated**: on subsequent checkpoints (same path, new envelope).
- **Deleted**: on `RecoveryChoice::Discard` or clean exit (`EditorApp::delete_recovery_record`); also on `RecoveryChoice::Recover` after successful apply (via `RecoveryWorker` delete job).
- **Preserved**: on schema mismatch, corruption, path mismatch, revision not advanced, UTF-8 decode failure, or disk identity mismatch (`recovery_disposition = Preserve`).
- **Preserved records** are never auto-deleted; they remain in `<state_root>/editxr/recovery/` until manually removed.

## Recovery envelope reading

`read_recovery_envelope` in `crates/editxr-fs/src/recovery.rs` validates:
1. Magic bytes `EXRREC01`
2. Schema version (must match `CURRENT_SCHEMA_VERSION = 1`)
3. JSON header length and content
4. Zero padding in header region
5. Payload length matches `payload_bytes`
6. Payload checksum matches `payload_checksum`

Errors (`RecoveryError` in `crates/editxr-fs/src/recovery.rs`):
- `RecoveryError::Io` — filesystem errors
- `RecoveryError::CorruptRecord` — magic, padding, length, checksum, or JSON failures
- `RecoveryError::IncompatibleSchema` — schema version mismatch

## Out of scope

- Recovery worker internals beyond what is described above.
- Mermaid diagram preview recovery (not implemented).
