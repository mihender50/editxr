//! `editxr-diagram`
//!
//! Isolated diagram preview rendering; must never block editor input (spec §15.3).
//!
//! Wave 0 status: skeleton only. Behavior is delivered in **Wave 8**
//! (see `docs/design/editxr-e2e-architecture-spec-v3.0-zero-known-ambiguity.md`, §37).
//! Dependency direction is enforced by `scripts/check_dependency_direction.py`.

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-diagram";

/// Layered flowchart renderer (issue #491).
pub mod flowchart;

/// Diagram preview engine and terminal renderer (F-012).
pub mod preview;

pub(crate) mod sandbox;

#[cfg(test)]
mod preview_tests;

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;
