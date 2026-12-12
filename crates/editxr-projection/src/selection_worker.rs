//! Worker-side repair of value selection snapshots against a staged source.
//!
//! This module never mutates a document or a history entry. A source proposal
//! stays with its reducer-owned token; the worker owns an immutable staged view
//! and keeps every `GraphemeSearch` on this call's stack across `Pending`.

use editxr_document::{
    validate_snapshot, Affinity, BufferRevision, DocumentRope, SelectionDirection,
    SelectionEndpoint, SelectionMetadata, SelectionSnapshot, SelectionValidationError,
    StagedSourceView,
};

use crate::grapheme_kernel::{Answer, GraphemeSearch, KernelError, Query, Step};

/// Identity to compare with the reducer's still-accepted FIFO head and token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairJobKey {
    /// Global source-command FIFO admission sequence.
    pub admission_seq: u64,
    /// Reducer-issued identity for this prepared proposal.
    pub proposal_id: u64,
    /// Revision captured by the prepared proposal.
    pub base_revision: BufferRevision,
}

/// Which endpoint a bounded kernel step is repairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointRole {
    /// Both identical endpoints of a collapsed caret.
    Caret,
    /// Range anchor endpoint.
    Anchor,
    /// Range active endpoint.
    Active,
}

/// One completed bounded kernel step that still needs source context.
/// `slices_done` counts calls to `GraphemeSearch::step`, not source bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceProgress {
    /// Accepted source proposal that owns this progress event.
    pub job: RepairJobKey,
    /// Endpoint whose cursor remains live on the worker stack.
    pub endpoint: EndpointRole,
    /// Boundary query currently in progress.
    pub question: Query,
    /// Cumulative bounded kernel steps in this job.
    pub slices_done: u64,
}

/// The progress channel cannot retain a wakeup for this accepted job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressDeliveryError {
    /// The runtime progress channel or worker supervisor is unavailable.
    Unavailable,
}

/// Failure before publication. The reducer must report it for the accepted
/// command and release its source barrier; the worker cannot cancel that head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairError {
    /// Input selection is not a valid scalar-coordinate snapshot.
    InvalidSnapshot(SelectionValidationError),
    /// Production grapheme search rejected or failed a query.
    Kernel {
        /// Endpoint being repaired.
        endpoint: EndpointRole,
        /// Boundary query being asked.
        question: Query,
        /// Underlying production-kernel failure.
        error: KernelError,
    },
    /// The production kernel answered a different query shape.
    UnexpectedAnswer {
        /// Endpoint being repaired.
        endpoint: EndpointRole,
        /// Boundary query being asked.
        question: Query,
    },
    /// No boundary exists in the requested direction.
    NoBoundary {
        /// Endpoint being repaired.
        endpoint: EndpointRole,
        /// Boundary query being asked.
        question: Query,
    },
    /// Affinity-based endpoint repair would reverse or collapse a range.
    /// ADR-006 has no adopted rule for overriding the endpoint affinities here.
    DirectionConflict {
        /// Direction that must be preserved.
        direction: SelectionDirection,
        /// Repaired anchor byte offset.
        anchor: usize,
        /// Repaired active byte offset.
        active: usize,
    },
    /// Cumulative slice counter cannot advance without reuse.
    SliceCountExhausted,
    /// Progress could not reach the runtime adapter.
    ProgressDelivery(ProgressDeliveryError),
}

/// A typed failure that remains attributable to the accepted source head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairFailure {
    /// Accepted source proposal that failed.
    pub job: RepairJobKey,
    /// Bounded kernel steps completed before failure.
    pub slices_done: u64,
    /// Typed reason for prepublication failure.
    pub reason: RepairError,
}

/// A repaired value snapshot for core to install in the same reducer transition
/// as successful `finalize_publication`. Replay history stays unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairCompletion {
    /// Accepted source proposal whose result is ready.
    pub job: RepairJobKey,
    /// Bounded kernel steps completed before success.
    pub slices_done: u64,
    /// EGC-valid derived selection for core installation.
    pub selection: SelectionMetadata,
}

/// Repair a scalar-valid requested selection against the staged final source.
///
/// `staged` is owned by this worker stack frame. The progress sink should send
/// bounded wakeups; a full ADR-013 completion channel blocks the worker rather
/// than dropping a source result. This function has no cancellation or coalescing
/// input. Core checks `RepairJobKey` and the still-held token before publication.
///
/// The caller supplies already-transformed after-source offsets. Forward local
/// selection derivation, external edit transforms, and replay coordinate choice
/// belong to core. For replay, pass the stored before/after side selected by
/// `restore_plan` and install this result separately; do not rebind history.
///
/// # Errors
/// Returns a typed failure for malformed input, a kernel error, lost progress
/// delivery, or a range whose direction cannot be preserved under affinities.
#[allow(clippy::needless_pass_by_value)]
pub fn repair_staged_selection(
    staged: StagedSourceView,
    job: RepairJobKey,
    requested: SelectionMetadata,
    mut progress: impl FnMut(SliceProgress) -> Result<(), ProgressDeliveryError>,
) -> Result<RepairCompletion, RepairFailure> {
    let mut slices_done = 0;
    let repaired = match requested {
        SelectionMetadata::Absent => Ok(SelectionMetadata::Absent),
        SelectionMetadata::Present(snapshot) => repair_snapshot(
            staged.after_rope(),
            &snapshot,
            job,
            &mut slices_done,
            &mut progress,
        )
        .map(SelectionMetadata::Present),
    };
    repaired
        .map(|selection| RepairCompletion {
            job,
            slices_done,
            selection,
        })
        .map_err(|reason| RepairFailure {
            job,
            slices_done,
            reason,
        })
}

fn repair_snapshot(
    source: &DocumentRope,
    requested: &SelectionSnapshot,
    job: RepairJobKey,
    slices_done: &mut u64,
    progress: &mut impl FnMut(SliceProgress) -> Result<(), ProgressDeliveryError>,
) -> Result<SelectionSnapshot, RepairError> {
    validate_snapshot(requested, source.len_bytes(), |offset| {
        source.is_char_boundary(offset)
    })
    .map_err(RepairError::InvalidSnapshot)?;

    let repaired = if requested.direction == SelectionDirection::Collapsed {
        let caret = repair_endpoint(
            source,
            requested.active,
            EndpointRole::Caret,
            job,
            slices_done,
            progress,
        )?;
        SelectionSnapshot {
            anchor: caret,
            active: caret,
            direction: SelectionDirection::Collapsed,
        }
    } else {
        let anchor = repair_endpoint(
            source,
            requested.anchor,
            EndpointRole::Anchor,
            job,
            slices_done,
            progress,
        )?;
        let active = repair_endpoint(
            source,
            requested.active,
            EndpointRole::Active,
            job,
            slices_done,
            progress,
        )?;
        let preserves_direction = match requested.direction {
            SelectionDirection::Forward => anchor.byte_offset < active.byte_offset,
            SelectionDirection::Backward => anchor.byte_offset > active.byte_offset,
            SelectionDirection::Collapsed => unreachable!("handled above"),
        };
        let (anchor, active) = if preserves_direction {
            (anchor, active)
        } else {
            // Outward fallback: L <= low < high <= R
            let (low_req, high_req, low_role, high_role) = match requested.direction {
                SelectionDirection::Forward => (
                    &requested.anchor,
                    &requested.active,
                    EndpointRole::Anchor,
                    EndpointRole::Active,
                ),
                SelectionDirection::Backward => (
                    &requested.active,
                    &requested.anchor,
                    EndpointRole::Active,
                    EndpointRole::Anchor,
                ),
                SelectionDirection::Collapsed => unreachable!(),
            };

            let mut low_endpoint = *low_req;
            low_endpoint.affinity = Affinity::Before;
            let l_repaired =
                repair_endpoint(source, low_endpoint, low_role, job, slices_done, progress)?;

            let mut high_endpoint = *high_req;
            high_endpoint.affinity = Affinity::After;
            let r_repaired =
                repair_endpoint(source, high_endpoint, high_role, job, slices_done, progress)?;

            let fallback_low = SelectionEndpoint {
                byte_offset: l_repaired.byte_offset,
                affinity: low_req.affinity,
            };
            let fallback_high = SelectionEndpoint {
                byte_offset: r_repaired.byte_offset,
                affinity: high_req.affinity,
            };

            match requested.direction {
                SelectionDirection::Forward => (fallback_low, fallback_high),
                SelectionDirection::Backward => (fallback_high, fallback_low),
                SelectionDirection::Collapsed => unreachable!(),
            }
        };
        SelectionSnapshot {
            anchor,
            active,
            direction: requested.direction,
        }
    };
    validate_snapshot(&repaired, source.len_bytes(), |offset| {
        source.is_char_boundary(offset)
    })
    .map_err(RepairError::InvalidSnapshot)?;
    Ok(repaired)
}

fn repair_endpoint(
    source: &DocumentRope,
    endpoint: SelectionEndpoint,
    role: EndpointRole,
    job: RepairJobKey,
    slices_done: &mut u64,
    progress: &mut impl FnMut(SliceProgress) -> Result<(), ProgressDeliveryError>,
) -> Result<SelectionEndpoint, RepairError> {
    let is_boundary = ask(
        source,
        endpoint.byte_offset,
        Query::IsBoundary,
        role,
        job,
        slices_done,
        progress,
    )?;
    match is_boundary {
        Answer::IsBoundary(true) => return Ok(endpoint),
        Answer::IsBoundary(false) => {}
        _ => {
            return Err(RepairError::UnexpectedAnswer {
                endpoint: role,
                question: Query::IsBoundary,
            })
        }
    }
    let question = match endpoint.affinity {
        Affinity::After => Query::Next,
        Affinity::Before => Query::Previous,
    };
    let answer = ask(
        source,
        endpoint.byte_offset,
        question,
        role,
        job,
        slices_done,
        progress,
    )?;
    let offset = match (question, answer) {
        (Query::Next, Answer::Next(Some(offset)))
        | (Query::Previous, Answer::Previous(Some(offset))) => offset,
        (Query::Next, Answer::Next(None)) | (Query::Previous, Answer::Previous(None)) => {
            return Err(RepairError::NoBoundary {
                endpoint: role,
                question,
            });
        }
        _ => {
            return Err(RepairError::UnexpectedAnswer {
                endpoint: role,
                question,
            })
        }
    };
    Ok(SelectionEndpoint {
        byte_offset: offset,
        affinity: endpoint.affinity,
    })
}

fn ask(
    source: &DocumentRope,
    offset: usize,
    question: Query,
    role: EndpointRole,
    job: RepairJobKey,
    slices_done: &mut u64,
    progress: &mut impl FnMut(SliceProgress) -> Result<(), ProgressDeliveryError>,
) -> Result<Answer, RepairError> {
    let mut search =
        GraphemeSearch::new(source, offset, question).map_err(|error| RepairError::Kernel {
            endpoint: role,
            question,
            error,
        })?;
    loop {
        // The SAME cursor and its PreContext state survive every Pending step.
        let step = search.step().map_err(|error| RepairError::Kernel {
            endpoint: role,
            question,
            error,
        })?;
        *slices_done = slices_done
            .checked_add(1)
            .ok_or(RepairError::SliceCountExhausted)?;
        match step {
            Step::Ready(answer) => return Ok(answer),
            Step::Pending => progress(SliceProgress {
                job,
                endpoint: role,
                question,
                slices_done: *slices_done,
            })
            .map_err(RepairError::ProgressDelivery)?,
        }
    }
}

#[cfg(test)]
#[path = "selection_worker_tests.rs"]
mod tests;
