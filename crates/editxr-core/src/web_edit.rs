//! Single-writer reducer handlers for `RpcRequest::WebOffsetEdit`,
//! `RpcRequest::WebSnapshot`, and `RpcRequest::WebCommand` (`F-060-UBI-13`,
//! `UBI-15`, `UBI-17`, `UBI-29`, `UBI-39`, `UBI-40`, `EVT-08`, `EVT-14`..`16`,
//! `STA-01`, `STA-04`, `STA-06`, `UNW-33`, `UNW-39`, `UNW-42`, `UNW-49`;
//! `D-INTERFACES.md` §3).

use std::fmt::Write as _;
use std::ops::Range;

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, BufferRevision, ClientId, EditOp,
    LineEnding, LogicalPosition, MutationOrigin, SelectionMetadata, SelectionMetadataPair,
    Transaction, TransactionId, TransactionMetadata,
};

use crate::client_text::{ClientByteChange, MAX_WEB_DOC_BYTES, MAX_WEB_PUSH_RANGES};
use crate::command::{AppCommand, WebCommandName};
use crate::effect::Effect;
use crate::rpc_apply::{answer, apply_with_anchors, current_target};
use crate::state::{CoreOutcome, DocumentKey, EditorState};
use crate::web_capability::WebWriteCapability;

fn json_string_escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn answer_revision_conflict(
    client_id: ClientId,
    request_id: String,
    actual_revision: BufferRevision,
    message: &str,
) -> Vec<Effect> {
    vec![Effect::SendRpc {
        client_id,
        request_id,
        body: format!(
            "{{\"error\":{{\"code\":1001,\"message\":{},\"actual_revision\":{}}}}}",
            json_string_escaped(message),
            actual_revision.get()
        ),
    }]
}

fn expanded_insert_len(text: &str, dominant: LineEnding) -> usize {
    let eol_len = dominant.as_str().len();
    let bytes = text.as_bytes();
    let mut len = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            len = len.saturating_add(eol_len);
            i += 2;
        } else if bytes[i] == b'\n' {
            len = len.saturating_add(eol_len);
            i += 1;
        } else {
            len = len.saturating_add(1);
            i += 1;
        }
    }
    len
}

fn advance_client_to_raw(
    raw: &[u8],
    raw_pos: &mut usize,
    client_pos: &mut usize,
    target: usize,
) -> Option<usize> {
    while *client_pos < target {
        if *raw_pos >= raw.len() {
            return None;
        }
        if raw[*raw_pos] == b'\r' && *raw_pos + 1 < raw.len() && raw[*raw_pos + 1] == b'\n' {
            *raw_pos += 2;
        } else {
            *raw_pos += 1;
        }
        *client_pos += 1;
    }
    Some(*raw_pos)
}

fn map_client_changes_to_raw(
    raw: &str,
    changes: &[ClientByteChange],
) -> Option<Vec<(Range<usize>, String)>> {
    let raw_bytes = raw.as_bytes();
    let mut raw_pos = 0usize;
    let mut client_pos = 0usize;
    let mut mapped = Vec::with_capacity(changes.len());
    for change in changes {
        let start =
            advance_client_to_raw(raw_bytes, &mut raw_pos, &mut client_pos, change.range.start)?;
        let end =
            advance_client_to_raw(raw_bytes, &mut raw_pos, &mut client_pos, change.range.end)?;
        if !raw.is_char_boundary(start) || !raw.is_char_boundary(end) {
            return None;
        }
        mapped.push((start..end, change.insert.clone()));
    }
    Some(mapped)
}

fn check_modal_and_read_only(
    state: &mut EditorState,
    client_id: &ClientId,
    request_id: &str,
) -> Option<Vec<Effect>> {
    if state.is_conflict_modal_active() {
        state.last_outcome = Some(CoreOutcome::ConflictModalActive);
        return Some(answer(
            client_id.clone(),
            request_id.to_owned(),
            1005,
            "conflict modal active",
        ));
    }
    if state.is_recovery_modal_active() {
        state.last_outcome = Some(CoreOutcome::RecoveryModalActive);
        return Some(answer(
            client_id.clone(),
            request_id.to_owned(),
            1005,
            "recovery modal active",
        ));
    }
    if state.is_read_only() {
        state.last_outcome = Some(CoreOutcome::ReadOnlyDenied);
        return Some(answer(
            client_id.clone(),
            request_id.to_owned(),
            1007,
            "READ_ONLY",
        ));
    }
    None
}

/// Handles `RpcRequest::WebSnapshot` in the single-writer reducer (`F-060-EVT-07`, `A-05`, `A-17`).
pub(crate) fn handle_snapshot(
    state: &EditorState,
    client_id: ClientId,
    request_id: String,
    capability: WebWriteCapability,
    expected_document_key: DocumentKey,
    expected_generation: Option<u64>,
) -> Vec<Effect> {
    if !state.verify_web_capability(capability) {
        return answer(client_id, request_id, 1003, "web write capability denied");
    }
    if state.document_key != Some(expected_document_key) {
        return answer(client_id, request_id, 1002, "wrong document");
    }
    let current_gen = state.document.generation();
    let current_rev = state.document.revision();
    if let Some(exp_gen) = expected_generation {
        if current_gen != exp_gen {
            return answer_revision_conflict(
                client_id,
                request_id,
                current_rev,
                "stale generation",
            );
        }
    }
    let len = state.document.rope().len_bytes();
    if len > MAX_WEB_DOC_BYTES {
        return answer(client_id, request_id, 1006, "document over 1 MiB");
    }
    let Ok(raw) = state.document.rope().slice_to_string(0..len) else {
        return answer(client_id, request_id, -32000, "failed to read document");
    };
    let client_text = raw.replace("\r\n", "\n");
    let body = format!(
        "{{\"document_key\":{{\"editor_instance_id\":\"{}\",\"open_generation\":{}}},\"generation\":{},\"revision\":{},\"doc_read_only\":{},\"text\":{}}}",
        expected_document_key.editor_instance_id,
        expected_document_key.open_generation,
        current_gen,
        current_rev.get(),
        state.is_read_only(),
        json_string_escaped(&client_text),
    );
    vec![Effect::SendRpc {
        client_id,
        request_id,
        body,
    }]
}

fn build_offset_edit_ops_and_anchors(
    base_revision: BufferRevision,
    mapped: Vec<(Range<usize>, String)>,
) -> (Vec<Anchor>, Vec<AnchorId>, Vec<EditOp>) {
    let mut anchors = Vec::with_capacity(mapped.len() * 2);
    let mut transient_ids = Vec::with_capacity(mapped.len() * 2);
    let mut ops = Vec::with_capacity(mapped.len());
    for (idx, (range, insert)) in mapped.into_iter().enumerate() {
        if range.start == range.end {
            let id = AnchorId(format!("__editxr.web.{}.{idx}.at", base_revision.get()));
            transient_ids.push(id.clone());
            anchors.push(Anchor {
                id: id.clone(),
                position: LogicalPosition::ByteOffset(range.start),
                affinity: Affinity::After,
            });
            ops.push(EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: id,
                    affinity: Affinity::After,
                },
                text: insert,
            });
        } else {
            let start_id = AnchorId(format!("__editxr.web.{}.{idx}.start", base_revision.get()));
            let end_id = AnchorId(format!("__editxr.web.{}.{idx}.end", base_revision.get()));
            transient_ids.push(start_id.clone());
            transient_ids.push(end_id.clone());
            anchors.push(Anchor {
                id: start_id.clone(),
                position: LogicalPosition::ByteOffset(range.start),
                affinity: Affinity::Before,
            });
            anchors.push(Anchor {
                id: end_id.clone(),
                position: LogicalPosition::ByteOffset(range.end),
                affinity: Affinity::After,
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
            if insert.is_empty() {
                ops.push(EditOp::DeleteRange {
                    range: anchor_range,
                });
            } else {
                ops.push(EditOp::ReplaceRange {
                    range: anchor_range,
                    text: insert,
                });
            }
        }
    }
    (anchors, transient_ids, ops)
}

fn validate_raw_changes(changes: &[ClientByteChange]) -> Result<(), (i64, &'static str)> {
    if changes.is_empty() {
        return Err((-32602, "changes must not be empty"));
    }
    if changes.len() > MAX_WEB_PUSH_RANGES {
        return Err((1006, "too many change ranges"));
    }
    let mut raw_insert_sum = 0usize;
    let mut prev_end = 0usize;
    for (idx, change) in changes.iter().enumerate() {
        raw_insert_sum = raw_insert_sum.saturating_add(change.insert.len());
        if raw_insert_sum > MAX_WEB_DOC_BYTES {
            return Err((1006, "inserted text exceeds 1 MiB"));
        }
        if change.range.start > change.range.end || (idx > 0 && change.range.start < prev_end) {
            return Err((-32602, "invalid or overlapping change range"));
        }
        prev_end = change.range.end;
    }
    Ok(())
}

/// Handles `RpcRequest::WebOffsetEdit` in the single-writer reducer (`F-060-UBI-15`,
/// `UBI-17`, `UBI-29`, `UNW-42`, `UNW-49`, `A-05`, `A-14`, `A-17`, `A-23`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_offset_edit(
    state: &mut EditorState,
    client_id: ClientId,
    request_id: String,
    capability: WebWriteCapability,
    expected_document_key: DocumentKey,
    expected_generation: u64,
    base_revision: BufferRevision,
    changes: &[ClientByteChange],
    label: String,
) -> Vec<Effect> {
    if !state.verify_web_capability(capability) {
        return answer(client_id, request_id, 1003, "web write capability denied");
    }
    if let Err((code, msg)) = validate_raw_changes(changes) {
        return answer(client_id, request_id, code, msg);
    }
    if state.document_key != Some(expected_document_key) {
        return answer(client_id, request_id, 1002, "wrong document");
    }
    let current_rev = state.document.revision();
    if state.document.generation() != expected_generation {
        return answer_revision_conflict(client_id, request_id, current_rev, "stale generation");
    }
    if current_rev != base_revision {
        state.last_outcome = Some(CoreOutcome::RevisionConflict {
            expected: base_revision,
            actual: current_rev,
        });
        return answer_revision_conflict(client_id, request_id, current_rev, "REVISION_CONFLICT");
    }

    let raw_len = state.document.rope().len_bytes();
    if raw_len > MAX_WEB_DOC_BYTES {
        return answer(client_id, request_id, 1006, "document over 1 MiB");
    }
    let Ok(raw) = state.document.rope().slice_to_string(0..raw_len) else {
        return answer(client_id, request_id, -32000, "failed to read document");
    };
    let Some(mapped) = map_client_changes_to_raw(&raw, changes) else {
        return answer(
            client_id,
            request_id,
            -32602,
            "change range out of bounds or off character boundary",
        );
    };

    let dominant = state.document.rope().line_endings().dominant();
    let mut expanded_insert_total = 0usize;
    let mut removed_total = 0usize;
    for (range, ins) in &mapped {
        removed_total = removed_total.saturating_add(range.end - range.start);
        expanded_insert_total =
            expanded_insert_total.saturating_add(expanded_insert_len(ins, dominant));
        if expanded_insert_total > MAX_WEB_DOC_BYTES {
            return answer(
                client_id,
                request_id,
                1006,
                "expanded insert exceeds 1 MiB limit",
            );
        }
    }
    let resulting_bytes = raw_len
        .saturating_sub(removed_total)
        .saturating_add(expanded_insert_total);
    if resulting_bytes > MAX_WEB_DOC_BYTES {
        return answer(
            client_id,
            request_id,
            1006,
            "resulting document exceeds 1 MiB limit",
        );
    }

    if let Some(err_effects) = check_modal_and_read_only(state, &client_id, &request_id) {
        return err_effects;
    }

    let (anchors, transient_ids, ops) = build_offset_edit_ops_and_anchors(base_revision, mapped);
    let history_label = if label.is_empty() {
        "browser edit".to_owned()
    } else {
        label
    };
    let transaction = Transaction {
        id: TransactionId(format!("web-{}-{request_id}", client_id.0)),
        origin: MutationOrigin::HumanCommand,
        base_revision,
        ops,
        metadata: TransactionMetadata {
            label: Some(history_label),
            selection: SelectionMetadataPair::default(),
        },
    };

    let effects = apply_with_anchors(state, client_id, request_id, transaction, anchors);
    if state.selection_publication.is_none() {
        for id in &transient_ids {
            let _ = state.anchors.remove(id);
        }
    }
    effects
}

fn run_web_history_command(
    state: &mut EditorState,
    client_id: ClientId,
    request_id: String,
    current_rev: BufferRevision,
    name: WebCommandName,
) -> Vec<Effect> {
    let Some(target) = current_target(state) else {
        return answer(client_id, request_id, -32000, "no document installed");
    };
    if state.installed_selection != SelectionMetadata::Absent {
        return answer(
            client_id,
            request_id,
            -32000,
            "document has a live selection; apply_transaction over IPC is unavailable",
        );
    }
    let cmd = match name {
        WebCommandName::Undo => AppCommand::SemanticUndo { target },
        WebCommandName::Redo => AppCommand::SemanticRedo { target },
        WebCommandName::Save => unreachable!(),
    };
    state.last_outcome = None;
    state.last_commit_rejection = None;
    let mut effects = crate::selection_publication::begin(state, cmd, None);
    let reply = match &state.last_outcome {
        Some(CoreOutcome::Committed(rev)) => vec![Effect::SendRpc {
            client_id,
            request_id,
            body: format!(
                "{{\"previous_revision\":{},\"revision\":{}}}",
                current_rev.get(),
                rev.get()
            ),
        }],
        Some(CoreOutcome::NothingToUndoOrRedo) => vec![Effect::SendRpc {
            client_id,
            request_id,
            body: format!("{{\"revision\":{}}}", current_rev.get()),
        }],
        Some(CoreOutcome::ReadOnlyDenied) => answer(client_id, request_id, 1007, "READ_ONLY"),
        Some(CoreOutcome::ConflictModalActive | CoreOutcome::RecoveryModalActive) => {
            answer(client_id, request_id, 1005, "modal active")
        }
        Some(CoreOutcome::StaleHistory) => {
            answer(client_id, request_id, -32000, "stale history entry")
        }
        Some(CoreOutcome::Rejected(reason)) => answer(
            client_id,
            request_id,
            -32000,
            &format!("rejected: {reason}"),
        ),
        _ => answer(client_id, request_id, -32000, "command was not applied"),
    };
    effects.extend(reply);
    effects
}

/// Handles `RpcRequest::WebCommand` (`Undo`, `Redo`, `Save`) in the reducer
/// (`F-060-EVT-14`..`16`, `UBI-29`, `UNW-42`, `A-05`, `A-17`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_command(
    state: &mut EditorState,
    client_id: ClientId,
    request_id: String,
    capability: WebWriteCapability,
    expected_document_key: DocumentKey,
    expected_generation: u64,
    base_revision: BufferRevision,
    name: WebCommandName,
) -> Vec<Effect> {
    if !state.verify_web_capability(capability) {
        return answer(client_id, request_id, 1003, "web write capability denied");
    }
    if state.document_key != Some(expected_document_key) {
        return answer(client_id, request_id, 1002, "wrong document");
    }
    let current_rev = state.document.revision();
    if state.document.generation() != expected_generation {
        return answer_revision_conflict(client_id, request_id, current_rev, "stale generation");
    }
    if current_rev != base_revision {
        state.last_outcome = Some(CoreOutcome::RevisionConflict {
            expected: base_revision,
            actual: current_rev,
        });
        return answer_revision_conflict(client_id, request_id, current_rev, "REVISION_CONFLICT");
    }
    if let Some(err_effects) = check_modal_and_read_only(state, &client_id, &request_id) {
        return err_effects;
    }

    match name {
        WebCommandName::Undo | WebCommandName::Redo => {
            run_web_history_command(state, client_id, request_id, current_rev, name)
        }
        WebCommandName::Save => {
            if state.path_key.is_none() || state.is_detached() {
                return answer(
                    client_id,
                    request_id,
                    -32000,
                    "cannot save untitled or detached document from browser",
                );
            }
            state.last_outcome = None;
            let mut effects = crate::reducer::start_save(state);
            if let Some(CoreOutcome::Rejected(reason)) = &state.last_outcome {
                return answer(
                    client_id,
                    request_id,
                    -32000,
                    &format!("rejected: {reason}"),
                );
            }
            effects.push(Effect::SendRpc {
                client_id,
                request_id,
                body: format!("{{\"revision\":{}}}", current_rev.get()),
            });
            effects
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use editxr_document::{
        Affinity, BufferRevision, ClientId, DocumentRope, DocumentState, MutationOrigin,
        SelectionDirection, SelectionEndpoint, SelectionMetadata, SelectionSnapshot,
    };

    use crate::client_text::{ClientByteChange, MAX_WEB_DOC_BYTES};
    use crate::command::{AppCommand, RpcEnvelope, RpcRequest, WebCommandName};
    use crate::effect::Effect;
    use crate::reducer::reduce;
    use crate::state::{
        ConflictModal, DiskIdentity, DocumentKey, EditorState, PathKey, RecoveryDiskMatch,
        RecoveryModal,
    };
    use crate::web_capability::WebWriteCapability;

    fn opened_web_state(content: &str) -> (EditorState, DocumentKey, WebWriteCapability) {
        let key = DocumentKey {
            editor_instance_id: 42,
            open_generation: 1,
        };
        let path_key = PathKey {
            canonical_path: PathBuf::from("/tmp/docA.md"),
            path_generation: 1,
        };
        let mut state = EditorState {
            document: DocumentState::new(
                DocumentRope::from_bytes(content.as_bytes()).expect("valid utf-8"),
            ),
            editor_instance_id: Some(42),
            last_open_generation: 1,
            document_key: Some(key),
            path_key: Some(path_key),
            disk_identity: Some(DiskIdentity {
                len: content.len() as u64,
                modified: None,
                unix_ids: Some((1, 100)),
                content_sha256: None,
            }),
            path_verified: true,
            ..EditorState::default()
        };
        let cap = state.enable_web_session();
        (state, key, cap)
    }

    fn send_rpc(state: &mut EditorState, request: RpcRequest) -> (Vec<Effect>, String) {
        let effects = reduce(
            state,
            AppCommand::Rpc(RpcEnvelope {
                client_id: ClientId("web:1".into()),
                request_id: "req-1".into(),
                request,
            }),
        );
        let body = effects
            .iter()
            .find_map(|e| match e {
                Effect::SendRpc { body, .. } => Some(body.clone()),
                _ => None,
            })
            .expect("RPC must emit SendRpc reply");
        (effects, body)
    }

    fn single_insert(
        capability: WebWriteCapability,
        expected_document_key: DocumentKey,
        expected_generation: u64,
        base_revision: u64,
        insert: &str,
    ) -> RpcRequest {
        RpcRequest::WebOffsetEdit {
            capability,
            expected_document_key,
            expected_generation,
            base_revision: BufferRevision::from_u64(base_revision),
            changes: vec![ClientByteChange {
                range: 0..0,
                insert: insert.to_owned(),
            }],
            label: "browser edit".into(),
        }
    }

    // traceability: F-060 - F-060-UBI-15/UBI-17/EVT-08/STA-06 browser offset edit commits as HumanCommand with label "browser edit", preserves CRLF, marks dirty, and cleans transient anchors
    // mutant: commit with Agent origin, omit browser edit label, or leave transient anchors behind
    #[test]
    fn web_offset_edit_commits_human_command_preserves_crlf_and_cleans_anchors() {
        let (mut state, key, cap) = opened_web_state("alpha\r\nbeta\r\n");
        let doc_gen = state.document.generation();
        assert!(state.document.is_clean());
        assert!(state.anchors.is_empty());

        let (_, body) = send_rpc(
            &mut state,
            RpcRequest::WebOffsetEdit {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(0),
                changes: vec![ClientByteChange {
                    range: 6..10,
                    insert: "BETA\n2".into(),
                }],
                label: "browser edit".into(),
            },
        );
        assert_eq!(body, r#"{"previous_revision":0,"revision":1}"#);
        assert_eq!(
            String::from_utf8(state.document.rope().to_bytes()).unwrap(),
            "alpha\r\nBETA\r\n2\r\n"
        );
        assert!(
            !state.document.is_clean(),
            "buffer must be dirty after edit"
        );
        assert!(
            state.anchors.is_empty(),
            "transient web anchors must be cleaned up after commit"
        );

        let entry = state
            .document
            .history()
            .applied()
            .last()
            .expect("history entry recorded");
        assert_eq!(entry.origin, MutationOrigin::HumanCommand);
        assert_eq!(
            entry.forward.metadata.label.as_deref(),
            Some("browser edit")
        );

        let (_, snap) = send_rpc(
            &mut state,
            RpcRequest::WebSnapshot {
                capability: cap,
                expected_document_key: key,
                expected_generation: Some(doc_gen),
            },
        );
        assert!(snap.contains(r#""revision":1"#), "snap: {snap}");
        assert!(snap.contains(r#""doc_read_only":false"#), "snap: {snap}");
        assert!(
            snap.contains(r#""text":"alpha\nBETA\n2\n""#),
            "LF snapshot text expected, got: {snap}"
        );
    }

    // traceability: F-060 - F-060-UBI-39/UBI-40/UNW-42 U2 capability and cross-tab/reload TOCTOU refusal without mutation or confidentiality leak
    // mutant: M1 omit expected_document_key check; M2 omit expected_generation check
    #[test]
    fn web_requests_refuse_wrong_capability_tab_switch_and_reload_toctou() {
        let (mut state, key_a, cap_a) = opened_web_state("secret doc A");
        let gen_a = state.document.generation();

        // 1. Foreign capability (1003) beats wrong doc key
        let mut other = EditorState::default();
        let foreign_cap = other.enable_web_session();
        let (_, bad_cap) = send_rpc(
            &mut state,
            RpcRequest::WebSnapshot {
                capability: foreign_cap,
                expected_document_key: DocumentKey {
                    editor_instance_id: 999,
                    open_generation: 999,
                },
                expected_generation: None,
            },
        );
        assert!(bad_cap.contains(r#""code":1003"#), "{bad_cap}");
        assert!(!bad_cap.contains("secret doc A"));

        // 2. Cross-tab TOCTOU (A-17 / M1): active tab switches to docB at rev 0
        state.document_key = Some(DocumentKey {
            editor_instance_id: 42,
            open_generation: 2,
        });
        state.document =
            DocumentState::new(DocumentRope::from_bytes(b"CONFIDENTIAL DOC B").expect("utf-8"));
        let gen_b = state.document.generation();

        let (_, edit_err) = send_rpc(&mut state, single_insert(cap_a, key_a, gen_b, 0, "PWN"));
        assert!(edit_err.contains(r#""code":1002"#), "{edit_err}");
        assert_eq!(state.document.rope().to_bytes(), b"CONFIDENTIAL DOC B");

        let (save_fx, save_err) = send_rpc(
            &mut state,
            RpcRequest::WebCommand {
                capability: cap_a,
                expected_document_key: key_a,
                expected_generation: gen_b,
                base_revision: BufferRevision::from_u64(0),
                name: WebCommandName::Save,
            },
        );
        assert!(save_err.contains(r#""code":1002"#), "{save_err}");
        assert!(!save_fx
            .iter()
            .any(|e| matches!(e, Effect::WriteFile { .. })));

        let (_, snap_err) = send_rpc(
            &mut state,
            RpcRequest::WebSnapshot {
                capability: cap_a,
                expected_document_key: key_a,
                expected_generation: None,
            },
        );
        assert!(snap_err.contains(r#""code":1002"#), "{snap_err}");
        assert!(!snap_err.contains("CONFIDENTIAL DOC B"));

        // 3. Reload generation mismatch (A-17 / M2)
        state.document_key = Some(key_a);
        state.document =
            DocumentState::new(DocumentRope::from_bytes(b"reloaded A").expect("utf-8"));
        assert_ne!(state.document.generation(), gen_a);
        let (_, gen_err) = send_rpc(&mut state, single_insert(cap_a, key_a, gen_a, 0, "X"));
        assert!(gen_err.contains(r#""code":1001"#), "{gen_err}");
        assert_eq!(state.document.rope().to_bytes(), b"reloaded A");
    }

    // traceability: F-060 - F-060-UBI-29/STA-01/STA-04/UNW-42 U2 strict check precedence: 1001 before 1005 before 1007 on edits and WebCommand
    // mutant: M3 omit base_revision check on WebCommand; M5 swap 1007 before 1001
    #[test]
    fn web_requests_enforce_revision_modal_readonly_precedence() {
        let (mut state, key, cap) = opened_web_state("body");
        let doc_gen = state.document.generation();

        state.set_read_only(true);
        state.conflict_modal = Some(ConflictModal {
            local_revision: BufferRevision::from_u64(0),
            path_key: PathKey {
                canonical_path: PathBuf::from("/tmp/docA.md"),
                path_generation: 1,
            },
            disk_identity: DiskIdentity {
                len: 4,
                modified: None,
                unix_ids: Some((1, 1)),
                content_sha256: None,
            },
        });

        // Stale revision (1001) beats modal (1005) and read-only (1007)
        let (_, rev_err) = send_rpc(&mut state, single_insert(cap, key, doc_gen, 99, "X"));
        assert!(rev_err.contains(r#""code":1001"#), "{rev_err}");
        assert!(rev_err.contains(r#""actual_revision":0"#), "{rev_err}");

        // Stale base_revision on WebCommand::Undo / Redo / Save returns 1001 (M3)
        for cmd in [
            WebCommandName::Undo,
            WebCommandName::Redo,
            WebCommandName::Save,
        ] {
            let (_, cmd_err) = send_rpc(
                &mut state,
                RpcRequest::WebCommand {
                    capability: cap,
                    expected_document_key: key,
                    expected_generation: doc_gen,
                    base_revision: BufferRevision::from_u64(5),
                    name: cmd,
                },
            );
            assert!(cmd_err.contains(r#""code":1001"#), "{cmd_err}");
        }

        // Matching revision: conflict modal (1005) beats read-only (1007)
        let (_, conflict_err) = send_rpc(&mut state, single_insert(cap, key, doc_gen, 0, "X"));
        assert!(conflict_err.contains(r#""code":1005"#), "{conflict_err}");

        // Recovery modal also returns 1005
        state.conflict_modal = None;
        state.recovery_modal = Some(RecoveryModal {
            canonical_path: PathBuf::from("/tmp/docA.md"),
            recovered_revision: BufferRevision::from_u64(1),
            disk_status: RecoveryDiskMatch::DiskUnchanged,
            record_path: PathBuf::from("/tmp/rec"),
            recovered_content: "body".into(),
            disk_content: Some("body".into()),
        });
        let (_, recovery_err) = send_rpc(&mut state, single_insert(cap, key, doc_gen, 0, "X"));
        assert!(recovery_err.contains(r#""code":1005"#), "{recovery_err}");

        // Clear recovery modal -> read-only returns 1007
        state.recovery_modal = None;
        let (_, ro_err) = send_rpc(&mut state, single_insert(cap, key, doc_gen, 0, "X"));
        assert!(ro_err.contains(r#""code":1007"#), "{ro_err}");
        assert_eq!(state.document.revision(), BufferRevision::from_u64(0));
    }

    // traceability: F-060 - F-060-UNW-49/A-23 reducer enforces post-CRLF 1 MiB insert and resulting document caps without mutation
    // mutant: M4 check only pre-CRLF LF bytes instead of post-CRLF expanded bytes
    #[test]
    fn web_offset_edit_enforces_post_crlf_insert_and_resulting_doc_caps() {
        let (mut crlf_state, key1, cap1) = opened_web_state("line1\r\nline2\r\n");
        let gen1 = crlf_state.document.generation();
        let lf_600k = "\n".repeat(600 * 1024);
        assert!(lf_600k.len() < MAX_WEB_DOC_BYTES);
        let (_, crlf_err) = send_rpc(
            &mut crlf_state,
            single_insert(cap1, key1, gen1, 0, &lf_600k),
        );
        assert!(crlf_err.contains(r#""code":1006"#), "{crlf_err}");
        assert_eq!(crlf_state.document.revision(), BufferRevision::from_u64(0));
        assert_eq!(crlf_state.document.rope().to_bytes(), b"line1\r\nline2\r\n");

        let doc_900k = "a".repeat(900 * 1024);
        let (mut big_state, key2, cap2) = opened_web_state(&doc_900k);
        let gen2 = big_state.document.generation();
        let (_, grow_err) = send_rpc(
            &mut big_state,
            single_insert(cap2, key2, gen2, 0, &"b".repeat(200 * 1024)),
        );
        assert!(grow_err.contains(r#""code":1006"#), "{grow_err}");
        assert_eq!(big_state.document.revision(), BufferRevision::from_u64(0));
        assert_eq!(big_state.document.rope().len_bytes(), 900 * 1024);
    }

    // traceability: F-060 - F-060-EVT-14/EVT-15/EVT-16/UNW-33 WebCommand Undo/Redo/Save and -32000 live-selection passthrough
    // mutant: drop Undo/Redo/Save reducer dispatch or swallow -32000 live-selection message
    #[test]
    fn web_command_runs_undo_redo_save_and_passes_through_live_selection_error() {
        let (mut state, key, cap) = opened_web_state("hello");
        let doc_gen = state.document.generation();

        let (_, empty_undo) = send_rpc(
            &mut state,
            RpcRequest::WebCommand {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(0),
                name: WebCommandName::Undo,
            },
        );
        assert_eq!(empty_undo, r#"{"revision":0}"#);

        let (_, edit_ok) = send_rpc(
            &mut state,
            RpcRequest::WebOffsetEdit {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(0),
                changes: vec![ClientByteChange {
                    range: 5..5,
                    insert: " world".into(),
                }],
                label: "browser edit".into(),
            },
        );
        assert_eq!(edit_ok, r#"{"previous_revision":0,"revision":1}"#);
        assert_eq!(state.document.rope().to_bytes(), b"hello world");

        let (_, undo_ok) = send_rpc(
            &mut state,
            RpcRequest::WebCommand {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(1),
                name: WebCommandName::Undo,
            },
        );
        assert_eq!(undo_ok, r#"{"previous_revision":1,"revision":2}"#);
        assert_eq!(state.document.rope().to_bytes(), b"hello");

        let (_, redo_ok) = send_rpc(
            &mut state,
            RpcRequest::WebCommand {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(2),
                name: WebCommandName::Redo,
            },
        );
        assert_eq!(redo_ok, r#"{"previous_revision":2,"revision":3}"#);
        assert_eq!(state.document.rope().to_bytes(), b"hello world");

        let (save_effects, save_ok) = send_rpc(
            &mut state,
            RpcRequest::WebCommand {
                capability: cap,
                expected_document_key: key,
                expected_generation: doc_gen,
                base_revision: BufferRevision::from_u64(3),
                name: WebCommandName::Save,
            },
        );
        assert_eq!(save_ok, r#"{"revision":3}"#);
        assert!(save_effects
            .iter()
            .any(|e| matches!(e, Effect::WriteFile { .. })));

        state.installed_selection = SelectionMetadata::Present(SelectionSnapshot {
            anchor: SelectionEndpoint {
                byte_offset: 0,
                affinity: Affinity::Before,
            },
            active: SelectionEndpoint {
                byte_offset: 5,
                affinity: Affinity::After,
            },
            direction: SelectionDirection::Forward,
        });
        state.selection_revision = state.document.revision();
        let (_, sel_err) = send_rpc(&mut state, single_insert(cap, key, doc_gen, 3, "!"));
        assert!(sel_err.contains(r#""code":-32000"#), "{sel_err}");
        assert!(
            sel_err.contains(
                "document has a live selection; apply_transaction over IPC is unavailable"
            ),
            "{sel_err}"
        );
    }
}
