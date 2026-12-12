//! Agent Approval and Audit Retention (F-047, P2-03).
//!
//! Enforces:
//! - F-047-UBI-01: Canonical source, workspace identity, capability policy, revision checks,
//!   and single-writer reducer are preserved.
//! - F-047-UNW-01: If agent approval or audit operations fail or are rejected, canonical
//!   document state and buffer revisions are preserved without partial mutation.
//! - Strict separation between undo history, agent transaction attribution, security audit,
//!   and diagnostic logs (P2-03).
//! - Bounded audit retention policy.

use std::collections::{HashMap, VecDeque};

/// Category of audit event (P2-03: separation of audit semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditCategory {
    /// Agent transaction attribution (which agent performed which mutation, revision, timestamp).
    AgentTransaction,
    /// Human approval decision (approved or rejected an agent proposal or high-risk operation).
    ApprovalDecision,
    /// Security audit (blocked untrusted operations, permission/capability denials).
    SecurityAudit,
    /// Diagnostic logs (system failures, recovery events, performance warnings).
    DiagnosticLog,
}

/// Retention policy for bounded audit storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Maximum number of audit records retained per category. Default 1000.
    pub max_records_per_category: usize,
    /// Retention window in seconds (0 for unbounded time within capacity limit).
    pub retention_secs: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_records_per_category: 1000,
            retention_secs: 86400 * 7, // 7 days default
        }
    }
}

/// Single immutable audit log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    /// Monotonic record sequence identifier.
    pub id: u64,
    /// Timestamp in Unix seconds.
    pub timestamp_secs: u64,
    /// Category of the audit entry.
    pub category: AuditCategory,
    /// Identifier of the agent if initiated by an agent.
    pub agent_id: Option<String>,
    /// Bound workspace identifier.
    pub workspace_id: String,
    /// Buffer revision associated with this action, if applicable.
    pub buffer_revision: Option<u64>,
    /// Action description or operation name.
    pub action: String,
    /// Structured or textual details of the event.
    pub details: String,
}

/// Lifecycle status of an agent approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalStatus {
    /// Pending human review.
    Pending,
    /// Approved by human operator.
    Approved,
    /// Rejected by human operator.
    Rejected,
}

/// An agent action or mutation requiring human approval before commitment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentApprovalRequest {
    /// Unique request identifier.
    pub request_id: String,
    /// Originating agent identifier.
    pub agent_id: String,
    /// Bound workspace identifier.
    pub workspace_id: String,
    /// Target buffer revision expected by the agent.
    pub target_revision: u64,
    /// Human-readable explanation of what the agent wants to perform.
    pub description: String,
    /// Current approval status.
    pub status: ApprovalStatus,
    /// Reason provided upon approval or rejection.
    pub decision_reason: Option<String>,
    /// Timestamp of submission.
    pub submitted_secs: u64,
}

/// Errors originating from agent approval or audit operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditError {
    /// Approval request not found with given ID.
    RequestNotFound(String),
    /// Request has already been resolved and cannot be changed.
    AlreadyResolved(String),
    /// Precondition failed (e.g. revision mismatch or empty agent ID).
    PreconditionFailed(String),
}

/// Parameters for recording an audit event (F-047).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditEventInput<'a> {
    /// Timestamp in Unix seconds.
    pub timestamp_secs: u64,
    /// Event category.
    pub category: AuditCategory,
    /// Optional originating agent identifier.
    pub agent_id: Option<&'a str>,
    /// Bound workspace identifier.
    pub workspace_id: &'a str,
    /// Optional buffer revision.
    pub buffer_revision: Option<u64>,
    /// Action description or operation name.
    pub action: &'a str,
    /// Detailed diagnostic context.
    pub details: &'a str,
}

/// Manager for agent approvals and bounded audit retention (F-047).
#[derive(Debug, Clone)]
pub struct AgentAuditManager {
    policy: RetentionPolicy,
    next_record_id: u64,
    records: HashMap<AuditCategory, VecDeque<AuditRecord>>,
    approval_requests: HashMap<String, AgentApprovalRequest>,
}

impl AgentAuditManager {
    /// Creates a new audit manager with the given retention policy.
    #[must_use]
    pub fn new(policy: RetentionPolicy) -> Self {
        let mut records = HashMap::new();
        records.insert(AuditCategory::AgentTransaction, VecDeque::new());
        records.insert(AuditCategory::ApprovalDecision, VecDeque::new());
        records.insert(AuditCategory::SecurityAudit, VecDeque::new());
        records.insert(AuditCategory::DiagnosticLog, VecDeque::new());

        Self {
            policy,
            next_record_id: 1,
            records,
            approval_requests: HashMap::new(),
        }
    }

    /// Records an audit event, strictly enforcing category isolation and capacity bounds.
    pub fn record_event(&mut self, input: AuditEventInput<'_>) -> u64 {
        let id = self.next_record_id;
        self.next_record_id += 1;

        if self.policy.max_records_per_category == 0 {
            return id;
        }

        let record = AuditRecord {
            id,
            timestamp_secs: input.timestamp_secs,
            category: input.category,
            agent_id: input.agent_id.map(ToString::to_string),
            workspace_id: input.workspace_id.to_string(),
            buffer_revision: input.buffer_revision,
            action: input.action.to_string(),
            details: input.details.to_string(),
        };

        let deque = self.records.entry(input.category).or_default();
        if deque.len() >= self.policy.max_records_per_category {
            deque.pop_front();
        }
        deque.push_back(record);

        id
    }

    /// Submits a new agent approval request.
    ///
    /// # Errors
    ///
    /// Returns [`AuditError::PreconditionFailed`] if required fields are invalid or request ID is duplicate.
    pub fn submit_approval_request(
        &mut self,
        request: AgentApprovalRequest,
    ) -> Result<(), AuditError> {
        if request.request_id.is_empty() {
            return Err(AuditError::PreconditionFailed(
                "request_id cannot be empty".into(),
            ));
        }
        if request.agent_id.is_empty() {
            return Err(AuditError::PreconditionFailed(
                "agent_id cannot be empty".into(),
            ));
        }
        if request.workspace_id.is_empty() {
            return Err(AuditError::PreconditionFailed(
                "workspace_id cannot be empty".into(),
            ));
        }
        if request.status != ApprovalStatus::Pending {
            return Err(AuditError::PreconditionFailed(
                "approval request must be Pending".into(),
            ));
        }
        if request.decision_reason.is_some() {
            return Err(AuditError::PreconditionFailed(
                "decision_reason must be None when submitting".into(),
            ));
        }
        if self.approval_requests.contains_key(&request.request_id) {
            return Err(AuditError::PreconditionFailed(format!(
                "duplicate request_id: {}",
                request.request_id
            )));
        }

        self.approval_requests
            .insert(request.request_id.clone(), request);
        Ok(())
    }

    /// Resolves an approval request with a human decision.
    ///
    /// # Errors
    ///
    /// Returns [`AuditError::RequestNotFound`] if request ID does not exist,
    /// or [`AuditError::AlreadyResolved`] if request was previously decided.
    pub fn resolve_approval(
        &mut self,
        request_id: &str,
        approved: bool,
        reason: Option<&str>,
        timestamp_secs: u64,
    ) -> Result<ApprovalStatus, AuditError> {
        let (agent_id, workspace_id, target_revision) = {
            let req = self
                .approval_requests
                .get_mut(request_id)
                .ok_or_else(|| AuditError::RequestNotFound(request_id.to_string()))?;

            if req.status != ApprovalStatus::Pending {
                return Err(AuditError::AlreadyResolved(request_id.to_string()));
            }

            let new_status = if approved {
                ApprovalStatus::Approved
            } else {
                ApprovalStatus::Rejected
            };

            req.status = new_status;
            req.decision_reason = reason.map(ToString::to_string);

            (
                req.agent_id.clone(),
                req.workspace_id.clone(),
                req.target_revision,
            )
        };

        let new_status = if approved {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Rejected
        };

        // Record in audit log
        let action_str = if approved {
            "APPROVAL_GRANTED"
        } else {
            "APPROVAL_REJECTED"
        };
        let detail_str = format!(
            "request_id={}, agent_id={}, reason={}",
            request_id,
            agent_id,
            reason.unwrap_or("none")
        );

        self.record_event(AuditEventInput {
            timestamp_secs,
            category: AuditCategory::ApprovalDecision,
            agent_id: Some(&agent_id),
            workspace_id: &workspace_id,
            buffer_revision: Some(target_revision),
            action: action_str,
            details: &detail_str,
        });

        Ok(new_status)
    }

    /// Looks up an approval request by ID.
    #[must_use]
    pub fn get_approval_request(&self, request_id: &str) -> Option<&AgentApprovalRequest> {
        self.approval_requests.get(request_id)
    }

    /// Returns all audit records for a given category.
    #[must_use]
    pub fn get_records(&self, category: AuditCategory) -> Vec<&AuditRecord> {
        self.records
            .get(&category)
            .map(|d| d.iter().collect())
            .unwrap_or_default()
    }

    /// Prunes audit records older than the retention window.
    pub fn prune_expired(&mut self, current_time_secs: u64) {
        if self.policy.retention_secs == 0 {
            return;
        }

        let cutoff = current_time_secs.saturating_sub(self.policy.retention_secs);
        for deque in self.records.values_mut() {
            deque.retain(|record| record.timestamp_secs >= cutoff);
        }
    }
}
