//! Native Model Context Protocol (MCP) server implementation (spec §19, §19A).
//!
//! Provides a capability-governed, revision-safe MCP server implementing
//! the protocol defined in `docs/protocol/` and spec §19A.

use editxr_document::{
    Affinity, AnchorId, AnchorRange, AnchorRef, BlockRelation, BufferRevision, ClientId, EditOp,
    NewBlock, StableBlockId,
};

use crate::capability::{AgentRole, CapabilityPolicy};
use crate::json::JsonValue;
use crate::lifecycle::{Lifecycle, ShutdownStep, StartupStep};
use crate::protocol::{
    jsonrpc_error, jsonrpc_success, mcp_tool_result, resources, ApplicationErrorCode, ErrorCode,
    ProtocolError, MCP_PROTOCOL_VERSION,
};
use crate::schema_registry::ProtocolSchemaRegistry;
use crate::service::EditorControlService;
use crate::transport::McpHandler;

/// Native MCP Server implementing [`McpHandler`] for framed transports.
pub struct McpServer<S: EditorControlService> {
    service: S,
    policy: CapabilityPolicy,
    lifecycle: Lifecycle,
    is_shutting_down: bool,
    client_counter: u64,
}

impl<S: EditorControlService> McpServer<S> {
    /// Creates a new MCP server with the given service and default policy.
    pub fn new(service: S) -> Self {
        let mut lifecycle = Lifecycle::new();
        let _ = lifecycle.advance_startup(StartupStep::LoadConfiguration);
        let _ = lifecycle.advance_startup(StartupStep::InitializeCapabilityPolicy);
        let _ = lifecycle.advance_startup(StartupStep::InitializeTransport);
        let _ = lifecycle.advance_startup(StartupStep::AdvertiseCapabilities);

        Self {
            service,
            policy: CapabilityPolicy::default(),
            lifecycle,
            is_shutting_down: false,
            client_counter: 1,
        }
    }

    /// Creates an MCP server with an explicit capability policy.
    pub fn with_policy(service: S, policy: CapabilityPolicy) -> Self {
        let mut server = Self::new(service);
        server.policy = policy;
        server
    }

    /// Sets the policy role.
    pub fn set_role(&mut self, role: AgentRole) {
        self.policy.role = role;
        self.policy.explicit_mask = None;
    }

    /// Stops agent mutations globally (spec §19K.2).
    pub fn stop_agent_mutations(&mut self) {
        self.policy.agent_mutations_stopped = true;
    }

    /// Returns a reference to the active capability policy.
    pub fn policy(&self) -> &CapabilityPolicy {
        &self.policy
    }

    /// Returns a mutable reference to the underlying control service.
    pub fn service_mut(&mut self) -> &mut S {
        &mut self.service
    }

    /// Returns a reference to the underlying control service.
    pub fn service(&self) -> &S {
        &self.service
    }

    /// Initiates orderly server shutdown sequence (§19A.9).
    pub fn shutdown(&mut self) {
        if !self.is_shutting_down {
            self.is_shutting_down = true;
            let _ = self
                .lifecycle
                .advance_shutdown(ShutdownStep::StopAcceptingRequests);
            let _ = self
                .lifecycle
                .advance_shutdown(ShutdownStep::DrainInFlightReads);
            let _ = self
                .lifecycle
                .advance_shutdown(ShutdownStep::RejectUncommittedMutations);
            let _ = self.lifecycle.advance_shutdown(ShutdownStep::StopTransport);
            let _ = self
                .lifecycle
                .advance_shutdown(ShutdownStep::ReleaseTransportResources);
        }
    }

    /// Whether the server has initiated shutdown.
    pub fn is_shutting_down(&self) -> bool {
        self.is_shutting_down
    }

    /// Sets the client counter.
    pub fn set_client_counter(&mut self, counter: u64) {
        self.client_counter = counter;
    }

    /// Dispatches a parsed JSON-RPC request and returns an optional JSON-RPC response.
    pub fn dispatch(&mut self, request_json: &JsonValue) -> Option<String> {
        let fields = match request_json {
            JsonValue::Object(pairs) => pairs,
            _ => {
                return Some(jsonrpc_error(
                    None,
                    &ProtocolError::invalid_request("request must be an object"),
                ));
            }
        };

        // Error responses may echo only an unambiguous, representable ID.
        let id = request_json.get("id").filter(|value| {
            valid_envelope_id(value) && fields.iter().filter(|(key, _)| key == "id").count() == 1
        });
        for field in ["jsonrpc", "id", "method", "params"] {
            if fields.iter().filter(|(key, _)| key == field).count() > 1 {
                return Some(jsonrpc_error(
                    id,
                    &ProtocolError::invalid_request(format!("duplicate top-level '{field}' field")),
                ));
            }
        }
        if request_json.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            return Some(jsonrpc_error(
                id,
                &ProtocolError::invalid_request("jsonrpc version must be the string '2.0'"),
            ));
        }
        if request_json
            .get("id")
            .is_some_and(|value| !valid_envelope_id(value))
        {
            return Some(jsonrpc_error(
                id,
                &ProtocolError::invalid_request(
                    "id must be string, null or a representable finite number",
                ),
            ));
        }
        let method = match request_json.get("method").and_then(JsonValue::as_str) {
            Some(m) => m,
            None => {
                return Some(jsonrpc_error(
                    id,
                    &ProtocolError::invalid_request("missing or non-string 'method'"),
                ));
            }
        };

        let params = request_json.get("params");
        if params.is_some_and(|value| !matches!(value, JsonValue::Object(_) | JsonValue::Array(_)))
        {
            return Some(jsonrpc_error(
                id,
                &ProtocolError::invalid_request("params must be an object or array"),
            ));
        }

        // Handle JSON-RPC 2.0 notifications (strictly absent `id`, not `"id": null`, ADR-044).
        if request_json.get("id").is_none()
            && (method == "initialized" || method.starts_with("notifications/"))
        {
            return None;
        }

        // If shutting down, reject mutations or requests
        if self.is_shutting_down {
            return Some(jsonrpc_error(
                id,
                &ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::AgentMutationsStopped),
                    "server has shut down",
                ),
            ));
        }

        match method {
            "initialize" => Some(self.handle_initialize(id)),
            "ping" => Some(jsonrpc_success(id, &JsonValue::Object(Vec::new()))),
            "tools/list" => Some(self.handle_tools_list(id)),
            "tools/call" => Some(self.handle_tools_call(id, params)),
            "resources/list" => Some(self.handle_resources_list(id)),
            "resources/read" => Some(self.handle_resources_read(id, params)),
            "prompts/list" => Some(self.handle_prompts_list(id)),
            "prompts/get" => Some(self.handle_prompts_get(id, params)),
            "shutdown" => {
                self.shutdown();
                Some(jsonrpc_success(
                    id,
                    &JsonValue::Object(vec![(
                        "status".into(),
                        JsonValue::String("shutdown".into()),
                    )]),
                ))
            }
            // Direct JSON-RPC method coexistence (spec §19.4, §19A.10)
            "editor.info" | "editor_info" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_editor_info(id, true))
            }
            "document.get_outline" | "document.outline" | "document_outline" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_document_outline(id, true))
            }
            "document.get_block" | "document_get_block" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_get_block(id, params, true))
            }
            "document.apply_transaction" | "document_apply_transaction" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_apply_transaction(id, params, true))
            }
            "editor.jump_to_heading" | "editor_jump_to_heading" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_jump_heading(id, params, true))
            }
            "editor.focus_block" | "editor_focus_block" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_focus_block(id, params, true))
            }
            "git.status" | "git_status" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_git_status(id, true))
            }
            "document.validate" | "document_validate" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_validate(id, true))
            }
            "document.dispatch_intent"
            | "document_dispatch_intent"
            | "intent.dispatch"
            | "intent_dispatch" => {
                if let Err(err) = self.policy.check_operation(method) {
                    return Some(jsonrpc_error(id, &err));
                }
                Some(self.handle_tool_dispatch_intent(id, params, true))
            }
            _ => Some(jsonrpc_error(id, &ProtocolError::method_not_found(method))),
        }
    }

    fn handle_initialize(&self, id: Option<&JsonValue>) -> String {
        let res = JsonValue::Object(vec![
            (
                "protocolVersion".into(),
                JsonValue::String(MCP_PROTOCOL_VERSION.into()),
            ),
            (
                "capabilities".into(),
                JsonValue::Object(vec![
                    ("tools".into(), JsonValue::Object(Vec::new())),
                    ("resources".into(), JsonValue::Object(Vec::new())),
                    ("prompts".into(), JsonValue::Object(Vec::new())),
                ]),
            ),
            (
                "serverInfo".into(),
                JsonValue::Object(vec![
                    ("name".into(), JsonValue::String("editxr".into())),
                    ("version".into(), JsonValue::String("0.1.0".into())),
                ]),
            ),
        ]);
        jsonrpc_success(id, &res)
    }

    /// The tools this server lists are exactly the tools `handle_tools_call` serves (MCP-SURF1).
    /// `document_get_range`, `document_changes_since` and `document_propose_transaction` are
    /// served only by the local socket listener and are not advertised here.
    fn handle_tools_list(&self, id: Option<&JsonValue>) -> String {
        let no_arguments = || object_schema(&[], &[]);
        let block_id = || {
            object_schema(
                &[(
                    "block_id",
                    r#"{"type":"string","minLength":1,"maxLength":128}"#,
                )],
                &["block_id"],
            )
        };
        let tools = vec![
            tool_descriptor("editor_info", "Returns editor version, active file, workspace, buffer revision, and dirty state", no_arguments()),
            tool_descriptor("document_outline", "Retrieves document heading outline and stable block IDs without transmitting full text", no_arguments()),
            tool_descriptor("document_get_block", "Retrieves content and representation of a single block by stable ID", block_id()),
            tool_descriptor("document_validate", "Runs non-destructive document validation", no_arguments()),
            tool_descriptor("editor_focus_block", "Moves human viewport and cursor to a stable block", block_id()),
            tool_descriptor(
                "editor_jump_to_heading",
                "Locates a heading by name and focuses it",
                object_schema(
                    &[("heading", r#"{"type":"string","maxLength":128}"#)],
                    &["heading"],
                ),
            ),
            tool_descriptor("document_apply_transaction", "Applies revision-safe semantic edit operations through the single-writer core", mutation_request_schema()),
            tool_descriptor("git_status", "Reads current Git and worktree status bar representation", no_arguments()),
            tool_descriptor(
                "document_dispatch_intent",
                "Evaluates natural language intent via TypeSafe Jev System One and computes deterministic structural transforms",
                object_schema(
                    &[
                        ("user_prompt", r#"{"type":"string"}"#),
                        ("selected_text", r#"{"type":"string"}"#),
                        ("model", r#"{"type":"string"}"#),
                    ],
                    &["user_prompt"],
                ),
            ),
        ];

        let res = JsonValue::Object(vec![("tools".into(), JsonValue::Array(tools))]);
        jsonrpc_success(id, &res)
    }

    fn handle_tools_call(&mut self, id: Option<&JsonValue>, params: Option<&JsonValue>) -> String {
        let Some(p) = params else {
            return jsonrpc_error(id, &ProtocolError::invalid_params("missing params object"));
        };

        let tool_name = match p.get("name").and_then(JsonValue::as_str) {
            Some(n) => n,
            None => {
                return jsonrpc_error(
                    id,
                    &ProtocolError::invalid_params("missing or non-string tool 'name'"),
                );
            }
        };

        let arguments = p.get("arguments");

        // Validate capability before dispatch (F-017-EVT-01, F-017-UNW-01)
        if let Err(err) = self.policy.check_operation(tool_name) {
            return jsonrpc_error(id, &err);
        }

        match tool_name {
            "editor_info" => self.handle_tool_editor_info(id, false),
            "document_outline" => self.handle_tool_document_outline(id, false),
            "document_get_block" => self.handle_tool_get_block(id, arguments, false),
            "document_apply_transaction" => {
                self.handle_tool_apply_transaction(id, arguments, false)
            }
            "git_status" => self.handle_tool_git_status(id, false),
            "document_validate" => self.handle_tool_validate(id, false),
            "editor_focus_block" => self.handle_tool_focus_block(id, arguments, false),
            "editor_jump_to_heading" => self.handle_tool_jump_heading(id, arguments, false),
            "document_dispatch_intent" | "intent_dispatch" => {
                self.handle_tool_dispatch_intent(id, arguments, false)
            }
            _ => jsonrpc_error(id, &ProtocolError::method_not_found(tool_name)),
        }
    }

    fn handle_tool_editor_info(&self, id: Option<&JsonValue>, direct: bool) -> String {
        match self.service.editor_info() {
            Ok(info) => {
                let val = JsonValue::Object(vec![
                    (
                        "editor_version".into(),
                        JsonValue::String(info.editor_version),
                    ),
                    (
                        "active_file".into(),
                        match info.active_file {
                            Some(f) => JsonValue::String(f),
                            None => JsonValue::Null,
                        },
                    ),
                    ("workspace_id".into(), JsonValue::String(info.workspace_id)),
                    ("revision".into(), JsonValue::Number(info.revision as f64)),
                    ("is_dirty".into(), JsonValue::Bool(info.is_dirty)),
                    (
                        "capabilities".into(),
                        JsonValue::Array(
                            info.capabilities
                                .into_iter()
                                .map(JsonValue::String)
                                .collect(),
                        ),
                    ),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_document_outline(&self, id: Option<&JsonValue>, direct: bool) -> String {
        match self.service.document_outline() {
            Ok(out) => {
                let headings_json = out
                    .headings
                    .into_iter()
                    .map(|h| {
                        JsonValue::Object(vec![
                            ("block_id".into(), JsonValue::String(h.block_id)),
                            ("level".into(), JsonValue::Number(f64::from(h.level))),
                            ("title".into(), JsonValue::String(h.title)),
                            ("line".into(), JsonValue::Number(h.line as f64)),
                            (
                                "byte_start".into(),
                                JsonValue::Number(h.byte_range.0 as f64),
                            ),
                            ("byte_end".into(), JsonValue::Number(h.byte_range.1 as f64)),
                        ])
                    })
                    .collect();

                let val = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(out.workspace_id)),
                    ("revision".into(), JsonValue::Number(out.revision as f64)),
                    ("headings".into(), JsonValue::Array(headings_json)),
                ]);

                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_get_block(
        &self,
        id: Option<&JsonValue>,
        args: Option<&JsonValue>,
        direct: bool,
    ) -> String {
        let block_id = match args
            .and_then(|a| a.get("block_id"))
            .and_then(JsonValue::as_str)
        {
            Some(b) => b,
            None => {
                return jsonrpc_error(id, &ProtocolError::invalid_params("missing 'block_id'"));
            }
        };

        match self.service.document_get_block(block_id) {
            Ok(blk) => {
                let val = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(blk.workspace_id)),
                    ("revision".into(), JsonValue::Number(blk.revision as f64)),
                    ("block_id".into(), JsonValue::String(blk.block_id)),
                    ("kind".into(), JsonValue::String(blk.kind)),
                    ("content".into(), JsonValue::String(blk.content)),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_apply_transaction(
        &mut self,
        id: Option<&JsonValue>,
        args: Option<&JsonValue>,
        direct: bool,
    ) -> String {
        let Some(args_obj) = args else {
            return jsonrpc_error(
                id,
                &ProtocolError::invalid_params("missing arguments object"),
            );
        };

        let workspace_id_owned;
        let workspace_id = match args_obj.get("workspace_id").and_then(JsonValue::as_str) {
            Some(ws) => ws,
            None => {
                if direct {
                    workspace_id_owned = self
                        .service
                        .editor_info()
                        .map(|i| i.workspace_id)
                        .unwrap_or_else(|_| "default".to_string());
                    &workspace_id_owned
                } else {
                    return jsonrpc_error(
                        id,
                        &ProtocolError::invalid_params("missing 'workspace_id'"),
                    );
                }
            }
        };

        // Both MCP tools/call and direct JSON-RPC use this handler. Validate the
        // canonical mutation schema before parsing operations or calling the
        // service; direct calls may omit workspace_id and use the active one.
        let mut validated_args = args_obj.clone();
        if direct && args_obj.get("workspace_id").is_none() {
            if let JsonValue::Object(fields) = &mut validated_args {
                fields.push((
                    "workspace_id".to_owned(),
                    JsonValue::String(workspace_id.to_owned()),
                ));
            }
        }
        if let Err(error) = ProtocolSchemaRegistry::new().validate_mutation_request(&validated_args)
        {
            return jsonrpc_error(id, &error);
        }

        let expected_rev_num = match args_obj
            .get("expected_revision")
            .and_then(JsonValue::as_u64)
        {
            Some(r) => r,
            None => {
                return jsonrpc_error(
                    id,
                    &ProtocolError::invalid_params("missing 'expected_revision'"),
                );
            }
        };
        let expected_rev = BufferRevision::from_u64(expected_rev_num);

        let ops_array = match args_obj.get("operations").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => {
                return jsonrpc_error(
                    id,
                    &ProtocolError::invalid_params("missing 'operations' array"),
                );
            }
        };

        if ops_array.len() > editxr_document::MAX_OPS_PER_TRANSACTION {
            return jsonrpc_error(
                id,
                &ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                    "operations count exceeds 256 limit",
                ),
            );
        }

        let mut parsed_ops = Vec::with_capacity(ops_array.len());
        for op_val in ops_array {
            match parse_edit_operation(op_val) {
                Ok(op) => parsed_ops.push(op),
                Err(err) => return jsonrpc_error(id, &err),
            }
        }

        let client = ClientId(self.client_counter.to_string());
        self.client_counter = self.client_counter.saturating_add(1);

        match self.service.document_apply_transaction(
            workspace_id,
            expected_rev,
            parsed_ops,
            client,
        ) {
            Ok(mut_res) => {
                let val = JsonValue::Object(vec![
                    (
                        "workspace_id".into(),
                        JsonValue::String(mut_res.workspace_id),
                    ),
                    (
                        "previous_revision".into(),
                        JsonValue::Number(mut_res.previous_revision as f64),
                    ),
                    (
                        "revision".into(),
                        JsonValue::Number(mut_res.revision as f64),
                    ),
                    (
                        "transaction_id".into(),
                        JsonValue::String(mut_res.transaction_id),
                    ),
                    ("changed_blocks".into(), JsonValue::Array(Vec::new())),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_git_status(&self, id: Option<&JsonValue>, direct: bool) -> String {
        match self.service.git_status() {
            Ok(g) => {
                let val = JsonValue::Object(vec![
                    (
                        "branch".into(),
                        match g.branch {
                            Some(b) => JsonValue::String(b),
                            None => JsonValue::Null,
                        },
                    ),
                    (
                        "head_sha".into(),
                        match g.head_sha {
                            Some(s) => JsonValue::String(s),
                            None => JsonValue::Null,
                        },
                    ),
                    ("is_detached".into(), JsonValue::Bool(g.is_detached)),
                    ("is_rebasing".into(), JsonValue::Bool(g.is_rebasing)),
                    ("upstream".into(), JsonValue::String(g.upstream)),
                    ("file_status".into(), JsonValue::String(g.file_status)),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_validate(&self, id: Option<&JsonValue>, direct: bool) -> String {
        match self.service.document_validate() {
            Ok(v) => {
                let val = JsonValue::Object(vec![
                    ("is_valid".into(), JsonValue::Bool(v.is_valid)),
                    ("diagnostics".into(), JsonValue::Array(Vec::new())),
                    ("revision".into(), JsonValue::Number(v.revision as f64)),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_dispatch_intent(
        &mut self,
        id: Option<&JsonValue>,
        args: Option<&JsonValue>,
        direct: bool,
    ) -> String {
        let Some(args_obj) = args else {
            return jsonrpc_error(
                id,
                &ProtocolError::invalid_params("missing arguments object"),
            );
        };

        let user_prompt = match args_obj.get("user_prompt").and_then(JsonValue::as_str) {
            Some(p) => p,
            None => {
                return jsonrpc_error(id, &ProtocolError::invalid_params("missing 'user_prompt'"));
            }
        };

        let selected_text = args_obj
            .get("selected_text")
            .and_then(JsonValue::as_str)
            .unwrap_or("");

        let model = args_obj.get("model").and_then(JsonValue::as_str);

        match self
            .service
            .dispatch_intent(user_prompt, selected_text, model)
        {
            Ok(res) => {
                let val = JsonValue::Object(vec![
                    (
                        "target_operation".into(),
                        JsonValue::String(res.target_operation),
                    ),
                    (
                        "operation_name".into(),
                        JsonValue::String(res.operation_name),
                    ),
                    ("confidence".into(), JsonValue::Number(res.confidence)),
                    ("is_actionable".into(), JsonValue::Bool(res.is_actionable)),
                    (
                        "transformed_text".into(),
                        match res.transformed_text {
                            Some(t) => JsonValue::String(t),
                            None => JsonValue::Null,
                        },
                    ),
                    (
                        "rationale".into(),
                        match res.rationale {
                            Some(r) => JsonValue::String(r),
                            None => JsonValue::Null,
                        },
                    ),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_focus_block(
        &mut self,
        id: Option<&JsonValue>,
        args: Option<&JsonValue>,
        direct: bool,
    ) -> String {
        let block_id = match args
            .and_then(|a| a.get("block_id"))
            .and_then(JsonValue::as_str)
        {
            Some(b) => b,
            None => {
                return jsonrpc_error(id, &ProtocolError::invalid_params("missing 'block_id'"));
            }
        };

        match self.service.editor_focus_block(block_id) {
            Ok(f) => {
                let val = JsonValue::Object(vec![
                    ("block_id".into(), JsonValue::String(f.block_id)),
                    ("cursor_row".into(), JsonValue::Number(f.cursor_row as f64)),
                    ("cursor_col".into(), JsonValue::Number(f.cursor_col as f64)),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_tool_jump_heading(
        &mut self,
        id: Option<&JsonValue>,
        args: Option<&JsonValue>,
        direct: bool,
    ) -> String {
        let heading = match args
            .and_then(|a| a.get("heading"))
            .and_then(JsonValue::as_str)
        {
            Some(h) => h,
            None => {
                return jsonrpc_error(id, &ProtocolError::invalid_params("missing 'heading'"));
            }
        };

        match self.service.editor_jump_to_heading(heading) {
            Ok(j) => {
                let val = JsonValue::Object(vec![
                    ("heading".into(), JsonValue::String(j.heading)),
                    ("block_id".into(), JsonValue::String(j.block_id)),
                    ("row".into(), JsonValue::Number(j.row as f64)),
                ]);
                if direct {
                    jsonrpc_success(id, &val)
                } else {
                    mcp_tool_result(id, &val.serialize(), false)
                }
            }
            Err(err) => jsonrpc_error(id, &err),
        }
    }

    fn handle_resources_list(&self, id: Option<&JsonValue>) -> String {
        let res_list = vec![
            resource_item(resources::EDITOR, "Editor Overview", "application/json"),
            resource_item(
                resources::DOCUMENT,
                "Active Markdown Source",
                "text/markdown",
            ),
            resource_item(resources::OUTLINE, "Document Outline", "application/json"),
            resource_item(
                "editxr://document/block/{stable_block_id}",
                "Block Source",
                "text/markdown",
            ),
            resource_item(resources::SELECTION, "Selection State", "text/plain"),
            resource_item(
                resources::GIT_STATUS,
                "Git and Worktree Status",
                "application/json",
            ),
            resource_item(
                resources::DIAGNOSTICS,
                "Document Diagnostics",
                "application/json",
            ),
        ];

        let val = JsonValue::Object(vec![("resources".into(), JsonValue::Array(res_list))]);
        jsonrpc_success(id, &val)
    }

    fn handle_resources_read(&self, id: Option<&JsonValue>, params: Option<&JsonValue>) -> String {
        let uri = match params
            .and_then(|p| p.get("uri"))
            .and_then(JsonValue::as_str)
        {
            Some(u) => u,
            None => {
                return jsonrpc_error(
                    id,
                    &ProtocolError::invalid_params("missing 'uri' in params"),
                );
            }
        };

        // Every document-derived resource includes workspace_id and revision (mcp-resources.json)
        let (content_type, text_content) = match uri {
            resources::EDITOR => {
                let info = match self.service.editor_info() {
                    Ok(i) => i,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let j = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(info.workspace_id)),
                    ("revision".into(), JsonValue::Number(info.revision as f64)),
                    (
                        "editor_version".into(),
                        JsonValue::String(info.editor_version),
                    ),
                ]);
                ("application/json", j.serialize())
            }
            resources::DOCUMENT => {
                let (src, rev, ws) = match self.service.document_source() {
                    Ok(t) => t,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let j = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(ws)),
                    ("revision".into(), JsonValue::Number(rev as f64)),
                    ("content".into(), JsonValue::String(src)),
                ]);
                ("application/json", j.serialize())
            }
            resources::OUTLINE => {
                let out = match self.service.document_outline() {
                    Ok(o) => o,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let headings_json = out
                    .headings
                    .into_iter()
                    .map(|h| {
                        JsonValue::Object(vec![
                            ("block_id".into(), JsonValue::String(h.block_id)),
                            ("title".into(), JsonValue::String(h.title)),
                            ("level".into(), JsonValue::Number(f64::from(h.level))),
                        ])
                    })
                    .collect();
                let j = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(out.workspace_id)),
                    ("revision".into(), JsonValue::Number(out.revision as f64)),
                    ("headings".into(), JsonValue::Array(headings_json)),
                ]);
                ("application/json", j.serialize())
            }
            resources::SELECTION => {
                let sel = match self.service.selection_state() {
                    Ok(s) => s,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let (rev, ws) = match self.service.editor_info() {
                    Ok(i) => (i.revision, i.workspace_id),
                    Err(_) => (0, "default".to_string()),
                };
                let j = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(ws)),
                    ("revision".into(), JsonValue::Number(rev as f64)),
                    ("selection".into(), JsonValue::String(sel)),
                ]);
                ("application/json", j.serialize())
            }
            resources::GIT_STATUS => {
                let g = match self.service.git_status() {
                    Ok(g) => g,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let j = JsonValue::Object(vec![
                    ("upstream".into(), JsonValue::String(g.upstream)),
                    ("file_status".into(), JsonValue::String(g.file_status)),
                ]);
                ("application/json", j.serialize())
            }
            resources::DIAGNOSTICS => {
                let d = match self.service.document_validate() {
                    Ok(d) => d,
                    Err(e) => return jsonrpc_error(id, &e),
                };
                let (rev, ws) = match self.service.editor_info() {
                    Ok(i) => (i.revision, i.workspace_id),
                    Err(_) => (0, "default".to_string()),
                };
                let j = JsonValue::Object(vec![
                    ("workspace_id".into(), JsonValue::String(ws)),
                    ("revision".into(), JsonValue::Number(rev as f64)),
                    ("is_valid".into(), JsonValue::Bool(d.is_valid)),
                ]);
                ("application/json", j.serialize())
            }
            _ => {
                if let Some(block_id) = resources::parse_block_uri(uri) {
                    let blk = match self.service.document_get_block(block_id) {
                        Ok(b) => b,
                        Err(e) => return jsonrpc_error(id, &e),
                    };
                    let j = JsonValue::Object(vec![
                        ("workspace_id".into(), JsonValue::String(blk.workspace_id)),
                        ("revision".into(), JsonValue::Number(blk.revision as f64)),
                        ("block_id".into(), JsonValue::String(blk.block_id)),
                        ("content".into(), JsonValue::String(blk.content)),
                    ]);
                    ("application/json", j.serialize())
                } else {
                    return jsonrpc_error(
                        id,
                        &ProtocolError::new(
                            ErrorCode::Application(ApplicationErrorCode::InvalidAnchor),
                            format!("resource URI {uri:?} not recognized"),
                        ),
                    );
                }
            }
        };

        let res = JsonValue::Object(vec![(
            "contents".into(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("uri".into(), JsonValue::String(uri.to_string())),
                (
                    "mimeType".into(),
                    JsonValue::String(content_type.to_string()),
                ),
                ("text".into(), JsonValue::String(text_content)),
            ])]),
        )]);
        jsonrpc_success(id, &res)
    }

    fn handle_prompts_list(&self, id: Option<&JsonValue>) -> String {
        let prompts = vec![
            prompt_item(
                "review_current_section",
                "Reviews the current heading section for clarity",
            ),
            prompt_item(
                "propose_rewrite",
                "Proposes non-applied semantic edits for a block",
            ),
            prompt_item(
                "validate_spec_requirements",
                "Checks active document against spec requirements",
            ),
            prompt_item(
                "summarize_document",
                "Generates concise summary of the document",
            ),
            prompt_item(
                "identify_open_decisions",
                "Scans document for open questions and decisions",
            ),
            prompt_item(
                "generate_acceptance_tests",
                "Generates test cases for requirements",
            ),
        ];
        let val = JsonValue::Object(vec![("prompts".into(), JsonValue::Array(prompts))]);
        jsonrpc_success(id, &val)
    }

    fn handle_prompts_get(&self, id: Option<&JsonValue>, params: Option<&JsonValue>) -> String {
        let prompt_name = match params
            .and_then(|p| p.get("name"))
            .and_then(JsonValue::as_str)
        {
            Some(n) => n,
            None => {
                return jsonrpc_error(id, &ProtocolError::invalid_params("missing prompt 'name'"));
            }
        };

        let val = JsonValue::Object(vec![
            (
                "description".into(),
                JsonValue::String(format!("Prompt template for {prompt_name}")),
            ),
            (
                "messages".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![
                    ("role".into(), JsonValue::String("user".into())),
                    (
                        "content".into(),
                        JsonValue::Object(vec![
                            ("type".into(), JsonValue::String("text".into())),
                            (
                                "text".into(),
                                JsonValue::String(format!("Execute workflow for {prompt_name}")),
                            ),
                        ]),
                    ),
                ])]),
            ),
        ]);
        jsonrpc_success(id, &val)
    }
}

impl<S: EditorControlService> McpHandler for McpServer<S> {
    fn handle(&mut self, request_str: &str) -> Option<String> {
        let parsed = match JsonValue::parse(request_str) {
            Ok(v) => v,
            Err(e) => {
                return Some(jsonrpc_error(
                    None,
                    &ProtocolError::parse_error(format!("JSON parse error: {e}")),
                ));
            }
        };

        self.dispatch(&parsed)
    }
}

fn valid_envelope_id(value: &JsonValue) -> bool {
    match value {
        JsonValue::String(_) | JsonValue::Null => true,
        JsonValue::Number(number) => {
            // The serializer casts integral f64 values to i64. Its upper bound
            // is exclusive: i64::MAX itself rounds to 2^63 in this representation.
            number.is_finite()
                && (number.fract() != 0.0
                    || (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(number))
        }
        _ => false,
    }
}

fn tool_descriptor(name: &str, description: &str, input_schema: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("name".into(), JsonValue::String(name.into())),
        ("description".into(), JsonValue::String(description.into())),
        ("inputSchema".into(), input_schema),
    ])
}

/// An object schema from `(name, property schema JSON)` pairs and the required names. It never sets
/// `additionalProperties`: these handlers ignore arguments they do not read.
fn object_schema(properties: &[(&str, &str)], required: &[&str]) -> JsonValue {
    let properties = properties
        .iter()
        .map(|(name, schema)| {
            (
                (*name).to_owned(),
                JsonValue::parse(schema).expect("constant property schema"),
            )
        })
        .collect();
    let mut fields = vec![
        ("type".into(), JsonValue::String("object".into())),
        ("properties".into(), JsonValue::Object(properties)),
    ];
    if !required.is_empty() {
        fields.push((
            "required".into(),
            JsonValue::Array(
                required
                    .iter()
                    .map(|name| JsonValue::String((*name).into()))
                    .collect(),
            ),
        ));
    }
    JsonValue::Object(fields)
}

/// The committed `MutationRequest` schema with the definitions it refers to (directly or through
/// other definitions), so every `$ref` resolves inside the schema a client receives.
fn mutation_request_schema() -> JsonValue {
    let registry = JsonValue::parse(include_str!(
        "../protocol/editor-control-service.schema.json"
    ))
    .expect("committed protocol schema is JSON");
    let defs = registry.get("$defs").expect("committed $defs");
    let JsonValue::Object(fields) = defs
        .get("MutationRequest")
        .expect("committed MutationRequest")
        .clone()
    else {
        unreachable!("committed MutationRequest is an object")
    };
    let mut wanted: Vec<String> = Vec::new();
    let mut pending = vec![JsonValue::Object(fields.clone())];
    while let Some(value) = pending.pop() {
        collect_def_refs(&value, &mut |name| {
            if !wanted.iter().any(|seen| seen == name) {
                wanted.push(name.to_owned());
                pending.push(defs.get(name).expect("a committed definition").clone());
            }
        });
    }
    let carried = defs
        .as_object()
        .expect("committed $defs is an object")
        .iter()
        .filter(|(name, _)| wanted.contains(name))
        .cloned()
        .collect();
    JsonValue::Object(
        fields
            .into_iter()
            .chain(std::iter::once((
                "$defs".into(),
                JsonValue::Object(carried),
            )))
            .collect(),
    )
}

fn collect_def_refs(value: &JsonValue, found: &mut dyn FnMut(&str)) {
    match value {
        JsonValue::Object(fields) => {
            for (key, inner) in fields {
                match (key.as_str(), inner.as_str()) {
                    ("$ref", Some(target)) => {
                        if let Some(name) = target.strip_prefix("#/$defs/") {
                            found(name);
                        }
                    }
                    _ => collect_def_refs(inner, found),
                }
            }
        }
        JsonValue::Array(items) => items.iter().for_each(|item| collect_def_refs(item, found)),
        _ => {}
    }
}

fn resource_item(uri: &str, name: &str, mime_type: &str) -> JsonValue {
    JsonValue::Object(vec![
        ("uri".into(), JsonValue::String(uri.into())),
        ("name".into(), JsonValue::String(name.into())),
        ("mimeType".into(), JsonValue::String(mime_type.into())),
    ])
}

fn prompt_item(name: &str, description: &str) -> JsonValue {
    JsonValue::Object(vec![
        ("name".into(), JsonValue::String(name.into())),
        ("description".into(), JsonValue::String(description.into())),
    ])
}

fn parse_edit_operation(val: &JsonValue) -> Result<EditOp, ProtocolError> {
    let op_type = val
        .get("op")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ProtocolError::invalid_params("operation missing 'op' tag"))?;

    match op_type {
        "insert_text" => {
            let text = val
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| ProtocolError::invalid_params("insert_text missing 'text'"))?;
            let at = parse_anchor_ref(val.get("at"))?;
            Ok(EditOp::InsertText {
                at,
                text: text.to_string(),
            })
        }
        "delete_range" => {
            let start = parse_anchor_ref(val.get("start"))?;
            let end = parse_anchor_ref(val.get("end"))?;
            Ok(EditOp::DeleteRange {
                range: AnchorRange { start, end },
            })
        }
        "replace_range" => {
            let start = parse_anchor_ref(val.get("start"))?;
            let end = parse_anchor_ref(val.get("end"))?;
            let text = val
                .get("text")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| ProtocolError::invalid_params("replace_range missing 'text'"))?;
            Ok(EditOp::ReplaceRange {
                range: AnchorRange { start, end },
                text: text.to_string(),
            })
        }
        "insert_block" => {
            let relation_str = val
                .get("relation")
                .and_then(JsonValue::as_str)
                .unwrap_or("after");
            let target_block_id = val
                .get("block_id")
                .and_then(JsonValue::as_str)
                .unwrap_or("blk_0");
            let md = val
                .get("markdown")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let relation = if relation_str == "before" {
                BlockRelation::Before(StableBlockId(target_block_id.to_string()))
            } else {
                BlockRelation::After(StableBlockId(target_block_id.to_string()))
            };
            Ok(EditOp::InsertBlock {
                relation,
                block: NewBlock {
                    markdown: md.to_string(),
                },
            })
        }
        "delete_block" => {
            let block_id = val
                .get("block_id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| ProtocolError::invalid_params("delete_block missing 'block_id'"))?;
            Ok(EditOp::DeleteBlock {
                block: StableBlockId(block_id.to_string()),
            })
        }
        other => Err(ProtocolError::invalid_params(format!(
            "unknown operation {other:?}"
        ))),
    }
}

fn parse_anchor_ref(val: Option<&JsonValue>) -> Result<AnchorRef, ProtocolError> {
    let Some(obj) = val else {
        return Err(ProtocolError::invalid_params("missing anchor reference"));
    };

    let anchor_id = obj
        .get("anchor_id")
        .and_then(JsonValue::as_str)
        .unwrap_or("anc_0");
    let affinity_str = obj
        .get("affinity")
        .and_then(JsonValue::as_str)
        .unwrap_or("after");

    let affinity = if affinity_str == "before" {
        Affinity::Before
    } else {
        Affinity::After
    };

    Ok(AnchorRef {
        anchor_id: AnchorId(anchor_id.to_string()),
        affinity,
    })
}
