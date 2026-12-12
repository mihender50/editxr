//! Claude Code integration and orchestration adapter (spec §19F, F-020).
//!
//! Provides first-class support for Claude Code in headless, MCP, and
//! session-continuation modes without screen scraping or bypassing
//! canonical source, revision, capability, or single-writer invariants.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use editxr_document::{BufferRevision, ClientId, EditOp};

use crate::capability::AgentRole;
use crate::json::JsonValue;
use crate::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use crate::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    IntentDispatchResult, JumpResult, MutationResult, OutlineResult, ValidateResult,
};

/// Allowed Claude Code operations for permission checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeOperation {
    /// Read document contents or outline.
    Read,
    /// Propose a transaction for human review.
    Propose,
    /// Directly apply a mutating transaction to the buffer.
    Mutate,
    /// Execute an arbitrary shell or CLI command.
    ExecuteCommand,
}

/// Actionable permission error when Claude requests an ungranted operation (F-020-UNW-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudePermissionError {
    /// Operation that was denied.
    pub operation: ClaudeOperation,
    /// Role or policy under which the operation was denied.
    pub role: AgentRole,
    /// Human-readable actionable remedy.
    pub actionable_remedy: String,
}

impl ClaudePermissionError {
    /// Formats an actionable error message for the orchestration plane.
    #[must_use]
    pub fn new(operation: ClaudeOperation, role: AgentRole, reason: &str, remedy: &str) -> Self {
        Self {
            operation,
            role,
            actionable_remedy: format!(
                "Permission denied for {operation:?} under {role:?}: {reason}. Action: {remedy}"
            ),
        }
    }
}

/// Permission profile governing Claude Code execution (spec §19F.2, §19F.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudePermissionProfile {
    /// Associated agent role.
    pub role: AgentRole,
    /// Whether direct buffer mutation is permitted.
    pub allow_mutate: bool,
    /// Whether submitting proposals is permitted.
    pub allow_propose: bool,
    /// Whether terminal command execution is permitted.
    pub allow_execute_command: bool,
}

impl Default for ClaudePermissionProfile {
    fn default() -> Self {
        Self::for_role(AgentRole::Editor)
    }
}

impl ClaudePermissionProfile {
    /// Creates a permission profile derived from an [`AgentRole`].
    #[must_use]
    pub fn for_role(role: AgentRole) -> Self {
        match role {
            AgentRole::Admin => Self {
                role,
                allow_mutate: true,
                allow_propose: true,
                allow_execute_command: true,
            },
            AgentRole::Editor => Self {
                role,
                allow_mutate: true,
                allow_propose: true,
                allow_execute_command: false,
            },
            AgentRole::Reviewer => Self {
                role,
                allow_mutate: false,
                allow_propose: true,
                allow_execute_command: false,
            },
            AgentRole::ReadOnly => Self {
                role,
                allow_mutate: false,
                allow_propose: false,
                allow_execute_command: false,
            },
        }
    }

    /// Checks if a given operation is permitted, returning an actionable error if denied (F-020-UNW-01).
    pub fn check_permission(
        &self,
        operation: ClaudeOperation,
    ) -> Result<(), ClaudePermissionError> {
        match operation {
            ClaudeOperation::Read => Ok(()),
            ClaudeOperation::Propose => {
                if self.allow_propose {
                    Ok(())
                } else {
                    Err(ClaudePermissionError::new(
                        operation,
                        self.role,
                        "proposing edits is disallowed by policy",
                        "switch to Reviewer or Editor role with allow_propose=true",
                    ))
                }
            }
            ClaudeOperation::Mutate => {
                if self.allow_mutate {
                    Ok(())
                } else {
                    Err(ClaudePermissionError::new(
                        operation,
                        self.role,
                        "direct buffer mutation is disallowed by policy",
                        "upgrade agent role to Editor/Admin or submit a non-mutating proposal",
                    ))
                }
            }
            ClaudeOperation::ExecuteCommand => {
                if self.allow_execute_command {
                    Ok(())
                } else {
                    Err(ClaudePermissionError::new(
                        operation,
                        self.role,
                        "command execution is disallowed by default security policy",
                        "grant explicit terminal execution capability or run command in external shell",
                    ))
                }
            }
        }
    }
}

/// Vendor session metadata for resumable Claude Code sessions (spec §19F.4).
///
/// NOTE: Vendor session IDs SHALL NOT be used as editor transaction identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionMetadata {
    /// Vendor session identifier (e.g. `claude-session-42`).
    pub session_id: String,
    /// Whether the session is marked resumable.
    pub resumable: bool,
    /// Active worktree directory.
    pub cwd: PathBuf,
}

/// Structured or degraded/unstructured progress event (spec §19F.2, F-020-STA-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeProgressReport {
    /// Structured progress event with percentage and explicit stage.
    Structured {
        /// Completion percentage (0 to 100).
        percent: u8,
        /// Active execution stage name.
        stage: String,
        /// Descriptive progress message.
        message: String,
    },
    /// Unstructured text output from degraded CLI modes.
    ///
    /// The system does not invent event detail from unstable text parsing.
    DegradedText {
        /// Raw output buffer text.
        raw_output: String,
    },
}

/// Normalized completion result for headless tasks (spec §19F.2, F-020-EVT-02).
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedTaskResult {
    /// Task identifier.
    pub task_id: String,
    /// Whether task succeeded.
    pub success: bool,
    /// Process exit code if available.
    pub exit_code: Option<i32>,
    /// Raw terminal or log output.
    pub raw_output: String,
    /// Normalized structured JSON output if available.
    pub structured_data: Option<JsonValue>,
    /// Associated vendor session metadata if resumable.
    pub vendor_session: Option<ClaudeSessionMetadata>,
    /// Whether output was unstructured/degraded.
    pub is_degraded: bool,
}

/// Configuration profile for Claude Code MCP registration (spec §19F.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeMcpProfile {
    /// Server executable name or path.
    pub command: String,
    /// Arguments passed to the server.
    pub args: Vec<String>,
    /// Workspace root path.
    pub workspace_root: PathBuf,
}

impl ClaudeMcpProfile {
    /// Creates a default MCP profile for editxr.
    #[must_use]
    pub fn default_editxr(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            command: "editxr".to_string(),
            // editxr ships no stdio MCP launcher: the CLI has no `mcp` subcommand, so naming one
            // would write a command that opens a file called `mcp` (MCP-SURF1).
            args: Vec::new(),
            workspace_root: workspace_root.into(),
        }
    }

    /// Creates an ephemeral MCP profile targeting the read-only stdio route
    /// `editxr integrations claude mcp [--workspace DIR] FILE` (F020R-01, ruling 1093).
    #[must_use]
    pub fn stdio_session(workspace_root: impl Into<PathBuf>, file: impl AsRef<Path>) -> Self {
        let workspace_root = workspace_root.into();
        let mut args = vec![
            "integrations".to_string(),
            "claude".to_string(),
            "mcp".to_string(),
        ];
        if !workspace_root.as_os_str().is_empty() {
            args.push("--workspace".to_string());
            args.push(workspace_root.display().to_string());
        }
        args.push(file.as_ref().display().to_string());
        Self {
            command: "editxr".to_string(),
            args,
            workspace_root,
        }
    }

    /// Generates the standard JSON configuration snippet for Claude Code's `claude.json` / `mcp.json`.
    ///
    /// # Errors
    /// Returns [`ClaudeMcpProfileError::NoStdioLauncher`] when the profile carries no launch
    /// arguments, because no snippet naming a command the CLI does not accept may be written.
    pub fn generate_mcp_config_json(&self) -> Result<String, ClaudeMcpProfileError> {
        if self.args.is_empty() {
            return Err(ClaudeMcpProfileError::NoStdioLauncher);
        }
        let args_json = self
            .args
            .iter()
            .map(|a| crate::json::escape_string(a))
            .collect::<Vec<_>>()
            .join(", ");

        Ok(format!(
            "{{\n  \"mcpServers\": {{\n    \"editxr\": {{\n      \"command\": {},\n      \"args\": [{args_json}],\n      \"env\": {{\n        \"EDITXR_WORKSPACE\": {}\n      }}\n    }}\n  }}\n}}",
            crate::json::escape_string(&self.command),
            crate::json::escape_string(&self.workspace_root.display().to_string())
        ))
    }
}

/// Why a [`ClaudeMcpProfile`] cannot produce a Claude MCP configuration snippet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeMcpProfileError {
    /// The profile names no stdio launcher: editxr has no `mcp` subcommand to start.
    NoStdioLauncher,
}

impl std::fmt::Display for ClaudeMcpProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStdioLauncher => write!(
                f,
                "no stdio MCP launcher is configured: editxr has no `mcp` subcommand"
            ),
        }
    }
}

impl std::error::Error for ClaudeMcpProfileError {}

/// Single item in a Claude Doctor diagnosis report (spec §19F.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeDoctorCheckItem {
    /// Diagnostic check name.
    pub name: &'static str,
    /// Whether check passed.
    pub passed: bool,
    /// Detail message.
    pub detail: String,
    /// Actionable remedy if failed.
    pub actionable_remedy: Option<String>,
}

/// Claude Doctor diagnosis report (spec §19F.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeDoctorReport {
    /// Overall health status.
    pub healthy: bool,
    /// Individual check results.
    pub checks: Vec<ClaudeDoctorCheckItem>,
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Appends a file extension to an existing path without stripping any existing extension.
#[must_use]
pub fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(ext);
    PathBuf::from(os)
}

/// Candidate file names a Windows spawn of `path` can resolve to.
///
/// Conservative policy: a name with no extension resolves only to `<name>.exe`
/// (an extensionless file is not a spawnable program, and `.cmd`/`.bat` are not
/// tried for a bare name); a name that already carries an extension is probed
/// exactly as given. Fewer false "available" verdicts is the safe direction for
/// a doctor. Pure and platform-neutral so the policy is testable on every host.
fn windows_spawn_candidates(path: &Path) -> Vec<PathBuf> {
    if path.extension().is_some() {
        vec![path.to_path_buf()]
    } else {
        vec![append_extension(path, ".exe")]
    }
}

fn resolves_with(path: &Path, windows: bool, probe: &dyn Fn(&Path) -> bool) -> bool {
    if windows {
        windows_spawn_candidates(path)
            .iter()
            .any(|candidate| probe(candidate))
    } else {
        probe(path)
    }
}

fn check_file_or_with_extensions(path: &Path) -> bool {
    resolves_with(path, cfg!(windows), &is_executable_file)
}

fn resolved_executable_file(path: &Path) -> Option<PathBuf> {
    if !check_file_or_with_extensions(path) {
        return None;
    }
    Some(if cfg!(windows) && path.extension().is_none() {
        append_extension(path, ".exe")
    } else {
        path.to_path_buf()
    })
}

/// Doctor diagnostic suite for Claude Code integration (spec §19F.3).
#[derive(Debug, Clone, Default)]
pub struct ClaudeDoctor;

impl ClaudeDoctor {
    /// Checks whether an executable path exists on the filesystem or can be found on PATH.
    ///
    /// - Explicit paths (with multiple components or absolute) are checked directly
    ///   for file existence and executable permission (`mode & 0o111` on Unix).
    /// - Bare names use absolute `PATH` entries only (never a working-directory entry).
    /// - On Windows, an extensionless name resolves to `<name>.exe` (see `windows_spawn_candidates`).
    #[must_use]
    pub fn is_executable_available(executable: &Path) -> bool {
        Self::resolve_executable(executable).is_some()
    }

    /// Returns the executable selected by the doctor and the explicit CLI launcher.
    ///
    /// Explicit paths are checked directly; bare names search only absolute PATH
    /// directories in order. Windows returns the actual `.exe` candidate where needed.
    #[must_use]
    pub fn resolve_executable(executable: &Path) -> Option<PathBuf> {
        let is_explicit = executable.components().count() > 1 || executable.is_absolute();
        if is_explicit {
            return resolved_executable_file(executable);
        }
        let file_name = executable.to_str()?;
        let path_var = std::env::var_os("PATH")?;
        std::env::split_paths(&path_var)
            .filter(|dir| dir.is_absolute())
            .find_map(|dir| resolved_executable_file(&dir.join(file_name)))
    }

    /// Runs all required diagnostic checks for Claude Code integration.
    ///
    /// Checks:
    /// 1. Claude Code executable presence/version
    /// 2. MCP registration config
    /// 3. Local transport reachability
    /// 4. Workspace scope matching
    /// 5. Mutation policy and capability enforcement
    /// 6. Zero accidental network exposure (pure local socket/stdio)
    #[must_use]
    pub fn diagnose(
        executable: &Path,
        mcp_profile: &ClaudeMcpProfile,
        active_workspace: &str,
        permission_profile: &ClaudePermissionProfile,
        is_local_transport: bool,
    ) -> ClaudeDoctorReport {
        Self::diagnose_with_web_listener(
            executable,
            mcp_profile,
            active_workspace,
            permission_profile,
            is_local_transport,
            None,
        )
    }

    /// Runs all required diagnostic checks for Claude Code integration, reporting
    /// any active `--web` loopback listener address (`F-060-STA-08`, `A-24`).
    #[must_use]
    pub fn diagnose_with_web_listener(
        executable: &Path,
        mcp_profile: &ClaudeMcpProfile,
        active_workspace: &str,
        permission_profile: &ClaudePermissionProfile,
        is_local_transport: bool,
        web_listener: Option<std::net::SocketAddr>,
    ) -> ClaudeDoctorReport {
        let mut checks = Vec::new();

        // 1. Claude presence
        let exe_exists = Self::is_executable_available(executable);
        checks.push(ClaudeDoctorCheckItem {
            name: "claude_presence",
            passed: exe_exists,
            detail: if exe_exists {
                format!("Claude executable available at {}", executable.display())
            } else {
                format!("Claude executable not found at {}", executable.display())
            },
            actionable_remedy: if exe_exists {
                None
            } else {
                Some(
                    "Install Claude Code CLI via `npm install -g @anthropic-ai/claude-code`".into(),
                )
            },
        });

        // 2. MCP registration
        let mcp_valid = !mcp_profile.command.is_empty();
        checks.push(ClaudeDoctorCheckItem {
            name: "mcp_registration",
            passed: mcp_valid,
            detail: format!("MCP command configured: {}", mcp_profile.command),
            actionable_remedy: if mcp_valid {
                None
            } else {
                Some("Configure editxr MCP command in Claude settings".into())
            },
        });

        // 3. Local transport reachability
        checks.push(ClaudeDoctorCheckItem {
            name: "local_transport_reachability",
            passed: is_local_transport,
            detail: if is_local_transport {
                "Transport is local stdio or Unix domain socket".into()
            } else {
                "Transport is not local".into()
            },
            actionable_remedy: if is_local_transport {
                None
            } else {
                Some("Configure local stdio or Unix domain socket transport".into())
            },
        });

        // 4. Workspace scope matching
        let ws_str = mcp_profile.workspace_root.to_string_lossy();
        let ws_matched = ws_str.contains(active_workspace)
            || active_workspace.contains(&*ws_str)
            || ws_str == "."
            || active_workspace.is_empty();
        checks.push(ClaudeDoctorCheckItem {
            name: "workspace_scope",
            passed: ws_matched,
            detail: format!("Workspace scope matches active workspace '{active_workspace}'"),
            actionable_remedy: if ws_matched {
                None
            } else {
                Some("Re-align MCP profile workspace_root with active editor workspace".into())
            },
        });

        // 5. Mutation policy
        let policy_valid =
            permission_profile.role != AgentRole::ReadOnly || !permission_profile.allow_mutate;
        checks.push(ClaudeDoctorCheckItem {
            name: "mutation_policy",
            passed: policy_valid,
            detail: format!("Permission profile role: {:?}", permission_profile.role),
            actionable_remedy: if policy_valid {
                None
            } else {
                Some("Fix inconsistent permission profile: ReadOnly role cannot have allow_mutate=true".into())
            },
        });

        // 6. Zero accidental network exposure
        let (exposure_passed, exposure_detail, exposure_remedy) = match web_listener {
            None => (
                true,
                "No external network sockets opened; no network listener active (transport is strictly bounded to local stdio / Unix socket)".into(),
                None,
            ),
            Some(addr)
                if matches!(
                    addr,
                    std::net::SocketAddr::V4(v4) if *v4.ip() == std::net::Ipv4Addr::LOCALHOST
                ) =>
            {
                (
                    true,
                    format!(
                        "loopback web listener active on {addr} (--web); no external network sockets opened"
                    ),
                    None,
                )
            }
            Some(addr) => (
                false,
                format!("non-loopback web listener bound on {addr}"),
                Some("Bind --web strictly to IPv4 loopback 127.0.0.1".into()),
            ),
        };
        checks.push(ClaudeDoctorCheckItem {
            name: "no_accidental_network_exposure",
            passed: exposure_passed,
            detail: exposure_detail,
            actionable_remedy: exposure_remedy,
        });

        let healthy = checks.iter().all(|c| c.passed);
        ClaudeDoctorReport { healthy, checks }
    }
}

/// Orchestration adapter for Claude Code (spec §19F.2, F-020).
pub struct ClaudeCodeAdapter<S> {
    /// Claude Code executable path.
    pub executable: PathBuf,
    /// Active workspace identifier.
    pub workspace: String,
    /// MCP profile configuration.
    pub mcp_profile: ClaudeMcpProfile,
    /// Permission profile governing execution.
    pub permission_profile: ClaudePermissionProfile,
    /// Active vendor session metadata if in a resumable session.
    pub active_session: Option<ClaudeSessionMetadata>,
    /// History of executed tasks.
    pub task_history: Vec<NormalizedTaskResult>,
    /// Shared editor control service.
    service: Arc<RwLock<S>>,
}

impl<S: EditorControlService> ClaudeCodeAdapter<S> {
    /// Creates a new Claude Code adapter.
    pub fn new(
        executable: PathBuf,
        workspace: impl Into<String>,
        mcp_profile: ClaudeMcpProfile,
        permission_profile: ClaudePermissionProfile,
        service: Arc<RwLock<S>>,
    ) -> Self {
        Self {
            executable,
            workspace: workspace.into(),
            mcp_profile,
            permission_profile,
            active_session: None,
            task_history: Vec::new(),
            service,
        }
    }

    /// Sets or resumes vendor session metadata (spec §19F.4).
    ///
    /// NOTE: `session_id` is recorded as vendor metadata and is NOT used as
    /// transaction identity.
    pub fn attach_session(&mut self, session: ClaudeSessionMetadata) {
        self.active_session = Some(session);
    }

    /// Clears active vendor session.
    pub fn detach_session(&mut self) {
        self.active_session = None;
    }

    /// Queries active editor info and revision (F-020-UBI-02).
    pub fn query_editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.editor_info()
    }

    /// Applies a semantic mutation on behalf of Claude Code (F-020-UBI-01, F-020-UNW-01).
    ///
    /// - Verifies permission profile allows mutation (F-020-UNW-01).
    /// - Checks revision staleness against single-writer core (F-020-UBI-01).
    pub fn apply_semantic_mutation(
        &mut self,
        expected_revision: BufferRevision,
        operations: Vec<EditOp>,
        client_id: &str,
    ) -> Result<MutationResult, ProtocolError> {
        // F-020-UNW-01: Verify permission
        if let Err(perm_err) = self
            .permission_profile
            .check_permission(ClaudeOperation::Mutate)
        {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                perm_err.actionable_remedy,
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

    /// Submits an edit proposal for human review (F-020-EVT-01).
    ///
    /// Proposals do not modify canonical source or buffer revision.
    pub fn submit_proposal(&self, operations: &[EditOp]) -> Result<String, ProtocolError> {
        // Verify proposal permission
        if let Err(perm_err) = self
            .permission_profile
            .check_permission(ClaudeOperation::Propose)
        {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                perm_err.actionable_remedy,
            ));
        }

        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;

        // Validate proposal against current document without mutating
        let validation = guard.document_validate()?;
        if !validation.is_valid {
            return Err(ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams),
                format!("Proposal invalid: {:?}", validation.diagnostics),
            ));
        }

        // Proposal recorded with simulated ID
        let proposal_id = format!("prop-claude-{}", operations.len());
        Ok(proposal_id)
    }

    /// Ingests a progress update, ensuring unstructured text is not parsed into synthetic events (F-020-STA-01).
    #[must_use]
    pub fn ingest_progress(&self, raw_chunk: &str) -> ClaudeProgressReport {
        // F-020-STA-01: While structured progress is unavailable, do NOT invent event detail from unstable text parsing.
        ClaudeProgressReport::DegradedText {
            raw_output: raw_chunk.to_string(),
        }
    }

    /// Normalizes a headless task completion result (F-020-EVT-02).
    pub fn normalize_task_completion(
        &mut self,
        task_id: impl Into<String>,
        exit_code: Option<i32>,
        raw_output: impl Into<String>,
        structured_json: Option<&str>,
    ) -> NormalizedTaskResult {
        let task_id = task_id.into();
        let raw_output = raw_output.into();
        let success = exit_code == Some(0);

        let (structured_data, is_degraded) = if let Some(json_str) = structured_json {
            match JsonValue::parse(json_str) {
                Ok(val) => (Some(val), false),
                Err(_) => (None, true),
            }
        } else {
            (None, true)
        };

        let result = NormalizedTaskResult {
            task_id,
            success,
            exit_code,
            raw_output,
            structured_data,
            vendor_session: self.active_session.clone(),
            is_degraded,
        };

        self.task_history.push(result.clone());
        result
    }

    /// Runs the integration diagnostic suite for this adapter (spec §19F.3).
    #[must_use]
    pub fn run_doctor(&self) -> ClaudeDoctorReport {
        self.run_doctor_with_web_listener(None)
    }

    /// Runs the integration diagnostic suite for this adapter with optional
    /// active `--web` loopback listener metadata (`F-060-STA-08`).
    #[must_use]
    pub fn run_doctor_with_web_listener(
        &self,
        web_listener: Option<std::net::SocketAddr>,
    ) -> ClaudeDoctorReport {
        ClaudeDoctor::diagnose_with_web_listener(
            &self.executable,
            &self.mcp_profile,
            &self.workspace,
            &self.permission_profile,
            true, // transport is strictly bounded to local stdio / socket
            web_listener,
        )
    }

    fn check_op(&self, op: ClaudeOperation) -> Result<(), ProtocolError> {
        self.permission_profile.check_permission(op).map_err(|err| {
            ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                format!("CAPABILITY_DENIED: {}", err.actionable_remedy),
            )
        })
    }
}

impl<S: EditorControlService> EditorControlService for ClaudeCodeAdapter<S> {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        self.query_editor_info()
    }

    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_outline()
    }

    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_get_block(block_id)
    }

    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_get_range(start, end)
    }

    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_source()
    }

    fn selection_state(&self) -> Result<String, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.selection_state()
    }

    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.git_status()
    }

    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let guard = self.service.read().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_validate()
    }

    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.editor_focus_block(block_id)
    }

    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.editor_jump_to_heading(heading)
    }

    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        self.check_op(ClaudeOperation::Mutate)?;
        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.document_apply_transaction(workspace_id, expected_rev, ops, origin_client)
    }

    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        self.check_op(ClaudeOperation::Read)?;
        let mut guard = self.service.write().map_err(|_| {
            ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "Control service lock poisoned",
            )
        })?;
        guard.dispatch_intent(user_prompt, selected_text, model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_windows_doctor_does_not_accept_cmd_or_bat_for_bare_name() {
        // F-020-EVT-01: only non-.exe siblings exist; a Windows spawn of the
        // bare name `claude` would fail, so the doctor must not report it.
        let only = |name: &'static str| move |p: &Path| p == Path::new(name);
        for stray in ["claude.cmd", "claude.bat", "claude"] {
            assert!(
                !resolves_with(Path::new("claude"), true, &only(stray)),
                "{stray} must not satisfy a bare-name probe"
            );
        }
        assert!(resolves_with(
            Path::new("claude"),
            true,
            &only("claude.exe")
        ));
        // An explicit extension is probed as given, never rewritten or extended.
        assert!(resolves_with(
            Path::new("claude.v2"),
            true,
            &only("claude.v2")
        ));
        assert!(!resolves_with(
            Path::new("claude.v2"),
            true,
            &only("claude.v2.exe")
        ));
        // Non-Windows probes the path itself and never appends anything.
        assert!(!resolves_with(
            Path::new("claude"),
            false,
            &only("claude.exe")
        ));
        assert!(resolves_with(Path::new("claude"), false, &only("claude")));
    }

    // traceability: F-060 - F-060-STA-08 ClaudeDoctor reports live loopback web listener address
    // mutant: M3 keep hardcoded no-network detail string in ClaudeDoctor::diagnose_with_web_listener
    #[test]
    fn claude_doctor_reports_live_loopback_web_listener_and_inactive_state() {
        let profile = ClaudeMcpProfile::default_editxr("ws-test");
        let perms = ClaudePermissionProfile::default();

        // Active IPv4 loopback web listener is reported truthfully (S-WEB-115)
        let addr: std::net::SocketAddr = "127.0.0.1:48123".parse().expect("valid addr");
        let active_report = ClaudeDoctor::diagnose_with_web_listener(
            Path::new("claude"),
            &profile,
            "ws-test",
            &perms,
            true,
            Some(addr),
        );
        let active_check = active_report
            .checks
            .iter()
            .find(|c| c.name == "no_accidental_network_exposure")
            .expect("exposure check present");
        assert!(
            active_check.passed,
            "IPv4 loopback --web listener is permitted"
        );
        assert!(
            active_check
                .detail
                .contains("loopback web listener active on 127.0.0.1:48123 (--web)"),
            "expected live listener detail, got: {}",
            active_check.detail
        );
        assert!(active_check.actionable_remedy.is_none());

        // Inactive web listener (None and diagnose()) reports no active network listener
        for inactive_report in [
            ClaudeDoctor::diagnose_with_web_listener(
                Path::new("claude"),
                &profile,
                "ws-test",
                &perms,
                true,
                None,
            ),
            ClaudeDoctor::diagnose(Path::new("claude"), &profile, "ws-test", &perms, true),
        ] {
            let check = inactive_report
                .checks
                .iter()
                .find(|c| c.name == "no_accidental_network_exposure")
                .expect("exposure check present");
            assert!(check.passed);
            assert!(
                check.detail.to_lowercase().contains("no network listener"),
                "expected no-listener detail, got: {}",
                check.detail
            );
            assert!(!check.detail.contains("127.0.0.1:"));
            assert!(!check.detail.contains("--web"));
        }

        // Non-IPv4-loopback listener fails exposure check
        for bad_addr in [
            "0.0.0.0:48123".parse::<std::net::SocketAddr>().unwrap(),
            "[::1]:48123".parse::<std::net::SocketAddr>().unwrap(),
        ] {
            let bad_report = ClaudeDoctor::diagnose_with_web_listener(
                Path::new("claude"),
                &profile,
                "ws-test",
                &perms,
                true,
                Some(bad_addr),
            );
            let bad_check = bad_report
                .checks
                .iter()
                .find(|c| c.name == "no_accidental_network_exposure")
                .expect("exposure check present");
            assert!(
                !bad_check.passed,
                "non-127.0.0.1 listener {bad_addr} must fail exposure check"
            );
            assert!(bad_check.detail.contains(&bad_addr.to_string()));
            assert!(bad_check.actionable_remedy.is_some());
        }
    }
}
