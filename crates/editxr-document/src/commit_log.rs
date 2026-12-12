//! Opt-in commit-time change recording and process-unique document generations
//! (F-060, ADR-043, `D-INTERFACES.md` §2).
//!
//! Recording is off by default with zero allocation until
//! [`DocumentState::set_commit_recording(true)`](crate::DocumentState::set_commit_recording)
//! is enabled. When active, every successful publication through
//! [`DocumentState::finalize_publication`](crate::DocumentState::finalize_publication)
//! — covering forward commits, `undo`, and `redo` — appends one [`CommitRecord`]
//! carrying ascending, disjoint pre-commit [`SourceEdit`]s.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::{BufferRevision, MutationOrigin, SourceEdit};

/// Maximum number of queued [`CommitRecord`] entries before the log overflows.
pub const MAX_COMMIT_LOG_RECORDS: usize = 4096;

/// Maximum queued text bytes across [`CommitRecord::source_edits`] before the
/// log overflows (8 MiB).
pub const MAX_COMMIT_LOG_BYTES: usize = 8 * 1024 * 1024;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// One committed publication drained from [`DocumentState::take_commit_records`](crate::DocumentState::take_commit_records).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRecord {
    /// Revision immediately before this commit.
    pub previous_revision: BufferRevision,
    /// Revision immediately after this commit (`previous_revision + 1`).
    pub revision: BufferRevision,
    /// Origin of the mutation (`HumanInput`, `HumanCommand`, `Agent`, `Undo`, `Redo`, etc.).
    pub origin: MutationOrigin,
    /// Ascending, disjoint edits in pre-commit byte offsets.
    pub source_edits: Vec<SourceEdit>,
}

/// Batch of commit records drained from one [`DocumentState`](crate::DocumentState).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRecords {
    /// Generation of the [`DocumentState`](crate::DocumentState) at drain time.
    pub generation: u64,
    /// Dense sequence of commits since the previous drain, empty on overflow.
    pub records: Vec<CommitRecord>,
    /// True when more than [`MAX_COMMIT_LOG_RECORDS`] records or
    /// [`MAX_COMMIT_LOG_BYTES`] of edit text accumulated since the last drain.
    pub overflowed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct CommitLog {
    recording: bool,
    records: Vec<CommitRecord>,
    queued_bytes: usize,
    overflowed: bool,
}

impl CommitLog {
    pub(crate) const fn new() -> Self {
        Self {
            recording: false,
            records: Vec::new(),
            queued_bytes: 0,
            overflowed: false,
        }
    }

    pub(crate) const fn is_recording(&self) -> bool {
        self.recording
    }

    pub(crate) fn set_recording(&mut self, on: bool) {
        if on {
            if !self.recording {
                self.recording = true;
                self.records.clear();
                self.queued_bytes = 0;
                self.overflowed = false;
            }
        } else {
            self.recording = false;
            self.records = Vec::new();
            self.queued_bytes = 0;
            self.overflowed = false;
        }
    }

    pub(crate) fn reset_records(&mut self) {
        self.records.clear();
        self.queued_bytes = 0;
        self.overflowed = false;
    }

    pub(crate) fn record(
        &mut self,
        previous_revision: BufferRevision,
        revision: BufferRevision,
        origin: MutationOrigin,
        source_edits: Vec<SourceEdit>,
    ) {
        if !self.recording || self.overflowed {
            return;
        }
        let edit_bytes: usize = source_edits.iter().fold(0usize, |acc, edit| {
            acc.saturating_add(edit.removed.len())
                .saturating_add(edit.inserted.len())
        });
        if self.records.len() >= MAX_COMMIT_LOG_RECORDS
            || self.queued_bytes.saturating_add(edit_bytes) > MAX_COMMIT_LOG_BYTES
        {
            self.records.clear();
            self.queued_bytes = 0;
            self.overflowed = true;
            return;
        }
        self.queued_bytes = self.queued_bytes.saturating_add(edit_bytes);
        self.records.push(CommitRecord {
            previous_revision,
            revision,
            origin,
            source_edits,
        });
    }

    pub(crate) fn take(&mut self, generation: u64) -> CommitRecords {
        self.queued_bytes = 0;
        CommitRecords {
            generation,
            records: std::mem::take(&mut self.records),
            overflowed: std::mem::replace(&mut self.overflowed, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Affinity, AnchorId, AnchorRange, AnchorRef, AnchorTable, ClientId, DocumentRope,
        DocumentState, EditOp, HistoryOutcome, Transaction, TransactionId, TransactionMetadata,
    };

    fn make_doc(text: &str) -> (DocumentState, AnchorTable) {
        let state =
            DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).expect("valid utf-8"));
        let mut anchors = AnchorTable::new();
        for (i, (offset, _)) in text.char_indices().enumerate() {
            anchors.insert_byte_offset(&format!("a{i}"), offset);
        }
        anchors.insert_byte_offset(&format!("a{}", text.chars().count()), text.len());
        (state, anchors)
    }

    fn anchor(id: &str) -> AnchorRef {
        AnchorRef {
            anchor_id: AnchorId(id.to_owned()),
            affinity: Affinity::After,
        }
    }

    fn tx_with_origin(
        base: BufferRevision,
        origin: MutationOrigin,
        ops: Vec<EditOp>,
    ) -> Transaction {
        Transaction {
            id: TransactionId(format!("tx-{}", base.get())),
            origin,
            base_revision: base,
            ops,
            metadata: TransactionMetadata::default(),
        }
    }

    // traceability: F-060 - F-060 IDR-02 DocumentState::generation() uniqueness across new/clone/reload/recovery
    // mutant: return constant generation or omit generation bump on reload/restore_recovery
    #[test]
    fn generation_is_unique_across_new_clone_reload_and_recovery() {
        let mut doc1 = DocumentState::new(DocumentRope::from_bytes(b"hello").expect("utf-8"));
        let doc2 = DocumentState::new(DocumentRope::from_bytes(b"hello").expect("utf-8"));
        let g1 = doc1.generation();
        let g2 = doc2.generation();
        assert!(g1 > 0, "generation must be non-zero");
        assert!(
            g2 > g1,
            "each new DocumentState gets a strictly higher generation"
        );
        assert_eq!(doc1, doc2, "value PartialEq must ignore generation");

        let cloned = doc1.clone();
        let g_clone = cloned.generation();
        assert!(g_clone > g2, "clone must receive a fresh generation");
        assert_eq!(doc1, cloned, "cloned DocumentState remains value-equal");

        doc1.set_commit_recording(true);
        let _ = doc1.reload(DocumentRope::from_bytes(b"reloaded").expect("utf-8"));
        let g_reload = doc1.generation();
        assert!(
            g_reload > g_clone,
            "in-place reload must advance generation"
        );

        // A rejected restore_recovery must not alter generation.
        let bad_recovery = doc1.restore_recovery(
            DocumentRope::from_bytes(b"bad").expect("utf-8"),
            BufferRevision::from_u64(0),
            BufferRevision::from_u64(0),
        );
        assert!(bad_recovery.is_err());
        assert_eq!(doc1.generation(), g_reload);

        let rev_after_reload = doc1.revision();
        doc1.restore_recovery(
            DocumentRope::from_bytes(b"recovered").expect("utf-8"),
            rev_after_reload.next(),
            rev_after_reload,
        )
        .expect("valid recovery");
        let g_recovered = doc1.generation();
        assert!(
            g_recovered > g_reload,
            "in-place restore_recovery must advance generation"
        );
    }

    // traceability: F-060 - F-060-UBI-20/F-060-UBI-21 commit recording off by default and cleared when disabled
    // mutant: enable recording by default or keep stale records when disabling recording
    #[test]
    fn commit_recording_is_off_by_default_and_disabling_clears_queue() {
        let (mut doc, mut anchors) = make_doc("abcdef");

        let t0 = tx_with_origin(
            doc.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "X".into(),
            }],
        );
        doc.commit(&t0, &mut anchors).expect("commit while off");
        let drained_off = doc.take_commit_records();
        assert_eq!(drained_off.generation, doc.generation());
        assert!(drained_off.records.is_empty());
        assert!(!drained_off.overflowed);

        doc.set_commit_recording(true);
        let t1 = tx_with_origin(
            doc.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "Q".into(),
            }],
        );
        doc.commit(&t1, &mut anchors).expect("commit while on");
        doc.set_commit_recording(false);
        let after_off = doc.take_commit_records();
        assert!(after_off.records.is_empty());
        assert!(!after_off.overflowed);
    }

    // traceability: F-060 - F-060-UBI-20/F-060-UBI-21 commit recording across forward commit, prepare/finalize, undo, and redo
    // mutant: M1 skip commit recording on UndoReplay or RedoReplay in DocumentState::finalize_publication
    #[test]
    fn commit_recording_tracks_dense_revisions_across_commit_undo_and_redo() {
        let (mut doc, mut anchors) = make_doc("abcdef");
        doc.set_commit_recording(true);
        let start_rev = doc.revision().get();

        // 1. HumanInput typed insert
        let t1 = tx_with_origin(
            doc.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "1".into(),
            }],
        );
        doc.commit(&t1, &mut anchors).expect("typed commit");

        // 2. HumanCommand (browser edit / paste) with two out-of-order ops -> ascending disjoint edits
        let t2 = tx_with_origin(
            doc.revision(),
            MutationOrigin::HumanCommand,
            vec![
                EditOp::InsertText {
                    at: anchor("a4"),
                    text: "tail".into(),
                },
                EditOp::ReplaceRange {
                    range: AnchorRange {
                        start: anchor("a1"),
                        end: anchor("a2"),
                    },
                    text: "BB".into(),
                },
            ],
        );
        doc.commit(&t2, &mut anchors).expect("multi-op commit");

        // 3. Agent commit via direct prepare_forward_publication + finalize_publication
        let t3 = tx_with_origin(
            doc.revision(),
            MutationOrigin::Agent {
                client_id: ClientId("agent-1".into()),
            },
            vec![EditOp::InsertText {
                at: anchor("a6"),
                text: "!".into(),
            }],
        );
        let prepared = doc
            .prepare_forward_publication(&t3, &anchors)
            .expect("prepare");
        doc.finalize_publication(prepared, &mut anchors)
            .expect("finalize");

        // Rejected commit (stale revision) must not emit a record.
        let bad = tx_with_origin(
            BufferRevision::from_u64(0),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "nope".into(),
            }],
        );
        assert!(doc.commit(&bad, &mut anchors).is_err());

        // 4. Undo (reverts t3) and 5. Redo (reapplies t3)
        assert!(matches!(
            doc.undo(&mut anchors).expect("undo"),
            HistoryOutcome::Committed { .. }
        ));
        assert!(matches!(
            doc.redo(&mut anchors).expect("redo"),
            HistoryOutcome::Committed { .. }
        ));

        let batch = doc.take_commit_records();
        assert_eq!(batch.generation, doc.generation());
        assert!(!batch.overflowed);
        assert_eq!(batch.records.len(), 5);
        for (i, rec) in batch.records.iter().enumerate() {
            let expected_prev = start_rev + i as u64;
            assert_eq!(rec.previous_revision.get(), expected_prev);
            assert_eq!(rec.revision.get(), expected_prev + 1);
        }
        assert_eq!(batch.records[0].origin, MutationOrigin::HumanInput);
        assert_eq!(batch.records[1].origin, MutationOrigin::HumanCommand);
        assert_eq!(
            batch.records[2].origin,
            MutationOrigin::Agent {
                client_id: ClientId("agent-1".into())
            }
        );
        assert_eq!(batch.records[3].origin, MutationOrigin::Undo);
        assert_eq!(batch.records[4].origin, MutationOrigin::Redo);

        let multi = &batch.records[1].source_edits;
        assert_eq!(multi.len(), 2);
        assert!(multi[0].byte_range.end <= multi[1].byte_range.start);
        assert_eq!(multi[0].inserted, "BB");
        assert_eq!(multi[1].inserted, "tail");
        assert_eq!(batch.records[3].source_edits[0].removed, "!");
        assert_eq!(batch.records[4].source_edits[0].inserted, "!");
        assert!(doc.take_commit_records().records.is_empty());
    }

    // traceability: F-060 - F-060 IDR-01 commit log overflow bounds (4096 records and 8 MiB text) and reload reset
    // mutant: omit record count or byte cap check in CommitLog::record
    #[test]
    fn commit_recording_overflows_cleanly_at_record_and_byte_caps() {
        let (mut doc, mut anchors) = make_doc("a");
        doc.set_commit_recording(true);

        // Exactly MAX_COMMIT_LOG_RECORDS commits stay within bound
        for _ in 0..MAX_COMMIT_LOG_RECORDS {
            let t = tx_with_origin(
                doc.revision(),
                MutationOrigin::HumanInput,
                vec![EditOp::InsertText {
                    at: anchor("a0"),
                    text: "x".into(),
                }],
            );
            doc.commit(&t, &mut anchors)
                .expect("commit within record cap");
        }
        let at_cap = doc.take_commit_records();
        assert!(!at_cap.overflowed);
        assert_eq!(at_cap.records.len(), MAX_COMMIT_LOG_RECORDS);

        // MAX_COMMIT_LOG_RECORDS + 1 overflows and drops records
        for _ in 0..=MAX_COMMIT_LOG_RECORDS {
            let t = tx_with_origin(
                doc.revision(),
                MutationOrigin::HumanInput,
                vec![EditOp::InsertText {
                    at: anchor("a0"),
                    text: "y".into(),
                }],
            );
            doc.commit(&t, &mut anchors)
                .expect("commit over record cap");
        }
        let over_cap = doc.take_commit_records();
        assert!(over_cap.overflowed);
        assert!(over_cap.records.is_empty());

        // Subsequent commit after drain records normally again
        let t_ok = tx_with_origin(
            doc.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "z".into(),
            }],
        );
        doc.commit(&t_ok, &mut anchors)
            .expect("post-overflow commit");
        let recovered = doc.take_commit_records();
        assert!(!recovered.overflowed);
        assert_eq!(recovered.records.len(), 1);

        // Byte cap (> 8 MiB text) triggers overflow with empty records
        let chunk = "b".repeat(1024 * 1024 + 1);
        for _ in 0..8 {
            let t = tx_with_origin(
                doc.revision(),
                MutationOrigin::HumanCommand,
                vec![EditOp::InsertText {
                    at: anchor("a0"),
                    text: chunk.clone(),
                }],
            );
            doc.commit(&t, &mut anchors).expect("large commit");
        }
        let over_bytes = doc.take_commit_records();
        assert!(over_bytes.overflowed);
        assert!(over_bytes.records.is_empty());

        // Reload clears queued pre-reload records while keeping recording enabled
        let (mut doc2, mut anchors2) = make_doc("hi");
        doc2.set_commit_recording(true);
        let pre = tx_with_origin(
            doc2.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("a0"),
                text: "!".into(),
            }],
        );
        doc2.commit(&pre, &mut anchors2).expect("pre-reload commit");
        let _ = doc2.reload(DocumentRope::from_bytes(b"fresh").expect("utf-8"));
        let after_reload = doc2.take_commit_records();
        assert!(
            after_reload.records.is_empty(),
            "reload must discard pre-reload queued records"
        );
        assert!(!after_reload.overflowed);

        let mut fresh_anchors = AnchorTable::new();
        fresh_anchors.insert_byte_offset("f0", 0);
        let post = tx_with_origin(
            doc2.revision(),
            MutationOrigin::HumanInput,
            vec![EditOp::InsertText {
                at: anchor("f0"),
                text: "?".into(),
            }],
        );
        doc2.commit(&post, &mut fresh_anchors)
            .expect("post-reload commit");
        let post_batch = doc2.take_commit_records();
        assert_eq!(
            post_batch.records.len(),
            1,
            "recording stays enabled across reload"
        );
    }
}
