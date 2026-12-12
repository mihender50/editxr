//! HEAD ref and rebase state parsing (spec §18).

use std::path::Path;

use crate::state::GitHead;

/// Parses the active HEAD state for a given git directory.
/// Accurately detects:
/// - Active rebase (rebase-merge or rebase-apply)
/// - Normal branch ref (`ref: refs/heads/<name>`)
/// - Detached HEAD (raw commit hash)
#[must_use]
pub fn parse_head(git_dir: &Path) -> GitHead {
    // 1. Check for rebase-merge (e.g. git rebase -i or git rebase)
    let rebase_merge = git_dir.join("rebase-merge");
    if rebase_merge.is_dir() {
        return parse_rebase_dir(&rebase_merge, "msgnum", "end");
    }

    // 2. Check for rebase-apply (e.g. git rebase without merge backend)
    let rebase_apply = git_dir.join("rebase-apply");
    if rebase_apply.is_dir() {
        return parse_rebase_dir(&rebase_apply, "next", "last");
    }

    // 3. Read HEAD file
    let head_file = git_dir.join("HEAD");
    let Ok(content) = super::read_regular_text(&head_file) else {
        return GitHead::NoRepo;
    };

    let record = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(&content);
    if !record.contains(['\n', '\r', '\0']) {
        let line = record.trim();
        if let Some(branch_ref) = line.strip_prefix("ref:") {
            let branch_ref = branch_ref.trim();
            let branch_name = branch_ref
                .strip_prefix("refs/heads/")
                .unwrap_or(branch_ref)
                .trim();
            return if branch_name.is_empty() {
                GitHead::NoRepo
            } else {
                GitHead::Branch(branch_name.to_string())
            };
        }
    }
    if let Some(commit) = detached_object_id(&content) {
        GitHead::Detached {
            commit: commit.to_string(),
        }
    } else {
        GitHead::NoRepo
    }
}

/// Preserve safe abbreviated hex labels up to SHA-256 width, optionally line-terminated.
fn detached_object_id(content: &str) -> Option<&str> {
    let id = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    ((1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}

fn single_record(content: &str) -> Option<&str> {
    let record = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    (!record.contains(['\n', '\r'])).then_some(record)
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn validate_rebase_branch(content: &str) -> Option<String> {
    let record = single_record(content)?;
    if record
        .chars()
        .any(|ch| ch.is_control() || is_bidi_control(ch))
        || record.contains('\\')
    {
        return None;
    }
    let trimmed = record.trim();
    if trimmed.split('/').any(|seg| seg == "..") {
        return None;
    }
    let name = trimmed
        .strip_prefix("refs/heads/")
        .unwrap_or(trimmed)
        .trim();
    if name.is_empty() || name.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(name.to_owned())
}

fn parse_positive_counter(content: &str) -> Option<u32> {
    let record = single_record(content)?;
    if record.is_empty() || !record.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = record.parse::<u32>().ok()?;
    (value >= 1).then_some(value)
}

fn parse_rebase_progress(dir: &Path, step_file: &str, total_file: &str) -> (u32, u32) {
    let step = super::read_regular_text(dir.join(step_file))
        .ok()
        .and_then(|s| parse_positive_counter(&s));
    let total = super::read_regular_text(dir.join(total_file))
        .ok()
        .and_then(|s| parse_positive_counter(&s));
    match (step, total) {
        (Some(step), Some(total)) if step <= total => (step, total),
        _ => (1, 1),
    }
}

fn parse_rebase_dir(dir: &Path, step_file: &str, total_file: &str) -> GitHead {
    let branch = super::read_regular_text(dir.join("head-name"))
        .ok()
        .and_then(|s| validate_rebase_branch(&s))
        .unwrap_or_else(|| "HEAD".to_owned());
    let (step, total) = parse_rebase_progress(dir, step_file, total_file);
    GitHead::Rebasing {
        branch,
        step,
        total,
    }
}
