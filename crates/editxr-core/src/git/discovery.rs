//! Repository and worktree discovery (spec §18).

use std::path::{Path, PathBuf};

/// Information about a discovered git repository and/or linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDiscovery {
    /// Root of the repository containing common git metadata.
    pub repo_root: PathBuf,
    /// Root of the active worktree (equals `repo_root` for main repo).
    pub worktree_root: PathBuf,
    /// Common `.git` directory containing refs, config, etc.
    pub common_git_dir: PathBuf,
    /// Active `.git` directory for this worktree (equals `common_git_dir` for main repo).
    pub git_dir: PathBuf,
    /// Name of the worktree if this is a linked worktree.
    pub worktree_name: Option<String>,
    /// Whether this is a linked worktree.
    pub is_linked_worktree: bool,
}

/// Discovers git repository or linked worktree from a starting file or directory path.
/// Walks up the directory hierarchy until a `.git` directory or file is found.
/// Returns `None` non-fatally if not inside a git repository (spec §28).
#[must_use]
pub fn discover_git(start_path: &Path) -> Option<GitDiscovery> {
    let mut current = if start_path.is_file() {
        start_path.parent()?
    } else {
        start_path
    };

    loop {
        let candidate = current.join(".git");
        if candidate.is_dir() {
            // Standard repository or main worktree
            let repo_root = current.to_path_buf();
            let common_git_dir = candidate.clone();
            let git_dir = candidate;
            return Some(GitDiscovery {
                repo_root: repo_root.clone(),
                worktree_root: repo_root,
                common_git_dir,
                git_dir,
                worktree_name: None,
                is_linked_worktree: false,
            });
        } else if candidate.is_file() {
            // Linked worktree (.git is a file containing "gitdir: <path>")
            let content = super::read_regular_text(&candidate).ok()?;
            let mut records = content.lines();
            let line = records.next()?.trim();
            if records.next().is_some() {
                return None;
            }
            if let Some(target) = line.strip_prefix("gitdir:") {
                let target_path_raw = target.trim();
                if target_path_raw.is_empty() {
                    return None;
                }
                let git_dir = if Path::new(target_path_raw).is_absolute() {
                    PathBuf::from(target_path_raw)
                } else {
                    current.join(target_path_raw)
                };
                let canonical_git_dir = git_dir.canonicalize().ok()?;
                if !canonical_git_dir.is_dir() {
                    return None;
                }
                let worktree_root = current.to_path_buf();
                // Find common git dir by reading commondir inside git_dir, if present
                let commondir_file = canonical_git_dir.join("commondir");
                let common_git_dir =
                    if let Ok(commondir_content) = super::read_regular_text(&commondir_file) {
                        let cd_raw = commondir_content.trim();
                        let cd_path = if Path::new(cd_raw).is_absolute() {
                            PathBuf::from(cd_raw)
                        } else {
                            canonical_git_dir.join(cd_raw)
                        };
                        cd_path.canonicalize().unwrap_or(cd_path)
                    } else {
                        // AUD-GIT-02: git itself treats a gitdir without `commondir` as its own
                        // common dir (separate-git-dir, submodule gitdir).
                        canonical_git_dir.clone()
                    };

                let repo_root = common_git_dir
                    .parent()
                    .map_or_else(|| worktree_root.clone(), Path::to_path_buf);

                let worktree_name = canonical_git_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(String::from);

                return Some(GitDiscovery {
                    repo_root,
                    worktree_root,
                    common_git_dir,
                    git_dir: canonical_git_dir,
                    worktree_name,
                    is_linked_worktree: true,
                });
            }
        }

        current = current.parent()?;
    }
}
