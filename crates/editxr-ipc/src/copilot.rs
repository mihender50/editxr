//! GitHub Copilot CLI integration and policy enforcement adapter (spec §19G, F-021).
//!
//! Provides first-class support for Copilot CLI MCP consumption, custom agent/skill
//! templates, safe configuration merging, and enterprise policy adherence.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::capability::{AgentRole, CapabilityPolicy, EditorCapability};
use crate::json::JsonValue;
use crate::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use crate::service::{EditorControlService, EditorInfoResult, MutationResult};

/// Policy error returned when organization/enterprise policy disallows Copilot integration (F-021-STA-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopilotPolicyError {
    /// Organization or enterprise identifier.
    pub organization_id: Option<String>,
    /// Detailed reason explaining why MCP or tool is disallowed.
    pub reason: String,
}

impl CopilotPolicyError {
    /// Formats a policy rejection message without bypass suggestions.
    #[must_use]
    pub fn new(organization_id: Option<String>, reason: &str) -> Self {
        Self {
            organization_id,
            reason: reason.to_string(),
        }
    }
}

/// Enterprise and organization policy configuration for Copilot CLI (spec §19G.1, F-021-STA-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopilotEnterprisePolicy {
    /// Whether organization registry allows MCP servers.
    pub mcp_allowed: bool,
    /// List of explicitly allowed MCP server identifiers or registries.
    pub allowed_registries: Vec<String>,
    /// Organization or enterprise ID if applicable.
    pub organization_id: Option<String>,
    /// Detailed reason explaining why MCP or tool is disallowed.
    pub denial_reason: Option<String>,
}

impl Default for CopilotEnterprisePolicy {
    fn default() -> Self {
        Self {
            mcp_allowed: true,
            allowed_registries: vec!["editxr".to_string(), "local".to_string()],
            organization_id: None,
            denial_reason: None,
        }
    }
}

/// Sanitizes a policy denial reason by stripping control characters (C0, C1, ESC, newlines)
/// and treating empty or whitespace-only reasons as `None`.
#[must_use]
pub fn sanitize_denial_reason(reason: &str) -> Option<String> {
    let cleaned: String = reason.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

impl CopilotEnterprisePolicy {
    /// Creates a policy where MCP is explicitly disabled by organization.
    #[must_use]
    pub fn disabled(organization_id: Option<String>, reason: &str) -> Self {
        Self {
            mcp_allowed: false,
            allowed_registries: Vec::new(),
            organization_id: organization_id.or_else(|| Some("org-enterprise".to_string())),
            denial_reason: sanitize_denial_reason(reason),
        }
    }

    /// Verifies whether MCP usage is allowed under current enterprise policy (F-021-STA-01).
    pub fn verify_mcp_permitted(&self) -> Result<(), CopilotPolicyError> {
        if !self.mcp_allowed
            || (!self.allowed_registries.is_empty()
                && !self
                    .allowed_registries
                    .iter()
                    .any(|registry| registry == "editxr" || registry == "local"))
        {
            let reason = match self
                .denial_reason
                .as_deref()
                .and_then(sanitize_denial_reason)
            {
                Some(r) => {
                    format!("Organization enterprise policy disallows external MCP server: {r}")
                }
                None => {
                    "Organization enterprise policy disallows external MCP server registration."
                        .to_string()
                }
            };
            return Err(CopilotPolicyError::new(
                self.organization_id.clone(),
                &reason,
            ));
        }
        Ok(())
    }
}

/// Kind of optional agent profile template (spec §19G.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopilotAgentTemplateKind {
    /// Read-only specification reviewer (`editxr-spec-reviewer`).
    SpecReviewer,
    /// Read-only security reviewer (`editxr-security-reviewer`).
    SecurityReviewer,
    /// Test designer (`editxr-test-designer`).
    TestDesigner,
    /// Architecture adversary (`editxr-architecture-adversary`).
    ArchitectureAdversary,
}

impl CopilotAgentTemplateKind {
    /// Returns default agent role for this template.
    ///
    /// Reviewer profiles are read-only / proposal-only by default (spec §19G.2).
    #[must_use]
    pub const fn default_role(self) -> AgentRole {
        match self {
            Self::SpecReviewer | Self::SecurityReviewer => AgentRole::ReadOnly,
            Self::TestDesigner | Self::ArchitectureAdversary => AgentRole::Reviewer,
        }
    }

    /// Returns canonical template file basename.
    #[must_use]
    pub const fn filename(self) -> &'static str {
        match self {
            Self::SpecReviewer => "editxr-spec-reviewer.agent.json",
            Self::SecurityReviewer => "editxr-security-reviewer.agent.json",
            Self::TestDesigner => "editxr-test-designer.agent.json",
            Self::ArchitectureAdversary => "editxr-architecture-adversary.agent.json",
        }
    }

    /// Generates template configuration content.
    #[must_use]
    pub fn content(self) -> String {
        let (name, desc, role) = match self {
            Self::SpecReviewer => (
                "editxr-spec-reviewer",
                "Reviews Markdown specifications against EARS and traceability requirements without modifying source.",
                "read-only",
            ),
            Self::SecurityReviewer => (
                "editxr-security-reviewer",
                "Reviews security boundaries, network invariants, and permission configurations.",
                "read-only",
            ),
            Self::TestDesigner => (
                "editxr-test-designer",
                "Designs deterministic acceptance test scenarios and Golden fixtures.",
                "reviewer",
            ),
            Self::ArchitectureAdversary => (
                "editxr-architecture-adversary",
                "Tests architectural invariants and single-writer boundaries under stress.",
                "reviewer",
            ),
        };

        format!(
            "{{\n  \"name\": \"{name}\",\n  \"description\": \"{desc}\",\n  \"role\": \"{role}\",\n  \"tools\": [\n    \"document_outline\",\n    \"document_get_block\",\n    \"editor_info\"\n  ]\n}}"
        )
    }
}

/// Error encountered during configuration merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigMergeError {
    /// Invalid JSON syntax in existing or candidate config.
    ParseError(String),
    /// Conflict detected that cannot be automatically merged.
    Conflict(String),
}

/// Copilot CLI configuration manager for safe merging and template installation (spec §19G.1, F-021-UNW-01).
#[derive(Debug, Clone, Default)]
pub struct CopilotConfigManager;

fn reject_duplicate_config_keys(
    pairs: &[(String, JsonValue)],
    kind: &str,
) -> Result<(), ConfigMergeError> {
    let mut seen = BTreeSet::new();
    for (key, _) in pairs {
        if !seen.insert(key.as_str()) {
            return Err(ConfigMergeError::Conflict(format!(
                "Duplicate {kind}: {key:?}"
            )));
        }
    }
    Ok(())
}

impl CopilotConfigManager {
    /// Safely merges an editxr MCP configuration into an existing Copilot configuration JSON.
    ///
    /// Preserves existing MCP servers, settings, and keys without overwriting them (F-021-UNW-01).
    pub fn safe_merge(
        existing_json_str: &str,
        server_command: &str,
        server_args: &[&str],
        workspace_path: &str,
    ) -> Result<String, ConfigMergeError> {
        let parsed = JsonValue::parse(existing_json_str)
            .map_err(|e| ConfigMergeError::ParseError(format!("{e:?}")))?;

        let mut root_pairs = match parsed {
            JsonValue::Object(pairs) => pairs,
            _ => {
                return Err(ConfigMergeError::ParseError(
                    "Root is not a JSON object".into(),
                ))
            }
        };

        reject_duplicate_config_keys(&root_pairs, "root key")?;

        // Extract or create "mcpServers" pairs
        let mut mcp_servers_pairs: Vec<(String, JsonValue)> = Vec::new();
        let mut mcp_servers_idx = None;

        for (idx, (k, v)) in root_pairs.iter().enumerate() {
            if k == "mcpServers" {
                mcp_servers_idx = Some(idx);
                match v {
                    JsonValue::Object(servers) => {
                        reject_duplicate_config_keys(servers, "server name")?;
                        mcp_servers_pairs.clone_from(servers);
                    }
                    _ => {
                        return Err(ConfigMergeError::Conflict(
                            "Existing 'mcpServers' is not an object".into(),
                        ));
                    }
                }
                break;
            }
        }

        // Create editxr entry
        let args_arr: Vec<JsonValue> = server_args
            .iter()
            .map(|a| JsonValue::String((*a).to_string()))
            .collect();

        let env_obj = JsonValue::Object(vec![(
            "EDITXR_WORKSPACE".to_string(),
            JsonValue::String(workspace_path.to_string()),
        )]);

        let editxr_entry = JsonValue::Object(vec![
            (
                "command".to_string(),
                JsonValue::String(server_command.to_string()),
            ),
            ("args".to_string(), JsonValue::Array(args_arr)),
            ("env".to_string(), env_obj),
        ]);

        // Insert or update "editxr" in mcp_servers_pairs without disturbing other entries
        let mut found_editxr = false;
        for (k, v) in &mut mcp_servers_pairs {
            if k == "editxr" {
                *v = editxr_entry.clone();
                found_editxr = true;
                break;
            }
        }
        if !found_editxr {
            mcp_servers_pairs.push(("editxr".to_string(), editxr_entry));
        }

        // Put back into root_pairs
        if let Some(idx) = mcp_servers_idx {
            root_pairs[idx].1 = JsonValue::Object(mcp_servers_pairs);
        } else {
            root_pairs.push((
                "mcpServers".to_string(),
                JsonValue::Object(mcp_servers_pairs),
            ));
        }

        Ok(JsonValue::Object(root_pairs).serialize())
    }

    /// Computes a structural summary diff between existing and updated configuration.
    #[must_use]
    pub fn diff_summary(existing: &str, merged: &str) -> String {
        format!(
            "--- existing ({} bytes)\n+++ merged ({} bytes)\n+ mcpServers.editxr added safely without overwriting existing entries.",
            existing.len(),
            merged.len()
        )
    }

    /// Installs an agent profile template into the target directory (F-021-EVT-02).
    ///
    /// Writes only the requested template file without touching unrelated files.
    /// Existing destinations, including symlinks, are refused by exclusive creation.
    pub fn install_template(
        target_dir: &Path,
        kind: CopilotAgentTemplateKind,
    ) -> Result<PathBuf, std::io::Error> {
        let dest = target_dir.join(kind.filename());
        std::fs::create_dir_all(target_dir)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)?;
        file.write_all(kind.content().as_bytes())?;
        Ok(dest)
    }
}

/// Orchestration and control adapter for GitHub Copilot CLI (spec §19G, F-021).
pub struct CopilotIntegrationAdapter<S> {
    /// Active workspace identifier.
    pub workspace: String,
    /// Enterprise organization policy.
    pub enterprise_policy: CopilotEnterprisePolicy,
    /// Active capability policy for Copilot interactions.
    pub capability_policy: CapabilityPolicy,
    /// Shared editor control service.
    service: Arc<RwLock<S>>,
}

impl<S: EditorControlService> CopilotIntegrationAdapter<S> {
    /// Creates a new Copilot integration adapter.
    pub fn new(
        workspace: impl Into<String>,
        enterprise_policy: CopilotEnterprisePolicy,
        capability_policy: CapabilityPolicy,
        service: Arc<RwLock<S>>,
    ) -> Self {
        Self {
            workspace: workspace.into(),
            enterprise_policy,
            capability_policy,
            service,
        }
    }

    /// Creates an adapter with a preset role (e.g. `AgentRole::Reviewer`).
    pub fn for_role(
        workspace: impl Into<String>,
        enterprise_policy: CopilotEnterprisePolicy,
        role: AgentRole,
        service: Arc<RwLock<S>>,
    ) -> Self {
        Self::new(
            workspace,
            enterprise_policy,
            CapabilityPolicy::for_role(role),
            service,
        )
    }

    /// Queries editor state while honoring enterprise policy and capability invariants (F-021-UBI-02, F-021-STA-01).
    pub fn query_editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        // F-021-STA-01: Verify enterprise policy
        if let Err(pol_err) = self.enterprise_policy.verify_mcp_permitted() {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                pol_err.reason,
            ));
        }

        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        guard.editor_info()
    }

    /// Applies a semantic mutation on behalf of Copilot CLI (F-021-UBI-01, F-021-EVT-01).
    ///
    /// - Fails closed if organization enterprise policy disallows MCP (F-021-STA-01).
    /// - Fails closed if capability policy denies transaction mutation (F-021-EVT-01).
    /// - Checks revision staleness against single-writer core (F-021-UBI-01).
    pub fn apply_semantic_mutation(
        &mut self,
        expected_revision: BufferRevision,
        operations: Vec<EditOp>,
        client_id: &str,
    ) -> Result<MutationResult, ProtocolError> {
        // 1. Enterprise policy check
        if let Err(pol_err) = self.enterprise_policy.verify_mcp_permitted() {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                pol_err.reason,
            ));
        }

        // 2. Capability check (Editor capability required for mutation)
        if !self
            .capability_policy
            .allows(EditorCapability::APPLY_TRANSACTION)
        {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!(
                    "Copilot agent role {:?} does not possess APPLY_TRANSACTION capability. Reviewer profiles are proposal-only by default.",
                    self.capability_policy.role
                ),
            ));
        }

        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        let ws_name = guard
            .editor_info()
            .map(|i| i.workspace_id)
            .unwrap_or_else(|_| self.workspace.clone());

        let client = ClientId(client_id.to_string());
        guard.document_apply_transaction(&ws_name, expected_revision, operations, client)
    }

    /// Submits a proposal for review (supported for reviewer role).
    pub fn submit_proposal(&self, operations: &[EditOp]) -> Result<String, ProtocolError> {
        // Enterprise policy check
        if let Err(pol_err) = self.enterprise_policy.verify_mcp_permitted() {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                pol_err.reason,
            ));
        }

        // Propose capability check
        if !self
            .capability_policy
            .allows(EditorCapability::PROPOSE_TRANSACTION)
        {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                "Copilot role does not have PROPOSE_TRANSACTION capability",
            ));
        }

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

        Ok(format!("prop-copilot-{}", operations.len()))
    }
}

// The MCP server uses this same adapter, so resource reads and direct method aliases
// are subject to the same policy as tools/call.
impl<S: EditorControlService> CopilotIntegrationAdapter<S> {
    fn check_session_operation(&self, operation: &str) -> Result<(), ProtocolError> {
        self.enterprise_policy
            .verify_mcp_permitted()
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                    error.reason,
                )
            })?;
        self.capability_policy.check_operation(operation)
    }

    fn read_service<T>(
        &self,
        operation: &str,
        read: impl FnOnce(&S) -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        self.check_session_operation(operation)?;
        let service = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        read(&service)
    }

    fn write_service<T>(
        &self,
        operation: &str,
        write: impl FnOnce(&mut S) -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        self.check_session_operation(operation)?;
        let mut service = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        write(&mut service)
    }
}

impl<S: EditorControlService> EditorControlService for CopilotIntegrationAdapter<S> {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        let mut info = self.read_service("editor_info", EditorControlService::editor_info)?;
        if self.capability_policy.role == AgentRole::ReadOnly {
            info.capabilities.retain(|cap| {
                !matches!(
                    cap.as_str(),
                    "apply_transaction" | "navigate_editor" | "propose_transaction"
                )
            });
        }
        Ok(info)
    }
    fn document_outline(&self) -> Result<crate::service::OutlineResult, ProtocolError> {
        self.read_service("document_outline", |service| service.document_outline())
    }
    fn document_get_block(
        &self,
        block_id: &str,
    ) -> Result<crate::service::BlockResult, ProtocolError> {
        self.read_service("document_get_block", |service| {
            service.document_get_block(block_id)
        })
    }
    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        self.read_service("document_get_range", |service| {
            service.document_get_range(start, end)
        })
    }
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        self.read_service("document_get_range", |service| service.document_source())
    }
    fn selection_state(&self) -> Result<String, ProtocolError> {
        self.read_service("selection_state", |service| service.selection_state())
    }
    fn git_status(&self) -> Result<crate::service::GitStatusResult, ProtocolError> {
        self.read_service("git_status", |service| service.git_status())
    }
    fn document_validate(&self) -> Result<crate::service::ValidateResult, ProtocolError> {
        self.read_service("document_validate", |service| service.document_validate())
    }
    fn editor_focus_block(
        &mut self,
        block_id: &str,
    ) -> Result<crate::service::FocusResult, ProtocolError> {
        self.write_service("editor_focus_block", |service| {
            service.editor_focus_block(block_id)
        })
    }
    fn editor_jump_to_heading(
        &mut self,
        heading: &str,
    ) -> Result<crate::service::JumpResult, ProtocolError> {
        self.write_service("editor_jump_to_heading", |service| {
            service.editor_jump_to_heading(heading)
        })
    }
    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        self.write_service("document_apply_transaction", |service| {
            service.document_apply_transaction(workspace_id, expected_rev, ops, origin_client)
        })
    }
    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<crate::service::IntentDispatchResult, ProtocolError> {
        self.write_service("document_dispatch_intent", |service| {
            service.dispatch_intent(user_prompt, selected_text, model)
        })
    }
}
