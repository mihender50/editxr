//! Worktree isolation and workspace identity derivation (spec §18, §19O).

use std::path::{Path, PathBuf};

/// Detailed worktree metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Root path of the common git repository.
    pub repo_root: PathBuf,
    /// Root path of the active worktree.
    pub worktree_root: PathBuf,
    /// Name of the worktree if inside a linked worktree.
    pub worktree_name: Option<String>,
    /// Whether this is a linked worktree (not the main repository root).
    pub is_linked: bool,
    /// Derived or canonical workspace identifier (e.g. `"ws-A"`).
    pub workspace_id: String,
}

/// Derives a stable workspace identity from worktree directory and optional name.
/// Spec §18, §19O requires distinct worktrees to maintain distinct workspace identities.
#[must_use]
pub fn derive_workspace_id(worktree_root: &Path, worktree_name: Option<&str>) -> String {
    if let Some(name) = worktree_name {
        if name.starts_with("ws-") {
            name.to_string()
        } else {
            format!("ws-{name}")
        }
    } else if let Some(dir_name) = worktree_root.file_name().and_then(|n| n.to_str()) {
        if dir_name.starts_with("ws-") {
            dir_name.to_string()
        } else {
            format!("ws-{dir_name}")
        }
    } else {
        "ws-default".to_string()
    }
}
