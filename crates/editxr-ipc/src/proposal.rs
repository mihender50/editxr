//! Agent Proposal Review (spec §19K, F-026).
//!
//! Provides non-mutating proposal storage, diff inspection, human accept/reject workflows,
//! stale proposal invalidation, and unauthorized target rejection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::capability::AgentRole;
use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};
use crate::service::{EditorControlService, MutationResult};

// All retained records count, including terminal review history; never evict for admission.
const MAX_RETAINED_PROPOSALS: usize = 32;

/// Unique identifier for an agent proposal.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProposalId(pub String);

impl ProposalId {
    /// Generates a new unique proposal ID.
    #[must_use]
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(format!("prop-{id}"))
    }
}

impl Default for ProposalId {
    fn default() -> Self {
        Self::new()
    }
}

/// Lifecycle status of an agent proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalStatus {
    /// Pending human review and action.
    Pending,
    /// Accepted by human and committed to document.
    Accepted,
    /// Rejected by human.
    Rejected {
        /// Optional human rationale for rejection.
        reason: Option<String>,
    },
    /// Stale or invalidated by subsequent document edits (F-026-STA-01, 1009).
    Invalidated {
        /// Explanation of invalidation.
        reason: String,
    },
}

/// Proposed diff and associated metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalDiff {
    /// Rationale or description provided by the agent.
    pub description: String,
    /// Block identifiers targeted by this proposed mutation.
    pub target_blocks: Vec<String>,
    /// Edit operations to apply upon acceptance.
    pub ops: Vec<EditOp>,
}

/// An agent proposal awaiting or having undergone review (spec §19K.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposal {
    /// Unique proposal identifier.
    pub id: ProposalId,
    /// Client ID of proposing agent.
    pub author: ClientId,
    /// Workspace identity.
    pub workspace_id: String,
    /// Buffer revision the proposal was authored against.
    pub base_revision: BufferRevision,
    /// Proposed diff payload.
    pub diff: ProposalDiff,
    /// Current proposal lifecycle status.
    pub status: ProposalStatus,
    /// Millisecond timestamp of creation.
    pub created_at_ms: u64,
}

/// Proposal manager coordinating storage, review, and application (spec §19K).
///
/// Retains at most 32 records across workspaces and lifecycle statuses, without eviction.
#[derive(Debug)]
pub struct ProposalManager {
    proposals: HashMap<ProposalId, AgentProposal>,
    reviewer_proposals_enabled: bool,
}

impl Default for ProposalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProposalManager {
    /// Creates a new empty proposal manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            proposals: HashMap::new(),
            reviewer_proposals_enabled: true,
        }
    }

    /// Sets whether reviewer agents are permitted to submit proposals.
    pub fn set_reviewer_proposals_enabled(&mut self, enabled: bool) {
        self.reviewer_proposals_enabled = enabled;
    }

    /// Submits a proposal for human review (spec §19K.1, F-026-EVT-01).
    ///
    /// Stores the proposal WITHOUT mutating the canonical document rope.
    ///
    /// # Errors
    /// - Rejects with `WorkspaceMismatch` if `workspace_id != active_workspace` (F-026-UNW-01).
    /// - Rejects with `CapabilityDenied` if author role cannot propose edits (e.g. Observer).
    /// - Rejects with `ResourceLimit` if 32 records are already retained, including terminal ones.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_proposal(
        &mut self,
        author: ClientId,
        author_role: AgentRole,
        workspace_id: &str,
        active_workspace: &str,
        base_revision: BufferRevision,
        diff: ProposalDiff,
        now_ms: u64,
    ) -> Result<ProposalId, ProtocolError> {
        // F-026-UNW-01: Unauthorized workspace boundary rejection
        if workspace_id != active_workspace {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch),
                format!("Proposal target workspace '{workspace_id}' does not match active workspace '{active_workspace}'"),
            ));
        }

        // Reviewer proposal policy enforcement (scenario "Proposal from reviewer denied")
        if author_role == AgentRole::Reviewer && !self.reviewer_proposals_enabled {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                "Reviewer proposals are disabled by workspace policy",
            ));
        }

        // Role verification: must possess PROPOSE_TRANSACTION capability
        if !author_role
            .capabilities()
            .contains(crate::capability::EditorCapability::PROPOSE_TRANSACTION)
        {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("Agent role '{author_role:?}' is not authorized to submit proposals"),
            ));
        }

        if self.proposals.len() >= MAX_RETAINED_PROPOSALS {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                "proposal storage full (32 retained records)",
            ));
        }

        let id = ProposalId::new();
        let proposal = AgentProposal {
            id: id.clone(),
            author,
            workspace_id: workspace_id.to_string(),
            base_revision,
            diff,
            status: ProposalStatus::Pending,
            created_at_ms: now_ms,
        };

        self.proposals.insert(id.clone(), proposal);
        Ok(id)
    }

    /// Retrieves an agent proposal by ID.
    #[must_use]
    pub fn get_proposal(&self, id: &ProposalId) -> Option<&AgentProposal> {
        self.proposals.get(id)
    }

    /// Lists all proposals for a given workspace.
    #[must_use]
    pub fn list_proposals(&self, workspace_id: &str) -> Vec<AgentProposal> {
        self.proposals
            .values()
            .filter(|p| p.workspace_id == workspace_id)
            .cloned()
            .collect()
    }

    /// Accepts a proposal and commits its mutations to the document (spec §19K.2, F-026-EVT-02).
    ///
    /// # Errors
    /// - `ProposalInvalidated` (code 1009) if the proposal is already invalidated or stale.
    /// - Underlying `ProtocolError` from `service.document_apply_transaction`.
    pub fn accept_proposal(
        &mut self,
        id: &ProposalId,
        service: &mut impl EditorControlService,
        current_rev: BufferRevision,
    ) -> Result<MutationResult, ProtocolError> {
        let proposal = self.proposals.get_mut(id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::JsonRpc(crate::protocol::JsonRpcErrorCode::InvalidParams),
                format!("Proposal '{:?}' not found", id),
            )
        })?;

        match &proposal.status {
            ProposalStatus::Pending => {
                // F-026-STA-01: Check if base revision is stale
                if proposal.base_revision != current_rev {
                    let reason = format!(
                        "Document revision advanced from {} to {} before acceptance",
                        proposal.base_revision, current_rev
                    );
                    proposal.status = ProposalStatus::Invalidated {
                        reason: reason.clone(),
                    };
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated),
                        reason,
                    ));
                }

                // Apply transaction through normal single-writer transaction engine (F-026-EVT-02)
                let res = service.document_apply_transaction(
                    &proposal.workspace_id,
                    proposal.base_revision,
                    proposal.diff.ops.clone(),
                    proposal.author.clone(),
                )?;

                proposal.status = ProposalStatus::Accepted;
                Ok(res)
            }
            ProposalStatus::Accepted => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated),
                "Proposal has already been accepted",
            )),
            ProposalStatus::Rejected { .. } => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated),
                "Proposal has been rejected",
            )),
            ProposalStatus::Invalidated { reason } => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated),
                format!("Proposal is invalidated: {reason}"),
            )),
        }
    }

    /// Rejects a pending proposal with an optional human explanation (spec §19K.2).
    ///
    /// # Errors
    /// - `InvalidParams` if the proposal ID is unknown.
    /// - `ProposalInvalidated` if the proposal is no longer pending.
    pub fn reject_proposal(
        &mut self,
        id: &ProposalId,
        reason: Option<String>,
    ) -> Result<(), ProtocolError> {
        let proposal = self.proposals.get_mut(id).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::JsonRpc(crate::protocol::JsonRpcErrorCode::InvalidParams),
                format!("Proposal '{:?}' not found", id),
            )
        })?;

        if proposal.status != ProposalStatus::Pending {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ProposalInvalidated),
                "Only pending proposals can be rejected",
            ));
        }

        proposal.status = ProposalStatus::Rejected { reason };
        Ok(())
    }

    /// Notifies the proposal manager of a document mutation to invalidate affected proposals (F-026-STA-01).
    pub fn on_document_mutated(
        &mut self,
        workspace_id: &str,
        new_rev: BufferRevision,
        modified_blocks: &[String],
    ) -> usize {
        let mut count = 0;
        for proposal in self.proposals.values_mut() {
            if proposal.workspace_id == workspace_id && proposal.status == ProposalStatus::Pending {
                // If proposal was based on an older revision, check for overlap or revision advance
                if proposal.base_revision < new_rev {
                    let overlaps = proposal
                        .diff
                        .target_blocks
                        .iter()
                        .any(|b| modified_blocks.contains(b));

                    let reason = if overlaps {
                        format!("Target blocks were modified in revision {}", new_rev)
                    } else {
                        format!(
                            "Base revision {} is superseded by revision {}",
                            proposal.base_revision, new_rev
                        )
                    };

                    proposal.status = ProposalStatus::Invalidated { reason };
                    count += 1;
                }
            }
        }
        count
    }
}
