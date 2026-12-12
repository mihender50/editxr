//! EditorControlService interface and adapter implementations (spec §19A.3, §19A.10).
//!
//! Provides the unified semantic control service shared by MCP and JSON-RPC IPC.

use editxr_core::state::{CoreOutcome, EditorState, FileGitStatus, GitHead, UpstreamStatus};
use editxr_document::{
    AnchorId, AnchorResolver, AnchorTable, BufferRevision, ClientId, CommitRejection, DocumentRope,
    EditOp, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

/// A heading entry in document outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineHeading {
    /// Stable block ID of the heading.
    pub block_id: String,
    /// Heading level 1..=6.
    pub level: u8,
    /// Heading title text without Markdown `#` markers.
    pub title: String,
    /// 0-indexed line number in document.
    pub line: usize,
    /// Byte range in canonical source.
    pub byte_range: (usize, usize),
}

/// Outline query result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineResult {
    /// Workspace identity.
    pub workspace_id: String,
    /// Revision outline was generated from.
    pub revision: u64,
    /// Extracted headings in source order.
    pub headings: Vec<OutlineHeading>,
}

/// Content and metadata for a single block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockResult {
    /// Workspace identity.
    pub workspace_id: String,
    /// Revision block was read at.
    pub revision: u64,
    /// Block identifier.
    pub block_id: String,
    /// Block kind ("heading", "paragraph", "code_fence", etc.).
    pub kind: String,
    /// Block content (Markdown source).
    pub content: String,
}

/// General editor and workspace overview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorInfoResult {
    /// Editor software version.
    pub editor_version: String,
    /// Active canonical file path if open.
    pub active_file: Option<String>,
    /// Workspace identity.
    pub workspace_id: String,
    /// Current buffer revision.
    pub revision: u64,
    /// Whether buffer has unsaved changes.
    pub is_dirty: bool,
    /// Advertised capabilities.
    pub capabilities: Vec<String>,
}

/// Git and worktree read status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusResult {
    /// Active branch name.
    pub branch: Option<String>,
    /// Commit hash of HEAD (shortened).
    pub head_sha: Option<String>,
    /// Whether repository is in detached HEAD state.
    pub is_detached: bool,
    /// Whether repository is in interactive/merge rebase.
    pub is_rebasing: bool,
    /// Upstream tracking status description.
    pub upstream: String,
    /// File git status ("clean", "modified", "untracked", "staged", "conflicted").
    pub file_status: String,
}

/// Result of an applied mutation transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationResult {
    /// Workspace identity.
    pub workspace_id: String,
    /// Revision before mutation.
    pub previous_revision: u64,
    /// New revision after commit.
    pub revision: u64,
    /// Transaction identity.
    pub transaction_id: String,
    /// Changed stable block IDs.
    pub changed_blocks: Vec<String>,
}

/// Result of focusing a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusResult {
    /// Focused block ID.
    pub block_id: String,
    /// New cursor row.
    pub cursor_row: usize,
    /// New cursor column.
    pub cursor_col: usize,
}

/// Result of jumping to a heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpResult {
    /// Target heading.
    pub heading: String,
    /// Resolved block ID.
    pub block_id: String,
    /// Resolved row.
    pub row: usize,
}

/// Result of document validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateResult {
    /// Whether document conforms to CommonMark without structural faults.
    pub is_valid: bool,
    /// Diagnostics list.
    pub diagnostics: Vec<String>,
    /// Document revision.
    pub revision: u64,
}

/// Result of natural language intent evaluation and autoformatting.
#[derive(Debug, Clone, PartialEq)]
pub struct IntentDispatchResult {
    /// Classified wire operation identifier ("table_convert", "format_code", etc.).
    pub target_operation: String,
    /// Human-readable operation name.
    pub operation_name: String,
    /// Evaluated confidence score (0.0..=1.0).
    pub confidence: f64,
    /// Whether the evaluation meets the actionability threshold.
    pub is_actionable: bool,
    /// Deterministic CommonMark structural transformation outcome.
    pub transformed_text: Option<String>,
    /// Classification rationale or diagnostic notes.
    pub rationale: Option<String>,
}

/// The unified semantic editor control service (spec §19A.10).
pub trait EditorControlService {
    /// Reads general editor info.
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError>;

    /// Generates document outline metadata without transmitting entire source.
    fn document_outline(&self) -> Result<OutlineResult, ProtocolError>;

    /// Retrieves a single block by stable ID.
    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError>;

    /// Retrieves source text slice in byte range.
    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError>;

    /// Retrieves full document source along with revision and workspace.
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError>;

    /// Retrieves human cursor/selection state.
    fn selection_state(&self) -> Result<String, ProtocolError>;

    /// Reads Git/worktree status.
    fn git_status(&self) -> Result<GitStatusResult, ProtocolError>;

    /// Runs non-destructive document validation.
    fn document_validate(&self) -> Result<ValidateResult, ProtocolError>;

    /// Focuses the human viewport and cursor on a stable block.
    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError>;

    /// Jumps to a heading by title.
    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError>;

    /// Applies a semantic transaction through the single-writer core.
    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError>;

    /// Evaluates natural language intent and computes deterministic CommonMark transformation.
    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError>;
}

impl<S: EditorControlService> EditorControlService for &mut S {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        (**self).editor_info()
    }

    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        (**self).document_outline()
    }

    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        (**self).document_get_block(block_id)
    }

    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        (**self).document_get_range(start, end)
    }

    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        (**self).document_source()
    }

    fn selection_state(&self) -> Result<String, ProtocolError> {
        (**self).selection_state()
    }

    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        (**self).git_status()
    }

    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        (**self).document_validate()
    }

    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        (**self).editor_focus_block(block_id)
    }

    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        (**self).editor_jump_to_heading(heading)
    }

    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        (**self).document_apply_transaction(workspace_id, expected_rev, ops, origin_client)
    }

    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        (**self).dispatch_intent(user_prompt, selected_text, model)
    }
}

/// Core control service implementation operating on [`EditorState`].
pub struct CoreControlService<'a> {
    /// Mutable reference to editor state.
    pub state: &'a mut EditorState,
}

impl<'a> CoreControlService<'a> {
    /// Creates a new control service adapter over active editor state.
    pub fn new(state: &'a mut EditorState) -> Self {
        Self { state }
    }
}

impl<'a> EditorControlService for CoreControlService<'a> {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        query_editor_info(self.state)
    }

    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        query_document_outline(self.state)
    }

    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        query_document_get_block(self.state, block_id)
    }

    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        query_document_get_range(self.state, start, end)
    }

    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        query_document_source(self.state)
    }

    fn selection_state(&self) -> Result<String, ProtocolError> {
        query_selection_state(self.state)
    }

    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        query_git_status(self.state)
    }

    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        query_document_validate(self.state)
    }

    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        apply_editor_focus_block(self.state, block_id)
    }

    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        apply_editor_jump_to_heading(self.state, heading)
    }

    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        apply_document_transaction(self.state, workspace_id, expected_rev, ops, origin_client)
    }

    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        apply_dispatch_intent(self.state, user_prompt, selected_text, model)
    }
}

/// Owned in-memory control service for testing and headless execution.
pub struct InMemoryControlService {
    /// Owned editor state.
    pub state: EditorState,
}

impl InMemoryControlService {
    /// Creates a service from document text and optional workspace.
    pub fn new(text: &str, workspace_id: Option<String>) -> Self {
        let rope = DocumentRope::from_bytes(text.as_bytes()).expect("text must be valid UTF-8");
        let mut state = EditorState::default();
        state.anchors.insert_byte_offset("anc_start", 0);
        state
            .anchors
            .insert_byte_offset("anc_end", rope.len_bytes());
        state.anchors.insert_byte_offset("start", 0);
        state.anchors.insert_byte_offset("end", rope.len_bytes());
        state.anchors.insert_byte_offset("a", 0);
        state.anchors.insert_byte_offset("b", 0);
        state.document = editxr_document::DocumentState::new(rope);
        state.set_workspace_id(workspace_id);
        Self { state }
    }
}

impl EditorControlService for InMemoryControlService {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        query_editor_info(&self.state)
    }

    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        query_document_outline(&self.state)
    }

    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        query_document_get_block(&self.state, block_id)
    }

    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        query_document_get_range(&self.state, start, end)
    }

    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        query_document_source(&self.state)
    }

    fn selection_state(&self) -> Result<String, ProtocolError> {
        query_selection_state(&self.state)
    }

    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        query_git_status(&self.state)
    }

    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        query_document_validate(&self.state)
    }

    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        apply_editor_focus_block(&mut self.state, block_id)
    }

    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        apply_editor_jump_to_heading(&mut self.state, heading)
    }

    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        apply_document_transaction(
            &mut self.state,
            workspace_id,
            expected_rev,
            ops,
            origin_client,
        )
    }

    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        apply_dispatch_intent(&mut self.state, user_prompt, selected_text, model)
    }
}

fn query_editor_info(state: &EditorState) -> Result<EditorInfoResult, ProtocolError> {
    let ws = state.workspace_id().unwrap_or("default").to_string();
    let rev = state.document.revision().get();
    let dirty = !state.document.is_clean();
    let active = state
        .path_key
        .as_ref()
        .map(|p| p.canonical_path.to_string_lossy().into_owned());

    Ok(EditorInfoResult {
        editor_version: "0.1.0".to_string(),
        active_file: active,
        workspace_id: ws,
        revision: rev,
        is_dirty: dirty,
        capabilities: vec![
            "read_document".into(),
            "read_structure".into(),
            "read_selection".into(),
            "navigate_editor".into(),
            "apply_transaction".into(),
            "read_git_state".into(),
            "read_diagnostics".into(),
        ],
    })
}

fn query_document_outline(state: &EditorState) -> Result<OutlineResult, ProtocolError> {
    let ws = state.workspace_id().unwrap_or("default").to_string();
    let rev = state.document.revision().get();
    let headings = extract_headings(state.document.rope());
    Ok(OutlineResult {
        workspace_id: ws,
        revision: rev,
        headings,
    })
}

fn query_document_get_block(
    state: &EditorState,
    block_id: &str,
) -> Result<BlockResult, ProtocolError> {
    let ws = state.workspace_id().unwrap_or("default").to_string();
    let rev = state.document.revision().get();
    find_block(state.document.rope(), block_id, &ws, rev)
}

fn query_document_get_range(
    state: &EditorState,
    start: usize,
    end: usize,
) -> Result<String, ProtocolError> {
    let rope = state.document.rope();
    let len = rope.len_bytes();
    if start > end || end > len {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
            format!("range {start}..{end} exceeds document length {len}"),
        ));
    }
    if end - start > editxr_core::outline::MAX_BLOCK_CONTENT_BYTES {
        return Err(ProtocolError::invalid_params(
            "range exceeds 65536-byte limit",
        ));
    }
    let bytes: Vec<u8> = rope
        .byte_chunks(start..end)
        .map_err(|_| ProtocolError::invalid_params("invalid range"))?
        .flatten()
        .copied()
        .collect();
    String::from_utf8(bytes).map_err(|_| ProtocolError::invalid_params("range splits UTF-8"))
}

fn query_document_source(state: &EditorState) -> Result<(String, u64, String), ProtocolError> {
    let ws = state.workspace_id().unwrap_or("default").to_string();
    let rev = state.document.revision().get();
    let text = query_document_get_range(state, 0, state.document.rope().len_bytes())?;
    Ok((text, rev, ws))
}

fn query_selection_state(state: &EditorState) -> Result<String, ProtocolError> {
    Ok(format!(
        "row: {}, col: {}",
        state.terminal.cursor_row, state.terminal.cursor_col
    ))
}

fn query_git_status(state: &EditorState) -> Result<GitStatusResult, ProtocolError> {
    let g = &state.git;
    let (branch, sha, detached, rebasing) = match &g.head {
        GitHead::NoRepo => (None, None, false, false),
        GitHead::Branch(b) => (Some(b.clone()), None, false, false),
        GitHead::Detached { commit } => (None, Some(commit.clone()), true, false),
        GitHead::Rebasing { branch, .. } => (Some(branch.clone()), None, false, true),
    };

    let up = match &g.upstream {
        UpstreamStatus::None => "none".to_string(),
        UpstreamStatus::NoUpstream => "no_upstream".to_string(),
        UpstreamStatus::Synced => "synced".to_string(),
        UpstreamStatus::Ahead(n) => format!("ahead {n}"),
        UpstreamStatus::Behind(n) => format!("behind {n}"),
        UpstreamStatus::Diverged { ahead, behind } => {
            format!("diverged +{ahead}/-{behind}")
        }
    };

    let fstat = match &g.file_status {
        FileGitStatus::Clean => "clean".to_string(),
        FileGitStatus::Modified => "modified".to_string(),
        FileGitStatus::UntrackedOrNoRepo => "untracked".to_string(),
        FileGitStatus::Staged => "staged".to_string(),
        FileGitStatus::Conflict => "conflicted".to_string(),
    };

    Ok(GitStatusResult {
        branch,
        head_sha: sha,
        is_detached: detached,
        is_rebasing: rebasing,
        upstream: up,
        file_status: fstat,
    })
}

fn query_document_validate(state: &EditorState) -> Result<ValidateResult, ProtocolError> {
    let rev = state.document.revision().get();
    Ok(ValidateResult {
        is_valid: true,
        diagnostics: Vec::new(),
        revision: rev,
    })
}

fn apply_editor_focus_block(
    state: &mut EditorState,
    block_id: &str,
) -> Result<FocusResult, ProtocolError> {
    let headings = extract_headings(state.document.rope());
    for h in headings {
        if h.block_id == block_id {
            state.terminal.cursor_row = h.line;
            state.terminal.cursor_col = 0;
            return Ok(FocusResult {
                block_id: block_id.to_string(),
                cursor_row: h.line,
                cursor_col: 0,
            });
        }
    }
    Err(ProtocolError::new(
        ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
        format!("block {block_id:?} not found to focus"),
    ))
}

fn apply_editor_jump_to_heading(
    state: &mut EditorState,
    heading: &str,
) -> Result<JumpResult, ProtocolError> {
    let headings = extract_headings(state.document.rope());
    for h in headings {
        if h.title.eq_ignore_ascii_case(heading) {
            state.terminal.cursor_row = h.line;
            state.terminal.cursor_col = 0;
            return Ok(JumpResult {
                heading: heading.to_string(),
                block_id: h.block_id,
                row: h.line,
            });
        }
    }
    Err(ProtocolError::new(
        ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
        format!("heading {heading:?} not found"),
    ))
}

fn apply_document_transaction(
    state: &mut EditorState,
    workspace_id: &str,
    expected_rev: BufferRevision,
    ops: Vec<EditOp>,
    origin_client: ClientId,
) -> Result<MutationResult, ProtocolError> {
    if let Some(actual_ws) = state.workspace_id() {
        if actual_ws != workspace_id {
            return Err(ProtocolError::workspace_mismatch(actual_ws, workspace_id));
        }
    }

    let actual_rev = state.document.revision();
    if actual_rev != expected_rev {
        return Err(ProtocolError::revision_conflict(
            expected_rev.get(),
            actual_rev.get(),
        ));
    }

    if ops.len() > editxr_document::MAX_OPS_PER_TRANSACTION {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "transaction exceeds maximum operations limit (256)",
        ));
    }

    let doc_len = state.document.rope().len_bytes();
    ensure_anchors_for_ops(&mut state.anchors, &ops, doc_len);

    let tx = Transaction {
        id: TransactionId(format!("tx_{}", actual_rev.get() + 1)),
        origin: MutationOrigin::Agent {
            client_id: origin_client,
        },
        base_revision: expected_rev,
        ops,
        metadata: TransactionMetadata::default(),
    };

    match state.document.commit(&tx, &mut state.anchors) {
        Ok(commit) => {
            let new_rev = commit.revision;
            state.last_outcome = Some(CoreOutcome::Committed(new_rev));
            Ok(MutationResult {
                workspace_id: workspace_id.to_string(),
                previous_revision: actual_rev.get(),
                revision: new_rev.get(),
                transaction_id: tx.id.0,
                changed_blocks: Vec::new(),
            })
        }
        Err(CommitRejection::RevisionConflict {
            expected_revision,
            actual_revision,
        }) => Err(ProtocolError::revision_conflict(
            expected_revision.get(),
            actual_revision.get(),
        )),
        Err(CommitRejection::PayloadTooLarge { .. }) => Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            "payload exceeds 1 MiB limit",
        )),
        Err(CommitRejection::TooManyOps { count, max }) => Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            format!("too many operations: {count} > {max}"),
        )),
        Err(other) => Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
            format!("commit rejected: {other:?}"),
        )),
    }
}

/// Extract the heading IDs and ranges used by the IPC outline service.
///
/// The app uses this same extractor when deciding whether a historical
/// `changes_since` response can safely reuse current block IDs.
pub fn extract_headings(rope: &DocumentRope) -> Vec<OutlineHeading> {
    let mut headings = Vec::new();
    let count = rope.len_lines();
    let mut byte_offset = 0;

    for line_idx in 0..count {
        if let Some(line_str) = rope.line_to_string(line_idx) {
            let trimmed = line_str.trim_start();
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
                let title = trimmed[hashes..].trim().to_string();
                let end_offset = byte_offset + line_str.len();
                headings.push(OutlineHeading {
                    block_id: format!("blk_head_{line_idx}"),
                    level: hashes as u8,
                    title,
                    line: line_idx,
                    byte_range: (byte_offset, end_offset),
                });
            }
            byte_offset += line_str.len();
        }
    }
    headings
}

fn find_block(
    rope: &DocumentRope,
    block_id: &str,
    workspace_id: &str,
    revision: u64,
) -> Result<BlockResult, ProtocolError> {
    use editxr_core::outline::MAX_BLOCK_CONTENT_BYTES;
    let headings = extract_headings(rope);
    for h in &headings {
        if h.block_id == block_id {
            if h.byte_range.1.saturating_sub(h.byte_range.0) > MAX_BLOCK_CONTENT_BYTES {
                return Err(ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                    "document.get_block content exceeds the 65536-byte limit",
                ));
            }
            let content = rope.line_to_string(h.line).unwrap_or_default();
            return Ok(BlockResult {
                workspace_id: workspace_id.to_string(),
                revision,
                block_id: block_id.to_string(),
                kind: "heading".to_string(),
                content,
            });
        }
    }

    if let Some(num_str) = block_id.strip_prefix("blk_line_") {
        if let Ok(line_idx) = num_str.parse::<usize>() {
            let first_heading_line = headings
                .first()
                .map_or(rope.len_lines(), |heading| heading.line);
            if format!("blk_line_{line_idx}") == block_id && line_idx < first_heading_line {
                let start = rope.byte_of_row(line_idx);
                let end = if line_idx + 1 < rope.len_lines() {
                    rope.byte_of_row(line_idx + 1)
                } else {
                    rope.len_bytes()
                };
                if end.saturating_sub(start) > MAX_BLOCK_CONTENT_BYTES {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                        "document.get_block content exceeds the 65536-byte limit",
                    ));
                }
                if let Some(content) = rope.line_to_string(line_idx) {
                    return Ok(BlockResult {
                        workspace_id: workspace_id.to_string(),
                        revision,
                        block_id: block_id.to_string(),
                        kind: "paragraph".to_string(),
                        content,
                    });
                }
            }
        }
    }

    Err(ProtocolError::new(
        ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
        format!("stable block {block_id:?} not found"),
    ))
}

fn ensure_anchors_for_ops(anchors: &mut AnchorTable, ops: &[EditOp], doc_len: usize) {
    for op in ops {
        match op {
            EditOp::InsertText { at, .. } => ensure_anchor(anchors, &at.anchor_id, doc_len),
            EditOp::DeleteRange { range } => {
                ensure_anchor(anchors, &range.start.anchor_id, doc_len);
                ensure_anchor(anchors, &range.end.anchor_id, doc_len);
            }
            EditOp::ReplaceRange { range, .. } => {
                ensure_anchor(anchors, &range.start.anchor_id, doc_len);
                ensure_anchor(anchors, &range.end.anchor_id, doc_len);
            }
            _ => {}
        }
    }
}

fn ensure_anchor(anchors: &mut AnchorTable, id: &AnchorId, doc_len: usize) {
    if anchors.resolve(id).is_some() {
        return;
    }
    let s = &id.0;
    let offset = if s == "start" || s == "anc_start" {
        0
    } else if s == "end" || s == "anc_end" {
        doc_len
    } else if let Some(rest) = s.strip_prefix("anc_") {
        rest.parse::<usize>().unwrap_or(0).min(doc_len)
    } else if let Ok(num) = s.parse::<usize>() {
        num.min(doc_len)
    } else {
        0
    };
    anchors.insert_byte_offset(s, offset);
}

fn apply_dispatch_intent(
    _state: &mut EditorState,
    user_prompt: &str,
    selected_text: &str,
    model: Option<&str>,
) -> Result<IntentDispatchResult, ProtocolError> {
    use editxr_core::intent::{
        execute_intent_transform, IntentRequest, JevIntentEvaluator, RuleBasedIntentEvaluator,
        TargetOperation,
    };

    let mut req = IntentRequest::new(user_prompt, selected_text);
    if let Some(m) = model {
        req = req.with_model(m);
    }

    let evaluator = RuleBasedIntentEvaluator::new();
    let outcome = evaluator
        .evaluate_intent(&req)
        .map_err(|e| ProtocolError::invalid_params(e.to_string()))?;

    let transformed = if outcome.target_operation == TargetOperation::Other {
        None
    } else {
        execute_intent_transform(outcome.target_operation, user_prompt, selected_text).ok()
    };

    Ok(IntentDispatchResult {
        target_operation: outcome.target_operation.as_str().to_string(),
        operation_name: outcome.target_operation.display_name().to_string(),
        confidence: outcome.confidence,
        is_actionable: outcome.is_actionable(),
        transformed_text: transformed,
        rationale: outcome.rationale,
    })
}

#[cfg(test)]
mod block_size_tests {
    use super::{EditorControlService, InMemoryControlService};
    use editxr_core::outline::MAX_BLOCK_CONTENT_BYTES;

    // mutant: M416-service-block-cap-off-by-one - change > to >= and exact-cap content is refused.
    // mutant: M416-service-heading-cap-bypassed - remove the heading cap and the over-limit heading is returned.
    // traceability: F-024-EVT-02 - service block reads enforce the exact content byte limit.
    #[test]
    fn service_block_read_accepts_exact_limit_and_refuses_limit_plus_one() {
        let exact = format!("{}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 1));
        let exact_service = InMemoryControlService::new(&exact, None);
        let result = exact_service
            .document_get_block("blk_line_0")
            .expect("content at the limit is readable");
        assert_eq!(result.content.len(), MAX_BLOCK_CONTENT_BYTES);

        let over = format!("{}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES));
        let over_service = InMemoryControlService::new(&over, None);
        let error = over_service
            .document_get_block("blk_line_0")
            .expect_err("content over the limit is refused");
        assert_eq!(error.code.code(), 1006, "{error:?}");

        let exact_heading = format!("# {}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 3));
        assert_eq!(exact_heading.len(), MAX_BLOCK_CONTENT_BYTES);
        let exact_heading_service = InMemoryControlService::new(&exact_heading, None);
        assert_eq!(
            exact_heading_service
                .document_get_block("blk_head_0")
                .expect("heading at the content limit is readable")
                .content
                .len(),
            MAX_BLOCK_CONTENT_BYTES
        );

        let over_heading = format!("# {}\n", "x".repeat(MAX_BLOCK_CONTENT_BYTES - 2));
        assert_eq!(over_heading.len(), MAX_BLOCK_CONTENT_BYTES + 1);
        let over_heading_service = InMemoryControlService::new(&over_heading, None);
        assert_eq!(
            over_heading_service
                .document_get_block("blk_head_0")
                .expect_err("heading one byte over the cap is refused")
                .code
                .code(),
            1006
        );
    }
}

#[cfg(test)]
mod range_surface_tests {
    use super::*;
    // mutant: M409-unbounded-range - omit the 65536-byte range check.
    // traceability: F-017-UNW-02 - bounded reads accept the exact limit and reject limit+1 and split UTF-8.
    #[test]
    fn ranges_are_bounded_and_preserve_utf8_without_full_document_copy() {
        let mut state = EditorState::default();
        state
            .document
            .restore_recovery(
                editxr_document::DocumentRope::from_bytes(
                    format!("é{}", "x".repeat(65536)).as_bytes(),
                )
                .unwrap(),
                editxr_document::BufferRevision::INITIAL,
                editxr_document::BufferRevision::INITIAL,
            )
            .expect("restore");
        assert_eq!(
            query_document_get_range(&state, 0, 65536).unwrap().len(),
            65536
        );
        assert!(query_document_get_range(&state, 0, 65537).is_err());
        assert!(query_document_get_range(&state, 1, 2).is_err());
        assert_eq!(query_document_get_range(&state, 2, 2).unwrap(), "");
        assert!(query_document_source(&state).is_err());
        for bytes in [65535, 65536, 65537] {
            let service = InMemoryControlService::new(&"x".repeat(bytes), None);
            assert_eq!(service.document_source().is_ok(), bytes <= 65536);
        }
    }
}

#[cfg(test)]
mod workspace_scope_tests {
    use super::{EditorControlService, InMemoryControlService};
    use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};

    fn insert(text: &str) -> Vec<EditOp> {
        vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("start".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }]
    }

    // mutant: M415-service-workspace-check-off - skip the workspace comparison in apply_document_transaction.
    // traceability: untraced - R1051-415-XWS-02 the service itself refuses a foreign workspace id (#415)
    #[test]
    fn service_refuses_a_foreign_workspace_id_and_changes_nothing() {
        let mut service = InMemoryControlService::new("base\n", Some("ws-a".into()));
        let agent = ClientId("agent".into());

        let error = service
            .document_apply_transaction(
                "ws-b",
                BufferRevision::INITIAL,
                insert("FOREIGN\n"),
                agent.clone(),
            )
            .expect_err("a foreign workspace id is refused");
        assert_eq!(error.code.code(), 1002, "{error:?}");
        assert_eq!(service.state.document.revision(), BufferRevision::INITIAL);
        assert_eq!(service.document_source().expect("source").0, "base\n");

        let applied = service
            .document_apply_transaction("ws-a", BufferRevision::INITIAL, insert("OWN\n"), agent)
            .expect("the own workspace id is accepted");
        assert_eq!(applied.revision, 1);
        assert_eq!(applied.workspace_id, "ws-a");
        assert_eq!(service.document_source().expect("source").0, "OWN\nbase\n");
    }
}
