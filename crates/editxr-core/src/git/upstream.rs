//! Upstream branch tracking and sync status (spec §18, F-016-STA-01).

use std::path::Path;

use crate::state::UpstreamStatus;

/// Resolves the upstream sync status for a named branch in a git repository.
///
/// Requirement **F-016-STA-01**: While repository has no upstream, the system shall
/// show no-upstream rather than false sync status.
#[must_use]
pub fn parse_upstream(common_git_dir: &Path, git_dir: &Path, branch_name: &str) -> UpstreamStatus {
    let config_file = common_git_dir.join("config");
    let Ok(content) = super::read_regular_text(&config_file) else {
        return UpstreamStatus::NoUpstream;
    };

    let target_subsection = format!(" \"{branch_name}\"]");
    let mut in_branch_section = false;
    let mut remote_opt: Option<String> = None;
    let mut merge_opt: Option<String> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_branch_section = trimmed
                .get(..7)
                .is_some_and(|section| section.eq_ignore_ascii_case("[branch"))
                && trimmed[7..] == target_subsection;
            continue;
        }

        if in_branch_section {
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("remote") {
                    remote_opt = Some(val.to_string());
                } else if key.eq_ignore_ascii_case("merge") {
                    let merge_ref = val.strip_prefix("refs/heads/").unwrap_or(val);
                    merge_opt = Some(merge_ref.to_string());
                }
            }
        }
    }

    let (Some(remote), Some(merge_branch)) = (remote_opt, merge_opt) else {
        return UpstreamStatus::NoUpstream;
    };

    if !valid_ref_components(branch_name)
        || !valid_ref_components(&merge_branch)
        || (remote != "." && !valid_ref_components(&remote))
        || (remote == "." && merge_branch == branch_name)
    {
        return UpstreamStatus::NoUpstream;
    }

    // Read local commit hash
    let local_hash = read_ref(
        git_dir,
        common_git_dir,
        &format!("refs/heads/{branch_name}"),
    );

    // A dot remote names this repository, so its merge target is a local branch ref.
    // Named remotes continue to resolve through their remote-tracking refs.
    let upstream_ref_name = if remote == "." {
        format!("refs/heads/{merge_branch}")
    } else {
        format!("refs/remotes/{remote}/{merge_branch}")
    };
    let remote_hash = read_ref(git_dir, common_git_dir, &upstream_ref_name);

    match (local_hash, remote_hash) {
        (Some(l), Some(r)) => {
            if l == r {
                UpstreamStatus::Synced
            } else {
                UpstreamStatus::Ahead(1)
            }
        }
        (Some(_), None) => UpstreamStatus::Ahead(1),
        (None, Some(_)) => UpstreamStatus::Behind(1),
        (None, None) => UpstreamStatus::NoUpstream,
    }
}

fn valid_ref_components(name: &str) -> bool {
    !name
        .bytes()
        .any(|byte| byte <= 0x1f || byte == 0x7f || byte == b'\\')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Reads the SHA commit hash for a ref name, checking loose refs first, then packed-refs.
fn read_ref(git_dir: &Path, common_git_dir: &Path, ref_path: &str) -> Option<String> {
    // 1. Loose ref in git_dir
    let loose = git_dir.join(ref_path);
    if let Ok(c) = super::read_regular_text(&loose) {
        if let Some(id) = valid_object_id(&c) {
            return Some(id.to_string());
        }
    }

    // 2. Loose ref in common_git_dir
    let loose_common = common_git_dir.join(ref_path);
    if let Ok(c) = super::read_regular_text(&loose_common) {
        if let Some(id) = valid_object_id(&c) {
            return Some(id.to_string());
        }
    }

    // 3. packed-refs
    let packed = common_git_dir.join("packed-refs");
    if let Ok(content) = super::read_regular_text(&packed) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.starts_with('^') {
                continue;
            }
            if let Some((hash, name)) = trimmed.split_once(' ') {
                if name.trim() == ref_path {
                    if let Some(id) = valid_object_id(hash) {
                        return Some(id.to_string());
                    }
                }
            }
        }
    }

    None
}

fn valid_object_id(content: &str) -> Option<&str> {
    let id = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    (matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}
