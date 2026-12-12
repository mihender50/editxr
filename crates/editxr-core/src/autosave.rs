//! Autosave Policy (F-052).
//!
//! Enforces:
//! - F-052-UBI-01: The system shall implement Autosave Policy without bypassing
//!   the canonical rope, workspace identity, capability policy, revision checks,
//!   or single-writer reducer.
//! - F-052-UNW-01: If Autosave Policy cannot complete its preconditions or external
//!   effects, the system shall preserve the last valid canonical document state
//!   and report the failure without partial mutation.
//! - Normative architectural rules (spec §Startup/lifecycle & Explicit non-features):
//!   - v1 canonical-file autosave is disabled by default.
//!   - Crash-recovery checkpoints remain enabled.
//!   - Preconditions: clean buffers, untitled documents, read-only buffers,
//!     active conflict modals, and detached paths never overwrite disk.
//!   - Failures preserve canonical rope and revision unconditionally.

use std::path::PathBuf;

use editxr_document::BufferRevision;

use crate::state::EditorState;

/// Mode controlling canonical file autosave behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanonicalAutosaveMode {
    /// Disabled by default in v1 (normative spec §Startup/lifecycle & Explicit non-features).
    #[default]
    Disabled,
    /// Explicitly enabled by configuration.
    Enabled,
}

/// Mode controlling crash recovery checkpoint generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecoveryCheckpointMode {
    /// Active by default in v1 (spec: "Crash-recovery checkpoints remain enabled").
    #[default]
    Enabled,
    /// Explicitly disabled.
    Disabled,
}

/// Configuration settings governing autosave evaluation (F-052).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutosavePolicy {
    /// Canonical file autosave mode.
    pub canonical_autosave: CanonicalAutosaveMode,
    /// Crash recovery checkpoint mode.
    pub recovery_checkpoint: RecoveryCheckpointMode,
    /// Interval in milliseconds between periodic evaluation sweeps.
    pub interval_ms: u64,
    /// Number of unpersisted semantic operations before dirty threshold is reached.
    pub dirty_threshold_ops: usize,
    /// Debounce period in milliseconds after typing stops.
    pub debounce_ms: u64,
}

impl Default for AutosavePolicy {
    fn default() -> Self {
        Self {
            canonical_autosave: CanonicalAutosaveMode::Disabled,
            recovery_checkpoint: RecoveryCheckpointMode::Enabled,
            interval_ms: 10_000,
            dirty_threshold_ops: 5,
            debounce_ms: 1_000,
        }
    }
}

/// Decision reached when evaluating canonical file autosave readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutosaveDecision {
    /// Autosave is disabled by policy.
    Disabled,
    /// Document is not dirty; no disk write needed.
    CleanNoop,
    /// Document is untitled (no path binding); canonical autosave is deferred to explicit Save As.
    DeferredUntitled,
    /// Document is opened in read-only mode; autosave is denied.
    DeniedReadOnly,
    /// Document has an active external conflict modal; autosave is denied.
    DeniedConflict,
    /// Document has been detached due to external deletion/rename; autosave is denied.
    DeniedDetached,
    /// Preconditions satisfied; ready to commit canonical autosave write.
    ReadyToSave {
        /// Target canonical file path.
        path: PathBuf,
        /// Revision to persist.
        revision: BufferRevision,
    },
}

/// Decision reached when evaluating crash recovery checkpoint generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointDecision {
    /// Checkpoints disabled by policy.
    Disabled,
    /// Document is clean; no checkpoint update required.
    CleanNoop,
    /// Recovery checkpoint ready to be recorded.
    ReadyToCheckpoint {
        /// Revision to record in checkpoint journal.
        revision: BufferRevision,
    },
}

/// Structured errors when autosave preconditions or execution cannot proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutosaveError {
    /// Canonical file autosave is disabled by current policy.
    PolicyDisabled,
    /// Read-only mode prevents canonical file writing.
    ReadOnlyDenied,
    /// External conflict modal active.
    ConflictDenied,
    /// File path is detached after external deletion.
    DetachedDenied,
    /// Untitled buffer requires explicit target path selection (Save As).
    UntitledRequiresSaveAs,
    /// Underlying filesystem IO error.
    IoFailure(String),
}

impl std::fmt::Display for AutosaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PolicyDisabled => write!(f, "autosave denied: canonical autosave is disabled"),
            Self::ReadOnlyDenied => write!(f, "autosave denied: document is read-only"),
            Self::ConflictDenied => write!(f, "autosave denied: external conflict active"),
            Self::DetachedDenied => write!(f, "autosave denied: document path is detached"),
            Self::UntitledRequiresSaveAs => {
                write!(f, "autosave deferred: untitled document requires Save As")
            }
            Self::IoFailure(msg) => write!(f, "autosave IO failure: {msg}"),
        }
    }
}

impl std::error::Error for AutosaveError {}

/// Evaluates editor state against [`AutosavePolicy`].
#[derive(Debug, Clone, Default)]
pub struct AutosaveEvaluator {
    /// Active policy settings.
    pub policy: AutosavePolicy,
}

impl AutosaveEvaluator {
    /// Creates a new evaluator with default policy.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an evaluator with custom policy settings.
    #[must_use]
    pub const fn with_policy(policy: AutosavePolicy) -> Self {
        Self { policy }
    }

    /// Evaluates canonical autosave eligibility against current [`EditorState`].
    #[must_use]
    pub fn evaluate_autosave(&self, state: &EditorState) -> AutosaveDecision {
        if self.policy.canonical_autosave == CanonicalAutosaveMode::Disabled {
            return AutosaveDecision::Disabled;
        }

        if state.document.is_clean() {
            return AutosaveDecision::CleanNoop;
        }

        if state.is_read_only() {
            return AutosaveDecision::DeniedReadOnly;
        }

        if state.is_conflict_modal_active() {
            return AutosaveDecision::DeniedConflict;
        }

        if state.is_detached() {
            return AutosaveDecision::DeniedDetached;
        }

        let Some(path_key) = &state.path_key else {
            return AutosaveDecision::DeferredUntitled;
        };

        AutosaveDecision::ReadyToSave {
            path: path_key.canonical_path.clone(),
            revision: state.document.revision(),
        }
    }

    /// Evaluates recovery checkpoint eligibility against current [`EditorState`].
    #[must_use]
    pub fn evaluate_checkpoint(&self, state: &EditorState) -> CheckpointDecision {
        if self.policy.recovery_checkpoint == RecoveryCheckpointMode::Disabled {
            return CheckpointDecision::Disabled;
        }

        if state.document.is_clean() {
            return CheckpointDecision::CleanNoop;
        }

        CheckpointDecision::ReadyToCheckpoint {
            revision: state.document.revision(),
        }
    }

    /// Returns whether the dirty threshold for unpersisted operations is met.
    #[must_use]
    pub const fn should_trigger_dirty_threshold(&self, unpersisted_ops: usize) -> bool {
        unpersisted_ops >= self.policy.dirty_threshold_ops
    }

    /// Revalidates current policy and state before an autosave effect is issued.
    /// A prior readiness decision does not override a subsequently disabled policy.
    ///
    /// # Errors
    ///
    /// Returns [`AutosaveError::PolicyDisabled`] when canonical autosave is disabled,
    /// otherwise preserves the enabled-mode state precondition errors.
    pub fn validate_execution_preconditions(
        &self,
        state: &EditorState,
    ) -> Result<PathBuf, AutosaveError> {
        if self.policy.canonical_autosave == CanonicalAutosaveMode::Disabled {
            return Err(AutosaveError::PolicyDisabled);
        }
        if state.is_read_only() {
            return Err(AutosaveError::ReadOnlyDenied);
        }
        if state.is_conflict_modal_active() {
            return Err(AutosaveError::ConflictDenied);
        }
        if state.is_detached() {
            return Err(AutosaveError::DetachedDenied);
        }
        let Some(path_key) = &state.path_key else {
            return Err(AutosaveError::UntitledRequiresSaveAs);
        };
        Ok(path_key.canonical_path.clone())
    }
}
