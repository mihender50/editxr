use super::*;
use editxr_document::{
    AnchorId, AnchorRef, AnchorTable, DocumentState, EditOp, MutationOrigin, PrepareHistoryOutcome,
    SelectionMetadataPair, SelectionRestore, Transaction, TransactionId, TransactionMetadata,
};

fn staged_after(text: &str) -> StagedSourceView {
    let state = DocumentState::new(DocumentRope::from_bytes(b"").expect("empty UTF-8"));
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("start", 0);
    let transaction = Transaction {
        id: TransactionId("staged-worker-fixture".to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: state.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("start".to_owned()),
                affinity: Affinity::After,
            },
            text: text.to_owned(),
        }],
        metadata: TransactionMetadata::default(),
    };
    state
        .prepare_forward_publication(&transaction, &anchors)
        .expect("prepare staged source")
        .staged_source()
        .clone()
}

fn key() -> RepairJobKey {
    RepairJobKey {
        admission_seq: 17,
        proposal_id: 29,
        base_revision: BufferRevision::INITIAL,
    }
}

fn caret(offset: usize, affinity: Affinity) -> SelectionMetadata {
    SelectionMetadata::Present(SelectionSnapshot::caret_at(offset, affinity))
}

fn completed_caret(result: &RepairCompletion) -> usize {
    let SelectionMetadata::Present(snapshot) = &result.selection else {
        panic!("expected repaired caret");
    };
    assert_eq!(snapshot.direction, SelectionDirection::Collapsed);
    assert_eq!(snapshot.anchor, snapshot.active);
    snapshot.active.byte_offset
}

#[test]
fn combining_insert_after_affinity_repairs_right() {
    let result = repair_staged_selection(
        staged_after("e\u{301}"),
        key(),
        caret(1, Affinity::After),
        |_| Ok(()),
    )
    .expect("joined cluster has right boundary");
    assert_eq!(result.job, key());
    assert_eq!(completed_caret(&result), 3);
}

#[test]
fn ri_pair_backward_range_keeps_direction_and_affinities() {
    let requested = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 8,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 4,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Backward,
    };
    let result = repair_staged_selection(
        staged_after("🇺🇸"),
        key(),
        SelectionMetadata::Present(requested),
        |_| Ok(()),
    )
    .expect("RI pair repair");
    let SelectionMetadata::Present(snapshot) = result.selection else {
        panic!("present");
    };
    assert_eq!(snapshot.direction, SelectionDirection::Backward);
    assert_eq!(
        snapshot.anchor,
        SelectionEndpoint {
            byte_offset: 8,
            affinity: Affinity::After
        }
    );
    assert_eq!(
        snapshot.active,
        SelectionEndpoint {
            byte_offset: 0,
            affinity: Affinity::Before
        }
    );
}

#[test]
fn forward_range_at_existing_boundaries_keeps_direction() {
    let requested = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 0,
            affinity: Affinity::Before,
        },
        active: SelectionEndpoint {
            byte_offset: 2,
            affinity: Affinity::After,
        },
        direction: SelectionDirection::Forward,
    };
    let result = repair_staged_selection(
        staged_after("ab"),
        key(),
        SelectionMetadata::Present(requested.clone()),
        |_| Ok(()),
    )
    .expect("already EGC-valid range");
    assert_eq!(result.selection, SelectionMetadata::Present(requested));
}

#[test]
fn actual_ropey_seam_inside_joined_cluster_repairs_without_flat_oracle() {
    let text = format!("{}e{}z", "a".repeat(4090), "\u{301}".repeat(6000));
    let view = staged_after(&text);
    let cluster_start = 4090;
    let cluster_end = text.len() - 1;
    let mut cumulative = 0;
    let seam = view
        .after_rope()
        .byte_chunks(0..text.len())
        .expect("valid range")
        .find_map(|chunk| {
            cumulative += chunk.len();
            (cumulative > cluster_start && cumulative < cluster_end).then_some(cumulative)
        })
        .expect("measured Ropey seam inside one cluster");
    assert!(view.after_rope().is_char_boundary(seam));
    let result = repair_staged_selection(view, key(), caret(seam, Affinity::After), |_| Ok(()))
        .expect("seam repair");
    assert_eq!(completed_caret(&result), cluster_end);
}

#[test]
fn over_64k_cluster_reports_ordered_slices_and_completes() {
    let text = format!("a{}b", "\u{301}".repeat(40_000));
    let mut progress = Vec::new();
    let result = repair_staged_selection(
        staged_after(&text),
        key(),
        caret(1, Affinity::After),
        |slice| {
            progress.push(slice);
            Ok(())
        },
    )
    .expect("long EGC continues");
    assert_eq!(completed_caret(&result), text.len() - 1);
    assert!(
        progress.len() > 2,
        "more than one bounded context slice needed"
    );
    assert!(progress.iter().all(|slice| slice.job == key()));
    assert!(progress
        .windows(2)
        .all(|pair| pair[0].slices_done < pair[1].slices_done));
    assert!(result.slices_done > progress.last().unwrap().slices_done);
}

#[test]
fn long_ri_precontext_resumes_same_cursor() {
    let text = "🇺".repeat(5_000);
    let offset = 4 * 4_999;
    let mut progress = 0;
    let result = repair_staged_selection(
        staged_after(&text),
        key(),
        caret(offset, Affinity::Before),
        |_| {
            progress += 1;
            Ok(())
        },
    )
    .expect("RI parity context");
    assert_eq!(completed_caret(&result), offset - 4);
    assert!(
        progress > 2,
        "parity search must continue through PreContext"
    );
}

#[test]
fn absent_selection_does_not_start_kernel_or_invent_cursor() {
    let result = repair_staged_selection(
        staged_after("e\u{301}"),
        key(),
        SelectionMetadata::Absent,
        |_| panic!("Absent must not search"),
    )
    .expect("Absent is a value, not a default caret");
    assert_eq!(result.selection, SelectionMetadata::Absent);
    assert_eq!(result.slices_done, 0);
}

#[test]
fn direction_conflict_uses_outward_fallback_to_preserve_direction() {
    // Two adjacent EGCs (`a\u{0301}a\u{0301}`, boundaries 0, 3, 6)
    let requested = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 4,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };
    let completion = repair_staged_selection(
        staged_after("a\u{301}a\u{301}"),
        key(),
        SelectionMetadata::Present(requested),
        |_| Ok(()),
    )
    .expect("outward fallback");

    let SelectionMetadata::Present(repaired) = completion.selection else {
        panic!("present");
    };
    assert_eq!(repaired.direction, SelectionDirection::Forward);
    // Forward requested 1/After and 4/Before must produce 0/After and 6/Before.
    assert_eq!(
        repaired.anchor,
        SelectionEndpoint {
            byte_offset: 0,
            affinity: Affinity::After
        }
    );
    assert_eq!(
        repaired.active,
        SelectionEndpoint {
            byte_offset: 6,
            affinity: Affinity::Before
        }
    );

    // Boundary/interior pair: (0/After and 1/Before) -> 0/After and 3/Before
    let requested_pair = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 0,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Forward,
    };
    let completion_pair = repair_staged_selection(
        staged_after("a\u{301}"),
        key(),
        SelectionMetadata::Present(requested_pair),
        |_| Ok(()),
    )
    .expect("outward fallback");

    let SelectionMetadata::Present(repaired_pair) = completion_pair.selection else {
        panic!("present");
    };
    assert_eq!(repaired_pair.direction, SelectionDirection::Forward);
    assert_eq!(
        repaired_pair.anchor,
        SelectionEndpoint {
            byte_offset: 0,
            affinity: Affinity::After
        }
    );
    assert_eq!(
        repaired_pair.active,
        SelectionEndpoint {
            byte_offset: 3,
            affinity: Affinity::Before
        }
    );
}

#[test]
fn bad_scalar_and_progress_failure_are_typed() {
    let invalid = repair_staged_selection(
        staged_after("e\u{301}"),
        key(),
        caret(2, Affinity::After),
        |_| Ok(()),
    )
    .expect_err("UTF-8 interior must reject");
    assert!(matches!(
        invalid.reason,
        RepairError::InvalidSnapshot(SelectionValidationError::NotScalarBoundary { .. })
    ));
    assert_eq!(invalid.slices_done, 0);

    let text = format!("a{}b", "\u{301}".repeat(40_000));
    let failed_progress = repair_staged_selection(
        staged_after(&text),
        key(),
        caret(1, Affinity::After),
        |_| Err(ProgressDeliveryError::Unavailable),
    )
    .expect_err("lost wakeup must not look like completion");
    assert_eq!(
        failed_progress.reason,
        RepairError::ProgressDelivery(ProgressDeliveryError::Unavailable)
    );
    assert!(failed_progress.slices_done > 0);

    let mixed_collapsed = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 1,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Collapsed,
    };
    let invalid_collapsed = repair_staged_selection(
        staged_after("a\u{301}"),
        key(),
        SelectionMetadata::Present(mixed_collapsed),
        |_| Ok(()),
    )
    .expect_err("mixed affinity collapsed must reject");
    assert!(matches!(
        invalid_collapsed.reason,
        RepairError::InvalidSnapshot(_)
    ));
}

#[test]
fn undo_worker_repairs_stored_side_without_rewriting_journal() {
    let source = "🇺🇸";
    let mut state = DocumentState::new(DocumentRope::from_bytes(source.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    anchors.insert_byte_offset("end", source.len());
    let backward = SelectionSnapshot {
        anchor: SelectionEndpoint {
            byte_offset: 8,
            affinity: Affinity::After,
        },
        active: SelectionEndpoint {
            byte_offset: 4,
            affinity: Affinity::Before,
        },
        direction: SelectionDirection::Backward,
    };
    let transaction = Transaction {
        id: TransactionId("replay-fixture".to_owned()),
        origin: MutationOrigin::HumanInput,
        base_revision: state.revision(),
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("end".to_owned()),
                affinity: Affinity::After,
            },
            text: "!".to_owned(),
        }],
        metadata: TransactionMetadata {
            selection: SelectionMetadataPair {
                before: SelectionMetadata::Present(backward.clone()),
                after: SelectionMetadata::Present(backward.clone()),
            },
            ..TransactionMetadata::default()
        },
    };
    state.commit(&transaction, &mut anchors).unwrap();
    let journal_before = state.history().applied().to_vec();
    let source_before = state.rope().to_bytes();
    let PrepareHistoryOutcome::Ready(token) = state.prepare_undo_publication(&anchors).unwrap()
    else {
        panic!("undo token ready");
    };
    let SelectionRestore::Snapshot(selection_before) =
        token.restore_plan().restored_selection_after_finalize()
    else {
        panic!("undo restores stored before side");
    };
    let completion = repair_staged_selection(
        token.staged_source().clone(),
        key(),
        SelectionMetadata::Present(selection_before),
        |_| Ok(()),
    )
    .expect("repair before publication");
    let SelectionMetadata::Present(repaired) = completion.selection else {
        panic!("present");
    };
    assert_eq!(repaired.active.byte_offset, 0);
    assert_eq!(repaired.anchor.byte_offset, 8);
    assert_eq!(state.history().applied(), journal_before.as_slice());
    assert_eq!(state.rope().to_bytes(), source_before);
    // Core retains `token` and may finalize+install only after matching completion key.
}
