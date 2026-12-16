//! Tests for F-030 Help and Integration Doctor.

use std::collections::HashMap;

use editxr_core::doctor::{run_doctor_probe, ComponentStatus, DoctorProbesInput};
use editxr_core::state::EditorState;

#[test]
fn doctor_preserves_canonical_source_and_revision() {
    // F-030-UBI-01: Integration doctor MUST NOT mutate canonical document rope or advance revision.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);
    let rendered = report.render_report();
    assert!(rendered.contains("EditXR Integration Doctor"));

    // Assert document state in core remained completely untouched
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn doctor_consistent_with_revision_and_workspace() {
    // F-030-UBI-02: User-visible doctor state is consistent with workspace.
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);
    assert_ne!(report.probes, [] as [editxr_core::doctor::ProbeResult; 0]);
    assert_eq!(report.probes[0].name, "Filesystem");
}

#[test]
fn doctor_probes_components_without_document_mutation() {
    // F-030-EVT-01: Probes components without mutating user documents.
    let input = DoctorProbesInput::default();
    let report = run_doctor_probe(&input);

    // Multiple components probed
    assert!(report.probes.iter().any(|p| p.name == "Filesystem"));
    assert!(report.probes.iter().any(|p| p.name == "Git Worktree"));
    assert!(report.probes.iter().any(|p| p.name == "MCP Server"));
    assert!(report.probes.iter().any(|p| p.name == "Clipboard OSC52"));
    assert!(report.probes.iter().any(|p| p.name == "Codex CLI"));
    assert!(report.probes.iter().any(|p| p.name == "GitHub Copilot"));
}

#[test]
fn doctor_reports_unavailable_rather_than_failure_when_absent() {
    // F-030-STA-01: While external integration absent, report unavailable rather than failure unless required.
    let input = DoctorProbesInput {
        has_git: false,
        has_osc52: false,
        mcp_reachable: false,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    let git_probe = report
        .probes
        .iter()
        .find(|p| p.name == "Git Worktree")
        .unwrap();
    assert_eq!(git_probe.status, ComponentStatus::Unavailable);

    let mcp_probe = report
        .probes
        .iter()
        .find(|p| p.name == "MCP Server")
        .unwrap();
    assert_eq!(mcp_probe.status, ComponentStatus::Unavailable);
}

#[test]
fn doctor_never_prints_token_or_secret_values() {
    // F-030-UNW-01: Never print token or secret values in diagnostic report.
    let mut env = HashMap::new();
    env.insert(
        "TYPESAFE_API_KEY".to_string(),
        "sk-live-1234567890abcdef".to_string(),
    );
    env.insert(
        "COPILOT_TOKEN".to_string(),
        "gho_secret_token_value".to_string(),
    );
    env.insert("USER_NAME".to_string(), "developer".to_string());

    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: env,
    };
    let report = run_doctor_probe(&input);
    let output = report.render_report();

    // Sensitive values MUST be redacted
    assert!(!output.contains("sk-live-1234567890abcdef"));
    assert!(!output.contains("gho_secret_token_value"));
    assert!(output.contains("TYPESAFE_API_KEY=[REDACTED]"));
    assert!(output.contains("COPILOT_TOKEN=[REDACTED]"));
    // Non-sensitive values are preserved
    assert!(output.contains("USER_NAME=developer"));
}

#[test]
fn scenario_doctor_healthy_local_setup() {
    // Scenario: Healthy local setup
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    assert!(report
        .probes
        .iter()
        .all(|p| p.status == ComponentStatus::Healthy));
}

#[test]
fn scenario_doctor_mcp_unreachable() {
    // Scenario: MCP unreachable
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: false,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    let mcp = report
        .probes
        .iter()
        .find(|p| p.name == "MCP Server")
        .unwrap();
    assert_eq!(mcp.status, ComponentStatus::Unavailable);
    assert!(mcp.remediation.is_some());
    assert!(mcp.remediation.as_ref().unwrap().contains("socket path"));
}

#[test]
fn scenario_doctor_osc52_unavailable() {
    // Scenario: OSC52 unavailable
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: false,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    let clip = report
        .probes
        .iter()
        .find(|p| p.name == "Clipboard OSC52")
        .unwrap();
    assert_eq!(clip.status, ComponentStatus::Unavailable);
    assert!(clip.details.contains("falling back to internal buffer"));
}

#[test]
fn scenario_doctor_codex_version_mismatch() {
    // Scenario: Codex version mismatch
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: false,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    let codex = report
        .probes
        .iter()
        .find(|p| p.name == "Codex CLI")
        .unwrap();
    assert_eq!(codex.status, ComponentStatus::ActionRequired);
    assert!(codex.details.contains("version mismatch"));
    assert!(codex
        .remediation
        .as_ref()
        .unwrap()
        .contains("Upgrade Codex CLI"));
}

#[test]
fn scenario_doctor_enterprise_copilot_policy_deny() {
    // Scenario: Enterprise Copilot policy deny
    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: false,
        env_vars: HashMap::new(),
    };
    let report = run_doctor_probe(&input);

    let copilot = report
        .probes
        .iter()
        .find(|p| p.name == "GitHub Copilot")
        .unwrap();
    assert_eq!(copilot.status, ComponentStatus::ActionRequired);
    assert!(copilot
        .details
        .contains("policy denies autonomous mutations"));
}

#[test]
fn scenario_doctor_sanitized_report() {
    // Scenario: Sanitized report with secrets redacted
    let mut env = HashMap::new();
    env.insert(
        "ANTHROPIC_API_KEY".to_string(),
        "sk-ant-secret-key".to_string(),
    );
    env.insert("GIT_AUTH_PASSWORD".to_string(), "supersecret".to_string());

    let input = DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: env,
    };
    let report = run_doctor_probe(&input);
    let rendered = report.render_report();

    assert!(!rendered.contains("sk-ant-secret-key"));
    assert!(!rendered.contains("supersecret"));
    assert!(rendered.contains("ANTHROPIC_API_KEY=[REDACTED]"));
    assert!(rendered.contains("GIT_AUTH_PASSWORD=[REDACTED]"));
}

// traceability: F-030-FAIL-01 - with every component failing at once the report is still complete, never reports Healthy, and still redacts secrets.
// mutant: a failing probe is skipped or reported Ok; redaction is skipped when a probe fails.
#[test]
fn f030_every_component_failing_still_yields_a_full_redacted_report() {
    let mut env = HashMap::new();
    env.insert(
        "COPILOT_TOKEN".to_string(),
        "gho_secret_token_value".to_string(),
    );
    let healthy = run_doctor_probe(&DoctorProbesInput {
        has_git: true,
        has_osc52: true,
        mcp_reachable: true,
        codex_version_match: true,
        copilot_permitted: true,
        env_vars: HashMap::new(),
    });
    let failing = run_doctor_probe(&DoctorProbesInput {
        has_git: false,
        has_osc52: false,
        mcp_reachable: false,
        codex_version_match: false,
        copilot_permitted: false,
        env_vars: env,
    });

    assert_eq!(failing.probes.len(), healthy.probes.len());
    for (bad, good) in failing.probes.iter().zip(healthy.probes.iter()) {
        assert_eq!(bad.name, good.name);
    }
    assert!(
        failing
            .probes
            .iter()
            .filter(|p| matches!(
                p.name.as_str(),
                "Git Worktree" | "MCP Server" | "Codex" | "GitHub Copilot"
            ))
            .all(|p| p.status != ComponentStatus::Healthy),
        "{:?}",
        failing.probes
    );
    let output = failing.render_report();
    assert!(!output.contains("gho_secret_token_value"));
    assert!(output.contains("COPILOT_TOKEN=[REDACTED]"));
}

fn validate_doctor_report(
    report: &editxr_core::doctor::DoctorReport,
    rendered: &str,
    expected: &HashMap<&str, ComponentStatus>,
) -> Result<(), String> {
    if report.probes.len() != expected.len() {
        return Err("wrong probe count".into());
    }
    let mut seen = std::collections::HashSet::new();
    for probe in &report.probes {
        if !seen.insert(probe.name.as_str()) {
            return Err(format!("duplicate probe: {}", probe.name));
        }
        let Some(status) = expected.get(probe.name.as_str()) else {
            return Err(format!("unexpected probe: {}", probe.name));
        };
        if probe.status != *status {
            return Err(format!("wrong status: {}", probe.name));
        }
        let tag = match status {
            ComponentStatus::Healthy => "[OK]",
            ComponentStatus::Unavailable => "[UNAVAIL]",
            ComponentStatus::ActionRequired => "[ACTION]",
            ComponentStatus::Degraded => return Err("unexpected expected status".into()),
        };
        // Match the complete named component line, including its own status tag.
        let line = format!("{tag:<11} {}: {}", probe.name, probe.details);
        if rendered.lines().filter(|actual| *actual == line).count() != 1 {
            return Err(format!("wrong rendered line: {}", probe.name));
        }
    }
    Ok(())
}

// traceability: untraced - CB-DOCTOR-MIXED-01 checks local F-030 report consistency; issue #1350 forbids manifest edits.
// mutant: captured Codex CLI mismatch status changed to Healthy before the shared validator.
#[test]
fn cb_doctor_mixed_probe_matrix() {
    for mask in 0_u8..32 {
        let input = DoctorProbesInput {
            has_git: mask & 1 != 0,
            has_osc52: mask & 2 != 0,
            mcp_reachable: mask & 4 != 0,
            codex_version_match: mask & 8 != 0,
            copilot_permitted: mask & 16 != 0,
            env_vars: HashMap::new(),
        };
        let mut expected = HashMap::from([("Filesystem", ComponentStatus::Healthy)]);
        for (name, available, absent_status) in [
            ("Git Worktree", input.has_git, ComponentStatus::Unavailable),
            (
                "Clipboard OSC52",
                input.has_osc52,
                ComponentStatus::Unavailable,
            ),
            (
                "MCP Server",
                input.mcp_reachable,
                ComponentStatus::Unavailable,
            ),
            (
                "Codex CLI",
                input.codex_version_match,
                ComponentStatus::ActionRequired,
            ),
            (
                "GitHub Copilot",
                input.copilot_permitted,
                ComponentStatus::ActionRequired,
            ),
        ] {
            expected.insert(
                name,
                if available {
                    ComponentStatus::Healthy
                } else {
                    absent_status
                },
            );
        }
        let report = run_doctor_probe(&input);
        let rendered = report.render_report();
        assert_eq!(
            validate_doctor_report(&report, &rendered, &expected),
            Ok(()),
            "mask={mask:05b}"
        );

        if !input.codex_version_match {
            let mut corrupted = report.clone();
            corrupted
                .probes
                .iter_mut()
                .find(|p| p.name == "Codex CLI")
                .unwrap()
                .status = ComponentStatus::Healthy;
            assert_eq!(
                validate_doctor_report(&corrupted, &corrupted.render_report(), &expected),
                Err("wrong status: Codex CLI".into())
            );
        }
        // Exercise name uniqueness and exact membership, independently of statuses.
        let mut duplicate = report.clone();
        duplicate.probes[1] = duplicate.probes[0].clone();
        assert_eq!(
            validate_doctor_report(&duplicate, &rendered, &expected),
            Err("duplicate probe: Filesystem".into())
        );
        let mut unknown = report.clone();
        unknown.probes[0].name = "Unknown".into();
        assert_eq!(
            validate_doctor_report(&unknown, &unknown.render_report(), &expected),
            Err("unexpected probe: Unknown".into())
        );
        let mut missing = report.clone();
        missing.probes.pop();
        assert_eq!(
            validate_doctor_report(&missing, &missing.render_report(), &expected),
            Err("wrong probe count".into())
        );
        // Another row's OK tag cannot satisfy the missing Filesystem status tag.
        let corrupted_rendering =
            rendered.replacen("[OK]        Filesystem:", "[ACTION]    Filesystem:", 1);
        assert_eq!(
            validate_doctor_report(&report, &corrupted_rendering, &expected),
            Err("wrong rendered line: Filesystem".into())
        );
    }
}
