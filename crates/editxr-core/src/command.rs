//! Commands emitted by event producers (spec §6.1).

use std::path::PathBuf;
use std::time::Instant;

use editxr_document::{Anchor, AnchorTable, BufferRevision, ClientId, DocumentRope, Transaction};
use editxr_projection::selection_worker::{RepairCompletion, RepairFailure};

use crate::state::{DiskIdentity, DocumentKey, EffectId, PathKey, SourceTarget, UserIntentId};

/// The observed IO step. This does not assert that a failed save was durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskIoStage {
    /// Process-local path lease could not be acquired.
    PathLease,
    /// The immutable rope could not be serialized for hashing.
    SnapshotSerialization,
    /// The target could not be observed before any write attempt.
    BeforeWriteObservation,
    /// Observed target identity differs from the recorded identity.
    ExpectedIdentity,
    /// Safe-save rejected or could not check the target before replacement.
    SavePreReplaceCheck,
    /// Safe-save failed while creating its temporary file.
    SaveTempCreate,
    /// Safe-save failed while writing the temporary file.
    SaveTempWrite,
    /// Safe-save failed while flushing the temporary file.
    SaveTempFlush,
    /// Safe-save failed while syncing the temporary file.
    SaveTempSync,
    /// Safe-save failed while copying file permissions.
    SavePermissionCopy,
    /// Safe-save reported a replacement failure; the target is uncertain.
    SaveReplace,
    /// Safe-save could not read metadata after the replacement step.
    SavePostReplaceRead,
    /// Safe-save error lost its operation or used an unknown operation.
    SaveUnknown,
    /// Fresh post-write content or metadata observation failed.
    PostWriteObservation,
    /// An identified identity read failed or disagreed with saved identity.
    IdentityRead,
}

/// Typed classification of a disk I/O failure (F-044). Producers choose the
/// kind from the OS error; it is never derived from message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskIoFailureKind {
    /// General or unclassified failure.
    Other,
    /// The path was not found on one observation. Recoverable: the reducer
    /// asks for reconciliation and does not detach.
    NotFound,
    /// The path stayed absent across the caller's debounce window. Only this
    /// kind detaches the document from its path.
    ConfirmedAbsent,
}

/// Bounded diagnostic carried without erasing the failed IO step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIoFailure {
    /// Operation that produced the negative result.
    pub stage: DiskIoStage,
    /// Human diagnostic, limited to 512 Unicode scalar values.
    pub message: String,
    /// Typed classification (F-044); `new` always yields `Other`.
    pub kind: DiskIoFailureKind,
}

impl DiskIoFailure {
    /// Construct a bounded diagnostic without changing its operation stage.
    #[must_use]
    pub fn new(stage: DiskIoStage, message: impl AsRef<str>) -> Self {
        Self::with_kind(stage, DiskIoFailureKind::Other, message)
    }

    /// Construct a bounded diagnostic with an explicit typed kind.
    #[must_use]
    pub fn with_kind(
        stage: DiskIoStage,
        kind: DiskIoFailureKind,
        message: impl AsRef<str>,
    ) -> Self {
        Self {
            stage,
            message: message.as_ref().chars().take(512).collect(),
            kind,
        }
    }

    /// Construct from an OS error, classifying by `std::io::ErrorKind` only.
    #[must_use]
    pub fn from_io_error(stage: DiskIoStage, error: &std::io::Error) -> Self {
        let kind = if error.kind() == std::io::ErrorKind::NotFound {
            DiskIoFailureKind::NotFound
        } else {
            DiskIoFailureKind::Other
        };
        Self::with_kind(stage, kind, error.to_string())
    }
}

/// Fully loaded, immutable open result. The reducer installs it atomically.
#[derive(Debug)]
pub struct OpenLoaded {
    /// Identity of the newly opened document lifetime.
    pub document_key: DocumentKey,
    /// Canonical path binding for the open.
    pub path_key: PathKey,
    /// Identity observed while loading the source.
    pub identity: DiskIdentity,
    /// Fully decoded canonical source.
    pub rope: DocumentRope,
    /// Anchors initially bound to the source.
    pub anchors: AnchorTable,
    /// Whether the session was opened in read-only mode.
    pub read_only: bool,
}

/// Everything that can enter the single-writer core.
///
/// Producers MUST NOT mutate editor state directly; they only emit these.
#[derive(Debug)]
pub enum AppCommand {
    /// Install one complete open result; no partially initialized document.
    OpenInstalled(Box<OpenLoaded>),
    /// One semantic transaction, from an agent or from local human input.
    SemanticEdit {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
        /// Semantic transaction to commit against the captured target.
        transaction: Transaction,
        /// Anchors this transaction's operations refer to, installed into
        /// the live table before the transaction is prepared.
        ///
        /// A producer cannot place these itself: [`crate::state::EditorState`]
        /// documents `anchors` as "changed only during reducer commits", and
        /// a production open installs an EMPTY table, because nothing on disk
        /// produces anchors. So an edit that names an anchor must carry it,
        /// or `prepare_forward_publication` rejects the operation and the
        /// edit silently does nothing.
        ///
        /// A `Vec`, not an [`AnchorTable`]: the table exposes no iterator, so
        /// carrying one could only be applied by replacing the live table
        /// wholesale, which would drop anchors the reducer is maintaining.
        /// Empty is the normal case for a producer that refers only to
        /// anchors already installed.
        anchors: Vec<Anchor>,
    },
    /// A human TYPED one character through the per-key path and its
    /// `SemanticEdit` committed; the caret is now at byte `col` of line `row`.
    /// The reducer decides whether that completed an eligible block-start
    /// trigger and, if so, installs the typed-input mode (ADR-037, F-004-EVT-01).
    ///
    /// Sent only by the per-key typing path, never by paste (ADR-036,
    /// F-004-STA-01): provenance is this variant, not transaction-id text.
    /// It edits nothing; at most it replaces the derived typed-trigger mode.
    TypedInputCommitted {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
        /// Caret line after the typed character.
        row: usize,
        /// Caret byte offset within that line after the typed character.
        col: usize,
    },
    /// The caret left the position a typed trigger converted (another row, or
    /// into the marker): drop the typed-input mode so navigation cannot leave
    /// a conversion that reappears later (ADR-037). Edits nothing.
    TypedInputAbandoned {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
    },
    /// Replay one recorded inverse/forward edit as a new commit.
    SemanticUndo {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
    },
    /// Replay the most recently undone forward edit.
    SemanticRedo {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
    },
    /// Capture the current rope and revision for an identified write.
    SaveRequested {
        /// Document and path captured before command enqueue.
        target: SourceTarget,
        /// Monotonic user intent bound to the captured lifetime.
        user_intent_id: UserIntentId,
    },
    /// Human quit intent; dirty documents enter a modal scaffold.
    QuitRequested,
    /// Choice within the dirty-exit scaffold.
    ModalChoice(ModalChoice),
    /// Resolution choice for an active dirty file conflict (F-014).
    ConflictChoice(ConflictChoice),
    /// Startup discovered a valid crash recovery record (F-015-EVT-01).
    RecoveryFound(RecoveryDiscovery),
    /// Startup encountered a corrupt recovery record (F-015-UNW-01).
    RecoveryCorrupted {
        /// Path to corrupt record.
        record_path: PathBuf,
        /// Diagnostic reason.
        reason: String,
    },
    /// Startup encountered an incompatible recovery schema (F-015-STA-01).
    RecoverySchemaIncompatible {
        /// Path to record.
        record_path: PathBuf,
        /// Unrecognized schema version.
        schema_version: u32,
        /// Diagnostic reason.
        reason: String,
    },
    /// User selected an action on the crash recovery modal (F-015).
    RecoveryChoice(RecoveryChoice),
    /// Runtime reports a clean close was aborted before any closed fence.
    CleanCloseAborted {
        /// Document lifetime for which the pre-fence abort was verified.
        document_key: DocumentKey,
    },
    /// User choice within the Save As modal dialog (F-033, F-035).
    SaveAsChoice(SaveAsChoice),
    /// Decoded terminal input.
    Input(InputEvent),
    /// Refresh Git and worktree status (F-016).
    RefreshGit,
    /// Request arriving over IPC/MCP, already schema-validated.
    Rpc(RpcEnvelope),
    /// Advisory filesystem notification (INV-010).
    FileSystem(FsEvent),
    /// Result of a background worker / effect.
    Worker(WorkerResult),
    /// Periodic tick.
    Tick(Instant),
    /// Orderly shutdown request.
    Shutdown(ShutdownReason),
}

/// Terminal input. Wave 4 replaces this with the full key/mouse model
/// (spec §13); Wave 0 only needs an opaque, deterministic shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// A key press, described by its canonical name (e.g. `"ctrl+s"`).
    Key(String),
    /// Mouse interactions (cursor positioning, selection range, viewport scroll)
    Mouse(MouseInput),
    /// One bracketed paste (ADR-036): the whole pasted text, line endings
    /// normalised to LF by the terminal adapter. Never split into key events,
    /// so it is applied as one transaction and never reaches the per-key
    /// insertion path where trigger recognition belongs (F-004-STA-01).
    Paste(String),
    /// Terminal resize to `columns` x `rows`.
    Resize {
        /// Terminal width in cells.
        columns: u16,
        /// Terminal height in cells.
        rows: u16,
    },
}

/// Strict 1:1 map of mouse equivalents for keyboard input (F-049-UBI-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MouseInput {
    /// Single click positioning the cursor
    CursorPosition {
        /// Row position
        row: usize,
        /// Column position
        col: usize,
    },
    /// Drag creating a selection range
    SelectionRange {
        /// Start row
        start_row: usize,
        /// Start col
        start_col: usize,
        /// End row
        end_row: usize,
        /// End col
        end_col: usize,
    },
    /// Viewport scroll
    ViewportScroll {
        /// Number of lines to scroll
        lines: isize,
    },
    /// Right click to open context menu (F-010-EVT-01)
    RightClick {
        /// Row position
        row: usize,
        /// Column position
        col: usize,
    },
    /// Alt+left click: insert an image reference at the clicked line (F-055-EVT-12)
    InsertImage {
        /// Row position (a screen row)
        row: usize,
        /// Column position
        col: usize,
    },
}

/// A validated request from a client. Detailed method enums come from
/// `docs/protocol/` in Wave 7.
#[derive(Debug)]
pub struct RpcEnvelope {
    /// Originating client.
    pub client_id: ClientId,
    /// Request correlation id, echoed on the response effect.
    pub request_id: String,
    /// Request payload.
    pub request: RpcRequest,
}

/// Remaining bounded F-017 queries and source-preserving navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceRead {
    /// Canonical UTF-8 byte range, at most 64 KiB.
    Range {
        /// Inclusive canonical byte offset.
        start: usize,
        /// Exclusive canonical byte offset.
        end: usize,
    },
    /// Whole document, subject to the same 64 KiB limit.
    Source,
    /// Current terminal selection/cursor snapshot.
    Selection,
    /// Current document diagnostics.
    Validate,
    /// Revision-labeled Git resource snapshot.
    GitSnapshot,
    /// Move the cursor to an existing block without editing source.
    FocusBlock(String),
    /// Move the cursor to an existing heading without editing source.
    JumpHeading(String),
}

/// Requests processed by the single-writer reducer or its app host.
#[derive(Debug)]
pub enum RpcRequest {
    /// Ordered barrier for trusted IPC service shutdown; never exits the editor.
    ShutdownService,
    /// Revision/workspace-checked F-017 service operation.
    ServiceRead {
        /// Typed operation admitted by the socket schema and capabilities.
        operation: ServiceRead,
        /// Optional workspace precondition.
        workspace_id: Option<String>,
        /// Optional exact revision precondition.
        expected_revision: Option<BufferRevision>,
    },
    /// `editor_info`.
    EditorInfo,
    /// `document.get_outline`: the headings of the committed document (D2).
    DocumentOutline,
    /// `document.get_block`: one heading block of the committed document.
    DocumentGetBlock {
        /// Stable block id taken from `document.get_outline`.
        block_id: String,
    },
    /// `document.get_neighborhood`: bounded context around a stable block.
    DocumentNeighborhood {
        /// Center block id.
        block_id: String,
        /// Number of adjacent headings on each side.
        radius: usize,
        /// Maximum UTF-8 bytes in returned content.
        byte_budget: usize,
    },
    /// `document.changes_since`: brokerage change metadata from a prior revision.
    DocumentChangesSince {
        /// Revision previously observed by the caller.
        since_revision: BufferRevision,
    },
    /// `git.status`: the git state the reducer already holds (F-016).
    GitStatus,
    /// `document.claim_intent`: advisory, expiring session metadata handled by the host.
    ClaimIntent {
        /// Workspace to which the intent belongs.
        workspace_id: String,
        /// Issued text anchors the agent intends to edit.
        anchor_ids: Vec<String>,
        /// Lifetime in milliseconds, restricted to `1..=60_000` at ingress.
        ttl_ms: u64,
    },
    /// `proposal.submit`: validated transaction retained for human review only.
    SubmitProposal {
        /// Proposed source operations; submitting does not publish them.
        transaction: Box<Transaction>,
        /// Required workspace identity, checked before storage.
        workspace_id: String,
    },
    /// `document_apply_transaction`.
    ApplyTransaction {
        /// Transaction to apply.
        transaction: Box<Transaction>,
        /// Optional workspace identity (spec §18, §19O).
        workspace_id: Option<String>,
        /// Optional expected revision (spec §19O).
        expected_revision: Option<BufferRevision>,
    },
    /// Browser offset edit submitted by `editxr-web` (`F-060-UBI-15`, `F-060-UBI-17`).
    WebOffsetEdit {
        /// Unforgeable session capability minted by `EditorState::enable_web_session`.
        capability: crate::web_capability::WebWriteCapability,
        /// Bound document lifetime; mismatch fails with `1002` (`A-17`).
        expected_document_key: DocumentKey,
        /// Bound document generation; mismatch fails with `1001` (`A-17`).
        expected_generation: u64,
        /// Base revision expected by the browser client; mismatch fails with `1001`.
        base_revision: BufferRevision,
        /// Validated client LF UTF-8 byte changes.
        changes: Vec<crate::client_text::ClientByteChange>,
        /// History label (default `"browser edit"`, `A-14`).
        label: String,
    },
    /// Bounded snapshot read submitted by `editxr-web` (`F-060-EVT-07`, `A-17`).
    WebSnapshot {
        /// Unforgeable session capability minted by `EditorState::enable_web_session`.
        capability: crate::web_capability::WebWriteCapability,
        /// Bound document lifetime; mismatch fails with `1002` (`A-17`).
        expected_document_key: DocumentKey,
        /// Optional generation precondition (`None` on attach/reset, `Some(g)` to guard reload).
        expected_generation: Option<u64>,
    },
    /// Browser `undo`, `redo`, or `save` command (`F-060-EVT-14`..`16`, `A-17`).
    WebCommand {
        /// Unforgeable session capability minted by `EditorState::enable_web_session`.
        capability: crate::web_capability::WebWriteCapability,
        /// Bound document lifetime; mismatch fails with `1002` (`A-17`).
        expected_document_key: DocumentKey,
        /// Bound document generation; mismatch fails with `1001` (`A-17`).
        expected_generation: u64,
        /// Base revision expected by the browser client; mismatch fails with `1001`.
        base_revision: BufferRevision,
        /// Command to run.
        name: WebCommandName,
    },
}

/// Commands executable by a browser session over `/ws` (`F-060-EVT-14`..`16`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebCommandName {
    /// Run the editor's Undo command.
    Undo,
    /// Run the editor's Redo command.
    Redo,
    /// Run the editor's Save command.
    Save,
}

impl RpcRequest {
    /// Helper constructor for `ApplyTransaction` without explicit workspace or expected revision.
    #[must_use]
    pub fn apply_tx(transaction: Transaction) -> Self {
        Self::ApplyTransaction {
            transaction: Box::new(transaction),
            workspace_id: None,
            expected_revision: None,
        }
    }

    /// Helper constructor for `ApplyTransaction` in a specified workspace.
    #[must_use]
    pub fn apply_tx_in_workspace(
        transaction: Transaction,
        workspace_id: impl Into<String>,
    ) -> Self {
        Self::ApplyTransaction {
            transaction: Box::new(transaction),
            workspace_id: Some(workspace_id.into()),
            expected_revision: None,
        }
    }
}

/// Advisory filesystem events. The reducer decides what they mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsEvent {
    /// The watched path changed on disk.
    Modified(PathBuf),
    /// The watched path was removed or renamed away.
    Removed(PathBuf),
}

/// Result of an effect executed outside the reducer.
#[derive(Debug)]
pub enum WorkerResult {
    /// Production selection worker completed one accepted source proposal.
    SelectionRepaired {
        /// Captured document/path lifetime, independent of the job numbers.
        target: SourceTarget,
        /// Typed success or prepublication failure.
        result: Result<RepairCompletion, RepairFailure>,
    },
    /// Fresh identity observation for the current path.
    DiskIdentityRead {
        /// Document lifetime of the observation.
        document_key: DocumentKey,
        /// Canonical path binding observed.
        path_key: PathKey,
        /// Matching read effect.
        effect_id: EffectId,
        /// Identity or read failure.
        result: Result<DiskIdentity, DiskIoFailure>,
    },
    /// A file read completed.
    FileRead {
        /// Path that was read.
        path: PathBuf,
        /// Contents, or an error message.
        result: Result<String, String>,
    },
    /// A file write completed.
    FileWritten {
        /// Document lifetime captured by the write.
        document_key: DocumentKey,
        /// Canonical path binding captured by the write.
        path_key: PathKey,
        /// Matching write effect.
        effect_id: EffectId,
        /// Revision of the serialized snapshot.
        snapshot_revision: BufferRevision,
        /// Whether and how the path was written.
        outcome: WriteOutcome,
    },
    /// A bounded optional graphics payload read completed for this document
    /// lifetime. The large byte lease stays in the app adapter, not reducer state.
    GraphicsReadCompleted {
        /// Captured document lifetime; stale completions are rejected.
        document_key: DocumentKey,
        /// App-local identity of the image request.
        request_id: u64,
    },
    /// Git metadata inspection completed (F-016).
    GitRefreshed {
        /// Observed git state.
        state: Box<crate::state::GitState>,
    },
    /// Git metadata query failed or timed out non-fatally (F-016-UNW-01).
    GitQueryFailed {
        /// Diagnostic reason.
        reason: String,
    },
}

/// Safe-save executor outcome. A possible write requires reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The safe-save worker proves no target replacement occurred.
    NotWritten(DiskIoFailure),
    /// The worker verified the replacement and its new identity.
    VerifiedWritten(DiskIdentity),
    /// The target may have changed and needs a disk read.
    PossiblyWritten(DiskIoFailure),
}

/// Routing hooks only; detailed P1/P2 admission awaits the modal decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalChoice {
    /// Save the latest revision and request close.
    SaveAndExit,
    /// Request a second destructive confirmation.
    Discard,
    /// Confirm discard; recovery owns finalization.
    ConfirmDiscard,
    /// Cancel the dirty-exit modal.
    Cancel,
}

/// User resolution choice for an active dirty file conflict (F-014).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictChoice {
    /// Keep the dirty local version without asserting disk reconciliation (K).
    Keep,
    /// Request a non-mutating diff view while retaining modal ownership (D).
    ViewDiff,
    /// Overwrite the disk file with the local dirty buffer content (O).
    Overwrite,
    /// Discard local changes and reload from disk (R).
    Reload,
    /// Save the local dirty buffer to an alternate copy path (S).
    SaveAsCopy(PathBuf),
    /// Cancel / dismiss the modal without resolving conflict.
    Cancel,
}

/// User resolution choice for Save As modal dialog (F-033, F-035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveAsChoice {
    /// Confirm destination path and proceed to write.
    Confirm(PathBuf),
    /// Cancel Save As and return to editing.
    Cancel,
}

/// User choices for resolving crash recovery (F-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryChoice {
    /// Restore unsaved edits from recovery record.
    Recover,
    /// Discard recovery record and open clean disk content.
    Discard,
    /// Inspect diff between disk content and recovery content.
    ViewDiff,
}

/// Recovery record metadata payload passed on startup discovery (F-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryDiscovery {
    /// Location of the recovery record file.
    pub record_path: PathBuf,
    /// Target document path.
    pub canonical_path: PathBuf,
    /// Buffer revision when record was captured.
    pub recovered_revision: editxr_document::BufferRevision,
    /// Base disk identity at snapshot time.
    pub base_disk_identity: crate::state::DiskIdentity,
    /// Current disk identity observed at startup.
    pub current_disk_identity: Option<crate::state::DiskIdentity>,
    /// Recovered text content.
    pub recovered_content: String,
    /// Current disk content (if available) for diffing.
    pub disk_content: Option<String>,
}

/// Why the application is shutting down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShutdownReason {
    /// User asked to quit.
    UserRequest,
    /// Terminal hangup / signal.
    Signal,
    /// Unrecoverable internal error.
    Fatal(String),
}

/// Half-open canonical UTF-8 byte range (`start..end`) targeted by one cursor
/// or selection in a multi-cursor operation (`R935-MCUR-01`, `R935-MCUR-02`).
///
/// An empty range (`start == end`) represents a point caret at `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CursorByteRange {
    /// Inclusive canonical byte offset.
    pub start: usize,
    /// Exclusive canonical byte offset.
    pub end: usize,
}

impl CursorByteRange {
    /// Construct a half-open byte range `start..end`.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Construct a zero-width point caret at `offset`.
    #[must_use]
    pub const fn point(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    /// Whether this range is a point caret (`start == end`).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

/// Typed validation failure for a multi-cursor range set (`R935-MCUR-01..03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiCursorError {
    /// No cursor ranges were supplied.
    EmptyCursors,
    /// A cursor range had `start > end`.
    InvertedRange {
        /// Index in the unnormalized input slice.
        index: usize,
        /// Start byte offset.
        start: usize,
        /// End byte offset.
        end: usize,
    },
    /// A cursor boundary fell past the rope end or inside a UTF-8 scalar.
    InvalidBoundary {
        /// Index in the unnormalized input slice.
        index: usize,
        /// Offending byte offset.
        offset: usize,
        /// Total byte length of the document rope.
        len_bytes: usize,
    },
}

impl std::fmt::Display for MultiCursorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyCursors => f.write_str("multi-cursor operation requires at least one cursor"),
            Self::InvertedRange { index, start, end } => {
                write!(
                    f,
                    "cursor range {index} has inverted byte offsets ({start}..{end})"
                )
            }
            Self::InvalidBoundary {
                index,
                offset,
                len_bytes,
            } => write!(
                f,
                "cursor range {index} offset {offset} is not a valid UTF-8 boundary (len {len_bytes})"
            ),
        }
    }
}

impl std::error::Error for MultiCursorError {}
