//! EX-108-B2: can the core accept a HUMAN typed edit at all?
//!
//! The reducer's `SemanticEdit` path is guarded by
//! `selection_publication.rs`, which refuses any transaction whose origin is
//! not `Agent | Recovery | DiskReload` with "local semantic edit awaits the
//! integrated input kernel". These controls pin what that refusal costs and
//! what admitting the two human origins must buy.
//!
//! Nothing in this file asserts anything about the *app*. B2's app-side
//! migration is a separate unit; this is the core capability it needs.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, OpenLoaded};
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SourceTarget,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, DocumentRope, EditOp, LogicalPosition,
    MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

const INSTANCE: u128 = 7;

fn identity() -> DiskIdentity {
    DiskIdentity {
        len: 0,
        modified: None,
        unix_ids: None,
        content_sha256: None,
    }
}

fn document_key() -> DocumentKey {
    DocumentKey {
        editor_instance_id: INSTANCE,
        open_generation: 1,
    }
}

fn path_key() -> PathKey {
    PathKey {
        canonical_path: PathBuf::from("/canonical/document.md"),
        path_generation: 1,
    }
}

fn target() -> SourceTarget {
    SourceTarget {
        document_key: document_key(),
        path_key: path_key(),
    }
}

fn cursor_anchor_at(offset: usize) -> Anchor {
    Anchor {
        id: AnchorId("cursor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(offset),
    }
}

/// Opens an empty document, seeding `anchors` as the installed table.
fn open_with(state: &mut EditorState, anchors: AnchorTable) {
    let effects = reduce(
        state,
        AppCommand::OpenInstalled(Box::new(OpenLoaded {
            document_key: document_key(),
            path_key: path_key(),
            identity: identity(),
            rope: DocumentRope::from_bytes(b"").unwrap(),
            anchors,
            // Added by the merge with #138 (p1's B1.5), which made
            // `EditorState.read_only` come from the open. These controls
            // type into the document, so they must open writable -- with
            // `true`, `semantic_allowed` would return `ReadOnlyDenied`
            // before the origin gate was ever reached and both tests would
            // pass or fail for the wrong reason.
            read_only: false,
        })),
    );
    assert_eq!(
        effects,
        [] as [editxr_core::effect::Effect; 0],
        "the open itself must emit no effects"
    );
}

/// One keystroke, as `EditorApp::insert_char` already builds it today
/// (`editor.rs:716-728`): a `HumanInput` transaction inserting one character
/// at the cursor anchor.
fn keystroke(state: &EditorState, text: &str) -> Transaction {
    Transaction {
        id: TransactionId(format!("ins-{}", state.document.revision().get())),
        origin: MutationOrigin::HumanInput,
        base_revision: state.document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("cursor".into()),
                affinity: Affinity::After,
            },
            text: text.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    }
}

// EX-108-B2 RED1. Behavioural, not missing-API: this compiles today and fails
// on its assertion, because the gate at `selection_publication.rs:59-69`
// rejects `MutationOrigin::HumanInput` and the document is left untouched.
// The anchor is seeded through `OpenLoaded.anchors`, which is the only way a
// table reaches core today, so nothing here depends on RED2's new field --
// this test isolates the ORIGIN question by itself.
// traceability: untraced - EX-108-B2 RED1, the reducer refuses human typed input until B2 admits it
#[test]
fn a_human_typed_edit_reaches_the_document_through_the_reducer() {
    let mut state = EditorState::default();
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(cursor_anchor_at(0));
    open_with(&mut state, anchors);

    let transaction = keystroke(&state, "a");
    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: target(),
            transaction,
            anchors: Vec::new(),
        },
    );

    assert_eq!(
        effects,
        [] as [editxr_core::effect::Effect; 0],
        "a typed edit with no selection takes the inline publish path and emits no effect"
    );
    assert_eq!(
        state.document.rope().to_bytes(),
        b"a".to_vec(),
        "a human keystroke must reach the document through the single writer"
    );
}

// EX-108-B2 RED2. Missing API: `AppCommand::SemanticEdit` has exactly two
// fields, `target` and `transaction` (`command.rs:89-94`), so the `anchors`
// field below does not exist and this does not compile.
//
// Why it must: production opens with an EMPTY anchor table -- B1's
// `open_loaded` passes `AnchorTable::new()`, because nothing on disk produces
// anchors -- and `EditorState.anchors` is documented "changed only during
// reducer commits" (`state.rs:498`), so the app may not reach in and place a
// cursor anchor itself. Without a way to carry one, every typed edit
// references an anchor that is not in the table, `prepare_forward_publication`
// rejects it, and typing silently does nothing.
// traceability: untraced - EX-108-B2 RED2, no command can carry the anchors an edit needs
#[test]
fn a_typed_edit_installs_the_cursor_anchor_it_carries() {
    let mut state = EditorState::default();
    // Exactly what production does: open with no anchors at all.
    open_with(&mut state, AnchorTable::new());

    // A LIST, not a table: `AnchorTable` exposes no iterator, so a carried
    // table could only be merged by replacing the live one wholesale, which
    // would silently drop anchors the reducer is already maintaining. "Install
    // these" is also the honest description of what a keystroke needs.
    let carried = vec![cursor_anchor_at(0)];

    // `HumanCommand`, not `HumanInput`, deliberately. It is the origin
    // `commit_consent_preview` already carries (`editor.rs:988`), so the two
    // controls between them cover both human origins the gate now admits --
    // and it lets ONE mutation run separate the two mechanisms, because
    // removing `HumanInput` from the admit list reddens RED1 without
    // touching this test, whose red can then only come from the anchors.
    let mut transaction = keystroke(&state, "a");
    transaction.origin = MutationOrigin::HumanCommand;

    let effects = reduce(
        &mut state,
        AppCommand::SemanticEdit {
            target: target(),
            transaction,
            anchors: carried,
        },
    );

    assert_eq!(
        effects,
        [] as [editxr_core::effect::Effect; 0],
        "the inline publish path emits no effect"
    );
    assert_eq!(
        state.document.rope().to_bytes(),
        b"a".to_vec(),
        "the reducer must install the anchors the command carried, then commit against them"
    );
}

// EX-108-B2: coverage deliberately preserved from
// `nonempty_local_mutations_are_refused_until_kernel_owner_installs_them`,
// which this task retires. That test pinned a refusal of the two HUMAN
// origins -- the exact behaviour being changed here, and its own name said
// "until kernel owner installs them" -- so it could not survive. What is
// still refused is the REPLAY pair, and for a reason the enum itself states:
// `Undo` and `Redo` are *produced by* `DocumentState::undo`/`redo`, and
// passing one to `commit` by hand suppresses line-ending normalisation and
// the step-11 journal append. Both have their own commands.
//
// Without this the gate would have no test at all, and could be deleted
// outright with the whole suite still green.
// traceability: untraced - EX-108-B2, the SemanticEdit gate still refuses replay origins
#[test]
fn replay_origins_are_refused_on_the_semantic_edit_path() {
    for origin in [MutationOrigin::Undo, MutationOrigin::Redo] {
        let mut state = EditorState::default();
        let mut anchors = AnchorTable::new();
        let _ = anchors.insert_anchor(cursor_anchor_at(0));
        open_with(&mut state, anchors);

        let mut transaction = keystroke(&state, "x");
        transaction.origin = origin;

        let effects = reduce(
            &mut state,
            AppCommand::SemanticEdit {
                target: target(),
                transaction,
                anchors: Vec::new(),
            },
        );

        assert_eq!(
            effects,
            [] as [editxr_core::effect::Effect; 0],
            "a refusal emits no effect"
        );
        assert_eq!(
            state.document.rope().to_bytes(),
            b"".to_vec(),
            "a replay origin must not commit through the SemanticEdit path"
        );
        assert!(
            matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))),
            "and it must say so, rather than discarding the command silently"
        );
    }
}
