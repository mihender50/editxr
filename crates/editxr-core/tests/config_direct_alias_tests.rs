//! DKR-01..03: direct `ConfigManager::set_keybinding` reverse-alias determinism and idempotency (#422).

use editxr_core::config::{
    AppConfig, ConfigError, ConfigLayer, ConfigManager, ConfigSourceLayer, WorkspaceTrust,
};

fn assert_complete_maps(actual: &AppConfig, expected: &AppConfig) {
    assert_eq!(actual.keybindings, expected.keybindings, "full forward map");
    assert_eq!(
        actual.action_to_key, expected.action_to_key,
        "full reverse map"
    );
    for (action, chord) in &actual.action_to_key {
        assert_eq!(
            actual.keybindings.get(chord),
            Some(action),
            "reverse entry {action} -> {chord} must exist in forward map"
        );
    }
    for (chord, action) in &actual.keybindings {
        let rep = actual
            .action_to_key
            .get(action)
            .expect("every forward action must have a reverse representative");
        assert!(
            rep.as_str() <= chord.as_str(),
            "representative {rep:?} must be <= alias {chord:?} for {action}"
        );
    }
}

// traceability: untraced - DKR-01/DKR-03: direct set_keybinding chooses the lexicographically smallest Rust String chord in action_to_key across both insertion orders while preserving all forward aliases and defaults; slice forbids manifest edits (r1094-422).
#[test]
fn dkr_01_direct_aliases_choose_minimum_in_both_orders() {
    let aliases = ["alt+z", "alt+é", "alt+a"];
    let mut results = Vec::new();

    for reverse in [false, true] {
        let order: Vec<&str> = if reverse {
            aliases.iter().rev().copied().collect()
        } else {
            aliases.to_vec()
        };
        let mut manager = ConfigManager::new();
        for chord in &order {
            manager
                .set_keybinding(chord, "custom.action")
                .expect("set non-conflicting alias");
        }

        let mut expected = AppConfig::default();
        for chord in aliases {
            expected
                .keybindings
                .insert(chord.to_string(), "custom.action".to_string());
        }
        expected
            .action_to_key
            .insert("custom.action".to_string(), "alt+a".to_string());

        assert_complete_maps(manager.active(), &expected);
        assert_eq!(manager.active(), &expected);
        results.push(manager.active().clone());
    }

    assert_eq!(results[0], results[1], "both insertion orders must match");

    // Also verify aliasing an existing default action ("file.save" starts at "ctrl+s")
    // in both orders: "alt+s" < "ctrl+s" < "meta+s".
    let default_aliases = ["meta+s", "alt+s"];
    let mut default_results = Vec::new();
    for reverse in [false, true] {
        let order: Vec<&str> = if reverse {
            default_aliases.iter().rev().copied().collect()
        } else {
            default_aliases.to_vec()
        };
        let mut manager = ConfigManager::new();
        for chord in &order {
            manager
                .set_keybinding(chord, "file.save")
                .expect("add alias for default action");
        }
        let mut expected = AppConfig::default();
        expected
            .keybindings
            .insert("meta+s".to_string(), "file.save".to_string());
        expected
            .keybindings
            .insert("alt+s".to_string(), "file.save".to_string());
        expected
            .action_to_key
            .insert("file.save".to_string(), "alt+s".to_string());

        assert_complete_maps(manager.active(), &expected);
        assert_eq!(manager.active(), &expected);
        default_results.push(manager.active().clone());
    }
    assert_eq!(default_results[0], default_results[1]);
}

// traceability: untraced - DKR-02: re-adding an identical normalized chord/action leaves both complete maps and full AppConfig unchanged; slice forbids manifest edits (r1094-422).
#[test]
fn dkr_02_identical_reinsert_is_map_idempotent() {
    // Seed non-minimum then minimum so the initial map already has representative "alt+a"
    // even on unchanged source; re-adding the non-minimum chord directly isolates DKR-02.
    let mut manager = ConfigManager::new();
    manager
        .set_keybinding("alt+z", "custom.action")
        .expect("seed non-minimum alias");
    manager
        .set_keybinding("alt+a", "custom.action")
        .expect("seed minimum alias");

    let mut expected = AppConfig::default();
    expected
        .keybindings
        .insert("alt+a".to_string(), "custom.action".to_string());
    expected
        .keybindings
        .insert("alt+z".to_string(), "custom.action".to_string());
    expected
        .action_to_key
        .insert("custom.action".to_string(), "alt+a".to_string());

    assert_complete_maps(manager.active(), &expected);
    let before = manager.active().clone();
    let diagnostics_before = manager.security_diagnostics().to_vec();

    // Re-adding the non-minimum alias (exact and mixed-case padded) must be map-idempotent.
    manager
        .set_keybinding("alt+z", "custom.action")
        .expect("identical re-add of non-minimum alias");
    assert_complete_maps(manager.active(), &before);
    assert_eq!(manager.active(), &before);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);

    manager
        .set_keybinding("  ALT+Z  ", "custom.action")
        .expect("normalized identical re-add of non-minimum alias");
    assert_complete_maps(manager.active(), &before);
    assert_eq!(manager.active(), &before);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);

    // Re-adding the minimum alias is also idempotent.
    manager
        .set_keybinding("  Alt+A ", "custom.action")
        .expect("normalized identical re-add of minimum alias");
    assert_complete_maps(manager.active(), &before);
    assert_eq!(manager.active(), &before);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);
}

// traceability: untraced - DKR-02/DKR-03: mixed-case/space chord normalization, KeybindingConflict refusal, and unrelated active config/diagnostics remain unchanged; slice forbids manifest edits (r1094-422).
#[test]
fn dkr_02_03_normalization_conflict_and_unrelated_state_preserved() {
    let mut manager = ConfigManager::new();
    let mut ws = ConfigLayer::default();
    ws.keybindings
        .insert("alt+w".to_string(), "workspace.only".to_string());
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
                (ConfigSourceLayer::Workspace, ws),
            ],
            Some("ws-dkr"),
            WorkspaceTrust::Restricted,
        )
        .expect("seed non-default config and diagnostic");
    let diagnostics_before = manager.security_diagnostics().to_vec();
    assert_eq!(diagnostics_before.len(), 1);

    // Normalization preserves lowercase trimmed chords while choosing minimum representative.
    manager
        .set_keybinding("  Alt+Z  ", "custom.norm")
        .expect("add normalized upper/padded alias 1");
    manager
        .set_keybinding("  ALT+A ", "custom.norm")
        .expect("add normalized upper/padded alias 2");

    let mut expected = AppConfig {
        tab_width: 8,
        ..AppConfig::default()
    };
    expected
        .keybindings
        .insert("alt+z".to_string(), "custom.norm".to_string());
    expected
        .keybindings
        .insert("alt+a".to_string(), "custom.norm".to_string());
    expected
        .action_to_key
        .insert("custom.norm".to_string(), "alt+a".to_string());
    assert_complete_maps(manager.active(), &expected);
    assert_eq!(manager.active(), &expected);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);

    // Conflict against both a newly added normalized alias and an ordinary default preserves state.
    let before = manager.active().clone();
    let err_custom = manager
        .set_keybinding("  alt+a ", "other.action")
        .expect_err("conflict on existing custom alias");
    assert_eq!(
        err_custom,
        ConfigError::KeybindingConflict {
            chord: "alt+a".to_string(),
            existing_action: "custom.norm".to_string(),
            conflicting_action: "other.action".to_string(),
        }
    );
    assert_complete_maps(manager.active(), &before);
    assert_eq!(manager.active(), &before);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);

    let err_default = manager
        .set_keybinding("  CTRL+S ", "other.action")
        .expect_err("conflict on default chord");
    assert_eq!(
        err_default,
        ConfigError::KeybindingConflict {
            chord: "ctrl+s".to_string(),
            existing_action: "file.save".to_string(),
            conflicting_action: "other.action".to_string(),
        }
    );
    assert_complete_maps(manager.active(), &before);
    assert_eq!(manager.active(), &before);
    assert_eq!(manager.security_diagnostics(), diagnostics_before);
}
