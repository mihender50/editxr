//! `editxr-app`
//!
//! Wires the filesystem to the document engine: open a file into a buffer, edit
//! it through the single writer, save it back.
//!
//! **This is the half of the app that does not need a terminal**, and it is
//! deliberately the whole of that half. There is no event loop, no key handling
//! and no rendering here; `editxr-terminal` owns those and is a different lane.
//! What is here is testable without a tty, which is why it could be built while
//! the terminal half was stalled.
//!
//! # The one thing this crate is for
//!
//! `editxr-fs` knows about bytes and knows nothing about revisions.
//! `editxr-document` knows about revisions and knows nothing about files.
//! **A [`Session`] is the only thing that holds both**, so it is the only thing
//! that can get their agreement wrong — and the agreement has one rule that is
//! easy to state and easy to break:
//!
//! > `saved_revision` advances **only** when a write actually reached disk, and
//! > advances to the revision the written snapshot was taken at.
//!
//! That is F-002-UNW-01 and F-002-STA-01. `editxr-fs` explicitly did not claim
//! either of them — its record says *"this crate returns `Err` and writes
//! nothing; whether the **caller** then holds `saved_revision` is the caller's
//! property to prove"*. This crate is that caller.

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-app";

pub mod claude_headless;
pub mod claude_mcp;
pub mod cli;
pub mod clipboard;
#[cfg(unix)]
mod collision_gate;
pub mod config_loader;
mod conflict_worker;
pub mod copilot_mcp;
pub mod credit_proof;
pub mod diagram_controller;
pub mod diagram_scheduler;
pub mod editor;
pub mod effect_executor;
pub mod error;
pub mod export;
mod git_refresh;
pub mod graphics_reply;
pub mod image_display;
#[cfg(unix)]
mod ipc_host;
/// Job-control signal handling for the interactive editor (unix only in effect).
pub mod job_control;
mod link_opener;
/// Stdio MCP bridge attaching to a live editor Unix-domain socket (#1321).
pub mod mcp_attach;
mod open_sequence;
mod recovery_worker;
mod save_worker;
pub mod session;
#[cfg(unix)]
mod terminal_watch;
/// Bounded `FeedBatch` bridge and live loopback web host integration (F-060, ADR-043).
pub mod web_bridge;

pub use cli::{
    document_text_stats, parse_cli_args, validate_web_startup_guards_for, write_grant_allowed,
    CliCommand, CliError, ImageKeyCommand, McpAttachRole, OpenOptions, TextStats, TextStatsCounter,
};
pub use diagram_controller::{
    BoundedDiagramLanguage, DiagramController, DiagramHitAction, GenerationError, InstallRejection,
    RenderedPreviewInstall, ScreenRect, TrackedFence, HARD_MAX_OUTPUT_BYTES, HARD_MAX_OUTPUT_LINES,
    HARD_MAX_SOURCE_BYTES, HARD_MAX_TAG_BYTES, MAX_DIAGRAM_COLUMNS, MAX_DIAGRAM_DOCUMENT_BYTES,
    MAX_TERMINAL_CELL_AREA, MIN_DIAGRAM_COLUMNS,
};
pub use editor::{
    run_interactive, run_interactive_with_config, run_interactive_with_config_and_trust,
    run_interactive_with_config_and_trust_and_reviewer_policy,
    run_interactive_with_config_and_trust_and_web, run_interactive_with_config_and_writes,
};
pub use effect_executor::{apply, apply_with_runtime_budget, EffectExecutor, EffectOutcome};
pub use error::AppError;
pub use session::{SaveSnapshot, Session};

#[cfg(test)]
mod testutil;

#[cfg(test)]
mod session_tests;

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

// z1 rehearsal 20261211-041819: comment-only marker, no behaviour change

// z1 rehearsal 20261211-065627: comment-only marker, no behaviour change

// z1 rehearsal 20261211-090039: comment-only marker, no behaviour change

// z1 rehearsal 20261211-164108: comment-only marker, no behaviour change

// z1 rehearsal 20261211-202335: comment-only marker, no behaviour change

// z1 rehearsal 20261212-001313: comment-only marker, no behaviour change

// z1 rehearsal 20261212-061349: comment-only marker, no behaviour change
