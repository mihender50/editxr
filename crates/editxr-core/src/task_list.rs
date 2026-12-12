//! Task List Interaction (F-038).
//!
//! Enforces:
//! - F-038-UBI-01: Task List Interaction preserves canonical rope, revision checks, and single-writer reducer.
//! - F-038-UNW-01: Failed preconditions preserve canonical document state without partial mutation.

use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRange, AnchorRef, AnchorTable, BufferRevision, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

/// Checkbox state of a Markdown task item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// Unchecked task checkbox (`- [ ] `).
    Unchecked,
    /// Checked task checkbox (`- [x] `).
    Checked,
}

/// Identifies task checkbox marker in a line.
///
/// Returns (`current_state`, `marker_start_offset`, `marker_end_offset`).
#[must_use]
pub fn parse_task_marker(line: &str) -> Option<(TaskState, usize, usize)> {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();

    // Check for unordered list prefix "- " or "* "
    let (_marker_char, rest) = if let Some(r) = trimmed.strip_prefix("- ") {
        ('-', r)
    } else {
        let r = trimmed.strip_prefix("* ")?;
        ('*', r)
    };

    if let Some(_after_cb) = rest.strip_prefix("[ ] ") {
        // "- [ ] " is 6 bytes
        let start = indent_len;
        let end = indent_len + 6;
        Some((TaskState::Unchecked, start, end))
    } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") {
        let start = indent_len;
        let end = indent_len + 6;
        Some((TaskState::Checked, start, end))
    } else {
        None
    }
}

/// Toggles task checkbox state in a line, canonicalizing to lowercase `[x]` when checked (F-038).
#[must_use]
pub fn toggle_task_line(line: &str) -> Option<(String, TaskState)> {
    let (current, start, end) = parse_task_marker(line)?;
    let indent = &line[..start];
    let marker_char = line[start..].chars().next().unwrap_or('-');
    let rest = &line[end..];

    match current {
        TaskState::Unchecked => {
            let new_line = format!("{indent}{marker_char} [x] {rest}");
            Some((new_line, TaskState::Checked))
        }
        TaskState::Checked => {
            let new_line = format!("{indent}{marker_char} [ ] {rest}");
            Some((new_line, TaskState::Unchecked))
        }
    }
}

/// Builds a single transaction that toggles a task marker on a line (F-038).
pub fn build_task_toggle_transaction(
    line_start_byte: usize,
    line: &str,
    base_revision: BufferRevision,
    anchors: &mut AnchorTable,
) -> Option<Transaction> {
    let (current, start, end) = parse_task_marker(line)?;
    let marker_char = line[start..].chars().next().unwrap_or('-');
    let new_marker = match current {
        TaskState::Unchecked => format!("{marker_char} [x] "),
        TaskState::Checked => format!("{marker_char} [ ] "),
    };

    let start_anchor_id = AnchorId(format!("task_start_{line_start_byte}"));
    let end_anchor_id = AnchorId(format!("task_end_{line_start_byte}"));

    let _ = anchors.insert_anchor(Anchor {
        id: start_anchor_id.clone(),
        affinity: Affinity::Before,
        position: LogicalPosition::ByteOffset(line_start_byte + start),
    });
    let _ = anchors.insert_anchor(Anchor {
        id: end_anchor_id.clone(),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(line_start_byte + end),
    });

    Some(Transaction {
        id: TransactionId("tx-task-toggle".to_string()),
        base_revision,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::HumanInput,
        ops: vec![EditOp::ReplaceRange {
            range: AnchorRange {
                start: AnchorRef {
                    anchor_id: start_anchor_id,
                    affinity: Affinity::Before,
                },
                end: AnchorRef {
                    anchor_id: end_anchor_id,
                    affinity: Affinity::After,
                },
            },
            text: new_marker,
        }],
    })
}
