//! Prepared source publication and reducer-owned selection installation.
//!
//! The source FIFO retains later commands while `selection_publication` is
//! present. Only the immutable staged source leaves this single-writer owner.

use editxr_document::{
    Affinity, MutationOrigin, PrepareHistoryOutcome, PreparedPublication, PublicationKind,
    SelectionDirection, SelectionEndpoint, SelectionMetadata, SelectionMetadataPair,
    SelectionRestore, SelectionSnapshot, SourceEdit,
};
use editxr_projection::selection_worker::{RepairCompletion, RepairFailure, RepairJobKey};

use crate::command::AppCommand;
use crate::effect::Effect;
use crate::state::{
    CoreOutcome, EditorState, SelectionPublicationFlight, SelectionRestoreIntent, SourceTarget,
};

fn reject(state: &mut EditorState, reason: impl Into<String>) -> Vec<Effect> {
    state.last_outcome = Some(CoreOutcome::Rejected(reason.into()));
    Vec::new()
}

/// Begin one source command. The document token remains in the reducer until
/// a matching completion is reduced.
#[allow(clippy::too_many_lines)]
pub(crate) fn begin(
    state: &mut EditorState,
    command: AppCommand,
    accepted_order: Option<u64>,
) -> Vec<Effect> {
    if state.selection_publication.is_some() {
        return reject(state, "accepted source head still awaits selection repair");
    }
    if state.selection_revision != state.document.revision() {
        return reject(state, "installed selection belongs to a different revision");
    }
    let admission_seq = if let Some(order) = accepted_order {
        state.source_admission_sequence = state.source_admission_sequence.max(order);
        order
    } else {
        let Some(sequence) = state.source_admission_sequence.checked_add(1) else {
            return reject(state, "source admission sequence exhausted");
        };
        state.source_admission_sequence = sequence;
        sequence
    };

    let (target, prepared, forward_pair) = match command {
        AppCommand::SemanticEdit {
            target,
            mut transaction,
            anchors,
        } => {
            if !super::reducer::target_matches(state, &target)
                || !super::reducer::semantic_allowed(state)
            {
                return Vec::new();
            }
            // Which origins may commit here.
            //
            // `Undo` and `Redo` stay refused, and that is the whole of the
            // remaining rule: both are *produced by* `DocumentState::undo`
            // and `redo` (see `MutationOrigin`'s own docs), and passing one
            // to `commit` by hand suppresses line-ending normalisation and
            // the step-11 journal append. They have their own commands,
            // `SemanticUndo` and `SemanticRedo`. So this gate still has a
            // job and can still fail.
            //
            // `HumanInput` and `HumanCommand` are admitted. No normative
            // text ever excluded them: the v3.0 §8.3 commit contract has no
            // origin step, ADR-004 ("commit is the single choke point")
            // lists all seven variants uniformly, and ADR-035 (Accepted) is
            // explicit that "the bound applies only when origin is
            // Agent {..}. All six other variants -- HumanInput,
            // HumanCommand, Undo, Redo, DiskReload, Recovery -- are not
            // bounded at the commit path", requiring a test that a human
            // paste over the agent bound STILL COMMITS. The normative annex
            // ("this annex is normative ... this annex wins") puts "human
            // source input" and "accepted mutation command" in the
            // never-droppable class. And this crate itself already builds
            // human-origin transactions in five production modules
            // (`context_menu.rs`, `front_matter.rs`, `link_editing.rs`,
            // `list_editing.rs`, `task_list.rs`), which this gate refused.
            //
            // The refusal cited an "integrated input kernel" that appears in
            // no spec file in the repository -- only in the message below.
            if !matches!(
                &transaction.origin,
                MutationOrigin::Agent { .. }
                    | MutationOrigin::Recovery
                    | MutationOrigin::DiskReload
                    | MutationOrigin::HumanInput
                    | MutationOrigin::HumanCommand
            ) {
                return reject(state, "replay origin needs SemanticUndo or SemanticRedo");
            }
            // Install the anchors this edit names, before it is prepared
            // against the live table. This is the reducer doing the
            // changing, which is what `EditorState.anchors` requires.
            for anchor in anchors {
                let _ = state.anchors.insert_anchor(anchor);
            }
            let supplied_pair = transaction.metadata.selection.clone();
            // Document prepares the source edits once; core then derives the
            // authoritative UI pair from its installed selection.
            transaction.metadata.selection = SelectionMetadataPair::default();
            let prepared = match state
                .document
                .prepare_forward_publication(&transaction, &state.anchors)
            {
                Ok(prepared) => prepared,
                Err(error) => {
                    let message = format!("{error:?}");
                    state.last_commit_rejection = Some(error);
                    return reject(state, message);
                }
            };
            let pair = match &state.installed_selection {
                SelectionMetadata::Absent => None,
                SelectionMetadata::Present(before) => {
                    let after = match transform_snapshot(before, prepared.source_edits()) {
                        Ok(after) => after,
                        Err(error) => return reject(state, error),
                    };
                    Some(SelectionMetadataPair {
                        before: SelectionMetadata::Present(before.clone()),
                        after: SelectionMetadata::Present(after),
                    })
                }
            };
            if supplied_pair != SelectionMetadataPair::default()
                && pair.as_ref() != Some(&supplied_pair)
            {
                return reject(
                    state,
                    "supplied selection metadata disagrees with core selection",
                );
            }
            (target, prepared, pair)
        }
        AppCommand::SemanticUndo { target } => {
            if !super::reducer::target_matches(state, &target)
                || !super::reducer::semantic_allowed(state)
            {
                return Vec::new();
            }
            let prepared = match state.document.prepare_undo_publication(&state.anchors) {
                Ok(PrepareHistoryOutcome::Ready(prepared)) => *prepared,
                Ok(PrepareHistoryOutcome::NothingToDo) => {
                    state.last_outcome = Some(CoreOutcome::NothingToUndoOrRedo);
                    return Vec::new();
                }
                Ok(PrepareHistoryOutcome::StaleEntry { .. }) => {
                    state.last_outcome = Some(CoreOutcome::StaleHistory);
                    return Vec::new();
                }
                Err(error) => return reject(state, format!("{error:?}")),
            };
            (target, prepared, None)
        }
        AppCommand::SemanticRedo { target } => {
            if !super::reducer::target_matches(state, &target)
                || !super::reducer::semantic_allowed(state)
            {
                return Vec::new();
            }
            let prepared = match state.document.prepare_redo_publication(&state.anchors) {
                Ok(PrepareHistoryOutcome::Ready(prepared)) => *prepared,
                Ok(PrepareHistoryOutcome::NothingToDo) => {
                    state.last_outcome = Some(CoreOutcome::NothingToUndoOrRedo);
                    return Vec::new();
                }
                Ok(PrepareHistoryOutcome::StaleEntry { .. }) => {
                    state.last_outcome = Some(CoreOutcome::StaleHistory);
                    return Vec::new();
                }
                Err(error) => return reject(state, format!("{error:?}")),
            };
            (target, prepared, None)
        }
        _ => return reject(state, "publication requires a semantic source command"),
    };

    let requested = match prepared.kind() {
        PublicationKind::Forward => forward_pair
            .as_ref()
            .map_or(SelectionMetadata::Absent, |pair| pair.after.clone()),
        PublicationKind::UndoReplay { .. } | PublicationKind::RedoReplay { .. } => {
            match prepared.restore_plan().restored_selection_after_finalize() {
                SelectionRestore::Absent => SelectionMetadata::Absent,
                SelectionRestore::Snapshot(snapshot) => SelectionMetadata::Present(snapshot),
            }
        }
    };
    if requested == SelectionMetadata::Absent {
        if state.installed_selection != SelectionMetadata::Absent {
            return reject(
                state,
                "selection transform for absent metadata is not implemented",
            );
        }
        return publish(state, prepared, &target, forward_pair, requested);
    }
    let Some(proposal_id) = state.selection_proposal_sequence.checked_add(1) else {
        return reject(state, "selection proposal sequence exhausted");
    };
    state.selection_proposal_sequence = proposal_id;
    let job = RepairJobKey {
        admission_seq,
        proposal_id,
        base_revision: state.document.revision(),
    };
    let staged = Box::new(prepared.staged_source().clone());
    state.selection_publication = Some(SelectionPublicationFlight {
        target: target.clone(),
        job,
        requested: requested.clone(),
        prepared,
        forward_pair,
    });
    vec![Effect::RepairSelection {
        target,
        job,
        staged,
        requested,
    }]
}

// The accepted AnchorTable rule operates on the same sorted before-source
// SourceEdit list. An interior endpoint gets a fresh right-survivor position;
// the worker then repairs it to a final grapheme boundary.
fn transform_endpoint(
    endpoint: SelectionEndpoint,
    edits: &[SourceEdit],
) -> Result<SelectionEndpoint, &'static str> {
    let original = endpoint.byte_offset;
    let mut delta = 0_i128;
    for edit in edits {
        let start = edit.byte_range.start;
        let end = edit.byte_range.end;
        if start < original && original < end {
            return transform_endpoint(
                SelectionEndpoint {
                    byte_offset: end,
                    affinity: Affinity::After,
                },
                edits,
            );
        }
        let inserted =
            i128::try_from(edit.inserted.len()).map_err(|_| "selection transform size overflow")?;
        let removed =
            i128::try_from(end - start).map_err(|_| "selection transform size overflow")?;
        let step = if end < original {
            inserted - removed
        } else if original == start || original == end {
            i128::try_from(start).map_err(|_| "selection transform size overflow")?
                - i128::try_from(original).map_err(|_| "selection transform size overflow")?
                + if endpoint.affinity == Affinity::After {
                    inserted
                } else {
                    0
                }
        } else {
            0
        };
        delta = delta
            .checked_add(step)
            .ok_or("selection transform delta overflow")?;
    }
    let result = i128::try_from(original)
        .map_err(|_| "selection transform size overflow")?
        .checked_add(delta)
        .ok_or("selection transform offset overflow")?;
    Ok(SelectionEndpoint {
        byte_offset: usize::try_from(result).map_err(|_| "selection transform offset overflow")?,
        affinity: endpoint.affinity,
    })
}

fn transform_snapshot(
    before: &SelectionSnapshot,
    edits: &[SourceEdit],
) -> Result<SelectionSnapshot, &'static str> {
    let active = transform_endpoint(before.active, edits)?;
    let mut anchor = if before.direction == SelectionDirection::Collapsed {
        active
    } else {
        transform_endpoint(before.anchor, edits)?
    };
    let direction = if anchor.byte_offset == active.byte_offset {
        anchor = active;
        SelectionDirection::Collapsed
    } else {
        before.direction
    };
    Ok(SelectionSnapshot {
        anchor,
        active,
        direction,
    })
}

fn publish(
    state: &mut EditorState,
    mut prepared: PreparedPublication,
    target: &SourceTarget,
    forward_pair: Option<SelectionMetadataPair>,
    repaired: SelectionMetadata,
) -> Vec<Effect> {
    let kind = prepared.kind();
    if let Some(mut pair) = forward_pair {
        pair.after = repaired.clone();
        if let Err(error) = prepared.rebind_forward_selection(pair) {
            return reject(state, format!("{error:?}"));
        }
    }
    // F-008-UBI-02: the bound identity lives on the state; sync it onto the
    // document at the commit so that no document-replacement path (open,
    // harness, recovery) can leave a stale or missing identity on the commit.
    state
        .document
        .set_workspace_id(state.workspace_id.clone().map(editxr_document::WorkspaceId));
    let result = state
        .document
        .finalize_publication(prepared, &mut state.anchors);
    match result {
        Ok(outcome) => {
            let revision = outcome.commit.revision;
            state
                .last_commit_workspace_id
                .clone_from(&outcome.commit.workspace_id);
            state.installed_selection = repaired.clone();
            state.selection_revision = revision;
            state.pending_selection_restore = match kind {
                PublicationKind::Forward => None,
                PublicationKind::UndoReplay { .. } | PublicationKind::RedoReplay { .. } => {
                    Some(SelectionRestoreIntent {
                        document_key: target.document_key,
                        revision,
                        restored_selection: match repaired {
                            SelectionMetadata::Absent => SelectionRestore::Absent,
                            SelectionMetadata::Present(snapshot) => {
                                SelectionRestore::Snapshot(snapshot)
                            }
                        },
                    })
                }
            };
            state.last_outcome = Some(CoreOutcome::Committed(revision));
            Vec::new()
        }
        Err(error) => reject(state, format!("{error:?}")),
    }
}

/// Complete one worker job on the reducer thread. A stale result leaves the
/// accepted source head and non-clone token intact.
pub(crate) fn complete(
    state: &mut EditorState,
    target: &SourceTarget,
    result: Result<RepairCompletion, RepairFailure>,
) -> Vec<Effect> {
    let job = match &result {
        Ok(completion) => completion.job,
        Err(failure) => failure.job,
    };
    let matching = state.selection_publication.as_ref().is_some_and(|flight| {
        flight.target == *target
            && flight.job == job
            && state.document_key == Some(target.document_key)
            && state.path_key.as_ref() == Some(&target.path_key)
            && state.document.revision() == job.base_revision
    });
    if !matching {
        state.last_outcome = Some(CoreOutcome::StaleCompletion);
        return Vec::new();
    }
    let Some(flight) = state.selection_publication.take() else {
        state.last_outcome = Some(CoreOutcome::StaleCompletion);
        return Vec::new();
    };
    match result {
        Err(failure) => {
            state.last_outcome = Some(CoreOutcome::SelectionRepairFailed(failure.reason));
            Vec::new()
        }
        Ok(completion) => {
            let same_shape = match (&flight.requested, &completion.selection) {
                (SelectionMetadata::Absent, SelectionMetadata::Absent) => true,
                (SelectionMetadata::Present(before), SelectionMetadata::Present(after)) => {
                    before.direction == after.direction
                        && before.anchor.affinity == after.anchor.affinity
                        && before.active.affinity == after.active.affinity
                }
                _ => false,
            };
            if !same_shape {
                return reject(
                    state,
                    "selection worker changed presence, direction or affinity",
                );
            }
            if let SelectionMetadata::Present(snapshot) = &completion.selection {
                if let Err(error) = editxr_document::validate_snapshot(
                    snapshot,
                    flight.prepared.staged_source().after_len_bytes(),
                    |offset| {
                        flight
                            .prepared
                            .staged_source()
                            .after_is_char_boundary(offset)
                    },
                ) {
                    return reject(state, format!("invalid repaired selection: {error}"));
                }
            }
            publish(
                state,
                flight.prepared,
                &flight.target,
                flight.forward_pair,
                completion.selection,
            )
        }
    }
}
