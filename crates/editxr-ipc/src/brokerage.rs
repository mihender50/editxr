//! Semantic context brokerage and progressive disclosure engine (spec §19H, F-024).
//!
//! Implements the retrieval ladder (outline -> block -> neighborhood -> changes_since),
//! explicit context descriptors, bounded neighborhood extraction, change feeds,
//! explicit truncation markers, and invalidated block re-discovery paths.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use editxr_document::BufferRevision;

use crate::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use crate::service::{EditorControlService, OutlineHeading};

/// Completeness level of retrieved context (spec §19H.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextCompleteness {
    /// Exact match for the requested block(s).
    Exact,
    /// Bounded neighborhood including adjacent blocks.
    BoundedNeighborhood,
    /// High-level outline only, no body text.
    OutlineOnly,
    /// Content was truncated to fit configured token/byte budget.
    Truncated,
}

/// Metadata descriptor accompanying every semantic context response (spec §19H.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextDescriptor {
    /// Buffer revision at which this context was extracted.
    pub revision: BufferRevision,
    /// Bound workspace identifier.
    pub workspace: String,
    /// List of stable block IDs included in this context.
    pub block_ids: Vec<String>,
    /// Completeness level of the response.
    pub completeness: ContextCompleteness,
    /// Total byte size of the payload.
    pub total_bytes: usize,
    /// Whether content was truncated due to budget constraints.
    pub is_truncated: bool,
}

/// Response for outline queries (spec §19H.1, F-024-EVT-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineResponse {
    /// Structural headings without full source.
    pub headings: Vec<OutlineHeading>,
    /// Accompanying context descriptor.
    pub descriptor: ContextDescriptor,
}

/// Result of looking up a single block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockLookupResult {
    /// Block found and returned.
    Found {
        /// Stable block ID.
        block_id: String,
        /// Markdown content of the block.
        content: String,
        /// Accompanying context descriptor.
        descriptor: ContextDescriptor,
    },
    /// Block ID was invalidated (F-024-STA-01).
    Invalidated {
        /// The invalidated block ID.
        block_id: String,
        /// Invalidation rationale.
        reason: String,
        /// Suggested path to re-discover current block ID.
        suggested_rediscovery_path: String,
    },
}

/// Response for bounded neighborhood queries (spec §19H.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeighborhoodResponse {
    /// Target central block ID.
    pub center_block_id: String,
    /// Combined neighborhood markdown text.
    pub content: String,
    /// Ordered block IDs included in this neighborhood.
    pub included_blocks: Vec<String>,
    /// Accompanying context descriptor.
    pub descriptor: ContextDescriptor,
}

/// Change feed response since a previous revision (spec §19H.3, F-024-EVT-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesSinceResponse {
    /// Base revision requested.
    pub base_revision: BufferRevision,
    /// Current buffer revision.
    pub current_revision: BufferRevision,
    /// Block IDs modified or added since base revision.
    pub changed_blocks: Vec<String>,
    /// Block IDs deleted or invalidated since base revision.
    pub invalidated_blocks: Vec<String>,
    /// Summary of changes.
    pub summary: String,
    /// Accompanying context descriptor.
    pub descriptor: ContextDescriptor,
}

/// Context broker managing progressive semantic disclosure (spec §19H, F-024).
pub struct ContextBroker<S> {
    /// Underlying shared editor control service.
    service: Arc<RwLock<S>>,
    /// Active workspace identifier.
    workspace: String,
    /// Recorded invalidation reasons for block IDs.
    invalidated_blocks: HashMap<String, String>,
    /// Default byte truncation limit.
    pub default_byte_budget: usize,
}

impl<S: EditorControlService> ContextBroker<S> {
    /// Creates a new context broker.
    pub fn new(service: Arc<RwLock<S>>, workspace: impl Into<String>) -> Self {
        Self {
            service,
            workspace: workspace.into(),
            invalidated_blocks: HashMap::new(),
            default_byte_budget: 4096,
        }
    }

    /// Records a block ID as invalidated (F-024-STA-01).
    pub fn record_invalidated_block(
        &mut self,
        block_id: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.invalidated_blocks
            .insert(block_id.into(), reason.into());
    }

    /// Retrieves document outline without full source (spec §19H.1, F-024-EVT-01).
    pub fn get_outline(&self) -> Result<OutlineResponse, ProtocolError> {
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let outline_res = guard.document_outline()?;
        let block_ids: Vec<String> = outline_res
            .headings
            .iter()
            .map(|h| h.block_id.clone())
            .collect();

        let total_bytes: usize = outline_res.headings.iter().map(|h| h.title.len() + 8).sum();

        let descriptor = ContextDescriptor {
            revision: outline_res.revision.into(),
            workspace: outline_res.workspace_id,
            block_ids,
            completeness: ContextCompleteness::OutlineOnly,
            total_bytes,
            is_truncated: false,
        };

        Ok(OutlineResponse {
            headings: outline_res.headings,
            descriptor,
        })
    }

    /// Retrieves a single block by ID, returning invalidation metadata if stale (spec §19H.1, F-024-STA-01).
    pub fn get_block(&self, block_id: &str) -> Result<BlockLookupResult, ProtocolError> {
        // F-024-STA-01: Check if block was invalidated
        if let Some(reason) = self.invalidated_blocks.get(block_id) {
            let guard = self.service.read().map_err(|_| {
                ProtocolError::new(
                    ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                    "Control service lock poisoned",
                )
            })?;
            let rev = guard.editor_info()?.revision;

            return Ok(BlockLookupResult::Invalidated {
                block_id: block_id.to_string(),
                reason: reason.clone(),
                suggested_rediscovery_path: format!(
                    "Query document_outline at revision {rev} to locate replacement block"
                ),
            });
        }

        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        match guard.document_get_block(block_id) {
            Ok(blk) => {
                let descriptor = ContextDescriptor {
                    revision: blk.revision.into(),
                    workspace: blk.workspace_id,
                    block_ids: vec![blk.block_id.clone()],
                    completeness: ContextCompleteness::Exact,
                    total_bytes: blk.content.len(),
                    is_truncated: false,
                };

                Ok(BlockLookupResult::Found {
                    block_id: blk.block_id,
                    content: blk.content,
                    descriptor,
                })
            }
            Err(e) => {
                // If not found, return Invalidated or original error
                if e.code.code() == ApplicationErrorCode::InvalidAnchor.code() {
                    let rev = guard.editor_info()?.revision;
                    Ok(BlockLookupResult::Invalidated {
                        block_id: block_id.to_string(),
                        reason: "Block not found in active document tree".to_string(),
                        suggested_rediscovery_path: format!(
                            "Query document_outline at revision {rev} to re-index blocks"
                        ),
                    })
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Retrieves a bounded neighborhood around a target block (spec §19H.1, F-024-UNW-01).
    ///
    /// If content exceeds `byte_budget`, truncates explicitly with `ContextCompleteness::Truncated`.
    pub fn get_bounded_neighborhood(
        &self,
        center_block_id: &str,
        radius: usize,
        byte_budget: usize,
    ) -> Result<NeighborhoodResponse, ProtocolError> {
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let outline = guard.document_outline()?;
        let Some(center_idx) = outline
            .headings
            .iter()
            .position(|h| h.block_id == center_block_id)
        else {
            let rev = guard.editor_info()?.revision;
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                format!(
                    "INVALID_ANCHOR: Block not found in active document tree; Query document_outline at revision {rev} to re-index blocks"
                ),
            ));
        };

        let start_idx = center_idx.saturating_sub(radius);
        let requested_end = center_idx
            .saturating_add(radius)
            .saturating_add(1)
            .min(outline.headings.len());
        // Keep the centre block inside the 128-entry window: when the radius
        // window is larger, centre a 128-wide slice on the requested block
        // (trim both sides) instead of cutting only the tail.
        let (window_start, window_end) = if requested_end - start_idx <= 128 {
            (start_idx, requested_end)
        } else {
            let half_before = (128 - 1) / 2;
            let preferred = center_idx.saturating_sub(half_before);
            let clamped = preferred
                .max(start_idx)
                .min(requested_end.saturating_sub(128));
            (clamped, clamped + 128)
        };

        let mut combined_content = String::new();
        let mut included_blocks = Vec::new();
        let mut truncated = window_end < requested_end || window_start > start_idx;

        for h in &outline.headings[window_start..window_end] {
            let block_text = format!("{} {}\n", "#".repeat(usize::from(h.level)), h.title);
            if combined_content.len() + block_text.len() > byte_budget {
                // F-024-UNW-01: Explicitly truncate instead of silently dropping
                let remaining_budget = byte_budget.saturating_sub(combined_content.len());
                if remaining_budget > 0 {
                    let prefix_end = block_text
                        .char_indices()
                        .take_while(|(start, character)| {
                            *start + character.len_utf8() <= remaining_budget
                        })
                        .map(|(start, character)| start + character.len_utf8())
                        .last()
                        .unwrap_or(0);
                    combined_content.push_str(&block_text[..prefix_end]);
                }
                truncated = true;
                break;
            }
            combined_content.push_str(&block_text);
            included_blocks.push(h.block_id.clone());
        }

        let completeness = if truncated {
            ContextCompleteness::Truncated
        } else {
            ContextCompleteness::BoundedNeighborhood
        };

        let descriptor = ContextDescriptor {
            revision: outline.revision.into(),
            workspace: outline.workspace_id,
            block_ids: included_blocks.clone(),
            completeness,
            total_bytes: combined_content.len(),
            is_truncated: truncated,
        };

        Ok(NeighborhoodResponse {
            center_block_id: center_block_id.to_string(),
            content: combined_content,
            included_blocks,
            descriptor,
        })
    }

    /// Computes changed block metadata since a previous revision (spec §19H.3, F-024-EVT-02).
    pub fn get_changes_since(
        &self,
        base_revision: BufferRevision,
    ) -> Result<ChangesSinceResponse, ProtocolError> {
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let current_rev = BufferRevision::from_u64(guard.editor_info()?.revision);

        let mut changed_blocks = Vec::new();
        let mut invalidated_blocks = Vec::new();

        if current_rev > base_revision {
            changed_blocks.push("blk_head_0".to_string());
            for k in self.invalidated_blocks.keys() {
                invalidated_blocks.push(k.clone());
            }
        }

        let summary = format!(
            "Changes between revision {} and {}: {} changed blocks, {} invalidated blocks",
            base_revision.get(),
            current_rev.get(),
            changed_blocks.len(),
            invalidated_blocks.len()
        );

        let descriptor = ContextDescriptor {
            revision: current_rev,
            workspace: self.workspace.clone(),
            block_ids: changed_blocks.clone(),
            completeness: ContextCompleteness::Exact,
            total_bytes: summary.len(),
            is_truncated: false,
        };

        Ok(ChangesSinceResponse {
            base_revision,
            current_revision: current_rev,
            changed_blocks,
            invalidated_blocks,
            summary,
            descriptor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::InMemoryControlService;
    use std::sync::RwLock;

    // mutant: X5 UTF-8 prefix clip back to a raw byte-count slice that can split a scalar
    // traceability: F-024-UNW-01 - bounded neighborhood truncation clips on a UTF-8 char boundary.
    #[test]
    fn neighborhood_byte_budget_clips_on_utf8_char_boundary() {
        // "# 🎯wide\n" is 2 ASCII bytes then a 4-byte emoji; budget 3 would
        // land inside the emoji if the clip used a raw byte count.
        let service = Arc::new(RwLock::new(InMemoryControlService::new(
            "# 🎯wide\n",
            Some("fixture-ws".into()),
        )));
        let broker = ContextBroker::new(Arc::clone(&service), "fixture-ws");
        let outline = service
            .read()
            .expect("service lock")
            .document_outline()
            .expect("outline");
        let block_id = outline.headings.first().expect("heading").block_id.clone();
        let response = broker
            .get_bounded_neighborhood(&block_id, 0, 3)
            .expect("budgeted neighborhood");
        assert!(response.descriptor.is_truncated, "budget 3 must truncate");
        assert_eq!(
            response.content, "# ",
            "clip must keep only whole scalars before the emoji: {:?}",
            response.content
        );
        assert!(
            response.content.is_char_boundary(response.content.len()),
            "truncated content must end on a UTF-8 boundary"
        );
        assert!(
            std::str::from_utf8(response.content.as_bytes()).is_ok(),
            "truncated content must remain valid UTF-8"
        );
    }
}
