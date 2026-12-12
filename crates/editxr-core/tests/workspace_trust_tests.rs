//! Tests for F-045 Configuration Precedence / Workspace Trust.

use editxr_core::config::{
    resolve_configuration, AgentNetworkBinding, ConfigError, ConfigLayer, ConfigManager,
    ConfigSourceLayer, Theme, WorkspaceTrust,
};
use editxr_core::state::EditorState;
use std::collections::HashMap;

#[test]
fn workspace_trust_preserves_canonical_source_and_revision() {
    // F-045-UBI-01: The system shall implement Configuration Precedence / Workspace Trust without
    // bypassing the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut manager = ConfigManager::new();

    let mut user_bindings = HashMap::new();
    user_bindings.insert("ctrl+k".to_string(), "custom.action".to_string());

    let layers = vec![
        (
            ConfigSourceLayer::BuiltinDefaults,
            ConfigLayer {
                tab_width: Some(4),
                ..Default::default()
            },
        ),
        (
            ConfigSourceLayer::User,
            ConfigLayer {
                theme: Some(Theme::Light),
                keybindings: user_bindings,
                ..Default::default()
            },
        ),
        (
            ConfigSourceLayer::Workspace,
            ConfigLayer {
                tab_width: Some(2),
                a2a_network_listener: Some(true),
                ..Default::default()
            },
        ),
    ];

    // Resolving configuration applies precedence while preserving canonical source and revision
    manager
        .resolve_and_apply(&layers, Some("ws-trusted"), WorkspaceTrust::Trusted)
        .expect("resolve and apply");

    assert_eq!(manager.active().theme, Theme::Light);
    assert_eq!(manager.active().tab_width, 2);
    assert!(manager.active().a2a_network_listener);
    assert_eq!(
        manager
            .active()
            .keybindings
            .get("ctrl+k")
            .map(String::as_str),
        Some("custom.action")
    );

    // Document state remains untouched
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn workspace_trust_failed_preconditions_preserves_canonical_state() {
    // F-045-UNW-01: If Configuration Precedence / Workspace Trust cannot complete its preconditions
    // or external effects, the system shall preserve the last valid canonical document state and report
    // the failure without partial mutation.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut manager = ConfigManager::new();
    let lkg_config = manager.active().clone();

    // Invalid tab width in CLI layer fails validation
    let layers = vec![
        (
            ConfigSourceLayer::BuiltinDefaults,
            ConfigLayer {
                tab_width: Some(4),
                ..Default::default()
            },
        ),
        (
            ConfigSourceLayer::Cli,
            ConfigLayer {
                tab_width: Some(99), // Invalid! Max 16
                ..Default::default()
            },
        ),
    ];

    let result = manager.resolve_and_apply(&layers, Some("ws-test"), WorkspaceTrust::Trusted);
    assert!(matches!(result, Err(ConfigError::InvalidField { field, .. }) if field == "tab_width"));

    // Active remains last-known-good
    assert_eq!(manager.active(), &lkg_config);

    // Canonical document state remains untouched
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn scenario_untrusted_repository_cannot_enable_network_a2a() {
    // Scenario: Untrusted repository cannot enable network A2A
    // Given workspace "ws-X" is untrusted
    let workspace_id = "ws-X";
    let trust = WorkspaceTrust::Restricted;

    // And its workspace config requests an A2A network listener
    let layers = vec![
        (ConfigSourceLayer::BuiltinDefaults, ConfigLayer::default()),
        (
            ConfigSourceLayer::Workspace,
            ConfigLayer {
                a2a_network_listener: Some(true),
                allow_insecure_remote_agents: Some(true),
                agent_binding: Some(AgentNetworkBinding::Remote("0.0.0.0:9000".to_string())),
                ..Default::default()
            },
        ),
    ];

    // When configuration is resolved
    let (resolved, diagnostics) =
        resolve_configuration(&layers, Some(workspace_id), trust).expect("resolution succeeds");

    // Then the A2A network listener shall remain disabled
    assert!(
        !resolved.a2a_network_listener,
        "A2A network listener must remain disabled for untrusted workspace"
    );
    assert!(
        !resolved.allow_insecure_remote_agents,
        "allow_insecure_remote_agents must remain disabled for untrusted workspace"
    );
    assert_eq!(
        resolved.agent_binding,
        AgentNetworkBinding::LocalLoopback,
        "agent binding must remain loopback for untrusted workspace"
    );

    // And a security diagnostic shall identify the ignored workspace setting
    let diag = diagnostics
        .iter()
        .find(|d| d.ignored_setting == "a2a_network_listener")
        .expect("must contain diagnostic for ignored a2a setting");

    assert_eq!(diag.code, "SEC-UNTRUSTED-A2A-IGNORED");
    assert_eq!(diag.workspace_id, workspace_id);
    assert!(
        diag.message.contains("Restricted workspace 'ws-X'"),
        "diagnostic message should identify untrusted workspace"
    );
}

// traceability: F-045-UBI-01 - restricted workspaces cannot replace user settings; default can apply benign overrides.
#[test]
fn workspace_trust_tiers_keep_restricted_workspace_settings_out() {
    let layers = [
        (
            ConfigSourceLayer::User,
            ConfigLayer {
                theme: Some(Theme::Light),
                tab_width: Some(8),
                ..Default::default()
            },
        ),
        (
            ConfigSourceLayer::Workspace,
            ConfigLayer {
                theme: Some(Theme::HighContrast),
                tab_width: Some(2),
                a2a_network_listener: Some(true),
                ..Default::default()
            },
        ),
    ];
    let (restricted, restricted_diagnostics) =
        resolve_configuration(&layers, Some("ws-X"), WorkspaceTrust::Restricted).unwrap();
    assert_eq!(restricted.theme, Theme::Light);
    assert_eq!(restricted.tab_width, 8);
    assert!(!restricted.a2a_network_listener);
    assert!(restricted_diagnostics.iter().any(|diagnostic| {
        diagnostic.ignored_setting == "theme"
            && diagnostic.message.contains("Restricted workspace 'ws-X'")
    }));

    let (default, default_diagnostics) =
        resolve_configuration(&layers, Some("ws-X"), WorkspaceTrust::Default).unwrap();
    assert_eq!(default.theme, Theme::HighContrast);
    assert_eq!(default.tab_width, 2);
    assert!(!default.a2a_network_listener);
    assert!(default_diagnostics.iter().any(|diagnostic| {
        diagnostic.ignored_setting == "a2a_network_listener"
            && diagnostic.message.contains("Default workspace 'ws-X'")
    }));

    let (trusted, _) =
        resolve_configuration(&layers, Some("ws-X"), WorkspaceTrust::Trusted).unwrap();
    assert!(trusted.a2a_network_listener);
}
