//! Read-only stdio MCP session route for Claude Code (`editxr integrations claude mcp`, F-020, #412, ruling 1093).
//!
//! Serves [`McpServer`] over standard input and standard output backed by a [`Session::open`]
//! document and [`ClaudeCodeAdapter`] under [`AgentRole::ReadOnly`]. Never starts a Unix socket
//! listener, never opens a terminal UI, and never writes user or project configuration.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use editxr_core::state::{EditorState, PathKey};
use editxr_document::{BufferRevision, ClientId, DocumentState, EditOp};
use editxr_ipc::claude::{ClaudeCodeAdapter, ClaudeMcpProfile, ClaudePermissionProfile};
use editxr_ipc::limits::Limits;
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};
use editxr_ipc::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, JumpResult, MutationResult, OutlineResult,
    ValidateResult,
};
use editxr_ipc::transport::{McpTransport, StdioTransport};
use editxr_ipc::{AgentRole, CapabilityPolicy, McpServer};

use crate::Session;

/// Read-only [`EditorControlService`] backed by a [`Session::open`] document.
pub struct ClaudeSessionService {
    inner: InMemoryControlService,
}

impl ClaudeSessionService {
    /// Constructs a read-only service from an opened [`Session`] and [`DocumentState`].
    #[must_use]
    pub fn new(session: &Session, document: DocumentState, workspace_id: String) -> Self {
        let len_bytes = document.rope().len_bytes();
        let mut state = EditorState::default();
        state.anchors.insert_byte_offset("anc_0", 0);
        state.anchors.insert_byte_offset("anc_start", 0);
        state.anchors.insert_byte_offset("anc_end", len_bytes);
        state.document = document;
        state.path_key = Some(PathKey {
            canonical_path: session.resolved_path().to_path_buf(),
            path_generation: 1,
        });
        state.set_workspace_id(Some(workspace_id));
        Self {
            inner: InMemoryControlService { state },
        }
    }
}

impl EditorControlService for ClaudeSessionService {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        let mut info = self.inner.editor_info()?;
        // Read-only route: the policy refuses writes and navigation with 1003, so neither is listed.
        info.capabilities
            .retain(|cap| !matches!(cap.as_str(), "apply_transaction" | "navigate_editor"));
        Ok(info)
    }

    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        self.inner.document_outline()
    }

    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        self.inner.document_get_block(block_id)
    }

    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        self.inner.document_get_range(start, end)
    }

    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        self.inner.document_source()
    }

    fn selection_state(&self) -> Result<String, ProtocolError> {
        self.inner.selection_state()
    }

    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        self.inner.git_status()
    }

    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        self.inner.document_validate()
    }

    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        self.inner.editor_focus_block(block_id)
    }

    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        self.inner.editor_jump_to_heading(heading)
    }

    fn document_apply_transaction(
        &mut self,
        _workspace_id: &str,
        _expected_rev: BufferRevision,
        _ops: Vec<EditOp>,
        _origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
            "CAPABILITY_DENIED: integrations claude mcp is a read-only session",
        ))
    }

    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        self.inner
            .dispatch_intent(user_prompt, selected_text, model)
    }
}

fn validate_explicit_workspace(explicit: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some(dir) = explicit else {
        return Ok(None);
    };
    if dir.as_os_str().is_empty() {
        return Err("workspace directory path cannot be empty".into());
    }
    let meta = std::fs::metadata(dir)
        .map_err(|err| format!("cannot access workspace `{}`: {err}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "workspace path `{}` is not a directory",
            dir.display()
        ));
    }
    Ok(Some(dir.to_path_buf()))
}

fn resolve_workspace(validated_explicit: Option<PathBuf>, resolved_file: &Path) -> PathBuf {
    if let Some(dir) = validated_explicit {
        return dir;
    }
    if let Some(env_ws) = std::env::var_os("EDITXR_WORKSPACE").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_ws);
    }
    resolved_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Serves an initialized [`McpServer`] over `reader` and `writer` until EOF or transport error.
///
/// # Errors
/// Returns an error description if the MCP transport fails to start, if reading or decoding input
/// frames fails, or if writing or flushing output frames fails.
pub fn serve_claude_mcp_stdio<R: Read, W: Write>(
    session: &Session,
    document: DocumentState,
    workspace_path: &Path,
    mut reader: R,
    mut writer: W,
) -> Result<(), String> {
    let workspace_id = workspace_path.display().to_string();
    let mcp_profile = ClaudeMcpProfile::stdio_session(workspace_path, session.resolved_path());
    let permission_profile = ClaudePermissionProfile::for_role(AgentRole::ReadOnly);
    let service = ClaudeSessionService::new(session, document, workspace_id.clone());
    let adapter = ClaudeCodeAdapter::new(
        PathBuf::from("editxr"),
        workspace_id,
        mcp_profile,
        permission_profile,
        Arc::new(RwLock::new(service)),
    );
    let server = McpServer::with_policy(adapter, CapabilityPolicy::for_role(AgentRole::ReadOnly));
    let mut transport = StdioTransport::new(Limits::default());
    transport
        .start(server)
        .map_err(|err| format!("failed to start MCP transport: {err}"))?;

    let mut chunk = [0_u8; 8192];
    let result = loop {
        match reader.read(&mut chunk) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(0) => {
                if let Err(err) = transport.finish_input() {
                    break Err(format!("MCP transport error: {err}"));
                }
                if let Err(err) = writer.flush() {
                    break Err(format!("failed to flush MCP stdout: {err}"));
                }
                break Ok(());
            }
            Ok(n) => match transport.feed(&chunk[..n]) {
                Ok(frames) => {
                    for frame_bytes in frames {
                        if let Err(err) = writer.write_all(&frame_bytes) {
                            let _ = transport.shutdown();
                            return Err(format!("failed to write MCP frame: {err}"));
                        }
                    }
                    if let Err(err) = writer.flush() {
                        break Err(format!("failed to flush MCP frame: {err}"));
                    }
                }
                Err(err) => {
                    break Err(format!("MCP transport error: {err}"));
                }
            },
            Err(err) => {
                break Err(format!("failed to read MCP stdin: {err}"));
            }
        }
    };

    let _ = transport.shutdown();
    result
}

const MAX_DIAGNOSTIC_BYTES: usize = 480;

fn diagnostic(message: &str, code: u8) -> ExitCode {
    let mut clean = String::new();
    for ch in message.chars().filter(|c| !c.is_control()) {
        if clean.len() + ch.len_utf8() > MAX_DIAGNOSTIC_BYTES {
            break;
        }
        clean.push(ch);
    }
    eprintln!("editxr: {clean}");
    ExitCode::from(code)
}

/// Runs `editxr integrations claude mcp [--workspace DIR] FILE`.
#[must_use]
pub fn run_claude_mcp(workspace: Option<&Path>, file: &Path) -> ExitCode {
    let validated_ws = match validate_explicit_workspace(workspace) {
        Ok(ws) => ws,
        Err(err) => return diagnostic(&err, 1),
    };
    let (session, document) = match Session::open(file) {
        Ok(opened) => opened,
        Err(err) => return diagnostic(&err.to_string(), 1),
    };
    let workspace_path = resolve_workspace(validated_ws, session.resolved_path());

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match serve_claude_mcp_stdio(
        &session,
        document,
        &workspace_path,
        stdin.lock(),
        stdout.lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => diagnostic(&err, 1),
    }
}
