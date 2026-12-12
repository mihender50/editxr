//! CRI-01..04: resolved reverse bindings describe the final forward map (#253).

use editxr_core::config::{
    resolve_configuration, AgentNetworkBinding, AppConfig, ConfigError, ConfigLayer, ConfigManager,
    ConfigSourceLayer, SecurityDiagnostic, WorkspaceTrust,
};
use std::collections::HashMap;

fn bindings(entries: &[(&str, &str)]) -> ConfigLayer {
    ConfigLayer {
        keybindings: entries
            .iter()
            .map(|(chord, action)| ((*chord).to_owned(), (*action).to_owned()))
            .collect(),
        ..ConfigLayer::default()
    }
}

fn assert_maps(config: &AppConfig, expected: &AppConfig) {
    assert_eq!(config.keybindings, expected.keybindings, "full forward map");
    assert_eq!(
        config.action_to_key, expected.action_to_key,
        "full reverse map"
    );
    for (action, chord) in &config.action_to_key {
        assert_eq!(
            config.keybindings.get(chord),
            Some(action),
            "{action}/{chord}"
        );
    }
}

// traceability: untraced - CRI-01/02: a displaced default action has no surviving chord. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_reassigned_default_omits_the_displaced_action() {
    let (config, diagnostics) = resolve_configuration(
        &[(
            ConfigSourceLayer::User,
            bindings(&[("ctrl+s", "custom.action")]),
        )],
        None,
        WorkspaceTrust::Restricted,
    )
    .unwrap();
    let mut expected = AppConfig::default();
    expected
        .keybindings
        .insert("ctrl+s".into(), "custom.action".into());
    expected.action_to_key.remove("file.save");
    expected
        .action_to_key
        .insert("custom.action".into(), "ctrl+s".into());
    assert_maps(&config, &expected);
    assert!(diagnostics.is_empty());
}

// traceability: untraced - CRI-01/02: displacement preserves a different surviving alias. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_displaced_representative_uses_the_surviving_alias() {
    // Environment explicitly selects ctrl+s before CLI displaces it. Input is not precedence order.
    let layers = [
        (
            ConfigSourceLayer::Cli,
            bindings(&[("ctrl+s", "custom.action")]),
        ),
        (ConfigSourceLayer::User, bindings(&[("alt+s", "file.save")])),
        (
            ConfigSourceLayer::Environment,
            bindings(&[("ctrl+s", "file.save")]),
        ),
    ];
    let (config, diagnostics) =
        resolve_configuration(&layers, None, WorkspaceTrust::Trusted).unwrap();
    let mut expected = AppConfig::default();
    expected
        .keybindings
        .insert("alt+s".into(), "file.save".into());
    expected
        .keybindings
        .insert("ctrl+s".into(), "custom.action".into());
    expected
        .action_to_key
        .insert("file.save".into(), "alt+s".into());
    expected
        .action_to_key
        .insert("custom.action".into(), "ctrl+s".into());
    assert_maps(&config, &expected);
    assert!(diagnostics.is_empty());
}

// traceability: untraced - CRI-03: Rust String minimum wins across aliases and insertion orders. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_alias_representative_is_the_lexicographically_first_in_both_insertion_orders() {
    // Raw ConfigLayer strings are the public resolver input; no parser normalization is implied.
    let aliases = ["alt+z", "alt+é", "alt+Ω", "alt+a"];
    let mut observed = Vec::new();
    for reverse in [false, true] {
        let order: Vec<_> = if reverse {
            aliases.iter().rev().copied().collect()
        } else {
            aliases.to_vec()
        };
        let mut user = ConfigLayer::default();
        for chord in order {
            user.keybindings.insert(chord.into(), "custom.alias".into());
        }
        // The smallest string is deliberately in an earlier layer; old last-write logic
        // deterministically selects alt+zz, regardless of random HashMap iteration.
        let layers = [
            (
                ConfigSourceLayer::Cli,
                bindings(&[("alt+zz", "custom.alias")]),
            ),
            (
                ConfigSourceLayer::System,
                bindings(&[("Alt+a", "custom.alias")]),
            ),
            (ConfigSourceLayer::User, user),
        ];
        let (config, diagnostics) =
            resolve_configuration(&layers, None, WorkspaceTrust::Trusted).unwrap();
        let mut expected = AppConfig::default();
        for chord in aliases.into_iter().chain(["Alt+a", "alt+zz"]) {
            expected
                .keybindings
                .insert(chord.into(), "custom.alias".into());
        }
        expected
            .action_to_key
            .insert("custom.alias".into(), "Alt+a".into());
        assert_maps(&config, &expected);
        assert!(diagnostics.is_empty());
        observed.push(config.action_to_key);
    }
    assert_eq!(observed[0], observed[1]);
}

// traceability: untraced - CRI-04: ordinary defaults retain both complete maps and scalar settings. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_empty_layers_preserve_the_complete_default_configuration() {
    let (config, diagnostics) =
        resolve_configuration(&[], None, WorkspaceTrust::Restricted).unwrap();
    assert_maps(&config, &AppConfig::default());
    assert_eq!(config, AppConfig::default());
    assert!(diagnostics.is_empty());
}

// traceability: untraced - CRI-04: precedence and restricted workspace exclusion remain intact. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_precedence_and_restricted_workspace_keep_the_expected_complete_maps() {
    let mut system = bindings(&[("alt+s", "file.save")]);
    system.tab_width = Some(2);
    let mut workspace = bindings(&[
        ("ctrl+s", "workspace.action"),
        ("alt+w", "workspace.action"),
    ]);
    workspace.agent_binding = Some(AgentNetworkBinding::Remote("0.0.0.0:9".into()));
    let layers = [
        (
            ConfigSourceLayer::Cli,
            ConfigLayer {
                tab_width: Some(16),
                ..ConfigLayer::default()
            },
        ),
        (ConfigSourceLayer::Workspace, workspace),
        (
            ConfigSourceLayer::Environment,
            ConfigLayer {
                tab_width: Some(12),
                ..ConfigLayer::default()
            },
        ),
        (
            ConfigSourceLayer::User,
            ConfigLayer {
                tab_width: Some(8),
                ..ConfigLayer::default()
            },
        ),
        (ConfigSourceLayer::System, system),
    ];
    let (config, diagnostics) =
        resolve_configuration(&layers, Some("ws-cri"), WorkspaceTrust::Restricted).unwrap();
    let mut expected = AppConfig {
        tab_width: 16,
        ..AppConfig::default()
    };
    expected
        .keybindings
        .insert("alt+s".into(), "file.save".into());
    expected
        .action_to_key
        .insert("file.save".into(), "alt+s".into());
    assert_maps(&config, &expected);
    assert_eq!(config, expected);
    assert_eq!(diagnostics, vec![
        SecurityDiagnostic {
            code: "SEC-RESTRICTED-WORKSPACE-SETTING-IGNORED".into(),
            workspace_id: "ws-cri".into(), ignored_setting: "keybindings".into(),
            message: "Restricted workspace 'ws-cri' setting 'keybindings' was ignored".into(),
        },
        SecurityDiagnostic {
            code: "SEC-UNTRUSTED-REMOTE-BINDING-IGNORED".into(),
            workspace_id: "ws-cri".into(), ignored_setting: "agent_binding".into(),
            message: "Restricted workspace 'ws-cri' attempted to bind agent to remote socket '0.0.0.0:9'; setting was ignored".into(),
        },
    ]);
}

// traceability: untraced - CRI-04: rejected layers preserve active configuration and diagnostics atomically. Local hardening mapping; this slice explicitly forbids manifest edits (r1079-253).
#[test]
fn cri_failed_resolution_preserves_active_maps_and_prior_diagnostics() {
    let mut manager = ConfigManager::new();
    manager
        .resolve_and_apply(
            &[
                (
                    ConfigSourceLayer::User,
                    ConfigLayer {
                        tab_width: Some(8),
                        ..ConfigLayer::default()
                    },
                ),
                (
                    ConfigSourceLayer::Workspace,
                    bindings(&[("alt+w", "workspace.action")]),
                ),
            ],
            Some("ws-before"),
            WorkspaceTrust::Restricted,
        )
        .unwrap();
    let before = manager.active().clone();
    assert_eq!(
        before,
        AppConfig {
            tab_width: 8,
            ..AppConfig::default()
        }
    );
    let diagnostics = manager.security_diagnostics().to_vec();
    assert_eq!(diagnostics.len(), 1);
    let cases = [
        (
            ConfigLayer {
                tab_width: Some(0),
                ..ConfigLayer::default()
            },
            ConfigError::InvalidField {
                field: "tab_width".into(),
                details: "tab_width must be between 1 and 16".into(),
            },
        ),
        (
            ConfigLayer {
                agent_binding: Some(AgentNetworkBinding::Remote("0.0.0.0:9".into())),
                ..ConfigLayer::default()
            },
            ConfigError::InsecureNetworkExposureRejected {
                binding: "0.0.0.0:9".into(),
            },
        ),
    ];
    for (mut bad, error) in cases {
        bad.keybindings = HashMap::from([("ctrl+s".into(), "partial.action".into())]);
        let result = manager.resolve_and_apply(
            &[(ConfigSourceLayer::User, bad)],
            Some("ws-rejected"),
            WorkspaceTrust::Trusted,
        );
        assert_eq!(result, Err(error));
        assert_maps(manager.active(), &before);
        assert_eq!(manager.active(), &before);
        assert_eq!(manager.security_diagnostics(), diagnostics);
    }
}
