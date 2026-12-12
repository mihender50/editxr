use super::*;
use proptest::prelude::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn doc(text: &str) -> (DocumentState, AnchorTable) {
    let state = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).unwrap());
    let table = AnchorTable::new();
    (state, table)
}

fn tx(base: BufferRevision, ops: Vec<EditOp>) -> Transaction {
    Transaction {
        id: TransactionId("tx-1".into()),
        base_revision: base,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops,
    }
}

fn insert_at(anchor: &str, text: &str) -> EditOp {
    EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId(anchor.to_owned()),
            affinity: Affinity::Before,
        },
        text: text.to_owned(),
    }
}

fn range(start: &str, end: &str) -> AnchorRange {
    AnchorRange {
        start: AnchorRef {
            anchor_id: AnchorId(start.to_owned()),
            affinity: Affinity::Before,
        },
        end: AnchorRef {
            anchor_id: AnchorId(end.to_owned()),
            affinity: Affinity::Before,
        },
    }
}

fn replace(start: &str, end: &str, text: &str) -> EditOp {
    EditOp::ReplaceRange {
        range: range(start, end),
        text: text.to_owned(),
    }
}

#[test]
fn an_anchor_before_an_insertion_does_not_move() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("before", 2);
    anchors.insert_byte_offset("at", 5);
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("at", "xxx")]),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("before".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
}

#[test]
fn an_anchor_after_an_insertion_shifts_by_the_inserted_length() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("at", 5);
    anchors.insert_byte_offset("after", 8);
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("at", "xxx")]),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("after".into())),
        Some(LogicalPosition::ByteOffset(11))
    );
}

#[test]
fn an_anchor_at_the_insertion_point_with_before_affinity_stays_put() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_anchor(Anchor {
        id: AnchorId("at".into()),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(5),
    });
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("at", "xxx")]),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("at".into())),
        Some(LogicalPosition::ByteOffset(5))
    );
}

#[test]
fn an_anchor_at_the_insertion_point_with_after_affinity_moves_past_the_text() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_anchor(Anchor {
        id: AnchorId("at_after".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(5),
    });
    anchors.insert_byte_offset("at", 5); // for the edit op
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("at", "xxx")]),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("at_after".into())),
        Some(LogicalPosition::ByteOffset(8))
    );
}

#[test]
fn an_anchor_before_a_deletion_does_not_move() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("before", 2);
    anchors.insert_byte_offset("s", 5);
    anchors.insert_byte_offset("e", 7);
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("s", "e"),
                }],
            ),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("before".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
}

#[test]
fn an_anchor_after_a_deletion_shifts_left_by_the_deleted_length() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("s", 5);
    anchors.insert_byte_offset("e", 7);
    anchors.insert_byte_offset("after", 9);
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("s", "e"),
                }],
            ),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("after".into())),
        Some(LogicalPosition::ByteOffset(7))
    );
}

#[test]
fn an_anchor_at_either_end_of_a_deletion_collapses_to_the_range_start() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("s", 5);
    anchors.insert_byte_offset("e", 7);
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("s", "e"),
                }],
            ),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("s".into())),
        Some(LogicalPosition::ByteOffset(5))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("e".into())),
        Some(LogicalPosition::ByteOffset(5))
    );
}

#[test]
fn anchors_move_once_per_commit_across_multiple_disjoint_edits() {
    let (mut state, mut anchors) = doc("Hello, world!");
    anchors.insert_byte_offset("s1", 2);
    anchors.insert_byte_offset("e1", 4);
    anchors.insert_byte_offset("s2", 7);
    anchors.insert_byte_offset("e2", 10);
    anchors.insert_byte_offset("mid", 6);
    anchors.insert_byte_offset("after", 11);

    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    EditOp::DeleteRange {
                        range: range("s1", "e1"),
                    },
                    EditOp::DeleteRange {
                        range: range("s2", "e2"),
                    },
                ],
            ),
            &mut anchors,
        )
        .unwrap();

    assert_eq!(
        anchors.resolve(&AnchorId("mid".into())),
        Some(LogicalPosition::ByteOffset(4))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("after".into())),
        Some(LogicalPosition::ByteOffset(6))
    );
}

#[test]
fn anchors_agree_with_the_rope_before_the_revision_increments() {
    struct PanicStore(AnchorStoreIdentity);

    impl AnchorResolver for PanicStore {
        fn resolve(&self, _id: &AnchorId) -> Option<LogicalPosition> {
            Some(LogicalPosition::ByteOffset(5))
        }
    }
    impl AnchorStore for PanicStore {
        fn publication_identity(&self) -> AnchorStoreIdentity {
            self.0.clone()
        }
        fn apply_committed_edits_reporting(&mut self, _: &[SourceEdit]) -> Vec<AnchorRestoration> {
            self.0.advance();
            panic!("Step 5 reached");
        }
    }
    let (mut state, _anchors) = doc("Hello, world");
    let mut store = PanicStore(AnchorStoreIdentity::fresh());
    let res = catch_unwind(AssertUnwindSafe(|| {
        state.commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("at", "xxx")]),
            &mut store,
        )
    }));
    assert!(res.is_err());
    assert_eq!(state.rope().to_bytes(), b"Helloxxx, world");
    assert_eq!(state.revision(), BufferRevision::INITIAL);
}

#[test]
fn an_anchor_strictly_inside_a_deletion_is_invalidated_not_relocated() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("s", 5);
    anchors.insert_byte_offset("e", 8);
    anchors.insert_byte_offset("mid", 6);
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("s", "e"),
                }],
            ),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(anchors.resolve(&AnchorId("mid".into())), None);
}

#[test]
fn using_an_invalidated_anchor_in_a_later_transaction_is_rejected() {
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("s", 5);
    anchors.insert_byte_offset("e", 8);
    anchors.insert_byte_offset("mid", 6);
    state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![EditOp::DeleteRange {
                    range: range("s", "e"),
                }],
            ),
            &mut anchors,
        )
        .unwrap();

    let err = state
        .commit(
            &tx(BufferRevision(1), vec![insert_at("mid", "x")]),
            &mut anchors,
        )
        .unwrap_err();
    assert!(matches!(
        err,
        CommitRejection::InvalidOperation {
            reason: OpRejection::UnknownAnchor { .. },
            ..
        }
    ));
}

#[test]
fn a_rejected_transaction_leaves_every_anchor_where_it_was() {
    // Round 4 (S2-P2-03). This test is named for step 5's atomicity, so it must die
    // when step 5 moves AND when it disappears. It therefore rejects LATE and then
    // proves the accepted path still moves the anchor.
    //
    // Rejecting late is the half that catches a MOVED step 5. Two ops whose byte
    // ranges overlap are refused by the disjointness check, which runs after
    // compute_edit has produced every source edit -- the first point at which a
    // hoisted step 5 would already have rewritten the anchor table. The previous
    // shape rejected inside compute_edit, before any position step 5 could occupy,
    // which is why deleting step 5 outright left this test green (round-3 M5c).
    let (mut state, mut anchors) = doc("Hello, world");
    anchors.insert_byte_offset("r1s", 0);
    anchors.insert_byte_offset("r2s", 3);
    anchors.insert_byte_offset("r1e", 5);
    anchors.insert_byte_offset("r2e", 8);
    anchors.insert_byte_offset("at", 9);

    let err = state
        .commit(
            &tx(
                BufferRevision::INITIAL,
                vec![
                    replace("r1s", "r1e", "AAAA"), // [0, 5)
                    replace("r2s", "r2e", "BBBB"), // [3, 8) -- overlaps the first
                ],
            ),
            &mut anchors,
        )
        .unwrap_err();
    assert!(
        matches!(err, CommitRejection::OverlappingEdits { .. }),
        "the fixture must reach the disjointness check, not fail earlier: {err:?}"
    );
    assert_eq!(
        anchors.resolve(&AnchorId("at".into())),
        Some(LogicalPosition::ByteOffset(9)),
        "a transaction rejected after its edits were computed must not have moved an anchor"
    );

    // Positive half: the half that catches a DELETED step 5. Without it, removing
    // step 5 entirely satisfies the assertion above trivially and the test passes
    // while guarding nothing.
    state
        .commit(
            &tx(BufferRevision::INITIAL, vec![insert_at("r1s", "AAA")]),
            &mut anchors,
        )
        .unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("at".into())),
        Some(LogicalPosition::ByteOffset(12)),
        "an accepted transaction must move the anchor, or step 5 is not running at all"
    );
}

proptest! {
    #[test]
    fn prop_anchor_updates_are_deterministic_for_insert_and_delete(seed in any::<u64>()) {
        let (mut s1, mut a1) = doc("Hello");
        let (mut s2, mut a2) = doc("Hello");
        a1.insert_byte_offset("at", 2);
        a2.insert_byte_offset("at", 2);

        let op1 = if seed % 2 == 0 {
            insert_at("at", "foo")
        } else {
            a1.insert_byte_offset("del_end", 4);
            a2.insert_byte_offset("del_end", 4);
            EditOp::DeleteRange {
                range: AnchorRange {
                    start: AnchorRef { anchor_id: AnchorId("at".into()), affinity: Affinity::Before },
                    end: AnchorRef { anchor_id: AnchorId("del_end".into()), affinity: Affinity::Before },
                }
            }
        };

        let t1 = tx(BufferRevision::INITIAL, vec![op1.clone()]);
        s1.commit(&t1, &mut a1).unwrap();

        let t2 = tx(BufferRevision::INITIAL, vec![op1]);
        s2.commit(&t2, &mut a2).unwrap();

        assert_eq!(a1.resolve(&AnchorId("at".into())), a2.resolve(&AnchorId("at".into())));
    }

    #[test]
    fn prop_a_surviving_anchor_denotes_the_same_text_position(offset in 0usize..5, insert_pos in 0usize..5) {
        prop_assume!(offset != insert_pos);
        let (mut state, mut anchors) = doc("Hello");
        anchors.insert_byte_offset("at", offset);
        anchors.insert_byte_offset("ins", insert_pos);

        let left_byte = if offset > 0 { Some(state.rope().to_bytes()[offset - 1]) } else { None };
        let right_byte = if offset < 5 { Some(state.rope().to_bytes()[offset]) } else { None };

        state.commit(&tx(BufferRevision::INITIAL, vec![insert_at("ins", "XYZ")]), &mut anchors).unwrap();

        let LogicalPosition::ByteOffset(new_pos) = anchors.resolve(&AnchorId("at".into())).unwrap() else { unreachable!() };

        let bytes = state.rope().to_bytes();
        if let Some(lb) = left_byte {
            prop_assert_eq!(bytes[new_pos - 1], lb);
        }
        if let Some(rb) = right_byte {
            prop_assert_eq!(bytes[new_pos], rb);
        }
    }

    #[test]
    fn prop_a_rejected_transaction_never_moves_an_anchor(failure_shape in 0usize..3) {
        // Round 4 (S2-P2-03): every shape is now rejected by the disjointness check,
        // i.e. AFTER compute_edit has built the source edits, so a hoisted step 5 is
        // caught. The accepted commit at the end is what catches a deleted step 5.
        let (mut state, mut anchors) = doc("Hello, world");
        anchors.insert_byte_offset("a", 0);
        anchors.insert_byte_offset("b", 2);
        anchors.insert_byte_offset("c", 3);
        anchors.insert_byte_offset("d", 4);
        anchors.insert_byte_offset("e", 5);
        anchors.insert_byte_offset("f", 6);
        anchors.insert_byte_offset("g", 8);
        anchors.insert_byte_offset("at", 9);

        let ops = match failure_shape {
            // partial overlap: [0,5) and [3,8)
            0 => vec![replace("a", "e", "AAAA"), replace("c", "g", "BBBB")],
            // containment: [0,8) contains [2,4)
            1 => vec![replace("a", "g", "AAAA"), replace("b", "d", "BBBB")],
            // identical ranges: [2,6) twice
            2 => vec![replace("b", "f", "AAAA"), replace("b", "f", "BBBB")],
            _ => unreachable!(),
        };

        let err = state.commit(&tx(BufferRevision::INITIAL, ops), &mut anchors).unwrap_err();
        prop_assert!(
            matches!(err, CommitRejection::OverlappingEdits { .. }),
            "shape {} must reach the disjointness check: {:?}", failure_shape, err
        );
        prop_assert_eq!(
            anchors.resolve(&AnchorId("at".into())),
            Some(LogicalPosition::ByteOffset(9))
        );

        // Positive half -- dies if step 5 is deleted.
        state.commit(&tx(BufferRevision::INITIAL, vec![insert_at("a", "AAA")]), &mut anchors).unwrap();
        prop_assert_eq!(
            anchors.resolve(&AnchorId("at".into())),
            Some(LogicalPosition::ByteOffset(12))
        );
    }
}

#[test]
fn an_anchor_at_the_end_of_a_replace_with_before_affinity_collapses_to_the_range_start() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        position: LogicalPosition::ByteOffset(5),
        affinity: Affinity::Before,
    });
    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "ZZ".to_owned(),
    };
    anchors.insert_byte_offset("start", 2);
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("end".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
}

#[test]
fn an_anchor_at_the_end_of_a_replace_with_after_affinity_lands_after_the_replacement() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("end".into()),
        position: LogicalPosition::ByteOffset(5),
        affinity: Affinity::After,
    });
    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "ZZ".to_owned(),
    };
    anchors.insert_byte_offset("start", 2);
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("end".into())),
        Some(LogicalPosition::ByteOffset(4))
    );
}

#[test]
fn an_anchor_at_the_start_of_a_replace_with_before_affinity_stays_at_the_range_start() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("start".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::Before,
    });
    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "ZZ".to_owned(),
    };
    anchors.insert_byte_offset("end", 5);
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("start".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
}

#[test]
fn an_anchor_at_the_start_of_a_replace_with_after_affinity_lands_after_the_replacement() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("start".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::After,
    });
    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "ZZ".to_owned(),
    };
    anchors.insert_byte_offset("end", 5);
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();
    assert_eq!(
        anchors.resolve(&AnchorId("start".into())),
        Some(LogicalPosition::ByteOffset(4))
    );
}

#[test]
fn an_anchor_at_either_end_of_a_pure_delete_still_collapses_to_the_range_start() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("start_b".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::Before,
    });
    anchors.insert_anchor(Anchor {
        id: AnchorId("start_a".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::After,
    });
    anchors.insert_anchor(Anchor {
        id: AnchorId("end_b".into()),
        position: LogicalPosition::ByteOffset(5),
        affinity: Affinity::Before,
    });
    anchors.insert_anchor(Anchor {
        id: AnchorId("end_a".into()),
        position: LogicalPosition::ByteOffset(5),
        affinity: Affinity::After,
    });

    let op = EditOp::DeleteRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start_b".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end_b".into()),
                affinity: Affinity::Before,
            },
        },
    };
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();

    assert_eq!(
        anchors.resolve(&AnchorId("start_b".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("start_a".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("end_b".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("end_a".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
}

#[test]
fn an_anchor_strictly_inside_a_replace_is_still_invalidated() {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_byte_offset("start", 2);
    anchors.insert_byte_offset("mid", 3);
    anchors.insert_byte_offset("end", 5);
    let op = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "ZZ".to_owned(),
    };
    let tx_obj = tx(BufferRevision::INITIAL, vec![op]);
    state.commit(&tx_obj, &mut anchors).unwrap();
    assert_eq!(anchors.resolve(&AnchorId("mid".into())), None);

    // Sticky
    anchors.insert_byte_offset("dummy", 0);
    let tx2 = tx(state.revision(), vec![insert_at("dummy", "x")]);
    state.commit(&tx2, &mut anchors).unwrap();
    assert_eq!(anchors.resolve(&AnchorId("mid".into())), None);
}

// And the new multi-op test for issue 31!
#[test]
fn a_multi_op_transaction_landing_a_zero_width_insert_on_a_deleted_range_endpoint_behaves_correctly(
) {
    let (mut state, mut anchors) = doc("0123456789");
    anchors.insert_anchor(Anchor {
        id: AnchorId("start_b".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::Before,
    });
    anchors.insert_anchor(Anchor {
        id: AnchorId("start_a".into()),
        position: LogicalPosition::ByteOffset(2),
        affinity: Affinity::After,
    });

    let op_ins = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start_b".into()),
            affinity: Affinity::Before,
        },
        text: "A".to_owned(),
    };
    anchors.insert_byte_offset("end", 5);
    let op_rep = EditOp::ReplaceRange {
        range: AnchorRange {
            start: AnchorRef {
                anchor_id: AnchorId("start_b".into()),
                affinity: Affinity::Before,
            },
            end: AnchorRef {
                anchor_id: AnchorId("end".into()),
                affinity: Affinity::Before,
            },
        },
        text: "B".to_owned(),
    };
    let tx_obj = tx(BufferRevision::INITIAL, vec![op_ins, op_rep]);
    state.commit(&tx_obj, &mut anchors).unwrap();

    assert_eq!(
        anchors.resolve(&AnchorId("start_b".into())),
        Some(LogicalPosition::ByteOffset(2))
    );
    assert_eq!(
        anchors.resolve(&AnchorId("start_a".into())),
        Some(LogicalPosition::ByteOffset(4))
    );
}
