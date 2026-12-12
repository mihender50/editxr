//! `document.apply_transaction` in the reducer (F-017, ADR-390-010 D2): the
//! cases the socket tests in `editxr-ipc` cannot reach.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, OpenLoaded, RpcEnvelope, RpcRequest};
use editxr_core::effect::Effect;
use editxr_core::reducer::reduce;
use editxr_core::state::{DiskIdentity, DocumentKey, EditorState, PathKey};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, ClientId, DocumentRope, EditOp,
    LogicalPosition, MutationOrigin, SelectionDirection, SelectionEndpoint, SelectionMetadata,
    SelectionSnapshot, Transaction, TransactionId, TransactionMetadata,
};

fn open(read_only: bool) -> EditorState {
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("a1".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let mut state = EditorState::default();
    let effects = reduce(
        &mut state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: DocumentKey {
                editor_instance_id: 1,
                open_generation: 1,
            },
            path_key: PathKey {
                canonical_path: PathBuf::from("/doc.md"),
                path_generation: 1,
            },
            identity: DiskIdentity {
                len: 4,
                modified: None,
                unix_ids: None,
                content_sha256: Some([1; 32]),
            },
            rope: DocumentRope::from_bytes(b"abc\n").expect("rope"),
            anchors,
            read_only,
        })),
    );
    assert!(effects.is_empty());
    state
}

fn apply(state: &mut EditorState) -> String {
    let transaction = Transaction {
        id: TransactionId("t".into()),
        origin: MutationOrigin::Agent {
            client_id: ClientId("ipc_1".into()),
        },
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("a1".into()),
                affinity: Affinity::After,
            },
            text: "X".into(),
        }],
        metadata: TransactionMetadata::default(),
    };
    let effects = reduce(
        state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("ipc_1".into()),
            request_id: "1".into(),
            request: RpcRequest::apply_tx(transaction),
        }),
    );
    let [Effect::SendRpc { body, .. }] = effects.as_slice() else {
        panic!("exactly one SendRpc, got {effects:?}");
    };
    body.clone()
}

// traceability: untraced - F-017 apply_transaction over IPC, a document with a live selection refuses the RPC edit and answers at once, never hanging the client; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_live_selection_is_refused_with_an_answer_and_no_edit() {
    let mut state = open(false);
    let endpoint = SelectionEndpoint {
        byte_offset: 1,
        affinity: Affinity::After,
    };
    state.installed_selection = SelectionMetadata::Present(SelectionSnapshot {
        anchor: endpoint,
        active: endpoint,
        direction: SelectionDirection::Collapsed,
    });
    let body = apply(&mut state);
    assert!(body.starts_with("{\"error\":{\"code\":-32000"), "{body}");
    assert!(state.selection_publication.is_none(), "no flight was left");
    assert_eq!(state.document.rope().to_bytes(), b"abc\n");
    assert_eq!(state.document.revision().get(), 0);
}

// traceability: untraced - F-017 apply_transaction over IPC, a read-only document refuses the RPC edit with READ_ONLY; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn a_read_only_document_answers_read_only_and_is_unchanged() {
    let mut state = open(true);
    let body = apply(&mut state);
    assert_eq!(
        body,
        "{\"error\":{\"code\":1007,\"message\":\"READ_ONLY\"}}"
    );
    assert_eq!(state.document.rope().to_bytes(), b"abc\n");
}

// traceability: untraced - F-017 apply_transaction over IPC, an accepted RPC edit answers with the previous and new revision; manifest row needs the protected spec/traceability/features.yaml
#[test]
fn an_accepted_edit_answers_previous_and_new_revision() {
    let mut state = open(false);
    let body = apply(&mut state);
    assert_eq!(body, "{\"previous_revision\":0,\"revision\":1}");
    assert_eq!(state.document.rope().to_bytes(), b"Xabc\n");
}
