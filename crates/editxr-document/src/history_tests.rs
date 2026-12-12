//! TASK-004 tests: the undo/redo journal, the committable inverse, and the two
//! `F-008` clauses OQ-005 option A reads at library level.
//!
//! Spec refs: §8.3 step 11 l. 619; §8.4 l. 627-636; §32.2 l. 3375.
//! EARS: `F-008-UBI-01`, `F-008-UBI-02`, `F-008-EVT-01`, `F-008-EVT-02`,
//! `F-008-STA-01`, `F-008-UNW-01`; `F-043-UNW-01` for the rejection that leaves
//! the rope byte-identical.
//! Scenarios: S-W1-PROP-02 (transaction then inverse restores the source),
//! S-W1-PROP-03 (revisions never decrement).
//!
//! These tests live in their own file rather than in `commit_tests.rs` because
//! that file is already ~53 KB and covers a different contract (§8.3's commit
//! steps); the journal is §8.4's.
//!
//! **Two naming conventions carry meaning here.** A test whose name begins
//! `pins_behaviour_` pins what the code does today, not a rule the spec states —
//! if the founder rules differently, change the test. A test whose name says
//! `deliberately_stale` drives a defensive branch that the crate's own journal
//! does not produce organically, and says so in its body.

use super::*;

/// A document plus a table binding `a0..aN` to every `char` boundary in it, so
/// a test can address any position by anchor. Mirrors `commit_tests::doc`.
fn doc(text: &str) -> (DocumentState, AnchorTable) {
    let state = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("utf-8"));
    let mut anchors = AnchorTable::new();
    let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    offsets.push(text.len());
    for (i, offset) in offsets.into_iter().enumerate() {
        anchors.insert_byte_offset(&format!("a{i}"), offset);
    }
    (state, anchors)
}

fn anchor(id: &str) -> AnchorRef {
    AnchorRef {
        anchor_id: AnchorId(id.to_owned()),
        affinity: Affinity::After,
    }
}

fn range(start: &str, end: &str) -> AnchorRange {
    AnchorRange {
        start: anchor(start),
        end: anchor(end),
    }
}

fn insert_at(id: &str, text: &str) -> EditOp {
    EditOp::InsertText {
        at: anchor(id),
        text: text.to_owned(),
    }
}

fn tx(id: &str, base: BufferRevision, ops: Vec<EditOp>) -> Transaction {
    Transaction {
        id: TransactionId(id.to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: base,
        ops,
        metadata: TransactionMetadata::default(),
    }
}

// --- The round trip (S-W1-PROP-02, §32.2 l. 3375) --------------------------

/// @anchor:ARCH-1. §8.4 l. 629 / §32.2 l. 3375 / S-W1-PROP-02.
///
/// **The transaction carries TWO operations on purpose.** `SourceEdit::inverse_all`
/// offset-corrects each inverse edit by the bytes the earlier edits grew and
/// shrank the document by, and with a single edit those running totals are both
/// zero — so a one-op round trip is identical whether the correction is there or
/// not, and a mutant that deletes it survives. The second insert is what gives
/// the correction something to do.
#[test]
fn an_undo_restores_the_original_bytes() {
    let (mut state, mut anchors) = doc("Hello, world");
    let before = state.rope().to_bytes();
    let revision = state.revision();

    state
        .commit(
            &tx(
                "t1",
                revision,
                vec![insert_at("a2", "xxx"), insert_at("a8", "yy")],
            ),
            &mut anchors,
        )
        .expect("the forward commit");

    // Without this the round trip could pass over a commit that changed
    // nothing, which would prove nothing about the inverse.
    assert_ne!(
        state.rope().to_bytes(),
        before,
        "the forward commit must actually move the bytes"
    );

    let outcome = state.undo(&mut anchors).expect("an undo is not an error");
    assert!(
        matches!(
            outcome,
            HistoryOutcome::Committed {
                restored_selection: SelectionRestore::Absent,
                ..
            }
        ),
        "expected a committed undo, got {outcome:?}"
    );
    assert_eq!(state.rope().to_bytes(), before);
}

/// @anchor:ARCH-5. §8.4 l. 634 "Undo and redo are new commits. Revisions never
/// decrement." / INV-005 l. 289 / S-W1-PROP-03.
///
/// Deliberately disjoint from `an_undo_restores_the_original_bytes`: that test
/// asserts only bytes, this one only revisions. A mutant that rewinds the
/// revision on undo must red this one while that one stays green — if a single
/// revert reds both, they are testing one thing twice.
#[test]
fn the_round_trip_advances_the_revision_by_exactly_two() {
    let (mut state, mut anchors) = doc("Hello, world");
    let start = state.revision();

    let forward = state
        .commit(&tx("t1", start, vec![insert_at("a5", "xxx")]), &mut anchors)
        .expect("the forward commit");
    assert_eq!(forward.previous_revision, start);
    assert_eq!(forward.revision, start.next());

    let outcome = state.undo(&mut anchors).expect("an undo is not an error");
    let HistoryOutcome::Committed {
        result: undone,
        restored_selection,
    } = outcome
    else {
        panic!("expected a committed undo, got {outcome:?}");
    };
    assert_eq!(restored_selection, SelectionRestore::Absent);

    assert_eq!(
        undone.previous_revision, forward.revision,
        "the undo commits against the revision the forward produced"
    );
    assert_eq!(
        undone.revision,
        forward.revision.next(),
        "one commit advances the revision exactly once (INV-005 l. 289)"
    );
    assert!(
        undone.revision > start,
        "revisions never decrement (§8.4 l. 634); undo is a new commit, not a rewind"
    );
    assert_eq!(state.revision(), undone.revision);
}

// --- F-008-STA-01, read at library level (OQ-005 option A) -----------------

/// `F-008-STA-01`: while history is empty, undo and redo are no-ops "with
/// optional subtle feedback". Option A reads that at library level as a
/// distinct, non-error outcome.
///
/// The second half is what makes "distinct" load-bearing: the same call, after
/// a commit, returns the *other* variant. Asserting only the first half would
/// pass against an implementation that returned `NothingToDo` unconditionally.
#[test]
fn an_empty_history_undo_is_a_distinct_non_error_outcome() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();

    let empty = state
        .undo(&mut anchors)
        .expect("a no-op is not an error (F-008-STA-01)");
    assert_eq!(empty, HistoryOutcome::NothingToDo);
    assert_eq!(state.revision(), revision, "a no-op commits nothing");

    let empty_redo = state.redo(&mut anchors).expect("a no-op is not an error");
    assert_eq!(empty_redo, HistoryOutcome::NothingToDo);

    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");
    let done = state.undo(&mut anchors).expect("an undo is not an error");
    assert!(
        matches!(
            done,
            HistoryOutcome::Committed {
                restored_selection: SelectionRestore::Absent,
                ..
            }
        ),
        "the empty-history outcome must be distinguishable from a real undo"
    );
}

// --- F-008-UNW-01: the stale entry (hq ruling B, 2026-09-14) ---------------

/// `F-008-UNW-01` / `F-043-UNW-01`. TASK-004's stub states the negative case as
/// "an inverse whose anchors no longer resolve is rejected, rope and revision
/// unchanged".
///
/// **This test drives a deliberately stale journal entry, and the branch it
/// covers is defensive, not organic.** Under hq's OQ-u13-2 ruling the inverse's
/// anchors are minted at the moment of use, so they resolve by construction and
/// the stub's literal condition has no reachable trigger — a test written
/// against anchor resolution could not fail. hq ruled (2026-09-14) that the
/// clause is realised one step earlier: the *stored* edits are validated against
/// the *current* document before any anchor is minted. So the entry is corrupted
/// here on purpose, which is the only way to reach the branch, and the test name
/// says so rather than implying the journal produces such entries.
#[test]
fn a_deliberately_stale_inverse_is_rejected_leaving_the_rope_and_revision_unchanged() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");

    let last = state.history.entries.len() - 1;
    let length = state.rope().len_bytes();
    state.history.entries[last].inverse_edits[0].byte_range = length + 100..length + 101;

    let bytes = state.rope().to_bytes();
    let before = state.revision();
    let outcome = state
        .undo(&mut anchors)
        .expect("a stale entry is not a caller error and must not be an Err");

    assert!(
        matches!(outcome, HistoryOutcome::StaleEntry { .. }),
        "expected StaleEntry, got {outcome:?}"
    );
    assert_eq!(state.rope().to_bytes(), bytes, "the rope is byte-identical");
    assert_eq!(state.revision(), before, "the revision is unmoved");
}

// --- Redo (§8.4 l. 627-636) ------------------------------------------------

/// `F-008-EVT-02`. Redo replays the edits the entry actually applied.
///
/// The origin of an undo or redo commit is not exposed on [`CommitResult`], so
/// it is observed through its consequences. **The journal's *length* is not one
/// of them, and an earlier draft of this test was wrong to say so:** a commit
/// that is not an undo or redo truncates the entries to the cursor *and then*
/// pushes, so when the cursor is one short of the end — which is exactly the
/// position a redo starts from — the length is unchanged either way. The N5
/// sweep measured that: dropping [`MutationOrigin::Redo`] left the length at 1.
///
/// What does discriminate is the entry's *identity*. If the redo commit were
/// treated as an ordinary one it would replace the original entry with its own
/// synthetic transaction, so asserting that the surviving entry is still `t1`,
/// with the origin it was committed under, is a real witness that the redo did
/// not enter the journal.
#[test]
fn a_redo_replays_the_edits_the_entry_applied() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");
    let after_forward = state.rope().to_bytes();

    state.undo(&mut anchors).expect("the undo");
    assert_ne!(
        state.rope().to_bytes(),
        after_forward,
        "the undo must have moved the bytes, or the redo proves nothing"
    );

    let outcome = state.redo(&mut anchors).expect("a redo is not an error");
    let HistoryOutcome::Committed {
        result: redone,
        restored_selection,
    } = outcome
    else {
        panic!("expected a committed redo, got {outcome:?}");
    };
    assert_eq!(restored_selection, SelectionRestore::Absent);

    assert_eq!(
        state.rope().to_bytes(),
        after_forward,
        "redo restores what the forward commit produced"
    );
    assert_eq!(redone.transaction_id, TransactionId("t1:redo".into()));
    assert_eq!(
        state.history().len(),
        1,
        "a redo commit does not itself become a journal entry (§8.3 step 11, \"if applicable\")"
    );
    assert_eq!(
        state.history().applied()[0].forward.id,
        TransactionId("t1".into()),
        "the surviving entry is still the original commit, not the redo's own transaction"
    );
    assert_eq!(
        state.history().applied()[0].origin,
        MutationOrigin::HumanInput,
        "and it still carries the origin it was committed under, not Redo"
    );
}

/// §8.3 step 11's "if applicable", stated as its own property: an undo commit
/// must not become an entry to undo, or undo would never terminate.
///
/// Asserted on the entry's **identity**, not only on the journal's length. The
/// length is a weak witness here for the reason spelled out on
/// `a_redo_replays_the_edits_the_entry_applied`: truncate-then-push leaves it
/// unchanged when the cursor sits one short of the end.
#[test]
fn undo_and_redo_commits_do_not_themselves_enter_the_journal() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");
    assert_eq!(state.history().len(), 1);

    state.undo(&mut anchors).expect("the undo");
    assert_eq!(state.history().len(), 1, "the undo added no entry");
    assert_eq!(
        state.history().applied().len(),
        0,
        "and it moved the cursor instead"
    );
    assert_eq!(
        state.history().redoable()[0].forward.id,
        TransactionId("t1".into()),
        "the retained entry is the original commit, not the undo's own transaction"
    );

    state.redo(&mut anchors).expect("the redo");
    assert_eq!(state.history().len(), 1, "the redo added no entry");
    assert_eq!(state.history().applied().len(), 1);
    assert_eq!(
        state.history().applied()[0].forward.id,
        TransactionId("t1".into()),
        "and it is still the original commit after the redo"
    );
}

// --- Linearity (§8.4 l. 636; OQ-u13-3, ruled in scope) ---------------------

/// §8.4 l. 636: "v1 user behavior SHALL expose a linear undo/redo path." A
/// commit that is neither an undo nor a redo is divergent and drops the redo
/// branch.
///
/// The `can_redo` assertion before the divergent commit is the control: without
/// it, the test would pass against an implementation that never had a redo
/// branch to clear.
#[test]
fn a_divergent_commit_clears_the_redo_branch() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");
    state.undo(&mut anchors).expect("the undo");

    assert!(
        state.history().can_redo(),
        "there must be a redo branch to clear, or this test proves nothing"
    );
    assert_eq!(state.history().redoable().len(), 1);

    let revision = state.revision();
    state
        .commit(
            &tx("t2", revision, vec![insert_at("a1", "yy")]),
            &mut anchors,
        )
        .expect("the divergent commit");

    assert!(
        !state.history().can_redo(),
        "the divergent commit cleared the branch"
    );
    assert_eq!(state.history().redoable().len(), 0);
    assert_eq!(
        state.redo(&mut anchors).expect("a redo is not an error"),
        HistoryOutcome::NothingToDo,
        "and a redo after it reports the empty-history outcome of F-008-STA-01"
    );
}

// --- OQ-u13-5: no normalisation on the inverse path ------------------------

/// The round trip is byte-identical even when the restored bytes are **not** in
/// the document's dominant line-ending style.
///
/// The fixture is chosen so the mutant is visible: `"a\nb\nc\r\nd"` is
/// LF-dominant (two LF against one CRLF), and the edit removes the lone CRLF. If
/// the inverse path normalised its inserted text the way u12 normalises real
/// inserts, the restored bytes would come back as `"\n"` and the document would
/// differ from the original by one byte. A CRLF-dominant fixture, or one whose
/// removed text were already dominant, would map to itself and the test could
/// not fail — that exact mistake was caught in u12 and is not repeated here.
#[test]
fn an_inverse_restores_bytes_that_are_not_in_the_dominant_style() {
    let text = "a\nb\nc\r\nd";
    let (mut state, mut anchors) = doc(text);
    assert_eq!(
        state.rope().line_endings().dominant(),
        LineEnding::Lf,
        "the fixture must be LF-dominant for the CRLF removal to discriminate"
    );

    let before = state.rope().to_bytes();
    let revision = state.revision();
    state
        .commit(
            &tx(
                "t1",
                revision,
                vec![EditOp::DeleteRange {
                    range: range("a5", "a7"),
                }],
            ),
            &mut anchors,
        )
        .expect("the forward commit");
    assert_eq!(
        state.rope().to_bytes(),
        b"a\nb\ncd".to_vec(),
        "the forward commit removed the CRLF"
    );

    state.undo(&mut anchors).expect("the undo");
    assert_eq!(
        state.rope().to_bytes(),
        before,
        "an inverse restores the removed bytes exactly; it does not re-normalise them"
    );
}

// --- OQ-u13-1 and OQ-u13-6: what an entry stores ---------------------------

/// §8.4 l. 627-632: the five fields, plus the origin field OQ-u13-6 rules on.
///
/// The edit deletes a range with anchors strictly inside it, so the restoration
/// metadata is **non-empty**: a test over an edit that invalidated nothing would
/// satisfy the field's presence vacuously.
#[test]
fn a_journal_entry_stores_the_five_fields_section_8_4_enumerates() {
    let (mut state, mut anchors) = doc("Hello, world");
    let start = state.revision();
    let mut transaction = tx(
        "t1",
        start,
        vec![EditOp::DeleteRange {
            range: range("a3", "a8"),
        }],
    );
    transaction.origin = MutationOrigin::Agent {
        client_id: ClientId("client-7".into()),
    };

    state
        .commit(&transaction, &mut anchors)
        .expect("the commit");

    let entry = &state.history().applied()[0];
    assert_eq!(entry.forward.id, TransactionId("t1".into()));
    assert_eq!(entry.before_revision, start);
    assert_eq!(entry.after_revision, start.next());
    assert_eq!(entry.forward_edits.len(), 1);
    assert_eq!(entry.inverse_edits.len(), 1);
    assert_eq!(
        entry.inverse_edits[0].inserted, "lo, w",
        "the inverse re-inserts exactly what the forward removed"
    );

    assert_ne!(
        entry.anchor_restoration,
        [] as [AnchorRestoration; 0],
        "the fixture must invalidate at least one anchor, or this assertion is vacuous"
    );
    let ids: Vec<&str> = entry
        .anchor_restoration
        .iter()
        .map(|r| r.anchor_id.0.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["a4", "a5", "a6", "a7"],
        "exactly the anchors strictly inside the edited range, sorted by id"
    );
    assert_eq!(
        entry.anchor_restoration[0].position,
        LogicalPosition::ByteOffset(4),
        "recorded at the position it held at the before-revision"
    );

    assert_eq!(
        entry.origin,
        MutationOrigin::Agent {
            client_id: ClientId("client-7".into())
        },
        "the entry records the origin of the commit, for undo semantics; \
         this is not the attribution store and does not discharge EARS-ACP-008"
    );
}

/// **PINS BEHAVIOUR, NOT A RULE — and the behaviour it pins is a MISUSE.**
///
/// `MutationOrigin` is caller-supplied, so a hand-built transaction can carry
/// `Undo` and take both of the origin-dependent paths in
/// [`DocumentState::commit`]: no line-ending normalisation, and no journal
/// entry. The result is a commit that changes the document and **cannot be
/// undone**, which no caller should want.
///
/// Nothing rejects it, because making the two origins un-forgeable needs an
/// internal flag the commit path does not have — a design decision, deferred.
/// So the consequence is recorded here, where a reader who is about to reach
/// for `MutationOrigin::Undo` will meet it, rather than left to be discovered.
#[test]
fn pins_behaviour_a_hand_built_undo_origin_is_not_journalled() {
    let (mut state, mut anchors) = doc("a\nb\nc\nd");
    assert_eq!(
        state.rope().line_endings().dominant(),
        LineEnding::Lf,
        "the fixture must be LF-dominant for the un-normalised CRLF to show"
    );

    let revision = state.revision();
    let mut forged = tx("forged", revision, vec![insert_at("a3", "x\r\ny")]);
    forged.origin = MutationOrigin::Undo;
    state.commit(&forged, &mut anchors).expect("the commit");

    assert!(
        state.history().is_empty(),
        "a commit carrying Undo appends no journal entry, whoever built it"
    );
    let text = String::from_utf8(state.rope().to_bytes()).expect("utf-8");
    assert!(
        text.contains("x\r\ny"),
        "and its inserted text is not normalised to the dominant style"
    );
    assert_eq!(
        state.undo(&mut anchors).expect("an undo is not an error"),
        HistoryOutcome::NothingToDo,
        "so the edit it made cannot be undone — this is why the shape is a misuse"
    );
}

// --- OQ-u13-2: the ephemeral anchors, pinned as behaviour ------------------

/// **PINS BEHAVIOUR, NOT A RULE.** OQ-u13-2, hq ruling 2026-09-14, PROVISIONAL:
/// the anchors an undo mints are ephemeral — they do not enter the live store,
/// are not visible to `resolve()` afterwards, do not persist, and cannot be
/// addressed by a later transaction. Revisit when the attribution and
/// anchor-persistence units arrive.
///
/// Non-vacuity: [`EphemeralAnchors`] resolves *only* from the ephemeral table,
/// so an undo that commits at all proves those ids existed and resolved during
/// the call. Their absence afterwards is therefore a real disappearance, not an
/// id that was never there.
#[test]
fn pins_behaviour_inverse_anchors_are_ephemeral() {
    let (mut state, mut anchors) = doc("Hello, world");
    let revision = state.revision();
    let live_before = anchors.len();

    state
        .commit(
            &tx("t1", revision, vec![insert_at("a5", "xxx")]),
            &mut anchors,
        )
        .expect("the forward commit");
    let outcome = state.undo(&mut anchors).expect("the undo");
    assert!(
        matches!(
            outcome,
            HistoryOutcome::Committed {
                restored_selection: SelectionRestore::Absent,
                ..
            }
        ),
        "the undo must have committed through the minted anchors"
    );

    assert_eq!(
        anchors.len(),
        live_before,
        "an insertion invalidates no anchor, so the only way the count could \
         move is an ephemeral id entering the live store"
    );
    for id in [
        format!("{EPHEMERAL_ANCHOR_PREFIX}0.start"),
        format!("{EPHEMERAL_ANCHOR_PREFIX}0.end"),
    ] {
        assert_eq!(
            anchors.resolve(&AnchorId(id.clone())),
            None,
            "{id} must not resolve in the live store after the undo commits"
        );
    }
}

// EX-UNDO-PIN-RELAND -- begin ----------------------------------------------
//
// A delimited block, because this file has no `mod tests { }` wrapper: it is
// included as `mod history_tests;` and the file IS the module. Two sides
// appending to such a file share their final closing brace as context, which is
// how #190's conflict boundary landed on a brace and the naive keep-both nested
// one side inside the other -- compiling, passing, never collected. Keep new
// tests inside these markers so a later retarget is a concatenation.
//
// --- EX-UNDO-TRAILING-NEWLINE: the multi-op round trip ---------------------

/// xorshift32, so the case list is reproducible from the seed alone.
fn undonl_rand(state: &mut u32) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

/// Build one case's operations, or `None` if the case did not reach two of them
/// and would prove nothing here.
///
/// This is the piece that was wrong. Every op used to be an insertion, so
/// `edit.removed` was empty in all 240 cases: an inverse that mishandled REMOVED
/// bytes had nothing to mishandle, and the mutation this test exists to catch
/// passed untouched while two unrelated tests caught it. On the trailing-newline
/// half the transaction now DELETES that newline as its last op, so the inverse
/// must put it back.
///
/// The returned `bool` says whether this case carries that deletion.
fn undonl_case_ops(
    seed: &mut u32,
    boundaries: usize,
    trailing: bool,
) -> Option<(Vec<usize>, Vec<EditOp>, bool)> {
    // Deliberately includes texts that ARE a newline and texts that END in one,
    // so an inverse that mishandles a newline has somewhere to go wrong.
    let insertions = ["z", "\n", "yy", "a\nb", "qqq\n", " "];

    // Two or three ops at distinct, ASCENDING anchors -- the order
    // `SourceEdit::inverse_all` documents as its precondition.
    let op_count = 2 + (undonl_rand(seed) as usize) % 2;
    // When the document ends in a newline, the last TWO boundaries bracket it,
    // and the deletion below claims them. Insertions stay strictly before, so the
    // ops remain ascending and disjoint.
    let insert_limit = if trailing {
        boundaries.saturating_sub(2).max(1)
    } else {
        boundaries
    };
    let mut picks: Vec<usize> = Vec::new();
    for _ in 0..op_count {
        picks.push((undonl_rand(seed) as usize) % insert_limit);
    }
    picks.sort_unstable();
    picks.dedup();
    // The trailing half appends a deletion below, so one insertion there already
    // makes a multi-op transaction. Requiring two insertions on both halves
    // dropped the multi-op count to 192 and tripped this test's own >= 200
    // assertion on clean code.
    let min_inserts = usize::from(!trailing) + 1;
    if picks.len() < min_inserts {
        return None; // not a multi-op case
    }

    let mut ops: Vec<EditOp> = picks
        .iter()
        .map(|p| {
            let ins = insertions[(undonl_rand(seed) as usize) % insertions.len()];
            insert_at(&format!("a{p}"), ins)
        })
        .collect();

    let deletes_trailing_newline = trailing && boundaries >= 2;
    if deletes_trailing_newline {
        ops.push(EditOp::DeleteRange {
            range: range(
                &format!("a{}", boundaries - 2),
                &format!("a{}", boundaries - 1),
            ),
        });
    }
    Some((picks, ops, deletes_trailing_newline))
}

/// Commit, undo and redo one case; return the first violation it shows.
///
/// Both directions are checked, because they fail independently: undo must
/// restore the pre-commit bytes and redo the post-commit bytes. A commit that
/// does not move the bytes is itself a violation -- a round trip over a no-op
/// proves nothing about an inverse. A commit the document REFUSES is skipped,
/// not counted: it records no history to undo.
fn undonl_round_trip(text: &str, ops: Vec<EditOp>, label: &str) -> Option<String> {
    let (mut state, mut anchors) = doc(text);
    let before = state.rope().to_bytes();
    let revision = state.revision();

    if state
        .commit(&tx("t1", revision, ops), &mut anchors)
        .is_err()
    {
        return None;
    }
    let after_commit = state.rope().to_bytes();
    if after_commit == before {
        return Some(format!("{label}: the commit did not move the bytes"));
    }

    state.undo(&mut anchors).expect("an undo is not an error");
    let after_undo = state.rope().to_bytes();
    if after_undo != before {
        return Some(format!(
            "{label}: undo gave {:?}, wanted {:?}",
            String::from_utf8_lossy(&after_undo),
            String::from_utf8_lossy(&before)
        ));
    }

    state.redo(&mut anchors).expect("a redo is not an error");
    let after_redo = state.rope().to_bytes();
    if after_redo != after_commit {
        return Some(format!(
            "{label}: redo gave {:?}, wanted {:?}",
            String::from_utf8_lossy(&after_redo),
            String::from_utf8_lossy(&after_commit)
        ));
    }
    None
}

/// The undo/redo round trip over MULTI-OPERATION transactions, with and
/// without a trailing newline.
///
/// REVIEW-150-R3's sweep found `ctrl+y` changing the document's trailing
/// newline and read it as an inexact inverse. It is not: the reader's own
/// backspace removed that newline and redo re-applied the removal. But the
/// sweep drove keystrokes, and a keystroke commits ONE operation, which leaves
/// `SourceEdit::inverse_all`'s `grown`/`shrunk` correction at zero and
/// therefore untested. This is the test that reaches it.
///
/// Both directions are asserted, because they can fail independently: undo
/// must restore the pre-commit bytes, and redo must restore the post-commit
/// bytes. And each case asserts the commit MOVED the bytes first -- a round
/// trip over a commit that changed nothing proves nothing about an inverse.
///
/// The case generator is [`undonl_case_ops`] and the execution is
/// [`undonl_round_trip`]; this drives them and owns the counts.
#[test]
fn the_multi_op_round_trip_is_byte_exact_with_and_without_a_trailing_newline() {
    let bases = [
        "Hello, world",
        "ab\n## Section\n1. one\n* two",
        "one\ntwo\nthree",
        "x",
    ];

    let mut seed: u32 = 0x5EED_0E0F;
    let mut cases = 0usize;
    let mut multi_op_cases = 0usize;
    let mut deleted_trailing_newline_cases = 0usize;
    let mut problems: Vec<String> = Vec::new();

    for (b, base) in bases.iter().enumerate() {
        for trailing in [false, true] {
            let text = if trailing {
                format!("{base}\n")
            } else {
                (*base).to_string()
            };
            let boundaries = text.char_indices().count() + 1;
            for case in 0..30 {
                cases += 1;
                let Some((picks, ops, deletes_trailing_newline)) =
                    undonl_case_ops(&mut seed, boundaries, trailing)
                else {
                    continue; // not a multi-op case; it would prove nothing here
                };
                multi_op_cases += 1;
                if deletes_trailing_newline {
                    deleted_trailing_newline_cases += 1;
                }

                let label = format!("doc {b} trailing={trailing} case {case} anchors {picks:?}");
                if let Some(problem) = undonl_round_trip(&text, ops, &label) {
                    problems.push(problem);
                }
            }
        }
    }

    assert_eq!(
        problems,
        [] as [String; 0],
        "{} multi-op round-trip violations; first 5:\n{}",
        problems.len(),
        problems
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(cases, 240, "4 documents x 2 forms x 30 cases");
    assert!(
        multi_op_cases >= 200,
        "only {multi_op_cases} cases actually carried two or more operations, \
         which is the whole point of this test"
    );
    // The same discipline the count above applies, and for the same reason: a
    // generator that stopped deleting would leave this test passing on a
    // mutation that drops a restored trailing newline -- which is exactly how it
    // read when REVIEW called it unfalsifiable.
    assert!(
        deleted_trailing_newline_cases >= 100,
        "only {deleted_trailing_newline_cases} cases deleted the trailing \
         newline; without those the inverse never has a removed newline to \
         restore and this test cannot see a mutation that drops one"
    );
    println!(
        "multi-op round trip: {cases} cases, {multi_op_cases} with 2+ ops, \
         {deleted_trailing_newline_cases} deleting the trailing newline, 0 violations"
    );
}

// EX-UNDO-PIN-RELAND -- end ------------------------------------------------

// --- F-008-UBI-02, Wave 4: the commit carries the workspace identity --------

fn ws(id: &str) -> WorkspaceId {
    WorkspaceId(id.to_owned())
}

fn committed(outcome: HistoryOutcome) -> CommitResult {
    match outcome {
        HistoryOutcome::Committed { result, .. } => result,
        other => panic!("expected a committed history outcome, got {other:?}"),
    }
}

/// `F-008-UBI-02` (Wave 4 acceptance): the workspace identity shown after an
/// undo or redo is the one the commit carried. Forward, undo and redo commits
/// each carry the identity the document is bound to.
#[test]
fn undo_and_redo_commits_carry_the_bound_workspace_identity() {
    let (mut state, mut anchors) = doc("Hello, world");
    state.set_workspace_id(Some(ws("path#00000000000000aa")));
    let start = state.revision();

    let forward = state
        .commit(&tx("t1", start, vec![insert_at("a5", "xxx")]), &mut anchors)
        .expect("the forward commit");
    let undone = committed(state.undo(&mut anchors).expect("undo"));
    let redone = committed(state.redo(&mut anchors).expect("redo"));

    for (name, commit) in [("forward", &forward), ("undo", &undone), ("redo", &redone)] {
        assert_eq!(
            commit.workspace_id,
            Some(ws("path#00000000000000aa")),
            "the {name} commit must carry the bound workspace identity"
        );
    }
}

/// An unbound document reports `None` on every commit: the identity is never
/// invented (the absence is explicit, like the selection metadata's).
#[test]
fn an_unbound_document_commits_carry_no_workspace_identity() {
    let (mut state, mut anchors) = doc("Hello, world");
    let start = state.revision();
    let forward = state
        .commit(&tx("t1", start, vec![insert_at("a5", "xxx")]), &mut anchors)
        .expect("forward");
    let undone = committed(state.undo(&mut anchors).expect("undo"));
    let redone = committed(state.redo(&mut anchors).expect("redo"));
    assert_eq!(forward.workspace_id, None);
    assert_eq!(undone.workspace_id, None);
    assert_eq!(redone.workspace_id, None);
}

/// The identity is the document's binding at replay time, not a copy frozen in
/// the journal entry: rebinding between the forward commit and the undo is
/// reflected by the undo (and the entry is not rewritten).
#[test]
fn undo_carries_the_current_binding_not_the_one_at_forward_time() {
    let (mut state, mut anchors) = doc("Hello, world");
    state.set_workspace_id(Some(ws("old")));
    let start = state.revision();
    let forward = state
        .commit(&tx("t1", start, vec![insert_at("a5", "xxx")]), &mut anchors)
        .expect("forward");
    assert_eq!(forward.workspace_id, Some(ws("old")));

    state.set_workspace_id(Some(ws("new")));
    let undone = committed(state.undo(&mut anchors).expect("undo"));
    assert_eq!(undone.workspace_id, Some(ws("new")));
    assert_eq!(state.workspace_id(), Some(&ws("new")));
}

/// A rejected replay changes nothing, binding included (F-008-UNW-01 shape):
/// an empty-history undo reports `NothingToDo`, which carries no commit, and
/// leaves the binding untouched.
#[test]
fn nothing_to_undo_leaves_the_workspace_binding_untouched() {
    let (mut state, mut anchors) = doc("Hello");
    state.set_workspace_id(Some(ws("w")));
    assert!(matches!(
        state.undo(&mut anchors).expect("undo"),
        HistoryOutcome::NothingToDo
    ));
    assert_eq!(state.workspace_id(), Some(&ws("w")));
}

// --- R6: the journal is bounded (issue 253) ---------------------------------

/// Commit `count` one-byte inserts at the start of `state`, numbering the
/// transactions `e0..`. Returns the bytes after each commit would be too large
/// to keep, so callers snapshot only what they need.
fn commit_n(state: &mut DocumentState, anchors: &mut AnchorTable, from: usize, count: usize) {
    for i in from..from + count {
        let revision = state.revision();
        state
            .commit(
                &tx(&format!("e{i}"), revision, vec![insert_at("a0", "x")]),
                anchors,
            )
            .expect("a one-byte insert commits");
    }
}

/// R6-HIST-01. Gherkin "journal stops growing at the cap".
// traceability: untraced - R6-HIST requirements live in the slice spec (issue 253); no F- clause covers the journal bound
#[test]
fn history_len_never_exceeds_max_entries() {
    let (mut state, mut anchors) = doc("");
    commit_n(&mut state, &mut anchors, 0, MAX_HISTORY_ENTRIES);
    assert_eq!(state.history().len(), MAX_HISTORY_ENTRIES);
    commit_n(&mut state, &mut anchors, MAX_HISTORY_ENTRIES, 3);
    assert_eq!(
        state.history().len(),
        MAX_HISTORY_ENTRIES,
        "three commits past the cap leave the journal at the cap"
    );
    assert_eq!(
        state.history().applied().len(),
        MAX_HISTORY_ENTRIES,
        "and every retained entry is still applied"
    );
}

/// R6-HIST-02.
// traceability: untraced - R6-HIST requirements live in the slice spec (issue 253); no F- clause covers the journal bound
#[test]
fn history_drops_oldest_entry_first_at_cap() {
    let (mut state, mut anchors) = doc("");
    commit_n(&mut state, &mut anchors, 0, MAX_HISTORY_ENTRIES + 2);
    let applied = state.history().applied();
    assert_eq!(applied[0].forward.id, TransactionId("e2".into()));
    assert_eq!(applied[1].forward.id, TransactionId("e3".into()));
    assert_eq!(
        applied[MAX_HISTORY_ENTRIES - 1].forward.id,
        TransactionId(format!("e{}", MAX_HISTORY_ENTRIES + 1)),
        "the newest entry is last"
    );
}

/// R6-HIST-03 and R6-HIST-06. Gherkin "retained edits still undo".
// traceability: untraced - R6-HIST requirements live in the slice spec (issue 253); no F- clause covers the journal bound
#[test]
fn history_retained_entries_undo_to_exact_prior_bytes() {
    let extra = 5;
    let (mut state, mut anchors) = doc("");
    commit_n(&mut state, &mut anchors, 0, MAX_HISTORY_ENTRIES + extra);
    let total = MAX_HISTORY_ENTRIES + extra;
    assert_eq!(state.rope().to_bytes(), vec![b'x'; total]);
    assert_eq!(state.revision().0, u64::try_from(total).unwrap());
    for step in 1..=MAX_HISTORY_ENTRIES {
        let outcome = state.undo(&mut anchors).expect("undo is not an error");
        assert!(matches!(outcome, HistoryOutcome::Committed { .. }));
        if step % 2500 == 0 || step == MAX_HISTORY_ENTRIES {
            assert_eq!(
                state.rope().to_bytes(),
                vec![b'x'; total - step],
                "undo {step} restored the exact prior bytes"
            );
        }
    }
    assert_eq!(state.rope().to_bytes(), vec![b'x'; extra]);
}

/// R6-HIST-04.
// traceability: untraced - R6-HIST requirements live in the slice spec (issue 253); no F- clause covers the journal bound
#[test]
fn history_undo_past_the_cap_is_nothing_to_do() {
    let (mut state, mut anchors) = doc("");
    commit_n(&mut state, &mut anchors, 0, MAX_HISTORY_ENTRIES + 1);
    for _ in 0..MAX_HISTORY_ENTRIES {
        state.undo(&mut anchors).expect("undo");
    }
    let bytes = state.rope().to_bytes();
    let revision = state.revision();
    let outcome = state.undo(&mut anchors).expect("undo is not an error");
    assert_eq!(outcome, HistoryOutcome::NothingToDo);
    assert_eq!(state.rope().to_bytes(), bytes);
    assert_eq!(state.revision(), revision);
    assert_eq!(bytes, vec![b'x'], "the drained edit is not undoable");
}

/// R6-HIST-05. Also the redo-branch Gherkin: a new edit after an undo drops it.
// traceability: untraced - R6-HIST requirements live in the slice spec (issue 253); no F- clause covers the journal bound
#[test]
fn history_undo_and_redo_do_not_change_journal_length() {
    let (mut state, mut anchors) = doc("");
    commit_n(&mut state, &mut anchors, 0, MAX_HISTORY_ENTRIES + 1);
    state.undo(&mut anchors).expect("undo");
    assert_eq!(state.history().len(), MAX_HISTORY_ENTRIES);
    state.redo(&mut anchors).expect("redo");
    assert_eq!(state.history().len(), MAX_HISTORY_ENTRIES);
    state.undo(&mut anchors).expect("undo");
    assert!(state.history().can_redo());
    commit_n(&mut state, &mut anchors, MAX_HISTORY_ENTRIES + 1, 1);
    assert!(!state.history().can_redo(), "the redo branch is dropped");
    assert_eq!(state.history().len(), MAX_HISTORY_ENTRIES);
}
