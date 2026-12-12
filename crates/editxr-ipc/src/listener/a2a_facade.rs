//! The live A2A facade on the local socket (spec §19E, F-022).
//!
//! `editxr` is an editor and tool surface, so the facade stays narrow (§19E.1): it publishes an Agent
//! Card of the four editor skills the Card names (§19E.2), accepts a delegated task, runs the one editor
//! method that skill maps to, and answers with a task record whose identity is its own (§19E.3).
//! Network A2A stays off: the facade exists only on the private local socket (§19E.4).
//!
//! Decisions (recorded here because the spec leaves them open):
//! * Authorization maps skills to capabilities by dispatching through [`ForwardingHandler::invoke`], the
//!   same path a direct request takes. A task can therefore never do more than its own connection could
//!   do with the method the skill names. A delegated task requires a session that authenticated with a
//!   matching Editor or Proposer token (a Reviewer ceiling alone is also what an anonymous client holds,
//!   so it is not an identity) and ends with Global Stop Agents (F-027).
//! * Artifacts are text, at most [`MAX_ARTIFACTS`] per task and [`MAX_ARTIFACT_BYTES`] each. The task
//!   history keeps only artifact names and sizes, never content, and never the skill's output (§19E.4).
//! * Skills run to completion inside the request, so a task is `completed` or `failed` when it is
//!   answered. `a2a.disconnect` ends the supervisor link: new delegations are refused and tasks still
//!   `pending` or `running` become `disconnected`; reads, edits and MCP are untouched (§19M.5).
//! * A refusal for authorization or capability (codes 1003 and 1010) leaves no task behind.

use super::{ForwardingHandler, SERVER_ERROR};
use crate::a2a::{A2aSkill, A2aTaskStatus, AgentCard, AgentTaskBinding};
use crate::capability::{AgentRole, SessionRole};
use crate::json::JsonValue;
use crate::protocol::{
    jsonrpc_error, jsonrpc_success, ApplicationErrorCode, ErrorCode, ProtocolError,
};

/// Largest artifact the live facade accepts (the same cap as a bounded range read).
pub(super) const MAX_ARTIFACT_BYTES: usize = 65_536;
/// Most artifacts one task may carry.
pub(super) const MAX_ARTIFACTS: usize = 8;
/// Most task records the facade retains; the oldest finished record is evicted first.
pub(super) const MAX_TASKS: usize = 64;
/// Longest accepted identifier (task, sender, workspace, artifact name).
const MAX_ID_BYTES: usize = 128;
/// The artifact that carries the transaction of `propose_document_transaction`.
const TRANSACTION_ARTIFACT: &str = "transaction.json";

#[derive(Debug)]
struct TaskRecord {
    task_id: String,
    sender_id: String,
    skill_id: String,
    binding: AgentTaskBinding,
    status: A2aTaskStatus,
    /// Artifact names and byte sizes only.
    artifacts: Vec<(String, usize)>,
    error: Option<(i64, String)>,
}

/// Facade state shared by every connection of one listener.
#[derive(Debug)]
pub(super) struct A2aFacade {
    card: AgentCard,
    connected: bool,
    tasks: Vec<TaskRecord>,
}

impl Default for A2aFacade {
    fn default() -> Self {
        Self {
            card: AgentCard::default(),
            connected: true,
            tasks: Vec::new(),
        }
    }
}

fn status_wire(status: A2aTaskStatus) -> &'static str {
    match status {
        A2aTaskStatus::Pending => "pending",
        A2aTaskStatus::Running => "running",
        A2aTaskStatus::Completed => "completed",
        A2aTaskStatus::Failed => "failed",
        A2aTaskStatus::Disconnected => "disconnected",
    }
}

fn role_wire(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Admin => "admin",
        AgentRole::Editor => "editor",
        AgentRole::Reviewer => "reviewer",
        AgentRole::ReadOnly => "read_only",
    }
}

fn string(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

#[allow(clippy::cast_precision_loss)] // sizes are bounded far below 2^53
fn number(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

fn skill_json(skill: &A2aSkill) -> JsonValue {
    JsonValue::Object(vec![
        ("id".into(), string(&skill.id)),
        ("description".into(), string(&skill.description)),
        (
            "role_required".into(),
            string(role_wire(skill.role_required)),
        ),
    ])
}

fn task_json(task: &TaskRecord) -> JsonValue {
    let mut fields = vec![
        ("task_id".into(), string(&task.task_id)),
        ("sender_id".into(), string(&task.sender_id)),
        ("skill_id".into(), string(&task.skill_id)),
        ("workspace_id".into(), string(&task.binding.workspace)),
        ("status".into(), string(status_wire(task.status))),
        (
            "binding".into(),
            JsonValue::Object(vec![
                (
                    "orchestration_task".into(),
                    string(&task.binding.orchestration_task),
                ),
                (
                    "a2a_task".into(),
                    task.binding
                        .a2a_task
                        .as_deref()
                        .map_or(JsonValue::Null, string),
                ),
                ("workspace_id".into(), string(&task.binding.workspace)),
            ]),
        ),
        (
            "artifacts".into(),
            JsonValue::Array(
                task.artifacts
                    .iter()
                    .map(|(name, bytes)| {
                        JsonValue::Object(vec![
                            ("name".into(), string(name)),
                            ("bytes".into(), number(*bytes)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ];
    if let Some((code, message)) = &task.error {
        #[allow(clippy::cast_precision_loss)] // protocol codes are small
        let code = JsonValue::Number(*code as f64);
        fields.push((
            "error".into(),
            JsonValue::Object(vec![
                ("code".into(), code),
                ("message".into(), string(message)),
            ]),
        ));
    }
    JsonValue::Object(fields)
}

impl A2aFacade {
    fn card_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("name".into(), string(&self.card.name)),
            ("version".into(), string(&self.card.version)),
            ("description".into(), string(&self.card.description)),
            ("transport".into(), string("local-socket")),
            ("network".into(), JsonValue::Bool(false)),
            ("connected".into(), JsonValue::Bool(self.connected)),
            (
                "skills".into(),
                JsonValue::Array(self.card.skills.iter().map(skill_json).collect()),
            ),
        ])
    }

    fn disconnect(&mut self) -> usize {
        self.connected = false;
        let mut changed = 0;
        for task in &mut self.tasks {
            if matches!(task.status, A2aTaskStatus::Pending | A2aTaskStatus::Running) {
                task.status = A2aTaskStatus::Disconnected;
                changed += 1;
            }
        }
        changed
    }

    fn admit(&mut self, record: TaskRecord) -> Result<(), ProtocolError> {
        if self.tasks.iter().any(|task| task.task_id == record.task_id) {
            return Err(ProtocolError::invalid_params("task_id is already in use"));
        }
        if self.tasks.len() >= MAX_TASKS {
            let finished = self.tasks.iter().position(|task| {
                !matches!(task.status, A2aTaskStatus::Pending | A2aTaskStatus::Running)
            });
            match finished {
                Some(index) => {
                    self.tasks.remove(index);
                }
                None => {
                    return Err(ProtocolError::new(
                        ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                        format!("A2A task limit {MAX_TASKS} reached"),
                    ));
                }
            }
        }
        self.tasks.push(record);
        Ok(())
    }

    fn finish(&mut self, task_id: &str, status: A2aTaskStatus, error: Option<(i64, String)>) {
        if let Some(task) = self.tasks.iter_mut().find(|task| task.task_id == task_id) {
            // A disconnect that raced the run keeps its own terminal state.
            if matches!(task.status, A2aTaskStatus::Pending | A2aTaskStatus::Running) {
                task.status = status;
                task.error = error;
            }
        }
    }

    fn forget(&mut self, task_id: &str) {
        self.tasks.retain(|task| task.task_id != task_id);
    }
}

fn identifier<'a>(params: &'a JsonValue, key: &str) -> Result<&'a str, ProtocolError> {
    let value = params
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ProtocolError::invalid_params(format!("missing string {key:?}")))?;
    if value.is_empty() || value.len() > MAX_ID_BYTES || value.chars().any(char::is_control) {
        return Err(ProtocolError::invalid_params(format!(
            "{key:?} must be 1..={MAX_ID_BYTES} bytes without control characters"
        )));
    }
    Ok(value)
}

fn only(params: &JsonValue, allowed: &[&str]) -> Result<(), ProtocolError> {
    let pairs = params
        .as_object()
        .ok_or_else(|| ProtocolError::invalid_params("arguments must be an object"))?;
    match pairs
        .iter()
        .find(|(key, _)| !allowed.contains(&key.as_str()))
    {
        Some((key, _)) => Err(ProtocolError::invalid_params(format!(
            "unexpected property {key:?}"
        ))),
        None => Ok(()),
    }
}

fn artifacts_of(params: &JsonValue) -> Result<Vec<(String, String)>, ProtocolError> {
    let Some(list) = params.get("artifacts") else {
        return Ok(Vec::new());
    };
    let list = list
        .as_array()
        .ok_or_else(|| ProtocolError::invalid_params("'artifacts' must be an array"))?;
    if list.len() > MAX_ARTIFACTS {
        return Err(ProtocolError::new(
            ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
            format!("A2A task carries more than {MAX_ARTIFACTS} artifacts"),
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        only(item, &["name", "text"])?;
        let name = identifier(item, "name")?.to_owned();
        let text = item
            .get("text")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| ProtocolError::invalid_params("artifact needs a string 'text'"))?;
        if text.len() > MAX_ARTIFACT_BYTES {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ResourceLimit),
                format!(
                    "A2A artifact {name:?} exceeds the {MAX_ARTIFACT_BYTES} byte limit ({} > {MAX_ARTIFACT_BYTES})",
                    text.len()
                ),
            ));
        }
        out.push((name, text.to_owned()));
    }
    Ok(out)
}

impl ForwardingHandler {
    /// Serves one `a2a.*` request. Nothing here reaches the host except through [`Self::invoke`].
    pub(super) fn a2a(&self, id: &JsonValue, method: &str, params: Option<&JsonValue>) -> String {
        match self.a2a_reply(id, method, params) {
            Ok(Ok(value)) => jsonrpc_success(Some(id), &value),
            Ok(Err(wire)) => wire,
            Err(error) => jsonrpc_error(Some(id), &error),
        }
    }

    /// A verified session: an Editor or Proposer token matched at `session.authenticate`, not revoked.
    fn a2a_verified(&self, method: &str) -> Result<(), ProtocolError> {
        if self.credentials_revoked() {
            return Err(ProtocolError::agent_mutations_stopped());
        }
        match self.authenticated_role {
            Some(SessionRole::Editor | SessionRole::Proposer) => Ok(()),
            _ => Err(ProtocolError::capability_denied(
                method,
                "a2a_authenticated_session",
            )),
        }
    }

    fn a2a_reply(
        &self,
        id: &JsonValue,
        method: &str,
        params: Option<&JsonValue>,
    ) -> Result<Result<JsonValue, String>, ProtocolError> {
        match method {
            "a2a.agent_card" => {
                if let Some(params) = params {
                    only(params, &[])?;
                }
                let card = super::lock(&self.shared.a2a).card_json();
                Ok(Ok(card))
            }
            "a2a.get_task" => {
                self.a2a_verified(method)?;
                let params =
                    params.ok_or_else(|| ProtocolError::invalid_params("missing parameters"))?;
                only(params, &["task_id"])?;
                let task_id = identifier(params, "task_id")?;
                let facade = super::lock(&self.shared.a2a);
                let task = facade
                    .tasks
                    .iter()
                    .find(|task| task.task_id == task_id)
                    .ok_or_else(|| ProtocolError::invalid_params("unknown task_id"))?;
                Ok(Ok(task_json(task)))
            }
            "a2a.disconnect" | "a2a.reconnect" => {
                self.a2a_verified(method)?;
                if let Some(params) = params {
                    only(params, &[])?;
                }
                let mut facade = super::lock(&self.shared.a2a);
                let ended = if method == "a2a.disconnect" {
                    facade.disconnect()
                } else {
                    facade.connected = true;
                    0
                };
                Ok(Ok(JsonValue::Object(vec![
                    ("connected".into(), JsonValue::Bool(facade.connected)),
                    ("disconnected_tasks".into(), number(ended)),
                ])))
            }
            _ => self.a2a_delegate(id, params),
        }
    }

    /// Runs the one editor method a skill maps to, through the ordinary permission path.
    fn a2a_call(
        &self,
        id: &JsonValue,
        method: &str,
        params: Option<&JsonValue>,
    ) -> (JsonValue, String) {
        let wire = self.invoke(id, method, params, false);
        let parsed = JsonValue::parse(&wire).unwrap_or(JsonValue::Null);
        (parsed, wire)
    }

    fn a2a_delegate(
        &self,
        id: &JsonValue,
        params: Option<&JsonValue>,
    ) -> Result<Result<JsonValue, String>, ProtocolError> {
        const METHOD: &str = "a2a.delegate_task";
        self.a2a_verified(METHOD)?;
        if !super::lock(&self.shared.a2a).connected {
            return Err(ProtocolError::new(
                ErrorCode::Custom(SERVER_ERROR),
                "A2A_DISCONNECTED: the supervisor link is down; a2a.reconnect restores it",
            ));
        }
        let params = params.ok_or_else(|| ProtocolError::invalid_params("missing parameters"))?;
        only(
            params,
            &[
                "task_id",
                "sender_id",
                "skill_id",
                "workspace_id",
                "artifacts",
            ],
        )?;
        let task_id = identifier(params, "task_id")?.to_owned();
        let sender_id = identifier(params, "sender_id")?.to_owned();
        let skill_id = identifier(params, "skill_id")?.to_owned();
        let workspace = identifier(params, "workspace_id")?.to_owned();
        let artifacts = artifacts_of(params)?;
        let skill = super::lock(&self.shared.a2a)
            .card
            .skills
            .iter()
            .find(|skill| skill.id == skill_id)
            .cloned()
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
                    format!("skill {skill_id:?} is not advertised in the editxr Agent Card"),
                )
            })?;

        // The task is bound to the one workspace this editor serves; an unknown name never reaches it.
        let (info, info_wire) = self.a2a_call(id, "editor.info", None);
        if info.get("error").is_some() {
            return Ok(Err(info_wire));
        }
        let served = info
            .get("result")
            .and_then(|result| result.get("workspace_id"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if served != workspace {
            return Err(ProtocolError::workspace_mismatch(workspace, "not served"));
        }

        let record = TaskRecord {
            task_id: task_id.clone(),
            sender_id,
            skill_id: skill.id.clone(),
            binding: AgentTaskBinding {
                orchestration_task: format!("orch-{task_id}"),
                a2a_task: Some(task_id.clone()),
                vendor_session: None,
                workspace: workspace.clone(),
                related_blocks: Vec::new(),
            },
            status: A2aTaskStatus::Running,
            artifacts: artifacts
                .iter()
                .map(|(name, text)| (name.clone(), text.len()))
                .collect(),
            error: None,
        };
        super::lock(&self.shared.a2a).admit(record)?;

        let outcome = self.a2a_run(id, &skill, &workspace, &artifacts);
        let mut facade = super::lock(&self.shared.a2a);
        match outcome {
            Ok(output) => {
                facade.finish(&task_id, A2aTaskStatus::Completed, None);
                let task = facade
                    .tasks
                    .iter()
                    .find(|task| task.task_id == task_id)
                    .map_or(JsonValue::Null, task_json);
                Ok(Ok(JsonValue::Object(vec![
                    ("task".into(), task),
                    ("output".into(), output),
                ])))
            }
            Err(wire) => {
                let error = JsonValue::parse(&wire)
                    .ok()
                    .and_then(|value| value.get("error").cloned());
                let code = error
                    .as_ref()
                    .and_then(|error| error.get("code"))
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(SERVER_ERROR);
                let message = error
                    .as_ref()
                    .and_then(|error| error.get("message"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("task failed")
                    .to_owned();
                let denied = code == ApplicationErrorCode::CapabilityDenied.code()
                    || code == ApplicationErrorCode::AgentMutationsStopped.code();
                if denied {
                    // An authorization refusal changes nothing: no task is left behind.
                    facade.forget(&task_id);
                } else {
                    facade.finish(&task_id, A2aTaskStatus::Failed, Some((code, message)));
                }
                Ok(Err(wire))
            }
        }
    }

    /// The skill-to-method mapping (§19E.2). `Err` carries the wire error of the failing call.
    fn a2a_run(
        &self,
        id: &JsonValue,
        skill: &A2aSkill,
        workspace: &str,
        artifacts: &[(String, String)],
    ) -> Result<JsonValue, String> {
        let validate_params = JsonValue::Object(vec![("workspace_id".into(), string(workspace))]);
        let call = |method: &str, params: Option<&JsonValue>| -> Result<JsonValue, String> {
            let (value, wire) = self.a2a_call(id, method, params);
            if value.get("error").is_some() || value.get("result").is_none() {
                return Err(wire);
            }
            Ok(value.get("result").cloned().unwrap_or(JsonValue::Null))
        };
        match skill.id.as_str() {
            "navigate_document" => call("document.get_outline", None),
            "validate_document_specification" => call("document.validate", Some(&validate_params)),
            "review_markdown_document" => {
                let validation = call("document.validate", Some(&validate_params))?;
                let outline = call("document.get_outline", None)?;
                Ok(JsonValue::Object(vec![
                    ("validation".into(), validation),
                    ("outline".into(), outline),
                ]))
            }
            "propose_document_transaction" => {
                let bad = |detail: &str| {
                    jsonrpc_error(Some(id), &ProtocolError::invalid_params(detail.to_owned()))
                };
                let text = artifacts
                    .iter()
                    .find(|(name, _)| name == TRANSACTION_ARTIFACT)
                    .map(|(_, text)| text)
                    .ok_or_else(|| {
                        bad("propose_document_transaction needs a transaction.json artifact")
                    })?;
                let transaction = JsonValue::parse_with_limits(text, &self.limits)
                    .map_err(|_| bad("transaction.json is not valid JSON"))?;
                if transaction.as_object().is_none()
                    || transaction.get("workspace_id").and_then(JsonValue::as_str)
                        != Some(workspace)
                {
                    return Err(bad(
                        "transaction.json must be an object for the delegated workspace",
                    ));
                }
                call("proposal.submit", Some(&transaction))
            }
            other => Err(jsonrpc_error(
                Some(id),
                &ProtocolError::invalid_params(format!("skill {other:?} has no editor mapping")),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(task_id: &str, status: A2aTaskStatus) -> TaskRecord {
        TaskRecord {
            task_id: task_id.into(),
            sender_id: "herdr:supervisor".into(),
            skill_id: "navigate_document".into(),
            binding: AgentTaskBinding {
                orchestration_task: format!("orch-{task_id}"),
                a2a_task: Some(task_id.into()),
                vendor_session: None,
                workspace: "ws".into(),
                related_blocks: Vec::new(),
            },
            status,
            artifacts: Vec::new(),
            error: None,
        }
    }

    // mutant: M022-a2a-disconnect-keeps-running - leave running tasks running on disconnect.
    // traceability: F-022-STA-01 - disconnect ends only unfinished tasks and the delegation link.
    #[test]
    fn disconnect_ends_unfinished_tasks_only() {
        let mut facade = A2aFacade::default();
        facade.admit(record("a", A2aTaskStatus::Running)).unwrap();
        facade.admit(record("b", A2aTaskStatus::Completed)).unwrap();
        assert_eq!(facade.disconnect(), 1);
        assert!(!facade.connected);
        assert_eq!(facade.tasks[0].status, A2aTaskStatus::Disconnected);
        assert_eq!(facade.tasks[1].status, A2aTaskStatus::Completed);
        // A late finish cannot resurrect a disconnected task.
        facade.finish("a", A2aTaskStatus::Completed, None);
        assert_eq!(facade.tasks[0].status, A2aTaskStatus::Disconnected);
    }

    // mutant: M022-a2a-duplicate-task-id - accept a repeated task id.
    // traceability: F-022-EVT-01 - a task identity is unique and bounded in retention.
    #[test]
    fn task_ids_are_unique_and_retention_is_bounded() {
        let mut facade = A2aFacade::default();
        facade.admit(record("a", A2aTaskStatus::Completed)).unwrap();
        assert!(facade.admit(record("a", A2aTaskStatus::Running)).is_err());
        for n in 0..MAX_TASKS {
            facade
                .admit(record(&format!("t{n}"), A2aTaskStatus::Completed))
                .unwrap();
        }
        assert_eq!(facade.tasks.len(), MAX_TASKS);
        assert!(facade.tasks.iter().all(|task| task.task_id != "a"));
        let mut busy = A2aFacade::default();
        for n in 0..MAX_TASKS {
            busy.admit(record(&format!("r{n}"), A2aTaskStatus::Running))
                .unwrap();
        }
        let error = busy
            .admit(record("late", A2aTaskStatus::Running))
            .unwrap_err();
        assert_eq!(error.code.code(), 1006);
    }

    // traceability: F-022-UNW-01 - the task record never carries artifact content.
    #[test]
    fn task_json_reports_artifact_sizes_not_content() {
        let mut task = record("a", A2aTaskStatus::Completed);
        task.artifacts.push(("note.txt".into(), 12));
        let wire = task_json(&task).serialize();
        assert!(wire.contains("\"bytes\":12"), "{wire}");
        assert!(wire.contains("\"status\":\"completed\""), "{wire}");
    }
}
