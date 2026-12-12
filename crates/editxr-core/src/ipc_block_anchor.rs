//! Canonical IPC block-anchor issue and FIFO registration (F-024 / r1066 repair).
//!
//! Both the reducer `DocumentGetBlock` arm and the live IPC brokerage adapter must
//! call these helpers so anchor identity and queue eviction cannot drift apart.

use editxr_document::{AnchorId, AnchorResolver, LogicalPosition};

use crate::state::{DocumentKey, EditorState};

/// Bound for IPC-issued heading/block anchors retained in issuance order.
pub const MAX_IPC_HEADING_ANCHORS: usize = 64;

/// Build the canonical `__editxr.ipc.{instance}.{generation}.{revision}.{block_id}` id.
pub fn ipc_block_anchor_id(key: DocumentKey, revision: u64, block_id: &str) -> String {
    format!(
        "__editxr.ipc.{:x}.{:x}.{:x}.{block_id}",
        key.editor_instance_id, key.open_generation, revision
    )
}

/// Register `anchor_id` at `byte_offset` in the IPC FIFO and anchor store.
///
/// Reissues an existing id at the tail when the store lost the binding or the
/// FIFO no longer tracks it. Evicts the oldest IPC anchor when the bound is full.
pub fn register_ipc_block_anchor(state: &mut EditorState, anchor_id: &str, byte_offset: usize) {
    let id = AnchorId(anchor_id.to_owned());
    let existing = state.anchors.resolve(&id);
    if existing.is_none() || !state.ipc_anchor_ids.contains(&id) {
        // An undo/redo or loaded test fixture can remove/restore a binding
        // independently of the FIFO. Reissue it once, at the tail.
        state.ipc_anchor_ids.retain(|queued| queued != &id);
        if state.ipc_anchor_ids.len() == MAX_IPC_HEADING_ANCHORS {
            if let Some(oldest) = state.ipc_anchor_ids.pop_front() {
                let _ = state.anchors.remove(&oldest);
            }
        }
        state.ipc_anchor_ids.push_back(id);
    }
    if existing != Some(LogicalPosition::ByteOffset(byte_offset)) {
        state.anchors.insert_byte_offset(anchor_id, byte_offset);
    }
}
