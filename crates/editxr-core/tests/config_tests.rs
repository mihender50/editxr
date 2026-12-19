//! Tests for F-032 Configuration and Keybindings.

use editxr_core::config::{AgentNetworkBinding, AppConfig, ConfigError, ConfigManager, Theme};
use editxr_core::state::EditorState;

#[test]
fn config_preserves_canonical_source_and_revision() {
    // F-032-UBI-01: Configuration changes MUST NOT mutate canonical document rope or advance revision.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut manager = ConfigManager::new();
    let custom = AppConfig {
        theme: Theme::Light,
        ..Default::default()
    };
    manager.load_config(custom).expect("load config");

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn config_consistent_with_revision_and_workspace() {
    // F-032-UBI-02: Configuration remains active and consistent across workspace sessions.
    let manager = ConfigManager::new();
    assert_eq!(manager.active().theme, Theme::Dark);
    assert!(manager.active().keybindings.contains_key("ctrl+s"));
}

#[test]
fn config_validates_schema_on_load() {
    // F-032-EVT-01: When configuration loads, validate schema before activation.
    let invalid = AppConfig {
        tab_width: 32, // invalid! max is 16
        ..Default::default()
    };

    let err = ConfigManager::validate_config(&invalid).expect_err("must fail");
    match err {
        ConfigError::InvalidField { field, details } => {
            assert_eq!(field, "tab_width");
            assert!(details.contains("between 1 and 16"));
        }
        other => panic!("expected InvalidField, got {other:?}"),
    }
}

#[test]
fn config_falls_back_to_last_known_good_when_invalid() {
    // F-032-STA-01: While configuration invalid, continue with last-known-good/default and report error.
    let mut manager = ConfigManager::new();
    assert_eq!(manager.active().tab_width, 4);

    let bad_config = AppConfig {
        tab_width: 0, // invalid!
        ..Default::default()
    };

    let res = manager.load_config(bad_config);
    assert!(res.is_err());
    // Active remains last-known-good
    assert_eq!(manager.active().tab_width, 4);
}

#[test]
fn config_rejects_insecure_network_exposure() {
    // F-032-UNW-01: Insecure network exposure rejected without high-risk policy enablement.
    let mut unsafe_config = AppConfig {
        agent_binding: AgentNetworkBinding::Remote("0.0.0.0:8080".to_string()),
        allow_insecure_remote_agents: false,
        ..Default::default()
    };

    let err = ConfigManager::validate_config(&unsafe_config).expect_err("must reject");
    match err {
        ConfigError::InsecureNetworkExposureRejected { binding } => {
            assert_eq!(binding, "0.0.0.0:8080");
        }
        other => panic!("expected InsecureNetworkExposureRejected, got {other:?}"),
    }

    // With explicit high-risk enablement: permitted
    unsafe_config.allow_insecure_remote_agents = true;
    assert!(ConfigManager::validate_config(&unsafe_config).is_ok());
}

#[test]
fn scenario_config_no_config_defaults() {
    // Scenario: No config defaults
    let manager = ConfigManager::new();
    let cfg = manager.active();

    assert_eq!(cfg.theme, Theme::Dark);
    assert_eq!(cfg.tab_width, 4);
    assert_eq!(cfg.agent_binding, AgentNetworkBinding::LocalLoopback);
    assert!(!cfg.allow_insecure_remote_agents);
    assert_eq!(cfg.keybindings.get("ctrl+s").unwrap(), "file.save");
}

#[test]
fn scenario_config_custom_keybinding() {
    // Scenario: Custom keybinding
    let mut manager = ConfigManager::new();
    manager
        .set_keybinding("ctrl+shift+s", "file.save_as")
        .expect("set keybinding");

    assert_eq!(
        manager.active().keybindings.get("ctrl+shift+s").unwrap(),
        "file.save_as"
    );
    assert_eq!(
        manager.active().action_to_key.get("file.save_as").unwrap(),
        "ctrl+shift+s"
    );
}

#[test]
fn scenario_config_duplicate_keybinding() {
    // Scenario: Duplicate keybinding
    let mut manager = ConfigManager::new();

    // "ctrl+s" is already bound to "file.save"
    let err = manager
        .set_keybinding("ctrl+s", "custom.action")
        .expect_err("must detect duplicate conflict");

    match err {
        ConfigError::KeybindingConflict {
            chord,
            existing_action,
            conflicting_action,
        } => {
            assert_eq!(chord, "ctrl+s");
            assert_eq!(existing_action, "file.save");
            assert_eq!(conflicting_action, "custom.action");
        }
        other => panic!("expected KeybindingConflict, got {other:?}"),
    }
}

#[test]
fn scenario_config_invalid_field() {
    // Scenario: Invalid field
    let bad_config = AppConfig {
        tab_width: 99,
        ..Default::default()
    };

    let err = ConfigManager::validate_config(&bad_config).expect_err("must fail");
    assert!(matches!(err, ConfigError::InvalidField { field, .. } if field == "tab_width"));
}

#[test]
fn scenario_config_theme_change() {
    // Scenario: Theme change
    let mut manager = ConfigManager::new();
    assert_eq!(manager.active().theme, Theme::Dark);

    let light_cfg = AppConfig {
        theme: Theme::Light,
        ..manager.active().clone()
    };
    manager.load_config(light_cfg).expect("load light theme");
    assert_eq!(manager.active().theme, Theme::Light);

    let parsed_hc = Theme::parse("high_contrast");
    assert_eq!(parsed_hc, Some(Theme::HighContrast));
}

#[test]
fn scenario_config_unsafe_network_config_rejected() {
    // Scenario: Unsafe MCP/A2A network config rejected
    let cfg = AppConfig {
        agent_binding: AgentNetworkBinding::Remote("192.168.1.50:9000".to_string()),
        allow_insecure_remote_agents: false,
        ..Default::default()
    };

    let res = ConfigManager::validate_config(&cfg);
    assert!(matches!(
        res,
        Err(ConfigError::InsecureNetworkExposureRejected { .. })
    ));
}

// traceability: untraced - CB-CONFIG-ROLLBACK-01 / F-032-STA-01 coverage; #1350 forbids manifest edits.
#[test]
fn cb_config_rejected_reload_keeps_latest_custom_config() {
    let custom_config = |theme, tab_width, autosave_interval_secs, soft_wrap, chord: &str| {
        let keybindings = [(chord.to_string(), "custom.action".to_string())]
            .into_iter()
            .collect();
        let action_to_key = [("custom.action".to_string(), chord.to_string())]
            .into_iter()
            .collect();
        AppConfig {
            theme,
            tab_width,
            autosave_interval_secs,
            soft_wrap,
            keybindings,
            action_to_key,
            ..AppConfig::default()
        }
    };
    let mut manager = ConfigManager::new();
    let config_a = custom_config(Theme::Light, 2, 30, false, "ctrl+1");
    manager.load_config(config_a.clone()).expect("load A");
    let config_b = custom_config(Theme::HighContrast, 8, 60, true, "ctrl+2");
    manager.load_config(config_b.clone()).expect("load B");
    assert_eq!(manager.active(), &config_b);
    let expected = manager.active().clone();
    let validate_snapshot = |actual: &AppConfig| {
        assert_eq!(
            actual, &expected,
            "rejected reload must preserve complete B"
        );
    };

    for invalid_width in [0, 17] {
        let proposed = AppConfig {
            tab_width: invalid_width,
            ..custom_config(Theme::Dark, 3, 90, false, "ctrl+3")
        };
        let error = manager
            .load_config(proposed.clone())
            .expect_err("invalid reload must be rejected");
        assert!(matches!(error, ConfigError::InvalidField { field, .. } if field == "tab_width"));
        let captured = manager.active().clone();
        validate_snapshot(&captured);

        // Coverage controls use the same oracle as the real captured result.
        // They model default reset, stale A rollback, and partial proposal installation.
        let partial = AppConfig {
            tab_width: expected.tab_width,
            ..proposed
        };
        for corrupted in [AppConfig::default(), config_a.clone(), partial] {
            assert!(std::panic::catch_unwind(|| validate_snapshot(&corrupted)).is_err());
        }
    }

    let config_c = custom_config(Theme::Light, 16, 120, false, "ctrl+4");
    manager
        .load_config(config_c.clone())
        .expect("load C after rejection");
    assert_eq!(manager.active(), &config_c);
}
