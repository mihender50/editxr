//! `editxr-projection`
//!
//! Bounded projection support: the grapheme boundary kernel, fragment envelopes, code fences,
//! selection repair and soft-wrap reflow. The Markdown projection itself, with its
//! source<->cell mapping (INV-008: hidden syntax is projection only), lives in
//! `editxr-core::markdown_projection` (ADR-040: the canonical path); the former second stack
//! (`ProjectionMap`, `viewport::materialize_viewport`) was removed in stage 2(d).
//! Dependency direction is enforced by `scripts/check_dependency_direction.py`.

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-projection";

/// Bounded extended-grapheme boundary searches over canonical document bytes.
pub mod grapheme_kernel;

/// Shared bounded source windows and projection result envelopes (ADR-007).
pub mod fragment;

#[cfg(test)]
mod fragment_tests;

/// Worker-side repair of value selections on immutable staged source.
pub mod selection_worker;

/// Code fence editing and syntax highlighting (F-011).
pub mod code_fence;

/// Terminal resize and viewport reflow (F-031).
pub mod reflow;

/// Single workspace display-width table shared by tables, reflow, and terminal projection.
pub mod width;

#[cfg(test)]
mod grapheme_kernel_tests;

#[cfg(test)]
mod reflow_tests;

#[cfg(test)]
mod width_tests;

pub use unicode_segmentation::UnicodeSegmentation;
