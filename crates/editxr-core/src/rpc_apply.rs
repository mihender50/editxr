//! `document.apply_transaction` over local IPC (spec §19A, F-017, ADR-390-010 D2).
//!
//! The listener has already checked the client's capability and parsed the
//! wire request into a [`Transaction`]. This module admits it through the same
//! publication path a keystroke edit takes ([`crate::selection_publication`]),
//! so there is one commit, one undo step and one revision bump, and the answer
//! is built from what the reducer actually did.

use std::fmt::Write as _;

use editxr_document::{
    Anchor, ClientId, CommitRejection, OpRejection, SelectionMetadata, Transaction,
};

use crate::command::AppCommand;
use crate::effect::Effect;
use crate::state::{CoreOutcome, EditorState, SourceTarget};

pub(crate) fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn answer(
    client_id: ClientId,
    request_id: String,
    code: i64,
    message: &str,
) -> Vec<Effect> {
    vec![Effect::SendRpc {
        client_id,
        request_id,
        body: format!(
            "{{\"error\":{{\"code\":{code},\"message\":{}}}}}",
            json_string(message)
        ),
    }]
}

pub(crate) fn current_target(state: &EditorState) -> Option<SourceTarget> {
    let document_key = state.document_key?;
    match state.path_key.clone() {
        Some(path_key) => Some(SourceTarget {
            document_key,
            path_key,
        }),
        None if state.path_detached => Some(SourceTarget::detached(document_key)),
        None => Some(SourceTarget::untitled(document_key)),
    }
}

/// Admits one RPC transaction and answers the client in the same reduction.
///
/// Workspace, expected-revision and modal checks have already run in the
/// reducer's `ApplyTransaction` arm; the commit below happens in the same
/// call, so nothing can change the revision between check and commit.
pub(crate) fn apply(
    state: &mut EditorState,
    client_id: ClientId,
    request_id: String,
    transaction: Transaction,
) -> Vec<Effect> {
    apply_with_anchors(state, client_id, request_id, transaction, Vec::new())
}

/// Admits one RPC transaction carrying transient anchors (`F-060-UBI-15`, `IDR-04`).
pub(crate) fn apply_with_anchors(
    state: &mut EditorState,
    client_id: ClientId,
    request_id: String,
    transaction: Transaction,
    anchors: Vec<Anchor>,
) -> Vec<Effect> {
    let Some(target) = current_target(state) else {
        return answer(client_id, request_id, -32000, "no document installed");
    };
    // A present selection is repaired off-thread and published later, which
    // would leave this request unanswered. The production editor installs no
    // selection; refuse rather than hang the client.
    if state.installed_selection != SelectionMetadata::Absent {
        return answer(
            client_id,
            request_id,
            -32000,
            "document has a live selection; apply_transaction over IPC is unavailable",
        );
    }
    let previous = state.document.revision();
    state.last_outcome = None;
    state.last_commit_rejection = None;
    let effects = crate::selection_publication::begin(
        state,
        AppCommand::SemanticEdit {
            target,
            transaction,
            anchors,
        },
        None,
    );
    // With the selection Absent `begin` publishes synchronously and returns no
    // effects. Whatever it returns is kept and runs ahead of the answer, so a
    // commit is never reported as a failure and an effect is never dropped.
    let mut out = effects;
    out.extend(reply(state, previous, client_id, request_id));
    out
}

fn reply(
    state: &EditorState,
    previous: editxr_document::BufferRevision,
    client_id: ClientId,
    request_id: String,
) -> Vec<Effect> {
    match (&state.last_outcome, &state.last_commit_rejection) {
        (Some(CoreOutcome::Committed(revision)), _) => vec![Effect::SendRpc {
            client_id,
            request_id,
            body: format!(
                "{{\"previous_revision\":{},\"revision\":{}}}",
                previous.get(),
                revision.get()
            ),
        }],
        (Some(CoreOutcome::ReadOnlyDenied), _) => answer(client_id, request_id, 1007, "READ_ONLY"),
        (Some(CoreOutcome::ConflictModalActive | CoreOutcome::RecoveryModalActive), _) => {
            answer(client_id, request_id, 1005, "modal active")
        }
        (
            _,
            Some(CommitRejection::InvalidOperation {
                reason:
                    OpRejection::UnknownAnchor { .. } | OpRejection::BlockRelativePosition { .. },
                ..
            }),
        ) => answer(client_id, request_id, 1004, "INVALID_ANCHOR"),
        (_, Some(CommitRejection::InvalidOperation { .. })) => {
            answer(client_id, request_id, -32602, "invalid operation")
        }
        (Some(CoreOutcome::Rejected(reason)), _) => answer(
            client_id,
            request_id,
            -32000,
            &format!("rejected: {reason}"),
        ),
        _ => answer(client_id, request_id, -32000, "transaction was not applied"),
    }
}

#[cfg(test)]
mod tests {
    use super::json_string;

    // traceability: untraced - F-017 apply_transaction over IPC, JSON string escaping of an error message; manifest row needs the protected spec/traceability/features.yaml
    #[test]
    fn error_messages_are_escaped_as_json_not_as_rust_debug() {
        assert_eq!(json_string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(json_string("\u{1b}\n"), r#""\u001b\u000a""#);
        assert_eq!(json_string("\u{200b}é"), "\"\u{200b}é\"");
    }
}
