#[cfg(unix)]
const MAX_BROKERAGE_DOCUMENT_BYTES: usize = 1024 * 1024;
#[cfg(unix)]
const MAX_BROKERAGE_REVISIONS: u64 = 128;
#[cfg(unix)]
const MAX_BROKERAGE_BLOCKS: usize = 128;
#[cfg(unix)]
const MAX_BROKERAGE_EDITS: usize = 128;
#[cfg(unix)]
const MAX_BROKERAGE_EDIT_BYTES: usize = 2 * MAX_BROKERAGE_DOCUMENT_BYTES;
#[cfg(unix)]
const MAX_BROKERAGE_LINES: usize = 65_536;
#[cfg(unix)]
const MAX_BROKERAGE_REPLAY_WORK_BYTES: usize = 96 * 1024 * 1024;

#[cfg(unix)]
fn brokerage_block_count_within_limit(
    count: usize,
    operation: &str,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    if count > MAX_BROKERAGE_BLOCKS {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            format!("{operation} exceeds the 128-heading response limit"),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn brokerage_outline_within_limits(
    rope: &editxr_document::DocumentRope,
    operation: &str,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

    if rope.len_lines() > MAX_BROKERAGE_LINES {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            format!("{operation} exceeds the 65536-line outline scan limit"),
        ));
    }
    let mut headings = 0usize;
    for line_index in 0..rope.len_lines() {
        let Some(line) = rope.line_to_string(line_index) else {
            continue;
        };
        let trimmed = line.trim_start();
        let hashes = trimmed
            .chars()
            .take_while(|character| *character == '#')
            .count();
        // Keep this predicate byte-for-byte aligned with
        // editxr_ipc::service::extract_headings: both require a literal space
        // after the 1..=6 marker run (so `#\tTitle` is not an outline block).
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            headings += 1;
            brokerage_block_count_within_limit(headings, operation)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::cast_precision_loss)] // Revisions and offsets are checked against bounded JSON-safe values.
fn brokerage_outline_response_json(
    response: &editxr_ipc::brokerage::OutlineResponse,
) -> editxr_ipc::json::JsonValue {
    use editxr_ipc::json::JsonValue;

    let descriptor = &response.descriptor;
    JsonValue::Object(vec![
        (
            "workspace_id".into(),
            JsonValue::String(descriptor.workspace.clone()),
        ),
        (
            "revision".into(),
            JsonValue::Number(descriptor.revision.get() as f64),
        ),
        (
            "headings".into(),
            JsonValue::Array(
                response
                    .headings
                    .iter()
                    .map(|heading| {
                        JsonValue::Object(vec![
                            ("block_id".into(), JsonValue::String(heading.block_id.clone())),
                            ("level".into(), JsonValue::Number(f64::from(heading.level))),
                            ("title".into(), JsonValue::String(heading.title.clone())),
                            ("line".into(), JsonValue::Number(heading.line as f64)),
                            (
                                "byte_start".into(),
                                JsonValue::Number(heading.byte_range.0 as f64),
                            ),
                            (
                                "byte_end".into(),
                                JsonValue::Number(heading.byte_range.1 as f64),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "descriptor".into(),
            JsonValue::Object(vec![
                (
                    "revision".into(),
                    JsonValue::Number(descriptor.revision.get() as f64),
                ),
                (
                    "workspace".into(),
                    JsonValue::String(descriptor.workspace.clone()),
                ),
                (
                    "block_ids".into(),
                    JsonValue::Array(
                        descriptor
                            .block_ids
                            .iter()
                            .cloned()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                (
                    "completeness".into(),
                    JsonValue::String(context_completeness_wire(descriptor.completeness).into()),
                ),
                (
                    "total_bytes".into(),
                    JsonValue::Number(descriptor.total_bytes as f64),
                ),
                (
                    "is_truncated".into(),
                    JsonValue::Bool(descriptor.is_truncated),
                ),
            ]),
        ),
    ])
}

/// The wire string of a descriptor's completeness, from its one source (`ContextCompleteness`).
#[cfg(unix)]
fn context_completeness_wire(completeness: editxr_ipc::brokerage::ContextCompleteness) -> &'static str {
    match completeness {
        editxr_ipc::brokerage::ContextCompleteness::Exact => "exact",
        editxr_ipc::brokerage::ContextCompleteness::BoundedNeighborhood => "bounded_neighborhood",
        editxr_ipc::brokerage::ContextCompleteness::OutlineOnly => "outline_only",
        editxr_ipc::brokerage::ContextCompleteness::Truncated => "truncated",
    }
}

/// The outline response cut to its first `keep` headings, marked truncated (F-024-UNW-01): the
/// descriptor's block IDs and byte measure describe exactly the headings returned.
#[cfg(unix)]
fn truncated_outline(
    response: &editxr_ipc::brokerage::OutlineResponse,
    keep: usize,
) -> editxr_ipc::brokerage::OutlineResponse {
    let mut cut = response.clone();
    cut.headings.truncate(keep);
    cut.descriptor.block_ids.truncate(keep);
    cut.descriptor.total_bytes = cut.headings.iter().map(|h| h.title.len() + 8).sum();
    cut.descriptor.completeness = editxr_ipc::brokerage::ContextCompleteness::Truncated;
    cut.descriptor.is_truncated = true;
    cut
}

/// Routes brokerage reads from the local socket through `ContextBroker` helpers.
#[cfg(unix)]
fn brokerage_socket_read(
    state: &mut EditorState,
    request: &editxr_core::command::RpcRequest,
) -> Option<String> {
    match request {
        editxr_core::command::RpcRequest::DocumentOutline => {
            Some(brokerage_outline_body(state))
        }
        editxr_core::command::RpcRequest::DocumentGetBlock { block_id } => {
            Some(brokerage_block_body(state, block_id))
        }
        editxr_core::command::RpcRequest::DocumentNeighborhood {
            block_id,
            radius,
            byte_budget,
        } => Some(brokerage_neighborhood_body(
            state,
            block_id,
            *radius,
            *byte_budget,
        )),
        editxr_core::command::RpcRequest::DocumentChangesSince { since_revision } => {
            Some(brokerage_changes_since_body(
                state,
                *since_revision,
            ))
        }
        _ => None,
    }
}

/// Runs `ContextBroker`'s outline query against the live reducer state.
///
/// The large-file admission and the safe-JSON revision check refuse before any outline is built.
/// There is no document-size, line or heading-count refusal: those bounds belong to `changes_since`,
/// and main serves these outlines today (review B1). An outline whose response exceeds the IPC
/// frame is truncated explicitly to the longest heading prefix that fits (F-024-UNW-01); it is
/// refused only when not even an empty outline fits.
fn brokerage_outline_body(state: &mut EditorState) -> String {
    brokerage_outline_body_bounded(state, editxr_ipc::MAX_UNPAGED_RESPONSE_BYTES)
}

#[cfg(unix)]
fn brokerage_outline_body_bounded(state: &mut EditorState, frame_limit: usize) -> String {
    use editxr_ipc::brokerage::ContextBroker;
    use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};
    use editxr_ipc::service::CoreControlService;
    use std::sync::{Arc, RwLock};

    if !state.are_full_mcp_reads_enabled() {
        return "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}".into();
    }
    let current = state.document.revision();
    if current.get() > 9_007_199_254_740_991 {
        return brokerage_error_body(&ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "document.get_outline revision exceeds the safe JSON integer range",
        ));
    }

    let workspace = state.workspace_id().unwrap_or("default").to_owned();
    let broker_result = {
        let service = Arc::new(RwLock::new(CoreControlService::new(state)));
        let broker = ContextBroker::new(service, workspace);
        broker.get_outline()
    };
    let response = match broker_result {
        Ok(response) => response,
        Err(error) => return brokerage_error_body(&error),
    };
    let body = brokerage_outline_response_json(&response).serialize();
    if body.len() <= frame_limit {
        return body;
    }
    // Longest STRICT heading prefix whose truncated response fits the frame: keeping every heading
    // is not a truncation (the marked-truncated form is a few bytes shorter than the full one, so
    // it could otherwise "fit" while claiming a cut that did not happen). The serialized size grows
    // with the prefix length, so a binary search over 0..len finds it.
    let refuse = || {
        brokerage_error_body(&ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "document.get_outline exceeds the IPC response byte limit",
        ))
    };
    if response.headings.is_empty() {
        return refuse();
    }
    let fits = |keep: usize| {
        let body = brokerage_outline_response_json(&truncated_outline(&response, keep)).serialize();
        (body.len() <= frame_limit).then_some(body)
    };
    let Some(mut best) = fits(0) else {
        return refuse();
    };
    let (mut lo, mut hi) = (0usize, response.headings.len() - 1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if let Some(body) = fits(mid) {
            best = body;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    best
}

#[cfg(unix)]
#[allow(clippy::cast_precision_loss)] // The revision is checked against the safe JSON integer range below.
#[allow(clippy::too_many_lines)] // Keep broker lookup, live-contract fields, and FIFO registration together.
fn brokerage_block_body(state: &mut EditorState, block_id: &str) -> String {
    use editxr_ipc::brokerage::{BlockLookupResult, ContextBroker};
    use editxr_ipc::json::JsonValue;
    use editxr_ipc::service::CoreControlService;
    use std::sync::{Arc, RwLock};

    if !state.are_full_mcp_reads_enabled() {
        return "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}".into();
    }
    if state.selection_publication.is_some() {
        return "{\"error\":{\"code\":1005,\"message\":\"selection publication pending\"}}".into();
    }
    if state.document.revision().get() > 9_007_199_254_740_991 {
        return brokerage_error_body(&editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "document.get_block revision exceeds the safe JSON integer range",
        ));
    }
    // Same byte-cap refusal as the reducer's DocumentGetBlock arm (before broker/anchor work).
    if editxr_core::outline::block_json(
        state.workspace_id().unwrap_or("default"),
        state.document.revision().get(),
        state.document.rope(),
        block_id,
        None,
    )
    .is_none()
        && editxr_core::outline::headings(state.document.rope())
            .iter()
            .any(|heading| heading.block_id == block_id)
    {
        return "{\"error\":{\"code\":1006,\"message\":\"document.get_block content exceeds the 65536-byte limit\"}}"
            .into();
    }
    let workspace = state.workspace_id().unwrap_or("default").to_owned();
    let result = {
        let service = Arc::new(RwLock::new(CoreControlService::new(state)));
        ContextBroker::new(service, workspace).get_block(block_id)
    };
    let descriptor_json = |descriptor: &editxr_ipc::brokerage::ContextDescriptor| {
        JsonValue::Object(vec![
            (
                "revision".into(),
                JsonValue::Number(descriptor.revision.get() as f64),
            ),
            (
                "workspace".into(),
                JsonValue::String(descriptor.workspace.clone()),
            ),
            (
                "block_ids".into(),
                JsonValue::Array(
                    descriptor
                        .block_ids
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            ),
            (
                "completeness".into(),
                JsonValue::String(context_completeness_wire(descriptor.completeness).into()),
            ),
            (
                "total_bytes".into(),
                JsonValue::Number(descriptor.total_bytes as f64),
            ),
            (
                "is_truncated".into(),
                JsonValue::Bool(descriptor.is_truncated),
            ),
        ])
    };
    match result {
        Ok(BlockLookupResult::Found {
            block_id,
            content: _,
            descriptor,
        }) => {
            let revision = descriptor.revision.get();
            let workspace_id = state.workspace_id().unwrap_or("default");
            let anchor_id = state
                .document_key
                .map(|key| editxr_core::ipc_block_anchor_id(key, revision, &block_id));
            let Some((body, byte_offset)) = editxr_core::outline::block_json(
                workspace_id,
                revision,
                state.document.rope(),
                &block_id,
                anchor_id.as_deref(),
            ) else {
                return "{\"error\":{\"code\":1004,\"message\":\"INVALID_ANCHOR: stable block not found\"}}".into();
            };
            if let Some(anchor_id) = anchor_id.as_deref() {
                editxr_core::register_ipc_block_anchor(state, anchor_id, byte_offset);
            }
            let Ok(mut value) = JsonValue::parse(&body) else {
                return "{\"error\":{\"code\":1004,\"message\":\"INVALID_ANCHOR: stable block not found\"}}".into();
            };
            let JsonValue::Object(fields) = &mut value else {
                return "{\"error\":{\"code\":1004,\"message\":\"INVALID_ANCHOR: stable block not found\"}}".into();
            };
            fields.push(("descriptor".into(), descriptor_json(&descriptor)));
            value.serialize()
        }
        Ok(BlockLookupResult::Invalidated {
            block_id,
            reason,
            suggested_rediscovery_path,
        }) => JsonValue::Object(vec![(
            "error".into(),
            JsonValue::Object(vec![
                ("code".into(), JsonValue::Number(1004.0)),
                (
                    "message".into(),
                    JsonValue::String(format!("INVALID_ANCHOR: {reason}")),
                ),
                (
                    "data".into(),
                    JsonValue::Object(vec![
                        ("block_id".into(), JsonValue::String(block_id)),
                        (
                            "suggested_rediscovery_path".into(),
                            JsonValue::String(suggested_rediscovery_path),
                        ),
                    ]),
                ),
            ]),
        )])
        .serialize(),
        Err(error) => brokerage_error_body(&error),
    }
}

#[cfg(unix)]
#[allow(clippy::cast_precision_loss)] // The revision is checked against the safe JSON integer range below.
#[allow(clippy::too_many_lines)] // Build the bounded response and its overflow fallback together.
fn brokerage_neighborhood_body(
    state: &mut EditorState,
    block_id: &str,
    radius: usize,
    byte_budget: usize,
) -> String {
    use editxr_ipc::brokerage::ContextBroker;
    use editxr_ipc::json::JsonValue;
    use editxr_ipc::service::CoreControlService;
    use std::sync::{Arc, RwLock};
    if !state.are_full_mcp_reads_enabled() {
        return "{\"error\":{\"code\":1003,\"message\":\"CAPABILITY_DENIED: full-document MCP reads disabled in large-file mode\"}}".into();
    }
    if state.document.revision().get() > 9_007_199_254_740_991 {
        return brokerage_error_body(&editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "document.get_neighborhood revision exceeds the safe JSON integer range",
        ));
    }
    let workspace = state.workspace_id().unwrap_or("default").to_owned();
    let response = {
        let service = Arc::new(RwLock::new(CoreControlService::new(state)));
        ContextBroker::new(service, workspace).get_bounded_neighborhood(
            block_id,
            radius.min(128),
            byte_budget.min(65_536),
        )
    };
    match response {
        Ok(response) => {
            let body = JsonValue::Object(vec![
                (
                    "center_block_id".into(),
                    JsonValue::String(response.center_block_id.clone()),
                ),
                (
                    "content".into(),
                    JsonValue::String(response.content.clone()),
                ),
                (
                    "included_blocks".into(),
                    JsonValue::Array(
                        response
                            .included_blocks
                            .iter()
                            .cloned()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                (
                    "descriptor".into(),
                    JsonValue::Object(vec![
                        (
                            "revision".into(),
                            JsonValue::Number(response.descriptor.revision.get() as f64),
                        ),
                        (
                            "workspace".into(),
                            JsonValue::String(response.descriptor.workspace.clone()),
                        ),
                        (
                            "block_ids".into(),
                            JsonValue::Array(
                                response
                                    .descriptor
                                    .block_ids
                                    .iter()
                                    .cloned()
                                    .map(JsonValue::String)
                                    .collect(),
                            ),
                        ),
                        (
                            "completeness".into(),
                            JsonValue::String(
                                context_completeness_wire(response.descriptor.completeness).into(),
                            ),
                        ),
                        (
                            "total_bytes".into(),
                            JsonValue::Number(response.descriptor.total_bytes as f64),
                        ),
                        (
                            "is_truncated".into(),
                            JsonValue::Bool(response.descriptor.is_truncated),
                        ),
                    ]),
                ),
            ])
            .serialize();
            if body.len() <= 65_536 {
                return body;
            }
            JsonValue::Object(vec![
                (
                    "center_block_id".into(),
                    JsonValue::String(response.center_block_id),
                ),
                ("content".into(), JsonValue::String(String::new())),
                ("included_blocks".into(), JsonValue::Array(Vec::new())),
                (
                    "descriptor".into(),
                    JsonValue::Object(vec![
                        (
                            "revision".into(),
                            JsonValue::Number(response.descriptor.revision.get() as f64),
                        ),
                        (
                            "workspace".into(),
                            JsonValue::String(response.descriptor.workspace),
                        ),
                        ("block_ids".into(), JsonValue::Array(Vec::new())),
                        ("completeness".into(), JsonValue::String("truncated".into())),
                        ("total_bytes".into(), JsonValue::Number(0.0)),
                        ("is_truncated".into(), JsonValue::Bool(true)),
                    ]),
                ),
            ])
            .serialize()
        }
        Err(error)
            if matches!(
                error.code,
                editxr_ipc::protocol::ErrorCode::Application(
                    editxr_ipc::protocol::ApplicationErrorCode::InvalidAnchor
                )
            ) =>
        {
            let rev = state.document.revision().get();
            JsonValue::Object(vec![(
                "error".into(),
                JsonValue::Object(vec![
                    ("code".into(), JsonValue::Number(1004.0)),
                    (
                        "message".into(),
                        JsonValue::String(
                            "INVALID_ANCHOR: Block not found in active document tree".into(),
                        ),
                    ),
                    (
                        "data".into(),
                        JsonValue::Object(vec![
                            ("block_id".into(), JsonValue::String(block_id.to_owned())),
                            (
                                "suggested_rediscovery_path".into(),
                                JsonValue::String(format!(
                                    "Query document_outline at revision {rev} to re-index blocks"
                                )),
                            ),
                        ]),
                    ),
                ]),
            )])
            .serialize()
        }
        Err(error) => brokerage_error_body(&error),
    }
}

#[cfg(test)]
mod outline_tests {
    use super::brokerage_outline_body;
    use editxr_core::state::EditorState;

    // mutant: M1051-outline-large-file-bypass - remove the full-document admission guard and this test receives headings.
    #[test]
    // traceability: F-024-UNW-01 - ContextBroker outline keeps the existing large-file read denial.
    fn brokerage_outline_adapter_preserves_large_file_read_admission() {
        let mut state = EditorState::default();
        state.apply_size_degradation(51 * 1024 * 1024);
        let revision_before = state.document.revision();
        let response = brokerage_outline_body(&mut state);
        assert!(
            response.contains("\"code\":1003"),
            "large-file read was not denied: {response}"
        );
        assert!(
            !response.contains("headings"),
            "large-file refusal exposed outline metadata: {response}"
        );
        assert_eq!(state.document.revision(), revision_before);
    }
}

#[cfg(unix)]
fn brokerage_edit_count_within_limit(
    count: usize,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    if count > MAX_BROKERAGE_EDITS {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the 128-edit work limit",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn brokerage_request_within_limits(
    large_file_mode: bool,
    document_bytes: usize,
    base_revision: u64,
    current_revision: u64,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

    if base_revision > current_revision {
        return Err(ProtocolError::invalid_params(
            "since_revision is newer than the current document revision",
        ));
    }
    if large_file_mode || document_bytes > MAX_BROKERAGE_DOCUMENT_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "changes_since is unavailable for documents over 1 MiB or in large-file mode",
        ));
    }
    if current_revision - base_revision > MAX_BROKERAGE_REVISIONS {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "changes_since spans more than 128 revisions",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn brokerage_forward_edits_are_ordered(edits: &[editxr_document::SourceEdit]) -> bool {
    let mut previous_end = 0;
    for edit in edits {
        if edit.byte_range.start > edit.byte_range.end || edit.byte_range.start < previous_end {
            return false;
        }
        previous_end = edit.byte_range.end;
    }
    true
}

#[cfg(unix)]
fn brokerage_revision_edits_within_limits(
    cumulative_edits: usize,
    cumulative_bytes: usize,
    edits: &[editxr_document::SourceEdit],
) -> Result<(usize, usize), editxr_ipc::protocol::ProtocolError> {
    let count = cumulative_edits.checked_add(edits.len()).ok_or_else(|| {
        editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the 128-edit work limit",
        )
    })?;
    // Reject by slice length before scanning edit contents, checking order, or
    // remapping any prior ranges through this transaction.
    brokerage_edit_count_within_limit(count)?;
    let changed_bytes = edits.iter().try_fold(0usize, |total, edit| {
        total
            .checked_add(edit.removed.len())
            .and_then(|total| total.checked_add(edit.inserted.len()))
    });
    let total_bytes = changed_bytes.and_then(|bytes| cumulative_bytes.checked_add(bytes));
    if total_bytes.is_none_or(|bytes| bytes > MAX_BROKERAGE_EDIT_BYTES) {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the cumulative 2 MiB edit-byte work limit",
        ));
    }
    if !brokerage_forward_edits_are_ordered(edits) {
        return Err(brokerage_stale_changes_error(
            "since_revision has invalid edit ordering; refresh the outline and resume at the current revision",
        ));
    }
    Ok((
        count,
        total_bytes.expect("bounded total bytes were checked above"),
    ))
}

#[cfg(unix)]
fn brokerage_line_break_counts(text: &str) -> [usize; 8] {
    let mut counts = [0usize; 8];
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let slot = match ch {
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                0 // CRLF
            }
            '\r' => 1,
            '\n' => 2,
            '\u{000b}' => 3,
            '\u{000c}' => 4,
            '\u{0085}' => 5,
            '\u{2028}' => 6,
            '\u{2029}' => 7,
            _ => continue,
        };
        counts[slot] = counts[slot].saturating_add(1);
    }
    counts
}

#[cfg(unix)]
fn map_change_offset(
    offset: usize,
    affinity_after: bool,
    edits: &[editxr_document::SourceEdit],
) -> Option<usize> {
    if !brokerage_forward_edits_are_ordered(edits) {
        return None;
    }
    let (mut grown, mut shrunk) = (0usize, 0usize);
    for edit in edits {
        let start = edit.byte_range.start;
        let end = edit.byte_range.end;
        if offset < start || (offset == start && !affinity_after) {
            break;
        }
        if offset > end || (offset == end && affinity_after) {
            grown = grown.checked_add(edit.inserted.len())?;
            shrunk = shrunk.checked_add(edit.removed.len())?;
            continue;
        }
        let mapped_start = start.checked_add(grown)?.checked_sub(shrunk)?;
        return if affinity_after {
            mapped_start.checked_add(edit.inserted.len())
        } else {
            Some(mapped_start)
        };
    }
    offset.checked_add(grown)?.checked_sub(shrunk)
}

#[cfg(unix)]
fn map_change_range(
    range: (usize, usize),
    edits: &[editxr_document::SourceEdit],
) -> Option<(usize, usize)> {
    Some((
        map_change_offset(range.0, false, edits)?,
        map_change_offset(range.1, true, edits)?,
    ))
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
struct BrokerageChangedRange {
    start: usize,
    end: usize,
    // Replacing/removing text after a line break can collapse the final changed
    // byte to the next row's start. Preserve that fact through later remaps.
    include_end_row: bool,
}

#[cfg(unix)]
fn brokerage_removed_suffix_touches_row(removed: &str) -> bool {
    let last_break_end = removed
        .char_indices()
        .filter_map(|(index, ch)| {
            matches!(
                ch,
                '\r' | '\n' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
            )
            .then_some(index + ch.len_utf8())
        })
        .next_back();
    last_break_end.is_some_and(|index| removed[index..].chars().next().is_some())
}

#[cfg(unix)]
fn brokerage_is_crlf_boundary(bytes: &[u8], boundary: usize) -> bool {
    boundary > 0
        && boundary < bytes.len()
        && bytes.get(boundary - 1) == Some(&b'\r')
        && bytes.get(boundary) == Some(&b'\n')
}

#[cfg(unix)]
fn brokerage_line_for_byte(
    rope: &editxr_document::DocumentRope,
    byte: usize,
) -> (usize, usize, usize) {
    let mut low = 0usize;
    let mut high = rope.len_lines();
    let mut comparisons = 0usize;
    let mut next_row_start = rope.len_bytes();
    while low < high {
        comparisons += 1;
        let middle = low + (high - low) / 2;
        let row_start = rope.byte_of_row(middle);
        if row_start <= byte {
            low = middle + 1;
        } else {
            next_row_start = row_start;
            high = middle;
        }
    }
    (low.saturating_sub(1), comparisons, next_row_start)
}

#[cfg(unix)]
fn brokerage_outline_ids(
    rope: &editxr_document::DocumentRope,
) -> Option<std::collections::BTreeSet<String>> {
    let headings = editxr_ipc::service::extract_headings(rope);
    if headings.len() > MAX_BROKERAGE_BLOCKS {
        return None;
    }
    Some(
        headings
            .into_iter()
            .map(|heading| heading.block_id)
            .collect(),
    )
}

#[cfg(unix)]
fn brokerage_block_ids_are_stable(
    state: &EditorState,
    base_revision: BufferRevision,
    current_headings: &[editxr_ipc::service::OutlineHeading],
) -> bool {
    let mut base_bytes = state.document.rope().to_bytes();
    let relevant = state
        .document
        .history()
        .applied()
        .iter()
        .filter(|entry| entry.after_revision > base_revision);
    // `blk_line_N` is a row identity. Per-edit signatures detect a separator
    // moved between rows even when whole-document totals stay constant; inverse
    // replay checks every intermediate splice and CRLF boundary, catching paired
    // splits/merges inside one transaction. Compare CRLF, CR, LF, and Unicode
    // separators recognized by ropey's optional unicode_lines feature; refusing
    // conservatively keeps row IDs safe if that feature policy changes.
    for entry in relevant.clone() {
        if entry.forward_edits.iter().any(|edit| {
            brokerage_line_break_counts(&edit.removed)
                != brokerage_line_break_counts(&edit.inserted)
        }) {
            return false;
        }
    }
    for entry in relevant.rev() {
        for inverse in entry.inverse_edits.iter().rev() {
            if inverse.byte_range.start > inverse.byte_range.end
                || inverse.byte_range.end > base_bytes.len()
            {
                return false;
            }
            let Some(after_text) = std::str::from_utf8(&base_bytes).ok() else {
                return false;
            };
            let after_line_breaks = brokerage_line_break_counts(after_text);
            if brokerage_is_crlf_boundary(&base_bytes, inverse.byte_range.start)
                || brokerage_is_crlf_boundary(&base_bytes, inverse.byte_range.end)
            {
                return false;
            }
            let restored_len = base_bytes
                .len()
                .checked_sub(inverse.byte_range.end - inverse.byte_range.start)
                .and_then(|len| len.checked_add(inverse.inserted.len()));
            if restored_len.is_none_or(|len| len > MAX_BROKERAGE_DOCUMENT_BYTES) {
                return false;
            }
            base_bytes.splice(
                inverse.byte_range.clone(),
                inverse.inserted.as_bytes().iter().copied(),
            );
            let Some(before_text) = std::str::from_utf8(&base_bytes).ok() else {
                return false;
            };
            let inverse_end = inverse
                .byte_range
                .start
                .saturating_add(inverse.inserted.len());
            if brokerage_line_break_counts(before_text) != after_line_breaks
                || brokerage_is_crlf_boundary(&base_bytes, inverse.byte_range.start)
                || brokerage_is_crlf_boundary(&base_bytes, inverse_end)
            {
                return false;
            }
        }
    }
    let Ok(base_rope) = editxr_document::DocumentRope::from_bytes(&base_bytes) else {
        return false;
    };
    if base_rope.len_lines() != state.document.rope().len_lines() {
        return false;
    }
    let Some(base_ids) = brokerage_outline_ids(&base_rope) else {
        return false;
    };
    base_ids
        == current_headings
            .iter()
            .map(|heading| heading.block_id.clone())
            .collect()
}

#[cfg(unix)]
fn brokerage_replay_work_within_limit(document_bytes: usize, inverse_edit_count: usize) -> bool {
    // Each inverse currently touches the document for UTF-8 validation,
    // separator counting, and Vec splice movement. Budget that work before
    // entering the replay loop so a read-only client cannot monopolize the UI
    // thread with a large historical request.
    const FULL_DOCUMENT_PASSES_PER_EDIT: usize = 5;
    document_bytes
        .checked_mul(inverse_edit_count)
        .and_then(|bytes| bytes.checked_mul(FULL_DOCUMENT_PASSES_PER_EDIT))
        .is_some_and(|bytes| bytes <= MAX_BROKERAGE_REPLAY_WORK_BYTES)
}

#[cfg(unix)]
fn brokerage_stale_changes_error(message: &'static str) -> editxr_ipc::protocol::ProtocolError {
    editxr_ipc::protocol::ProtocolError::new(
        editxr_ipc::protocol::ErrorCode::Application(
            editxr_ipc::protocol::ApplicationErrorCode::RevisionConflict,
        ),
        message,
    )
}

#[cfg(unix)]
fn brokerage_insert_block(
    changed: &mut std::collections::BTreeSet<String>,
    block_id: String,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    if !changed.contains(&block_id) && changed.len() >= MAX_BROKERAGE_BLOCKS {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the 128-block response limit",
        ));
    }
    changed.insert(block_id);
    Ok(())
}

#[cfg(unix)]
fn brokerage_collect_changed_ranges(
    state: &EditorState,
    base_revision: BufferRevision,
    current_revision: BufferRevision,
) -> Result<Vec<BrokerageChangedRange>, editxr_ipc::protocol::ProtocolError> {
    let mut expected = base_revision.get();
    let mut cumulative_edits = 0usize;
    let mut cumulative_bytes = 0usize;
    let mut changed_ranges = Vec::new();
    for entry in state.document.history().applied() {
        if entry.after_revision.get() <= base_revision.get() {
            continue;
        }
        if entry.before_revision.get() != expected
            || entry.after_revision.get() != expected.saturating_add(1)
            || entry.after_revision.get() > current_revision.get()
        {
            return Err(brokerage_stale_changes_error(
                "since_revision is stale; refresh the outline and resume at the current revision",
            ));
        }
        brokerage_append_revision_ranges(
            &mut changed_ranges,
            &mut cumulative_edits,
            &mut cumulative_bytes,
            &entry.forward_edits,
        )?;
        expected = entry.after_revision.get();
    }
    if expected != current_revision.get() {
        return Err(brokerage_stale_changes_error(
            "since_revision is stale; refresh the outline and resume at the current revision",
        ));
    }
    Ok(changed_ranges)
}

#[cfg(unix)]
fn brokerage_append_revision_ranges(
    changed_ranges: &mut Vec<BrokerageChangedRange>,
    cumulative_edits: &mut usize,
    cumulative_bytes: &mut usize,
    edits: &[editxr_document::SourceEdit],
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    // This combined preflight is the production call-site boundary: reject
    // count/byte abuse before order validation or mapping any retained range.
    let (next_edit_count, next_byte_count) =
        brokerage_revision_edits_within_limits(*cumulative_edits, *cumulative_bytes, edits)?;
    let mut remapped = changed_ranges
        .iter()
        .map(|range| {
            let (start, end) = map_change_range((range.start, range.end), edits).ok_or_else(|| {
                brokerage_stale_changes_error(
                    "since_revision edit mapping overflowed; refresh the outline and resume at the current revision",
                )
            })?;
            Ok(BrokerageChangedRange {
                start,
                end,
                include_end_row: range.include_end_row,
            })
        })
        .collect::<Result<Vec<_>, editxr_ipc::protocol::ProtocolError>>()?;
    let (mut grown, mut shrunk) = (0usize, 0usize);
    for edit in edits {
        let start = edit
            .byte_range
            .start
            .checked_add(grown)
            .and_then(|value| value.checked_sub(shrunk))
            .ok_or_else(|| {
                brokerage_stale_changes_error(
                    "since_revision edit mapping overflowed; refresh the outline and resume at the current revision",
                )
            })?;
        let end = start.checked_add(edit.inserted.len()).ok_or_else(|| {
            brokerage_stale_changes_error(
                "since_revision edit mapping overflowed; refresh the outline and resume at the current revision",
            )
        })?;
        // Bounded by the cumulative preflight above: accepted edits across all
        // revisions cannot exceed MAX_BROKERAGE_EDITS, and each adds one range.
        remapped.push(BrokerageChangedRange {
            start,
            end,
            include_end_row: brokerage_removed_suffix_touches_row(&edit.removed),
        });
        grown = grown.checked_add(edit.inserted.len()).ok_or_else(|| {
            brokerage_stale_changes_error(
                "since_revision edit mapping overflowed; refresh the outline and resume at the current revision",
            )
        })?;
        shrunk = shrunk.checked_add(edit.removed.len()).ok_or_else(|| {
            brokerage_stale_changes_error(
                "since_revision edit mapping overflowed; refresh the outline and resume at the current revision",
            )
        })?;
    }
    *changed_ranges = remapped;
    *cumulative_edits = next_edit_count;
    *cumulative_bytes = next_byte_count;
    Ok(())
}

#[cfg(unix)]
fn brokerage_project_preamble_ranges(
    rope: &editxr_document::DocumentRope,
    first_heading_start: usize,
    changed_ranges: &[BrokerageChangedRange],
    changed: &mut std::collections::BTreeSet<String>,
) -> Result<usize, editxr_ipc::protocol::ProtocolError> {
    let mut work_units = 0usize;
    let max_work_units = MAX_BROKERAGE_EDITS * (MAX_BROKERAGE_BLOCKS + 1);
    for change in changed_ranges {
        let (change_start, change_end) = (change.start, change.end);
        work_units = work_units.saturating_add(1);
        if work_units > max_work_units {
            return Err(editxr_ipc::protocol::ProtocolError::new(
                editxr_ipc::protocol::ErrorCode::Application(
                    editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                ),
                "changes_since exceeds the bounded preamble projection work limit",
            ));
        }
        if change_start == change_end {
            if change_start < first_heading_start {
                let (row, lookup_work, _) = brokerage_line_for_byte(rope, change_start);
                work_units = work_units.saturating_add(lookup_work).saturating_add(1);
                if work_units > max_work_units {
                    return Err(editxr_ipc::protocol::ProtocolError::new(
                        editxr_ipc::protocol::ErrorCode::Application(
                            editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                        ),
                        "changes_since exceeds the bounded preamble projection work limit",
                    ));
                }
                brokerage_insert_block(changed, format!("blk_line_{row}"))?;
            }
            continue;
        }
        if change_start >= first_heading_start {
            continue;
        }
        let preamble_end = change_end.min(first_heading_start);
        if change_start >= preamble_end {
            continue;
        }
        let (first_row, first_lookup_work, next_row_start) =
            brokerage_line_for_byte(rope, change_start);
        let (last_row, last_lookup_work) = if preamble_end <= next_row_start {
            (first_row, 0)
        } else {
            let (row, work, _) = brokerage_line_for_byte(rope, preamble_end - 1);
            (row, work)
        };
        work_units = work_units
            .saturating_add(first_lookup_work)
            .saturating_add(last_lookup_work);
        if work_units > max_work_units {
            return Err(editxr_ipc::protocol::ProtocolError::new(
                editxr_ipc::protocol::ErrorCode::Application(
                    editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                ),
                "changes_since exceeds the bounded preamble projection work limit",
            ));
        }
        let row_count = last_row
            .checked_sub(first_row)
            .and_then(|distance| distance.checked_add(1))
            .ok_or_else(|| {
                editxr_ipc::protocol::ProtocolError::new(
                    editxr_ipc::protocol::ErrorCode::Application(
                        editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                    ),
                    "changes_since preamble range is invalid",
                )
            })?;
        if row_count > MAX_BROKERAGE_BLOCKS {
            return Err(editxr_ipc::protocol::ProtocolError::new(
                editxr_ipc::protocol::ErrorCode::Application(
                    editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                ),
                "changes_since exceeds the 128-block response limit",
            ));
        }
        for row in first_row..=last_row {
            work_units = work_units.saturating_add(1);
            if work_units > max_work_units {
                return Err(editxr_ipc::protocol::ProtocolError::new(
                    editxr_ipc::protocol::ErrorCode::Application(
                        editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                    ),
                    "changes_since exceeds the bounded preamble projection work limit",
                ));
            }
            brokerage_insert_block(changed, format!("blk_line_{row}"))?;
        }
        brokerage_project_collapsed_end_row(
            rope,
            first_heading_start,
            change,
            &mut work_units,
            max_work_units,
            changed,
        )?;
    }
    Ok(work_units)
}

#[cfg(unix)]
fn brokerage_project_collapsed_end_row(
    rope: &editxr_document::DocumentRope,
    first_heading_start: usize,
    change: &BrokerageChangedRange,
    work_units: &mut usize,
    max_work_units: usize,
    changed: &mut std::collections::BTreeSet<String>,
) -> Result<(), editxr_ipc::protocol::ProtocolError> {
    if !change.include_end_row || change.end >= first_heading_start {
        return Ok(());
    }
    let (end_row, lookup_work, _) = brokerage_line_for_byte(rope, change.end);
    *work_units = work_units.saturating_add(lookup_work).saturating_add(1);
    if *work_units > max_work_units {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the bounded preamble projection work limit",
        ));
    }
    if rope.byte_of_row(end_row) == change.end {
        brokerage_insert_block(changed, format!("blk_line_{end_row}"))?;
    }
    Ok(())
}

#[cfg(unix)]
fn brokerage_changed_blocks(
    state: &EditorState,
    base_revision: BufferRevision,
    current_revision: BufferRevision,
    headings: &[editxr_ipc::service::OutlineHeading],
) -> Result<Vec<String>, editxr_ipc::protocol::ProtocolError> {
    if base_revision == current_revision {
        return Ok(Vec::new());
    }
    let changed_ranges = brokerage_collect_changed_ranges(state, base_revision, current_revision)?;
    let mut replay_edit_count = 0usize;
    let mut replay_document_bytes = state.document.rope().len_bytes();
    let mut max_replay_document_bytes = replay_document_bytes;
    for entry in state
        .document
        .history()
        .applied()
        .iter()
        .filter(|entry| entry.after_revision > base_revision)
        .rev()
    {
        for inverse in entry.inverse_edits.iter().rev() {
            if inverse.byte_range.start > inverse.byte_range.end
                || inverse.byte_range.end > replay_document_bytes
            {
                return Err(brokerage_stale_changes_error(
                    "since_revision has invalid inverse edit bounds; refresh the outline and resume at the current revision",
                ));
            }
            replay_document_bytes = replay_document_bytes
                .checked_sub(inverse.byte_range.end - inverse.byte_range.start)
                .and_then(|len| len.checked_add(inverse.inserted.len()))
                .ok_or_else(|| {
                    editxr_ipc::protocol::ProtocolError::new(
                        editxr_ipc::protocol::ErrorCode::Application(
                            editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                        ),
                        "changes_since exceeds the bounded replay document size",
                    )
                })?;
            max_replay_document_bytes = max_replay_document_bytes.max(replay_document_bytes);
            replay_edit_count = replay_edit_count.checked_add(1).ok_or_else(|| {
                editxr_ipc::protocol::ProtocolError::new(
                    editxr_ipc::protocol::ErrorCode::Application(
                        editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
                    ),
                    "changes_since exceeds the bounded replay work limit",
                )
            })?;
        }
    }
    if !brokerage_replay_work_within_limit(max_replay_document_bytes, replay_edit_count) {
        return Err(editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "changes_since exceeds the bounded replay work limit",
        ));
    }
    if !brokerage_block_ids_are_stable(state, base_revision, headings) {
        return Err(brokerage_stale_changes_error(
            "since_revision is stale; block IDs may have changed, refresh the outline",
        ));
    }

    let document_bytes = state.document.rope().len_bytes();
    let mut changed = std::collections::BTreeSet::new();
    for (index, heading) in headings.iter().enumerate() {
        let start = heading.byte_range.0;
        let end = headings
            .get(index + 1)
            .map_or(document_bytes, |next| next.byte_range.0);
        let touches_block = changed_ranges.iter().any(|change| {
            let (change_start, change_end) = (change.start, change.end);
            if change_start == change_end {
                change_start >= start && change_start <= end
            } else {
                (change_start < end && change_end > start)
                    || (change.include_end_row && change.end == start)
            }
        });
        if touches_block {
            brokerage_insert_block(&mut changed, heading.block_id.clone())?;
        }
    }
    // Unheaded text before the first heading is represented by source-line
    // blocks. A change range can cross from this preamble into a heading, so
    // classify its intersections independently instead of treating any
    // heading overlap as covering the entire range.
    let first_heading_start = headings
        .first()
        .map_or(document_bytes.saturating_add(1), |heading| {
            heading.byte_range.0
        });
    brokerage_project_preamble_ranges(
        state.document.rope(),
        first_heading_start,
        &changed_ranges,
        &mut changed,
    )?;
    Ok(changed.into_iter().collect())
}

#[cfg(unix)]
#[allow(clippy::cast_precision_loss)] // Request revisions are capped to JS-safe integers and bytes to 1 MiB.
fn brokerage_error_body(error: &editxr_ipc::protocol::ProtocolError) -> String {
    use editxr_ipc::json::JsonValue;
    let fields = if let Some(data) = &error.data {
        vec![
            ("code".into(), JsonValue::Number(error.code.code() as f64)),
            ("message".into(), JsonValue::String(error.message.clone())),
            ("data".into(), data.clone()),
        ]
    } else {
        vec![
            ("code".into(), JsonValue::Number(error.code.code() as f64)),
            ("message".into(), JsonValue::String(error.message.clone())),
        ]
    };
    JsonValue::Object(vec![("error".into(), JsonValue::Object(fields))]).serialize()
}

#[cfg(unix)]
#[allow(clippy::cast_precision_loss)] // Request revisions are capped to JS-safe integers and bytes to 1 MiB.
fn brokerage_changes_response_json(
    response: &editxr_ipc::brokerage::ChangesSinceResponse,
) -> editxr_ipc::json::JsonValue {
    use editxr_ipc::json::JsonValue;
    let descriptor = &response.descriptor;
    let completeness = context_completeness_wire(descriptor.completeness);
    JsonValue::Object(vec![
        (
            "base_revision".into(),
            JsonValue::Number(response.base_revision.get() as f64),
        ),
        (
            "current_revision".into(),
            JsonValue::Number(response.current_revision.get() as f64),
        ),
        (
            "changed_blocks".into(),
            JsonValue::Array(
                response
                    .changed_blocks
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
        (
            "invalidated_blocks".into(),
            JsonValue::Array(
                response
                    .invalidated_blocks
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        ),
        (
            "summary".into(),
            JsonValue::String(response.summary.clone()),
        ),
        (
            "descriptor".into(),
            JsonValue::Object(vec![
                (
                    "revision".into(),
                    JsonValue::Number(descriptor.revision.get() as f64),
                ),
                (
                    "workspace".into(),
                    JsonValue::String(descriptor.workspace.clone()),
                ),
                (
                    "block_ids".into(),
                    JsonValue::Array(
                        descriptor
                            .block_ids
                            .iter()
                            .cloned()
                            .map(JsonValue::String)
                            .collect(),
                    ),
                ),
                (
                    "completeness".into(),
                    JsonValue::String(completeness.into()),
                ),
                (
                    "total_bytes".into(),
                    JsonValue::Number(descriptor.total_bytes as f64),
                ),
                (
                    "is_truncated".into(),
                    JsonValue::Bool(descriptor.is_truncated),
                ),
            ]),
        ),
    ])
}

/// Runs the existing F-024 brokerage on live reducer state and encodes a
/// bounded metadata-only response. Requests are refused before outline
/// extraction when the document, revision window, or response could exceed
/// the explicit limits below; large-file mode is never bypassed.
#[cfg(unix)]
fn brokerage_changes_since_body(state: &mut EditorState, since: BufferRevision) -> String {
    use editxr_ipc::brokerage::ContextBroker;
    use editxr_ipc::service::CoreControlService;
    use std::sync::{Arc, RwLock};

    // Request revisions are limited to JSON's exact integer range by the
    // listener, so response revisions cannot silently alias a neighboring
    // request revision.

    let current = state.document.revision();
    if let Err(error) = brokerage_request_within_limits(
        state.is_large_file_mode(),
        state.document.rope().len_bytes(),
        since.get(),
        current.get(),
    ) {
        return brokerage_error_body(&error);
    }
    if current.get() > 9_007_199_254_740_991 {
        return brokerage_error_body(&editxr_ipc::protocol::ProtocolError::new(
            editxr_ipc::protocol::ErrorCode::Application(
                editxr_ipc::protocol::ApplicationErrorCode::ResourceLimit,
            ),
            "current revision exceeds the safe JSON integer range",
        ));
    }
    if since != current {
        if let Err(error) = brokerage_outline_within_limits(state.document.rope(), "changes_since")
        {
            return brokerage_error_body(&error);
        }
    }
    let workspace = state.workspace_id().unwrap_or("default").to_owned();
    let broker_result = (|| {
        let service = Arc::new(RwLock::new(CoreControlService::new(state)));
        let broker = ContextBroker::new(service, workspace);
        let response = broker.get_changes_since(since)?;
        let headings = if since == current {
            None
        } else {
            Some(broker.get_outline()?.headings)
        };
        Ok::<_, editxr_ipc::protocol::ProtocolError>((response, headings))
    })();
    let (mut response, headings) = match broker_result {
        Ok(result) => result,
        Err(error) => return brokerage_error_body(&error),
    };
    if let Some(headings) = headings {
        response.changed_blocks = match brokerage_changed_blocks(state, since, current, &headings) {
            Ok(blocks) => blocks,
            Err(error) => return brokerage_error_body(&error),
        };
    } else {
        response.changed_blocks.clear();
    }
    // This slice has no persisted invalidation index. It reports no deleted
    // IDs rather than inventing them.
    response.invalidated_blocks.clear();
    response.current_revision = current;
    response.descriptor.revision = current;
    response
        .descriptor
        .block_ids
        .clone_from(&response.changed_blocks);
    response.summary = format!(
        "Changes between revision {} and {}: {} changed blocks, {} invalidated blocks",
        since.get(),
        current.get(),
        response.changed_blocks.len(),
        response.invalidated_blocks.len()
    );
    response.descriptor.total_bytes = response.summary.len();
    brokerage_changes_response_json(&response).serialize()
}
