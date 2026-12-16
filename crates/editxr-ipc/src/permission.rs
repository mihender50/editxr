//! Agent permission and capability intersection engine (spec §19J, F-023).
//!
//! Implements vendor-independent least-privilege authorization, multi-layered
//! capability intersection, proactive scope checking, and fail-closed denial.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::capability::AgentRole;
use crate::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use crate::service::{EditorControlService, EditorInfoResult, MutationResult};

/// Scope boundary for document and workspace access (spec §19J.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRule {
    /// Access is denied everywhere.
    Deny,
    /// Access is permitted only to the currently active document.
    ActiveDocument,
    /// Access is permitted to any document within the active workspace.
    ActiveWorkspace,
    /// Access is restricted to an explicit set of whitelisted paths.
    Explicit(Vec<PathBuf>),
    /// Access is limited to the active document and an explicit path set.
    ActiveDocumentAndExplicit(Vec<PathBuf>),
    /// Access is limited to the active workspace and an explicit path set.
    ActiveWorkspaceAndExplicit(Vec<PathBuf>),
    /// Access is limited to the active document while it is within the active workspace.
    ActiveDocumentAndWorkspace,
    /// Access requires the active document, active workspace and explicit path set.
    ActiveDocumentAndWorkspaceAndExplicit(Vec<PathBuf>),
}

impl ScopeRule {
    fn explicit_paths(&self) -> Option<&[PathBuf]> {
        match self {
            Self::Explicit(paths)
            | Self::ActiveDocumentAndExplicit(paths)
            | Self::ActiveWorkspaceAndExplicit(paths)
            | Self::ActiveDocumentAndWorkspaceAndExplicit(paths) => Some(paths),
            Self::Deny
            | Self::ActiveDocument
            | Self::ActiveWorkspace
            | Self::ActiveDocumentAndWorkspace => None,
        }
    }

    fn boundary(&self) -> ScopeBoundary {
        match self {
            Self::ActiveDocument | Self::ActiveDocumentAndExplicit(_) => {
                ScopeBoundary::ActiveDocument
            }
            Self::ActiveWorkspace | Self::ActiveWorkspaceAndExplicit(_) => {
                ScopeBoundary::ActiveWorkspace
            }
            Self::ActiveDocumentAndWorkspace | Self::ActiveDocumentAndWorkspaceAndExplicit(_) => {
                ScopeBoundary::ActiveDocumentAndWorkspace
            }
            Self::Deny | Self::Explicit(_) => ScopeBoundary::Unrestricted,
        }
    }

    fn with_explicit_paths(boundary: ScopeBoundary, paths: Vec<PathBuf>) -> Self {
        if paths.is_empty() {
            return Self::Deny;
        }
        match boundary {
            ScopeBoundary::Unrestricted => Self::Explicit(paths),
            ScopeBoundary::ActiveWorkspace => Self::ActiveWorkspaceAndExplicit(paths),
            ScopeBoundary::ActiveDocument => Self::ActiveDocumentAndExplicit(paths),
            ScopeBoundary::ActiveDocumentAndWorkspace => {
                Self::ActiveDocumentAndWorkspaceAndExplicit(paths)
            }
        }
    }

    fn intersect_paths(left: &[PathBuf], right: &[PathBuf]) -> Vec<PathBuf> {
        left.iter()
            .filter(|path| right.contains(path))
            .cloned()
            .collect()
    }

    /// Computes the intersection of two scope rules (most restrictive wins).
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        if matches!(self, Self::Deny) || matches!(other, Self::Deny) {
            return Self::Deny;
        }

        let boundary = self.boundary().intersect(other.boundary());
        match (self.explicit_paths(), other.explicit_paths()) {
            (Some(left), Some(right)) => {
                Self::with_explicit_paths(boundary, Self::intersect_paths(left, right))
            }
            (Some(paths), None) | (None, Some(paths)) => {
                Self::with_explicit_paths(boundary, paths.to_vec())
            }
            (None, None) => match boundary {
                ScopeBoundary::Unrestricted => Self::Deny,
                ScopeBoundary::ActiveWorkspace => Self::ActiveWorkspace,
                ScopeBoundary::ActiveDocument => Self::ActiveDocument,
                ScopeBoundary::ActiveDocumentAndWorkspace => Self::ActiveDocumentAndWorkspace,
            },
        }
    }

    /// Verifies if a given target path is permitted under this scope rule.
    #[must_use]
    pub fn permits_path(&self, active_doc: &Path, active_ws: &Path, target: &Path) -> bool {
        match self {
            Self::Deny => false,
            Self::ActiveDocument => target == active_doc,
            Self::ActiveDocumentAndWorkspace => {
                target == active_doc && target.starts_with(active_ws)
            }
            Self::ActiveDocumentAndWorkspaceAndExplicit(allowed) => {
                target == active_doc
                    && target.starts_with(active_ws)
                    && allowed.iter().any(|path| path == target)
            }
            Self::ActiveWorkspace => target.starts_with(active_ws),
            Self::Explicit(allowed) => allowed.iter().any(|p| p == target),
            Self::ActiveDocumentAndExplicit(allowed) => {
                target == active_doc && allowed.iter().any(|path| path == target)
            }
            Self::ActiveWorkspaceAndExplicit(allowed) => {
                target.starts_with(active_ws) && allowed.iter().any(|path| path == target)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum ScopeBoundary {
    Unrestricted,
    ActiveWorkspace,
    ActiveDocument,
    ActiveDocumentAndWorkspace,
}

impl ScopeBoundary {
    fn intersect(self, other: Self) -> Self {
        match (self, other) {
            (Self::ActiveDocumentAndWorkspace, _)
            | (_, Self::ActiveDocumentAndWorkspace)
            | (Self::ActiveDocument, Self::ActiveWorkspace)
            | (Self::ActiveWorkspace, Self::ActiveDocument) => Self::ActiveDocumentAndWorkspace,
            (Self::ActiveDocument, _) | (_, Self::ActiveDocument) => Self::ActiveDocument,
            (Self::ActiveWorkspace, _) | (_, Self::ActiveWorkspace) => Self::ActiveWorkspace,
            (Self::Unrestricted, Self::Unrestricted) => Self::Unrestricted,
        }
    }
}

/// Fine-grained permission profile governing agent actions (spec §19J.1).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct AgentPermissionProfile {
    /// Scope for reading document content.
    pub read_document: ScopeRule,
    /// Scope for mutating document content.
    pub mutate_document: ScopeRule,
    /// Whether non-mutating edit proposals may be submitted.
    pub propose_transaction: bool,
    /// Whether moving viewport or selection is allowed.
    pub navigate_human_ui: bool,
    /// Whether querying git state is allowed.
    pub read_git: bool,
    /// Whether external execution can be requested.
    pub request_external_execution: bool,
    /// If true, agent is strictly proposal-only (no direct mutations).
    pub propose_only: bool,
}

impl AgentPermissionProfile {
    /// Built-in Observer role: read active document only, no mutation, no navigation (spec §19J.2).
    #[must_use]
    pub fn observer() -> Self {
        Self {
            read_document: ScopeRule::ActiveDocument,
            mutate_document: ScopeRule::Deny,
            propose_transaction: false,
            navigate_human_ui: false,
            read_git: false,
            request_external_execution: false,
            propose_only: true,
        }
    }

    /// Built-in Reviewer role: read workspace, navigate, git, proposal only (spec §19J.2).
    #[must_use]
    pub fn reviewer() -> Self {
        Self {
            read_document: ScopeRule::ActiveWorkspace,
            mutate_document: ScopeRule::Deny,
            propose_transaction: true,
            navigate_human_ui: true,
            read_git: true,
            request_external_execution: false,
            propose_only: true,
        }
    }

    /// Built-in Proposer role: read workspace, propose edits only (spec §19J.2, F-023-STA-01).
    #[must_use]
    pub fn proposer() -> Self {
        Self {
            read_document: ScopeRule::ActiveWorkspace,
            mutate_document: ScopeRule::Deny,
            propose_transaction: true,
            navigate_human_ui: true,
            read_git: true,
            request_external_execution: false,
            propose_only: true,
        }
    }

    /// Built-in Editor role: read and write active workspace (spec §19J.2).
    #[must_use]
    pub fn editor() -> Self {
        Self {
            read_document: ScopeRule::ActiveWorkspace,
            mutate_document: ScopeRule::ActiveWorkspace,
            propose_transaction: true,
            navigate_human_ui: true,
            read_git: true,
            request_external_execution: false,
            propose_only: false,
        }
    }

    /// Built-in Admin role: unrestricted access.
    #[must_use]
    pub fn admin() -> Self {
        Self {
            read_document: ScopeRule::ActiveWorkspace,
            mutate_document: ScopeRule::ActiveWorkspace,
            propose_transaction: true,
            navigate_human_ui: true,
            read_git: true,
            request_external_execution: true,
            propose_only: false,
        }
    }

    /// Derives profile from legacy [`AgentRole`].
    #[must_use]
    pub fn from_role(role: AgentRole) -> Self {
        match role {
            AgentRole::Admin => Self::admin(),
            AgentRole::Editor => Self::editor(),
            AgentRole::Reviewer => Self::reviewer(),
            AgentRole::ReadOnly => Self::observer(),
        }
    }

    /// Authenticated socket Proposer uses the existing propose-only profile.
    #[cfg(unix)]
    pub(crate) fn from_session_role(role: crate::capability::SessionRole) -> Self {
        use crate::capability::SessionRole;
        match role {
            SessionRole::Proposer => Self::proposer(),
            SessionRole::Editor => Self::editor(),
            SessionRole::Reviewer => Self::reviewer(),
        }
    }

    /// Intersects this profile with another (spec §19J.3).
    ///
    /// Computes `self ∩ other` where the most restrictive rule wins on every dimension.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let mutate_document = self.mutate_document.intersect(&other.mutate_document);
        Self {
            read_document: self.read_document.intersect(&other.read_document),
            propose_transaction: self.propose_transaction && other.propose_transaction,
            navigate_human_ui: self.navigate_human_ui && other.navigate_human_ui,
            read_git: self.read_git && other.read_git,
            request_external_execution: self.request_external_execution
                && other.request_external_execution,
            // Propose-only when either input is, or when the effective mutation scope is `Deny`
            // (a `Deny` on either operand makes it `Deny`), so the flag is operand-order independent.
            propose_only: self.propose_only
                || other.propose_only
                || mutate_document == ScopeRule::Deny,
            mutate_document,
        }
    }

    /// Checks an operation against this profile and the supplied path context.
    #[must_use]
    pub fn permits(
        &self,
        operation: AgentOperation,
        active_doc: &Path,
        active_ws: &Path,
        target: &Path,
    ) -> bool {
        match operation {
            AgentOperation::ReadDocument => self
                .read_document
                .permits_path(active_doc, active_ws, target),
            AgentOperation::MutateDocument => {
                !self.propose_only
                    && self
                        .mutate_document
                        .permits_path(active_doc, active_ws, target)
            }
            AgentOperation::ProposeTransaction => {
                self.propose_transaction
                    && self
                        .read_document
                        .permits_path(active_doc, active_ws, target)
            }
            AgentOperation::NavigateUi => self.navigate_human_ui,
            AgentOperation::ReadGit => self.read_git,
        }
    }
}

#[cfg(all(test, unix))]
mod proposer_tests {
    use super::*;
    use crate::capability::SessionRole;

    // traceability: F-023-STA-01 - authenticated Proposer intersects the process/transport policy without direct commits.
    // mutant: derive Editor permissions for the authenticated Proposer role.
    #[test]
    fn proposer_socket_profile_is_existing_propose_only_profile_under_intersection() {
        let proposer = AgentPermissionProfile::from_session_role(SessionRole::Proposer);
        assert_eq!(proposer, AgentPermissionProfile::proposer());
        assert_eq!(proposer.mutate_document, ScopeRule::Deny);
        assert!(proposer.propose_only);
        let intersection = proposer.intersect(&AgentPermissionProfile::editor());
        assert_eq!(intersection.mutate_document, ScopeRule::Deny);
        assert!(intersection.propose_only);
        assert!(!intersection.request_external_execution);
        assert_eq!(
            AgentPermissionProfile::from_session_role(SessionRole::Editor),
            AgentPermissionProfile::editor()
        );
        assert_eq!(
            AgentPermissionProfile::from_session_role(SessionRole::Reviewer),
            AgentPermissionProfile::reviewer()
        );
    }
}

/// Multi-layered capability intersection (spec §19J.3, F-023-EVT-01, F-023-UNW-01).
///
/// Computes:
/// user/editor policy
///   ∩ transport policy
///   ∩ agent adapter capability
///   ∩ orchestrator delegation
///   ∩ workspace scope
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityIntersection {
    /// Authoritative editor/user policy.
    pub user_editor_policy: AgentPermissionProfile,
    /// Transport security policy (e.g. stdio vs socket).
    pub transport_policy: AgentPermissionProfile,
    /// Capability claimed by vendor agent adapter.
    pub agent_adapter_capability: AgentPermissionProfile,
    /// Optional orchestrator delegation policy (e.g. from Herdr).
    pub orchestrator_delegation: Option<AgentPermissionProfile>,
}

impl CapabilityIntersection {
    /// Creates a new capability intersection builder.
    #[must_use]
    pub fn new(
        user_editor_policy: AgentPermissionProfile,
        transport_policy: AgentPermissionProfile,
        agent_adapter_capability: AgentPermissionProfile,
    ) -> Self {
        Self {
            user_editor_policy,
            transport_policy,
            agent_adapter_capability,
            orchestrator_delegation: None,
        }
    }

    /// Narrows the authoritative user/editor layer without replacing its prior ceiling.
    pub fn tighten_user_policy(&mut self, policy: &AgentPermissionProfile) {
        self.user_editor_policy = self.user_editor_policy.intersect(policy);
    }

    /// Adds or narrows the orchestrator's delegation layer.
    pub fn restrict_delegation(&mut self, policy: &AgentPermissionProfile) {
        self.orchestrator_delegation = Some(
            self.orchestrator_delegation
                .as_ref()
                .map_or_else(|| policy.clone(), |current| current.intersect(policy)),
        );
    }

    /// Computes the effective authorization profile.
    ///
    /// Invariant (F-023-UNW-01): An elevated vendor claim CANNOT override user/editor policy.
    #[must_use]
    pub fn compute_effective(&self) -> AgentPermissionProfile {
        let mut effective = self.user_editor_policy.intersect(&self.transport_policy);
        effective = effective.intersect(&self.agent_adapter_capability);

        if let Some(ref delegation) = self.orchestrator_delegation {
            effective = effective.intersect(delegation);
        }

        effective
    }
}

/// Requested agent operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOperation {
    /// Read document contents or outline.
    ReadDocument,
    /// Directly mutate document.
    MutateDocument,
    /// Propose a non-mutating edit.
    ProposeTransaction,
    /// Navigate editor viewport.
    NavigateUi,
    /// Query Git status.
    ReadGit,
}

/// Policy and permission engine enforcing authorization across agent sessions (spec §19J, F-023).
pub struct PermissionEngine<S> {
    /// Authoritative intersections per agent.
    pub intersections: HashMap<String, CapabilityIntersection>,
    /// Active document path.
    pub active_document: PathBuf,
    /// Active workspace root path.
    pub active_workspace: PathBuf,
    /// Underlying shared control service.
    service: Arc<RwLock<S>>,
}

impl<S: EditorControlService> PermissionEngine<S> {
    /// Creates a new permission engine.
    pub fn new(
        active_document: impl Into<PathBuf>,
        active_workspace: impl Into<PathBuf>,
        service: Arc<RwLock<S>>,
    ) -> Self {
        Self {
            intersections: HashMap::new(),
            active_document: active_document.into(),
            active_workspace: active_workspace.into(),
            service,
        }
    }

    /// Registers or updates an agent's capability intersection.
    pub fn register_agent(
        &mut self,
        agent_id: impl Into<String>,
        intersection: CapabilityIntersection,
    ) {
        self.intersections.insert(agent_id.into(), intersection);
    }

    /// Tightens policy mid-session by intersecting the current user/editor policy with the
    /// requested profile (monotonic for built-in and non-Explicit scope profiles; scenario Policy
    /// tightened mid-session).
    #[allow(clippy::needless_pass_by_value)] // public API signature accepts owned profiles from existing callers
    pub fn tighten_policy(&mut self, agent_id: &str, new_editor_policy: &AgentPermissionProfile) {
        if let Some(intersection) = self.intersections.get_mut(agent_id) {
            intersection.tighten_user_policy(new_editor_policy);
        }
    }

    /// Computes the current effective profile for an agent.
    #[must_use]
    pub fn effective_profile(&self, agent_id: &str) -> AgentPermissionProfile {
        self.intersections
            .get(agent_id)
            .map(|i| i.compute_effective())
            .unwrap_or(AgentPermissionProfile {
                read_document: ScopeRule::Deny,
                mutate_document: ScopeRule::Deny,
                propose_transaction: false,
                navigate_human_ui: false,
                read_git: false,
                request_external_execution: false,
                propose_only: true,
            })
    }

    /// Authorizes an operation for an agent on a target path (F-023-EVT-01).
    pub fn authorize(
        &self,
        agent_id: &str,
        operation: AgentOperation,
        target_path: &Path,
    ) -> Result<(), ProtocolError> {
        let profile = self.effective_profile(agent_id);

        match operation {
            AgentOperation::ReadDocument => {
                if !profile.read_document.permits_path(
                    &self.active_document,
                    &self.active_workspace,
                    target_path,
                ) {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!(
                            "Read permission denied for agent '{agent_id}' on path '{}'",
                            target_path.display()
                        ),
                    ));
                }
            }
            AgentOperation::MutateDocument => {
                // F-023-STA-01: Proposer or propose-only role denies direct mutation
                if profile.propose_only {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!(
                            "Direct mutation denied for agent '{agent_id}': agent is in propose-only role"
                        ),
                    ));
                }

                // Check scope rule (F-023 scenario Cross-workspace denial)
                if !profile.mutate_document.permits_path(
                    &self.active_document,
                    &self.active_workspace,
                    target_path,
                ) {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch),
                        format!(
                            "Mutation denied: target path '{}' is outside authorized workspace scope",
                            target_path.display()
                        ),
                    ));
                }
            }
            AgentOperation::ProposeTransaction => {
                // Proposals require read permission on target path
                if !profile.propose_transaction
                    || !profile.read_document.permits_path(
                        &self.active_document,
                        &self.active_workspace,
                        target_path,
                    )
                {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!(
                            "Proposal denied: agent '{agent_id}' lacks read scope for '{}'",
                            target_path.display()
                        ),
                    ));
                }
            }
            AgentOperation::NavigateUi => {
                if !profile.navigate_human_ui {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!("UI navigation denied for agent '{agent_id}'"),
                    ));
                }
            }
            AgentOperation::ReadGit => {
                if !profile.read_git {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                        format!("Git read denied for agent '{agent_id}'"),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Queries editor information while validating read authorization (F-023-UBI-02).
    pub fn query_editor_info(&self, agent_id: &str) -> Result<EditorInfoResult, ProtocolError> {
        self.authorize(
            agent_id,
            AgentOperation::ReadDocument,
            &self.active_document,
        )?;

        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        guard.editor_info()
    }

    /// Applies a semantic mutation if authorized (F-023-UBI-01).
    pub fn apply_mutation(
        &mut self,
        agent_id: &str,
        target_path: &Path,
        expected_revision: BufferRevision,
        operations: Vec<EditOp>,
    ) -> Result<MutationResult, ProtocolError> {
        // Authorize mutation
        self.authorize(agent_id, AgentOperation::MutateDocument, target_path)?;

        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let ws_name = guard.editor_info()?.workspace_id;

        let client = ClientId(format!("agent:{agent_id}"));
        guard.document_apply_transaction(&ws_name, expected_revision, operations, client)
    }

    /// Submits a proposal for review (F-023-STA-01).
    pub fn submit_proposal(
        &self,
        agent_id: &str,
        target_path: &Path,
        operations: &[EditOp],
    ) -> Result<String, ProtocolError> {
        self.authorize(agent_id, AgentOperation::ProposeTransaction, target_path)?;

        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let validation = guard.document_validate()?;
        if !validation.is_valid {
            return Err(ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams),
                format!("Proposal invalid: {:?}", validation.diagnostics),
            ));
        }

        Ok(format!("prop-{agent_id}-{}", operations.len()))
    }
}
