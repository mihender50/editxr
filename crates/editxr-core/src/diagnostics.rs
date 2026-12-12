//! Diagnostics seam: honest doctor input plus redacted-on-the-way-out reports (F-050).
//!
//! `spec/traceability/features.yaml` records F-050 Diagnostics / Privacy Redaction
//! as `status: done`, `reach: 'no'`, with the note "`PrivacyRedactor` is never
//! called". Two library modules are both caller-less outside tests:
//! [`crate::doctor`] builds a human-readable integration report, and
//! [`crate::privacy`] can redact a [`crate::privacy::DiagnosticRecord`], but
//! nothing in production ever hands the first module's output to the second.
//!
//! This module is that seam. It exists so the editor never has to assemble the
//! two pieces itself and cannot get the order wrong: [`redacted_doctor_report`]
//! renders the doctor report first and redacts it last, so anything the probes
//! put into the rendered text — including a secret that arrived through a
//! probe's `details` or `remediation` string, or through an environment value
//! the doctor's own key-name check let through — is caught by
//! [`crate::privacy::PrivacyRedactor`] on the way out. Doing redaction before
//! rendering, or skipping it, is exactly the bug this change removes.
//!
//! The governing line is the spec annex at 8394: "Full file paths are replaced
//! with stable local hashes in persistent diagnostics by default. Interactive
//! doctor output may show a path needed for local remediation, but never
//! secrets."
//!
//! [`editor_probe_input`] is the other half of the seam: a pure helper so the
//! editor cannot invent facts about integrations it does not actually have.

use std::collections::HashMap;

use crate::doctor::{run_doctor_probe, ComponentStatus, DoctorProbesInput};
use crate::privacy::{DiagnosticRecord, PrivacyRedactor};

/// Runs the doctor probe, renders it, and returns a redacted [`DiagnosticRecord`].
///
/// **Order is the whole point**: the report is rendered first (step 2) and
/// redacted last (step 4). Anything a probe put into `details` or
/// `remediation` — or an environment value the doctor's own key-name-based
/// `sanitize_secret` did not catch because the key itself looked innocuous —
/// is still plain text inside the rendered report at step 2, and is only
/// removed when [`crate::privacy::PrivacyRedactor::sanitize_diagnostic`] runs
/// over the whole thing at step 4. Redacting earlier, or not at all, would let
/// that text reach persistent storage.
///
/// Steps:
/// 1. [`run_doctor_probe`] on `input` to get the report.
/// 2. [`crate::doctor::DoctorReport::render_report`] for the human-readable text.
/// 3. Build a [`DiagnosticRecord`] with `code` = `"DOCTOR"`, a `message` derived
///    from the actual probe results (never a fixed string), `path_hint` set to
///    the caller's `path_hint`, and `details` set to the rendered report.
/// 4. Return `redactor.sanitize_diagnostic(&record)`.
#[must_use]
pub fn redacted_doctor_report(
    input: &DoctorProbesInput,
    path_hint: Option<&str>,
    redactor: &PrivacyRedactor,
) -> DiagnosticRecord {
    let report = run_doctor_probe(input);
    let rendered = report.render_report();

    let total = report.probes.len();
    let healthy = report
        .probes
        .iter()
        .filter(|p| p.status == ComponentStatus::Healthy)
        .count();
    let worst = report
        .probes
        .iter()
        .map(|p| p.status)
        .max_by_key(|status| status_rank(*status))
        .unwrap_or(ComponentStatus::Healthy);

    let message = format!(
        "Doctor: {healthy}/{total} components healthy; worst status: {}",
        status_label(worst)
    );

    let record = DiagnosticRecord {
        code: "DOCTOR".to_string(),
        message,
        path_hint: path_hint.map(str::to_string),
        details: rendered,
    };

    redactor.sanitize_diagnostic(&record)
}

/// Ranks a [`ComponentStatus`] from best (0) to worst (3) for summarizing.
fn status_rank(status: ComponentStatus) -> u8 {
    match status {
        ComponentStatus::Healthy => 0,
        ComponentStatus::Unavailable => 1,
        ComponentStatus::Degraded => 2,
        ComponentStatus::ActionRequired => 3,
    }
}

/// Human-readable label for a [`ComponentStatus`], for the one-line summary.
fn status_label(status: ComponentStatus) -> &'static str {
    match status {
        ComponentStatus::Healthy => "Healthy",
        ComponentStatus::Unavailable => "Unavailable",
        ComponentStatus::Degraded => "Degraded",
        ComponentStatus::ActionRequired => "ActionRequired",
    }
}

/// What this binary can honestly claim about its own integrations (F-050).
///
/// `has_git` is the only field the caller supplies, because only the caller
/// (which can see the filesystem or a git handle) knows it. Every other field
/// is a fact about the shipping editor binary today, not a placeholder:
///
/// - `has_osc52: false` — `editxr-core` has no terminal handle to query and no
///   reachable way to ask a terminal whether it supports OSC52; claiming
///   support would be a guess, not a measurement. If a future caller gains a
///   real capability probe, it belongs in that caller, not here.
/// - `mcp_reachable: false` — no IPC server is ever constructed in the
///   shipping binary; `editxr-ipc`'s only reference from the app crate is a
///   `CRATE_NAME` string literal inside `print_usage()`, never a live socket.
/// - `codex_version_match: false` — the editor never shells out to, or checks
///   the version of, a Codex CLI; there is nothing to match against.
/// - `copilot_permitted: false` — the editor never queries a Copilot policy
///   endpoint; there is no autonomous-mutation permission to report.
/// - `env_vars: {}` — the editor inspects no environment variables today, and
///   an empty map keeps the rendered report deterministic, which a golden test
///   needs.
#[must_use]
pub fn editor_probe_input(has_git: bool) -> DoctorProbesInput {
    DoctorProbesInput {
        has_git,
        has_osc52: false,
        mcp_reachable: false,
        codex_version_match: false,
        copilot_permitted: false,
        env_vars: HashMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{editor_probe_input, redacted_doctor_report};
    use crate::doctor::DoctorProbesInput;
    use crate::privacy::PrivacyRedactor;

    fn all_true_input() -> DoctorProbesInput {
        DoctorProbesInput {
            has_git: true,
            has_osc52: true,
            mcp_reachable: true,
            codex_version_match: true,
            copilot_permitted: true,
            env_vars: std::collections::HashMap::new(),
        }
    }

    fn all_false_input() -> DoctorProbesInput {
        DoctorProbesInput::default()
    }

    // traceability: F-050 - the doctor's own sanitize_secret keys on the
    // env-var NAME (key/secret/token/password/auth), so a secret sitting under
    // an innocuous key sails through into the rendered report untouched. This
    // module's redaction must still catch it in `details`, proving redaction
    // happens after rendering rather than relying on the doctor alone.
    #[test]
    fn redacted_doctor_report_redacts_env_secret_missed_by_doctor_sanitizer() {
        let mut input = all_false_input();
        input.env_vars.insert(
            "BUILD_NOTES".to_string(),
            "ghp_abcdef0123456789zzzz".to_string(),
        );
        let redactor = PrivacyRedactor::default();

        let record = redacted_doctor_report(&input, None, &redactor);

        assert!(!record.details.contains("abcdef0123456789zzzz"));
        assert!(record.details.contains("[REDACTED]"));
    }

    // traceability: F-050 - persistent diagnostics never carry a raw path; the
    // annex at 8394 requires a stable local hash in its place.
    #[test]
    fn redacted_doctor_report_path_hint_is_hashed_not_raw() {
        let input = all_false_input();
        let redactor = PrivacyRedactor::default();

        let record = redacted_doctor_report(&input, Some("/home/user/secret/project"), &redactor);

        let hint = record.path_hint.expect("path_hint must be present");
        assert!(hint.starts_with("path#"));
        let hex = &hint["path#".len()..];
        assert_eq!(hex.len(), 16);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(hint, "/home/user/secret/project");
    }

    // traceability: F-050 - a fixed summary string is the bug this change
    // removes; the message must be a function of the actual probe results.
    #[test]
    fn redacted_doctor_report_summary_message_differs_with_probe_results() {
        let redactor = PrivacyRedactor::default();

        let healthy_record = redacted_doctor_report(&all_true_input(), None, &redactor);
        let unhealthy_record = redacted_doctor_report(&all_false_input(), None, &redactor);

        assert_ne!(healthy_record.message, unhealthy_record.message);
    }

    // traceability: F-050 - editor_probe_input must report what this binary can
    // honestly claim, and today that is "not available" for all three
    // integrations it never actually reaches.
    #[test]
    fn editor_probe_input_marks_integrations_unavailable() {
        let input = editor_probe_input(true);

        assert!(input.has_git);
        assert!(!input.has_osc52);
        assert!(!input.mcp_reachable);
        assert!(!input.codex_version_match);
        assert!(!input.copilot_permitted);
        assert!(input.env_vars.is_empty());
    }
}
