//! wrap-default1 (#1320): the `soft_wrap` configuration key, its default and its trust handling.

use editxr_core::config::{
    resolve_configuration, AppConfig, ConfigError, ConfigLayer, ConfigSourceLayer, WorkspaceTrust,
};
use editxr_core::config_file::parse_config_layer;

fn invalid(text: &str) -> (String, String) {
    match parse_config_layer(text) {
        Err(ConfigError::InvalidField { field, details }) => (field, details),
        other => panic!("expected InvalidField for {text:?}, got {other:?}"),
    }
}

// traceability: F-032-UBI-01 - R1: soft wrap is off in the built-in defaults.
#[test]
fn soft_wrap_defaults_to_false() {
    assert!(!AppConfig::default().soft_wrap);
    let (config, diagnostics) = resolve_configuration(&[], None, WorkspaceTrust::Trusted).unwrap();
    assert!(!config.soft_wrap);
    assert!(diagnostics.is_empty());
}

// traceability: F-032-EVT-01 - R2: the key accepts exactly true and false.
#[test]
fn soft_wrap_key_accepts_true_and_false() {
    assert_eq!(
        parse_config_layer("soft_wrap = true\n").unwrap().soft_wrap,
        Some(true)
    );
    assert_eq!(
        parse_config_layer("soft_wrap = false # opt out\n")
            .unwrap()
            .soft_wrap,
        Some(false)
    );
    assert_eq!(
        parse_config_layer("theme = \"dark\"\n").unwrap().soft_wrap,
        None
    );
}

// traceability: F-032-EVT-01 - R2: any other value is refused with the key and its line named.
#[test]
fn soft_wrap_key_rejects_other_values_naming_key_and_line() {
    for text in [
        "soft_wrap = \"yes\"\n",
        "soft_wrap = \"true\"\n",
        "soft_wrap = 1\n",
        "soft_wrap = True\n",
        "soft_wrap =\n",
    ] {
        let (field, _) = invalid(&format!("# first\n{text}"));
        assert!(field.contains("soft_wrap"), "{text:?}: {field}");
        assert!(field.contains("line 2"), "{text:?}: {field}");
    }
}

// traceability: F-032-EVT-01 - R2: a second occurrence of the key is a duplicate.
#[test]
fn soft_wrap_key_twice_is_a_duplicate() {
    let (field, details) = invalid("soft_wrap = true\nsoft_wrap = false\n");
    assert!(
        field.contains("soft_wrap") && field.contains("line 2"),
        "{field}"
    );
    assert!(details.contains("duplicate"), "{details}");
}

fn layer(soft_wrap: bool) -> ConfigLayer {
    ConfigLayer {
        soft_wrap: Some(soft_wrap),
        ..ConfigLayer::default()
    }
}

// traceability: F-032-UBI-02 - R3: a resolved user layer with soft_wrap = true turns it on, and false keeps it off.
#[test]
fn user_layer_can_turn_soft_wrap_on() {
    let layers = [(ConfigSourceLayer::User, layer(true))];
    let (config, _) = resolve_configuration(&layers, Some("ws"), WorkspaceTrust::Trusted).unwrap();
    assert!(config.soft_wrap);
    let layers = [(ConfigSourceLayer::User, layer(false))];
    let (config, _) = resolve_configuration(&layers, Some("ws"), WorkspaceTrust::Trusted).unwrap();
    assert!(!config.soft_wrap);
}

// traceability: F-032-UBI-02 - R5: a Restricted workspace layer cannot change it and says so.
#[test]
fn restricted_workspace_soft_wrap_is_ignored_with_a_diagnostic() {
    let layers = [(ConfigSourceLayer::Workspace, layer(true))];
    let (config, diagnostics) =
        resolve_configuration(&layers, Some("ws"), WorkspaceTrust::Restricted).unwrap();
    assert!(
        !config.soft_wrap,
        "a restricted layer must not turn wrapping on"
    );
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].code,
        "SEC-RESTRICTED-WORKSPACE-SETTING-IGNORED"
    );
    assert_eq!(diagnostics[0].ignored_setting, "soft_wrap");
}

// traceability: F-032-UBI-02 - R5: a Trusted workspace layer is honoured after the user layer.
#[test]
fn trusted_workspace_soft_wrap_wins_over_the_user_layer() {
    let layers = [
        (ConfigSourceLayer::Workspace, layer(true)),
        (ConfigSourceLayer::User, layer(false)),
    ];
    let (config, diagnostics) =
        resolve_configuration(&layers, Some("ws"), WorkspaceTrust::Trusted).unwrap();
    assert!(config.soft_wrap);
    assert!(diagnostics.is_empty());
    let layers = [
        (ConfigSourceLayer::Workspace, layer(false)),
        (ConfigSourceLayer::User, layer(true)),
    ];
    let (config, _) = resolve_configuration(&layers, Some("ws"), WorkspaceTrust::Trusted).unwrap();
    assert!(!config.soft_wrap);
}
