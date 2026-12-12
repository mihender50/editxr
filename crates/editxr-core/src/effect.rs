//! Effects requested by the reducer (spec §6.3).
//!
//! Effects SHALL NOT mutate `EditorState`. They perform non-deterministic
//! work and report back as [`crate::AppCommand::Worker`] commands.

use std::path::PathBuf;

use editxr_document::{
    BufferRevision, ClientId, DocumentRope, SelectionMetadata, StagedSourceView,
};
use editxr_projection::selection_worker::RepairJobKey;

use crate::state::{DiskIdentity, DocumentKey, EffectId, PathKey};

/// What the safe-save worker must find true of the destination before it
/// replaces anything there.
///
/// This mirrors the contract `editxr-fs` enforces (`Expected::Existing` /
/// `Expected::New`), but core cannot name that crate directly: the
/// dependency direction (`docs/architecture/dependency-direction.toml`)
/// forbids core from depending on the `editxr-fs` adapter. So core declares
/// its own vocabulary here, and mapping this to `editxr_fs::Expected` is the
/// job of a future executor, not the reducer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteExpectation {
    /// The file was loaded with this identity; refuse the write unless the
    /// destination still matches it.
    Existing(DiskIdentity),
    /// The destination path must not exist; refuse the write if anything is
    /// already there. This is Save As.
    New,
}

/// Side effects the effect runner executes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Open an HTTP(S) URL through the interactive, trust-gated OS adapter.
    OpenUrl(String),
    /// Run the production grapheme worker on an owned prepared source view.
    /// The reducer retains the non-clone publication token.
    RepairSelection {
        /// Captured document/path lifetime.
        target: crate::state::SourceTarget,
        /// Accepted-head, proposal and base-revision identity.
        job: RepairJobKey,
        /// Owned staged source for the worker stack.
        staged: Box<StagedSourceView>,
        /// Desired selection in staged-after coordinates.
        requested: SelectionMetadata,
    },
    /// Read a file from disk.
    ReadFile(PathBuf),
    /// Safely write an immutable snapshot; serialization happens on the worker.
    WriteFile {
        /// Document lifetime captured by the save.
        document_key: DocumentKey,
        /// Canonical path binding captured by the save.
        path_key: PathKey,
        /// Unique write identity.
        effect_id: EffectId,
        /// Revision represented by the snapshot.
        snapshot_revision: BufferRevision,
        /// What the safe-save worker must find true of the destination
        /// before replacement.
        expected: WriteExpectation,
        /// Immutable source; the worker serializes BOM and line endings.
        snapshot: Box<DocumentRope>,
    },
    /// Fresh path observation after a stale or uncertain write result.
    ReadDiskIdentity {
        /// Document lifetime to reconcile.
        document_key: DocumentKey,
        /// Canonical path binding to inspect.
        path_key: PathKey,
        /// Unique read identity.
        effect_id: EffectId,
    },
    /// Query Git/worktree state for a path.
    QueryGit(PathBuf),
    /// Send a response to a client.
    SendRpc {
        /// Target client.
        client_id: ClientId,
        /// Correlated request id.
        request_id: String,
        /// Serialized response body.
        body: String,
    },
    /// Copy text to the clipboard.
    CopyClipboard(String),
    /// Render a diagram source off the editor thread.
    RenderDiagram {
        /// Fence language, e.g. `mermaid`.
        language: String,
        /// Fence body.
        source: String,
    },
    /// Remove the IPC socket path on shutdown.
    RemoveSocket(PathBuf),
    /// Write a copy of the snapshot to an alternate path (F-014 Save as copy).
    WriteCopy {
        /// Target path for the copy.
        copy_path: PathBuf,
        /// Immutable source snapshot.
        snapshot: Box<DocumentRope>,
    },
    /// Persist crash-recovery state (ADR-014).
    PersistRecovery,
    /// Delete a discarded or consumed recovery record (F-015 Discard recovery).
    DeleteRecoveryRecord(PathBuf),
}
