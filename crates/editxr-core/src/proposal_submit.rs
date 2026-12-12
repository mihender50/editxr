//! Non-mutating local IPC proposal admission (F-026). Acceptance is a separate UI slice.

use editxr_document::{ClientId, CommitRejection, OpRejection, Transaction};

use crate::effect::Effect;
use crate::state::{EditorState, PendingAgentProposal};

pub(crate) fn submit(
    state: &mut EditorState,
    client_id: &ClientId,
    request_id: &str,
    workspace_id: String,
    transaction: Transaction,
) -> Vec<Effect> {
    let error = |code, message| {
        reply(
            client_id,
            request_id,
            format!("{{\"error\":{{\"code\":{code},\"message\":\"{message}\"}}}}"),
        )
    };
    let Some(document_key) = state.document_key else {
        return error(-32000, "no document installed");
    };
    if workspace_id != state.workspace_id().unwrap_or("default") {
        return error(1002, "WORKSPACE_MISMATCH");
    }
    if transaction.base_revision != state.document.revision() {
        return error(1001, "REVISION_CONFLICT");
    }
    if state.agent_proposals.len() >= 32 {
        return error(1006, "proposal storage full; reopen document to clear");
    }
    let Some(id) = state.agent_proposal_sequence.checked_add(1) else {
        return error(1006, "proposal identity exhausted");
    };
    // Validate on a staged view only; dropping this token cannot publish source,
    // mutate anchors, add history, or dirty the document.
    if let Err(rejection) = state
        .document
        .prepare_forward_publication(&transaction, &state.anchors)
    {
        return match rejection {
            CommitRejection::InvalidOperation {
                reason:
                    OpRejection::UnknownAnchor { .. } | OpRejection::BlockRelativePosition { .. },
                ..
            } => error(1004, "INVALID_ANCHOR"),
            CommitRejection::TooManyOps { .. } | CommitRejection::PayloadTooLarge { .. } => {
                error(1006, "proposal exceeds transaction limits")
            }
            _ => error(-32602, "invalid proposal operations"),
        };
    }
    state.agent_proposals.push(PendingAgentProposal {
        id,
        author: client_id.clone(),
        workspace_id,
        document_key,
        path_key: state.path_key.clone(),
        transaction,
    });
    state.agent_proposal_sequence = id;
    reply(
        client_id,
        request_id,
        format!(
            "{{\"proposal_id\":{id},\"status\":\"pending\",\"revision\":{}}}",
            state.document.revision().get()
        ),
    )
}

fn reply(client_id: &ClientId, request_id: &str, body: String) -> Vec<Effect> {
    vec![Effect::SendRpc {
        client_id: client_id.clone(),
        request_id: request_id.into(),
        body,
    }]
}
