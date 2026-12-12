//! Deterministic semantic reducer. Workers execute effects and return identities.

use crate::command::{
    AppCommand, ConflictChoice, CursorByteRange, DiskIoFailure, DiskIoStage, InputEvent,
    MultiCursorError, RecoveryChoice, RpcRequest, SaveAsChoice, ShutdownReason, WorkerResult,
    WriteOutcome,
};
use crate::effect::{Effect, WriteExpectation};
use crate::state::{
    ConflictModal, ConflictResolution, CoreOutcome, DirtyExit, DocumentKey, EditorState, ExitPhase,
    FileGitStatus, GitHead, PathKey, RecoveryDiskMatch, RecoveryModal, RecoveryResolution,
    SaveAsModal, SaveFlight, SourceTarget, UserIntentId,
};
use editxr_document::{AnchorId, LogicalPosition};

/// JSON-RPC application error body when F-048 large-file mode disables
/// full-document MCP reads (`document.get_outline` / `document.get_block`).
const FULL_MCP_READS_DISABLED_JSON: &str =
    "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}";

/// Instrumentable reducer interface retained for the app and replay harness.
pub trait Reducer {
    /// Reduce one admitted command and emit typed effects.
    fn reduce(&mut self, state: &mut EditorState, command: AppCommand) -> Vec<Effect>;
}

/// Default production implementation of the deterministic reducer.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultReducer;

impl Reducer for DefaultReducer {
    fn reduce(&mut self, state: &mut EditorState, command: AppCommand) -> Vec<Effect> {
        reduce(state, command)
    }
}

/// One bounded read from the canonical rope; navigation changes only the cursor.
fn service_read(
    state: &mut EditorState,
    operation: &crate::command::ServiceRead,
    workspace: Option<&str>,
    revision: Option<editxr_document::BufferRevision>,
) -> String {
    use crate::command::ServiceRead;
    use crate::outline::push_json_string;
    use std::fmt::Write as _;
    let error = |code, message: &str| {
        format!("{{\"error\":{{\"code\":{code},\"message\":\"{message}\"}}}}")
    };
    if workspace.is_some_and(|ws| ws != state.workspace_id().unwrap_or("default")) {
        return error(1002, "WORKSPACE_MISMATCH");
    }
    if revision.is_some_and(|rev| rev != state.document.revision()) {
        return error(1001, "REVISION_CONFLICT");
    }
    let mut body = String::from("{\"workspace_id\":");
    push_json_string(&mut body, state.workspace_id().unwrap_or("default"));
    let _ = write!(body, ",\"revision\":{}", state.document.revision().get());
    match operation {
        ServiceRead::Range { .. } | ServiceRead::Source => {
            let rope = state.document.rope();
            let (start, end) = match operation {
                ServiceRead::Range { start, end } => (*start, *end),
                _ => (0, rope.len_bytes()),
            };
            if start > end || end - start > crate::outline::MAX_BLOCK_CONTENT_BYTES {
                return error(1006, "range exceeds 65536-byte limit");
            }
            let Ok(chunks) = rope.byte_chunks(start..end) else {
                return error(1004, "INVALID_RANGE");
            };
            let bytes: Vec<u8> = chunks.flatten().copied().collect();
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return error(1004, "range splits UTF-8");
            };
            let _ = write!(body, ",\"start\":{start},\"end\":{end},\"content\":");
            push_json_string(&mut body, text);
        }
        ServiceRead::Selection => {
            let _ = write!(
                body,
                ",\"cursor_row\":{},\"cursor_col\":{}",
                state.terminal.cursor_row, state.terminal.cursor_col
            );
            let anchor_row = state
                .terminal
                .selection_anchor_row
                .map_or_else(|| "null".into(), |n| n.to_string());
            let anchor_col = state
                .terminal
                .selection_anchor_col
                .map_or_else(|| "null".into(), |n| n.to_string());
            let _ = write!(
                body,
                ",\"anchor_row\":{anchor_row},\"anchor_col\":{anchor_col}"
            );
        }
        ServiceRead::GitSnapshot => {
            let git = crate::outline::git_status_json(&state.git);
            // One separator for the fixed Git object; response bytes remain transport-limited.
            body.push(',');
            body.push_str(&git[1..git.len() - 1]);
        }
        ServiceRead::Validate => {
            // Markdown has no invalid syntax; semantic lint is a separate feature.
            body.push_str(",\"is_valid\":true,\"diagnostics\":[]");
        }
        ServiceRead::FocusBlock(block) | ServiceRead::JumpHeading(block) => {
            if !state.are_full_mcp_reads_enabled() {
                return FULL_MCP_READS_DISABLED_JSON.to_owned();
            }
            let heading = crate::outline::headings(state.document.rope())
                .into_iter()
                .find(|h| match operation {
                    ServiceRead::FocusBlock(_) => h.block_id == *block,
                    _ => h.title == *block,
                });
            let target = heading.map(|h| (h.block_id, h.line)).or_else(|| {
                if !matches!(operation, ServiceRead::FocusBlock(_)) {
                    return None;
                }
                // Share the canonical paragraph-ID validation used by get_block.
                crate::outline::block_content_byte_len(state.document.rope(), block)?;
                let line = block.strip_prefix("blk_line_")?.parse::<usize>().ok()?;
                Some((block.clone(), line))
            });
            let Some((block_id, line)) = target else {
                return error(1004, "INVALID_ANCHOR");
            };
            state.terminal.cursor_row = line;
            state.terminal.cursor_col = 0;
            body.push_str(",\"block_id\":");
            push_json_string(&mut body, &block_id);
            let _ = write!(body, ",\"cursor_row\":{line},\"cursor_col\":0");
        }
    }
    body.push('}');
    body
}

fn reject(state: &mut EditorState, message: &str) -> Vec<Effect> {
    state.last_outcome = Some(CoreOutcome::Rejected(message.to_owned()));
    Vec::new()
}

fn next_effect_id(state: &mut EditorState) -> Option<crate::state::EffectId> {
    let key = state.document_key?;
    let sequence = state.effect_sequence.checked_add(1)?;
    state.effect_sequence = sequence;
    Some(crate::state::EffectId {
        editor_instance_id: key.editor_instance_id,
        open_generation: key.open_generation,
        effect_sequence: sequence,
    })
}

pub(crate) fn start_save(state: &mut EditorState) -> Vec<Effect> {
    if state.save_flight.is_some() {
        state.pending_save = true;
        return Vec::new();
    }
    if state.reconcile_required || !state.path_verified {
        return reject(state, "path reconciliation required before write");
    }
    if state.document.is_clean() {
        return Vec::new();
    }
    let (Some(document_key), Some(path_key), Some(identity)) = (
        state.document_key,
        state.path_key.clone(),
        state.disk_identity,
    ) else {
        return reject(
            state,
            "save requires an installed document and disk identity",
        );
    };
    start_write(
        state,
        document_key,
        path_key,
        WriteExpectation::Existing(identity),
    )
}

/// Save As confirm. Unlike `start_save`, no disk identity is required or
/// consulted: the destination is a fresh path, so the only fact the reducer
/// can declare is that nothing must already be there. Whether that is true
/// is for the future executor to check via IO; the reducer only declares it.
fn start_save_as(state: &mut EditorState, path_changed: bool) -> Vec<Effect> {
    if state.save_flight.is_some() {
        state.pending_save = true;
        return Vec::new();
    }
    if state.reconcile_required || !state.path_verified {
        return reject(state, "path reconciliation required before write");
    }
    // A clean DETACHED buffer still writes: the user is recreating the file.
    // A destination different from the bound path always writes, even when
    // the document is clean or untitled (AUD-SAVEAS1-01); only a confirm onto
    // the unchanged bound path keeps the early return (AUD-SAVEAS1-02).
    if state.document.is_clean() && !state.path_detached && !path_changed {
        return Vec::new();
    }
    let (Some(document_key), Some(path_key)) = (state.document_key, state.path_key.clone()) else {
        return reject(state, "save requires an installed document");
    };
    start_write(state, document_key, path_key, WriteExpectation::New)
}

fn start_write(
    state: &mut EditorState,
    document_key: DocumentKey,
    path_key: PathKey,
    expected: WriteExpectation,
) -> Vec<Effect> {
    let Some(effect_id) = next_effect_id(state) else {
        return reject(state, "effect sequence exhausted");
    };
    let snapshot_revision = state.document.revision();
    let snapshot = state.document.rope().clone();
    state.save_flight = Some(SaveFlight {
        document_key,
        path_key: path_key.clone(),
        effect_id,
        snapshot_revision,
    });
    vec![Effect::WriteFile {
        document_key,
        path_key,
        effect_id,
        snapshot_revision,
        expected,
        snapshot: Box::new(snapshot),
    }]
}

fn schedule_identity_check(state: &mut EditorState) -> Vec<Effect> {
    state.path_verified = false;
    if state.identity_check.is_some() {
        return Vec::new();
    }
    let (Some(document_key), Some(path_key)) = (state.document_key, state.path_key.clone()) else {
        state.reconcile_required = true;
        return reject(state, "path identity missing during reconciliation");
    };
    let Some(effect_id) = next_effect_id(state) else {
        state.reconcile_required = true;
        return reject(state, "effect sequence exhausted during reconciliation");
    };
    state.identity_check = Some(effect_id);
    vec![Effect::ReadDiskIdentity {
        document_key,
        path_key,
        effect_id,
    }]
}

fn finish_write(
    state: &mut EditorState,
    document_key: crate::state::DocumentKey,
    path_key: &crate::state::PathKey,
    effect_id: crate::state::EffectId,
    snapshot_revision: editxr_document::BufferRevision,
    outcome: WriteOutcome,
) -> Vec<Effect> {
    let matching = state.save_flight.as_ref().is_some_and(|flight| {
        flight.document_key == document_key
            && &flight.path_key == path_key
            && flight.effect_id == effect_id
            && flight.snapshot_revision == snapshot_revision
    });
    if !matching {
        state.last_outcome = Some(CoreOutcome::StaleCompletion);
        // A stale successful or uncertain worker may still have touched this path.
        if state.path_key.as_ref().is_some_and(|current| {
            current.canonical_path.as_path() == path_key.canonical_path.as_path()
        }) && !matches!(outcome, WriteOutcome::NotWritten(_))
        {
            return schedule_identity_check(state);
        }
        return Vec::new();
    }
    state.save_flight = None;
    match outcome {
        WriteOutcome::NotWritten(error) => {
            // ADR-003: no automatic retry after a definite failure.
            state.pending_save = false;
            // A first Save As tentatively installs its destination so the
            // worker can write it. A definite refusal must restore the
            // pathless target; otherwise Ctrl+S takes the ordinary save path
            // without a disk identity and the user cannot try Save As again.
            if state.disk_identity.is_none() && state.path_key.as_ref() == Some(path_key) {
                state.path_key = None;
                state.path_verified = false;
            }
            if state.exit_phase == ExitPhase::DirtyExit(DirtyExit::SaveExitPending) {
                state.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
            }
            state.last_outcome = Some(CoreOutcome::SaveNotWritten(error));
            Vec::new()
        }
        WriteOutcome::PossiblyWritten(error) => {
            state.pending_save = false;
            state.reconcile_required = true;
            state.last_outcome = Some(CoreOutcome::ReconcileRequired(error));
            schedule_identity_check(state)
        }
        WriteOutcome::VerifiedWritten(actual) => {
            state.disk_identity = Some(actual);
            state.disk_revision = Some(snapshot_revision);
            state.path_verified = true;
            // F-044: a Save As from a detached buffer ends the detached state
            // only now that the write is verified, never at Confirm.
            state.path_detached = false;
            state.detached_path = None;
            state.pending_reattach = false;
            // A preceding observation cannot overrule this newer verified write.
            state.identity_check = None;
            if let Err(error) = state.document.mark_saved(snapshot_revision) {
                state.pending_save = false;
                state.reconcile_required = true;
                state.last_outcome = Some(CoreOutcome::BookkeepingFault(format!("{error:?}")));
                return Vec::new();
            }
            state.last_outcome = Some(CoreOutcome::Saved(snapshot_revision));
            // F-016-EVT-02: When save completes, the system shall refresh file status.
            if state.git.head != GitHead::NoRepo {
                state.git.file_status = FileGitStatus::Clean;
            }
            if state.exit_phase == ExitPhase::DirtyExit(DirtyExit::SaveExitPending)
                && state.document.is_clean()
            {
                state.exit_phase = ExitPhase::ClosingClean;
            }
            if state.pending_save {
                state.pending_save = false;
                if !state.document.is_clean() {
                    return start_save(state);
                }
            }
            Vec::new()
        }
    }
}

fn finish_identity_read(
    state: &mut EditorState,
    document_key: crate::state::DocumentKey,
    path_key: &crate::state::PathKey,
    effect_id: crate::state::EffectId,
    result: Result<crate::state::DiskIdentity, DiskIoFailure>,
) -> Vec<Effect> {
    if state.document_key != Some(document_key)
        || state.path_key.as_ref() != Some(path_key)
        || state.identity_check != Some(effect_id)
    {
        state.last_outcome = Some(CoreOutcome::StaleCompletion);
        return Vec::new();
    }
    state.identity_check = None;
    match result {
        Ok(observed) if Some(observed) == state.disk_identity && !state.reconcile_required => {
            state.path_verified = true;
            Vec::new()
        }
        Ok(observed) => {
            if state.document.is_clean()
                && !state.reconcile_required
                && !state.is_conflict_modal_active()
            {
                // F-013-EVT-01: When verified disk fingerprint changes, reload clean buffer.
                state.pending_reload_identity = Some(observed);
                state.path_verified = false;
                vec![Effect::ReadFile(path_key.canonical_path.clone())]
            } else if !state.document.is_clean() {
                // F-014-EVT-01: When external change is verified while dirty, enter conflict modal.
                // F-014-UNW-01: If another disk change occurs during modal, refresh conflict metadata without discarding either version.
                state.path_verified = false;
                if let Some(existing) = &mut state.conflict_modal {
                    existing.disk_identity = observed;
                } else {
                    state.conflict_modal = Some(ConflictModal {
                        local_revision: state.document.revision(),
                        disk_identity: observed,
                        path_key: path_key.clone(),
                    });
                }
                state.last_outcome = Some(CoreOutcome::ConflictDetected {
                    local_revision: state.document.revision(),
                    disk_identity: observed,
                });
                Vec::new()
            } else {
                state.reconcile_required = true;
                state.path_verified = false;
                state.last_outcome = Some(CoreOutcome::ReconcileRequired(DiskIoFailure::new(
                    DiskIoStage::IdentityRead,
                    "disk identity differs from last verified write",
                )));
                Vec::new()
            }
        }
        Err(error) => {
            // F-013-UNW-01: If file disappears transiently, do not destroy active buffer.
            // F-044: When external delete is confirmed after debounce, enter detached-path state.
            // Only the typed kind detaches; message text is never inspected.
            if error.kind == crate::command::DiskIoFailureKind::ConfirmedAbsent {
                state.detach_path();
                state.last_outcome = Some(CoreOutcome::PathDetached);
            } else {
                state.reconcile_required = true;
                state.path_verified = false;
                state.last_outcome = Some(CoreOutcome::ReconcileRequired(error));
            }
            Vec::new()
        }
    }
}

pub(crate) fn semantic_allowed(state: &mut EditorState) -> bool {
    if state.document_key.is_none() {
        state.last_outcome = Some(CoreOutcome::Rejected("no document installed".to_owned()));
        return false;
    }
    if state.is_read_only() {
        // F-042-UBI-01, F-042-UNW-01: Mutations denied in read-only mode.
        state.last_outcome = Some(CoreOutcome::ReadOnlyDenied);
        return false;
    }
    if state.is_conflict_modal_active() {
        // F-014-STA-01: While conflict modal is active, mutating requests fail with structured busy/conflict error.
        state.last_outcome = Some(CoreOutcome::ConflictModalActive);
        return false;
    }
    if state.is_recovery_modal_active() {
        // F-015-STA-01: While recovery modal is active, mutating requests fail.
        state.last_outcome = Some(CoreOutcome::RecoveryModalActive);
        return false;
    }
    if state.reload_discards_dirty {
        // AUD-RELOAD1-01: the chosen Reload's read is still in flight and will replace the
        // buffer, so an edit committed now would be silently discarded; refuse it instead.
        state.last_outcome = Some(CoreOutcome::Rejected(
            "reload read pending; edit refused".to_owned(),
        ));
        return false;
    }
    match state.exit_phase {
        ExitPhase::Editing => true,
        ExitPhase::ClosingClean => {
            state.last_outcome = Some(CoreOutcome::Rejected(
                "source must be held before acceptance during ClosingClean".to_owned(),
            ));
            false
        }
        ExitPhase::DirtyExit(_) => {
            state.last_outcome = Some(CoreOutcome::Rejected(
                "dirty-modal source admission awaits an accepted decision".to_owned(),
            ));
            false
        }
    }
}

/// ADR-037 / F-004-EVT-01: after a human-typed character committed, recognize
/// a completed eligible block-start delimiter in the prefix ending at the caret.
/// Text after the caret is permitted. An existing mode can also be retained
/// across further typed text in its block by `retain_typed_trigger`.
///
/// Edits nothing and leaves `last_outcome` alone. A stale document target, a
/// refused or absent commit, or an in-flight selection publication clears the
/// prior mode. A notification received during publication is not replayed when
/// the worker completes; recognition needs a notification after publication.
fn typed_input_committed(state: &mut EditorState, target: &SourceTarget, row: usize, col: usize) {
    use crate::input_trigger::{
        detect_trigger, is_inside_code_fence, TypedTriggerMode, MAX_TRIGGER_PREFIX_BYTES,
    };
    // A mode a human typed the previous character into survives further typed
    // characters in the same block; anything else (a different revision gap,
    // row, or an edit that touched the delimiter) drops it.
    let prior = state.typed_trigger.take();
    if state.document_key != Some(target.document_key)
        || state.selection_publication.is_some()
        || !matches!(state.last_outcome, Some(CoreOutcome::Committed(_)))
    {
        return;
    }
    let Some(line) = state.document.rope().line_to_string(row) else {
        return;
    };
    if col > MAX_TRIGGER_PREFIX_BYTES {
        retain_typed_trigger(state, prior, target, (row, col), &line);
        return;
    }
    let Some(prefix) = line.get(..col) else {
        return;
    };
    // Completed just now: the whole prefix IS the delimiter, so nothing
    // precedes it and the caret is right after its terminator.
    let Some(trigger) = detect_trigger(prefix).filter(|t| t.delimiter == prefix) else {
        retain_typed_trigger(state, prior, target, (row, col), &line);
        return;
    };
    let rope = state.document.rope();
    let above = (0..row).filter_map(|r| rope.line_to_string(r));
    let above: Vec<String> = above.collect();
    if is_inside_code_fence(above.iter().map(String::as_str)) {
        return;
    }
    state.typed_trigger = Some(TypedTriggerMode {
        document_key: target.document_key,
        revision: state.document.revision(),
        row,
        trigger,
    });
}

/// Carries the typed-input mode across one more TYPED character in the block it
/// converted. Retained only when the mode was current at the revision just
/// before this commit (so a paste, undo, redo or other edit in between has
/// already ended it), the caret is in the same row past the delimiter, and the
/// line still begins with that exact delimiter.
fn retain_typed_trigger(
    state: &mut EditorState,
    prior: Option<crate::input_trigger::TypedTriggerMode>,
    target: &SourceTarget,
    (row, col): (usize, usize),
    line: &str,
) {
    let Some(mut mode) = prior else {
        return;
    };
    let delimiter_len = mode.trigger.delimiter.len();
    let one_commit_ago = mode.revision.next() == state.document.revision();
    if one_commit_ago
        && mode.document_key == target.document_key
        && mode.row == row
        && line.starts_with(mode.trigger.delimiter.as_str())
        && col > delimiter_len
    {
        mode.revision = state.document.revision();
        state.typed_trigger = Some(mode);
    }
}

pub(crate) fn target_matches(state: &mut EditorState, target: &SourceTarget) -> bool {
    let path_matches = state.path_key.as_ref() == Some(&target.path_key)
        || (target.is_untitled() && state.path_key.is_none() && !state.path_detached)
        || (target.is_detached() && state.path_key.is_none() && state.path_detached);
    if state.document_key != Some(target.document_key) || !path_matches {
        state.last_outcome = Some(CoreOutcome::Rejected("stale command target".to_owned()));
        return false;
    }
    true
}

fn save_intent_matches(
    state: &mut EditorState,
    target: &SourceTarget,
    intent: UserIntentId,
) -> bool {
    if !target_matches(state, target) {
        return false;
    }
    if intent.document_key != target.document_key
        || intent.sequence == 0
        || intent.sequence <= state.last_save_intent_sequence
    {
        state.last_outcome = Some(CoreOutcome::Rejected("stale save intent".to_owned()));
        return false;
    }
    true
}

fn quit_requested(state: &mut EditorState) -> Vec<Effect> {
    if state.document_key.is_none() {
        return reject(state, "no document installed");
    }
    if state.is_conflict_modal_active() {
        return reject(state, "cannot quit while conflict modal is active");
    }
    if state.is_recovery_modal_active() {
        return reject(state, "cannot quit while recovery modal is active");
    }
    if state.selection_publication.is_some() {
        return reject(
            state,
            "accepted source publication must complete before quit",
        );
    }
    // The decision itself lives in `crate::exit` so the interactive editor
    // reaches the same answer from the same code (issue #107).
    let closes_clean = state.document.is_clean()
        && state.save_flight.is_none()
        && !state.reconcile_required
        && state.path_verified;
    state.exit_phase = crate::exit::quit_decision(closes_clean);
    Vec::new()
}

/// Reduce one already-accepted command. Source admission is in `IngressGate`.
#[allow(clippy::too_many_lines)]
pub fn reduce(state: &mut EditorState, command: AppCommand) -> Vec<Effect> {
    match command {
        AppCommand::OpenInstalled(loaded) => {
            let loaded = *loaded;
            if state.exit_phase != ExitPhase::Editing
                || state.is_conflict_modal_active()
                || state.is_recovery_modal_active()
            {
                return reject(
                    state,
                    "cannot replace document during close, dirty modal, conflict modal, or recovery modal",
                );
            }
            if state.save_flight.is_some()
                || state.reconcile_required
                || state.selection_publication.is_some()
            {
                return reject(state, "cannot replace document during unresolved write");
            }
            if state.document_key.is_some() && !state.document.is_clean() {
                return reject(
                    state,
                    "cannot replace dirty document without explicit resolution",
                );
            }
            if state
                .editor_instance_id
                .is_some_and(|id| id != loaded.document_key.editor_instance_id)
            {
                return reject(state, "foreign editor instance");
            }
            if loaded.document_key.open_generation <= state.last_open_generation
                || loaded.path_key.path_generation <= state.last_path_generation
                || loaded.document_key.open_generation == u64::MAX
                || loaded.path_key.path_generation == u64::MAX
            {
                return reject(
                    state,
                    "open and path generations must advance without exhaustion",
                );
            }
            state.editor_instance_id = Some(loaded.document_key.editor_instance_id);
            state.last_open_generation = loaded.document_key.open_generation;
            state.last_path_generation = loaded.path_key.path_generation;
            state.last_save_intent_sequence = 0;
            state.document = editxr_document::DocumentState::new(loaded.rope);
            // F-008-UBI-02: the bound identity (spec §18) rides every commit.
            state
                .document
                .set_workspace_id(state.workspace_id.clone().map(editxr_document::WorkspaceId));
            state.last_commit_workspace_id = None;
            state.anchors = loaded.anchors;
            state.ipc_anchor_ids.clear();
            state.agent_proposals.clear();
            state.document_key = Some(loaded.document_key);
            state.path_key = Some(loaded.path_key);
            state.disk_identity = Some(loaded.identity);
            state.disk_revision = Some(state.document.revision());
            state.read_only = loaded.read_only;
            state.path_verified = true;
            state.identity_check = None;
            state.save_flight = None;
            state.pending_save = false;
            state.pending_selection_restore = None;
            state.installed_selection = editxr_document::SelectionMetadata::Absent;
            state.selection_revision = state.document.revision();
            state.reconcile_required = false;
            state.pending_reload_identity = None;
            state.conflict_modal = None;
            state.recovery_modal = None;
            state.reload_discards_dirty = false;
            state.path_detached = false;
            state.detached_path = None;
            state.pending_reattach = false;
            state.effect_sequence = 0;
            state.exit_phase = ExitPhase::Editing;
            state.last_outcome = None;
            state.apply_size_degradation(loaded.identity.len);
            Vec::new()
        }
        source @ (AppCommand::SemanticEdit { .. }
        | AppCommand::SemanticUndo { .. }
        | AppCommand::SemanticRedo { .. }) => begin_with_anchor_rollback(state, source, None),
        AppCommand::TypedInputCommitted { target, row, col } => {
            typed_input_committed(state, &target, row, col);
            Vec::new()
        }
        AppCommand::TypedInputAbandoned { target } => {
            if state.document_key == Some(target.document_key) {
                state.typed_trigger = None;
            }
            Vec::new()
        }
        AppCommand::SaveRequested {
            target,
            user_intent_id,
        } => {
            if state.path_key.is_none() || state.is_detached() {
                state.save_as_modal = Some(SaveAsModal::new());
                return Vec::new();
            }
            if !save_intent_matches(state, &target, user_intent_id) {
                return Vec::new();
            }
            state.last_save_intent_sequence = user_intent_id.sequence;
            start_save(state)
        }
        AppCommand::QuitRequested => quit_requested(state),
        AppCommand::Shutdown(ShutdownReason::UserRequest) if state.document_key.is_some() => {
            quit_requested(state)
        }
        AppCommand::ModalChoice(choice) => {
            let ExitPhase::DirtyExit(substate) = state.exit_phase else {
                return reject(state, "modal choice without dirty-exit modal");
            };
            match crate::exit::apply_modal_choice(substate, choice) {
                crate::exit::DirtyExitStep::Phase(phase) => state.exit_phase = phase,
                crate::exit::DirtyExitStep::SaveThenClose => {
                    let effects = start_save(state);
                    if state.save_flight.is_some() {
                        state.exit_phase = ExitPhase::DirtyExit(DirtyExit::SaveExitPending);
                    } else if state.document.is_clean()
                        && state.path_verified
                        && !state.reconcile_required
                    {
                        state.exit_phase = ExitPhase::ClosingClean;
                    }
                    return effects;
                }
                crate::exit::DirtyExitStep::Invalid => {
                    return reject(state, "invalid dirty-exit transition")
                }
            }
            Vec::new()
        }
        AppCommand::ConflictChoice(choice) => {
            let Some(modal) = state.conflict_modal.take() else {
                return reject(state, "conflict choice without active conflict modal");
            };
            match choice {
                ConflictChoice::ViewDiff => {
                    state.conflict_modal = Some(modal);
                    state.last_outcome = Some(CoreOutcome::ConflictResolved(
                        ConflictResolution::DiffViewed,
                    ));
                    Vec::new()
                }
                ConflictChoice::Overwrite => {
                    let (Some(document_key), Some(path_key)) =
                        (state.document_key, state.path_key.clone())
                    else {
                        return reject(state, "cannot overwrite without document and path");
                    };
                    let Some(effect_id) = next_effect_id(state) else {
                        return reject(state, "effect sequence exhausted");
                    };
                    let snapshot_revision = state.document.revision();
                    let snapshot = state.document.rope().clone();
                    state.save_flight = Some(SaveFlight {
                        document_key,
                        path_key: path_key.clone(),
                        effect_id,
                        snapshot_revision,
                    });
                    state.last_outcome =
                        Some(CoreOutcome::ConflictResolved(ConflictResolution::Overwrite));
                    vec![Effect::WriteFile {
                        document_key,
                        path_key,
                        effect_id,
                        snapshot_revision,
                        expected: WriteExpectation::Existing(modal.disk_identity),
                        snapshot: Box::new(snapshot),
                    }]
                }
                ConflictChoice::Reload => {
                    state.pending_reload_identity = Some(modal.disk_identity);
                    state.path_verified = false;
                    state.reload_discards_dirty = true;
                    state.last_outcome =
                        Some(CoreOutcome::ConflictResolved(ConflictResolution::Reload));
                    vec![Effect::ReadFile(modal.path_key.canonical_path)]
                }
                ConflictChoice::SaveAsCopy(copy_path) => {
                    let snapshot = state.document.rope().clone();
                    state.last_outcome = Some(CoreOutcome::ConflictResolved(
                        ConflictResolution::SaveAsCopy(copy_path.clone()),
                    ));
                    vec![Effect::WriteCopy {
                        copy_path,
                        snapshot: Box::new(snapshot),
                    }]
                }
                ConflictChoice::Keep | ConflictChoice::Cancel => {
                    state.last_outcome =
                        Some(CoreOutcome::ConflictResolved(ConflictResolution::Dismissed));
                    Vec::new()
                }
            }
        }
        AppCommand::SaveAsChoice(choice) => {
            let Some(modal) = state.save_as_modal.take() else {
                return reject(state, "SaveAsChoice without active SaveAsModal");
            };
            match choice {
                SaveAsChoice::Cancel => Vec::new(),
                SaveAsChoice::Confirm(dest) => {
                    if dest.as_os_str().is_empty() {
                        state.save_as_modal = Some(modal);
                        return reject(state, "destination path cannot be empty");
                    }
                    state.last_path_generation = state.last_path_generation.saturating_add(1);
                    let path_key = PathKey {
                        canonical_path: dest.clone(),
                        path_generation: state.last_path_generation,
                    };
                    let path_changed = state
                        .path_key
                        .as_ref()
                        .is_none_or(|current| current.canonical_path != dest);
                    state.path_key = Some(path_key);
                    state.path_verified = true;
                    start_save_as(state, path_changed)
                }
            }
        }
        AppCommand::RecoveryFound(discovery) => {
            let disk_status = match discovery.current_disk_identity {
                None => RecoveryDiskMatch::DiskMissing,
                Some(current) if current == discovery.base_disk_identity => {
                    RecoveryDiskMatch::DiskUnchanged
                }
                Some(_) => RecoveryDiskMatch::DiskChangedSinceCrash,
            };
            state.recovery_modal = Some(RecoveryModal {
                canonical_path: discovery.canonical_path,
                recovered_revision: discovery.recovered_revision,
                disk_status,
                record_path: discovery.record_path,
                recovered_content: discovery.recovered_content,
                disk_content: discovery.disk_content,
            });
            state.last_outcome = Some(CoreOutcome::RecoveryPromptPresented(disk_status));
            Vec::new()
        }
        AppCommand::RecoveryCorrupted {
            record_path,
            reason,
        } => {
            state.recovery_modal = None;
            state.last_outcome = Some(CoreOutcome::RecoveryDiagnostic {
                record_path,
                reason,
            });
            Vec::new()
        }
        AppCommand::RecoverySchemaIncompatible {
            record_path,
            schema_version,
            reason,
        } => {
            state.recovery_modal = None;
            state.last_outcome = Some(CoreOutcome::RecoveryDiagnostic {
                record_path,
                reason: format!("schema version {schema_version}: {reason}"),
            });
            Vec::new()
        }
        AppCommand::RecoveryChoice(choice) => {
            let Some(modal) = state.recovery_modal.take() else {
                return reject(state, "recovery choice without active recovery modal");
            };
            match choice {
                RecoveryChoice::Recover => {
                    if state
                        .path_key
                        .as_ref()
                        .is_none_or(|key| key.canonical_path != modal.canonical_path)
                    {
                        return reject(state, "recovery record belongs to a different file");
                    }
                    if let Ok(rope) = editxr_document::DocumentRope::from_bytes(
                        modal.recovered_content.as_bytes(),
                    ) {
                        let base_saved_rev = state
                            .disk_revision
                            .unwrap_or(editxr_document::BufferRevision::INITIAL);
                        match state.document.restore_recovery(
                            rope,
                            modal.recovered_revision,
                            base_saved_rev,
                        ) {
                            Ok(()) => {
                                state.last_outcome = Some(CoreOutcome::RecoveryResolved(
                                    RecoveryResolution::Recovered(modal.recovered_revision),
                                ));
                            }
                            Err(error) => {
                                state.last_outcome = Some(CoreOutcome::RecoveryDiagnostic {
                                    record_path: modal.record_path,
                                    reason: format!("recovery refused: {error}"),
                                });
                            }
                        }
                    } else {
                        state.last_outcome = Some(CoreOutcome::RecoveryDiagnostic {
                            record_path: modal.record_path,
                            reason: "recovered bytes cannot decode as valid document rope".into(),
                        });
                    }
                    Vec::new()
                }
                RecoveryChoice::Discard => {
                    state.last_outcome =
                        Some(CoreOutcome::RecoveryResolved(RecoveryResolution::Discarded));
                    vec![Effect::DeleteRecoveryRecord(modal.record_path)]
                }
                RecoveryChoice::ViewDiff => {
                    state.last_outcome = Some(CoreOutcome::RecoveryResolved(
                        RecoveryResolution::DiffViewed,
                    ));
                    state.recovery_modal = Some(modal);
                    Vec::new()
                }
            }
        }
        AppCommand::CleanCloseAborted { document_key } => {
            if state.document_key == Some(document_key)
                && state.exit_phase == ExitPhase::ClosingClean
            {
                state.exit_phase = ExitPhase::Editing;
                Vec::new()
            } else {
                reject(state, "clean-close abort has stale identity or phase")
            }
        }
        AppCommand::Worker(WorkerResult::FileWritten {
            document_key,
            path_key,
            effect_id,
            snapshot_revision,
            outcome,
        }) => finish_write(
            state,
            document_key,
            &path_key,
            effect_id,
            snapshot_revision,
            outcome,
        ),
        AppCommand::Worker(WorkerResult::GraphicsReadCompleted {
            document_key,
            request_id: _,
        }) => {
            if state.document_key == Some(document_key) {
                Vec::new()
            } else {
                reject(
                    state,
                    "graphics read completion has stale document identity",
                )
            }
        }
        AppCommand::Worker(WorkerResult::DiskIdentityRead {
            document_key,
            path_key,
            effect_id,
            result,
        }) => finish_identity_read(state, document_key, &path_key, effect_id, result),
        AppCommand::Worker(WorkerResult::SelectionRepaired { target, result }) => {
            crate::selection_publication::complete(state, &target, result)
        }
        AppCommand::Worker(WorkerResult::GitRefreshed { state: new_git }) => {
            state.git = *new_git;
            if state.workspace_id.is_none() && state.git.workspace_id.is_some() {
                state.workspace_id = state.git.workspace_id.clone();
            }
            state.last_outcome = Some(CoreOutcome::GitRefreshed(Box::new(state.git.clone())));
            Vec::new()
        }
        AppCommand::Worker(WorkerResult::GitQueryFailed { reason }) => {
            state.last_outcome = Some(CoreOutcome::GitQueryFailed(reason));
            Vec::new()
        }
        AppCommand::RefreshGit => {
            if let Some(path_key) = &state.path_key {
                vec![Effect::QueryGit(path_key.canonical_path.clone())]
            } else {
                Vec::new()
            }
        }
        AppCommand::Input(InputEvent::Resize { columns, rows }) => {
            state.terminal.columns = columns;
            state.terminal.rows = rows;
            Vec::new()
        }
        AppCommand::Rpc(envelope) => match envelope.request {
            RpcRequest::ShutdownService => vec![Effect::SendRpc {
                client_id: envelope.client_id,
                request_id: envelope.request_id,
                body: "{\"status\":\"shutdown\"}".into(),
            }],
            RpcRequest::ServiceRead {
                operation,
                workspace_id,
                expected_revision,
            } => {
                let body = service_read(
                    state,
                    &operation,
                    workspace_id.as_deref(),
                    expected_revision,
                );
                vec![Effect::SendRpc {
                    client_id: envelope.client_id,
                    request_id: envelope.request_id,
                    body,
                }]
            }
            RpcRequest::EditorInfo => vec![Effect::SendRpc {
                client_id: envelope.client_id,
                request_id: envelope.request_id,
                body: crate::outline::editor_info_json(
                    state.document.revision().get(),
                    state.workspace_id().unwrap_or("default"),
                    !state.document.is_clean(),
                    state
                        .path_key
                        .as_ref()
                        .map(|key| key.canonical_path.to_string_lossy()),
                ),
            }],
            RpcRequest::DocumentOutline => {
                // F-048: large-file mode disables full-document MCP reads.
                if !state.are_full_mcp_reads_enabled() {
                    return vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: FULL_MCP_READS_DISABLED_JSON.to_string(),
                    }];
                }
                vec![Effect::SendRpc {
                    client_id: envelope.client_id,
                    request_id: envelope.request_id,
                    body: crate::outline::outline_json(
                        state.workspace_id().unwrap_or("default"),
                        state.document.revision().get(),
                        state.document.rope(),
                    ),
                }]
            }
            RpcRequest::DocumentGetBlock { block_id } => {
                // F-048: large-file mode disables full-document MCP reads.
                if !state.are_full_mcp_reads_enabled() {
                    return vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: FULL_MCP_READS_DISABLED_JSON.to_string(),
                    }];
                }
                if crate::outline::block_content_byte_len(state.document.rope(), &block_id)
                    .is_some_and(|bytes| bytes > crate::outline::MAX_BLOCK_CONTENT_BYTES)
                {
                    return vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: "{\"error\":{\"code\":1006,\"message\":\"document.get_block content exceeds the 65536-byte limit\"}}"
                            .to_string(),
                    }];
                }
                // A prepared publication captures the anchor-store identity.
                // Do not mint or evict anchors until its repair has published;
                // otherwise a read could stale the pending edit token.
                if state.selection_publication.is_some() {
                    return vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: "{\"error\":{\"code\":1005,\"message\":\"selection publication pending\"}}"
                            .to_string(),
                    }];
                }
                let revision = state.document.revision().get();
                let anchor_id = state
                    .document_key
                    .map(|key| crate::ipc_block_anchor_id(key, revision, &block_id));
                let body = crate::outline::block_json(
                    state.workspace_id().unwrap_or("default"),
                    revision,
                    state.document.rope(),
                    &block_id,
                    anchor_id.as_deref(),
                )
                .map_or_else(
                    || {
                        "{\"error\":{\"code\":1004,\"message\":\"INVALID_ANCHOR: stable block not found\"}}"
                            .to_string()
                    },
                    |(body, byte_offset)| {
                        if let Some(anchor_id) = anchor_id.as_deref() {
                            crate::register_ipc_block_anchor(state, anchor_id, byte_offset);
                        }
                        body
                    },
                );
                vec![Effect::SendRpc {
                    client_id: envelope.client_id,
                    request_id: envelope.request_id,
                    body,
                }]
            }
            // The app IPC host intercepts this read and invokes editxr-ipc's
            // ContextBroker against the live EditorState. Keep a defensive
            // reducer response for internal producers that bypass that adapter.
            RpcRequest::DocumentChangesSince { .. } | RpcRequest::DocumentNeighborhood { .. } => {
                vec![Effect::SendRpc {
                    client_id: envelope.client_id,
                    request_id: envelope.request_id,
                    body: "{\"error\":{\"code\":1005,\"message\":\"brokerage request requires the IPC service adapter\"}}"
                        .to_string(),
                }]
            }
            RpcRequest::GitStatus => vec![Effect::SendRpc {
                client_id: envelope.client_id,
                request_id: envelope.request_id,
                body: crate::outline::git_status_json(&state.git),
            }],
            // Session intent arbitration belongs to the host; an embedding that
            // bypasses it receives a refusal rather than changing source.
            RpcRequest::ClaimIntent { .. } => vec![Effect::SendRpc {
                client_id: envelope.client_id,
                request_id: envelope.request_id,
                body: "{\"error\":{\"code\":-32601,\"message\":\"Intent host unavailable\"}}"
                    .into(),
            }],
            RpcRequest::SubmitProposal {
                transaction,
                workspace_id,
            } => crate::proposal_submit::submit(
                state,
                &envelope.client_id,
                &envelope.request_id,
                workspace_id,
                *transaction,
            ),
            RpcRequest::ApplyTransaction {
                transaction,
                workspace_id,
                expected_revision,
            } => {
                if let (Some(expected_ws), Some(actual_ws)) = (&state.workspace_id, &workspace_id) {
                    if expected_ws != actual_ws {
                        state.last_outcome = Some(CoreOutcome::WorkspaceMismatch {
                            expected: expected_ws.clone(),
                            actual: actual_ws.clone(),
                        });
                        return vec![Effect::SendRpc {
                            client_id: envelope.client_id,
                            request_id: envelope.request_id,
                            body: "{\"error\":{\"code\":1002,\"message\":\"WORKSPACE_MISMATCH\"}}"
                                .to_string(),
                        }];
                    }
                }
                let current_rev = state.document.revision();
                if let Some(exp_rev) = expected_revision {
                    if exp_rev != current_rev {
                        state.last_outcome = Some(CoreOutcome::RevisionConflict {
                            expected: exp_rev,
                            actual: current_rev,
                        });
                        return vec![Effect::SendRpc {
                            client_id: envelope.client_id,
                            request_id: envelope.request_id,
                            body: format!(
                                "{{\"error\":{{\"code\":1001,\"message\":\"REVISION_CONFLICT\",\"actual_revision\":{}}}}}",
                                current_rev.get()
                            ),
                        }];
                    }
                }
                if state.is_conflict_modal_active() {
                    state.last_outcome = Some(CoreOutcome::ConflictModalActive);
                    vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: "{\"error\":{\"code\":1005,\"message\":\"conflict modal active\"}}"
                            .to_string(),
                    }]
                } else if state.is_recovery_modal_active() {
                    state.last_outcome = Some(CoreOutcome::RecoveryModalActive);
                    vec![Effect::SendRpc {
                        client_id: envelope.client_id,
                        request_id: envelope.request_id,
                        body: "{\"error\":{\"code\":1005,\"message\":\"recovery modal active\"}}"
                            .to_string(),
                    }]
                } else {
                    crate::rpc_apply::apply(
                        state,
                        envelope.client_id,
                        envelope.request_id,
                        *transaction,
                    )
                }
            }
            RpcRequest::WebOffsetEdit {
                capability,
                expected_document_key,
                expected_generation,
                base_revision,
                changes,
                label,
            } => crate::web_edit::handle_offset_edit(
                state,
                envelope.client_id,
                envelope.request_id,
                capability,
                expected_document_key,
                expected_generation,
                base_revision,
                &changes,
                label,
            ),
            RpcRequest::WebSnapshot {
                capability,
                expected_document_key,
                expected_generation,
            } => crate::web_edit::handle_snapshot(
                state,
                envelope.client_id,
                envelope.request_id,
                capability,
                expected_document_key,
                expected_generation,
            ),
            RpcRequest::WebCommand {
                capability,
                expected_document_key,
                expected_generation,
                base_revision,
                name,
            } => crate::web_edit::handle_command(
                state,
                envelope.client_id,
                envelope.request_id,
                capability,
                expected_document_key,
                expected_generation,
                base_revision,
                name,
            ),
        },
        AppCommand::Input(InputEvent::Mouse(mouse)) => {
            match mouse {
                crate::command::MouseInput::CursorPosition { row, col } => {
                    let doc_row = document_row(state, row);
                    state.terminal.cursor_row = doc_row;
                    state.terminal.cursor_col = col;
                    state.terminal.selection_anchor_row = None;
                    state.terminal.selection_anchor_col = None;
                }
                crate::command::MouseInput::SelectionRange {
                    start_row,
                    start_col,
                    end_row,
                    end_col,
                } => {
                    let anchor_row = document_row(state, start_row);
                    let end_doc_row = document_row(state, end_row);
                    state.terminal.selection_anchor_row = Some(anchor_row);
                    state.terminal.selection_anchor_col = Some(start_col);
                    state.terminal.cursor_row = end_doc_row;
                    state.terminal.cursor_col = end_col;
                }
                crate::command::MouseInput::ViewportScroll { lines } => {
                    if lines < 0 {
                        let abs_lines = lines.unsigned_abs();
                        state.terminal.scroll_offset =
                            state.terminal.scroll_offset.saturating_sub(abs_lines);
                    } else {
                        state.terminal.scroll_offset = state
                            .terminal
                            .scroll_offset
                            .saturating_add(lines.unsigned_abs());
                    }
                }
                crate::command::MouseInput::InsertImage { .. } => {}
                crate::command::MouseInput::RightClick { row, col } => {
                    if state.exit_phase != ExitPhase::Editing
                        || state.is_conflict_modal_active()
                        || state.is_recovery_modal_active()
                    {
                        // Modal with higher priority is active (F-010-STA-01)
                        return Vec::new();
                    }
                    let doc_row = document_row(state, row);
                    let raw_bytes = state.document.rope().to_bytes();
                    let text = String::from_utf8_lossy(&raw_bytes);
                    let context = crate::context_menu::resolve_semantic_context_at(&text, doc_row);
                    let vp = (state.terminal.columns, state.terminal.rows);
                    if let Ok(menu) = crate::context_menu::ContextMenu::open(
                        (row, col),
                        context,
                        crate::frame::CellTarget::Source,
                        vp,
                        state.document.revision(),
                        state.document.revision(),
                        false,
                    ) {
                        state.context_menu = Some(menu);
                    }
                }
            }
            clamp_terminal_state(state);
            Vec::new()
        }
        AppCommand::Input(InputEvent::Key(key)) => {
            if state.is_recovery_modal_active() {
                match key.to_ascii_lowercase().as_str() {
                    "r" => {
                        return reduce(state, AppCommand::RecoveryChoice(RecoveryChoice::Recover))
                    }
                    "d" => {
                        return reduce(state, AppCommand::RecoveryChoice(RecoveryChoice::Discard))
                    }
                    "v" => {
                        return reduce(state, AppCommand::RecoveryChoice(RecoveryChoice::ViewDiff))
                    }
                    _ => return Vec::new(),
                }
            }
            if state.is_conflict_modal_active() {
                match key.to_ascii_lowercase().as_str() {
                    "k" => return reduce(state, AppCommand::ConflictChoice(ConflictChoice::Keep)),
                    "d" => {
                        return reduce(state, AppCommand::ConflictChoice(ConflictChoice::ViewDiff))
                    }
                    "o" => {
                        return reduce(state, AppCommand::ConflictChoice(ConflictChoice::Overwrite))
                    }
                    "r" => {
                        return reduce(state, AppCommand::ConflictChoice(ConflictChoice::Reload))
                    }
                    "s" => {
                        let copy_path = state.path_key.as_ref().map_or_else(
                            || std::path::PathBuf::from("conflict-copy.md"),
                            |pk| {
                                let mut p = pk.canonical_path.clone();
                                let stem =
                                    p.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
                                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("md");
                                p.set_file_name(format!("{stem}.copy.{ext}"));
                                p
                            },
                        );
                        return reduce(
                            state,
                            AppCommand::ConflictChoice(ConflictChoice::SaveAsCopy(copy_path)),
                        );
                    }
                    "esc" => {
                        return reduce(state, AppCommand::ConflictChoice(ConflictChoice::Cancel))
                    }
                    _ => return Vec::new(),
                }
            }
            if state.is_save_as_modal_active() {
                // Delegated to crate::save_as so the reducer and the interactive
                // editor cannot disagree about what a key means inside this prompt.
                // The arm here used to handle `esc` and nothing else, so a typed
                // destination had no reducer-side meaning at all.
                let typed = state
                    .save_as_modal
                    .as_ref()
                    .and_then(|modal| modal.destination.as_ref())
                    .map(|dest| dest.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match crate::save_as::prompt_step_for_key(&key.to_ascii_lowercase(), &typed) {
                    crate::save_as::SaveAsStep::Cancel => {
                        return reduce(state, AppCommand::SaveAsChoice(SaveAsChoice::Cancel))
                    }
                    crate::save_as::SaveAsStep::Confirm => {
                        return reduce(
                            state,
                            AppCommand::SaveAsChoice(SaveAsChoice::Confirm(typed.into())),
                        )
                    }
                    crate::save_as::SaveAsStep::Edit(next) => {
                        if let Some(modal) = state.save_as_modal.as_mut() {
                            modal.destination = Some(next.into());
                        }
                        return Vec::new();
                    }
                    crate::save_as::SaveAsStep::Ignore => return Vec::new(),
                }
            }
            // A dirty-exit modal owns the keyboard while it is up. Without this
            // the modal could be raised but never answered by a keypress, and
            // keys would leak through to cursor movement behind it.
            if let ExitPhase::DirtyExit(substate) = state.exit_phase {
                let Some(choice) =
                    crate::exit::modal_choice_for_key(substate, &key.to_ascii_lowercase())
                else {
                    return Vec::new();
                };
                return reduce(state, AppCommand::ModalChoice(choice));
            }
            match key.to_ascii_lowercase().as_str() {
                "ctrl+s" => {
                    if state.path_key.is_none() || state.is_detached() {
                        state.save_as_modal = Some(SaveAsModal::new());
                        return Vec::new();
                    }
                    return start_save(state);
                }
                "ctrl+q" => {
                    return quit_requested(state);
                }
                _ => {}
            }
            // F-035, spec line 7624: which key opens Save As is `save_as.rs`'s
            // decision, so it is asked with the key the user actually pressed.
            //
            // This used to be a `"ctrl+shift+s"` arm in the match above that
            // then asked the table about the literal `"ctrl+shift+s"` and
            // discarded the answer except as a boolean. The arm had already
            // matched the key, so the table was consulted about a constant
            // and could not fail: if the spec moved the key, the arm would
            // be wrong and the consultation would still return `Some`. That
            // is the shape of using a shared table without the substance,
            // and it is the defect `crew/DESIGN-editxr-108-reducer` recorded
            // as `save_as.rs` being only half-shared.
            if crate::save_as::save_as_intent_for_key(key.to_ascii_lowercase().as_str())
                == Some(crate::save_as::SaveAsIntent::Open)
            {
                state.save_as_modal = Some(SaveAsModal::new());
                return Vec::new();
            }
            if state.is_read_only() {
                match key.as_str() {
                    "up" | "down" | "left" | "right" | "shift+up" | "shift+down" | "shift+left"
                    | "shift+right" | "pageup" | "pagedown" | "esc" => {}
                    _ => {
                        state.last_outcome = Some(CoreOutcome::ReadOnlyDenied);
                        return Vec::new();
                    }
                }
            }
            // History keys (F-008). The table is shared with the interactive editor
            // (crate::history) so the two keymaps cannot drift on which key means
            // what. Placed after the read-only gate above because undo and redo are
            // new commits, so a read-only document must refuse them like any edit.
            if let Some(intent) = crate::history::history_intent_for_key(&key.to_ascii_lowercase())
            {
                let (Some(document_key), Some(path_key)) =
                    (state.document_key, state.path_key.clone())
                else {
                    return Vec::new();
                };
                let target = SourceTarget {
                    document_key,
                    path_key,
                };
                return match intent {
                    crate::history::HistoryIntent::Undo => {
                        reduce(state, AppCommand::SemanticUndo { target })
                    }
                    crate::history::HistoryIntent::Redo => {
                        reduce(state, AppCommand::SemanticRedo { target })
                    }
                };
            }
            if let Some(menu) = &mut state.context_menu {
                match key.as_str() {
                    "up" => {
                        menu.select_prev();
                        return Vec::new();
                    }
                    "down" => {
                        menu.select_next();
                        return Vec::new();
                    }
                    "esc" => {
                        state.context_menu = None;
                        return Vec::new();
                    }
                    "enter" => {
                        if let Some(action) = menu.execute_selected() {
                            let context = menu.context.clone();
                            state.context_menu = None;
                            if let Some(tx) = crate::context_menu::build_semantic_transaction(
                                &state.document,
                                &mut state.anchors,
                                &action,
                                &context,
                            ) {
                                if let Ok(prepared) = state
                                    .document
                                    .prepare_forward_publication(&tx, &state.anchors)
                                {
                                    if let Ok(outcome) = state
                                        .document
                                        .finalize_publication(prepared, &mut state.anchors)
                                    {
                                        state.last_outcome =
                                            Some(CoreOutcome::Committed(outcome.commit.revision));
                                    }
                                }
                            }
                        } else {
                            state.context_menu = None;
                        }
                        return Vec::new();
                    }
                    _ => {
                        state.context_menu = None;
                    }
                }
            }
            match key.as_str() {
                "up" => {
                    state.terminal.cursor_row = state.terminal.cursor_row.saturating_sub(1);
                    state.terminal.selection_anchor_row = None;
                    state.terminal.selection_anchor_col = None;
                }
                "down" => {
                    state.terminal.cursor_row = state.terminal.cursor_row.saturating_add(1);
                    state.terminal.selection_anchor_row = None;
                    state.terminal.selection_anchor_col = None;
                }
                "left" => {
                    state.terminal.cursor_col = state.terminal.cursor_col.saturating_sub(1);
                    state.terminal.selection_anchor_row = None;
                    state.terminal.selection_anchor_col = None;
                }
                "right" => {
                    state.terminal.cursor_col = state.terminal.cursor_col.saturating_add(1);
                    state.terminal.selection_anchor_row = None;
                    state.terminal.selection_anchor_col = None;
                }
                "shift+up" => {
                    if state.terminal.selection_anchor_row.is_none() {
                        state.terminal.selection_anchor_row = Some(state.terminal.cursor_row);
                        state.terminal.selection_anchor_col = Some(state.terminal.cursor_col);
                    }
                    state.terminal.cursor_row = state.terminal.cursor_row.saturating_sub(1);
                }
                "shift+down" => {
                    if state.terminal.selection_anchor_row.is_none() {
                        state.terminal.selection_anchor_row = Some(state.terminal.cursor_row);
                        state.terminal.selection_anchor_col = Some(state.terminal.cursor_col);
                    }
                    state.terminal.cursor_row = state.terminal.cursor_row.saturating_add(1);
                }
                "shift+left" => {
                    if state.terminal.selection_anchor_row.is_none() {
                        state.terminal.selection_anchor_row = Some(state.terminal.cursor_row);
                        state.terminal.selection_anchor_col = Some(state.terminal.cursor_col);
                    }
                    state.terminal.cursor_col = state.terminal.cursor_col.saturating_sub(1);
                }
                "shift+right" => {
                    if state.terminal.selection_anchor_row.is_none() {
                        state.terminal.selection_anchor_row = Some(state.terminal.cursor_row);
                        state.terminal.selection_anchor_col = Some(state.terminal.cursor_col);
                    }
                    state.terminal.cursor_col = state.terminal.cursor_col.saturating_add(1);
                }
                "pageup" => {
                    let page_size = state.terminal.rows.saturating_sub(2).max(1) as usize;
                    state.terminal.scroll_offset =
                        state.terminal.scroll_offset.saturating_sub(page_size);
                }
                "pagedown" => {
                    let page_size = state.terminal.rows.saturating_sub(2).max(1) as usize;
                    state.terminal.scroll_offset =
                        state.terminal.scroll_offset.saturating_add(page_size);
                }
                _ => return reject(state, "key decoding awaits terminal loop"),
            }
            clamp_terminal_state(state);
            Vec::new()
        }
        // ADR-036: the interactive editor applies a paste as one transaction,
        // exactly as it applies typed text; this reducer does neither.
        AppCommand::Input(InputEvent::Paste(_)) => {
            reject(state, "paste is applied by the editor (ADR-036)")
        }
        AppCommand::FileSystem(event) => {
            let path = match &event {
                crate::command::FsEvent::Modified(p) | crate::command::FsEvent::Removed(p) => p,
            };
            // F-016-EVT-01: When HEAD/worktree metadata changes, refresh git state.
            let is_git_meta = path.components().any(|c| {
                let s = c.as_os_str().to_string_lossy();
                s == ".git" || s == "HEAD" || s == "refs" || s == "worktrees"
            });
            if is_git_meta {
                if let Some(path_key) = &state.path_key {
                    return vec![Effect::QueryGit(path_key.canonical_path.clone())];
                }
            }
            let recreate_of_detached = state.path_detached
                && state.detached_path.as_ref() == Some(path)
                && matches!(event, crate::command::FsEvent::Modified(_));
            if recreate_of_detached
                && (state.identity_check.is_some()
                    || state.save_flight.is_some()
                    || state.path_key.is_some())
            {
                // The watcher emits each change once, so remember it; the app
                // replays it when the in-flight work has cleared.
                state.pending_reattach = true;
                return Vec::new();
            }
            if recreate_of_detached {
                state.pending_reattach = false;
                // F-044: the file reappeared. Reattach WITHOUT a baseline: the
                // identity read below finds `disk_identity == None`, so a
                // clean buffer reloads and a dirty buffer raises the conflict
                // modal. The recreated identity is never adopted as the saved
                // baseline, so Save cannot overwrite external content.
                state.path_detached = false;
                state.detached_path = None;
                state.last_path_generation = state.last_path_generation.saturating_add(1);
                state.path_key = Some(PathKey {
                    canonical_path: path.clone(),
                    path_generation: state.last_path_generation,
                });
                return schedule_identity_check(state);
            }
            let Some(path_key) = &state.path_key else {
                return Vec::new();
            };
            if &path_key.canonical_path != path {
                return Vec::new();
            }
            // F-013-STA-01: Coalesce duplicate watcher events while identity check is active.
            if state.identity_check.is_some() {
                return Vec::new();
            }
            // F-013-UNW-01: Never destroy active buffer based on watcher hint alone (INV-010).
            schedule_identity_check(state)
        }
        AppCommand::Worker(WorkerResult::FileRead { path, result }) => {
            let Some(path_key) = &state.path_key else {
                return Vec::new();
            };
            if path_key.canonical_path != path {
                return Vec::new();
            }
            let discard_dirty = state.reload_discards_dirty;
            state.reload_discards_dirty = false;
            match result {
                Ok(content) => {
                    if !state.document.is_clean() && !discard_dirty {
                        state.reconcile_required = true;
                        state.path_verified = false;
                        state.pending_reload_identity = None;
                        state.last_outcome =
                            Some(CoreOutcome::ReconcileRequired(DiskIoFailure::new(
                                DiskIoStage::IdentityRead,
                                "buffer became dirty while clean reload was in flight",
                            )));
                        return Vec::new();
                    }
                    let Ok(new_rope) =
                        editxr_document::DocumentRope::from_bytes(content.as_bytes())
                    else {
                        state.reconcile_required = true;
                        state.path_verified = false;
                        state.pending_reload_identity = None;
                        state.last_outcome =
                            Some(CoreOutcome::ReconcileRequired(DiskIoFailure::new(
                                DiskIoStage::SnapshotSerialization,
                                "reloaded file bytes are invalid UTF-8 or rejected encoding",
                            )));
                        return Vec::new();
                    };
                    preserve_focus_after_reload(state, &new_rope);
                    let new_rev = state.document.reload(new_rope);
                    // The reload discards history; the last commit's record is gone with it.
                    state.last_commit_workspace_id = None;
                    if let Some(new_id) = state.pending_reload_identity.take() {
                        state.disk_identity = Some(new_id);
                    }
                    state.disk_revision = Some(new_rev);
                    state.path_verified = true;
                    state.reconcile_required = false;
                    state.selection_revision = new_rev;
                    state.last_outcome = Some(CoreOutcome::Reloaded(new_rev));
                    clamp_terminal_state(state);
                    Vec::new()
                }
                Err(err) => {
                    // F-013-UNW-01: File disappeared transiently or read failed; do not destroy active buffer.
                    state.reconcile_required = true;
                    state.path_verified = false;
                    state.pending_reload_identity = None;
                    state.last_outcome = Some(CoreOutcome::ReconcileRequired(DiskIoFailure::new(
                        DiskIoStage::IdentityRead,
                        err,
                    )));
                    Vec::new()
                }
            }
        }
        AppCommand::Tick(_) => Vec::new(),
        AppCommand::Shutdown(reason) => {
            state.shutting_down = true;
            if matches!(reason, ShutdownReason::Fatal(_)) {
                Vec::new()
            } else {
                vec![Effect::PersistRecovery]
            }
        }
    }
}

fn begin_with_anchor_rollback(
    state: &mut EditorState,
    source: AppCommand,
    arrival_order: Option<u64>,
) -> Vec<Effect> {
    let anchors_before = state.anchors.clone();
    let effects = crate::selection_publication::begin(state, source, arrival_order);
    if !matches!(state.last_outcome, Some(CoreOutcome::Committed(_)))
        && state.selection_publication.is_none()
    {
        state.anchors = anchors_before;
    }
    effects
}

/// Reduce one FIFO entry with the admission order assigned by `IngressGate`.
pub(crate) fn reduce_admitted(
    state: &mut EditorState,
    command: AppCommand,
    arrival_order: u64,
) -> Vec<Effect> {
    match command {
        source @ (AppCommand::SemanticEdit { .. }
        | AppCommand::SemanticUndo { .. }
        | AppCommand::SemanticRedo { .. }) => {
            begin_with_anchor_rollback(state, source, Some(arrival_order))
        }
        other => reduce(state, other),
    }
}

/// Normalize a set of cursor/selection byte ranges into ascending, non-overlapping,
/// deduplicated ranges (`R935-MCUR-01`, `R935-MCUR-02`).
///
/// Upper bound on normalized multi-cursor ranges per semantic edit batch.
pub const MAX_MULTI_CURSOR_RANGES: usize = 256;

/// # Errors
///
/// Returns [`MultiCursorError::EmptyCursors`] when `ranges` is empty or
/// [`MultiCursorError::InvertedRange`] when any range has `start > end`.
pub fn normalize_multi_cursor_ranges(
    ranges: &[CursorByteRange],
) -> Result<Vec<CursorByteRange>, MultiCursorError> {
    if ranges.is_empty() {
        return Err(MultiCursorError::EmptyCursors);
    }
    for (index, range) in ranges.iter().copied().enumerate() {
        if range.start > range.end {
            return Err(MultiCursorError::InvertedRange {
                index,
                start: range.start,
                end: range.end,
            });
        }
    }
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let max_ranges = sorted.len().min(MAX_MULTI_CURSOR_RANGES);
    let mut merged: Vec<CursorByteRange> = Vec::with_capacity(max_ranges);
    for next in sorted {
        if let Some(last) = merged.last_mut() {
            if next.start < last.end
                || next.start == last.start
                || (next.start == last.end && next.is_empty())
            {
                last.end = last.end.max(next.end);
                continue;
            }
        }
        if merged.len() < max_ranges {
            merged.push(next);
        }
    }
    Ok(merged)
}

/// Validate every cursor range against `rope`'s UTF-8 character boundaries and
/// byte length before normalizing (`R935-MCUR-01`, `R935-MCUR-03`).
///
/// # Errors
///
/// Returns [`MultiCursorError`] when `ranges` is empty, inverted, or any bound
/// falls past `rope.len_bytes()` or inside a multi-byte UTF-8 scalar.
pub fn validate_multi_cursor_ranges(
    rope: &editxr_document::DocumentRope,
    ranges: &[CursorByteRange],
) -> Result<Vec<CursorByteRange>, MultiCursorError> {
    if ranges.is_empty() {
        return Err(MultiCursorError::EmptyCursors);
    }
    let len_bytes = rope.len_bytes();
    for (index, range) in ranges.iter().copied().enumerate() {
        if range.start > range.end {
            return Err(MultiCursorError::InvertedRange {
                index,
                start: range.start,
                end: range.end,
            });
        }
        if range.start > len_bytes || !rope.is_char_boundary(range.start) {
            return Err(MultiCursorError::InvalidBoundary {
                index,
                offset: range.start,
                len_bytes,
            });
        }
        if range.end > len_bytes || !rope.is_char_boundary(range.end) {
            return Err(MultiCursorError::InvalidBoundary {
                index,
                offset: range.end,
                len_bytes,
            });
        }
    }
    normalize_multi_cursor_ranges(ranges)
}

/// Build one atomic `AppCommand::SemanticEdit` for a multi-cursor typing or
/// deletion operation (`R935-MCUR-02`).
///
/// Operations and anchors are emitted in descending byte-offset order from the
/// normalized ascending ranges so higher offsets are listed first in the single
/// semantic transaction.
///
/// # Errors
///
/// Returns [`MultiCursorError`] if `ranges` fails normalization.
pub fn build_multi_cursor_semantic_edit(
    target: SourceTarget,
    base_revision: editxr_document::BufferRevision,
    ranges: &[CursorByteRange],
    text: &str,
    tag: &str,
) -> Result<(AppCommand, Vec<CursorByteRange>), MultiCursorError> {
    use editxr_document::{
        Affinity, Anchor, AnchorRange, AnchorRef, EditOp, MutationOrigin, Transaction,
        TransactionId, TransactionMetadata,
    };

    let normalized = normalize_multi_cursor_ranges(ranges)?;
    let max_ops = normalized.len().min(MAX_MULTI_CURSOR_RANGES);
    let max_anchors = max_ops * 2;
    let mut anchors = Vec::with_capacity(max_anchors);
    let mut ops = Vec::with_capacity(max_ops);
    let rev_num = base_revision.get();

    for (idx, range) in normalized.iter().copied().enumerate().rev() {
        if range.is_empty() && anchors.len() < max_anchors && ops.len() < max_ops {
            let anchor_id = AnchorId(format!("{tag}_mc_{rev_num}_{idx}"));
            anchors.push(Anchor {
                id: anchor_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(range.start),
            });
            ops.push(EditOp::InsertText {
                at: AnchorRef {
                    anchor_id,
                    affinity: Affinity::After,
                },
                text: text.to_owned(),
            });
        } else if anchors.len() + 1 < max_anchors && ops.len() < max_ops {
            let start_id = AnchorId(format!("{tag}_mc_{rev_num}_{idx}_s"));
            let end_id = AnchorId(format!("{tag}_mc_{rev_num}_{idx}_e"));
            anchors.push(Anchor {
                id: start_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(range.start),
            });
            anchors.push(Anchor {
                id: end_id.clone(),
                affinity: Affinity::Before,
                position: LogicalPosition::ByteOffset(range.end),
            });
            let anchor_range = AnchorRange {
                start: AnchorRef {
                    anchor_id: start_id,
                    affinity: Affinity::Before,
                },
                end: AnchorRef {
                    anchor_id: end_id,
                    affinity: Affinity::After,
                },
            };
            let within_max_ops = ops.len() < max_ops;
            if text.is_empty() && within_max_ops {
                ops.push(EditOp::DeleteRange {
                    range: anchor_range,
                });
            } else if within_max_ops {
                ops.push(EditOp::ReplaceRange {
                    range: anchor_range,
                    text: text.to_owned(),
                });
            }
        }
    }

    let transaction = Transaction {
        id: TransactionId(format!("{tag}-mc-{rev_num}")),
        origin: MutationOrigin::HumanInput,
        base_revision,
        ops,
        metadata: TransactionMetadata::default(),
    };
    Ok((
        AppCommand::SemanticEdit {
            target,
            transaction,
            anchors,
        },
        normalized,
    ))
}

/// Compute the post-commit byte offsets of each normalized cursor range in
/// ascending order, deduplicating equal resulting positions (`R935-MCUR-01`,
/// `R935-MCUR-02`).
#[must_use]
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
pub fn post_multi_cursor_offsets(
    normalized_ranges: &[CursorByteRange],
    inserted_len_per_op: usize,
) -> Vec<usize> {
    let max_offsets = normalized_ranges.len().min(MAX_MULTI_CURSOR_RANGES);
    let mut result = Vec::with_capacity(max_offsets);
    let mut delta: isize = 0;
    for range in normalized_ranges {
        let removed = range.end.saturating_sub(range.start);
        let start_shifted = (range.start as isize + delta).max(0) as usize;
        let new_caret = start_shifted + inserted_len_per_op;
        if result.len() < max_offsets && result.last().copied() != Some(new_caret) {
            result.push(new_caret);
        }
        delta += inserted_len_per_op as isize - removed as isize;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::RpcEnvelope;
    use crate::state::{DiskIdentity, UpstreamStatus};
    use editxr_document::{AnchorResolver, ClientId};
    use std::path::PathBuf;

    // traceability: F-033-UBI-01 - A pathless target edits only its own untitled lifetime, never a detached file.
    #[test]
    fn untitled_target_never_installs_a_path_or_reopens_a_detached_document() {
        let mut state = EditorState::new_untitled();
        let target = SourceTarget::untitled(state.document_key.expect("new document key"));
        assert!(target_matches(&mut state, &target));
        assert!(state.path_key.is_none());
        state.path_detached = true;
        assert!(!target_matches(&mut state, &target));
        assert!(state.path_key.is_none());
    }

    #[test]
    fn resize_updates_terminal_geometry_without_effects() {
        let mut state = EditorState::default();
        let effects = reduce(
            &mut state,
            AppCommand::Input(InputEvent::Resize {
                columns: 120,
                rows: 40,
            }),
        );
        assert_eq!(effects, [] as [crate::effect::Effect; 0]);
        assert_eq!(state.terminal.columns, 120);
        assert_eq!(state.terminal.rows, 40);
    }

    fn editor_info_body(state: &mut EditorState) -> String {
        let effects = reduce(
            state,
            AppCommand::Rpc(RpcEnvelope {
                client_id: ClientId("c1".into()),
                request_id: "1".into(),
                request: RpcRequest::EditorInfo,
            }),
        );
        let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
            panic!("one SendRpc, got {effects:?}");
        };
        body.clone()
    }

    // traceability: F-018 - editor.info carries revision, workspace, dirty and file from the reducer state (F-018-UBI-02, D2)
    #[test]
    fn editor_info_replies_with_current_revision() {
        // Default state: placeholder workspace, clean, no file.
        let mut state = EditorState::default();
        assert_eq!(
            editor_info_body(&mut state),
            "{\"revision\":0,\"workspace_id\":\"default\",\"is_dirty\":false,\"active_file\":null}"
        );

        // Bound workspace identity replaces the "default" placeholder.
        state.set_workspace_id(Some("path#00000000000000aa".into()));
        let body = editor_info_body(&mut state);
        assert!(
            body.contains("\"workspace_id\":\"path#00000000000000aa\""),
            "{body}"
        );

        // Unsaved changes report dirty and the revision they reached.
        state
            .document
            .restore_recovery(
                editxr_document::DocumentRope::from_bytes(b"edited\n").expect("rope"),
                editxr_document::BufferRevision::from_u64(3),
                editxr_document::BufferRevision::INITIAL,
            )
            .expect("restore");
        let body = editor_info_body(&mut state);
        assert!(body.starts_with("{\"revision\":3,"), "{body}");
        assert!(body.contains("\"is_dirty\":true"), "{body}");

        // The canonical file is named and escaped as a JSON string.
        let path = std::path::PathBuf::from("dir with \"quote\"")
            .join("back\\slash")
            .join("note.md");
        state.path_key = Some(PathKey {
            canonical_path: path.clone(),
            path_generation: 1,
        });
        let body = editor_info_body(&mut state);
        let mut expected = String::from("\"active_file\":");
        crate::outline::push_json_string(&mut expected, &path.to_string_lossy());
        assert!(body.ends_with(&format!("{expected}}}")), "{body}");
        assert!(body.contains("\\\"quote\\\""), "{body}");
    }

    // mutant: M416-outline-stale-revision - report INITIAL instead of the state's live revision.
    // traceability: F-017 - document.get_outline is answered by the reducer from the committed document (D2)
    #[test]
    fn document_outline_replies_with_headings_of_the_current_revision() {
        let mut state = EditorState::default();
        state
            .document
            .restore_recovery(
                editxr_document::DocumentRope::from_bytes(
                    "# One\n\ntext\n\n## Two new \"q\"\n".as_bytes(),
                )
                .expect("rope"),
                editxr_document::BufferRevision::from_u64(1),
                editxr_document::BufferRevision::INITIAL,
            )
            .expect("restore");
        let effects = reduce(
            &mut state,
            AppCommand::Rpc(RpcEnvelope {
                client_id: ClientId("c1".into()),
                request_id: "1".into(),
                request: RpcRequest::DocumentOutline,
            }),
        );
        let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
            panic!("one SendRpc, got {effects:?}");
        };
        assert_eq!(
            body,
            "{\"workspace_id\":\"default\",\"revision\":1,\"headings\":[\
{\"block_id\":\"blk_head_0\",\"level\":1,\"title\":\"One\",\"line\":0,\"byte_start\":0,\"byte_end\":6},\
{\"block_id\":\"blk_head_4\",\"level\":2,\"title\":\"Two new \\\"q\\\"\",\"line\":4,\"byte_start\":13,\"byte_end\":28}]}"
        );
    }

    // traceability: untraced - #384 pin: a bound workspace identity (now set by the editor for file-backed sessions, #384) is what document.get_outline reports; unbound stays "default".
    #[test]
    fn document_outline_reports_the_bound_workspace_identity() {
        let mut state = EditorState::default();
        state.set_workspace_id(Some("path#00000000000000aa".into()));
        let effects = reduce(
            &mut state,
            AppCommand::Rpc(RpcEnvelope {
                client_id: ClientId("c1".into()),
                request_id: "1".into(),
                request: RpcRequest::DocumentOutline,
            }),
        );
        let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
            panic!("one SendRpc, got {effects:?}");
        };
        assert!(
            body.starts_with("{\"workspace_id\":\"path#00000000000000aa\","),
            "{body}"
        );
    }

    fn state_with_ipc_key(text: &str) -> EditorState {
        let mut state = state_with(text);
        state.document_key = Some(DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        });
        state
    }

    // traceability: untraced - F-048 annex: full-document MCP reads stay enabled at exactly 50 MiB (#562; features.yaml protected)
    #[test]
    fn document_mcp_reads_are_served_at_exactly_the_large_file_threshold() {
        let mut state = state_with_ipc_key("# One\n");
        state.apply_size_degradation(crate::degradation::LARGE_FILE_THRESHOLD_BYTES);
        assert!(state.are_full_mcp_reads_enabled());
        let outline = rpc_body(&mut state, RpcRequest::DocumentOutline);
        assert!(
            outline.contains("\"block_id\":\"blk_head_0\""),
            "exact threshold must still serve outline: {outline}"
        );
        let block = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert!(
            block.contains("\"content\":\"# One\\n\""),
            "exact threshold must still serve get_block: {block}"
        );
        assert_eq!(
            state.ipc_anchor_ids.len(),
            1,
            "enabled get_block must mint an IPC anchor so the denial emptiness check is meaningful"
        );
    }

    // traceability: untraced - F-048 annex: full-document MCP reads disabled past 50 MiB (#562; features.yaml protected)
    #[test]
    fn document_outline_is_denied_when_full_mcp_reads_are_disabled() {
        let mut state = state_with("# One\n");
        state.apply_size_degradation(crate::degradation::LARGE_FILE_THRESHOLD_BYTES + 1);
        assert!(!state.are_full_mcp_reads_enabled());
        let body = rpc_body(&mut state, RpcRequest::DocumentOutline);
        assert_eq!(
            body,
            "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}"
        );
    }

    // mutant: M562-denied-get-block-mutates-anchor-store - bind an anchor in state.anchors before returning FULL_MCP_READS_DISABLED_JSON on a denied DocumentGetBlock; assert_eq!(state.anchors, anchors_before) fails.
    // traceability: untraced - F-048 annex: full-document MCP reads disabled past 50 MiB (#562; features.yaml protected)
    #[test]
    fn document_get_block_is_denied_when_full_mcp_reads_are_disabled() {
        let mut state = state_with_ipc_key("# One\n");
        // Paired positive: the same keyed state mints an anchor when reads are enabled.
        let enabled = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert!(enabled.contains("__editxr.ipc."), "{enabled}");
        assert_eq!(state.ipc_anchor_ids.len(), 1);
        let minted_id = state
            .ipc_anchor_ids
            .pop_front()
            .expect("enabled get_block must queue an IPC anchor");
        assert_eq!(
            state
                .anchors
                .remove(&minted_id)
                .expect("enabled get_block must bind the queued IPC anchor in the store")
                .position,
            LogicalPosition::ByteOffset(0)
        );
        assert!(state.anchors.is_empty());

        state.apply_size_degradation(crate::degradation::LARGE_FILE_THRESHOLD_BYTES + 1);
        assert!(!state.are_full_mcp_reads_enabled());
        let anchors_before = state.anchors.clone();
        let ipc_anchor_ids_before = state.ipc_anchor_ids.clone();
        let body = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert_eq!(
            body,
            "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}"
        );
        assert_eq!(
            state.anchors, anchors_before,
            "denied read must preserve the complete anchor store"
        );
        assert_eq!(
            state.ipc_anchor_ids, ipc_anchor_ids_before,
            "denied read must preserve the IPC anchor queue"
        );
    }

    // mutant: M416-large-file-line-read-enabled - bypass the large-file read guard and the line block is returned with an anchor.
    // traceability: F-024-EVT-02 - large-file mode denies line block reads without minting an anchor.
    #[test]
    fn document_get_block_line_is_denied_in_large_file_mode() {
        let mut state = state_with_ipc_key("body\n# One\n");
        let enabled = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_line_0".into(),
            },
        );
        assert!(enabled.contains("\"kind\":\"paragraph\""), "{enabled}");
        let anchor = AnchorId("__editxr.ipc.1.1.0.blk_line_0".into());
        assert!(state.anchors.resolve(&anchor).is_some());
        assert_eq!(state.ipc_anchor_ids.len(), 1);
        state.ipc_anchor_ids.clear();
        let _ = state.anchors.remove(&anchor);

        state.apply_size_degradation(crate::degradation::LARGE_FILE_THRESHOLD_BYTES + 1);
        let denied = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_line_0".into(),
            },
        );
        assert_eq!(
            denied,
            "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}"
        );
        assert!(state.ipc_anchor_ids.is_empty());
        assert!(state.anchors.resolve(&anchor).is_none());
    }

    // mutant: M416-get-block-cap-bypassed - remove the reducer size refusal; the over-cap request returns invalid-anchor instead of 1006.
    // mutant: M416-reducer-heading-cap-bypassed - skip the reducer heading-size check; the result is no longer the 1006 resource refusal.
    // traceability: F-024-EVT-02 - block reads accept the exact content limit and refuse limit+1.
    #[test]
    fn document_get_block_enforces_the_exact_content_byte_limit() {
        let cap = crate::outline::MAX_BLOCK_CONTENT_BYTES;
        let exact = format!("{}\n", "x".repeat(cap - 1));
        let mut exact_state = state_with_ipc_key(&exact);
        let exact_body = rpc_body(
            &mut exact_state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_line_0".into(),
            },
        );
        assert!(
            exact_body.contains("\"kind\":\"paragraph\""),
            "content at the byte limit must remain readable: {exact_body}"
        );

        let over = format!("{}\n", "x".repeat(cap));
        let mut over_state = state_with_ipc_key(&over);
        let over_body = rpc_body(
            &mut over_state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_line_0".into(),
            },
        );
        assert_eq!(
            over_body,
            "{\"error\":{\"code\":1006,\"message\":\"document.get_block content exceeds the 65536-byte limit\"}}"
        );
        assert!(
            over_state.ipc_anchor_ids.is_empty(),
            "refused content must not mint a block anchor"
        );

        let exact_heading = format!("# {}\n", "x".repeat(cap - 3));
        assert_eq!(exact_heading.len(), cap);
        let mut exact_heading_state = state_with_ipc_key(&exact_heading);
        let exact_heading_body = rpc_body(
            &mut exact_heading_state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert!(
            exact_heading_body.contains("\"kind\":\"heading\""),
            "heading at the content limit remains readable: {exact_heading_body}"
        );

        let over_heading = format!("# {}\n", "x".repeat(cap - 2));
        assert_eq!(over_heading.len(), cap + 1);
        let mut over_heading_state = state_with_ipc_key(&over_heading);
        let over_heading_body = rpc_body(
            &mut over_heading_state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert_eq!(
            over_heading_body,
            "{\"error\":{\"code\":1006,\"message\":\"document.get_block content exceeds the 65536-byte limit\"}}"
        );
        assert!(over_heading_state.ipc_anchor_ids.is_empty());
    }

    fn rpc_body(state: &mut EditorState, request: RpcRequest) -> String {
        let effects = reduce(
            state,
            AppCommand::Rpc(RpcEnvelope {
                client_id: ClientId("c1".into()),
                request_id: "1".into(),
                request,
            }),
        );
        let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
            panic!("one SendRpc, got {effects:?}");
        };
        body.clone()
    }

    // mutant: M409-read-context-bypass - skip workspace/revision preconditions.
    // traceability: F-017-UNW-02 - stale/foreign reads and navigation never change canonical source or cursor.
    #[test]
    fn service_surface_rejects_stale_and_foreign_context_before_navigation() {
        use crate::command::ServiceRead;
        let mut state = state_with("# One\n## Two\n");
        let original = state.document.rope().to_bytes();
        for (workspace_id, expected_revision, code) in [
            (Some("foreign".to_owned()), None, 1002),
            (
                None,
                Some(editxr_document::BufferRevision::from_u64(1)),
                1001,
            ),
        ] {
            let body = rpc_body(
                &mut state,
                RpcRequest::ServiceRead {
                    operation: ServiceRead::JumpHeading("Two".into()),
                    workspace_id,
                    expected_revision,
                },
            );
            assert!(body.contains(&format!("\"code\":{code}")), "{body}");
            assert_eq!(state.terminal.cursor_row, 0);
            assert_eq!(state.document.rope().to_bytes(), original);
        }
        let body = rpc_body(
            &mut state,
            RpcRequest::ServiceRead {
                operation: ServiceRead::JumpHeading("Two".into()),
                workspace_id: None,
                expected_revision: None,
            },
        );
        assert!(body.contains("\"cursor_row\":1"), "{body}");
        assert_eq!(state.document.rope().to_bytes(), original);
        assert_eq!(state.document.revision().get(), 0);
    }

    // mutant: M409-reducer-range-cap - omit the independent canonical range bound.
    // traceability: F-017-UNW-02 - reducer bounds reads even for an internal producer bypassing socket ingress.
    #[test]
    fn service_surface_bounds_canonical_ranges_and_whole_source() {
        use crate::command::ServiceRead;
        let mut state = state_with(&format!("é{}", "x".repeat(65536)));
        let original = state.document.rope().to_bytes();
        for (operation, success) in [
            (
                ServiceRead::Range {
                    start: 0,
                    end: 65535,
                },
                true,
            ),
            (
                ServiceRead::Range {
                    start: 0,
                    end: 65536,
                },
                true,
            ),
            (
                ServiceRead::Range {
                    start: 0,
                    end: 65537,
                },
                false,
            ),
            (
                ServiceRead::Range {
                    start: 0,
                    end: 999_999,
                },
                false,
            ),
            (ServiceRead::Range { start: 1, end: 2 }, false),
            (ServiceRead::Range { start: 2, end: 2 }, true),
            (ServiceRead::Range { start: 2, end: 1 }, false),
            (ServiceRead::Source, false),
        ] {
            let body = rpc_body(
                &mut state,
                RpcRequest::ServiceRead {
                    operation,
                    workspace_id: None,
                    expected_revision: None,
                },
            );
            assert_eq!(!body.contains("\"error\""), success, "{body}");
            assert_eq!(state.document.rope().to_bytes(), original);
        }
        for bytes in [65535, 65536, 65537] {
            let mut state = state_with(&"x".repeat(bytes));
            let body = rpc_body(
                &mut state,
                RpcRequest::ServiceRead {
                    operation: ServiceRead::Source,
                    workspace_id: None,
                    expected_revision: None,
                },
            );
            assert_eq!(!body.contains("\"error\""), bytes <= 65536);
        }
    }

    // mutant: M409-heading-only-focus - resolve headings but omit already-issued paragraph block IDs.
    // traceability: F-017-EVT-01 - navigation and bounded block reads agree on valid canonical paragraph IDs.
    #[test]
    fn focus_block_accepts_the_same_paragraph_ids_as_block_reads() {
        use crate::command::ServiceRead;
        let mut state = state_with("intro\n# One\nbody\n");
        state.terminal.cursor_row = 2;
        let body = rpc_body(
            &mut state,
            RpcRequest::ServiceRead {
                operation: ServiceRead::FocusBlock("blk_line_0".into()),
                workspace_id: None,
                expected_revision: None,
            },
        );
        assert!(!body.contains("\"error\""), "{body}");
        assert_eq!(state.terminal.cursor_row, 0);
        for id in ["blk_line_00", "blk_line_1", "blk_line_99"] {
            let body = rpc_body(
                &mut state,
                RpcRequest::ServiceRead {
                    operation: ServiceRead::FocusBlock(id.into()),
                    workspace_id: None,
                    expected_revision: None,
                },
            );
            assert!(body.contains("\"code\":1004"), "{body}");
            assert_eq!(state.terminal.cursor_row, 0);
        }
        assert_eq!(state.document.rope().to_bytes(), b"intro\n# One\nbody\n");
    }

    fn state_with(text: &str) -> EditorState {
        EditorState {
            document: editxr_document::DocumentState::new(
                editxr_document::DocumentRope::from_bytes(text.as_bytes()).expect("rope"),
            ),
            ..EditorState::default()
        }
    }

    // traceability: untraced - F-017 a restored or invalidated IPC anchor id is tracked once (EX-409)
    #[test]
    fn repeated_block_read_reconciles_ipc_anchor_fifo_with_the_table() {
        let mut state = state_with("# H\n");
        state.document_key = Some(DocumentKey {
            editor_instance_id: 7,
            open_generation: 1,
        });
        let request = || RpcRequest::DocumentGetBlock {
            block_id: "blk_head_0".into(),
        };
        let first = rpc_body(&mut state, request());
        assert!(first.contains("__editxr.ipc."), "{first}");
        let id = state
            .ipc_anchor_ids
            .front()
            .expect("tracked anchor")
            .clone();
        let _ = state.anchors.remove(&id);
        let second = rpc_body(&mut state, request());
        assert!(second.contains(&id.0), "{second}");
        assert_eq!(
            state.ipc_anchor_ids.len(),
            1,
            "no duplicate after restoration"
        );
        assert!(state.anchors.resolve(&id).is_some());
        state.ipc_anchor_ids.clear();
        let third = rpc_body(&mut state, request());
        assert!(third.contains(&id.0), "{third}");
        assert_eq!(
            state.ipc_anchor_ids.len(),
            1,
            "untracked binding is adopted"
        );
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn document_get_block_returns_the_heading_line_at_the_current_revision() {
        let mut state = state_with("# One\n\ntext\n\n## Two \"q\"\n");
        state.set_workspace_id(Some("ws-1".into()));
        let get = |state: &mut EditorState, id: &str| {
            rpc_body(
                state,
                RpcRequest::DocumentGetBlock {
                    block_id: id.into(),
                },
            )
        };
        assert_eq!(
            get(&mut state, "blk_head_4"),
            "{\"workspace_id\":\"ws-1\",\"revision\":0,\"block_id\":\"blk_head_4\",\"kind\":\"heading\",\"content\":\"## Two \\\"q\\\"\\n\"}"
        );
        assert!(get(&mut state, "blk_head_0").contains("\"content\":\"# One\\n\""));
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn document_get_block_reports_the_reached_revision() {
        let mut state = EditorState::default();
        state
            .document
            .restore_recovery(
                editxr_document::DocumentRope::from_bytes(b"# Edited\n").expect("rope"),
                editxr_document::BufferRevision::from_u64(5),
                editxr_document::BufferRevision::INITIAL,
            )
            .expect("restore");
        let body = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert!(body.contains("\"revision\":5,"), "{body}");
        assert!(body.contains("\"content\":\"# Edited\\n\""), "{body}");
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn document_get_block_rejects_unknown_ids() {
        let mut state = state_with("# One\n\ntext\n");
        for id in [
            "blk_head_2",
            "blk_head_99",
            "blk_line_2",
            "blk_line_00",
            "blk_line_99",
            "",
            "nope",
        ] {
            let body = rpc_body(
                &mut state,
                RpcRequest::DocumentGetBlock {
                    block_id: id.into(),
                },
            );
            assert_eq!(
                body,
                "{\"error\":{\"code\":1004,\"message\":\"INVALID_ANCHOR: stable block not found\"}}",
                "{id:?}"
            );
        }
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn git_status_reports_the_reducer_git_state() {
        let mut state = EditorState::default();
        assert_eq!(
            rpc_body(&mut state, RpcRequest::GitStatus),
            "{\"branch\":null,\"head_sha\":null,\"is_detached\":false,\"is_rebasing\":false,\"upstream\":\"none\",\"file_status\":\"untracked\"}"
        );
        state.git.head = GitHead::Branch("feat/x\"y".into());
        state.git.upstream = UpstreamStatus::Diverged {
            ahead: 2,
            behind: 3,
        };
        state.git.file_status = FileGitStatus::Modified;
        assert_eq!(
            rpc_body(&mut state, RpcRequest::GitStatus),
            "{\"branch\":\"feat/x\\\"y\",\"head_sha\":null,\"is_detached\":false,\"is_rebasing\":false,\"upstream\":\"diverged +2/-3\",\"file_status\":\"modified\"}"
        );
        state.git.head = GitHead::Detached {
            commit: "abc1234".into(),
        };
        state.git.upstream = UpstreamStatus::Ahead(1);
        state.git.file_status = FileGitStatus::Conflict;
        assert_eq!(
            rpc_body(&mut state, RpcRequest::GitStatus),
            "{\"branch\":null,\"head_sha\":\"abc1234\",\"is_detached\":true,\"is_rebasing\":false,\"upstream\":\"ahead 1\",\"file_status\":\"conflicted\"}"
        );
        state.git.head = GitHead::Rebasing {
            branch: "main".into(),
            step: 1,
            total: 2,
        };
        state.git.upstream = UpstreamStatus::Behind(4);
        state.git.file_status = FileGitStatus::Staged;
        let body = rpc_body(&mut state, RpcRequest::GitStatus);
        assert!(body.starts_with("{\"branch\":\"main\",\"head_sha\":null,\"is_detached\":false,\"is_rebasing\":true,\"upstream\":\"behind 4\",\"file_status\":\"staged\"}"), "{body}");
        state.git.upstream = UpstreamStatus::NoUpstream;
        state.git.file_status = FileGitStatus::Clean;
        assert!(rpc_body(&mut state, RpcRequest::GitStatus)
            .ends_with("\"upstream\":\"no_upstream\",\"file_status\":\"clean\"}"));
        state.git.upstream = UpstreamStatus::Synced;
        assert!(rpc_body(&mut state, RpcRequest::GitStatus).contains("\"upstream\":\"synced\""));
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn git_status_head_sha_is_null_on_a_branch_and_set_only_when_detached() {
        let mut state = EditorState::default();
        state.git.head = GitHead::Branch("main".into());
        assert!(rpc_body(&mut state, RpcRequest::GitStatus).contains("\"head_sha\":null"));
        state.git.head = GitHead::Rebasing {
            branch: "main".into(),
            step: 1,
            total: 2,
        };
        assert!(rpc_body(&mut state, RpcRequest::GitStatus).contains("\"head_sha\":null"));
        state.git.head = GitHead::Detached {
            commit: "abc1234".into(),
        };
        assert!(rpc_body(&mut state, RpcRequest::GitStatus).contains("\"head_sha\":\"abc1234\""));
    }

    // traceability: untraced #409 S2 (manifest row pending: protected features.yaml)
    #[test]
    fn read_only_rpcs_do_not_change_editor_state() {
        let mut state = state_with("# One\n");
        let before = (
            state.document.revision(),
            state.document.is_clean(),
            state.terminal.cursor_row,
        );
        let _ = rpc_body(&mut state, RpcRequest::GitStatus);
        let _ = rpc_body(
            &mut state,
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert_eq!(
            before,
            (
                state.document.revision(),
                state.document.is_clean(),
                state.terminal.cursor_row
            )
        );
    }

    #[test]
    fn reducer_is_deterministic_for_equal_inputs() {
        let run = || {
            let mut state = EditorState::default();
            let e = reduce(
                &mut state,
                AppCommand::Shutdown(ShutdownReason::UserRequest),
            );
            (state.shutting_down, e)
        };
        assert_eq!(run(), run());
        assert_eq!(run().1, vec![Effect::PersistRecovery]);
    }

    fn reload_pending_state() -> (EditorState, PathBuf) {
        use editxr_document::{
            Affinity, Anchor, AnchorId, AnchorTable, DocumentRope, LogicalPosition,
        };
        let path = PathBuf::from("/canonical/reload-pending.md");
        let identity = |tag: u8| DiskIdentity {
            len: u64::from(tag) * 10,
            modified: None,
            unix_ids: None,
            content_sha256: Some([tag; 32]),
        };
        let mut anchors = AnchorTable::new();
        let _ = anchors.insert_anchor(Anchor {
            id: AnchorId("a".into()),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(0),
        });
        let mut state = EditorState::default();
        let loaded = crate::command::OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 42,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: path.clone(),
                path_generation: 1,
            },
            identity: identity(1),
            rope: DocumentRope::from_bytes(b"base\n").expect("rope"),
            anchors,
            read_only: false,
        };
        assert!(reduce(&mut state, AppCommand::OpenInstalled(Box::new(loaded))).is_empty());
        let _ = reload_pending_insert(&mut state, "before-choice ");
        assert!(!state.document.is_clean());
        state.conflict_modal = Some(crate::state::ConflictModal {
            local_revision: state.document.revision(),
            disk_identity: identity(2),
            path_key: state.path_key.clone().expect("path"),
        });
        state.path_verified = false;
        (state, path)
    }

    fn reload_pending_insert(state: &mut EditorState, text: &str) -> Vec<Effect> {
        use editxr_document::{
            Affinity, AnchorId, AnchorRef, EditOp, MutationOrigin, Transaction, TransactionId,
            TransactionMetadata,
        };
        let target = SourceTarget {
            document_key: state.document_key.expect("document"),
            path_key: state.path_key.clone().expect("path"),
        };
        let transaction = Transaction {
            id: TransactionId(format!("tx-{text}")),
            base_revision: state.document.revision(),
            metadata: TransactionMetadata::default(),
            origin: MutationOrigin::Agent {
                client_id: ClientId("test-agent".into()),
            },
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("a".into()),
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
        };
        reduce(
            state,
            AppCommand::SemanticEdit {
                target,
                transaction,
                anchors: Vec::new(),
            },
        )
    }

    // traceability: untraced - AUD-RELOAD1-01/02 module-audit row, no feature manifest mapping authorized: an edit while the reload read is pending is refused, never committed then silently discarded.
    #[test]
    fn edit_while_reload_read_is_pending_is_refused_not_lost() {
        let (mut state, path) = reload_pending_state();
        let effects = reduce(
            &mut state,
            AppCommand::ConflictChoice(ConflictChoice::Reload),
        );
        assert_eq!(effects, vec![Effect::ReadFile(path.clone())]);
        let bytes_before = state.document.rope().to_bytes();
        let revision_before = state.document.revision();

        let _ = reload_pending_insert(&mut state, "during-reload ");

        assert_eq!(
            state.document.rope().to_bytes(),
            bytes_before,
            "an insert during a pending reload must be refused"
        );
        assert_eq!(state.document.revision(), revision_before);
        assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));

        // AUD-RELOAD1-02: the read still lands, replacing only pre-choice edits.
        let _ = reduce(
            &mut state,
            AppCommand::Worker(WorkerResult::FileRead {
                path,
                result: Ok("disk\n".into()),
            }),
        );
        assert_eq!(state.document.rope().to_bytes(), b"disk\n");
        assert!(state.document.is_clean());
        assert!(matches!(state.last_outcome, Some(CoreOutcome::Reloaded(_))));
        // Once the read has landed, edits are accepted again.
        let _ = reload_pending_insert(&mut state, "after-read ");
        assert!(!state.document.is_clean());
    }
}

fn preserve_focus_after_reload(state: &mut EditorState, new_rope: &editxr_document::DocumentRope) {
    if let Some(old_line) = state
        .document
        .rope()
        .line_to_string(state.terminal.cursor_row)
    {
        let trimmed = old_line.trim_start();
        if trimmed.starts_with('#') {
            for i in 0..new_rope.len_lines() {
                if let Some(new_line) = new_rope.line_to_string(i) {
                    if new_line.trim_start() == trimmed {
                        state.terminal.cursor_row = i;
                        break;
                    }
                }
            }
        }
    }
    if let Some(anchor_row) = state.terminal.selection_anchor_row {
        if anchor_row >= new_rope.len_lines() {
            state.terminal.selection_anchor_row = None;
            state.terminal.selection_anchor_col = None;
        }
    }
    state.anchors.clamp_to_len(new_rope.len_bytes());
}

/// Map a mouse row to a document row.
///
/// Every `MouseInput` row is a **screen** row: the only production producer is
/// `editxr-terminal`'s crossterm mapping, whose rows are terminal rows. The
/// field it lands in, [`crate::state::TerminalState::cursor_row`], is
/// documented as "0-based relative to the document", and this crate's own
/// renderer already converts the other way with `scroll_offset + r`
/// (`terminal_harness.rs`). Before EX-108-S3 this handler was the single place
/// that skipped the conversion, so every click below the first screenful
/// landed on the wrong line once the view had scrolled.
fn document_row(state: &EditorState, screen_row: usize) -> usize {
    state.terminal.scroll_offset.saturating_add(screen_row)
}

fn clamp_terminal_state(state: &mut EditorState) {
    let max_row = state.document.rope().len_lines().saturating_sub(1);
    if state.terminal.cursor_row > max_row {
        state.terminal.cursor_row = max_row;
    }

    // EX-108-S3 (issue #108): scroll_offset was the one field this function
    // never bounded, so `ViewportScroll` and `pagedown` ran past the end of
    // the document without limit. `EditorApp` was the side that had the
    // guard, which is why this disagreement is fixed here rather than by
    // copying the gap into the app.
    if state.terminal.scroll_offset > max_row {
        state.terminal.scroll_offset = max_row;
    }

    // F-049-UNW-01: Clamp cursor_col safely to line length
    let line_len = if let Some(line) = state
        .document
        .rope()
        .line_to_string(state.terminal.cursor_row)
    {
        use editxr_projection::UnicodeSegmentation;
        line.trim_end_matches(['\r', '\n']).graphemes(true).count()
    } else {
        0
    };
    if state.terminal.cursor_col > line_len {
        state.terminal.cursor_col = line_len;
    }

    if let Some(ar) = state.terminal.selection_anchor_row {
        let clamped_ar = ar.min(max_row);
        state.terminal.selection_anchor_row = Some(clamped_ar);
        let anchor_line_len = if let Some(line) = state.document.rope().line_to_string(clamped_ar) {
            use editxr_projection::UnicodeSegmentation;
            line.trim_end_matches(['\r', '\n']).graphemes(true).count()
        } else {
            0
        };
        if let Some(ac) = state.terminal.selection_anchor_col {
            if ac > anchor_line_len {
                state.terminal.selection_anchor_col = Some(anchor_line_len);
            }
        }
    }
}

#[cfg(test)]
mod keyboard_parity_tests {
    use super::*;
    use crate::state::TerminalState;
    use editxr_document::DocumentState;

    fn make_state(text: &str) -> EditorState {
        let mut state = EditorState::default();
        let rope = editxr_document::DocumentRope::from_bytes(text.as_bytes()).unwrap();
        state.document = DocumentState::new(rope);
        state.terminal = TerminalState {
            columns: 80,
            rows: 24,
            cursor_row: 0,
            cursor_col: 0,
            selection_anchor_row: None,
            selection_anchor_col: None,
            scroll_offset: 0,
        };
        state
    }

    #[test]
    fn f049_ubi_01_keyboard_mouse_parity_cursor_and_selection() {
        let mut mouse_state = make_state("line1\nline2\nline3\n");
        let mut key_state = make_state("line1\nline2\nline3\n");

        // Mouse click -> row 1 col 2
        reduce(
            &mut mouse_state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::CursorPosition { row: 1, col: 2 },
            )),
        );

        // Keyboard equivalent -> down, right, right
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("down".into())),
        );
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("right".into())),
        );
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("right".into())),
        );

        assert_eq!(
            mouse_state.terminal.cursor_row,
            key_state.terminal.cursor_row
        );
        assert_eq!(
            mouse_state.terminal.cursor_col,
            key_state.terminal.cursor_col
        );

        // Mouse selection drag
        reduce(
            &mut mouse_state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::SelectionRange {
                    start_row: 1,
                    start_col: 2,
                    end_row: 2,
                    end_col: 4,
                },
            )),
        );

        // Keyboard equivalent -> shift+down, shift+right, shift+right
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("shift+down".into())),
        );
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("shift+right".into())),
        );
        reduce(
            &mut key_state,
            AppCommand::Input(crate::command::InputEvent::Key("shift+right".into())),
        );

        assert_eq!(
            mouse_state.terminal.selection_anchor_row,
            key_state.terminal.selection_anchor_row
        );
        assert_eq!(
            mouse_state.terminal.cursor_row,
            key_state.terminal.cursor_row
        );
    }

    #[test]
    fn f049_unw_01_clamp_at_boundaries_safely() {
        let mut state = make_state("abc\n");

        // Try to go up from 0
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("up".into())),
        );
        assert_eq!(state.terminal.cursor_row, 0);

        // Try to go left from 0
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("left".into())),
        );
        assert_eq!(state.terminal.cursor_col, 0);

        // Try to go down beyond lines
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("down".into())),
        );
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("down".into())),
        );
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("down".into())),
        );
        assert_eq!(state.terminal.cursor_row, 1);

        // Try to go right beyond line length on empty line 1
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("right".into())),
        );
        assert_eq!(state.terminal.cursor_col, 0);

        // Go back up to line 0 ("abc") and press right 10 times
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Key("up".into())),
        );
        for _ in 0..10 {
            reduce(
                &mut state,
                AppCommand::Input(crate::command::InputEvent::Key("right".into())),
            );
        }
        assert_eq!(state.terminal.cursor_col, 3);
    }

    // traceability: untraced - boundary clamping verification for out-of-bounds mouse clicks
    #[test]
    fn f049_unw_02_mouse_out_of_bounds_clamps() {
        let mut state = make_state("abc\n");

        // Extreme out-of-bounds mouse click
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::CursorPosition { row: 500, col: 500 },
            )),
        );
        // Line 1 is empty, so cursor_row clamps to 1 and cursor_col clamps to 0
        assert_eq!(state.terminal.cursor_row, 1);
        assert_eq!(state.terminal.cursor_col, 0);

        // Click on row 0 past line length
        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::CursorPosition { row: 0, col: 50 },
            )),
        );
        assert_eq!(state.terminal.cursor_row, 0);
        assert_eq!(state.terminal.cursor_col, 3);
    }

    #[test]
    fn an_insert_image_click_changes_nothing_in_the_core_mouse_model() {
        let mut state = make_state("abc\ndef\n");
        let bytes = state.document.rope().to_bytes();
        let revision = state.document.revision();
        // Off the origin, so a handler that moved the caret anywhere would show.
        state.terminal.cursor_row = 1;
        state.terminal.cursor_col = 2;
        let cursor = (state.terminal.cursor_row, state.terminal.cursor_col);

        let effects = reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::InsertImage { row: 0, col: 0 },
            )),
        );

        // The edit is the interactive editor's: only it knows how tall an image
        // block is, so only it can say which source line a screen row shows.
        assert!(effects.is_empty(), "no effect: {effects:?}");
        assert_eq!(state.document.rope().to_bytes(), bytes);
        assert_eq!(state.document.revision(), revision);
        assert_eq!(
            (state.terminal.cursor_row, state.terminal.cursor_col),
            cursor
        );
    }

    // traceability: untraced - negative audit fixture verifying cursor_col line-length clamping
    #[test]
    fn f049_unw_03_column_clamping_at_line_end() {
        // DELIGHT-NEG-02 audit fixture
        let mut state = make_state("abc\n");

        for _ in 0..10 {
            reduce(
                &mut state,
                AppCommand::Input(InputEvent::Key("right".into())),
            );
        }

        assert_eq!(
            state.terminal.cursor_col, 3,
            "cursor_col must be clamped to line length 3"
        );
    }

    // EX-108-S3 (issue #108). Two defects in this handler, both found while
    // measuring the four behaviours where `EditorApp` and this reducer
    // disagree, and both on the reducer's side. They block the migration
    // rather than following from it: the app cannot be moved onto `reduce`
    // while `reduce` answers these two questions wrongly.

    // traceability: untraced - EX-108-S3 RED: clamp_terminal_state bounds
    // cursor_row, cursor_col and the anchor but never scroll_offset, so
    // ViewportScroll scrolls past end of file without limit.
    #[test]
    fn f049_viewport_scroll_is_bounded_by_the_document() {
        let mut state = make_state("one\ntwo\nthree\n");
        let max_offset = state.document.rope().len_lines().saturating_sub(1);

        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::ViewportScroll { lines: 50 },
            )),
        );

        // A bare saturating_add with no clamp lets the viewport run past the
        // last line of the document forever.
        assert!(
            state.terminal.scroll_offset <= max_offset,
            "scroll_offset {} must stay within the document (max {max_offset})",
            state.terminal.scroll_offset
        );
    }

    // traceability: untraced - EX-108-S3 RED: a mouse row is a SCREEN row, so
    // the handler must add scroll_offset before storing it in cursor_row,
    // which state.rs documents as being relative to the document.
    #[test]
    fn f049_mouse_row_is_a_screen_row_not_a_document_row() {
        // The only production producer of a MouseInput is
        // editxr-terminal/src/input.rs:56-65, mapping crossterm events, whose
        // rows are terminal screen rows. state.rs:735 documents cursor_row as
        // "0-based relative to the document", and this crate's own renderer
        // already converts with `scroll_offset + r` (terminal_harness.rs:188).
        // This handler is the one place that skips the conversion.
        let mut state = make_state("l0\nl1\nl2\nl3\nl4\n");
        state.terminal.scroll_offset = 2;

        reduce(
            &mut state,
            AppCommand::Input(crate::command::InputEvent::Mouse(
                crate::command::MouseInput::CursorPosition { row: 0, col: 0 },
            )),
        );

        assert_eq!(
            state.terminal.cursor_row, 2,
            "clicking the top screen row while scrolled to line 2 must select document line 2"
        );
    }

    // traceability: untraced - audit AUD-RECOVER1-01/02: a recovery record for another file is refused and never replaces the active buffer.
    #[test]
    fn recover_for_another_file_is_refused_and_leaves_the_buffer_unchanged() {
        let mut state = EditorState {
            path_key: Some(PathKey {
                canonical_path: std::path::PathBuf::from("/canonical/b.md"),
                path_generation: 1,
            }),
            ..EditorState::default()
        };
        state
            .document
            .restore_recovery(
                editxr_document::DocumentRope::from_bytes(b"b dirty\n").expect("rope"),
                editxr_document::BufferRevision::from_u64(2),
                editxr_document::BufferRevision::INITIAL,
            )
            .expect("restore");
        let revision_before = state.document.revision();
        let saved_before = state.document.saved_revision();
        let bytes_before = state.document.rope().to_bytes();
        assert!(!state.document.is_clean());

        let identity = crate::state::DiskIdentity {
            len: 1,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        };
        let found = reduce(
            &mut state,
            AppCommand::RecoveryFound(crate::command::RecoveryDiscovery {
                record_path: std::path::PathBuf::from("/recovery/a.checkpoint"),
                canonical_path: std::path::PathBuf::from("/canonical/a.md"),
                recovered_revision: editxr_document::BufferRevision::from_u64(9),
                base_disk_identity: identity,
                current_disk_identity: Some(identity),
                recovered_content: "a recovered\n".into(),
                disk_content: Some("a disk\n".into()),
            }),
        );
        assert!(found.is_empty());
        assert!(state.is_recovery_modal_active());

        let effects = reduce(
            &mut state,
            AppCommand::RecoveryChoice(crate::command::RecoveryChoice::Recover),
        );

        assert!(effects.is_empty(), "a refused Recover emits no effect");
        assert!(!state.is_recovery_modal_active(), "the modal is dropped");
        assert_eq!(state.document.rope().to_bytes(), bytes_before);
        assert_eq!(state.document.revision(), revision_before);
        assert_eq!(state.document.saved_revision(), saved_before);
        assert!(!state.document.is_clean(), "dirty state is unchanged");
        assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    }
}
