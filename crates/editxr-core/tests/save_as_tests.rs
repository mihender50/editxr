//! Tests for F-035 Save As / Rename / Move.

use std::path::PathBuf;

use editxr_core::command::{AppCommand, InputEvent, SaveAsChoice};
use editxr_core::reducer::reduce;
use editxr_core::save_as::{prompt_step_for_key, SaveAsStep};
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, PathKey, SaveAsModal,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, ClientId, DocumentRope, DocumentState, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn make_active_state(path_str: &str, content: &str) -> EditorState {
    let mut state = EditorState {
        editor_instance_id: Some(10),
        last_open_generation: 1,
        last_path_generation: 1,
        document_key: Some(DocumentKey {
            editor_instance_id: 10,
            open_generation: 1,
        }),
        path_key: Some(PathKey {
            canonical_path: PathBuf::from(path_str),
            path_generation: 1,
        }),
        disk_identity: Some(DiskIdentity {
            len: content.len() as u64,
            modified: None,
            unix_ids: None,
            content_sha256: None,
        }),
        path_verified: true,
        document: DocumentState::new(DocumentRope::from_bytes(content.as_bytes()).unwrap()),
        ..Default::default()
    };
    let _ = state.anchors.insert_anchor(Anchor {
        id: AnchorId("root".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    state
}

fn commit_text(state: &mut EditorState, text: &str) {
    let rev = state.document.revision();
    let tx = Transaction {
        id: TransactionId("tx-edit".into()),
        base_revision: rev,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("root".into()),
                affinity: Affinity::After,
            },
            text: text.to_string(),
        }],
    };
    let prepared = state
        .document
        .prepare_forward_publication(&tx, &state.anchors)
        .expect("prepare");
    let outcome = state
        .document
        .finalize_publication(prepared, &mut state.anchors)
        .expect("finalize");
    state.last_outcome = Some(CoreOutcome::Committed(outcome.commit.revision));
}

#[test]
fn save_as_preserves_canonical_source_and_revision() {
    // F-035-UBI-01: The system shall implement Save As / Rename / Move without
    // bypassing the canonical rope, workspace identity, capability policy,
    // revision checks, or single-writer reducer.
    let mut state = make_active_state("/repo/original.md", "Original Content\n");
    commit_text(&mut state, "Added line\n");

    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    // Open Save As modal
    state.save_as_modal = Some(SaveAsModal::new());
    assert!(state.is_save_as_modal_active());

    // Confirm new destination
    let new_path = PathBuf::from("/repo/renamed_copy.md");
    let effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(new_path.clone())),
    );

    // Write effect emitted, path updated to new destination
    assert_ne!(effects, [] as [editxr_core::effect::Effect; 0]);
    assert_eq!(
        state.path_key.as_ref().map(|pk| &pk.canonical_path),
        Some(&new_path)
    );
    assert_eq!(state.status_path(), "renamed_copy.md");

    // Canonical source and revision remain invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn save_as_failed_preconditions_preserves_canonical_state() {
    // F-035-UNW-01: If Save As / Rename / Move cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical
    // document state and report the failure without partial mutation.
    let mut state = make_active_state("/repo/stable.md", "Stable Text\n");
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();
    let initial_path = state.path_key.clone();

    // Invoking SaveAsChoice without opening modal must reject
    reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from("/repo/bad.md"))),
    );
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));

    // Path, revision, and rope remain untouched
    assert_eq!(state.path_key, initial_path);
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);

    // Open modal and attempt empty destination path
    state.save_as_modal = Some(SaveAsModal::new());
    reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from(""))),
    );
    assert!(matches!(state.last_outcome, Some(CoreOutcome::Rejected(_))));
    assert_eq!(state.path_key, initial_path);
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn save_as_rename_move_preserves_single_writer_invariants() {
    let mut state = make_active_state("/repo/first.md", "Content");
    state.save_as_modal = Some(SaveAsModal::new());

    // Cancel modal leaves path intact
    reduce(&mut state, AppCommand::SaveAsChoice(SaveAsChoice::Cancel));
    assert_eq!(
        state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.as_path()),
        Some(std::path::Path::new("/repo/first.md"))
    );
    assert!(!state.is_save_as_modal_active());
}

// traceability: untraced - R1057-PCU-01 Ctrl+U clears a typed path in prompt_step_for_key and the Save As modal; no protected manifest row changed.
// mutant: prompt_step_for_key on "ctrl+u" removes only the last character instead of returning SaveAsStep::Edit(String::new()).
#[test]
fn path_prompt_ctrl_u_clears_typed_path() {
    assert_eq!(
        prompt_step_for_key("ctrl+u", "/tmp/long/path/file.md"),
        SaveAsStep::Edit(String::new())
    );

    let mut state = make_active_state("/repo/first.md", "Content");
    let mut modal = SaveAsModal::new();
    modal.destination = Some(PathBuf::from("/repo/long/path/file.md"));
    state.save_as_modal = Some(modal);

    let effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+u".into())),
    );
    assert!(effects.is_empty());
    assert!(state.is_save_as_modal_active());
    assert_eq!(
        state
            .save_as_modal
            .as_ref()
            .and_then(|m| m.destination.as_deref()),
        Some(std::path::Path::new(""))
    );
}

// traceability: untraced - R1057-PCU-02 Ctrl+U on empty text returns SaveAsStep::Edit(String::new()) without confirming or cancelling; no protected manifest row changed.
// mutant: prompt_step_for_key on "ctrl+u" returns SaveAsStep::Confirm instead of SaveAsStep::Edit(String::new()).
#[test]
fn path_prompt_ctrl_u_on_empty_text_returns_empty_edit() {
    let step = prompt_step_for_key("ctrl+u", "");
    assert_eq!(step, SaveAsStep::Edit(String::new()));
    assert_ne!(step, SaveAsStep::Confirm);
    assert_ne!(step, SaveAsStep::Cancel);

    let mut state = make_active_state("/repo/first.md", "Content");
    state.save_as_modal = Some(SaveAsModal::new());
    let effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("ctrl+u".into())),
    );
    assert!(effects.is_empty());
    assert!(state.is_save_as_modal_active());
    assert_eq!(
        state
            .save_as_modal
            .as_ref()
            .and_then(|m| m.destination.as_deref()),
        Some(std::path::Path::new(""))
    );
}

// traceability: untraced - R1057-PCU-03 other chords stay SaveAsStep::Ignore while ctrl+u clears; no protected manifest row changed.
// mutant: prompt_step_for_key matches "ctrl+u" | "ctrl+s" so ctrl+s also clears the typed path instead of returning SaveAsStep::Ignore.
#[test]
fn path_prompt_other_chords_remain_ignored_while_ctrl_u_clears() {
    assert_eq!(
        prompt_step_for_key("ctrl+u", "/tmp/x"),
        SaveAsStep::Edit(String::new())
    );
    for key in ["ctrl+s", "ctrl+q", "tab", "up"] {
        assert_eq!(
            prompt_step_for_key(key, "/tmp/x"),
            SaveAsStep::Ignore,
            "{key} must remain ignored"
        );
    }
}

// traceability: untraced - AUD-SAVEAS1-01 module-audit defect; no protected manifest row changed.
// mutant: start_save_as returns no effects for a clean attached document, leaving the editor bound to a file that was never written.
#[test]
fn save_as_on_clean_document_emits_write_file_for_new_path() {
    let mut state = make_active_state("/repo/a.md", "Clean\n");
    assert!(state.document.is_clean());
    state.save_as_modal = Some(SaveAsModal::new());

    let new_path = PathBuf::from("/repo/b.md");
    let effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(new_path.clone())),
    );

    assert!(
        matches!(
            effects.as_slice(),
            [editxr_core::effect::Effect::WriteFile { path_key, .. }]
                if path_key.canonical_path == new_path
        ),
        "expected one WriteFile for b.md, got {effects:?}"
    );
}

// traceability: untraced - AUD-SAVEAS1-01 module-audit defect (untitled case); no protected manifest row changed.
// mutant: start_save_as returns no effects for a clean untitled buffer.
#[test]
fn save_as_on_clean_untitled_document_emits_write_file() {
    let mut state = make_active_state("/repo/a.md", "");
    state.path_key = None;
    state.disk_identity = None;
    state.path_verified = false;
    assert!(state.document.is_clean());
    state.save_as_modal = Some(SaveAsModal::new());

    let new_path = PathBuf::from("/repo/new.md");
    let effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(new_path.clone())),
    );

    assert!(
        matches!(
            effects.as_slice(),
            [editxr_core::effect::Effect::WriteFile { path_key, .. }]
                if path_key.canonical_path == new_path
        ),
        "expected one WriteFile for new.md, got {effects:?}"
    );
}

// traceability: untraced - AUD-SAVEAS1-02 module-audit guard; no protected manifest row changed.
// mutant: the early clean return is removed, so a clean Save As to the bound path emits a New-expectation write over an existing file.
#[test]
fn save_as_on_clean_document_to_same_path_stays_a_no_op() {
    let mut state = make_active_state("/repo/a.md", "Clean\n");
    state.save_as_modal = Some(SaveAsModal::new());

    let effects = reduce(
        &mut state,
        AppCommand::SaveAsChoice(SaveAsChoice::Confirm(PathBuf::from("/repo/a.md"))),
    );

    assert!(effects.is_empty(), "unexpected effects: {effects:?}");
}
