//! Single-writer state for the first semantic reducer unit (ADR-003).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_document::{
    AnchorId, AnchorTable, BufferRevision, PreparedPublication, SelectionMetadata,
    SelectionMetadataPair, SelectionRestore,
};
use editxr_projection::selection_worker::{RepairError, RepairJobKey};

use crate::command::DiskIoFailure;

pub use editxr_document::DocumentState;

/// A non-applied, session-only transaction captured for human review (F-026).
#[derive(Debug, Clone)]
pub struct PendingAgentProposal {
    /// Monotonic proposal identity within one editor state.
    pub id: u64,
    /// Connection identity supplied by the listener, not by request params.
    pub author: editxr_document::ClientId,
    /// Workspace identity captured at submission.
    pub workspace_id: String,
    /// Installed document lifetime captured at submission.
    pub document_key: DocumentKey,
    /// Path binding captured at submission, including untitled documents.
    pub path_key: Option<PathKey>,
    /// Proposed operations and their base revision. No prepared publication is retained.
    pub transaction: editxr_document::Transaction,
}

/// A buffer lifetime, distinct even when a path is reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocumentKey {
    /// Stable identity of one editor process.
    pub editor_instance_id: u128,
    /// Monotonic document open generation.
    pub open_generation: u64,
}

/// A canonical file path and its binding generation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PathKey {
    /// Canonical filesystem path.
    pub canonical_path: PathBuf,
    /// Monotonic binding generation for that path.
    pub path_generation: u64,
}

/// Source target captured by the producer before command enqueue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTarget {
    /// Captured document lifetime.
    pub document_key: DocumentKey,
    /// Captured canonical path binding.
    pub path_key: PathKey,
}

impl SourceTarget {
    /// Captures a pathless new document without installing a false disk path
    /// in the editor state. Generation zero is reserved for this target only.
    #[must_use]
    pub fn untitled(document_key: DocumentKey) -> Self {
        Self {
            document_key,
            path_key: PathKey {
                canonical_path: PathBuf::new(),
                path_generation: 0,
            },
        }
    }

    /// Captures a detached document lifetime (F-044): the file was deleted
    /// externally but the buffer lives on. The empty path with the reserved
    /// maximum generation can never equal a real `PathKey`.
    #[must_use]
    pub fn detached(document_key: DocumentKey) -> Self {
        Self {
            document_key,
            path_key: PathKey {
                canonical_path: PathBuf::new(),
                path_generation: u64::MAX,
            },
        }
    }

    /// Whether this target denotes a detached document lifetime (F-044).
    #[must_use]
    pub fn is_detached(&self) -> bool {
        self.path_key.path_generation == u64::MAX
            && self.path_key.canonical_path.as_os_str().is_empty()
    }

    /// Whether this target denotes the pathless lifetime of a new document.
    #[must_use]
    pub fn is_untitled(&self) -> bool {
        self.path_key.path_generation == 0 && self.path_key.canonical_path.as_os_str().is_empty()
    }
}

/// Save intent belongs to one open lifetime and has a nonzero sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserIntentId {
    /// Open lifetime that created this user intent.
    pub document_key: DocumentKey,
    /// Nonzero, increasing sequence within that lifetime.
    pub sequence: u64,
}

/// Signed nanoseconds since the Unix epoch. Negative values are before it.
/// This value does not use zero as a stand-in for unavailable metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SignedUnixTime {
    /// Exact signed offset from the Unix epoch in nanoseconds.
    pub unix_nanoseconds: i128,
}

impl SignedUnixTime {
    /// Converts an observed system timestamp without losing pre-epoch sign.
    #[must_use]
    pub fn from_system_time(value: SystemTime) -> Self {
        const NANOS_PER_SECOND: i128 = 1_000_000_000;
        match value.duration_since(UNIX_EPOCH) {
            Ok(duration) => Self {
                unix_nanoseconds: i128::from(duration.as_secs()) * NANOS_PER_SECOND
                    + i128::from(duration.subsec_nanos()),
            },
            Err(error) => {
                let duration = error.duration();
                Self {
                    unix_nanoseconds: -(i128::from(duration.as_secs()) * NANOS_PER_SECOND
                        + i128::from(duration.subsec_nanos())),
                }
            }
        }
    }
}

/// Copied on-disk identity. Optional values retain measurement availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskIdentity {
    /// Persisted byte length.
    pub len: u64,
    /// Modification timestamp when available.
    pub modified: Option<SignedUnixTime>,
    /// Unix device and inode when available.
    pub unix_ids: Option<(u64, u64)>,
    /// Digest of the complete persisted bytes.
    pub content_sha256: Option<[u8; 32]>,
}

/// Issued only by this reducer for one document lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectId {
    /// Editor process that issued the effect.
    pub editor_instance_id: u128,
    /// Open generation that issued the effect.
    pub open_generation: u64,
    /// Monotonic effect counter within the open generation.
    pub effect_sequence: u64,
}

/// The sole active write, identified by all four completion keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFlight {
    /// Captured document lifetime.
    pub document_key: DocumentKey,
    /// Captured path binding.
    pub path_key: PathKey,
    /// Issued write effect.
    pub effect_id: EffectId,
    /// Revision frozen for the write.
    pub snapshot_revision: BufferRevision,
}

/// Undo/redo selection result awaiting the future selection owner's install.
/// It is never silently applied to anchors by this core unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionRestoreIntent {
    /// Document lifetime whose source produced the stored coordinates.
    pub document_key: DocumentKey,
    /// Revision reached by the replay commit.
    pub revision: BufferRevision,
    /// Explicit Absent or stored before/after snapshot from history r6.
    pub restored_selection: SelectionRestore,
}

/// One accepted source command waiting for repair before publication.
#[derive(Debug)]
pub struct SelectionPublicationFlight {
    /// Captured source lifetime and path binding.
    pub target: SourceTarget,
    /// Worker and accepted-head identity.
    pub job: RepairJobKey,
    /// Desired shape and affinities; the worker may move only byte offsets.
    pub requested: SelectionMetadata,
    /// Non-clone document token, retained only by the reducer.
    pub prepared: PreparedPublication,
    /// Forward pair to rebind into both transaction and journal after repair.
    pub forward_pair: Option<SelectionMetadataPair>,
}

/// Dirty-exit substate. Discard has no closing effect in this unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirtyExit {
    /// Waiting for a Save, Discard, or Cancel choice.
    Prompt,
    /// A Save-and-exit write is pending.
    SaveExitPending,
    /// Waiting for explicit destructive confirmation.
    DiscardConfirm,
    /// Confirmed request awaiting recovery-owned finalization.
    DiscardRequested,
}

/// Active dirty file external conflict modal state (F-014).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictModal {
    /// In-memory buffer revision when conflict was detected.
    pub local_revision: BufferRevision,
    /// Verified disk identity observed during external change.
    pub disk_identity: DiskIdentity,
    /// Bound path of the conflicting file.
    pub path_key: PathKey,
}

/// Resolution choice applied to a conflict modal (F-014).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictResolution {
    /// Non-mutating diff-view request; modal remains active.
    DiffViewed,
    /// Local dirty buffer overwrites disk.
    Overwrite,
    /// Local edits discarded, buffer reloads from disk.
    Reload,
    /// Local dirty buffer saved to an alternate copy path.
    SaveAsCopy(std::path::PathBuf),
    /// Modal dismissed without resolving conflict.
    Dismissed,
}

/// Match classification between recovery record and disk state at startup (F-015).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDiskMatch {
    /// Target on disk is byte-identical to base state when recovery was snapshotted.
    DiskUnchanged,
    /// Target on disk has been modified since the recovery record was created.
    DiskChangedSinceCrash,
    /// Target file no longer exists on disk.
    DiskMissing,
}

/// Active startup crash recovery modal dialog (F-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryModal {
    /// Canonical path of the target file.
    pub canonical_path: std::path::PathBuf,
    /// Unsaved buffer revision captured in recovery record.
    pub recovered_revision: BufferRevision,
    /// Comparison against current disk state.
    pub disk_status: RecoveryDiskMatch,
    /// Location of the recovery record file.
    pub record_path: std::path::PathBuf,
    /// Recovered text content.
    pub recovered_content: String,
    /// Original disk content at startup (if available) for diffing.
    pub disk_content: Option<String>,
}

/// Explicit resolution of the recovery decision prompt (F-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryResolution {
    /// Buffer restored from recovery record with recovered revision.
    Recovered(BufferRevision),
    /// Recovery record discarded, keeping clean disk content.
    Discarded,
    /// Content diff viewed between disk and recovery record.
    DiffViewed,
    /// Diagnostic emitted for corrupted or incompatible record.
    DiagnosticHandled,
}

/// Active Save-As modal dialog when saving an untitled document or choosing new path (F-033, F-035).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveAsModal {
    /// Proposed or currently entered destination path.
    pub destination: Option<std::path::PathBuf>,
    /// Whether the modal is open.
    pub is_open: bool,
}

impl Default for SaveAsModal {
    fn default() -> Self {
        Self {
            destination: None,
            is_open: true,
        }
    }
}

impl SaveAsModal {
    /// Creates a new open `SaveAsModal`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Clean close only gates admission; recovery owns the eventual fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPhase {
    /// Normal source admission.
    Editing,
    /// Dirty-exit modal scaffold.
    DirtyExit(DirtyExit),
    /// Source admission closed before a clean-close fence.
    ClosingClean,
}

/// Observable result of the most recent semantic or worker command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreOutcome {
    /// A semantic command committed this revision.
    Committed(BufferRevision),
    /// A worker verified this snapshot revision on disk.
    Saved(BufferRevision),
    /// History had no matching edit to replay.
    NothingToUndoOrRedo,
    /// Stored history no longer fits the canonical source.
    StaleHistory,
    /// A command was refused with a visible reason.
    Rejected(String),
    /// A completion failed identity matching.
    StaleCompletion,
    /// Selection worker failed before any source publication.
    SelectionRepairFailed(RepairError),
    /// A safe-save worker proved the target was not changed.
    SaveNotWritten(DiskIoFailure),
    /// Disk state needs an explicit read and recovery decision.
    ReconcileRequired(DiskIoFailure),
    /// Buffer was reloaded from disk after clean external modification.
    Reloaded(BufferRevision),
    /// A dirty file conflict was detected; conflict modal opened (F-014-EVT-01).
    ConflictDetected {
        /// Current in-memory revision.
        local_revision: BufferRevision,
        /// Verified disk identity observed.
        disk_identity: DiskIdentity,
    },
    /// Conflict modal was resolved with an explicit choice (F-014).
    ConflictResolved(ConflictResolution),
    /// Mutating command rejected because conflict modal is active (F-014-STA-01).
    ConflictModalActive,
    /// Startup found a recovery record and presented the decision prompt (F-015-EVT-01).
    RecoveryPromptPresented(RecoveryDiskMatch),
    /// Crash recovery modal was resolved by user choice (F-015).
    RecoveryResolved(RecoveryResolution),
    /// Diagnostic evidence preserved for corrupted or incompatible recovery record (F-015-STA-01, F-015-UNW-01).
    RecoveryDiagnostic {
        /// Path to the corrupt or incompatible recovery record.
        record_path: std::path::PathBuf,
        /// Human-readable diagnostic description.
        reason: String,
    },
    /// Startup encountered an incompatible recovery schema (F-015-STA-01).
    RecoverySchemaIncompatible {
        /// Path to the incompatible record.
        record_path: std::path::PathBuf,
        /// Unrecognized schema version.
        schema_version: u32,
        /// Diagnostic reason.
        reason: String,
    },
    /// Git and worktree status was refreshed (F-016).
    GitRefreshed(Box<GitState>),
    /// Git query failed or timed out non-fatally (F-016-UNW-01).
    GitQueryFailed(String),
    /// Workspace mismatch error 1002 (spec §19O, error-codes.json).
    WorkspaceMismatch {
        /// Expected workspace ID.
        expected: String,
        /// Received workspace ID.
        actual: String,
    },
    /// Revision conflict error 1001 (spec §19O, error-codes.json).
    RevisionConflict {
        /// Expected revision.
        expected: BufferRevision,
        /// Actual current revision.
        actual: BufferRevision,
    },
    /// Mutating command rejected because recovery modal is active (F-015-STA-01).
    RecoveryModalActive,
    /// Mutation denied because document is in read-only mode (F-042).
    ReadOnlyDenied,
    /// Document path became detached after confirmed external deletion (F-044).
    PathDetached,
    /// Bytes persisted but saved-revision bookkeeping failed.
    BookkeepingFault(String),
}

/// Detailed branch or HEAD state in Git (F-016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHead {
    /// Not in a git repository.
    NoRepo,
    /// Active local branch.
    Branch(String),
    /// Detached HEAD pointing directly to a commit hash.
    Detached {
        /// Commit hash (full or short hex).
        commit: String,
    },
    /// Rebase operation currently in progress.
    Rebasing {
        /// Branch being rebased.
        branch: String,
        /// Current step index (1-based).
        step: u32,
        /// Total steps in rebase.
        total: u32,
    },
}

/// Upstream sync status relative to configured tracking branch (F-016, F-016-STA-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamStatus {
    /// No upstream applicable (e.g. no repo or detached HEAD).
    None,
    /// Active branch has no configured upstream tracking branch (F-016-STA-01).
    /// Must never show false sync status.
    NoUpstream,
    /// Strictly in sync with upstream.
    Synced,
    /// Local branch is ahead of upstream by `n` commits.
    Ahead(u32),
    /// Local branch is behind upstream by `n` commits.
    Behind(u32),
    /// Local branch and upstream have diverged.
    Diverged {
        /// Number of unpushed local commits.
        ahead: u32,
        /// Number of unpulled remote commits.
        behind: u32,
    },
}

/// Status of the active document file in git working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileGitStatus {
    /// Not in git repository or untracked.
    UntrackedOrNoRepo,
    /// Matches committed HEAD version.
    Clean,
    /// Modified relative to committed HEAD version.
    Modified,
    /// Staged in git index.
    Staged,
    /// Merge conflict.
    Conflict,
}

/// Complete Git and worktree status associated with the active document (F-016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitState {
    /// Root path of the repository.
    pub repo_root: Option<PathBuf>,
    /// Root path of the worktree (equals `repo_root` if not linked).
    pub worktree_root: Option<PathBuf>,
    /// Name of the worktree if inside a linked worktree.
    pub worktree_name: Option<String>,
    /// Whether the active document resides in a linked worktree.
    pub is_linked_worktree: bool,
    /// Active branch / detached / rebase head state.
    pub head: GitHead,
    /// Upstream tracking and sync status.
    pub upstream: UpstreamStatus,
    /// Status of the active file in worktree.
    pub file_status: FileGitStatus,
    /// Bound workspace identity.
    pub workspace_id: Option<String>,
}

impl Default for GitState {
    fn default() -> Self {
        Self {
            repo_root: None,
            worktree_root: None,
            worktree_name: None,
            is_linked_worktree: false,
            head: GitHead::NoRepo,
            upstream: UpstreamStatus::None,
            file_status: FileGitStatus::UntrackedOrNoRepo,
            workspace_id: None,
        }
    }
}

impl GitState {
    /// Formats compact status bar representation per F-016 contract:
    /// - Unknown/no-repo is empty string (non-alarming).
    /// - Normal branch shows branch name.
    /// - If in-memory buffer is dirty (`!buffer_is_clean`), shows `*`.
    /// - If no upstream, shows `[no upstream]` and never false sync (F-016-STA-01).
    /// - Detached HEAD shows `@<short_hash>`.
    /// - Rebase shows `rebase <branch> (<step>/<total>)`.
    #[must_use]
    pub fn compact_status(&self, buffer_is_clean: bool) -> String {
        let is_dirty = !buffer_is_clean || self.file_status == FileGitStatus::Modified;
        let dirty_suffix = if is_dirty { "*" } else { "" };
        match &self.head {
            GitHead::NoRepo => String::new(),
            GitHead::Branch(branch) => {
                let upstream_str = match &self.upstream {
                    UpstreamStatus::None => String::new(),
                    UpstreamStatus::NoUpstream => " [no upstream]".to_string(),
                    UpstreamStatus::Synced => " ✓".to_string(),
                    UpstreamStatus::Ahead(n) => format!(" ↑{n}"),
                    UpstreamStatus::Behind(n) => format!(" ↓{n}"),
                    UpstreamStatus::Diverged { ahead, behind } => format!(" ↑{ahead}↓{behind}"),
                };
                format!("{branch}{dirty_suffix}{upstream_str}")
            }
            GitHead::Detached { commit } => {
                let short = if commit.len() > 7 {
                    &commit[..7]
                } else {
                    commit.as_str()
                };
                format!("@{short}{dirty_suffix}")
            }
            GitHead::Rebasing {
                branch,
                step,
                total,
            } => {
                format!("rebase {branch} ({step}/{total}){dirty_suffix}")
            }
        }
    }
}

/// The reducer owns this single canonical document and its source metadata.
/// Distinct booleans represent independent safety gates, not one mode flag.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct EditorState {
    /// Session-only proposals for this open document, bounded to 32 records.
    pub agent_proposals: Vec<PendingAgentProposal>,
    /// Monotonic proposal identity, retained across successful opens.
    pub agent_proposal_sequence: u64,
    /// The sole canonical document state.
    pub document: DocumentState,
    /// Bound once on first successful open; never replaced within this reducer.
    pub editor_instance_id: Option<u128>,
    /// Successful-open high water mark, retained across document replacement.
    pub last_open_generation: u64,
    /// Successful path-binding high water mark, retained across opens.
    pub last_path_generation: u64,
    /// Highest admitted save intent sequence within the current open.
    pub last_save_intent_sequence: u64,
    /// Live semantic anchors, changed only during reducer commits.
    pub anchors: AnchorTable,
    /// IPC-issued anchors in issuance order, bounded separately from editor anchors.
    pub ipc_anchor_ids: VecDeque<AnchorId>,
    /// Installed document lifetime, if any.
    pub document_key: Option<DocumentKey>,
    /// Installed canonical path binding, if any.
    pub path_key: Option<PathKey>,
    /// Last accepted disk identity.
    pub disk_identity: Option<DiskIdentity>,
    /// Revision believed to be on disk, even if `mark_saved` faults.
    pub disk_revision: Option<BufferRevision>,
    /// Whether the current path identity was freshly verified.
    pub path_verified: bool,
    /// Outstanding identity read, if any.
    pub identity_check: Option<EffectId>,
    /// Sole active write.
    pub save_flight: Option<SaveFlight>,
    /// Coalesced request for the latest revision after the active write.
    pub pending_save: bool,
    /// Identified replay selection value for the future UI selection owner.
    pub pending_selection_restore: Option<SelectionRestoreIntent>,
    /// Reducer-owned value selection installed with a committed publication.
    pub installed_selection: SelectionMetadata,
    /// Revision of the installed value selection.
    pub selection_revision: BufferRevision,
    /// One accepted source head retained through worker completion.
    pub selection_publication: Option<SelectionPublicationFlight>,
    /// Monotonic direct/gated source sequence; never reset on reopen.
    pub source_admission_sequence: u64,
    /// Monotonic proposal identity; never reset on reopen.
    pub selection_proposal_sequence: u64,
    /// Blocks writes until recovery reconciles uncertain persistence.
    pub reconcile_required: bool,
    /// Last issued effect number.
    pub effect_sequence: u64,
    /// Exit and source-admission phase.
    pub exit_phase: ExitPhase,
    /// Observable last semantic/worker outcome.
    pub last_outcome: Option<CoreOutcome>,
    /// The workspace identity carried by the most recent published commit
    /// (forward, undo or redo), exactly as `CommitResult::workspace_id`
    /// reported it. `None` before any commit or when none was bound.
    pub last_commit_workspace_id: Option<editxr_document::WorkspaceId>,
    /// Why the last forward transaction failed to prepare, typed so an RPC
    /// answer need not parse a message. Cleared by the RPC apply path only.
    pub last_commit_rejection: Option<editxr_document::CommitRejection>,
    /// Reducer-owned typed-input trigger mode (ADR-037, F-004-EVT-01). Read it
    /// through [`EditorState::active_typed_trigger`], which refuses a mode whose
    /// document lifetime or revision is no longer current.
    pub typed_trigger: Option<crate::input_trigger::TypedTriggerMode>,
    /// Active context menu state if open (F-010).
    pub context_menu: Option<crate::context_menu::ContextMenu>,
    /// Pending disk identity observed during clean reload.
    pub pending_reload_identity: Option<DiskIdentity>,
    /// Active dirty file conflict modal if external change occurred while dirty (F-014).
    pub conflict_modal: Option<ConflictModal>,
    /// Active crash recovery decision modal at startup (F-015).
    pub recovery_modal: Option<RecoveryModal>,
    /// Whether an in-flight reload was explicitly requested to discard dirty local edits (F-014).
    pub reload_discards_dirty: bool,
    /// Active Save As modal dialog if saving untitled or invoked explicitly (F-033, F-035).
    pub save_as_modal: Option<SaveAsModal>,
    /// Terminal geometry snapshot.
    pub terminal: TerminalState,
    /// Git and worktree status (F-016).
    pub git: GitState,
    /// Bound workspace identity (spec §18, §19O).
    pub workspace_id: Option<String>,
    /// Non-user-request shutdown was observed.
    pub shutting_down: bool,
    /// Whether the document was opened in read-only mode (F-042).
    pub read_only: bool,
    /// Whether the document path is detached due to external deletion (F-044).
    pub path_detached: bool,
    /// Canonical path the document was attached to before detachment, kept so
    /// a recreated file can reattach (F-044). Cleared only by a successful
    /// Save As or a reattach.
    pub detached_path: Option<PathBuf>,
    /// A recreate of `detached_path` arrived while it could not be processed
    /// (identity check or save in flight); the app replays it (F-044).
    pub pending_reattach: bool,
    /// Large-document degradation and parser fallback policy (F-048).
    pub degradation: crate::degradation::DocumentDegradationPolicy,
    /// Opaque holder for the active `--web` session capability (`F-060-UBI-40`, `A-05`).
    ///
    /// Manage exclusively through [`EditorState::enable_web_session`],
    /// [`EditorState::disable_web_session`], and [`EditorState::verify_web_capability`].
    pub web_session_capability: crate::web_capability::WebSessionCapabilitySlot,
}

impl EditorState {
    /// The typed-input trigger mode, if it still describes this document.
    ///
    /// A mode is bound to its document lifetime and committed revision, so any
    /// later commit (typing, paste, undo, redo, reload) or a reopen makes it
    /// stale and it reads as absent: no stale mode can leak (ADR-037).
    #[must_use]
    pub fn active_typed_trigger(&self) -> Option<&crate::input_trigger::TypedTriggerMode> {
        self.typed_trigger.as_ref().filter(|mode| {
            self.document_key == Some(mode.document_key)
                && mode.revision == self.document.revision()
        })
    }

    /// Returns whether large-file degradation mode is active (>50 MiB) (F-048).
    #[must_use]
    pub fn is_large_file_mode(&self) -> bool {
        self.degradation.large_file_mode
    }

    /// Returns whether diagram previews are enabled under current degradation policy (F-048).
    #[must_use]
    pub fn are_diagram_previews_enabled(&self) -> bool {
        self.degradation.diagram_previews_enabled
    }

    /// Returns whether full-document MCP reads are enabled under current degradation policy (F-048).
    #[must_use]
    pub fn are_full_mcp_reads_enabled(&self) -> bool {
        self.degradation.full_document_mcp_reads_enabled
    }

    /// Applies file size degradation policy based on observed disk identity byte size (F-048).
    pub fn apply_size_degradation(&mut self, byte_size: u64) {
        self.degradation = crate::degradation::DocumentDegradationPolicy::from_file_size(byte_size);
    }

    /// Whether an external dirty-file conflict modal is active (F-014).
    #[must_use]
    pub fn is_conflict_modal_active(&self) -> bool {
        self.conflict_modal.is_some()
    }

    /// Whether an active crash recovery modal is presenting a decision (F-015).
    #[must_use]
    pub fn is_recovery_modal_active(&self) -> bool {
        self.recovery_modal.is_some()
    }

    /// Whether an active Save As modal is presenting a decision (F-033).
    #[must_use]
    pub fn is_save_as_modal_active(&self) -> bool {
        self.save_as_modal.as_ref().is_some_and(|m| m.is_open)
    }

    /// User-visible status or file path (F-033, F-044).
    #[must_use]
    pub fn status_path(&self) -> &str {
        if self.path_detached {
            return "[Detached]";
        }
        self.path_key
            .as_ref()
            .and_then(|pk| pk.canonical_path.file_name())
            .and_then(|f| f.to_str())
            .unwrap_or("[Untitled]")
    }

    /// Returns the user-visible title/status indicator for the document (F-033, F-042, F-044).
    ///
    /// If read-only mode is active, appends ` [Read-Only]`.
    #[must_use]
    pub fn status_label(&self) -> String {
        let base = self.status_path();
        if self.read_only {
            format!("{base} [Read-Only]")
        } else {
            base.to_string()
        }
    }

    /// Whether the editor is in read-only mode (F-042).
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Sets read-only mode (F-042).
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Detaches the document from its path following external deletion (F-044).
    pub fn detach_path(&mut self) {
        if let Some(key) = self.path_key.take() {
            self.detached_path = Some(key.canonical_path);
        }
        self.path_detached = true;
        self.disk_identity = None;
        self.path_verified = false;
        self.reconcile_required = false;
    }

    /// Whether the document path is currently detached (F-044).
    #[must_use]
    pub fn is_detached(&self) -> bool {
        self.path_detached
    }

    /// Creates a new untitled editor state with initialized document lifetime (F-033).
    #[must_use]
    pub fn new_untitled() -> Self {
        Self {
            editor_instance_id: Some(1),
            last_open_generation: 1,
            document_key: Some(DocumentKey {
                editor_instance_id: 1,
                open_generation: 1,
            }),
            ..Default::default()
        }
    }

    /// Returns the active workspace ID if set.
    #[must_use]
    pub fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }

    /// Sets the active workspace ID.
    pub fn set_workspace_id(&mut self, id: Option<String>) {
        self.workspace_id = id;
    }

    /// Mints and activates a fresh [`WebWriteCapability`](crate::web_capability::WebWriteCapability)
    /// for the live `--web` session (`F-060-UBI-40`, `A-05`).
    pub fn enable_web_session(&mut self) -> crate::web_capability::WebWriteCapability {
        self.web_session_capability.enable()
    }

    /// Revokes any active `--web` session capability (`F-060-UBI-40`, `A-05`).
    pub fn disable_web_session(&mut self) {
        self.web_session_capability.disable();
    }

    /// Verifies that `cap` matches this state's currently active `--web` session
    /// capability (`F-060-UBI-40`, `A-05`).
    #[must_use]
    pub fn verify_web_capability(&self, cap: crate::web_capability::WebWriteCapability) -> bool {
        self.web_session_capability.verify(cap)
    }
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            document: DocumentState::default(),
            editor_instance_id: None,
            agent_proposals: Vec::new(),
            agent_proposal_sequence: 0,
            last_open_generation: 0,
            last_path_generation: 0,
            last_save_intent_sequence: 0,
            anchors: AnchorTable::default(),
            ipc_anchor_ids: VecDeque::new(),
            document_key: None,
            path_key: None,
            disk_identity: None,
            disk_revision: None,
            path_verified: false,
            identity_check: None,
            save_flight: None,
            pending_save: false,
            pending_selection_restore: None,
            installed_selection: SelectionMetadata::Absent,
            selection_revision: BufferRevision::INITIAL,
            selection_publication: None,
            source_admission_sequence: 0,
            selection_proposal_sequence: 0,
            reconcile_required: false,
            effect_sequence: 0,
            exit_phase: ExitPhase::Editing,
            last_outcome: None,
            last_commit_workspace_id: None,
            last_commit_rejection: None,
            typed_trigger: None,
            context_menu: None,
            pending_reload_identity: None,
            conflict_modal: None,
            recovery_modal: None,
            save_as_modal: None,
            reload_discards_dirty: false,
            terminal: TerminalState::default(),
            git: GitState::default(),
            workspace_id: None,
            shutting_down: false,
            read_only: false,
            path_detached: false,
            detached_path: None,
            pending_reattach: false,
            degradation: crate::degradation::DocumentDegradationPolicy::default(),
            web_session_capability: crate::web_capability::WebSessionCapabilitySlot::default(),
        }
    }
}

/// Terminal geometry snapshot.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TerminalState {
    /// Width in terminal cells.
    pub columns: u16,
    /// Height in terminal cells.
    pub rows: u16,
    /// Cursor row (0-based) relative to the document.
    pub cursor_row: usize,
    /// Cursor col (0-based).
    pub cursor_col: usize,
    /// Selection anchor row if present.
    pub selection_anchor_row: Option<usize>,
    /// Selection anchor col if present.
    pub selection_anchor_col: Option<usize>,
    /// Viewport scroll offset in rows.
    pub scroll_offset: usize,
}
