//! Bounded, immutable projection input and result envelopes (ADR-007).
//!
//! A context window is explicit work, not permission to discover a checkpoint
//! by scanning a hidden prefix. Adapters may refuse an insufficient context.
//! Callers stream multiple small fragments into their already-admitted frame;
//! this module neither owns a cache nor changes frame admission.

use std::ops::Range;

use editxr_document::{BufferRevision, DocumentRope};

/// Maximum copied input, independent of the document's size.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
/// Maximum owned result capacity for one streaming fragment.
pub const MAX_OUTPUT_BYTES: usize = 128 * 1024;
/// Conservative peak allocation bound for one synchronous fragment call.
pub const MAX_WORK_BYTES: usize = 256 * 1024;

/// Immutable source identity supplied with its source lease, as for reflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentIdentity {
    /// Editor document identity; equal revisions in different tabs do not match.
    pub document: u64,
    /// Revision of the immutable source.
    pub revision: BufferRevision,
}

/// Per-call limits; callers may lower either one to zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentLimits {
    /// Copied source capacity, never a whole-line allocation followed by clipping.
    pub input_bytes: usize,
    /// Allocated result capacity, including containers and allocation overhead.
    pub output_bytes: usize,
}

impl Default for FragmentLimits {
    fn default() -> Self {
        Self {
            input_bytes: MAX_INPUT_BYTES,
            output_bytes: MAX_OUTPUT_BYTES,
        }
    }
}

/// Source window plus the output subset within that bounded context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentRequest {
    /// Identity of the immutable source supplied to the adapter.
    pub identity: FragmentIdentity,
    /// Absolute UTF-8 source byte window, including declared context.
    pub source: Range<usize>,
    /// Output rows relative to this context (visual rows for reflow, source
    /// rows for Markdown glyph projection). No prefix layout is inferred.
    pub rows: Range<usize>,
    /// Display columns to return within those rows, on grapheme boundaries.
    pub columns: Range<usize>,
    /// Input and owned-output limits for this call.
    pub limits: FragmentLimits,
}

/// Caller-established context identity and source-line anchor.
///
/// A nonzero anchor must come from a matching layout/parser checkpoint, not
/// from guessing that a physical newline ends a Markdown block. Markdown
/// additionally requires its explicit semantic start context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentContext {
    /// Source lease identity of the checkpoint.
    pub identity: FragmentIdentity,
    /// Exact bounded window whose context the caller is supplying.
    pub source: Range<usize>,
    /// Absolute source line at the beginning of that window.
    pub first_source_line: usize,
}

/// Typed refusal; none authorizes a retry, a prefix scan or partial output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentError {
    /// Reversed/out-of-document ranges or a split UTF-8/grapheme boundary.
    InvalidWindow,
    /// Required parser/layout context or a complete source line is missing.
    ContextRequired,
    /// Document, revision or window identity differs.
    StaleContext,
    /// Input would exceed the requested or hard bound before copying it.
    InputLimit,
    /// Output or conservative work capacity cannot be admitted.
    OutputLimit,
    /// A bounded allocation could not be reserved.
    Allocation,
}

/// Bounded source access, also usable by a deterministic recording test source.
///
/// Implementations must copy only the supplied range. The native rope adapter
/// uses its indexed byte slice, never `line_to_string` or `to_bytes`.
pub trait FragmentSource {
    /// Canonical source byte length, excluding a BOM prefix.
    fn len_bytes(&self) -> usize;
    /// Canonical source line count.
    fn len_lines(&self) -> usize;
    /// Indexed absolute line start, with no prefix traversal.
    fn byte_of_row(&self, row: usize) -> usize;
    /// Copy exactly this byte window, rejecting non-UTF-8 boundaries.
    ///
    /// # Errors
    /// Returns `InvalidWindow` for invalid endpoints, or a typed copy refusal.
    fn copy_window(&self, range: Range<usize>) -> Result<String, FragmentError>;
}

impl FragmentSource for DocumentRope {
    fn len_bytes(&self) -> usize {
        Self::len_bytes(self)
    }
    fn len_lines(&self) -> usize {
        Self::len_lines(self)
    }
    fn byte_of_row(&self, row: usize) -> usize {
        Self::byte_of_row(self, row)
    }
    fn copy_window(&self, range: Range<usize>) -> Result<String, FragmentError> {
        self.slice_to_string(range)
            .map_err(|_| FragmentError::InvalidWindow)
    }
}

/// Deterministic observations, not timing or resident-memory measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FragmentWork {
    /// Actual bytes requested from the bounded reader.
    pub input_bytes: usize,
    /// Reader calls (zero for an empty output request).
    pub reads: usize,
    /// Declared-context rows actually visited by the adapter.
    pub visited_rows: usize,
    /// Owned result capacity including vector/string spare capacity and headers.
    pub retained_bytes: usize,
    /// Conservative pre-allocation bound, including temporary input/work.
    pub peak_capacity_bound: usize,
}

/// Only the requested items survive the call; no hidden document index.
#[derive(Debug)]
pub struct ProjectionFragment<T> {
    /// Requested rows, with absolute source coordinates in each item.
    pub items: Vec<T>,
    /// Work and allocation observations for this call.
    pub work: FragmentWork,
}

/// A validated, bounded input copy shared by both adapters.
pub struct FragmentInput {
    text: String,
    /// Absolute first source line, validated against the indexed rope.
    pub first_source_line: usize,
    /// Whether the window reaches the actual end of this immutable source.
    pub at_document_end: bool,
    /// Deterministic reader observations.
    pub work: FragmentWork,
}

impl FragmentInput {
    /// Validates identity and bounds before any source copy.
    ///
    /// # Errors
    /// Returns a typed context, range or input-capacity outcome.
    pub fn read<S: FragmentSource + ?Sized>(
        source: &S,
        request: &FragmentRequest,
        context: Option<&FragmentContext>,
    ) -> Result<Self, FragmentError> {
        let context = context.ok_or(FragmentError::ContextRequired)?;
        if context.identity != request.identity || context.source != request.source {
            return Err(FragmentError::StaleContext);
        }
        if request.source.start > request.source.end
            || request.source.end > source.len_bytes()
            || request.rows.start > request.rows.end
            || request.columns.start > request.columns.end
            || context.first_source_line >= source.len_lines()
            || source.byte_of_row(context.first_source_line) != request.source.start
        {
            return Err(FragmentError::InvalidWindow);
        }
        let empty = request.rows.is_empty() || request.columns.is_empty();
        // Ropey's bounded string writer may grow rather than allocate exactly
        // len bytes. Admit its conservative doubling/minimum capacity first.
        let input_bound = if empty || request.source.is_empty() {
            0
        } else {
            request.source.len().saturating_mul(2).max(8)
        };
        if request.limits.input_bytes > MAX_INPUT_BYTES || input_bound > request.limits.input_bytes
        {
            return Err(FragmentError::InputLimit);
        }
        if request.limits.output_bytes > MAX_OUTPUT_BYTES {
            return Err(FragmentError::OutputLimit);
        }
        let text = if empty {
            String::new()
        } else {
            source.copy_window(request.source.clone())?
        };
        // Custom sources must honor the same bounded-copy contract, including
        // spare capacity. This check is not permission to overallocate first.
        if text.len() != if empty { 0 } else { request.source.len() }
            || text.capacity() > request.limits.input_bytes
        {
            return Err(FragmentError::InputLimit);
        }
        let at_document_end = request.source.end == source.len_bytes();
        if !empty && !at_document_end && !text.ends_with('\n') {
            return Err(FragmentError::ContextRequired);
        }
        let work = FragmentWork {
            input_bytes: text.len(),
            reads: usize::from(!empty),
            ..FragmentWork::default()
        };
        Ok(Self {
            text,
            first_source_line: context.first_source_line,
            at_document_end,
            work,
        })
    }

    /// Borrow only the admitted input window.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Complete source lines, including an actual trailing empty document line,
    /// never a fabricated empty line before an unrequested suffix.
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.text.split_inclusive('\n').chain(
            (self.at_document_end && (self.text.is_empty() || self.text.ends_with('\n')))
                .then_some(""),
        )
    }
}

/// Conservative allocation charge, including header and alignment padding.
#[must_use]
pub fn allocation_bytes(capacity: usize, element_size: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        capacity.saturating_mul(element_size).saturating_add(64)
    }
}

/// Reject output/work bounds before adapters allocate their output vectors.
///
/// # Errors
/// Returns `OutputLimit` for an overflowing or unaffordable conservative bound.
pub fn admit_capacity(
    request: &FragmentRequest,
    input_bytes: usize,
    output_bound: usize,
    temporary_bound: usize,
) -> Result<usize, FragmentError> {
    let input_capacity = if input_bytes == 0 {
        0
    } else {
        input_bytes.saturating_mul(2).max(8)
    };
    let peak = allocation_bytes(input_capacity, 1)
        .saturating_add(output_bound)
        .saturating_add(temporary_bound);
    if output_bound > request.limits.output_bytes || peak > MAX_WORK_BYTES {
        Err(FragmentError::OutputLimit)
    } else {
        Ok(peak)
    }
}

/// Shared, supported Markdown state established by an upstream parser.
/// A physical newline alone is never evidence of `BlockBoundary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownCheckpointStart {
    /// Actual start of the document (including possible front matter).
    DocumentStart,
    /// Proven top-level block boundary.
    BlockBoundary,
    /// Proven state inside an established fenced-code block.
    FencedCode {
        /// Backtick or tilde from its opening fence.
        marker: char,
        /// Opening fence run length.
        length: usize,
    },
    /// An upstream state (for example mid-table) this seam cannot resume.
    Unsupported,
}

/// Trusted parser evidence for one complete, bounded semantic context.
///
/// The producer guarantees that this entire window establishes the requested
/// rows (including table widths/front-matter closure). This provider cannot
/// verify that assertion without parsing; it never manufactures such evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownCheckpoint {
    /// Revision-bound byte/line anchor and complete context window.
    pub source: FragmentContext,
    /// Exclusive source-line end; `len_lines()` denotes document end.
    pub end_source_line: usize,
    /// Supported semantic state at the window's start.
    pub start: MarkdownCheckpointStart,
}

/// An authoritative upstream reference index, including off-window definitions.
/// No local text inspection can prove `complete` for the document.
#[derive(Debug, Clone, Copy)]
pub struct MarkdownReferenceUpdate<'a> {
    /// Document and revision to which the index belongs.
    pub identity: FragmentIdentity,
    /// Same normalized label hashes used by the Markdown adapter (at most 48).
    pub hashes: &'a [u64],
    /// True only when the upstream index proves document-wide completeness.
    pub complete: bool,
}

/// Explicit provider storage limits in addition to per-fragment limits.
#[derive(Debug, Clone, Copy)]
pub struct MarkdownProviderLimits {
    /// Maximum bytes in one evidence update, including checkpoint records.
    pub input_bytes: usize,
    /// Maximum owned context result, including containers and reference hashes.
    pub output_bytes: usize,
    /// Maximum retained provider capacity, including its fixed metadata.
    pub retained_bytes: usize,
}

/// Absolute output rows and the only context window the provider may select in.
#[derive(Debug, Clone)]
pub struct MarkdownContextRequest {
    /// Immutable source lease identity.
    pub identity: FragmentIdentity,
    /// Declared allowed byte window; no reads outside it are permitted.
    pub allowed_source: Range<usize>,
    /// Absolute canonical source rows, not fragment-relative rows.
    pub source_rows: Range<usize>,
    /// Requested display columns.
    pub columns: Range<usize>,
    /// Caller knows this work requires the authoritative reference catalogue.
    /// The core adapter also refuses `[` with incomplete external context.
    pub requires_references: bool,
    /// Existing shared input/output fragment limits.
    pub limits: FragmentLimits,
}

/// Deterministic provider work, separate from downstream fragment work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownCheckpointWork {
    /// Checkpoint records inspected (bounded by the admitted evidence update).
    pub checkpoints_visited: usize,
    /// Source byte reads; resolving/updating evidence performs none.
    pub source_reads: usize,
    /// Charged allocated provider capacity including metadata.
    pub retained_bytes: usize,
    /// Charged owned result capacity including reference storage.
    pub output_bytes: usize,
}

/// Owned conversion input for core, with no projection-to-core dependency.
#[derive(Debug)]
pub struct ProvidedMarkdownContext {
    /// Request translated to rows relative to the selected checkpoint.
    pub request: FragmentRequest,
    /// Complete matching source window and absolute line anchor.
    pub source: FragmentContext,
    /// Trusted supported start state.
    pub start: MarkdownCheckpointStart,
    /// Owned bounded reference catalogue.
    pub reference_hashes: Vec<u64>,
    /// Authoritative revision-bound completeness, never inferred locally.
    pub references_complete: bool,
    /// Deterministic work/capacity observations.
    pub work: MarkdownCheckpointWork,
}

/// Bounded evidence store. It is a consumer of a trusted upstream parser/index,
/// not an implementation or claim of an existing shipping checkpoint producer.
///
/// Producers call `replace_evidence` after parsing a revision; consumers call
/// `resolve` with that immutable source lease. Edits/tab switches use `reset`
/// and repopulate. Missing evidence is a typed refusal, not a scan or fallback.
#[derive(Debug)]
pub struct MarkdownCheckpointProvider {
    identity: FragmentIdentity,
    limits: MarkdownProviderLimits,
    checkpoints: Vec<MarkdownCheckpoint>,
    references: Vec<u64>,
    references_complete: bool,
}

impl MarkdownCheckpointProvider {
    /// Creates an empty bounded provider. No source is inspected.
    ///
    /// # Errors
    /// Returns `OutputLimit` for zero/oversized storage or output capacity.
    pub fn new(
        identity: FragmentIdentity,
        limits: MarkdownProviderLimits,
    ) -> Result<Self, FragmentError> {
        if limits.retained_bytes < std::mem::size_of::<Self>()
            || limits.retained_bytes > MAX_OUTPUT_BYTES
            || limits.input_bytes > MAX_INPUT_BYTES
            || limits.output_bytes > MAX_OUTPUT_BYTES
        {
            return Err(FragmentError::OutputLimit);
        }
        Ok(Self {
            identity,
            limits,
            checkpoints: Vec::new(),
            references: Vec::new(),
            references_complete: false,
        })
    }

    /// Invalidates every retained record when a source identity changes.
    pub fn reset(&mut self, identity: FragmentIdentity) {
        self.identity = identity;
        self.checkpoints = Vec::new();
        self.references = Vec::new();
        self.references_complete = false;
    }

    /// Atomic replacement by trusted revision-bound upstream evidence.
    ///
    /// `complete` is an upstream assertion, never inferred by this store.
    /// Unsupported partial states must be replaced with an earlier proven
    /// boundary and complete bounded window by that producer.
    ///
    /// # Errors
    /// Returns identity, context, or capacity refusal; keeps old evidence intact.
    pub fn replace_evidence(
        &mut self,
        checkpoints: &[MarkdownCheckpoint],
        references: Option<MarkdownReferenceUpdate<'_>>,
    ) -> Result<MarkdownCheckpointWork, FragmentError> {
        if references.is_some_and(|index| index.identity != self.identity) {
            return Err(FragmentError::StaleContext);
        }
        let hashes = references.map_or(&[][..], |index| index.hashes);
        let input = checkpoints
            .len()
            .saturating_mul(std::mem::size_of::<MarkdownCheckpoint>())
            .saturating_add(hashes.len().saturating_mul(8));
        if input > self.limits.input_bytes || hashes.len() > 48 {
            return Err(FragmentError::InputLimit);
        }
        for checkpoint in checkpoints {
            validate_checkpoint(checkpoint, self.identity)?;
        }
        let charge = Self::storage_charge(checkpoints.len(), hashes.len());
        // Atomic replacement briefly owns old and new buffers; charge both.
        let old_buffers =
            Self::storage_charge(self.checkpoints.capacity(), self.references.capacity())
                .saturating_sub(std::mem::size_of::<Self>());
        if charge.saturating_add(old_buffers) > self.limits.retained_bytes {
            return Err(FragmentError::OutputLimit);
        }
        let new_checkpoints = bounded_copy(checkpoints)?;
        let new_references = bounded_copy(hashes)?;
        if Self::storage_charge(new_checkpoints.capacity(), new_references.capacity())
            .saturating_add(old_buffers)
            > self.limits.retained_bytes
        {
            return Err(FragmentError::OutputLimit);
        }
        self.checkpoints = new_checkpoints;
        self.references = new_references;
        self.references_complete = references.is_some_and(|index| index.complete);
        Ok(MarkdownCheckpointWork {
            checkpoints_visited: checkpoints.len(),
            source_reads: 0,
            retained_bytes: Self::storage_charge(
                self.checkpoints.capacity(),
                self.references.capacity(),
            ),
            output_bytes: 0,
        })
    }

    fn storage_charge(checkpoints: usize, references: usize) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(allocation_bytes(
                checkpoints,
                std::mem::size_of::<MarkdownCheckpoint>(),
            ))
            .saturating_add(allocation_bytes(references, 8))
    }

    /// Selects the nearest sufficient established boundary, with zero text reads.
    /// The returned request uses the complete trusted context, never just a
    /// physical-line guess. Indexed line anchors are checked against the lease.
    ///
    /// # Errors
    /// Returns typed stale, missing/incomplete context, range or capacity refusal.
    pub fn resolve<S: FragmentSource + ?Sized>(
        &self,
        source: &S,
        request: &MarkdownContextRequest,
    ) -> Result<ProvidedMarkdownContext, FragmentError> {
        if request.identity != self.identity {
            return Err(FragmentError::StaleContext);
        }
        if request.allowed_source.start > request.allowed_source.end
            || request.allowed_source.end > source.len_bytes()
            || request.source_rows.start >= request.source_rows.end
            || request.source_rows.end > source.len_lines()
            || request.columns.start > request.columns.end
        {
            return Err(FragmentError::InvalidWindow);
        }
        if request.requires_references && !self.references_complete {
            return Err(FragmentError::ContextRequired);
        }
        let checkpoint = self
            .checkpoints
            .iter()
            .filter(|checkpoint| {
                checkpoint.source.first_source_line <= request.source_rows.start
                    && checkpoint.end_source_line >= request.source_rows.end
                    && checkpoint.source.source.start >= request.allowed_source.start
                    && checkpoint.source.source.end <= request.allowed_source.end
            })
            .max_by_key(|checkpoint| checkpoint.source.first_source_line)
            .ok_or(FragmentError::ContextRequired)?;
        validate_checkpoint_source(source, checkpoint)?;
        let window = &checkpoint.source.source;
        let input = window
            .len()
            .saturating_mul(2)
            .max(8)
            .saturating_add(allocation_bytes(self.references.capacity(), 8));
        if request.limits.input_bytes > MAX_INPUT_BYTES || input > request.limits.input_bytes {
            return Err(FragmentError::InputLimit);
        }
        let output = std::mem::size_of::<ProvidedMarkdownContext>()
            .saturating_add(allocation_bytes(self.references.len(), 8));
        if request.limits.output_bytes > MAX_OUTPUT_BYTES
            || output > request.limits.output_bytes
            || output > self.limits.output_bytes
        {
            return Err(FragmentError::OutputLimit);
        }
        let references = bounded_copy(&self.references)?;
        let output = std::mem::size_of::<ProvidedMarkdownContext>()
            .saturating_add(allocation_bytes(references.capacity(), 8));
        if output > self.limits.output_bytes || output > request.limits.output_bytes {
            return Err(FragmentError::OutputLimit);
        }
        Ok(ProvidedMarkdownContext {
            request: FragmentRequest {
                identity: self.identity,
                source: window.clone(),
                rows: request.source_rows.start - checkpoint.source.first_source_line
                    ..request.source_rows.end - checkpoint.source.first_source_line,
                columns: request.columns.clone(),
                limits: request.limits,
            },
            source: checkpoint.source.clone(),
            start: checkpoint.start,
            reference_hashes: references,
            references_complete: self.references_complete,
            work: MarkdownCheckpointWork {
                checkpoints_visited: self.checkpoints.len(),
                source_reads: 0,
                retained_bytes: Self::storage_charge(
                    self.checkpoints.capacity(),
                    self.references.capacity(),
                ),
                output_bytes: output,
            },
        })
    }
}

fn bounded_copy<T: Clone>(items: &[T]) -> Result<Vec<T>, FragmentError> {
    let mut owned = Vec::new();
    owned
        .try_reserve_exact(items.len())
        .map_err(|_| FragmentError::Allocation)?;
    owned.extend_from_slice(items);
    Ok(owned)
}

fn validate_checkpoint(
    checkpoint: &MarkdownCheckpoint,
    identity: FragmentIdentity,
) -> Result<(), FragmentError> {
    if checkpoint.source.identity != identity {
        return Err(FragmentError::StaleContext);
    }
    if checkpoint.source.source.start > checkpoint.source.source.end
        || checkpoint.source.first_source_line >= checkpoint.end_source_line
    {
        return Err(FragmentError::InvalidWindow);
    }
    match checkpoint.start {
        MarkdownCheckpointStart::DocumentStart
            if checkpoint.source.source.start == 0 && checkpoint.source.first_source_line == 0 =>
        {
            Ok(())
        }
        MarkdownCheckpointStart::BlockBoundary if checkpoint.source.source.start > 0 => Ok(()),
        MarkdownCheckpointStart::FencedCode { marker, length }
            if checkpoint.source.source.start > 0
                && matches!(marker, '`' | '~')
                && (3..=MAX_INPUT_BYTES).contains(&length) =>
        {
            Ok(())
        }
        _ => Err(FragmentError::ContextRequired),
    }
}

fn validate_checkpoint_source<S: FragmentSource + ?Sized>(
    source: &S,
    checkpoint: &MarkdownCheckpoint,
) -> Result<(), FragmentError> {
    if checkpoint.end_source_line > source.len_lines()
        || checkpoint.source.first_source_line >= source.len_lines()
        || checkpoint.source.source.start != source.byte_of_row(checkpoint.source.first_source_line)
        || checkpoint.source.source.end
            != if checkpoint.end_source_line == source.len_lines() {
                source.len_bytes()
            } else {
                source.byte_of_row(checkpoint.end_source_line)
            }
    {
        return Err(FragmentError::InvalidWindow);
    }
    Ok(())
}
