//! `editxr-document`
//!
//! Canonical document types: buffer revisions, mutation origins, stable
//! anchors, and the semantic transaction shape (spec §7, §8).
//!
//! Wave 0 delivers the *interfaces* only. The rope implementation
//! (ADR-001, Ropey) and the commit engine land in **Wave 1**.
//!
//! Invariants owned here:
//! - INV-001 the source rope is canonical;
//! - INV-004 single writer (only the core reducer commits transactions);
//! - INV-005 revisions are monotonic and never decrement.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::Arc;

mod read;
pub use read::{DocumentByteChunks, SourceOffsetError, SourceRangeError};

#[cfg(test)]
mod borrowed_read_tests;

mod commit_log;
mod history_selection;
mod publication_prepare;
mod selection_snapshot;

pub use commit_log::{CommitRecord, CommitRecords, MAX_COMMIT_LOG_BYTES, MAX_COMMIT_LOG_RECORDS};
pub use history_selection::{HistoryEntrySelection, SelectionRestore};
pub use publication_prepare::{
    PrepareHistoryOutcome, PreparedPublication, PublicationKind, PublicationOutcome,
    StagedSourceView,
};
pub use selection_snapshot::{
    validate_commit_selection_pair, validate_snapshot, SelectionCoordinateSpace,
    SelectionDirection, SelectionEndpoint, SelectionMetadata, SelectionMetadataPair,
    SelectionPairValidationError, SelectionSnapshot, SelectionValidationError,
};

/// Monotonic buffer revision. Incremented exactly once per committed
/// transaction (INV-005, spec §8.3 step 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BufferRevision(u64);

impl BufferRevision {
    /// Revision of an empty, never-edited buffer.
    pub const INITIAL: BufferRevision = BufferRevision(0);

    /// Raw numeric value, as carried on the wire (`buffer_revision`, u64).
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Constructs a revision from a raw numeric value (e.g. from an RPC wire payload).
    #[must_use]
    pub const fn from_u64(val: u64) -> BufferRevision {
        BufferRevision(val)
    }

    /// The next revision. Revisions never decrement; this is the only
    /// way to move forward.
    ///
    /// # Panics
    /// Panics on `u64` overflow, which cannot occur in practice.
    #[must_use]
    pub fn next(self) -> BufferRevision {
        BufferRevision(self.0.checked_add(1).expect("buffer revision overflow"))
    }
}

impl From<u64> for BufferRevision {
    fn from(val: u64) -> Self {
        Self(val)
    }
}

impl fmt::Display for BufferRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Opaque identifier of an IPC/MCP client (spec §19.7).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientId(pub String);

/// Opaque transaction identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TransactionId(pub String);

/// Stable block identifier maintained by the semantic layer across
/// reparses (spec §7.2, §10.1). Never a parser node id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StableBlockId(pub String);

/// Opaque anchor identifier (session scoped, spec annex R-001).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnchorId(pub String);

/// Which side of an edit an anchor sticks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Affinity {
    /// Anchor stays before text inserted at its position.
    Before,
    /// Anchor moves after text inserted at its position.
    After,
}

/// Logical (non-terminal) position of an anchor (spec §7.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LogicalPosition {
    /// Absolute byte offset into the canonical rope.
    ByteOffset(usize),
    /// Offset in extended grapheme clusters relative to a stable block.
    BlockRelative {
        /// Owning block.
        block: StableBlockId,
        /// Grapheme offset from the block start.
        grapheme_offset: u32,
    },
}

/// A stable anchor into the canonical document.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Anchor {
    /// Identity.
    pub id: AnchorId,
    /// Insert-side behavior.
    pub affinity: Affinity,
    /// Resolved position.
    pub position: LogicalPosition,
}

/// Reference to an anchor from an edit operation (wire `AnchorRef`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnchorRef {
    /// Anchor identity.
    pub anchor_id: AnchorId,
    /// Insert-side behavior.
    pub affinity: Affinity,
}

/// Half-open anchor range.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnchorRange {
    /// Range start.
    pub start: AnchorRef,
    /// Range end.
    pub end: AnchorRef,
}

/// Who or what originated a mutation (spec §8.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MutationOrigin {
    /// Keystrokes / mouse edits.
    HumanInput,
    /// Explicit human command (palette, menu).
    HumanCommand,
    /// External agent via IPC/MCP.
    Agent {
        /// Originating client.
        client_id: ClientId,
    },
    /// Undo commit. **Produced by [`DocumentState::undo`].** Passing it to
    /// [`DocumentState::commit`] by hand suppresses line-ending normalisation
    /// and the step-11 journal append; see that function's `origin` section.
    Undo,
    /// Redo commit. **Produced by [`DocumentState::redo`].** Same contract as
    /// [`MutationOrigin::Undo`].
    Redo,
    /// Clean reload from disk.
    DiskReload,
    /// Crash-recovery replay.
    Recovery,
}

/// Block kinds addressable by `SetBlockKind`. Wave 2 refines this list
/// against the Markdown profile (annex R-008).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BlockKind {
    /// Paragraph.
    Paragraph,
    /// ATX heading of the given level (1..=6).
    Heading(u8),
    /// Fenced code block.
    CodeFence,
    /// Block quote.
    BlockQuote,
    /// List item.
    ListItem,
    /// Table.
    Table,
}

/// Where a new block goes relative to an existing one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BlockRelation {
    /// Insert before `block`.
    Before(StableBlockId),
    /// Insert after `block`.
    After(StableBlockId),
}

/// Source of a block to insert. Structural ops compile to source edits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewBlock {
    /// Markdown source for the block, including trailing newline.
    pub markdown: String,
}

/// Minimum v1 edit operations (spec §8.2; wire form in annex R-002).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum EditOp {
    InsertText {
        at: AnchorRef,
        text: String,
    },
    DeleteRange {
        range: AnchorRange,
    },
    ReplaceRange {
        range: AnchorRange,
        text: String,
    },
    SetBlockKind {
        block: StableBlockId,
        kind: BlockKind,
    },
    InsertBlock {
        relation: BlockRelation,
        block: NewBlock,
    },
    DeleteBlock {
        block: StableBlockId,
    },
    TableInsertRow {
        table: StableBlockId,
        after_row: usize,
    },
    TableDeleteRow {
        table: StableBlockId,
        row: usize,
    },
    TableInsertColumn {
        table: StableBlockId,
        after_column: usize,
    },
    TableDeleteColumn {
        table: StableBlockId,
        column: usize,
    },
    TableSetCell {
        table: StableBlockId,
        row: usize,
        column: usize,
        content: String,
    },
}

/// Free-form transaction metadata (agent labels, intent, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransactionMetadata {
    /// Optional human-readable label shown in history/audit.
    pub label: Option<String>,
    /// Optional selection snapshots for this forward commit (ADR-006).
    pub selection: SelectionMetadataPair,
}

/// A semantic transaction (spec §8). Every source mutation is one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// Identity.
    pub id: TransactionId,
    /// Originator.
    pub origin: MutationOrigin,
    /// Revision the ops were computed against. Commit fails with a
    /// revision conflict if the buffer has moved on (INV-006).
    pub base_revision: BufferRevision,
    /// Operations; validated all-or-nothing before any is applied.
    pub ops: Vec<EditOp>,
    /// Metadata.
    pub metadata: TransactionMetadata,
}

/// Maximum operations per transaction on the wire (annex checkpoint 3).
pub const MAX_OPS_PER_TRANSACTION: usize = 256;

/// Total inserted bytes accepted in one agent-originated transaction.
/// Derived from the annex request-payload bound (l. 7978, l. 8289: 1 MiB, reject)
/// under ADR-035. Not the same resource as the RPC wire bound, which
/// `editxr-ipc` enforces separately in Wave 7.
pub const MAX_AGENT_TRANSACTION_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Wave 1 / TASK-001a — the canonical rope and its source-fidelity policies.
//
// Spec refs: INV-001 (l. 267) the rope is the sole canonical representation;
// INV-004 (l. 285) single writer; INV-007 (l. 299) byte-identical round trip;
// INV-011 (l. 317) every external input is bounded; §7.1 l. 484-491;
// §16.1 l. 937-940 open; §16.2 l. 954 save; annex "Source fidelity" l. 7611-7616.
// Decision record: ADR-001 (Accepted), docs/dependencies/DEP-001-ropey.md.
//
// Known v1 limitations of F-043, recorded here rather than in the feature
// manifest: `spec/traceability/features.yaml` has no `notes` field, and adding
// one would be erased by `scripts/extract_traceability.py` and then fail
// `check_traceability.py`'s staleness rule. Founder ruling R11 (OQ-2, OQ-3).
//
// - OQ-2, CR-only documents. `LineEnding` has no `Cr` variant. A lone `\r` is
//   byte-preserved on round trip and never becomes the dominant style, so a
//   classic-Mac file opens and saves correctly; but any newline TASK-003 later
//   inserts into it will be LF, silently mixing styles. Accepted for v1.
//   `LineEnding` is `#[non_exhaustive]` so adding `Cr` later is not a breaking
//   change — free today, breaking if deferred.
//
// - Sentinel M3/S2/S8-S10 (PR #12), the BOM-less sniffers' reach. Both
//   sniffers are deliberately conservative. Two conditions must hold, and
//   they are independent -- each has its own failure mode and neither
//   supersedes the other:
//     1. at least 90% of units carry NUL in the expected position(s); and
//     2. *no* unit carries NUL in the position that should hold text.
//   Condition 1 is a true percentage threshold and erodes gradually.
//   Condition 2 is absolute: one unit is enough. Both are load-bearing.
//
//   Condition 2, the cliff. Any scalar whose low byte is 0x00 -- U+0100,
//   U+3000, U+4E00, and every other U+xx00 -- puts a NUL in the text
//   position. All 247 BMP non-surrogate U+xx00 scalars defeat the sniffer,
//   247 of 247. Defeating the sniffer is not the same as accepting the
//   document: 127 of them (U+0100..=U+7F00, the three named above included)
//   leave it accepted as editable UTF-8, and the other 120
//   (U+8000..=U+FF00) are still rejected -- as InvalidUtf8 rather than
//   UnsupportedEncoding, because the high byte is then a lone UTF-8
//   continuation byte. Measured end to end: 71 characters of English
//   Markdown in UTF-16LE is correctly rejected; the same document plus one
//   U+3000 (1.4% of it) is ACCEPTED. The scalar must fall inside
//   `SNIFF_WINDOW_BYTES` -- on a ~4260-character document, one U+3000 at the
//   start defeats the sniff and the same scalar at the end, past the window,
//   does not. The same absolute conjunct, and so the same cliff, applies to
//   `sniff_bomless_utf32`.
//
//   Condition 1, the threshold. An earlier version of this note gave only
//   this half -- "more than ~10% non-ASCII (CJK, for instance)" -- and for
//   the class it named that figure is right: stepping U+4E2D into the
//   fixture above, rejection survives 9.0% and flips at 10.1%. It was
//   incomplete, not wrong; what it omitted was condition 2, which is the
//   sharper limit. Its loose part was "non-ASCII": the class that erodes
//   condition 1 is units with *both* bytes non-NUL, which its own
//   parenthesis stated correctly. A document of 100% U+00E9 is non-ASCII
//   throughout and is still correctly REJECTED, because the high byte of
//   each unit is NUL and it therefore counts toward the 90%.
//
//   Annex l. 7613 says "detected where practical", and this is where
//   practical ends. Condition 2 is also what keeps false positives at zero,
//   so relaxing it to a small tolerance would widen the catch but must be
//   paid for with a false-positive budget -- a follow-up with its own
//   evidence, not a late edit under review.
//   `sniff_cliff_is_one_character_not_a_percentage` pins this, so anyone who
//   changes the rule must update this record deliberately.
//
// - OQ-3, valid UTF-8 containing NUL bytes. A document with a handful of stray
//   NULs that does not trip the UTF-16 parity heuristic is accepted as editable.
//   Annex l. 7613 names only UTF-16/UTF-32 and invalid UTF-8 as rejection
//   classes; inventing a third ("valid UTF-8 but contains NUL") would be a new
//   normative rule, and spec §41 l. 3813 forbids adopting one as a silent
//   default. Left accepted in v1, and flagged rather than defaulted.
// ---------------------------------------------------------------------------

/// The UTF-8 byte-order mark (annex l. 7612, l. 7616).
///
/// It is *never* stored in the rope; [`EncodingPolicy`] records its presence
/// and [`DocumentRope::write_to`] re-emits it. See [`DocumentRope`].
pub const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Character set of an editable document.
///
/// Annex l. 7612 admits exactly one for v1: UTF-8, with or without a BOM.
/// The enum is `#[non_exhaustive]` so that the Wave 6 transcode story
/// (F-014) is an additive change rather than a breaking one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Charset {
    /// UTF-8. The only editable charset in v1.
    Utf8,
}

/// Whether a document's source carried a byte-order mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bom {
    /// No BOM in the source bytes.
    Absent,
    /// The source began with [`UTF8_BOM`], and saving re-emits it (annex l. 7616).
    Present,
}

/// How a document's bytes are decoded and re-encoded (spec §7.1 l. 490).
///
/// This is the whole of what `editxr-document` remembers about the source
/// encoding. The BOM lives here rather than in the rope so that a rope byte
/// offset equals the parser byte offset unconditionally (ADR-001 point 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EncodingPolicy {
    charset: Charset,
    bom: Bom,
}

impl EncodingPolicy {
    /// Builds a policy from its parts.
    #[must_use]
    pub const fn new(charset: Charset, bom: Bom) -> Self {
        Self { charset, bom }
    }

    /// UTF-8 with no byte-order mark.
    #[must_use]
    pub const fn utf8_without_bom() -> Self {
        Self::new(Charset::Utf8, Bom::Absent)
    }

    /// UTF-8 preceded by a byte-order mark.
    #[must_use]
    pub const fn utf8_with_bom() -> Self {
        Self::new(Charset::Utf8, Bom::Present)
    }

    /// The character set.
    pub const fn charset(self) -> Charset {
        self.charset
    }

    /// Whether the source carried a BOM.
    pub const fn bom(self) -> Bom {
        self.bom
    }

    /// `true` when the source carried a BOM (annex l. 7616).
    pub const fn has_bom(self) -> bool {
        matches!(self.bom, Bom::Present)
    }

    /// The bytes `write_to` emits before the rope's own bytes: [`UTF8_BOM`]
    /// when a BOM was present, empty otherwise.
    pub const fn bom_bytes(self) -> &'static [u8] {
        match self.bom {
            Bom::Present => &UTF8_BOM,
            Bom::Absent => &[],
        }
    }
}

/// A line-ending style this editor can *insert* (annex l. 7615).
///
/// A lone CR is byte-preserved on round trip but is never a style this
/// editor writes; that is a recorded v1 limitation (F-043 notes, OQ-2).
/// `#[non_exhaustive]` so adding `Cr` later is not a breaking change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LineEnding {
    /// `\n`.
    Lf,
    /// `\r\n`.
    CrLf,
}

impl LineEnding {
    /// The literal bytes of this style.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

/// Rewrite the line terminators of text about to be inserted so they match the
/// document's dominant style (annex l. 7612: "Inserted newlines use dominant
/// style; ties use first encountered style"). The tie is already resolved by
/// [`LineEndingPolicy::detect`]; this only applies the answer.
///
/// Only real terminators are rewritten: a CRLF pair and a bare LF. A lone CR
/// that is not followed by LF is copied through untouched, which matches how
/// `detect` already treats it — it counts as neither style and stays
/// byte-preserved. That is a statement of what this function does, not a rule
/// the annex states; the annex is silent on a lone CR in inserted text, and the
/// question is recorded as OQ-u12-2 (the write-path half of F-043's OQ-2).
///
/// Only inserted text passes through here. `SourceEdit::removed` is never
/// normalised: it records the bytes the rope actually held, and TASK-004 builds
/// inverse transactions on it.
fn normalise_inserted_line_endings(text: &str, style: LineEnding) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                out.push_str(style.as_str());
            }
            '\n' => out.push_str(style.as_str()),
            other => out.push(other),
        }
    }
    out
}

impl fmt::Display for LineEnding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
        })
    }
}

/// The line-ending style of a document, as observed at open (annex l. 7615).
///
/// This type only *records* the policy. Applying it when a newline is
/// inserted is TASK-003's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineEndingPolicy {
    dominant: LineEnding,
    lf: usize,
    crlf: usize,
    first: Option<LineEnding>,
}

impl LineEndingPolicy {
    /// The style newly inserted newlines should use (annex l. 7615).
    pub const fn dominant(self) -> LineEnding {
        self.dominant
    }

    /// How many bare `\n` terminators were observed.
    pub const fn lf_count(self) -> usize {
        self.lf
    }

    /// How many `\r\n` terminators were observed.
    pub const fn crlf_count(self) -> usize {
        self.crlf
    }

    /// The first style observed, or `None` in a document with no line
    /// terminator. This is the annex's tie-break key.
    pub const fn first_encountered(self) -> Option<LineEnding> {
        self.first
    }

    /// `true` when both styles occur in the same document.
    pub const fn is_mixed(self) -> bool {
        self.lf > 0 && self.crlf > 0
    }
}

/// A source encoding this editor detects but refuses to open (annex l. 7613).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RejectedEncoding {
    /// UTF-16, little endian.
    Utf16Le,
    /// UTF-16, big endian.
    Utf16Be,
    /// UTF-32, little endian.
    Utf32Le,
    /// UTF-32, big endian.
    Utf32Be,
}

/// Why a byte sequence is not an editable v1 document (F-043-UNW-01).
///
/// A rejection happens *before* any `DocumentRope` exists, so a failed open
/// cannot partially mutate anything (F-043 "Failure atomicity").
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceRejection {
    /// UTF-16 or UTF-32, by BOM or by bounded heuristic (annex l. 7613).
    UnsupportedEncoding {
        /// Which encoding was detected.
        encoding: RejectedEncoding,
        /// `true` when a byte-order mark identified it, `false` when the
        /// bounded BOM-less sniffer did.
        bom: bool,
    },
    /// Not valid UTF-8.
    InvalidUtf8 {
        /// Offset of the first invalid byte, counted from the start of the
        /// input including any BOM.
        valid_up_to: usize,
    },
}

impl fmt::Display for SourceRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedEncoding { encoding, bom } => write!(
                f,
                "unsupported source encoding {encoding:?} (bom={bom}); editable v1 opens require UTF-8"
            ),
            Self::InvalidUtf8 { valid_up_to } => write!(
                f,
                "source is not valid UTF-8; first invalid byte at offset {valid_up_to}"
            ),
        }
    }
}

impl std::error::Error for SourceRejection {}

/// Why [`DocumentState::mark_saved`] refused a revision.
///
/// Refusing rather than clamping is deliberate. A wrong `saved_revision` is
/// **silent**: set it too high and the buffer reports itself clean while
/// unsaved edits sit in it, so a quit prompt never fires; set it too low and it
/// reports dirty forever, so every close asks a question with no answer.
/// Neither is a crash, and `is_clean()` is what both rest on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MarkSavedError {
    /// The save reported a revision the buffer has not reached.
    ///
    /// The buffer cannot have persisted a revision that does not exist yet, so
    /// this is a caller bug - most likely `revision` read from the wrong
    /// document, or a snapshot crossed with another buffer's.
    AheadOfBuffer {
        /// What the save reported.
        reported: BufferRevision,
        /// The buffer's current revision.
        current: BufferRevision,
    },
    /// The save reported a revision older than one already persisted.
    ///
    /// `saved_revision` never decreases. An out-of-order completion - two
    /// writes in flight, the older finishing last - lands here rather than
    /// silently rewinding what the newer one recorded.
    BehindSaved {
        /// What the save reported.
        reported: BufferRevision,
        /// What is already recorded as saved.
        saved: BufferRevision,
    },
}

impl fmt::Display for MarkSavedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AheadOfBuffer { reported, current } => write!(
                f,
                "save reported {reported}, but the buffer is only at {current}"
            ),
            Self::BehindSaved { reported, saved } => write!(
                f,
                "save reported {reported}, older than the already-saved {saved}"
            ),
        }
    }
}

impl std::error::Error for MarkSavedError {}

/// Why [`DocumentState::restore_recovery`] refused a recovered revision pair.
///
/// Both refusals keep the invariants [`DocumentState::mark_saved`] already
/// enforces: `saved_revision` never exceeds `revision`, and `revision` never
/// moves backwards. A refusal leaves the document exactly as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreRecoveryError {
    /// The baseline saved revision is above the recovered revision, so after
    /// enough edits the buffer would report clean though nothing was written.
    SavedAheadOfRecovered {
        /// The baseline disk revision the caller passed.
        saved: BufferRevision,
        /// The recovered buffer revision the caller passed.
        recovered: BufferRevision,
    },
    /// The recovered revision is below the document's current revision, which
    /// would rewind the revision counter.
    RewindsRevision {
        /// The recovered buffer revision the caller passed.
        recovered: BufferRevision,
        /// The document's current revision.
        current: BufferRevision,
    },
}

impl fmt::Display for RestoreRecoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SavedAheadOfRecovered { saved, recovered } => write!(
                f,
                "recovery baseline {saved} is ahead of the recovered revision {recovered}"
            ),
            Self::RewindsRevision { recovered, current } => write!(
                f,
                "recovered revision {recovered} is behind the current revision {current}"
            ),
        }
    }
}

impl std::error::Error for RestoreRecoveryError {}

/// A byte offset that is out of bounds or not on a `char` boundary.
///
/// Returned rather than panicked on: F-043-UNW-01 requires the failure to be
/// *reported* without partial mutation, and a panic inside the single-writer
/// reducer is a crash, not a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRangeError {
    /// The offending offset.
    pub offset: usize,
    /// The document's length in bytes at the time of the call.
    pub len_bytes: usize,
}

impl fmt::Display for ByteRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "byte offset {} is out of bounds or not a char boundary (len_bytes={})",
            self.offset, self.len_bytes
        )
    }
}

impl std::error::Error for ByteRangeError {}

/// The canonical source rope (INV-001, spec l. 267; ADR-001).
///
/// This is the sole canonical representation of a document's text. Every
/// other view — parse tree, projection, table model — is derived and must be
/// reconstructible from it (INV-002).
///
/// # Units
///
/// The public API indexes exclusively in **byte offsets**, matching
/// [`LogicalPosition::ByteOffset`] and Tree-sitter's byte model (§46 l. 3954).
/// `ropey`'s `char` indices never cross this boundary; they are converted in
/// exactly one place, [`DocumentRope::char_index`] (§1.2 l. 70).
///
/// # BOM
///
/// The rope holds decoded text with any BOM stripped; presence is recorded in
/// [`DocumentRope::encoding`]. So a rope byte offset equals the parser byte
/// offset and the `CommonMark` source offset unconditionally, and `\u{FEFF}` is
/// never fed to the parser as a leading ZWNBSP character.
///
/// # Mutation
///
/// [`DocumentRope::insert`], [`remove`](DocumentRope::remove) and
/// [`replace`](DocumentRope::replace) are `pub(crate)`: only the commit path
/// may call them (INV-004, spec l. 285).
#[derive(Debug, Clone)]
pub struct DocumentRope {
    rope: ropey::Rope,
    encoding: EncodingPolicy,
    line_endings: LineEndingPolicy,
}

/// Two documents are equal when they carry the same encoding policy and the
/// same text. Internal rope chunking is not part of document identity.
impl PartialEq for DocumentRope {
    fn eq(&self, other: &Self) -> bool {
        self.encoding == other.encoding && self.rope == other.rope
    }
}

impl Eq for DocumentRope {}

/// The empty document: no BOM, no text, LF as the style for inserted newlines.
///
/// This exists because `editxr-core`'s `EditorState` has been `Default` since
/// Wave 0 and now holds a [`DocumentState`]. It is an implementation
/// convenience, not a claim that an editor with no file open holds an empty
/// document: when a real "no document open" state arrives (F-033, Wave 6),
/// this impl should be removed rather than reinterpreted as an untitled
/// document.
impl Default for DocumentRope {
    fn default() -> Self {
        Self::from_bytes(&[]).expect("the empty byte sequence is a valid empty document")
    }
}

impl DocumentRope {
    /// Opens `bytes` as an editable document (§16.1 l. 937-940).
    ///
    /// Detects the encoding, strips and records any BOM, records the
    /// line-ending policy, and builds the rope.
    ///
    /// # Errors
    ///
    /// Returns [`SourceRejection::UnsupportedEncoding`] for UTF-16/UTF-32
    /// (annex l. 7613) and [`SourceRejection::InvalidUtf8`] otherwise. In
    /// both cases no document is constructed, so nothing is partially
    /// mutated (F-043-UNW-01).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SourceRejection> {
        let encoding = classify(bytes)?;
        let prefix = encoding.bom_bytes().len();
        let body = &bytes[prefix..];
        let text = std::str::from_utf8(body).map_err(|e| SourceRejection::InvalidUtf8 {
            valid_up_to: prefix + e.valid_up_to(),
        })?;
        let line_endings = LineEndingPolicy::detect(text);
        Ok(Self {
            rope: ropey::Rope::from_str(text),
            encoding,
            line_endings,
        })
    }

    /// Serializes the document exactly as it was read (§16.2 l. 954 step 1).
    ///
    /// Emits the BOM, when one was present, then the rope's bytes verbatim.
    /// No normalization of any kind is applied (INV-007, spec l. 299).
    ///
    /// # Errors
    ///
    /// Propagates any [`io::Error`] from `writer`.
    pub fn write_to<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(self.encoding.bom_bytes())?;
        self.rope.write_to(writer)
    }

    /// The document's bytes, byte-identical to the source when unedited
    /// (INV-007, annex l. 7614, l. 7616).
    ///
    /// # Panics
    ///
    /// Never in practice: writing to a `Vec<u8>` is infallible, and the
    /// `expect` guards only that.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoding.bom_bytes().len() + self.rope.len_bytes());
        self.write_to(&mut out)
            .expect("writing to Vec<u8> cannot fail");
        out
    }

    /// The encoding policy observed at open (spec §7.1 l. 490).
    pub const fn encoding(&self) -> EncodingPolicy {
        self.encoding
    }

    /// The line-ending policy observed at open (spec §7.1 l. 489).
    pub const fn line_endings(&self) -> LineEndingPolicy {
        self.line_endings
    }

    /// Length of the rope in bytes, excluding any BOM.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// The row and byte-column of `byte_offset` (§8.3 step 7, EX-002-u1).
    ///
    /// **Row** is the rope's line index and **column is a BYTE offset within
    /// that row** — not characters, not graphemes, not terminal cells. Grapheme
    /// segmentation and display width are Wave 3 (§37); measuring columns in
    /// anything else here would invent a coordinate system a wave early, and a
    /// later wave measuring graphemes and finding this measured bytes is a
    /// conversion bug nobody would look for. The type is [`SourcePoint`] and not
    /// `editxr-core`'s `CellPosition` for exactly that reason: they are
    /// different coordinate spaces and are named differently on purpose.
    ///
    /// **`\r\n` is ONE line break**, so a byte after a CRLF is at column 0 of the
    /// next row and never at column +2 of the same one. That follows from
    /// [`DocumentRope::len_lines`]'s rule — `ropey` counts `\n` only, with
    /// `unicode_lines` deliberately off — and a CRLF holds exactly one `\n`. It
    /// matters here because u12 leaves CRLF-dominant documents in CRLF, so the
    /// buffer really does hold `\r\n`. `a_crlf_is_one_line_break` asserts it
    /// rather than trusting this paragraph.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] when `byte_offset` is out of bounds or off a `char`
    /// boundary.
    pub(crate) fn point_of(&self, byte_offset: usize) -> Result<SourcePoint, ByteRangeError> {
        let char_index = self.char_index(byte_offset)?;
        let row = self.rope.char_to_line(char_index);
        let row_start_char = self.rope.line_to_char(row);
        let row_start_byte = self.rope.char_to_byte(row_start_char);
        Ok(SourcePoint {
            row,
            column: byte_offset - row_start_byte,
        })
    }

    /// The byte offset at which row `row` starts.
    ///
    /// `O(log n)` through `ropey`'s own indexes, which is the point: the
    /// editor used to find this by summing `line_to_string(r).len()` over
    /// every row above the caret, allocating a `String` per line on **every
    /// keystroke**. That is invisible at row 0 and costs 190 ms at the last
    /// row of a 10k-line file (round 3 of the #150 review, finding 4).
    ///
    /// A row past the end clamps to the end of the buffer, so a caret that
    /// has outlived its line still yields an offset that is in bounds.
    #[must_use]
    pub fn byte_of_row(&self, row: usize) -> usize {
        let row = row.min(self.rope.len_lines().saturating_sub(1));
        let row_start_char = self.rope.line_to_char(row);
        self.rope.char_to_byte(row_start_char)
    }

    /// Number of lines, counting `\n` only.
    ///
    /// `ropey`'s `unicode_lines` feature is deliberately off, so this agrees
    /// with Tree-sitter's `Point.row` model on every input
    /// (docs/dependencies/DEP-001-ropey.md).
    #[must_use]
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Returns the contents of line `line_idx` as a `String`, or `None` if `line_idx >= self.len_lines()`.
    ///
    /// Note that this returns the entire line from the underlying rope, which may include
    /// trailing newline characters (`\n` or `\r\n`).
    #[must_use]
    pub fn line_to_string(&self, line_idx: usize) -> Option<String> {
        if line_idx < self.rope.len_lines() {
            Some(self.rope.line(line_idx).to_string())
        } else {
            None
        }
    }

    /// Calls `f` once per line, in order, reusing a single buffer.
    ///
    /// The whole-document read, and the reason it is not a loop over
    /// [`line_to_string`](Self::line_to_string): that reads by INDEX, so each
    /// line costs a descent from the root of the rope *and* an owned
    /// `String`. The projection runs this on every keystroke, so per-line
    /// costs are per-line-per-key costs. Walking `lines()` in order pays the
    /// traversal once for the document and the allocation once for the
    /// longest line.
    ///
    /// Line terminators are included exactly as `line_to_string` includes
    /// them; the caller trims.
    pub fn for_each_line<F: FnMut(&str)>(&self, mut f: F) {
        let mut buf = String::new();
        for line in self.rope.lines() {
            buf.clear();
            for chunk in line.chunks() {
                buf.push_str(chunk);
            }
            f(&buf);
        }
    }

    /// Whether `byte_offset` falls on a `char` boundary within the document.
    ///
    /// `ropey::Rope::byte_to_char` silently rounds a non-boundary offset
    /// *down*; every conversion in this crate is guarded by this predicate so
    /// that a bad anchor is reported instead of silently snapping.
    #[must_use]
    pub fn is_char_boundary(&self, byte_offset: usize) -> bool {
        self.rope.get_byte_slice(byte_offset..byte_offset).is_some()
    }

    /// Copies the text in `range` out as a `String`.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] when either end is out of bounds or off a `char`
    /// boundary.
    pub fn slice_to_string(&self, range: Range<usize>) -> Result<String, ByteRangeError> {
        self.rope
            .get_byte_slice(range.clone())
            .map(|s| s.to_string())
            .ok_or(ByteRangeError {
                offset: range.start,
                len_bytes: self.rope.len_bytes(),
            })
    }
}

// -- INV-004 (spec l. 285): single writer. The three mutators are `pub(crate)`
//    so that only TASK-001b's commit path can reach them; making any of them
//    `pub` creates a second writer and breaks the invariant.
//
//    TASK-001b landed the commit path, so the `#[allow(dead_code)]` that used
//    to sit here is gone: `DocumentState::commit` is the real in-crate caller.
impl DocumentRope {
    /// Inserts `text` at `byte_offset`.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] when `byte_offset` is out of bounds or off a `char`
    /// boundary. The document is left untouched in that case.
    pub(crate) fn insert(&mut self, byte_offset: usize, text: &str) -> Result<(), ByteRangeError> {
        let at = self.char_index(byte_offset)?;
        self.rope.insert(at, text);
        Ok(())
    }

    /// Removes the text in `range`.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] when either end is out of bounds, off a `char`
    /// boundary, or inverted. The document is left untouched in that case.
    pub(crate) fn remove(&mut self, range: Range<usize>) -> Result<(), ByteRangeError> {
        let (start, end) = self.char_range(&range)?;
        self.rope.remove(start..end);
        Ok(())
    }

    /// Replaces the text in `range` with `text`.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] when either end is out of bounds, off a `char`
    /// boundary, or inverted. The document is left untouched in that case:
    /// both offsets are validated before either mutation runs.
    pub(crate) fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
    ) -> Result<(), ByteRangeError> {
        let (start, end) = self.char_range(&range)?;
        self.rope.remove(start..end);
        self.rope.insert(start, text);
        Ok(())
    }

    /// The single byte-offset -> char-index conversion boundary (§1.2 l. 70).
    fn char_index(&self, byte_offset: usize) -> Result<usize, ByteRangeError> {
        if self.is_char_boundary(byte_offset) {
            Ok(self.rope.byte_to_char(byte_offset))
        } else {
            Err(ByteRangeError {
                offset: byte_offset,
                len_bytes: self.rope.len_bytes(),
            })
        }
    }

    /// Validates *both* ends before any mutation, so a bad range cannot leave
    /// a half-applied edit (F-043-UNW-01).
    fn char_range(&self, range: &Range<usize>) -> Result<(usize, usize), ByteRangeError> {
        if range.start > range.end {
            return Err(ByteRangeError {
                offset: range.start,
                len_bytes: self.rope.len_bytes(),
            });
        }
        Ok((self.char_index(range.start)?, self.char_index(range.end)?))
    }
}

/// Determines the source encoding and BOM presence (annex l. 7612-7613, l. 7616).
///
/// Order is load-bearing. The BOM-less UTF-16 sniff runs *before* UTF-8
/// validation because BOM-less UTF-16LE of ASCII text (`"#\0 \0T\0"`) is
/// itself valid UTF-8 — NUL is a legal scalar value — so sniffing only after
/// a UTF-8 failure silently accepts a UTF-16 file as an editable document and
/// breaks annex l. 7613. Do not "simplify" this into a fallback.
///
/// # Errors
///
/// [`SourceRejection::UnsupportedEncoding`] for UTF-16/UTF-32.
fn classify(bytes: &[u8]) -> Result<EncodingPolicy, SourceRejection> {
    // UTF-32 BOMs first: FF FE 00 00 has the UTF-16LE BOM as its prefix.
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        return Err(SourceRejection::UnsupportedEncoding {
            encoding: RejectedEncoding::Utf32Be,
            bom: true,
        });
    }
    if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return Err(SourceRejection::UnsupportedEncoding {
            encoding: RejectedEncoding::Utf32Le,
            bom: true,
        });
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(SourceRejection::UnsupportedEncoding {
            encoding: RejectedEncoding::Utf16Be,
            bom: true,
        });
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Err(SourceRejection::UnsupportedEncoding {
            encoding: RejectedEncoding::Utf16Le,
            bom: true,
        });
    }
    if bytes.starts_with(&UTF8_BOM) {
        return Ok(EncodingPolicy::utf8_with_bom());
    }
    if let Some(encoding) = sniff_bomless_utf32(bytes).or_else(|| sniff_bomless_utf16(bytes)) {
        return Err(SourceRejection::UnsupportedEncoding {
            encoding,
            bom: false,
        });
    }
    Ok(EncodingPolicy::utf8_without_bom())
}

/// How much of the input the BOM-less sniffer may inspect.
///
/// INV-011 (spec l. 317): every external input is bounded. Without this a
/// 50 MiB open would scan 50 MiB before deciding.
const SNIFF_WINDOW_BYTES: usize = 4096;

/// Detects BOM-less UTF-32 "where practical" (annex l. 7613).
///
/// The two sniffers are mutually exclusive so their order does not matter:
/// Sentinel round 4 found zero overlaps across 40M biased-random and 1.1M
/// exhaustive inputs. (The ordering that *does* matter is `classify`'s
/// sniff-before-validation.)
///
/// ~~Must run *before* [`sniff_bomless_utf16`]: UTF-32LE of ASCII has 100% NUL at~~
/// ~~odd parity but 50% NUL at even parity, so the UTF-16 sniffer's~~
/// ~~"none at the other parity" conjunct blocks it and the file would fall~~
/// ~~through to UTF-8 as a buffer full of NULs. UTF-32 of ASCII consists entirely~~
/// ~~of bytes below 0x80, so it is *always* valid UTF-8 and nothing downstream~~
/// ~~would catch it.~~
///
/// Fires only when at least 90% of 4-byte groups carry NUL in the three
/// high-order positions *and* no group has NUL in the low-order position. A
/// UTF-16 document cannot satisfy this: its second byte of each pair is a text
/// byte, not NUL. Scans at most [`SNIFF_WINDOW_BYTES`].
///
/// Known limitation (F-043 notes, #13 T5): a document of fewer than 2 groups
/// is accepted, meaning a single-character document falls under the sniff floor.
fn sniff_bomless_utf32(bytes: &[u8]) -> Option<RejectedEncoding> {
    /// Numerator of the NUL fraction required in the high-order positions.
    const NUMER: usize = 9;
    /// Denominator of that fraction.
    const DENOM: usize = 10;

    let window = &bytes[..bytes.len().min(SNIFF_WINDOW_BYTES)];
    let groups = window.len() / 4;
    if groups < 2 {
        return None;
    }
    // Little endian: unit is [text, 0, 0, 0].
    let le_high_nul = (0..groups)
        .filter(|i| window[i * 4 + 1] == 0 && window[i * 4 + 2] == 0 && window[i * 4 + 3] == 0)
        .count();
    let le_low_nul = (0..groups).filter(|i| window[i * 4] == 0).count();
    if le_high_nul * DENOM >= groups * NUMER && le_low_nul == 0 {
        return Some(RejectedEncoding::Utf32Le);
    }
    // Big endian: unit is [0, 0, 0, text].
    let be_high_nul = (0..groups)
        .filter(|i| window[i * 4] == 0 && window[i * 4 + 1] == 0 && window[i * 4 + 2] == 0)
        .count();
    let be_low_nul = (0..groups).filter(|i| window[i * 4 + 3] == 0).count();
    if be_high_nul * DENOM >= groups * NUMER && be_low_nul == 0 {
        return Some(RejectedEncoding::Utf32Be);
    }
    None
}

/// Detects BOM-less UTF-16 "where practical" (annex l. 7613).
///
/// Conservative on purpose: it fires only when at least 90% of code units at
/// one parity are NUL *and* none at the other parity is, which no realistic
/// UTF-8 Markdown document satisfies. Scans at most [`SNIFF_WINDOW_BYTES`].
///
/// The conservatism has a known cost, recorded in full as a v1 limitation at
/// the head of this section. It has two halves, because the two conjuncts fail
/// differently. Gradually: text in which more than ~10% of units have *both*
/// bytes non-NUL (CJK, for instance) drops below the 90% threshold and is
/// accepted as UTF-8.
/// Abruptly, and this is the sharper limit: a *single* unit carrying NUL in the
/// text position — any U+xx00 scalar — defeats the sniff outright, whatever the
/// rest of the document looks like, provided it falls inside
/// [`SNIFF_WINDOW_BYTES`]. The annex says "where practical", and widening
/// either conjunct trades this miss for false rejections of real documents,
/// which is the worse failure.
///
/// Known limitation (F-043 notes, #13 T5): a document of fewer than 2 pairs
/// is accepted, meaning a single-character document falls under the sniff floor.
fn sniff_bomless_utf16(bytes: &[u8]) -> Option<RejectedEncoding> {
    /// Numerator of the NUL fraction required at the dominant parity.
    const NUMER: usize = 9;
    /// Denominator of that fraction.
    const DENOM: usize = 10;

    let window = &bytes[..bytes.len().min(SNIFF_WINDOW_BYTES)];
    let pairs = window.len() / 2;
    if pairs < 2 {
        return None;
    }
    let even_nul = (0..pairs).filter(|i| window[i * 2] == 0).count();
    let odd_nul = (0..pairs).filter(|i| window[i * 2 + 1] == 0).count();
    if odd_nul * DENOM >= pairs * NUMER && even_nul == 0 {
        return Some(RejectedEncoding::Utf16Le);
    }
    if even_nul * DENOM >= pairs * NUMER && odd_nul == 0 {
        return Some(RejectedEncoding::Utf16Be);
    }
    None
}

impl LineEndingPolicy {
    /// Observes the line-ending style of `text` (annex l. 7615).
    ///
    /// A `\n` preceded by `\r` counts as CRLF, anything else as LF. The
    /// dominant style is the more frequent one; a tie takes the style
    /// encountered first. A document with no terminator at all reports
    /// `first_encountered() == None` and defaults to LF.
    ///
    /// A lone `\r` is counted as neither: it is byte-preserved but is not a
    /// style this editor inserts (OQ-2, recorded in F-043's notes).
    #[must_use]
    pub fn detect(text: &str) -> Self {
        let bytes = text.as_bytes();
        let (mut lf, mut crlf) = (0usize, 0usize);
        let mut first: Option<LineEnding> = None;
        for (i, &c) in bytes.iter().enumerate() {
            if c != b'\n' {
                continue;
            }
            let style = if i > 0 && bytes[i - 1] == b'\r' {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            };
            match style {
                LineEnding::Lf => lf += 1,
                LineEnding::CrLf => crlf += 1,
            }
            if first.is_none() {
                first = Some(style);
            }
        }
        let dominant = match crlf.cmp(&lf) {
            std::cmp::Ordering::Greater => LineEnding::CrLf,
            std::cmp::Ordering::Less => LineEnding::Lf,
            std::cmp::Ordering::Equal => first.unwrap_or(LineEnding::Lf),
        };
        Self {
            dominant,
            lf,
            crlf,
            first,
        }
    }
}

// ---------------------------------------------------------------------------
// Wave 1 / TASK-001b — the commit path.
//
// Spec refs: §8.3 Commit Contract l. 607-623 (steps 1, 2, 3, 4, 6, 13 and the
// closing rule l. 623); INV-004 (l. 285) single writer; INV-005 (l. 289) one
// increment per committed mutation; INV-006 (l. 293-297) no silent stale
// write; INV-011 (l. 317) bounded external input; §7.1 l. 484-494 the document
// state and `revision == saved_revision` means locally clean; §16.1 l. 941-942
// open sets both to 0; annex R-002 l. 8381 "A transaction validates every
// operation before applying any operation."; annex "Application errors"
// l. 8033, l. 8036 (1001 REVISION_CONFLICT, 1004 INVALID_ANCHOR); annex
// "Success" payload l. 8020-8026.
// Decision record: ADR-004 (Accepted) Decision points 2, 3, 6, 7.
//
// Two Wave 1 seams, recorded here rather than in the feature manifest
// (`spec/traceability/features.yaml` has no `notes` field; founder ruling R11).
// A third, added by Wave 2's EX-002-u1, is recorded at the end:
//
// - Anchors are *stored and moved* by the commit path (TASK-002, ADR-005).
//   Every `EditOp` addresses the document through an `AnchorRef` (spec §8.2 l. 556-566,
//   annex R-002 l. 8365-8367). The commit path takes an [`AnchorStore`] from its caller,
//   validates the resolved positions, and updates the live anchors at §8.3 step 5.
//
// - The inverse is *derived*, and TASK-004 made it committable.
//   [`SourceEdit::inverse_all`] computes the edits that restore the previous
//   bytes (§32.2 l. 3375). Expressing those as a `Transaction` needs anchors
//   for positions that did not exist before the commit; under hq's OQ-u13-2
//   ruling the undo path replays stored edits via [`DocumentState::finalize_replay_parts`]
//   without minting live-store anchor ids. The journal itself
//   (§8.3 step 11, §8.4 l. 627-636) is [`History`], owned by [`DocumentState`].
//
// - What the journal does NOT bound. §8.4 states five fields and no retention
//   rule, and the annex's retention sentence (checkpoint 5) is about the
//   attribution store, not this one. So [`History`] grows with the session and
//   this unit did not invent a cap: INV-011 (l. 317) bounds external *input*,
//   and a cap here would be a silent default of exactly the kind §41 l. 3813
//   forbids. Recorded as OQ-u13-7 rather than answered.
//
// - The parser seam is HALF open (Wave 2, EX-002-u1). §8.3 step 7 hands the
//   parser its edit descriptors. `commit` now computes them
//   ([`EditDescriptor`], [`CommitResult::edit_descriptors`]) because this is the
//   only place the pre-edit document still exists. Nothing calls a parser: there
//   is none (the skeleton `editxr-parser` crate was retired in ADR-040 stage 2(c)), and choosing one is a governed
//   act (§9.1). So the descriptors are produced and not yet consumed,
//   which is a seam and not a stub — the value is real and tested.
// ---------------------------------------------------------------------------

/// Resolves a wire anchor id to a concrete position (§8.3 step 2, l. 610).
pub trait AnchorResolver {
    /// The position `anchor_id` currently denotes, or `None` when the id is
    /// not live in this session (annex l. 8359 — `1004 INVALID_ANCHOR`).
    fn resolve(&self, anchor_id: &AnchorId) -> Option<LogicalPosition>;
}

/// An anchor a commit destroyed, and where it pointed before (§8.4 l. 632,
/// "anchor restoration metadata").
///
/// **PROVISIONAL** (OQ-u13-1, hq ruling 2026-09-14). §8.4 requires the journal
/// to store anchor restoration metadata and never defines its shape. What is
/// stored is the minimal set a later wave needs to restore a logical cursor or
/// selection: exactly the anchors a commit *invalidated*, with the positions
/// they held at the before-revision. Not a snapshot of the whole store, and not
/// nothing. This is hq's reading, not the spec's answer.
///
/// Anchors that merely *moved* are deliberately absent: they are still live, so
/// the store already knows where they are and the journal would be duplicating
/// recoverable state. The ones that are gone are the ones nothing else records.
///
/// The set is produced by the very pass that invalidates them
/// ([`AnchorStore::apply_committed_edits_reporting`]) rather than by a second
/// predicate over the store, so the recorded set and the invalidation rule
/// cannot drift apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorRestoration {
    /// The invalidated anchor's id.
    pub anchor_id: AnchorId,
    /// The position it held at the before-revision.
    pub position: LogicalPosition,
    /// The side of an edit it stuck to.
    pub affinity: Affinity,
}

/// Opaque identity for one anchor owner and one generation of its contents.
/// Keeping the captured Arcs alive prevents address reuse; every mutation must
/// mint a new generation and cloning a store must mint a new owner.
#[derive(Debug, Clone)]
pub struct AnchorStoreIdentity {
    owner: Arc<()>,
    generation: Arc<()>,
}

impl AnchorStoreIdentity {
    /// Identity of a new independent anchor owner.
    #[must_use]
    pub fn fresh() -> Self {
        Self {
            owner: Arc::new(()),
            generation: Arc::new(()),
        }
    }

    /// Mark a mutation without a wrapping or saturating counter.
    pub fn advance(&mut self) {
        self.generation = Arc::new(());
    }

    #[must_use]
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
    }

    #[must_use]
    pub(crate) fn same_generation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.generation, &other.generation)
    }
}

/// The mutable anchor store that updates anchors across committed edits (TASK-002).
pub trait AnchorStore: AnchorResolver {
    /// Stable owner and current generation for prepare/finalize binding.
    /// Implementors must mint a new owner on clone and advance generation on
    /// every mutation that can affect resolution or committed-edit handling.
    fn publication_identity(&self) -> AnchorStoreIdentity;

    /// Updates live anchors across a committed edit sequence, returning the
    /// anchors that sequence invalidated together with the positions they held
    /// before it — §8.4 l. 632's anchor restoration metadata.
    ///
    /// This is the required method, rather than
    /// [`AnchorStore::apply_committed_edits`], so that updating anchors and
    /// reporting the destroyed ones are one pass over one rule. A store cannot
    /// invalidate one set and report another.
    fn apply_committed_edits_reporting(&mut self, edits: &[SourceEdit]) -> Vec<AnchorRestoration>;

    /// Updates live anchors across a committed edit sequence, discarding the
    /// restoration metadata.
    fn apply_committed_edits(&mut self, edits: &[SourceEdit]) {
        let _ = self.apply_committed_edits_reporting(edits);
    }
}

/// A flat anchor id to position table.
#[derive(Debug)]
pub struct AnchorTable {
    anchors: HashMap<AnchorId, Anchor>,
    identity: AnchorStoreIdentity,
}

impl Clone for AnchorTable {
    fn clone(&self) -> Self {
        Self {
            anchors: self.anchors.clone(),
            identity: AnchorStoreIdentity::fresh(),
        }
    }
}

impl PartialEq for AnchorTable {
    fn eq(&self, other: &Self) -> bool {
        self.anchors == other.anchors
    }
}

impl Eq for AnchorTable {}

impl Default for AnchorTable {
    fn default() -> Self {
        Self {
            anchors: HashMap::new(),
            identity: AnchorStoreIdentity::fresh(),
        }
    }
}

impl AnchorTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `id` to `position` with default `Before` affinity, returning the displaced position.
    pub fn insert(&mut self, id: AnchorId, position: LogicalPosition) -> Option<LogicalPosition> {
        self.insert_anchor(Anchor {
            id,
            affinity: Affinity::Before,
            position,
        })
    }

    /// Binds an anchor to the store, returning the displaced position.
    pub fn insert_anchor(&mut self, anchor: Anchor) -> Option<LogicalPosition> {
        self.identity.advance();
        self.anchors
            .insert(anchor.id.clone(), anchor)
            .map(|a| a.position)
    }

    /// Binds `id` to a byte offset. Convenience over [`AnchorTable::insert`].
    pub fn insert_byte_offset(&mut self, id: &str, byte_offset: usize) {
        self.insert(
            AnchorId(id.to_owned()),
            LogicalPosition::ByteOffset(byte_offset),
        );
    }

    /// Removes a bound anchor, advancing the publication identity if present.
    pub fn remove(&mut self, id: &AnchorId) -> Option<Anchor> {
        let removed = self.anchors.remove(id);
        if removed.is_some() {
            self.identity.advance();
        }
        removed
    }

    /// How many anchors are bound.
    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    /// Whether no anchor is bound.
    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// Clamps all byte offset anchors to at most `max_len`.
    pub fn clamp_to_len(&mut self, max_len: usize) {
        self.identity.advance();
        for anchor in self.anchors.values_mut() {
            if let LogicalPosition::ByteOffset(ref mut p) = anchor.position {
                if *p > max_len {
                    *p = max_len;
                }
            }
        }
    }
}

impl AnchorResolver for AnchorTable {
    fn resolve(&self, anchor_id: &AnchorId) -> Option<LogicalPosition> {
        self.anchors.get(anchor_id).map(|a| a.position.clone())
    }
}

impl AnchorStore for AnchorTable {
    fn publication_identity(&self) -> AnchorStoreIdentity {
        self.identity.clone()
    }

    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    fn apply_committed_edits_reporting(&mut self, edits: &[SourceEdit]) -> Vec<AnchorRestoration> {
        self.identity.advance();
        let mut restoration: Vec<AnchorRestoration> = Vec::new();
        self.anchors.retain(|_, anchor| {
            if let LogicalPosition::ByteOffset(ref mut p) = anchor.position {
                let mut invalid = false;
                let mut delta: isize = 0;

                for edit in edits {
                    let s = edit.byte_range.start;
                    let e = edit.byte_range.end;
                    let n = edit.inserted.len();

                    if s < *p && *p < e {
                        invalid = true;
                        break;
                    }

                    if e < *p {
                        delta += n as isize - (e - s) as isize;
                    } else if *p == s || *p == e {
                        delta += (s as isize - *p as isize)
                            + if anchor.affinity == Affinity::After {
                                n as isize
                            } else {
                                0
                            };
                    }
                }

                if invalid {
                    restoration.push(AnchorRestoration {
                        anchor_id: anchor.id.clone(),
                        position: LogicalPosition::ByteOffset(*p),
                        affinity: anchor.affinity,
                    });
                    false
                } else {
                    *p = (*p as isize + delta) as usize;
                    true
                }
            } else {
                true
            }
        });
        // `HashMap::retain` visits in an unspecified order, so without this the
        // recorded metadata would differ run to run for the same commit. Sorted
        // by id, it is a function of the edit alone.
        restoration.sort_by(|a, b| a.anchor_id.0.cmp(&b.anchor_id.0));
        restoration
    }
}

/// One source edit computed from one operation (§8.3 step 3, l. 611).
///
/// `byte_range` is a half-open range in the document *as it stood at the
/// transaction's `base_revision`*, and the edits of one transaction never
/// overlap, so the whole set is meaningful against that one snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEdit {
    /// The range this edit replaces, in pre-commit byte offsets.
    pub byte_range: Range<usize>,
    /// The text that occupied `byte_range` before the edit.
    pub removed: String,
    /// The text that occupies it after.
    pub inserted: String,
}

impl SourceEdit {
    /// The edits that restore the document these were applied to (§32.2
    /// l. 3375, "applying transaction then inverse restores original source").
    ///
    /// `edits` must be in ascending `byte_range.start` order and
    /// non-overlapping — the order [`CommitResult::source_edits`] is in. The
    /// result is in the same order, addressed in the *post-commit* document,
    /// and applying it restores the pre-commit bytes exactly.
    ///
    /// This is the derivation §8.4 l. 629's stored inverse transaction rests
    /// on. It is not itself a [`Transaction`]: expressing it as one needs
    /// anchors for positions the commit created, which is TASK-002's work.
    #[must_use]
    pub fn inverse_all(edits: &[SourceEdit]) -> Vec<SourceEdit> {
        let mut out = Vec::with_capacity(edits.len());
        let (mut grown, mut shrunk) = (0usize, 0usize);
        for edit in edits {
            let start = edit.byte_range.start + grown - shrunk;
            out.push(SourceEdit {
                byte_range: start..start + edit.inserted.len(),
                removed: edit.inserted.clone(),
                inserted: edit.removed.clone(),
            });
            grown += edit.inserted.len();
            shrunk += edit.removed.len();
        }
        out
    }
}

/// A position in the source, as **row and byte-column**.
///
/// Distinct from `editxr-core`'s `CellPosition`, which is a *terminal cell*
/// coordinate. These two are different spaces — one counts bytes in a line, the
/// other counts columns on a screen — and a grapheme is not a column. Naming
/// them apart is the cheapest guard against a later wave converting one into the
/// other without noticing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SourcePoint {
    /// Zero-based line index. `\r\n` counts as one break.
    pub row: usize,
    /// **Byte** offset within the row. Not characters, not graphemes, not cells.
    pub column: usize,
}

impl fmt::Display for SourcePoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.row, self.column)
    }
}

/// One committed edit, described for an incremental parser (§8.3 step 7, §9.2
/// "provide changed ranges").
///
/// # The field names are a convenience, not a dependency
///
/// They mirror Tree-sitter's `InputEdit` so a converter is a field-for-field
/// move when the parser ADR lands. **Nothing here depends on Tree-sitter**: the
/// workspace has no such dependency, this unit adds none, and §9.1's "preferred
/// v1 parser" is a direction the spec names rather than a choice this unit
/// makes. Founder ruling on the same question for the golden frame (OQ-g1-1) and
/// hq's provisional ruling here (OQ-u1-1) both say: define our own value now.
///
/// # Which document each figure is measured against
///
/// **Descriptor *n* is expressed in the coordinate space of the document as it
/// stood immediately before edit *n* was applied** — that is, the pre-commit
/// document with edits `0..n` already in it. That is the space a consumer
/// replaying them in order needs, and it is why the byte figures carry a
/// cumulative shift rather than being `SourceEdit`'s own pre-commit offsets.
///
/// `descriptors_replayed_in_order_reproduce_the_post_commit_rope` is the test
/// that makes this a fact rather than a comment: replaying the descriptors over
/// the pre-commit rope must yield the post-commit rope byte for byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditDescriptor {
    /// Where the replaced range starts.
    pub start_byte: usize,
    /// Where it ended **before** this edit.
    pub old_end_byte: usize,
    /// Where it ends **after** this edit: `start_byte + inserted.len()`.
    pub new_end_byte: usize,
    /// [`EditDescriptor::start_byte`] as a row and byte-column.
    pub start_position: SourcePoint,
    /// [`EditDescriptor::old_end_byte`] as a row and byte-column, in the
    /// document **before** this edit.
    pub old_end_position: SourcePoint,
    /// [`EditDescriptor::new_end_byte`] as a row and byte-column, in the
    /// document **after** this edit.
    pub new_end_position: SourcePoint,
}

impl EditDescriptor {
    /// Describes `edits` for a parser, given the document as it stood before the
    /// commit and after it.
    ///
    /// One descriptor per applied edit, in commit order (§2.1). `edits` must be
    /// ascending and non-overlapping — the order [`CommitResult::source_edits`]
    /// is in.
    ///
    /// **An empty slice yields an empty `Vec`**, which is a legal input and a
    /// legal answer. There is no "not computed" state to confuse it with:
    /// [`CommitResult::edit_descriptors`] is a `Vec`, not an `Option`, and every
    /// successful commit fills it, so *not computed* is unrepresentable by
    /// construction rather than merely unused. Note that a **commit** cannot
    /// reach this with an empty slice — `commit` rejects an empty transaction and
    /// every op yields a `SourceEdit` — so the empty case is a property of this
    /// builder, not a runtime path.
    ///
    /// # Cost
    ///
    /// For a single-edit commit: no allocation beyond the returned `Vec`. The
    /// points come from the pre- and post-commit ropes, both already in hand.
    ///
    /// For a multi-edit commit: **one clone of the pre-commit rope**, and the
    /// edits applied to it a second time. The intermediate documents a
    /// sequential consumer's coordinates refer to are not materialised anywhere
    /// else, and computing the points arithmetically from line deltas instead
    /// would trade a clear cost for edge cases in the coordinate system Wave 3
    /// builds on. hq ruled for the clone (OQ-u1-4 addendum), and the cost is
    /// stated here rather than left to be discovered.
    ///
    /// # Errors
    ///
    /// [`ByteRangeError`] if an edit names an offset the document does not have.
    pub fn for_commit(
        before: &DocumentRope,
        after: &DocumentRope,
        edits: &[SourceEdit],
    ) -> Result<Vec<Self>, ByteRangeError> {
        match edits.len() {
            0 => Ok(Vec::new()),
            1 => {
                let edit = &edits[0];
                let new_end_byte = edit.byte_range.start + edit.inserted.len();
                Ok(vec![Self {
                    start_byte: edit.byte_range.start,
                    old_end_byte: edit.byte_range.end,
                    new_end_byte,
                    start_position: before.point_of(edit.byte_range.start)?,
                    old_end_position: before.point_of(edit.byte_range.end)?,
                    new_end_position: after.point_of(new_end_byte)?,
                }])
            }
            _ => Self::for_multi_edit_commit(before, edits),
        }
    }

    /// The general algorithm: replay the edits ascending over a working copy,
    /// taking each descriptor's points from the document state that descriptor
    /// is expressed in.
    fn for_multi_edit_commit(
        before: &DocumentRope,
        edits: &[SourceEdit],
    ) -> Result<Vec<Self>, ByteRangeError> {
        let mut working = before.clone();
        let mut out = Vec::with_capacity(edits.len());
        // `grown` and `shrunk` rather than one signed shift, which is the idiom
        // `SourceEdit::inverse_all` already uses in this file for the same
        // correction. No cast, and it reads like its neighbour. The subtraction
        // cannot underflow for the same reason it cannot there: the edits are
        // ascending and non-overlapping, so every earlier edit's removed bytes
        // lie strictly before this edit's start.
        let (mut grown, mut shrunk) = (0usize, 0usize);
        for edit in edits {
            let start = edit.byte_range.start + grown - shrunk;
            let old_end = edit.byte_range.end + grown - shrunk;
            let new_end = start + edit.inserted.len();

            let start_position = working.point_of(start)?;
            let old_end_position = working.point_of(old_end)?;
            working.replace(start..old_end, &edit.inserted)?;
            let new_end_position = working.point_of(new_end)?;

            out.push(Self {
                start_byte: start,
                old_end_byte: old_end,
                new_end_byte: new_end,
                start_position,
                old_end_position,
                new_end_position,
            });
            grown += edit.inserted.len();
            shrunk += edit.removed.len();
        }
        Ok(out)
    }
}

/// What a successful commit reports back (§8.3 step 13, l. 621).
///
/// The first three fields are the annex success payload's document half
/// (l. 8022-8024: `previous_revision`, `revision`, `transaction_id`).
/// `workspace_id` (l. 8021) is carried as an opaque host-bound [`WorkspaceId`]
/// (Wave 4, F-008-UBI-02); the IPC session layer's richer use stays Wave 7.
/// `changed_blocks` (l. 8025) is deliberately absent rather than stubbed: it
/// needs stable block ids from the semantic index in Wave 2. `source_edits` is step 3's output, carried so
/// that steps 7-12 and §8.4's inverse can be built on it without recomputing
/// against a document that has already moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitResult {
    /// The committed transaction's identity.
    pub transaction_id: TransactionId,
    /// The revision the transaction applied against.
    pub previous_revision: BufferRevision,
    /// The revision it produced. Always `previous_revision.next()` (INV-005).
    pub revision: BufferRevision,
    /// The edits it applied, ascending by start offset and non-overlapping.
    pub source_edits: Vec<SourceEdit>,
    /// The same edits described for an incremental parser (§8.3 step 7).
    ///
    /// One per entry in [`CommitResult::source_edits`], in the same order, and
    /// derived from **what landed** rather than from the transaction's ops —
    /// u12's line-ending normalisation makes those differ, which is why u13
    /// stores `forward_edits` beside `forward` for the same reason.
    ///
    /// A `Vec` rather than an `Option`: every successful commit computes these,
    /// so "not computed" is not a state this type can hold.
    pub edit_descriptors: Vec<EditDescriptor>,
    /// The workspace identity the document was bound to when this commit
    /// landed (F-008-UBI-02, Wave 4 acceptance). Forward, undo and redo
    /// commits all carry it. `None` means the document has no bound
    /// workspace identity; it is never invented. It is stamped from the
    /// document's *current* binding, not stored in the journal entry.
    pub workspace_id: Option<WorkspaceId>,
}

/// An opaque workspace identity bound to a [`DocumentState`] by its host.
///
/// The document crate does not derive or interpret it; the host (the editor)
/// decides what stands in for the workspace and the commit merely carries it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceId(pub String);

/// One entry in the undo/redo journal (§8.4 l. 627-632).
///
/// §8.4 enumerates five things undo history SHALL store, and all five are here:
/// the forward transaction, the inverse transaction, the before revision, the
/// after revision, and anchor restoration metadata. Two of them need their
/// reading stated, because the spec's words and this crate's types do not line
/// up one to one.
///
/// **The "inverse transaction" is stored as edits, not as a [`Transaction`].**
/// A `Transaction` addresses the document through anchors, and the inverse's
/// positions are ones the forward commit created — so expressing it needs
/// anchors that do not exist until the undo runs. Under hq's OQ-u13-2 ruling
/// (2026-09-14, PROVISIONAL) those anchors are *ephemeral*: minted for the
/// commit call and discarded. What is durable is therefore the byte-level
/// inverse from [`SourceEdit::inverse_all`], and [`DocumentState::undo`] mints
/// the wrapper around it at the moment of use.
///
/// **`forward_edits` is carried beside `forward`.** `Transaction::ops` is the
/// caller's *request*; `forward_edits` is what actually landed, after
/// line-ending normalisation had its say. A redo must restore the bytes that
/// landed, so it replays `forward_edits` and never re-derives from the ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// The transaction this entry records (§8.4 l. 628).
    pub forward: Transaction,
    /// The source edits it actually applied, ascending and non-overlapping.
    pub forward_edits: Vec<SourceEdit>,
    /// The edits that undo it, in post-commit coordinates (§8.4 l. 629).
    pub inverse_edits: Vec<SourceEdit>,
    /// The revision it applied against (§8.4 l. 630).
    pub before_revision: BufferRevision,
    /// The revision it produced (§8.4 l. 631).
    pub after_revision: BufferRevision,
    /// The anchors it invalidated, and where they pointed (§8.4 l. 632).
    pub anchor_restoration: Vec<AnchorRestoration>,
    /// The origin of the recorded commit.
    ///
    /// **For undo semantics; this is not the attribution store.** Annex
    /// checkpoint 5 makes undo history, transaction attribution and diagnostic
    /// logs *distinct stores with distinct retention*, and this field does not
    /// discharge `EARS-ACP-008`. That clause stays deferred to the
    /// attribution-store unit (OQ-u13-6, hq ruling 2026-09-14).
    pub origin: MutationOrigin,
    /// Caret/range before the forward commit, in before-source coordinates.
    pub selection_before: SelectionMetadata,
    /// Caret/range after the forward commit, in after-source coordinates.
    pub selection_after: SelectionMetadata,
}

/// The linear undo/redo journal (§8.4 l. 627-636).
///
/// Linear by construction rather than by convention: `entries[..applied]` are
/// the commits in effect, `entries[applied..]` are the redo branch. §8.4 l. 636
/// *permits* retaining a branch internally and *requires* only that the exposed
/// path be linear; nothing beyond the single redo branch is retained, so there
/// is no hidden structure for a later wave to discover.
///
/// A commit that is neither an undo nor a redo is divergent and drops the redo
/// branch (OQ-u13-3, ruled IN SCOPE by hq 2026-09-14: "linear v1 behavior" is a
/// journal property; §55 defers the *rendering* of that fact, not the fact).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    entries: Vec<HistoryEntry>,
    applied: usize,
}

impl History {
    /// The entries currently in effect, oldest first.
    #[must_use]
    pub fn applied(&self) -> &[HistoryEntry] {
        &self.entries[..self.applied]
    }

    /// The redo branch: entries undone and not yet redone, oldest first.
    #[must_use]
    pub fn redoable(&self) -> &[HistoryEntry] {
        &self.entries[self.applied..]
    }

    /// Whether an undo would commit anything.
    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.applied > 0
    }

    /// Whether a redo would commit anything.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.applied < self.entries.len()
    }

    /// How many entries are retained, applied and redoable together.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The most entries the undo journal retains. A commit past this drops the
/// oldest applied entry; undoing that far back answers `NothingToDo`.
pub const MAX_HISTORY_ENTRIES: usize = 10_000;

/// What an undo or a redo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
    /// It committed. The revision advanced by exactly one, as for any commit —
    /// undo and redo are new commits and revisions never decrement (§8.4
    /// l. 634).
    Committed {
        /// The commit that landed.
        result: CommitResult,
        /// Undo: stored `selection_before`. Redo: stored `selection_after`.
        restored_selection: SelectionRestore,
    },
    /// There was nothing to undo, or nothing to redo.
    ///
    /// `F-008-STA-01` requires an empty history to be treated as a no-op "with
    /// optional subtle feedback". Under the founder's OQ-005 option A, read at
    /// library level, that reading is *this variant*: a distinguishable,
    /// non-error success. Not an `Err` — a legitimate no-op is not a failure —
    /// and not an indistinguishable `Ok`, which would be the silent nothing the
    /// clause rules out.
    ///
    /// **This is the Wave 1 half of the clause and it is partial.** Option A
    /// requires it re-tested against the real surface in Wave 4; the obligation
    /// is recorded in `history/squad/wave4-retest-obligations.md`.
    NothingToDo,
    /// The stored entry no longer describes a valid range in the document as it
    /// now stands, so nothing was committed: the rope is byte-identical and the
    /// revision unmoved.
    ///
    /// This is `F-008-UNW-01`'s negative case. TASK-004's stub states it as "an
    /// inverse whose anchors no longer resolve is rejected, rope and revision
    /// unchanged" — but under hq's OQ-u13-2 ruling the inverse's anchors are
    /// minted fresh at the moment of use, so they *resolve by construction* and
    /// that condition has no organic trigger. A test written against it could
    /// not fail. hq ruled (2026-09-14) that the clause is realised one step
    /// earlier instead: the stored edits are validated against the current
    /// document *before any anchor is minted*, and a recorded range that is out
    /// of bounds or off a `char` boundary lands here.
    ///
    /// **This branch is defensive, not organic.** A linear journal built by this
    /// crate does not produce an entry that fails the check; reaching it means
    /// an entry was constructed or retained by something else. It is a distinct
    /// non-error outcome rather than an `Err` because a stale entry is not a
    /// caller error, and not a panic because a panic inside the single-writer
    /// reducer is a crash, not a report (F-043-UNW-01).
    ///
    /// The check is deliberately narrow: it asks whether the recorded range
    /// still *fits*, not whether the document still holds the bytes the entry
    /// says it removed. The stronger content check is a real option and is
    /// recorded as a residual rather than taken silently.
    StaleEntry {
        /// The recorded range that no longer fits.
        byte_range: Range<usize>,
        /// The document length it was checked against.
        len_bytes: usize,
    },
}

/// Why an operation could not be validated (§8.3 step 2, l. 610).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpRejection {
    /// The op's anchor id is not live in this session. Annex l. 8359 maps this
    /// to `1004 INVALID_ANCHOR` (l. 8036) on the wire; assigning the code is
    /// Wave 7's.
    UnknownAnchor {
        /// The id that did not resolve.
        anchor_id: AnchorId,
    },
    /// The anchor resolved to a [`LogicalPosition::BlockRelative`] position.
    /// Translating one needs the semantic index (spec §7.2 l. 509-513, l. 516), so
    /// Wave 1 rejects rather than guesses.
    BlockRelativePosition {
        /// The id that resolved to a block-relative position.
        anchor_id: AnchorId,
    },
    /// The resolved offset is out of bounds, off a `char` boundary, or the
    /// range is inverted.
    BadRange(ByteRangeError),
    /// A structural or table operation. These compile to source edits only
    /// once the semantic layer exists (spec §8.2 l. 603); Wave 2/5.
    UnsupportedOperation {
        /// The `EditOp` variant's name.
        op: &'static str,
    },
}

impl fmt::Display for OpRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownAnchor { anchor_id } => {
                write!(f, "anchor {:?} is not live in this session", anchor_id.0)
            }
            Self::BlockRelativePosition { anchor_id } => write!(
                f,
                "anchor {:?} is block-relative; only byte offsets are supported in this wave",
                anchor_id.0
            ),
            Self::BadRange(e) => write!(f, "{e}"),
            Self::UnsupportedOperation { op } => {
                write!(f, "operation {op} is not supported in this wave")
            }
        }
    }
}

/// Why a transaction was not committed.
///
/// Every variant leaves the rope byte-identical and the revision unchanged
/// (§8.3 l. 623, ADR-004 Decision point 7, F-043-UNW-01).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommitRejection {
    /// The transaction's `base_revision` is not the document's current
    /// revision (INV-006 l. 293-297, EARS-ACP-005, EARS-UNW-003). Carries both
    /// revisions so Wave 7 can build the `1001` payload of §19.5 l. 1173-1178
    /// without re-reading the document.
    RevisionConflict {
        /// What the transaction expected. `expected_revision` on the wire.
        expected_revision: BufferRevision,
        /// What the document actually is. `actual_revision` on the wire.
        actual_revision: BufferRevision,
    },
    /// The transaction carries no operations, so there is nothing to commit
    /// and nothing to increment for (INV-005 l. 289 — see the crate note).
    EmptyTransaction,
    /// More operations than `MAX_OPS_PER_TRANSACTION` (INV-011 l. 317, annex
    /// checkpoint 3).
    TooManyOps {
        /// How many the transaction carried.
        count: usize,
        /// The limit, [`MAX_OPS_PER_TRANSACTION`].
        max: usize,
    },
    /// The transaction is an agent transaction and carries more inserted bytes
    /// than `MAX_AGENT_TRANSACTION_BYTES` across its operations.
    PayloadTooLarge {
        /// The sum of inserted bytes.
        bytes: usize,
        /// The limit, [`MAX_AGENT_TRANSACTION_BYTES`].
        limit: usize,
    },
    /// One operation failed validation, before any operation was applied
    /// (annex R-002 l. 8381).
    InvalidOperation {
        /// Its index in `Transaction::ops`.
        index: usize,
        /// Why it failed.
        reason: OpRejection,
    },
    /// Two operations' source edits overlap, so the transaction has no
    /// well-defined result. An insertion point strictly inside another
    /// operation's deleted range counts as overlapping; touching at an
    /// endpoint does not.
    OverlappingEdits {
        /// Index of the operation that starts earlier.
        first: usize,
        /// Index of the operation whose range it runs into.
        second: usize,
    },
    /// Prepared publication token was minted on a different document instance.
    ForeignPublicationToken,
    /// Prepared publication used a different anchor owner at finalize.
    ForeignAnchorStore,
    /// Anchor bindings changed after this publication was prepared.
    StaleAnchorStore,
    /// Selection rebinding is available only for a forward token.
    SelectionRebindRequiresForward,
    /// Prepared publication token counters do not match current document state.
    StalePublicationToken {
        /// Revision recorded on the token.
        expected_revision: BufferRevision,
        /// Current document revision.
        actual_revision: BufferRevision,
        /// Journal cursor recorded on the token.
        expected_history_applied: usize,
        /// Current journal cursor.
        actual_history_applied: usize,
        /// Epoch recorded on the token.
        expected_epoch: u64,
        /// Current publication epoch.
        actual_epoch: u64,
    },
    /// Local publication epoch counter exhausted (`u64::MAX`).
    PublicationEpochExhausted,
    /// Selection metadata failed prepublication validation (HM-01).
    SelectionMetadataInvalid {
        /// Why the metadata pair was rejected.
        reason: SelectionPairValidationError,
    },
}

impl fmt::Display for CommitRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RevisionConflict {
                expected_revision,
                actual_revision,
            } => write!(
                f,
                "buffer revision conflict: transaction expected {expected_revision}, document is at {actual_revision}"
            ),
            Self::EmptyTransaction => f.write_str("transaction carries no operations"),
            Self::TooManyOps { count, max } => {
                write!(f, "transaction carries {count} operations; the limit is {max}")
            }
            Self::PayloadTooLarge { bytes, limit } => {
                write!(f, "agent transaction payload exceeds limit: {bytes} bytes (limit is {limit})")
            }
            Self::InvalidOperation { index, reason } => {
                write!(f, "operation {index} is invalid: {reason}")
            }
            Self::OverlappingEdits { first, second } => write!(
                f,
                "operations {first} and {second} produce overlapping source edits"
            ),
            Self::ForeignPublicationToken => {
                f.write_str("foreign publication token: document instance mismatch")
            }
            Self::ForeignAnchorStore => f.write_str("foreign anchor store at publication finalize"),
            Self::StaleAnchorStore => f.write_str("anchor store changed after publication prepare"),
            Self::SelectionRebindRequiresForward => {
                f.write_str("selection rebinding requires a forward publication")
            }
            Self::StalePublicationToken {
                expected_revision,
                actual_revision,
                expected_history_applied,
                actual_history_applied,
                expected_epoch,
                actual_epoch,
            } => write!(
                f,
                "stale publication token: expected rev {expected_revision}/applied                  {expected_history_applied}/epoch {expected_epoch}, actual rev                  {actual_revision}/applied {actual_history_applied}/epoch {actual_epoch}"
            ),
            Self::PublicationEpochExhausted => {
                f.write_str("publication epoch exhausted")
            }
            Self::SelectionMetadataInvalid { reason } => {
                write!(f, "selection metadata invalid: {reason}")
            }
        }
    }
}

impl std::error::Error for CommitRejection {}

/// The canonical document and its revision bookkeeping (spec §7.1 l. 484-494).
///
/// # What it owns, and what it does not
///
/// Of §7.1's six fields, [`DocumentRope`] already owns `rope`,
/// `line_ending_policy` and `encoding` (TASK-001a); this type owns `revision`
/// and `saved_revision`. `source_fingerprint` is absent: `ContentFingerprint`
/// is named at l. 488 and defined nowhere in the spec, it appears in none of
/// §8.3's thirteen steps, and it is written only at open (§16.1 step 4,
/// l. 939) and save (§16.2 step 6, l. 959) — both Wave 6. Inventing a hash
/// here would be the silent default §41 l. 3813 forbids.
///
/// # Mutation
///
/// [`DocumentState::commit`] is the only public way to change anything here,
/// and `DocumentRope`'s three mutators stay `pub(crate)` behind it (INV-004,
/// l. 285). One commit advances `revision` by exactly one (INV-005, l. 289).
///
/// # `saved_revision`
///
/// Set to the same value as `revision` at open (§16.1 steps 6-7, l. 941-942)
/// and advanced only by a verified save. This type exposes no way to advance
/// it, because the rule is not `saved_revision = revision`: the annex's save
/// concurrency block (l. 7619-7621) overrides §16.2 step 7 (l. 960) and sets
/// it to the revision the *snapshot* was taken at, which can be several
/// commits behind by the time the write verifies. The setter belongs with the
/// save path that knows that number (Wave 6, F-002).
#[derive(Debug)]
pub struct DocumentState {
    rope: DocumentRope,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: History,
    instance_id: publication_prepare::DocumentInstanceId,
    generation: u64,
    commit_log: commit_log::CommitLog,
    publication_epoch: u64,
    workspace_id: Option<WorkspaceId>,
}

// Insert after `DocumentState` struct definition (replaces `#[derive(Clone, Default, PartialEq, Eq)]`).

impl Clone for DocumentState {
    fn clone(&self) -> Self {
        Self {
            rope: self.rope.clone(),
            revision: self.revision,
            saved_revision: self.saved_revision,
            history: self.history.clone(),
            instance_id: publication_prepare::DocumentInstanceId::fresh(),
            generation: commit_log::next_generation(),
            commit_log: commit_log::CommitLog::new(),
            publication_epoch: self.publication_epoch,
            workspace_id: self.workspace_id.clone(),
        }
    }
}

impl PartialEq for DocumentState {
    fn eq(&self, other: &Self) -> bool {
        self.rope == other.rope
            && self.revision == other.revision
            && self.saved_revision == other.saved_revision
            && self.history == other.history
            && self.publication_epoch == other.publication_epoch
            && self.workspace_id == other.workspace_id
    }
}

impl Eq for DocumentState {}

impl Default for DocumentState {
    fn default() -> Self {
        Self::new(DocumentRope::default())
    }
}

// Insert after `document_state_identity.snippet.rs` impls (test-only accessors).

#[cfg(test)]
impl DocumentState {
    pub(crate) fn test_publication_epoch(&self) -> u64 {
        self.publication_epoch
    }

    pub(crate) fn test_set_publication_epoch(&mut self, epoch: u64) {
        self.publication_epoch = epoch;
    }
}

impl DocumentState {
    /// Opens `rope` as the canonical document at revision zero (§16.1 steps
    /// 5-7, l. 940-942).
    #[must_use]
    pub fn new(rope: DocumentRope) -> Self {
        Self {
            rope,
            revision: BufferRevision::INITIAL,
            saved_revision: BufferRevision::INITIAL,
            history: History::default(),
            instance_id: publication_prepare::DocumentInstanceId::fresh(),
            generation: commit_log::next_generation(),
            commit_log: commit_log::CommitLog::new(),
            publication_epoch: 0,
            workspace_id: None,
        }
    }

    /// Process-unique monotonic generation counter for this document lifetime.
    ///
    /// Advances on every new [`DocumentState`], clone, in-place
    /// [`DocumentState::reload`], and [`DocumentState::restore_recovery`].
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Enables or disables commit-time recording for this document.
    ///
    /// Off by default (zero allocation). Disabling clears any queued records.
    pub fn set_commit_recording(&mut self, on: bool) {
        self.commit_log.set_recording(on);
    }

    /// Drains all commit records recorded since the previous call.
    pub fn take_commit_records(&mut self) -> CommitRecords {
        self.commit_log.take(self.generation)
    }

    /// Binds (or clears) the workspace identity every later commit carries.
    pub fn set_workspace_id(&mut self, workspace_id: Option<WorkspaceId>) {
        self.workspace_id = workspace_id;
    }

    /// The workspace identity commits currently carry, if any.
    pub const fn workspace_id(&self) -> Option<&WorkspaceId> {
        self.workspace_id.as_ref()
    }

    /// The canonical rope. Read-only: see the type's Mutation section.
    pub const fn rope(&self) -> &DocumentRope {
        &self.rope
    }

    /// The current buffer revision.
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// The revision last persisted to disk.
    pub const fn saved_revision(&self) -> BufferRevision {
        self.saved_revision
    }

    /// Whether the in-memory buffer matches the last save (spec l. 494).
    pub fn is_clean(&self) -> bool {
        self.revision == self.saved_revision
    }

    /// Records that `revision` has been persisted (§16.2 step 7, as overridden
    /// by the annex's save-concurrency block, l. 7619-7621).
    ///
    /// **Takes the revision rather than reading `self.revision`**, which is the
    /// whole of the note on this type's `saved_revision` field: the value is
    /// the revision the written *snapshot* was taken at, and editing may have
    /// moved the buffer on since. A setter that read the current revision would
    /// be correct in every synchronous test and wrong the first time a save
    /// overlapped a keystroke.
    ///
    /// # Errors
    ///
    /// [`MarkSavedError`] when `revision` is ahead of the buffer or behind what
    /// is already saved. **Nothing is changed on either refusal.**
    pub fn mark_saved(&mut self, revision: BufferRevision) -> Result<(), MarkSavedError> {
        if revision > self.revision {
            return Err(MarkSavedError::AheadOfBuffer {
                reported: revision,
                current: self.revision,
            });
        }
        if revision < self.saved_revision {
            return Err(MarkSavedError::BehindSaved {
                reported: revision,
                saved: self.saved_revision,
            });
        }
        self.saved_revision = revision;
        Ok(())
    }

    /// Replaces the document source on a clean reload (F-013).
    ///
    /// Advances the revision monotonically and sets `saved_revision` to match
    /// the new revision, keeping the document clean without a conflict.
    pub fn reload(&mut self, new_rope: DocumentRope) -> BufferRevision {
        let next_rev = self.revision.next();
        self.rope = new_rope;
        self.revision = next_rev;
        self.saved_revision = next_rev;
        self.history = History::default();
        self.generation = commit_log::next_generation();
        self.commit_log.reset_records();
        self.publication_epoch = self.publication_epoch.saturating_add(1);
        next_rev
    }

    /// Restores recovered document state from a crash recovery record (F-015).
    ///
    /// Restores the rope and sets the current buffer revision to `recovered_revision`,
    /// while setting `saved_revision` to the baseline disk revision, ensuring the
    /// recovered edits start as dirty unsaved changes without falsely claiming persistence.
    ///
    /// # Errors
    ///
    /// [`RestoreRecoveryError`] when `saved_revision` is above `recovered_revision`
    /// or `recovered_revision` is below the current revision; the document is
    /// left unchanged.
    pub fn restore_recovery(
        &mut self,
        recovered_rope: DocumentRope,
        recovered_revision: BufferRevision,
        saved_revision: BufferRevision,
    ) -> Result<(), RestoreRecoveryError> {
        if saved_revision > recovered_revision {
            return Err(RestoreRecoveryError::SavedAheadOfRecovered {
                saved: saved_revision,
                recovered: recovered_revision,
            });
        }
        if recovered_revision < self.revision {
            return Err(RestoreRecoveryError::RewindsRevision {
                recovered: recovered_revision,
                current: self.revision,
            });
        }
        self.rope = recovered_rope;
        self.revision = recovered_revision;
        self.saved_revision = saved_revision;
        self.history = History::default();
        self.generation = commit_log::next_generation();
        self.commit_log.reset_records();
        self.publication_epoch = self.publication_epoch.saturating_add(1);
        Ok(())
    }

    /// The undo/redo journal (§8.4). Read-only: it is written by
    /// [`DocumentState::commit`] at §8.3 step 11 and moved by
    /// [`DocumentState::undo`] and [`DocumentState::redo`].
    pub const fn history(&self) -> &History {
        &self.history
    }

    fn publication_binding<R: AnchorStore + ?Sized>(
        &self,
        anchors: &R,
    ) -> publication_prepare::PublicationBinding {
        publication_prepare::PublicationBinding::capture(
            self.instance_id.clone(),
            anchors.publication_identity(),
            self.revision,
            self.history.applied().len(),
            self.publication_epoch,
        )
    }

    /// Computes the post-publication epoch without mutating. Fails before any
    /// canonical, anchor, or journal mutation when exhausted.
    fn next_publication_epoch(&self) -> Result<u64, CommitRejection> {
        self.publication_epoch
            .checked_add(1)
            .ok_or(CommitRejection::PublicationEpochExhausted)
    }

    /// Infallible assign after a successful publication boundary.
    fn assign_publication_epoch(&mut self, next: u64) {
        debug_assert_eq!(Some(next), self.publication_epoch.checked_add(1));
        self.publication_epoch = next;
    }

    fn sort_ordered_edits(edits: &mut [(usize, SourceEdit)]) {
        edits.sort_by(|(ia, a), (ib, b)| {
            a.byte_range
                .start
                .cmp(&b.byte_range.start)
                .then(a.byte_range.end.cmp(&b.byte_range.end))
                .then(ia.cmp(ib))
        });
    }

    fn validate_forward_transaction(
        &self,
        transaction: &Transaction,
    ) -> Result<(), CommitRejection> {
        if transaction.base_revision != self.revision {
            return Err(CommitRejection::RevisionConflict {
                expected_revision: transaction.base_revision,
                actual_revision: self.revision,
            });
        }
        if transaction.ops.is_empty() {
            return Err(CommitRejection::EmptyTransaction);
        }
        if transaction.ops.len() > MAX_OPS_PER_TRANSACTION {
            return Err(CommitRejection::TooManyOps {
                count: transaction.ops.len(),
                max: MAX_OPS_PER_TRANSACTION,
            });
        }
        let mut inserted_bytes = 0;
        for op in &transaction.ops {
            inserted_bytes += match op {
                EditOp::InsertText { text, .. } | EditOp::ReplaceRange { text, .. } => text.len(),
                EditOp::TableSetCell { content, .. } => content.len(),
                _ => 0,
            };
        }
        if matches!(transaction.origin, MutationOrigin::Agent { .. })
            && inserted_bytes > MAX_AGENT_TRANSACTION_BYTES
        {
            return Err(CommitRejection::PayloadTooLarge {
                bytes: inserted_bytes,
                limit: MAX_AGENT_TRANSACTION_BYTES,
            });
        }
        Ok(())
    }

    fn compute_sorted_forward_edits<R: AnchorStore + ?Sized>(
        &self,
        transaction: &Transaction,
        anchors: &R,
    ) -> Result<Vec<(usize, SourceEdit)>, CommitRejection> {
        let style = match transaction.origin {
            MutationOrigin::Undo | MutationOrigin::Redo => None,
            _ => Some(self.rope.line_endings().dominant()),
        };
        let mut edits = Vec::with_capacity(transaction.ops.len());
        for (index, op) in transaction.ops.iter().enumerate() {
            let edit = self
                .compute_edit(op, anchors, style)
                .map_err(|reason| CommitRejection::InvalidOperation { index, reason })?;
            edits.push((index, edit));
        }
        Self::sort_ordered_edits(&mut edits);
        for pair in edits.windows(2) {
            let ((first, a), (second, b)) = (&pair[0], &pair[1]);
            if a.byte_range.end > b.byte_range.start {
                return Err(CommitRejection::OverlappingEdits {
                    first: *first,
                    second: *second,
                });
            }
        }
        Ok(edits)
    }

    fn selection_journal_for_forward(
        &self,
        transaction: &Transaction,
        edits: &[(usize, SourceEdit)],
    ) -> Result<HistoryEntrySelection, CommitRejection> {
        if matches!(
            transaction.origin,
            MutationOrigin::Undo | MutationOrigin::Redo
        ) || matches!(
            (
                &transaction.metadata.selection.before,
                &transaction.metadata.selection.after
            ),
            (SelectionMetadata::Absent, SelectionMetadata::Absent)
        ) {
            return Ok(HistoryEntrySelection::default());
        }
        let source_edits_for_selection: Vec<SourceEdit> =
            edits.iter().map(|(_, edit)| edit.clone()).collect();
        let staged =
            history_selection::apply_edits_to_staged_rope(&self.rope, &source_edits_for_selection)
                .map_err(|error| CommitRejection::InvalidOperation {
                    index: 0,
                    reason: OpRejection::BadRange(error),
                })?;
        history_selection::validate_commit_selection_prepublication(
            &transaction.metadata.selection,
            &self.rope,
            &staged,
        )
        .map_err(|reason| CommitRejection::SelectionMetadataInvalid { reason })
    }

    /// Steps 1–3 + scalar selection validation; does not mutate canonical state.
    ///
    /// # Errors
    ///
    /// [`CommitRejection`] when validation fails; canonical state is unchanged.
    pub fn prepare_forward_publication<R: AnchorStore + ?Sized>(
        &self,
        transaction: &Transaction,
        anchors: &R,
    ) -> Result<publication_prepare::PreparedPublication, CommitRejection> {
        fn as_rejection(error: ByteRangeError) -> CommitRejection {
            CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::BadRange(error),
            }
        }
        self.validate_forward_transaction(transaction)?;
        let edits = self.compute_sorted_forward_edits(transaction, anchors)?;
        let selection_journal = self.selection_journal_for_forward(transaction, &edits)?;
        self.next_publication_epoch()?;
        let source_edits: Vec<SourceEdit> = edits.iter().map(|(_, e)| e.clone()).collect();
        let staged = publication_prepare::clone_staged_view(&self.rope, &source_edits)?;
        let before_rope = if edits.len() > 1 {
            Some(self.rope.clone())
        } else {
            None
        };
        let single_edit_points = match edits.as_slice() {
            [(_, edit)] => Some((
                self.rope
                    .point_of(edit.byte_range.start)
                    .map_err(as_rejection)?,
                self.rope
                    .point_of(edit.byte_range.end)
                    .map_err(as_rejection)?,
            )),
            _ => None,
        };
        Ok(publication_prepare::PreparedPublication::new_forward(
            self.publication_binding(anchors),
            edits,
            source_edits,
            staged.before_rope().clone(),
            staged.after_rope().clone(),
            selection_journal,
            transaction.clone(),
            before_rope,
            single_edit_points,
        ))
    }

    /// Prepare undo replay token — no canonical mutation.
    ///
    /// # Errors
    ///
    /// [`CommitRejection::PublicationEpochExhausted`] or other prepare failures.
    pub fn prepare_undo_publication<R: AnchorStore + ?Sized>(
        &self,
        anchors: &R,
    ) -> Result<publication_prepare::PrepareHistoryOutcome, CommitRejection> {
        if !self.history.can_undo() {
            return Ok(publication_prepare::PrepareHistoryOutcome::NothingToDo);
        }
        self.next_publication_epoch()?;
        let index = self.history.applied - 1;
        let entry = &self.history.entries[index];
        let edits = entry.inverse_edits.clone();
        if let Some(range) = publication_prepare::stale_entry_range(&self.rope, &edits) {
            return Ok(publication_prepare::PrepareHistoryOutcome::StaleEntry {
                byte_range: range,
                len_bytes: self.rope.len_bytes(),
            });
        }
        let staged = publication_prepare::clone_staged_view(&self.rope, &edits)?;
        Ok(publication_prepare::PrepareHistoryOutcome::Ready(Box::new(
            publication_prepare::PreparedPublication::new_undo(
                self.publication_binding(anchors),
                index,
                edits,
                staged.before_rope().clone(),
                staged.after_rope().clone(),
                entry.selection_before.clone(),
                entry.forward.id.clone(),
            ),
        )))
    }

    /// Prepare redo replay token — no canonical mutation.
    ///
    /// # Errors
    ///
    /// [`CommitRejection::PublicationEpochExhausted`] or other prepare failures.
    pub fn prepare_redo_publication<R: AnchorStore + ?Sized>(
        &self,
        anchors: &R,
    ) -> Result<publication_prepare::PrepareHistoryOutcome, CommitRejection> {
        if !self.history.can_redo() {
            return Ok(publication_prepare::PrepareHistoryOutcome::NothingToDo);
        }
        self.next_publication_epoch()?;
        let index = self.history.applied;
        let entry = &self.history.entries[index];
        let edits = entry.forward_edits.clone();
        if let Some(range) = publication_prepare::stale_entry_range(&self.rope, &edits) {
            return Ok(publication_prepare::PrepareHistoryOutcome::StaleEntry {
                byte_range: range,
                len_bytes: self.rope.len_bytes(),
            });
        }
        let staged = publication_prepare::clone_staged_view(&self.rope, &edits)?;
        Ok(publication_prepare::PrepareHistoryOutcome::Ready(Box::new(
            publication_prepare::PreparedPublication::new_redo(
                self.publication_binding(anchors),
                index,
                edits,
                staged.before_rope().clone(),
                staged.after_rope().clone(),
                entry.selection_after.clone(),
                entry.forward.id.clone(),
            ),
        )))
    }

    /// Consumes `prepared` — rejects foreign/stale tokens before mutation.
    ///
    /// # Errors
    /// Rejects foreign or stale document/anchor bindings and exhausted epochs
    /// before mutation; propagates validated publication failures.
    pub fn finalize_publication<R: AnchorStore + ?Sized>(
        &mut self,
        prepared: publication_prepare::PreparedPublication,
        anchors: &mut R,
    ) -> Result<publication_prepare::PublicationOutcome, CommitRejection> {
        prepared.verify_against(
            &self.instance_id,
            &anchors.publication_identity(),
            self.revision,
            self.history.applied().len(),
            self.publication_epoch,
        )?;
        let next_epoch = self.next_publication_epoch()?;
        let parts = prepared.into_finalize_parts();
        let record_origin = if self.commit_log.is_recording() {
            match parts.kind {
                publication_prepare::PublicationKind::Forward => parts
                    .forward_transaction
                    .as_ref()
                    .map(|tx| tx.origin.clone()),
                publication_prepare::PublicationKind::UndoReplay { .. } => {
                    Some(MutationOrigin::Undo)
                }
                publication_prepare::PublicationKind::RedoReplay { .. } => {
                    Some(MutationOrigin::Redo)
                }
            }
        } else {
            None
        };
        let outcome = match parts.kind {
            publication_prepare::PublicationKind::Forward => {
                self.finalize_forward_parts(parts, anchors)?
            }
            publication_prepare::PublicationKind::UndoReplay { entry_index } => {
                let outcome = self.finalize_replay_parts(parts, &MutationOrigin::Undo, anchors)?;
                self.history.applied = entry_index;
                outcome
            }
            publication_prepare::PublicationKind::RedoReplay { entry_index } => {
                let outcome = self.finalize_replay_parts(parts, &MutationOrigin::Redo, anchors)?;
                self.history.applied = entry_index + 1;
                outcome
            }
        };
        self.assign_publication_epoch(next_epoch);
        if let Some(origin) = record_origin {
            self.commit_log.record(
                outcome.commit.previous_revision,
                outcome.commit.revision,
                origin,
                outcome.commit.source_edits.clone(),
            );
        }
        Ok(outcome)
    }

    fn finalize_forward_parts<R: AnchorStore + ?Sized>(
        &mut self,
        parts: publication_prepare::PreparedPublicationParts,
        anchors: &mut R,
    ) -> Result<publication_prepare::PublicationOutcome, CommitRejection> {
        fn as_rejection(error: ByteRangeError) -> CommitRejection {
            CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::BadRange(error),
            }
        }
        let transaction = parts
            .forward_transaction
            .expect("forward finalize requires transaction");
        let selection_journal = match parts.restore_plan {
            publication_prepare::HistoryRestorePlan::ForwardAbsent => {
                HistoryEntrySelection::default()
            }
            publication_prepare::HistoryRestorePlan::ForwardJournal(j) => j,
            _ => unreachable!("forward kind requires forward restore plan"),
        };
        let edits = parts.ordered_edits;
        let before_rope = parts.descriptor_before_rope;
        let single_edit_points = parts.single_edit_points;
        let source_edits: Vec<SourceEdit> = parts.source_edits;

        for (_, edit) in edits.iter().rev() {
            let outcome = match (edit.byte_range.is_empty(), edit.inserted.is_empty()) {
                (true, true) => Ok(()),
                (true, false) => self.rope.insert(edit.byte_range.start, &edit.inserted),
                (false, true) => self.rope.remove(edit.byte_range.clone()),
                (false, false) => self.rope.replace(edit.byte_range.clone(), &edit.inserted),
            };
            outcome.map_err(|e| CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::BadRange(e),
            })?;
        }
        let anchor_restoration = anchors.apply_committed_edits_reporting(&source_edits);
        let previous_revision = self.revision;
        self.revision = previous_revision.next();
        if !matches!(
            transaction.origin,
            MutationOrigin::Undo | MutationOrigin::Redo
        ) {
            // Redo-branch compaction — only after epoch reservation succeeded.
            self.history.entries.truncate(self.history.applied);
            self.history.entries.push(HistoryEntry {
                forward: transaction.clone(),
                forward_edits: source_edits.clone(),
                inverse_edits: SourceEdit::inverse_all(&source_edits),
                before_revision: previous_revision,
                after_revision: self.revision,
                anchor_restoration,
                origin: transaction.origin.clone(),
                selection_before: selection_journal.selection_before.clone(),
                selection_after: selection_journal.selection_after.clone(),
            });
            // R6: bound the journal. The redo tail is already truncated, so the
            // oldest entries are all applied and `applied` stays equal to `len()`.
            let excess = self
                .history
                .entries
                .len()
                .saturating_sub(MAX_HISTORY_ENTRIES);
            if excess > 0 {
                self.history.entries.drain(..excess);
            }
            self.history.applied = self.history.entries.len();
        }
        let edit_descriptors = match (&before_rope, single_edit_points) {
            (Some(before), _) => EditDescriptor::for_commit(before, &self.rope, &source_edits)
                .map_err(as_rejection)?,
            (None, Some((start_position, old_end_position))) => {
                let edit = &source_edits[0];
                let new_end_byte = edit.byte_range.start + edit.inserted.len();
                vec![EditDescriptor {
                    start_byte: edit.byte_range.start,
                    old_end_byte: edit.byte_range.end,
                    new_end_byte,
                    start_position,
                    old_end_position,
                    new_end_position: self.rope.point_of(new_end_byte).map_err(as_rejection)?,
                }]
            }
            (None, None) => Vec::new(),
        };
        Ok(publication_prepare::PublicationOutcome {
            commit: CommitResult {
                transaction_id: transaction.id.clone(),
                previous_revision,
                revision: self.revision,
                source_edits: edits.into_iter().map(|(_, edit)| edit).collect(),
                edit_descriptors,
                workspace_id: self.workspace_id.clone(),
            },
            restored_selection: SelectionRestore::Absent,
        })
    }

    fn finalize_replay_parts<R: AnchorStore + ?Sized>(
        &mut self,
        parts: publication_prepare::PreparedPublicationParts,
        origin: &MutationOrigin,
        anchors: &mut R,
    ) -> Result<publication_prepare::PublicationOutcome, CommitRejection> {
        fn as_rejection(error: ByteRangeError) -> CommitRejection {
            CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::BadRange(error),
            }
        }
        let of = parts
            .replay_of
            .expect("replay token carries transaction id");
        let tag = match origin {
            MutationOrigin::Redo => "redo",
            _ => "undo",
        };
        let mut edits: Vec<(usize, SourceEdit)> =
            parts.source_edits.iter().cloned().enumerate().collect();
        Self::sort_ordered_edits(&mut edits);
        let source_edits: Vec<SourceEdit> = edits.iter().map(|(_, e)| e.clone()).collect();
        let before_rope = if edits.len() > 1 {
            Some(self.rope.clone())
        } else {
            None
        };
        let single_edit_points = match edits.as_slice() {
            [(_, edit)] => Some((
                self.rope
                    .point_of(edit.byte_range.start)
                    .map_err(as_rejection)?,
                self.rope
                    .point_of(edit.byte_range.end)
                    .map_err(as_rejection)?,
            )),
            _ => None,
        };

        for (_, edit) in edits.iter().rev() {
            let outcome = match (edit.byte_range.is_empty(), edit.inserted.is_empty()) {
                (true, true) => Ok(()),
                (true, false) => self.rope.insert(edit.byte_range.start, &edit.inserted),
                (false, true) => self.rope.remove(edit.byte_range.clone()),
                (false, false) => self.rope.replace(edit.byte_range.clone(), &edit.inserted),
            };
            outcome.map_err(|e| CommitRejection::InvalidOperation {
                index: 0,
                reason: OpRejection::BadRange(e),
            })?;
        }
        let _anchor_restoration = anchors.apply_committed_edits_reporting(&source_edits);
        let previous_revision = self.revision;
        self.revision = previous_revision.next();
        let edit_descriptors = match (&before_rope, single_edit_points) {
            (Some(before), _) => EditDescriptor::for_commit(before, &self.rope, &source_edits)
                .map_err(as_rejection)?,
            (None, Some((start_position, old_end_position))) => {
                let edit = &source_edits[0];
                let new_end_byte = edit.byte_range.start + edit.inserted.len();
                vec![EditDescriptor {
                    start_byte: edit.byte_range.start,
                    old_end_byte: edit.byte_range.end,
                    new_end_byte,
                    start_position,
                    old_end_position,
                    new_end_position: self.rope.point_of(new_end_byte).map_err(as_rejection)?,
                }]
            }
            (None, None) => Vec::new(),
        };
        Ok(publication_prepare::PublicationOutcome {
            commit: CommitResult {
                transaction_id: TransactionId(format!("{}:{tag}", of.0)),
                previous_revision,
                revision: self.revision,
                source_edits: edits.into_iter().map(|(_, edit)| edit).collect(),
                edit_descriptors,
                workspace_id: self.workspace_id.clone(),
            },
            restored_selection: parts.restore_plan.restored_selection_after_finalize(),
        })
    }

    /// Commits one semantic transaction (§8.3 l. 607-623).
    ///
    /// Performs steps 1, 2, 3, 4, 5, 6, **the descriptor half of 7**, 11 and 13
    /// of the thirteen-step contract. Steps 8-10 and 12 belong to Waves 2, 3 and
    /// 6; nothing here stubs them.
    ///
    /// **Step 7 is split, and only half of it is here.** §8.3 step 7 hands the
    /// parser its edit descriptors; EX-002-u1 computes those
    /// ([`CommitResult::edit_descriptors`]) because this is the only place the
    /// before-state exists. The *handing over* — the call into a parser and the
    /// reparse that follows — is the next Wave 2 unit's and is not here. Saying
    /// "step 7" unqualified would overclaim in one direction and saying "not step
    /// 7" would understate in the other. Every operation is validated before any is applied (annex
    /// R-002 l. 8381), and the whole set is computed against the document at
    /// `base_revision`, so no observer sees a half-applied transaction
    /// (l. 623).
    ///
    /// # `origin` changes what this function does
    ///
    /// Two behaviours key off `transaction.origin`, and both exist for
    /// [`DocumentState::undo`] and [`DocumentState::redo`], the only intended
    /// producers of [`MutationOrigin::Undo`] and [`MutationOrigin::Redo`]:
    ///
    /// - inserted text is **not** line-ending normalised, because an inverse
    ///   restores bytes the document previously held (OQ-u13-5);
    /// - **no journal entry is appended** at step 11, and the redo branch is
    ///   not cleared — an undo commit must not itself become undoable.
    ///
    /// `origin` is caller-supplied, so a hand-built transaction carrying either
    /// value silently gets both. **That is a misuse, not an extension point:**
    /// such a commit mutates the document and is not undoable. Nothing rejects
    /// it today — making the two origins un-forgeable would need an internal
    /// flag this path does not have, which is a design decision rather than a
    /// comment — so the consequence is *pinned by a test*,
    /// `pins_behaviour_a_hand_built_undo_origin_is_not_journalled`, rather than
    /// prevented. A `debug_assert` cannot help here: it could not tell an
    /// internal call from an external one without that same flag.
    ///
    /// # Errors
    ///
    /// [`CommitRejection`]. In every case the rope is byte-identical and the
    /// revision unchanged (ADR-004 Decision point 7).
    #[allow(clippy::too_many_lines)]
    pub fn commit<R: AnchorStore + ?Sized>(
        &mut self,
        transaction: &Transaction,
        anchors: &mut R,
    ) -> Result<CommitResult, CommitRejection> {
        let prepared = self.prepare_forward_publication(transaction, anchors)?;
        self.finalize_publication(prepared, anchors)
            .map(|outcome| outcome.commit)
    }

    /// Undoes the most recent entry in the journal by committing its stored
    /// inverse (§8.4 l. 627-636).
    ///
    /// Undo is a **new commit**, not a rewind: it goes through
    /// [`DocumentState::commit`] with [`MutationOrigin::Undo`], and the revision
    /// goes **up** (§8.4 l. 634, "Undo and redo are new commits. Revisions never
    /// decrement."). There is no second path that mutates the rope.
    ///
    /// # Errors
    ///
    /// [`CommitRejection`], exactly as [`DocumentState::commit`] would report
    /// it. An empty history and a stale entry are *not* errors: they are
    /// [`HistoryOutcome::NothingToDo`] and [`HistoryOutcome::StaleEntry`].
    pub fn undo<R: AnchorStore + ?Sized>(
        &mut self,
        anchors: &mut R,
    ) -> Result<HistoryOutcome, CommitRejection> {
        match self.prepare_undo_publication(anchors)? {
            publication_prepare::PrepareHistoryOutcome::NothingToDo => {
                Ok(HistoryOutcome::NothingToDo)
            }
            publication_prepare::PrepareHistoryOutcome::StaleEntry {
                byte_range,
                len_bytes,
            } => Ok(HistoryOutcome::StaleEntry {
                byte_range,
                len_bytes,
            }),
            publication_prepare::PrepareHistoryOutcome::Ready(prepared) => {
                let outcome = self.finalize_publication(*prepared, anchors)?;
                Ok(HistoryOutcome::Committed {
                    result: outcome.commit,
                    restored_selection: outcome.restored_selection,
                })
            }
        }
    }

    /// Redoes the most recently undone entry by committing the edits it
    /// originally applied (§8.4 l. 627-636).
    ///
    /// Symmetric with [`DocumentState::undo`]: a new commit, origin
    /// [`MutationOrigin::Redo`], revision up. It replays the entry's
    /// `forward_edits` — the bytes that actually landed — and never re-derives
    /// them from `Transaction::ops`, which is the caller's request and may
    /// differ from what was committed.
    ///
    /// # Errors
    ///
    /// [`CommitRejection`], as [`DocumentState::commit`] reports it.
    pub fn redo<R: AnchorStore + ?Sized>(
        &mut self,
        anchors: &mut R,
    ) -> Result<HistoryOutcome, CommitRejection> {
        match self.prepare_redo_publication(anchors)? {
            publication_prepare::PrepareHistoryOutcome::NothingToDo => {
                Ok(HistoryOutcome::NothingToDo)
            }
            publication_prepare::PrepareHistoryOutcome::StaleEntry {
                byte_range,
                len_bytes,
            } => Ok(HistoryOutcome::StaleEntry {
                byte_range,
                len_bytes,
            }),
            publication_prepare::PrepareHistoryOutcome::Ready(prepared) => {
                let outcome = self.finalize_publication(*prepared, anchors)?;
                Ok(HistoryOutcome::Committed {
                    result: outcome.commit,
                    restored_selection: outcome.restored_selection,
                })
            }
        }
    }

    /// Validates one operation's references and computes its source edit
    /// (§8.3 steps 2 and 3). Reads `self`; never mutates.
    ///
    /// `style` is the line-ending style inserted text is rewritten to, or `None`
    /// to insert the caller's bytes verbatim. `None` is the inverse path: see
    /// the comment at its call site in [`DocumentState::commit`].
    fn compute_edit<R: AnchorResolver + ?Sized>(
        &self,
        op: &EditOp,
        anchors: &R,
        style: Option<LineEnding>,
    ) -> Result<SourceEdit, OpRejection> {
        match op {
            EditOp::InsertText { at, text } => {
                let offset = offset_of(&at.anchor_id, anchors)?;
                if !self.rope.is_char_boundary(offset) {
                    return Err(OpRejection::BadRange(ByteRangeError {
                        offset,
                        len_bytes: self.rope.len_bytes(),
                    }));
                }
                Ok(SourceEdit {
                    byte_range: offset..offset,
                    removed: String::new(),
                    inserted: apply_style(text, style),
                })
            }
            EditOp::DeleteRange { range } => self.range_edit(range, String::new(), anchors),
            EditOp::ReplaceRange { range, text } => {
                self.range_edit(range, apply_style(text, style), anchors)
            }
            EditOp::SetBlockKind { .. }
            | EditOp::InsertBlock { .. }
            | EditOp::DeleteBlock { .. }
            | EditOp::TableInsertRow { .. }
            | EditOp::TableDeleteRow { .. }
            | EditOp::TableInsertColumn { .. }
            | EditOp::TableDeleteColumn { .. }
            | EditOp::TableSetCell { .. } => {
                Err(OpRejection::UnsupportedOperation { op: op_name(op) })
            }
        }
    }

    /// Shared body of `DeleteRange` and `ReplaceRange`: resolve both ends,
    /// then read the text the edit removes.
    fn range_edit<R: AnchorResolver + ?Sized>(
        &self,
        range: &AnchorRange,
        inserted: String,
        anchors: &R,
    ) -> Result<SourceEdit, OpRejection> {
        let start = offset_of(&range.start.anchor_id, anchors)?;
        let end = offset_of(&range.end.anchor_id, anchors)?;
        if start > end {
            return Err(OpRejection::BadRange(ByteRangeError {
                offset: start,
                len_bytes: self.rope.len_bytes(),
            }));
        }
        let removed = self
            .rope
            .slice_to_string(start..end)
            .map_err(OpRejection::BadRange)?;
        Ok(SourceEdit {
            byte_range: start..end,
            removed,
            inserted,
        })
    }
}

/// Rewrites `text`'s terminators to `style`, or copies it verbatim when there
/// is no style to apply. See [`normalise_inserted_line_endings`] and the
/// inverse-path comment in [`DocumentState::commit`].
fn apply_style(text: &str, style: Option<LineEnding>) -> String {
    match style {
        Some(style) => normalise_inserted_line_endings(text, style),
        None => text.to_owned(),
    }
}

#[cfg(test)]
const EPHEMERAL_ANCHOR_PREFIX: &str = "__editxr.ephemeral.";

/// Resolves one anchor to a byte offset, rejecting the two positions Wave 1
/// cannot honour: an id that is not live (annex l. 8359), and a block-relative
/// position (spec §7.2 l. 509-513, l. 516, Wave 2).
///
/// A free function rather than a method because it never reads the document:
/// bounds and `char`-boundary checking happen at the call site, against the
/// rope.
fn offset_of<R: AnchorResolver + ?Sized>(
    anchor_id: &AnchorId,
    anchors: &R,
) -> Result<usize, OpRejection> {
    match anchors.resolve(anchor_id) {
        None => Err(OpRejection::UnknownAnchor {
            anchor_id: anchor_id.clone(),
        }),
        Some(LogicalPosition::BlockRelative { .. }) => Err(OpRejection::BlockRelativePosition {
            anchor_id: anchor_id.clone(),
        }),
        Some(LogicalPosition::ByteOffset(offset)) => Ok(offset),
    }
}

/// The wire `op` name of an `EditOp` variant (annex R-002 l. 8365-8375).
const fn op_name(op: &EditOp) -> &'static str {
    match op {
        EditOp::InsertText { .. } => "insert_text",
        EditOp::DeleteRange { .. } => "delete_range",
        EditOp::ReplaceRange { .. } => "replace_range",
        EditOp::SetBlockKind { .. } => "set_block_kind",
        EditOp::InsertBlock { .. } => "insert_block",
        EditOp::DeleteBlock { .. } => "delete_block",
        EditOp::TableInsertRow { .. } => "table_insert_row",
        EditOp::TableDeleteRow { .. } => "table_delete_row",
        EditOp::TableInsertColumn { .. } => "table_insert_column",
        EditOp::TableDeleteColumn { .. } => "table_delete_column",
        EditOp::TableSetCell { .. } => "table_set_cell",
    }
}

#[cfg(test)]
mod rope_tests;

#[cfg(test)]
mod anchor_tests;

#[cfg(test)]
mod commit_tests;

#[cfg(test)]
mod descriptor_tests;

#[cfg(test)]
mod saved_revision_tests;

#[cfg(test)]
mod history_tests;

#[cfg(test)]
mod history_selection_metadata_tests;

#[cfg(test)]
mod publication_prepare_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_is_monotonic() {
        let r0 = BufferRevision::INITIAL;
        let r1 = r0.next();
        let r2 = r1.next();
        assert!(r0 < r1 && r1 < r2);
        assert_eq!(r2.get(), 2);
        assert_eq!(r2.to_string(), "r2");
    }

    #[test]
    fn transaction_carries_base_revision() {
        let tx = Transaction {
            id: TransactionId("tx-1".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: BufferRevision::INITIAL,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("a1".into()),
                    affinity: Affinity::After,
                },
                text: "x".into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        assert_eq!(tx.base_revision, BufferRevision::INITIAL);
        assert!(tx.ops.len() <= MAX_OPS_PER_TRANSACTION);
    }
}
