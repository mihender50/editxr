//! `editxr-core`
//!
//! The single-writer application core (spec §5, §6):
//!
//! - event producers emit [`AppCommand`]s into a bounded [`CommandQueue`];
//! - a deterministic [`Reducer`] consumes one command at a time, mutates
//!   [`EditorState`], and returns [`Effect`]s;
//! - effects are executed *outside* the reducer and report back as new
//!   commands.
//!
//! This crate must never depend on OS terminal, IPC, filesystem, Git,
//! diagram, or clipboard implementations (spec §29.1). Adapters depend on
//! it, not the other way round. The check lives in
//! `scripts/check_dependency_direction.py`.
//!
//! Wave 0 delivers the abstractions and the queue; state fields fill in
//! from Wave 1 onwards (ADR-003).
//!
//! Wave 2 adds the golden-frame value ([`frame`]): the cell grid a golden TUI
//! test is taken over (spec §32.3, §26.1). It lives here rather than in
//! `editxr-testkit` so that every crate can build one, while the comparison and
//! the golden machinery stay dev-only in the testkit — founder ruling OQ-g1-2,
//! which needs no change to `docs/architecture/dependency-direction.toml`.

pub mod audit_policy;
pub mod autosave;
pub mod client_text;
pub use editxr_projection::code_fence;
pub use editxr_projection::reflow;
pub mod command;
pub mod command_palette;
pub mod config;
pub mod config_file;
pub mod context_menu;
pub mod degradation;
pub mod diagnostics;
pub mod doctor;
pub mod effect;
pub mod exit;
pub mod export;
pub mod find;
pub mod find_replace;
pub mod frame;
pub mod frame_budget;
pub mod front_matter;
pub mod git;
pub mod history;
pub mod html_preview;
pub mod image_ref;
pub mod ingress;
pub mod input_trigger;
pub mod ipc_block_anchor;
pub mod kg_records;
pub mod link_editing;
pub mod list_editing;
pub mod markdown_projection;
pub mod migration;
pub mod modal_theme;
pub mod outline;
pub mod privacy;
mod proposal_submit;
pub mod queue;
pub mod reducer;
pub mod rpc_apply;
pub mod runtime_budget;
pub mod save_as;
pub mod selection_publication;
pub mod state;
pub mod status_bar;
pub mod table_navigation;
pub mod tables;
pub mod task_list;
pub mod terminal_harness;
pub mod text_feed;
pub mod theme;
pub mod viewport_cache;
pub mod web_capability;
pub mod web_edit;

pub use autosave::{
    AutosaveDecision, AutosaveError, AutosaveEvaluator, AutosavePolicy, CanonicalAutosaveMode,
    CheckpointDecision, RecoveryCheckpointMode,
};
pub use client_text::{
    byte_to_utf16, same_change, utf16_to_byte, ClientByteChange, ClientChange, ClientText,
    OffsetError, TextMirror, MAX_WEB_DOC_BYTES, MAX_WEB_PUSH_RANGES,
};
pub use command::{
    AppCommand, ConflictChoice, RecoveryChoice, RecoveryDiscovery, SaveAsChoice, WebCommandName,
};
pub use config::{
    resolve_configuration, AgentNetworkBinding, AppConfig, ConfigError, ConfigLayer, ConfigManager,
    ConfigSourceLayer, SecurityDiagnostic, Theme, WorkspaceTrust,
};
pub use context_menu::{
    ContextAction, ContextActionId, ContextMenu, ContextMenuError, SemanticContext,
};
pub use degradation::{DocumentDegradationPolicy, LARGE_FILE_THRESHOLD_BYTES};
pub use effect::Effect;
pub use exit::{
    apply_modal_choice, dirty_exit_prompt_lines, is_closing, is_prompting, modal_choice_for_key,
    quit_decision, DirtyExitStep,
};
pub use frame::{
    AmbiguousWidth, CapabilitySet, Cell, CellPosition, CellTarget, Color, Frame, Modifiers,
    OutOfBounds,
};
pub use ingress::{Admission, IngressGate, OfferError};
pub use ipc_block_anchor::{
    ipc_block_anchor_id, register_ipc_block_anchor, MAX_IPC_HEADING_ANCHORS,
};
pub use migration::{
    CompatibilityStatus, MigrationCoordinator, MigrationError, SchemaVersion,
    CURRENT_CONFIG_SCHEMA_VERSION, CURRENT_PROTOCOL_VERSION, CURRENT_RECOVERY_SCHEMA_VERSION,
};
pub use privacy::{DiagnosticRecord, PrivacyRedactionPolicy, PrivacyRedactor};
pub use queue::{CommandQueue, QueueFull};
pub use reducer::{reduce, Reducer};
pub use state::{
    ConflictModal, ConflictResolution, CoreOutcome, EditorState, FileGitStatus, GitHead, GitState,
    RecoveryDiskMatch, RecoveryModal, RecoveryResolution, SaveAsModal, UpstreamStatus,
};
pub use text_feed::{
    FeedBatch, FeedEntry, FeedOrigin, FeedRing, ResetReason, RingRead, FEED_RING_BYTES,
    FEED_RING_ENTRIES,
};
pub use web_capability::WebWriteCapability;

pub mod intent;
#[cfg(test)]
mod intent_tests;

#[cfg(test)]
mod kg_records_tests;

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-core";

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;
