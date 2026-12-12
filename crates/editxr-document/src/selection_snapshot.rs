//! Value snapshots for journal selection metadata (ADR-006, HISTORY-META-U0).
//!
//! Document-layer only: scalar-boundary and source-length validation. No grapheme
//! repair, no `AnchorStore` installation, no core/projection types.

use std::fmt;

use crate::Affinity;

/// Which coordinate space a snapshot was recorded in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionCoordinateSpace {
    /// The source as it stood before the recorded forward commit.
    BeforeSource,
    /// The source as it stood after the recorded forward commit.
    AfterSource,
}

/// Explicit presence or absence of a value snapshot on one journal side.
///
/// `Absent` is the default: callers that omit selection metadata commit with
/// both sides explicitly absent rather than synthesizing coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SelectionMetadata {
    /// No snapshot was supplied for this side.
    #[default]
    Absent,
    /// A value snapshot recorded in the coordinate space for this side.
    Present(SelectionSnapshot),
}

/// Before/after selection pair supplied on forward commit and persisted on
/// [`crate::HistoryEntry`].
///
/// Both sides must be [`SelectionMetadata::Present`] or both
/// [`SelectionMetadata::Absent`]; a one-sided pair rejects at prepublication.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SelectionMetadataPair {
    /// Caret/range before the forward commit, in before-source coordinates.
    pub before: SelectionMetadata,
    /// Caret/range after the forward commit, in after-source coordinates.
    pub after: SelectionMetadata,
}

/// Collapsed caret or non-empty range direction (ADR-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionDirection {
    /// Anchor and active endpoints are identical (caret).
    Collapsed,
    /// Anchor byte offset is strictly before active (forward range).
    Forward,
    /// Anchor byte offset is strictly after active (backward range).
    Backward,
}

/// One endpoint stored as a byte offset plus affinity — not a live [`crate::AnchorRef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionEndpoint {
    /// Byte offset in the coordinate-space source view being validated.
    pub byte_offset: usize,
    /// Affinity when the offset lies on a scalar boundary shared by two scalars.
    pub affinity: Affinity,
}

/// Immutable selection state recorded on a journal entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSnapshot {
    /// Range anchor endpoint (or caret position when collapsed).
    pub anchor: SelectionEndpoint,
    /// Active endpoint (distinct from anchor for non-collapsed ranges).
    pub active: SelectionEndpoint,
    /// Whether the snapshot is collapsed or directed forward/backward.
    pub direction: SelectionDirection,
}

impl SelectionSnapshot {
    /// Builds a collapsed caret snapshot at `byte_offset` with the given affinity.
    ///
    /// Callers must still validate the offset against the target coordinate-space
    /// source via [`validate_snapshot`] or [`validate_commit_selection_pair`].
    #[must_use]
    pub const fn caret_at(byte_offset: usize, affinity: Affinity) -> Self {
        let endpoint = SelectionEndpoint {
            byte_offset,
            affinity,
        };
        Self {
            anchor: endpoint,
            active: endpoint,
            direction: SelectionDirection::Collapsed,
        }
    }
}

/// Validation failure for a snapshot against one coordinate-space source view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionValidationError {
    /// An endpoint byte offset exceeds the source length in this coordinate space.
    OffsetOutOfBounds {
        /// Which endpoint failed (`"anchor"` or `"active"`).
        endpoint: &'static str,
        /// Rejected byte offset.
        offset: usize,
        /// Source length in bytes for this coordinate space.
        len_bytes: usize,
    },
    /// An endpoint lies on a non-scalar UTF-8 boundary.
    NotScalarBoundary {
        /// Which endpoint failed (`"anchor"` or `"active"`).
        endpoint: &'static str,
        /// Rejected byte offset.
        offset: usize,
    },
    /// A collapsed snapshot must have identical anchor and active endpoints.
    CollapsedEndpointsDiffer,
    /// Direction is inconsistent with endpoint byte order or collapsed shape.
    DirectionMismatch,
}

impl fmt::Display for SelectionValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OffsetOutOfBounds {
                endpoint,
                offset,
                len_bytes,
            } => write!(
                f,
                "{endpoint} offset {offset} exceeds source length {len_bytes}"
            ),
            Self::NotScalarBoundary { endpoint, offset } => write!(
                f,
                "{endpoint} offset {offset} is not a UTF-8 scalar boundary"
            ),
            Self::CollapsedEndpointsDiffer => {
                f.write_str("collapsed selection must have identical anchor and active endpoints")
            }
            Self::DirectionMismatch => f.write_str(
                "selection direction is inconsistent with anchor/active byte order or endpoints",
            ),
        }
    }
}

impl std::error::Error for SelectionValidationError {}

/// Validates `snapshot` in one coordinate space using that space's boundary predicate.
///
/// # Errors
/// Returns an error for out-of-bounds or non-scalar endpoints, differing collapsed
/// endpoints, or direction inconsistent with endpoint byte order.
pub fn validate_snapshot(
    snapshot: &SelectionSnapshot,
    len_bytes: usize,
    is_char_boundary: impl Fn(usize) -> bool,
) -> Result<(), SelectionValidationError> {
    validate_endpoint("anchor", snapshot.anchor, len_bytes, &is_char_boundary)?;
    validate_endpoint("active", snapshot.active, len_bytes, &is_char_boundary)?;

    match snapshot.direction {
        SelectionDirection::Collapsed => {
            if snapshot.anchor != snapshot.active {
                return Err(SelectionValidationError::CollapsedEndpointsDiffer);
            }
        }
        SelectionDirection::Forward => {
            if snapshot.anchor.byte_offset >= snapshot.active.byte_offset {
                return Err(SelectionValidationError::DirectionMismatch);
            }
        }
        SelectionDirection::Backward => {
            if snapshot.anchor.byte_offset <= snapshot.active.byte_offset {
                return Err(SelectionValidationError::DirectionMismatch);
            }
        }
    }
    Ok(())
}

fn validate_endpoint(
    name: &'static str,
    endpoint: SelectionEndpoint,
    len_bytes: usize,
    is_char_boundary: &impl Fn(usize) -> bool,
) -> Result<(), SelectionValidationError> {
    if endpoint.byte_offset > len_bytes {
        return Err(SelectionValidationError::OffsetOutOfBounds {
            endpoint: name,
            offset: endpoint.byte_offset,
            len_bytes,
        });
    }
    if endpoint.byte_offset < len_bytes && !is_char_boundary(endpoint.byte_offset) {
        return Err(SelectionValidationError::NotScalarBoundary {
            endpoint: name,
            offset: endpoint.byte_offset,
        });
    }
    Ok(())
}

/// Validates both sides in **separate** before/after coordinate spaces.
///
/// # Errors
/// Returns Incomplete for a one-sided pair, or the corresponding before/after
/// validation error when either snapshot is invalid in its own source space.
pub fn validate_commit_selection_pair(
    pair: &SelectionMetadataPair,
    before_len_bytes: usize,
    after_len_bytes: usize,
    before_is_char_boundary: impl Fn(usize) -> bool,
    after_is_char_boundary: impl Fn(usize) -> bool,
) -> Result<(SelectionMetadata, SelectionMetadata), SelectionPairValidationError> {
    match (&pair.before, &pair.after) {
        (SelectionMetadata::Absent, SelectionMetadata::Absent) => {
            Ok((SelectionMetadata::Absent, SelectionMetadata::Absent))
        }
        (SelectionMetadata::Present(before), SelectionMetadata::Present(after)) => {
            validate_snapshot(before, before_len_bytes, before_is_char_boundary)
                .map_err(|error| SelectionPairValidationError::InvalidBefore { error })?;
            validate_snapshot(after, after_len_bytes, after_is_char_boundary)
                .map_err(|error| SelectionPairValidationError::InvalidAfter { error })?;
            Ok((
                SelectionMetadata::Present(before.clone()),
                SelectionMetadata::Present(after.clone()),
            ))
        }
        _ => Err(SelectionPairValidationError::Incomplete),
    }
}

/// Validation failure for a before/after metadata pair at prepublication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionPairValidationError {
    /// Exactly one side supplied a snapshot.
    Incomplete,
    /// The before-side snapshot failed validation in before-source coordinates.
    InvalidBefore {
        /// Underlying snapshot validation error.
        error: SelectionValidationError,
    },
    /// The after-side snapshot failed validation in after-source coordinates.
    InvalidAfter {
        /// Underlying snapshot validation error.
        error: SelectionValidationError,
    },
}

impl fmt::Display for SelectionPairValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => f.write_str(
                "selection metadata must supply both before and after snapshots or neither",
            ),
            Self::InvalidBefore { error } => write!(f, "invalid selection_before: {error}"),
            Self::InvalidAfter { error } => write!(f, "invalid selection_after: {error}"),
        }
    }
}

impl std::error::Error for SelectionPairValidationError {}
