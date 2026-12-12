//! Tests for F-033/F-035 Save As existence contract.
//!
//! The reducer cannot check whether a destination path already exists: doing
//! so would be IO, and the reducer must stay pure. So it cannot itself decide
//! "this file is/is not on disk" as a fact. Today, when no disk identity is
//! known, the Save As confirm arm invents one anyway: an all-zero
//! `DiskIdentity` standing in for "the file does not exist". That is a claim
//! about disk state the reducer never observed. The correct shape is for the
//! reducer to declare its expectation (`the destination must not exist`) and
//! let the future executor that owns disk IO enforce it.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, InputEvent, SaveAsChoice};
use editxr_core::effect::{Effect, WriteExpectation};
use editxr_core::reducer::reduce;
use editxr_core::state::{DiskIdentity, EditorState};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, ClientId, EditOp, LogicalPosition, MutationOrigin,
    Transaction, TransactionId, TransactionMetadata,
};

/// Commits a local insert directly against the document, bypassing the
/// reducer's `SemanticEdit` admission (mirrors `untitled_tests.rs`, since an
/// untitled document has no `path_key` for `target_matches` to compare against).
fn commit_insert(state: &mut EditorState, text: &str) {
    let rev = state.document.revision();
    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("doc_start".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let tx = Transaction {
        id: TransactionId("tx-insert".into()),
        base_revision: rev,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("test".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("doc_start".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }],
    };
    let prepared = state
        .document
        .prepare_forward_publication(&tx, &state.anchors)
        .expect("prepare tx");
    let outcome = state
        .document
        .finalize_publication(prepared, &mut state.anchors)
        .expect("finalize tx");
    state.last_outcome = Some(editxr_core::state::CoreOutcome::Committed(
        outcome.commit.revision,
    ));
}

/// Drives an untitled, dirty document through Ctrl+S then Save As confirm,
/// returning the single effect the confirm arm produced.
fn confirm_save_as(dest: &str) -> Effect {
    let mut state = EditorState::new_untitled();
    commit_insert(&mut state, "content");
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+s".to_string())),
    );
    assert!(state.is_save_as_modal_active());
    let effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from(dest))),
    );
    let [effect]: [Effect; 1] = effects
        .try_into()
        .unwrap_or_else(|_| panic!("save as confirm must emit exactly one write effect"));
    effect
}

#[test]
fn save_as_confirm_must_not_fabricate_zero_disk_identity() {
    let effect = confirm_save_as("untitled-destination.md");
    let Effect::WriteFile { expected, .. } = &effect else {
        panic!("expected a WriteFile effect from save as confirm");
    };
    // A never-observed disk fact must not be reported as an all-zero identity.
    let fabricated_zero_identity = matches!(
        expected,
        WriteExpectation::Existing(DiskIdentity {
            len: 0,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        })
    );
    assert!(
        !fabricated_zero_identity,
        "save as confirm invented a zero disk identity instead of \
         declaring a non-existence expectation"
    );
}

#[test]
fn save_as_confirm_declares_new_write_expectation() {
    let effect = confirm_save_as("declares-new-expectation.md");
    let Effect::WriteFile { expected, .. } = &effect else {
        panic!("expected a WriteFile effect from save as confirm");
    };
    assert_eq!(*expected, WriteExpectation::New);
}
