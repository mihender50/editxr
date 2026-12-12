//! Document outline for `document.get_outline` (spec §19A, F-017, D2).
//!
//! The reducer is the single handler for JSON-RPC and MCP (D2), so the outline
//! is computed here, from the committed rope, and rendered to the same JSON
//! object the MCP tool returns. Nothing here mutates state.

use editxr_document::DocumentRope;
use std::fmt::Write;

use crate::state::{FileGitStatus, GitHead, GitState, UpstreamStatus};

/// Maximum source content bytes returned for one `document.get_block` block.
pub const MAX_BLOCK_CONTENT_BYTES: usize = 64 * 1024;

/// One heading of the outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Stable id derived from the heading's line (`blk_head_<line>`).
    pub block_id: String,
    /// Heading level, 1 to 6.
    pub level: u8,
    /// Title without the `#` markers.
    pub title: String,
    /// Zero-based source line.
    pub line: usize,
    /// Byte range of the heading line in canonical source.
    pub byte_range: (usize, usize),
}

/// The headings of `rope`, in source order.
#[must_use]
pub fn headings(rope: &DocumentRope) -> Vec<Heading> {
    let mut found = Vec::new();
    let mut byte_offset = 0;
    for line in 0..rope.len_lines() {
        let Some(text) = rope.line_to_string(line) else {
            continue;
        };
        let trimmed = text.trim_start();
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            found.push(Heading {
                block_id: format!("blk_head_{line}"),
                #[allow(clippy::cast_possible_truncation)]
                level: hashes as u8,
                title: trimmed[hashes..].trim().to_owned(),
                line,
                byte_range: (byte_offset, byte_offset + text.len()),
            });
        }
        byte_offset += text.len();
    }
    found
}

/// The `document.get_outline` result object as JSON text.
#[must_use]
pub fn outline_json(workspace_id: &str, revision: u64, rope: &DocumentRope) -> String {
    let mut out = String::from("{\"workspace_id\":");
    push_json_string(&mut out, workspace_id);
    let _ = write!(out, ",\"revision\":{revision},\"headings\":[");
    for (index, heading) in headings(rope).iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"block_id\":");
        push_json_string(&mut out, &heading.block_id);
        let _ = write!(out, ",\"level\":{},\"title\":", heading.level);
        push_json_string(&mut out, &heading.title);
        let _ = write!(
            out,
            ",\"line\":{},\"byte_start\":{},\"byte_end\":{}}}",
            heading.line, heading.byte_range.0, heading.byte_range.1
        );
    }
    out.push_str("]}");
    out
}

/// The `editor.info` result object as JSON text (F-018-UBI-02, D2).
///
/// Carries only what the reducer state holds: the buffer revision, the bound
/// workspace identity, whether the buffer has unsaved changes, and the
/// canonical file path (`null` for an unsaved new document).
#[must_use]
pub fn editor_info_json(
    revision: u64,
    workspace_id: &str,
    is_dirty: bool,
    active_file: Option<std::borrow::Cow<'_, str>>,
) -> String {
    let mut out = format!("{{\"revision\":{revision},\"workspace_id\":");
    push_json_string(&mut out, workspace_id);
    let _ = write!(out, ",\"is_dirty\":{is_dirty},\"active_file\":");
    match active_file {
        Some(path) => push_json_string(&mut out, &path),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// The `document.get_block` result object and its source offset, or `None`
/// when `block_id` is not a heading or source-line block id.
///
/// Heading ids come from `document.get_outline`; `blk_line_N` ids identify
/// zero-based source lines used for unheaded text in change summaries. Content
/// is the source line exactly as the rope holds it, including its line ending.
#[must_use]
pub fn block_json(
    workspace_id: &str,
    revision: u64,
    rope: &DocumentRope,
    block_id: &str,
    anchor_id: Option<&str>,
) -> Option<(String, usize)> {
    if block_content_byte_len(rope, block_id)? > MAX_BLOCK_CONTENT_BYTES {
        return None;
    }
    let outline_headings = headings(rope);
    let (resolved_id, kind, content, byte_start) =
        if let Some(heading) = outline_headings.iter().find(|h| h.block_id == block_id) {
            (
                heading.block_id.clone(),
                "heading",
                rope.line_to_string(heading.line)?,
                heading.byte_range.0,
            )
        } else {
            let suffix = block_id.strip_prefix("blk_line_")?;
            let line = suffix.parse::<usize>().ok()?;
            let first_heading_line = outline_headings
                .first()
                .map_or(rope.len_lines(), |heading| heading.line);
            if format!("blk_line_{line}") != block_id || line >= first_heading_line {
                return None;
            }
            (
                block_id.to_owned(),
                "paragraph",
                rope.line_to_string(line)?,
                rope.byte_of_row(line),
            )
        };
    let mut out = String::from("{\"workspace_id\":");
    push_json_string(&mut out, workspace_id);
    let _ = write!(out, ",\"revision\":{revision},\"block_id\":");
    push_json_string(&mut out, &resolved_id);
    if let Some(anchor_id) = anchor_id {
        out.push_str(",\"anchor_id\":");
        push_json_string(&mut out, anchor_id);
    }
    out.push_str(",\"kind\":");
    push_json_string(&mut out, kind);
    out.push_str(",\"content\":");
    push_json_string(&mut out, &content);
    out.push('}');
    Some((out, byte_start))
}

/// Returns the selected block's source size without materializing its text.
/// Used by the reducer to distinguish a bounded-resource refusal from an
/// invalid stable ID before constructing the JSON response.
pub(crate) fn block_content_byte_len(rope: &DocumentRope, block_id: &str) -> Option<usize> {
    let outline_headings = headings(rope);
    if let Some(heading) = outline_headings.iter().find(|h| h.block_id == block_id) {
        return heading.byte_range.1.checked_sub(heading.byte_range.0);
    }
    let line = block_id.strip_prefix("blk_line_")?.parse::<usize>().ok()?;
    let first_heading_line = outline_headings
        .first()
        .map_or(rope.len_lines(), |heading| heading.line);
    if format!("blk_line_{line}") != block_id || line >= first_heading_line {
        return None;
    }
    let start = rope.byte_of_row(line);
    let end = if line + 1 < rope.len_lines() {
        rope.byte_of_row(line + 1)
    } else {
        rope.len_bytes()
    };
    end.checked_sub(start)
}

/// The `git.status` result object as JSON text, from the reducer's
/// [`GitState`] and nothing else.
///
/// `head_sha` is only present for a detached HEAD, the one case where the
/// state holds a commit; a branch head carries no sha in `GitHead`.
#[must_use]
pub fn git_status_json(git: &GitState) -> String {
    let (branch, sha, detached, rebasing) = match &git.head {
        GitHead::NoRepo => (None, None, false, false),
        GitHead::Branch(b) => (Some(b.as_str()), None, false, false),
        GitHead::Detached { commit } => (None, Some(commit.as_str()), true, false),
        GitHead::Rebasing { branch, .. } => (Some(branch.as_str()), None, false, true),
    };
    let upstream = match &git.upstream {
        UpstreamStatus::None => "none".to_owned(),
        UpstreamStatus::NoUpstream => "no_upstream".to_owned(),
        UpstreamStatus::Synced => "synced".to_owned(),
        UpstreamStatus::Ahead(n) => format!("ahead {n}"),
        UpstreamStatus::Behind(n) => format!("behind {n}"),
        UpstreamStatus::Diverged { ahead, behind } => format!("diverged +{ahead}/-{behind}"),
    };
    let file_status = match git.file_status {
        FileGitStatus::Clean => "clean",
        FileGitStatus::Modified => "modified",
        FileGitStatus::UntrackedOrNoRepo => "untracked",
        FileGitStatus::Staged => "staged",
        FileGitStatus::Conflict => "conflicted",
    };
    let mut out = String::from("{\"branch\":");
    push_opt_string(&mut out, branch);
    out.push_str(",\"head_sha\":");
    push_opt_string(&mut out, sha);
    let _ = write!(
        out,
        ",\"is_detached\":{detached},\"is_rebasing\":{rebasing},\"upstream\":"
    );
    push_json_string(&mut out, &upstream);
    out.push_str(",\"file_status\":");
    push_json_string(&mut out, file_status);
    out.push('}');
    out
}

fn push_opt_string(out: &mut String, text: Option<&str>) {
    match text {
        Some(text) => push_json_string(out, text),
        None => out.push_str("null"),
    }
}

pub(crate) fn push_json_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::{block_json, MAX_BLOCK_CONTENT_BYTES};

    // mutant: M416-source-line-id-offset - resolve a line block at byte zero and the nonzero source line assertions fail.
    #[test]
    // traceability: F-024-EVT-02 - line block IDs in brokerage deltas resolve to source content.
    fn block_json_resolves_source_line_ids() {
        let rope = editxr_document::DocumentRope::from_bytes(b"intro\n# Heading\nbody\n")
            .expect("fixture is valid UTF-8");

        let (body, offset) = block_json("workspace", 7, &rope, "blk_line_0", Some("anchor"))
            .expect("line block emitted by a change delta is readable");
        assert_eq!(offset, 0);
        assert!(body.contains("\"block_id\":\"blk_line_0\""));
        assert!(body.contains("\"kind\":\"paragraph\""));
        assert!(body.contains("\"content\":\"intro\\n\""));
        assert!(body.contains("\"anchor_id\":\"anchor\""));
        assert!(block_json("workspace", 7, &rope, "blk_line_1", None).is_none());
        assert!(block_json("workspace", 7, &rope, "blk_line_2", None).is_none());
        assert!(block_json("workspace", 7, &rope, "blk_line_00", None).is_none());
        assert!(block_json("workspace", 7, &rope, "blk_line_99", None).is_none());
    }

    // mutant: M416-outline-line-cap-bypassed - remove the line cap and the over-limit line is serialized.
    // mutant: M416-outline-heading-cap-bypassed - remove the heading cap and the over-limit heading is serialized.
    // traceability: F-024-EVT-02 - block JSON refuses source lines above its byte budget.
    #[test]
    fn block_json_refuses_line_content_over_the_exact_byte_limit() {
        let exact = format!("{}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 1));
        let exact_rope = editxr_document::DocumentRope::from_bytes(exact.as_bytes())
            .expect("exact-limit fixture is valid UTF-8");
        assert!(
            block_json("workspace", 1, &exact_rope, "blk_line_0", None).is_some(),
            "line content at the byte limit remains readable"
        );

        let over = format!("{}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES));
        let over_rope = editxr_document::DocumentRope::from_bytes(over.as_bytes())
            .expect("over-limit fixture is valid UTF-8");
        assert!(
            block_json("workspace", 1, &over_rope, "blk_line_0", None).is_none(),
            "line content one byte over the limit is not serialized"
        );

        let exact_heading = format!("# {}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 3));
        assert_eq!(exact_heading.len(), MAX_BLOCK_CONTENT_BYTES);
        let exact_heading_rope =
            editxr_document::DocumentRope::from_bytes(exact_heading.as_bytes())
                .expect("exact heading fixture is valid UTF-8");
        assert!(
            block_json("workspace", 1, &exact_heading_rope, "blk_head_0", None).is_some(),
            "heading content at the byte limit remains readable"
        );

        let over_heading = format!("# {}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 2));
        assert_eq!(over_heading.len(), MAX_BLOCK_CONTENT_BYTES + 1);
        let over_heading_rope = editxr_document::DocumentRope::from_bytes(over_heading.as_bytes())
            .expect("over-limit heading fixture is valid UTF-8");
        assert!(
            block_json("workspace", 1, &over_heading_rope, "blk_head_0", None).is_none(),
            "heading content one byte over the limit is not serialized"
        );
    }
}
