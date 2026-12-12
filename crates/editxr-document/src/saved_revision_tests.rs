//! `DocumentState::mark_saved`: the one setter for `saved_revision`.
//!
//! Every refusal below is paired with the acceptance it must be told apart
//! from — `marks_the_revision_it_is_given` is the positive control, and a
//! `mark_saved` that refused everything would pass both refusal tests and fail
//! only that one.
//!
//! These tests build the revision by committing, not by constructing a
//! `BufferRevision` directly, because `commit` is the only thing that moves it
//! and a fixture that moved it another way would not be exercising the rule.

use super::{
    Affinity, AnchorId, AnchorRef, AnchorTable, BufferRevision, DocumentRope, DocumentState,
    EditOp, MarkSavedError, MutationOrigin, RestoreRecoveryError, Transaction, TransactionId,
    TransactionMetadata,
};

fn doc(text: &str) -> DocumentState {
    DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("decode"))
}

fn commit_one(document: &mut DocumentState) {
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("c", 0);
    let transaction = Transaction {
        id: TransactionId("t".to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: document.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("c".to_owned()),
                affinity: Affinity::After,
            },
            text: "x".to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    };
    document.commit(&transaction, &mut anchors).expect("commit");
}

#[test]
fn marks_the_revision_it_is_given() {
    // THE POSITIVE CONTROL for both refusals below.
    let mut d = doc("body\n");
    commit_one(&mut d);
    commit_one(&mut d);
    let current = d.revision();

    d.mark_saved(current)
        .expect("marking the current revision is allowed");
    assert_eq!(d.saved_revision(), current);
    assert!(d.is_clean());
}

#[test]
fn marks_a_revision_behind_the_buffer_and_stays_dirty() {
    // The case the whole design exists for: a snapshot written while editing
    // continued. The buffer is at r2, the write carried r1, and the buffer must
    // stay DIRTY afterwards.
    let mut d = doc("body\n");
    commit_one(&mut d);
    let snapshot_revision = d.revision();
    commit_one(&mut d);

    d.mark_saved(snapshot_revision)
        .expect("a behind revision is the normal case");
    assert_eq!(d.saved_revision(), snapshot_revision);
    assert!(
        !d.is_clean(),
        "the later edit is not on disk, so the buffer is still dirty"
    );
}

#[test]
fn refuses_a_revision_ahead_of_the_buffer() {
    let mut d = doc("body\n");
    let future = d.revision().next();

    let err = d
        .mark_saved(future)
        .expect_err("the buffer has not reached that revision");
    assert!(
        matches!(err, MarkSavedError::AheadOfBuffer { .. }),
        "got {err:?}"
    );
    assert_eq!(
        d.saved_revision(),
        BufferRevision::INITIAL,
        "a refusal must change nothing"
    );
}

#[test]
fn refuses_a_revision_behind_what_is_already_saved() {
    // Two writes in flight, the older finishing last. Without this it rewinds
    // what the newer one recorded and the buffer reports dirty work that is
    // actually on disk.
    let mut d = doc("body\n");
    commit_one(&mut d);
    let first = d.revision();
    commit_one(&mut d);
    let second = d.revision();

    d.mark_saved(second).expect("newer write lands first");
    let err = d
        .mark_saved(first)
        .expect_err("the older completion must not rewind it");
    assert!(
        matches!(err, MarkSavedError::BehindSaved { .. }),
        "got {err:?}"
    );
    assert_eq!(d.saved_revision(), second, "a refusal must change nothing");
}

#[test]
fn re_marking_the_same_revision_is_allowed() {
    // Not a refusal: saving twice with no edits in between is ordinary, and
    // an equal revision is neither ahead nor behind.
    let mut d = doc("body\n");
    commit_one(&mut d);
    let r = d.revision();
    d.mark_saved(r).expect("first");
    d.mark_saved(r).expect("second must also be allowed");
    assert_eq!(d.saved_revision(), r);
}

// traceability: untraced - asserts the MarkSavedError Display impl names both revisions; message wording has no F- clause, and the rule it supports is traced at the refusal tests
#[test]
fn the_refusal_message_names_both_revisions() {
    let mut d = doc("body\n");
    let err = d.mark_saved(d.revision().next()).expect_err("must refuse");
    let rendered = err.to_string();
    assert!(
        rendered.contains("r1"),
        "must name what was reported: {rendered}"
    );
    assert!(
        rendered.contains("r0"),
        "and what the buffer is at: {rendered}"
    );
}

// traceability: untraced - AUD-RESTORE1-01 module-audit defect (restore_recovery accepted saved above revision).
// mutant: restore_recovery installs saved_revision r5 over revision r3, so two later commits to r5 report clean though nothing was written.
#[test]
fn restore_recovery_refuses_saved_above_revision_and_two_commits_stay_dirty() {
    let mut d = doc("body\n");
    let before_rev = d.revision();
    let err = d
        .restore_recovery(
            DocumentRope::from_bytes(b"recovered\n").expect("decode"),
            BufferRevision::from_u64(3),
            BufferRevision::from_u64(5),
        )
        .expect_err("saved above recovered must be refused");
    assert!(
        matches!(err, RestoreRecoveryError::SavedAheadOfRecovered { .. }),
        "got {err:?}"
    );
    assert_eq!(d.revision(), before_rev, "a refusal must change nothing");
    assert_eq!(d.saved_revision(), BufferRevision::INITIAL);
    assert_eq!(d.rope().to_bytes(), b"body\n".to_vec());
    commit_one(&mut d);
    commit_one(&mut d);
    assert!(!d.is_clean(), "nothing was written, so the buffer is dirty");
}

// traceability: untraced - AUD-RESTORE1-02 module-audit defect (restore_recovery could rewind the revision).
// mutant: restore_recovery accepts a recovered revision below the current one and rewinds it.
#[test]
fn restore_recovery_refuses_a_recovered_revision_below_the_current_one() {
    let mut d = doc("body\n");
    commit_one(&mut d);
    commit_one(&mut d);
    let current = d.revision();
    let err = d
        .restore_recovery(
            DocumentRope::from_bytes(b"recovered\n").expect("decode"),
            BufferRevision::INITIAL.next(),
            BufferRevision::INITIAL,
        )
        .expect_err("a rewind must be refused");
    assert!(
        matches!(err, RestoreRecoveryError::RewindsRevision { .. }),
        "got {err:?}"
    );
    assert_eq!(d.revision(), current, "a refusal must change nothing");
    assert_eq!(d.rope().to_bytes(), b"xxbody\n".to_vec());
}

// traceability: untraced - AUD-RESTORE1-03 positive control for the two refusals above.
// mutant: restore_recovery refuses every pair, or marks a dirty recovery clean.
#[test]
fn restore_recovery_accepts_a_valid_pair_and_is_clean_only_when_saved_equals_revision() {
    let mut d = doc("body\n");
    d.restore_recovery(
        DocumentRope::from_bytes(b"recovered\n").expect("decode"),
        BufferRevision::from_u64(3),
        BufferRevision::from_u64(1),
    )
    .expect("saved below recovered is the normal recovery");
    assert_eq!(d.revision(), BufferRevision::from_u64(3));
    assert_eq!(d.saved_revision(), BufferRevision::from_u64(1));
    assert!(!d.is_clean());
    d.restore_recovery(
        DocumentRope::from_bytes(b"recovered\n").expect("decode"),
        BufferRevision::from_u64(3),
        BufferRevision::from_u64(3),
    )
    .expect("saved equal to recovered is accepted");
    assert!(d.is_clean());
}
