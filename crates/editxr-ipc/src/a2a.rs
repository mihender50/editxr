//! A2A (Agent-to-Agent) interoperability boundary (spec §19E, F-022).
//!
//! Provides the boundary separating agent-to-agent task orchestration from local
//! MCP tool access, with Herdr as preferred supervisor, strictly bounded artifacts,
//! skill advertisement via Agent Cards, and worktree isolation.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::capability::AgentRole;
use crate::limits::Limits;
use crate::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use crate::service::{EditorControlService, EditorInfoResult, MutationResult};

/// Maximum allowed artifact size (spec §19E.4, 1 MiB).
pub const MAX_A2A_ARTIFACT_BYTES: usize = Limits::DEFAULT_MAX_REQUEST_BYTES;

/// A2A Skill definition advertised in the Agent Card (spec §19E.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2aSkill {
    /// Skill identifier.
    pub id: String,
    /// Human and agent-readable description.
    pub description: String,
    /// Required capability role level.
    pub role_required: AgentRole,
}

/// Agent Card published by editxr A2A boundary (spec §19E.2).
///
/// NOTE: The Agent Card advertises only editor-specific skills (spec §19E.2)
/// and never advertises generic software engineering capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCard {
    /// Agent facade name.
    pub name: String,
    /// Semantic version.
    pub version: String,
    /// Facade description.
    pub description: String,
    /// Supported editor-specific skills.
    pub skills: Vec<A2aSkill>,
}

impl Default for AgentCard {
    fn default() -> Self {
        Self {
            name: "editxr".to_string(),
            version: "0.1.0".to_string(),
            description: "Terminal-native rich markdown editor control and review facade"
                .to_string(),
            skills: vec![
                A2aSkill {
                    id: "review_markdown_document".to_string(),
                    description:
                        "Reviews markdown specification for EARS and structural invariants"
                            .to_string(),
                    role_required: AgentRole::Reviewer,
                },
                A2aSkill {
                    id: "navigate_document".to_string(),
                    description: "Navigates outline and inspects ast blocks".to_string(),
                    role_required: AgentRole::ReadOnly,
                },
                A2aSkill {
                    id: "propose_document_transaction".to_string(),
                    description: "Proposes non-applied semantic transactions".to_string(),
                    role_required: AgentRole::Reviewer,
                },
                A2aSkill {
                    id: "validate_document_specification".to_string(),
                    description: "Validates document specifications against active project schema"
                        .to_string(),
                    role_required: AgentRole::ReadOnly,
                },
            ],
        }
    }
}

/// Status of an A2A task (spec §19E.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A2aTaskStatus {
    /// Task has been scheduled.
    Pending,
    /// Task is actively running.
    Running,
    /// Task completed successfully.
    Completed,
    /// Task failed with error.
    Failed,
    /// Supervisor or remote agent disconnected while task was active.
    Disconnected,
}

/// Bounded artifact exchanged over A2A boundary (spec §19E.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2aArtifact {
    /// Name or relative path of artifact.
    pub name: String,
    /// Binary content of artifact.
    pub data: Vec<u8>,
}

/// A2A Task representation (spec §19E.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2aTask {
    /// Unique A2A task identity. Distinct from buffer revision and transaction IDs.
    pub task_id: String,
    /// Originating agent ID (e.g. "herdr:supervisor", "codex:worker-1").
    pub sender_id: String,
    /// Target skill being invoked.
    pub skill_id: String,
    /// Target workspace.
    pub workspace: String,
    /// Current task status.
    pub status: A2aTaskStatus,
    /// Associated artifacts.
    pub artifacts: Vec<A2aArtifact>,
}

/// Mapping connecting orchestration task, A2A task, and editor state (spec §19E.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTaskBinding {
    /// Top-level orchestration task ID.
    pub orchestration_task: String,
    /// A2A task identity if delegated via A2A.
    pub a2a_task: Option<String>,
    /// Vendor session ID if linked to vendor agent.
    pub vendor_session: Option<String>,
    /// Bound workspace identity.
    pub workspace: String,
    /// Related document blocks.
    pub related_blocks: Vec<String>,
}

/// Interoperability boundary manager for A2A communication (spec §19E, F-022).
pub struct A2aBoundaryManager<S> {
    /// Public agent card.
    pub agent_card: AgentCard,
    /// Active tasks by task_id.
    pub tasks: HashMap<String, A2aTask>,
    /// Registered task bindings.
    pub bindings: HashMap<String, AgentTaskBinding>,
    /// Set of authorized agent IDs.
    pub authorized_agents: HashSet<String>,
    /// Set of valid authentication tokens.
    pub valid_tokens: HashSet<String>,
    /// Explicit credentials registered for each sender; public sets still control revocation.
    agent_tokens: HashMap<String, HashSet<String>>,
    /// Whether A2A connection is currently established.
    pub is_connected: bool,
    /// Shared control service for primary workspace.
    service: Arc<RwLock<S>>,
    /// Additional isolated worktrees keyed by workspace identity.
    worktrees: HashMap<String, Arc<RwLock<S>>>,
}

impl<S: EditorControlService> A2aBoundaryManager<S> {
    /// Creates a new A2A boundary manager.
    pub fn new(service: Arc<RwLock<S>>) -> Self {
        Self {
            agent_card: AgentCard::default(),
            tasks: HashMap::new(),
            bindings: HashMap::new(),
            authorized_agents: HashSet::new(),
            valid_tokens: HashSet::new(),
            agent_tokens: HashMap::new(),
            is_connected: true,
            service,
            worktrees: HashMap::new(),
        }
    }

    /// Authorizes an agent ID and auth token.
    pub fn authorize_agent(&mut self, agent_id: impl Into<String>, token: impl Into<String>) {
        let agent_id = agent_id.into();
        let token = token.into();
        self.authorized_agents.insert(agent_id.clone());
        self.valid_tokens.insert(token.clone());
        self.agent_tokens.entry(agent_id).or_default().insert(token);
    }

    /// Registers an isolated secondary worktree.
    pub fn register_worktree(&mut self, workspace_id: impl Into<String>, service: Arc<RwLock<S>>) {
        self.worktrees.insert(workspace_id.into(), service);
    }

    /// Selects the only service that may serve `workspace`: the registered worktree under that exact key, otherwise the primary.
    ///
    /// Selection alone never authorizes a route. The caller must confirm, through the selected service's own `editor_info`,
    /// that it reports exactly `workspace` (see `confirm_identity`), so an unknown name can never reach the primary document.
    fn select_service(&self, workspace: &str) -> Arc<RwLock<S>> {
        match self.worktrees.get(workspace) {
            Some(registered) => Arc::clone(registered),
            None => Arc::clone(&self.service),
        }
    }

    /// Proves, with the caller's own lock guard, that `service` reports exactly the identity `workspace`.
    ///
    /// An identity that cannot be read is returned as that read's own error; an identity that differs is refused as a workspace
    /// mismatch. Neither case substitutes the caller's text or the served identity, and the served identity is not echoed.
    fn confirm_identity(service: &S, workspace: &str) -> Result<EditorInfoResult, ProtocolError> {
        let info = service.editor_info()?;
        if info.workspace_id == workspace {
            Ok(info)
        } else {
            Err(ProtocolError::workspace_mismatch(workspace, "not served"))
        }
    }

    fn lock_poisoned() -> ProtocolError {
        ProtocolError::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
            "Service lock poisoned",
        )
    }

    /// Simulates A2A supervisor disconnection (spec §19E.1, F-022-STA-01).
    ///
    /// Running tasks transition to `Disconnected`. Local MCP and editor services
    /// remain unaffected.
    pub fn disconnect(&mut self) {
        self.is_connected = false;
        for task in self.tasks.values_mut() {
            if task.status == A2aTaskStatus::Running || task.status == A2aTaskStatus::Pending {
                task.status = A2aTaskStatus::Disconnected;
            }
        }
    }

    /// Reconnects the A2A supervisor.
    pub fn reconnect(&mut self) {
        self.is_connected = true;
    }

    /// Validates remote agent authentication (F-022-UNW-01).
    pub fn verify_auth(&self, agent_id: &str, token: Option<&str>) -> Result<(), ProtocolError> {
        if !self.authorized_agents.contains(agent_id) {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("A2A agent '{agent_id}' is not authorized"),
            ));
        }

        match token {
            Some(tok)
                if self.valid_tokens.contains(tok)
                    && self
                        .agent_tokens
                        .get(agent_id)
                        .is_some_and(|tokens| tokens.contains(tok)) =>
            {
                Ok(())
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("Invalid or missing authentication token for A2A agent '{agent_id}'"),
            )),
        }
    }

    /// Submits or delegates an A2A task from a supervisor (e.g. Herdr) (F-022-EVT-01).
    ///
    /// Validates authentication, verifies requested skill exists on AgentCard,
    /// bounds artifacts, and creates task binding.
    pub fn delegate_task(
        &mut self,
        sender_id: &str,
        token: Option<&str>,
        task_id: &str,
        skill_id: &str,
        workspace: &str,
        artifacts: Vec<A2aArtifact>,
    ) -> Result<&A2aTask, ProtocolError> {
        // 1. Verify authentication (F-022-UNW-01)
        self.verify_auth(sender_id, token)?;

        // 2. Verify skill is supported by AgentCard (spec §19E.2)
        if !self.agent_card.skills.iter().any(|s| s.id == skill_id) {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("Skill '{skill_id}' is not advertised in editxr Agent Card"),
            ));
        }

        // 3. Bound artifacts (spec §19E.4, scenario Artifact bounded)
        for artifact in &artifacts {
            if artifact.data.len() > MAX_A2A_ARTIFACT_BYTES {
                return Err(ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                    format!(
                        "A2A artifact '{}' exceeds maximum allowed size ({} > {})",
                        artifact.name,
                        artifact.data.len(),
                        MAX_A2A_ARTIFACT_BYTES
                    ),
                ));
            }
        }

        // 4. Resolve the workspace to a service that reports exactly that identity (AWR-01..03). Nothing below changes
        // unless this succeeds, so a refused delegation creates and replaces no task or binding.
        let service_arc = self.select_service(workspace);
        {
            let guard = service_arc.read().map_err(|_| Self::lock_poisoned())?;
            Self::confirm_identity(&*guard, workspace)?;
        }

        let task = A2aTask {
            task_id: task_id.to_string(),
            sender_id: sender_id.to_string(),
            skill_id: skill_id.to_string(),
            workspace: workspace.to_string(),
            status: A2aTaskStatus::Running,
            artifacts,
        };

        let binding = AgentTaskBinding {
            orchestration_task: format!("orch-{task_id}"),
            a2a_task: Some(task_id.to_string()),
            vendor_session: None,
            workspace: workspace.to_string(),
            related_blocks: Vec::new(),
        };

        self.bindings.insert(task_id.to_string(), binding);
        self.tasks.insert(task_id.to_string(), task);

        Ok(self.tasks.get(task_id).unwrap())
    }

    /// Queries editor information for a given workspace (F-022-UBI-02).
    pub fn query_editor_info(&self, workspace: &str) -> Result<EditorInfoResult, ProtocolError> {
        let service_arc = self.select_service(workspace);
        let guard = service_arc.read().map_err(|_| Self::lock_poisoned())?;
        Self::confirm_identity(&*guard, workspace)
    }

    /// Applies a semantic mutation for an agent in a designated workspace (F-022-UBI-01).
    ///
    /// Preserves single-writer rule, monotonic revisions, and worktree isolation.
    ///
    /// # Errors
    ///
    /// Returns `CapabilityDenied` when `agent_id` is not authorized or `token` is
    /// missing or invalid; nothing is changed in that case.
    pub fn apply_agent_mutation(
        &mut self,
        workspace: &str,
        expected_revision: BufferRevision,
        operations: Vec<EditOp>,
        agent_id: &str,
        token: Option<&str>,
    ) -> Result<MutationResult, ProtocolError> {
        // Verify authentication before the workspace is resolved or any lock is
        // taken (F-022-UNW-01, A2A-AUTH1-01): an unauthenticated agent changes nothing.
        self.verify_auth(agent_id, token)?;

        let service_arc = self.select_service(workspace);
        let mut guard = service_arc.write().map_err(|_| Self::lock_poisoned())?;

        // The identity is confirmed under the same write guard that applies the transaction, so it cannot change in between.
        Self::confirm_identity(&*guard, workspace)?;

        let client = ClientId(format!("a2a:{agent_id}"));
        guard.document_apply_transaction(workspace, expected_revision, operations, client)
    }
}
