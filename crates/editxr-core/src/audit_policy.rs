//! F-047 audit-trail reachability: core's own audit vocabulary, and the
//! policy that decides which read-only refusals belong in the trail.
//!
//! `docs/architecture/dependency-direction.toml` lists `editxr-ipc` among the
//! crates `editxr-core` must never reach, directly or transitively. The audit
//! store itself — `AgentAuditManager`, `AuditCategory`, `AuditEventInput` —
//! lives in `crates/editxr-ipc/src/audit.rs`, so core cannot name any of
//! those types. This mirrors [`crate::effect::WriteExpectation`], whose doc
//! comment states core's own vocabulary and leaves mapping it onto the
//! adapter's types to a caller that may depend on both. Here, that caller is
//! the editor: it maps [`AuditEvent`] onto the ipc crate's `AuditEventInput`
//! and picks a category, but that mapping is not this module's job.
//!
//! # Why `is_auditable_denial` cannot be the whole filter
//!
//! The editor refuses many things, and not all of them belong in the audit
//! trail. Some refusals are command-level policy or capability denials worth
//! recording: Save, Save As, intent dispatch, undo/redo, and capability
//! revalidation. Others are per-keystroke refusals: `insert_char`,
//! `insert_newline`, and `delete_backward` each refuse on every single
//! keypress against a read-only buffer. The audit store is a bounded ring
//! buffer of 1000 records per category (see `RetentionPolicy` in
//! `editxr-ipc`'s `audit` module), so auditing every refused keystroke would
//! evict every meaningful record within seconds of someone holding a key
//! down. A trail that floods is a trail that destroys its own evidence.
//!
//! [`is_auditable_denial`] is implemented against message text, because that
//! is all core has here, and message text alone cannot tell command-level
//! denials apart from per-keystroke ones: the editor's own denial messages
//! reuse the exact wording `"Cannot edit: document is read-only"` for intent
//! dispatch and undo/redo *and* for `insert_char`, `insert_newline`, and
//! `delete_backward`. So this function's honest contract is narrower than
//! "should this be audited": it recognises a read-only policy refusal, as
//! opposed to an ordinary I/O or validation error. Deciding *which*
//! call sites feed their denial message to this function at all — the
//! actual per-keystroke exclusion — is the editor's job, made at the call
//! site, not something this function can do from the string alone.

/// What kind of auditable thing happened, in core's own vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditKind {
    /// A human approved an agent-proposed or high-risk operation.
    ApprovalGranted,
    /// A human rejected an agent-proposed or high-risk operation.
    ApprovalRejected,
    /// A capability check refused an operation.
    CapabilityDenied,
}

/// One auditable event, fully described, with no adapter types named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    /// What kind of event this is.
    pub kind: AuditKind,
    /// Stable action string shared with `editxr-ipc`'s audit tests.
    pub action: String,
    /// Human-readable detail naming what happened.
    pub details: String,
}

/// Builds the [`AuditEvent`] for an approval decision.
///
/// `action` is the stable string `"APPROVAL_GRANTED"` or
/// `"APPROVAL_REJECTED"` depending on `granted` — the same strings
/// `crates/editxr-ipc/tests/agent_audit_tests.rs` asserts on for the same
/// concept, so core and the adapter share one vocabulary for this action.
#[must_use]
pub fn approval_event(operation: &str, confidence: f64, granted: bool) -> AuditEvent {
    let kind = if granted {
        AuditKind::ApprovalGranted
    } else {
        AuditKind::ApprovalRejected
    };
    let action = if granted {
        "APPROVAL_GRANTED"
    } else {
        "APPROVAL_REJECTED"
    };
    AuditEvent {
        kind,
        action: action.to_string(),
        details: format!("operation={operation}, confidence={confidence:.2}"),
    }
}

/// Builds the [`AuditEvent`] for a capability-policy denial.
#[must_use]
pub fn capability_denied_event(capability: &str, command_id: &str) -> AuditEvent {
    AuditEvent {
        kind: AuditKind::CapabilityDenied,
        action: "CAPABILITY_DENIED".to_string(),
        details: format!("capability={capability}, command={command_id}"),
    }
}

/// Recognises a read-only policy refusal message, as opposed to an ordinary
/// I/O or validation error.
///
/// This is **not** the decision of which refusals get audited — see the
/// module doc comment. It only tells a read-only policy refusal apart from
/// other kinds of failure message; the per-keystroke exclusion is the
/// editor's call-site responsibility, made before this function is ever
/// consulted for those refusals.
#[must_use]
pub fn is_auditable_denial(message: &str) -> bool {
    message == "Cannot save: document is read-only"
        || message == "Cannot edit: document is read-only"
        || message == "Cannot commit: document is read-only"
}

#[cfg(test)]
mod tests {
    use super::{approval_event, capability_denied_event, is_auditable_denial, AuditKind};

    // traceability: F-047 - a granted approval must carry ApprovalGranted and
    // the stable "APPROVAL_GRANTED" string the ipc audit tests already use.
    #[test]
    fn approval_event_granted_has_stable_action_and_kind() {
        let event = approval_event("delete_file", 0.9, true);

        assert_eq!(event.kind, AuditKind::ApprovalGranted);
        assert_eq!(event.action, "APPROVAL_GRANTED");
    }

    // traceability: F-047 - a rejected approval must carry ApprovalRejected and
    // the stable "APPROVAL_REJECTED" string the ipc audit tests already use.
    #[test]
    fn approval_event_rejected_has_stable_action_and_kind() {
        let event = approval_event("delete_file", 0.42, false);

        assert_eq!(event.kind, AuditKind::ApprovalRejected);
        assert_eq!(event.action, "APPROVAL_REJECTED");
    }

    // traceability: F-047 - the confidence must appear in details formatted to
    // two decimal places, since that is the precision the trail records.
    #[test]
    fn approval_event_details_include_formatted_confidence() {
        let event = approval_event("rename_symbol", 0.5, true);

        assert!(event.details.contains("rename_symbol"));
        assert!(event.details.contains("0.50"));
    }

    // traceability: F-047 - a capability denial must name both the refused
    // capability and the command it was refused for, so the trail is legible
    // without cross-referencing another log.
    #[test]
    fn capability_denied_event_names_capability_and_command() {
        let event = capability_denied_event("fs.write", "cmd-42");

        assert_eq!(event.kind, AuditKind::CapabilityDenied);
        assert_eq!(event.action, "CAPABILITY_DENIED");
        assert!(event.details.contains("fs.write"));
        assert!(event.details.contains("cmd-42"));
    }

    // traceability: F-047 - the three exact read-only refusal messages the
    // editor emits for Save, edit-intent, and commit denials must be
    // recognised as auditable policy refusals.
    #[test]
    fn is_auditable_denial_accepts_read_only_policy_refusal() {
        assert!(is_auditable_denial("Cannot save: document is read-only"));
        assert!(is_auditable_denial("Cannot edit: document is read-only"));
        assert!(is_auditable_denial("Cannot commit: document is read-only"));
    }

    // traceability: F-047 - an ordinary I/O or validation failure is not a
    // read-only policy refusal and must not be reported as one.
    #[test]
    fn is_auditable_denial_rejects_ordinary_error_message() {
        assert!(!is_auditable_denial("Save failed: disk full"));
    }
}
