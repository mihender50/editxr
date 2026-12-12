//! MCP and agent capability model and permission enforcement (spec §19A.2, §19J, §19N).

use crate::protocol::ProtocolError;

/// Editor capabilities as defined in spec §19A.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorCapability(pub u64);

impl EditorCapability {
    /// Read document source and basic info (1 << 0).
    pub const READ_DOCUMENT: Self = Self(1 << 0);
    /// Read document structural outline and blocks (1 << 1).
    pub const READ_STRUCTURE: Self = Self(1 << 1);
    /// Read selection state (1 << 2).
    pub const READ_SELECTION: Self = Self(1 << 2);
    /// Move cursor and scroll human viewport (1 << 3).
    pub const NAVIGATE_EDITOR: Self = Self(1 << 3);
    /// Apply mutating semantic transactions (1 << 4).
    pub const APPLY_TRANSACTION: Self = Self(1 << 4);
    /// Reload document from disk (1 << 5).
    pub const RELOAD_DOCUMENT: Self = Self(1 << 5);
    /// Read Git and worktree status (1 << 6).
    pub const READ_GIT_STATE: Self = Self(1 << 6);
    /// Read editor and document diagnostics (1 << 7).
    pub const READ_DIAGNOSTICS: Self = Self(1 << 7);
    /// Subscribe to editor events (1 << 8).
    pub const SUBSCRIBE_EVENTS: Self = Self(1 << 8);
    /// Propose non-applied transactions (1 << 9).
    pub const PROPOSE_TRANSACTION: Self = Self(1 << 9);

    /// All capabilities mask.
    pub const ALL: Self = Self((1 << 10) - 1);

    /// Checks if this capability set contains another capability.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Combines two capability sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Agent roles defining preset capability levels (spec §19J.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentRole {
    /// Full access to all capabilities.
    Admin,
    /// Standard editing access (read, write, navigate, git, diagnostics).
    #[default]
    Editor,
    /// Read-only review access with proposal rights (NO transaction mutation).
    Reviewer,
    /// Strict read-only access.
    ReadOnly,
}

impl AgentRole {
    /// Returns the default capabilities granted to this role.
    pub fn capabilities(self) -> EditorCapability {
        match self {
            Self::Admin => EditorCapability::ALL,
            Self::Editor => EditorCapability::READ_DOCUMENT
                .union(EditorCapability::READ_STRUCTURE)
                .union(EditorCapability::READ_SELECTION)
                .union(EditorCapability::NAVIGATE_EDITOR)
                .union(EditorCapability::APPLY_TRANSACTION)
                .union(EditorCapability::READ_GIT_STATE)
                .union(EditorCapability::READ_DIAGNOSTICS)
                .union(EditorCapability::PROPOSE_TRANSACTION),
            Self::Reviewer => EditorCapability::READ_DOCUMENT
                .union(EditorCapability::READ_STRUCTURE)
                .union(EditorCapability::READ_SELECTION)
                .union(EditorCapability::READ_GIT_STATE)
                .union(EditorCapability::READ_DIAGNOSTICS)
                .union(EditorCapability::PROPOSE_TRANSACTION),
            Self::ReadOnly => EditorCapability::READ_DOCUMENT
                .union(EditorCapability::READ_STRUCTURE)
                .union(EditorCapability::READ_SELECTION)
                .union(EditorCapability::READ_GIT_STATE)
                .union(EditorCapability::READ_DIAGNOSTICS),
        }
    }
}

/// A credential-bound local socket role, separate from vendor adapter roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(unix)]
pub(crate) enum SessionRole {
    Editor,
    Reviewer,
    Proposer,
}

#[cfg(unix)]
impl SessionRole {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Editor => "editor",
            Self::Reviewer => "reviewer",
            Self::Proposer => "proposer",
        }
    }

    /// Proposer has proposal capabilities but no direct transaction authority.
    pub(crate) fn ceiling(self) -> AgentRole {
        match self {
            Self::Editor => AgentRole::Editor,
            Self::Reviewer | Self::Proposer => AgentRole::Reviewer,
        }
    }
}

/// Capability policy governing an MCP session or client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityPolicy {
    /// Active role.
    pub role: AgentRole,
    /// Explicit capability bitmask (narrows the role if set).
    pub explicit_mask: Option<EditorCapability>,
    /// Global emergency stop flag for agent mutations (spec §19K.2, EARS-ACP-010).
    pub agent_mutations_stopped: bool,
}

impl Default for CapabilityPolicy {
    fn default() -> Self {
        Self {
            role: AgentRole::Editor,
            explicit_mask: None,
            agent_mutations_stopped: false,
        }
    }
}

impl CapabilityPolicy {
    /// Creates a policy for a specific role.
    pub fn for_role(role: AgentRole) -> Self {
        Self {
            role,
            explicit_mask: None,
            agent_mutations_stopped: false,
        }
    }

    /// Effective capability set granted by this policy.
    pub fn granted(&self) -> EditorCapability {
        let role_capabilities = self.role.capabilities();
        self.explicit_mask.map_or(role_capabilities, |mask| {
            EditorCapability(role_capabilities.0 & mask.0)
        })
    }

    /// Checks if the given required capability is allowed.
    pub fn allows(&self, required: EditorCapability) -> bool {
        self.granted().contains(required)
    }

    /// Validates an operation name against this policy.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] with code 1010 (`AGENT_MUTATIONS_STOPPED`) if mutations
    /// are globally stopped, or 1003 (`CAPABILITY_DENIED`) if unauthorized.
    pub fn check_operation(&self, op_name: &str) -> Result<(), ProtocolError> {
        let (required, cap_name, is_mutation) = match op_name {
            "document_outline" | "document.get_outline" | "document.outline" => {
                (EditorCapability::READ_STRUCTURE, "read_structure", false)
            }
            "document_get_block" | "document.get_block" | "document_get_range"
            | "document.get_range" => (EditorCapability::READ_DOCUMENT, "read_document", false),
            "document_changes_since" | "document.changes_since" => {
                (EditorCapability::READ_STRUCTURE, "read_structure", false)
            }
            "document.get_neighborhood" | "document_get_neighborhood" => {
                (EditorCapability::READ_DOCUMENT, "read_document", false)
            }
            "document_validate" | "document.validate" => (
                EditorCapability::READ_DIAGNOSTICS,
                "read_diagnostics",
                false,
            ),
            "editor_focus_block"
            | "editor.focus_block"
            | "editor_jump_to_heading"
            | "editor.jump_to_heading" => {
                (EditorCapability::NAVIGATE_EDITOR, "navigate_editor", false)
            }
            "document_apply_transaction" | "document.apply_transaction" => (
                EditorCapability::APPLY_TRANSACTION,
                "apply_transaction",
                true,
            ),
            "document.claim_intent"
            | "proposal.submit"
            | "document_propose_transaction"
            | "document.propose_transaction" => (
                EditorCapability::PROPOSE_TRANSACTION,
                "propose_transaction",
                false,
            ),
            "git_status" | "git.status" => {
                (EditorCapability::READ_GIT_STATE, "read_git_state", false)
            }
            "document_dispatch_intent"
            | "document.dispatch_intent"
            | "intent_dispatch"
            | "intent.dispatch" => (EditorCapability::READ_DOCUMENT, "read_document", false),
            _ => (EditorCapability::READ_DOCUMENT, "read_document", false),
        };

        if is_mutation && self.agent_mutations_stopped {
            return Err(ProtocolError::agent_mutations_stopped());
        }

        if !self.allows(required) {
            return Err(ProtocolError::capability_denied(op_name, cap_name));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-023-STA-01 - the explicit socket Proposer role is never an Editor capability ceiling.
    // mutant: map the Proposer session ceiling to Editor.
    #[cfg(unix)]
    #[test]
    fn proposer_session_role_is_distinct_and_has_no_commit_capability() {
        assert_eq!(SessionRole::Proposer.name(), "proposer");
        assert_eq!(SessionRole::Reviewer.name(), "reviewer");
        assert_eq!(SessionRole::Editor.name(), "editor");
        let policy = CapabilityPolicy::for_role(SessionRole::Proposer.ceiling());
        assert!(policy.check_operation("proposal.submit").is_ok());
        assert_eq!(
            policy
                .check_operation("document.apply_transaction")
                .unwrap_err()
                .code
                .code(),
            1003
        );
    }

    // traceability: F-025-EVT-01 - intent capability is bounded by policy and grants no transaction permission.
    #[test]
    fn intent_capability_is_advisory_and_respects_policy_masks() {
        let reviewer = CapabilityPolicy::for_role(AgentRole::Reviewer);
        assert!(reviewer.check_operation("document.claim_intent").is_ok());
        assert!(reviewer
            .check_operation("document.apply_transaction")
            .is_err());
        assert!(CapabilityPolicy::for_role(AgentRole::ReadOnly)
            .check_operation("document.claim_intent")
            .is_err());
        let mut narrowed = reviewer;
        narrowed.explicit_mask = Some(EditorCapability::READ_DOCUMENT);
        assert!(narrowed.check_operation("document.claim_intent").is_err());
        narrowed.explicit_mask = Some(EditorCapability::PROPOSE_TRANSACTION);
        assert!(narrowed.check_operation("document.claim_intent").is_ok());
    }

    #[test]
    fn reviewer_cannot_mutate() {
        let policy = CapabilityPolicy::for_role(AgentRole::Reviewer);
        assert!(policy.check_operation("document_outline").is_ok());
        assert!(policy.check_operation("git_status").is_ok());
        let err = policy
            .check_operation("document_apply_transaction")
            .unwrap_err();
        assert_eq!(err.code.code(), 1003);
    }

    #[test]
    fn editor_can_mutate() {
        let policy = CapabilityPolicy::for_role(AgentRole::Editor);
        assert!(policy.check_operation("document_apply_transaction").is_ok());
    }

    #[test]
    fn stopped_mutations_reject_even_for_admin() {
        let mut policy = CapabilityPolicy::for_role(AgentRole::Admin);
        policy.agent_mutations_stopped = true;
        assert!(policy.check_operation("editor_info").is_ok());
        let err = policy
            .check_operation("document_apply_transaction")
            .unwrap_err();
        assert_eq!(err.code.code(), 1010);
    }

    // mutant: X6 map document.get_neighborhood to read_structure instead of read_document
    // traceability: F-024-UBI-01 - bounded neighborhood requires read_document capability, not read_structure alone.
    #[test]
    fn neighborhood_requires_read_document_not_structure_alone() {
        let mut structure_only = CapabilityPolicy::for_role(AgentRole::Editor);
        structure_only.explicit_mask = Some(EditorCapability::READ_STRUCTURE);
        let denied = structure_only
            .check_operation("document.get_neighborhood")
            .expect_err("read_structure alone must not authorize neighborhood");
        assert_eq!(denied.code.code(), 1003);
        let mut document_only = CapabilityPolicy::for_role(AgentRole::Editor);
        document_only.explicit_mask = Some(EditorCapability::READ_DOCUMENT);
        assert!(
            document_only
                .check_operation("document.get_neighborhood")
                .is_ok(),
            "read_document must authorize neighborhood"
        );
        assert!(
            document_only
                .check_operation("document_get_neighborhood")
                .is_ok(),
            "underscore alias must share the read_document mapping"
        );
    }
}
