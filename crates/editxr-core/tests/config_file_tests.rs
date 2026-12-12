//! Tests for the F-032 configuration file parser (#422, ADR-390-003).

use editxr_core::config::{AgentNetworkBinding, ConfigError, ConfigLayer, Theme};
use std::fmt::Write as _;

use editxr_core::config_file::{
    parse_config_layer, MAX_CONFIG_BYTES, MAX_CONFIG_KEYBINDINGS, MAX_CONFIG_LINES,
};

fn field_of(error: ConfigError) -> String {
    match error {
        ConfigError::InvalidField { field, .. } => field,
        other => panic!("expected InvalidField, got {other:?}"),
    }
}

// traceability: F-032-EVT-01 - a well-formed file parses into the layer it describes before activation.
#[test]
fn config_file_parses_settings_and_keybindings_into_a_layer() {
    let text = "# user config\ntheme = \"Light\"  # trailing comment\ntab_width = 8\nautosave_interval_secs = 30\nagent_binding = \"local\"\n\n[keybindings]\n\"Ctrl+K\" = \"custom.action\"\n";
    let layer = parse_config_layer(text).expect("parse");
    assert_eq!(layer.theme, Some(Theme::Light));
    assert_eq!(layer.tab_width, Some(8));
    assert_eq!(layer.autosave_interval_secs, Some(30));
    assert_eq!(
        layer.agent_binding,
        Some(AgentNetworkBinding::LocalLoopback)
    );
    assert_eq!(
        layer.keybindings.get("ctrl+k").map(String::as_str),
        Some("custom.action")
    );
}

// traceability: F-032-EVT-01 - an empty file is the no-config case and yields an empty layer.
#[test]
fn config_file_empty_text_is_an_empty_layer() {
    assert_eq!(
        parse_config_layer("\n# nothing\n").expect("parse"),
        ConfigLayer::default()
    );
}

// traceability: F-032-EVT-01 - unknown keys, bad values and unknown tables are rejected naming the field, never ignored.
#[test]
fn config_file_rejects_unknown_keys_bad_values_and_tables() {
    assert!(field_of(parse_config_layer("colour = \"red\"").unwrap_err()).starts_with("colour"));
    assert!(field_of(parse_config_layer("tab_width = -1").unwrap_err()).starts_with("tab_width"));
    assert!(field_of(parse_config_layer("theme = \"neon\"").unwrap_err()).starts_with("theme"));
    assert!(
        field_of(parse_config_layer("a2a_network_listener = yes").unwrap_err())
            .starts_with("a2a_network_listener")
    );
    assert!(
        field_of(parse_config_layer("agent_binding = \"remote:\"").unwrap_err())
            .starts_with("agent_binding")
    );
    assert!(field_of(parse_config_layer("[other]").unwrap_err()).starts_with("table"));
    assert!(field_of(parse_config_layer("just words").unwrap_err()).starts_with("syntax"));
}

// traceability: F-032-EVT-01 - external input is bounded by bytes, lines and keybinding count (INV-011).
#[test]
fn config_file_bounds_size_lines_and_keybindings() {
    let big = "#".repeat(MAX_CONFIG_BYTES + 1);
    assert_eq!(field_of(parse_config_layer(&big).unwrap_err()), "config");
    let many_lines = "\n".repeat(MAX_CONFIG_LINES + 1);
    assert_eq!(
        field_of(parse_config_layer(&many_lines).unwrap_err()),
        "config"
    );
    let mut table = String::from("[keybindings]\n");
    for n in 0..=MAX_CONFIG_KEYBINDINGS {
        let _ = writeln!(table, "\"ctrl+{n}\" = \"a.{n}\"");
    }
    assert_eq!(
        field_of(parse_config_layer(&table).unwrap_err()),
        "keybindings"
    );
}

// traceability: F-032-UNW-01 - a parsed remote binding without the explicit allow flag is still rejected on resolution.
#[test]
fn config_file_remote_binding_without_allow_flag_is_rejected_on_resolve() {
    use editxr_core::{resolve_configuration, ConfigSourceLayer, WorkspaceTrust};
    // E19: a file can no longer carry a remote binding (see the refusal test below); the resolver still guards the API path.
    let layer = ConfigLayer {
        agent_binding: Some(AgentNetworkBinding::Remote("0.0.0.0:9".to_string())),
        ..ConfigLayer::default()
    };
    let err = resolve_configuration(
        &[(ConfigSourceLayer::User, layer)],
        Some("ws"),
        WorkspaceTrust::Restricted,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ConfigError::InsecureNetworkExposureRejected { .. }
    ));
}

// traceability: untraced - E19 (Refs #191) network A2A settings set to true or remote are refused at load; false and local stay accepted.
#[test]
fn e19_network_a2a_settings_are_refused_at_load_but_false_and_local_load() {
    for text in [
        "a2a_network_listener = true",
        "allow_insecure_remote_agents = true",
        "agent_binding = \"remote:0.0.0.0:9\"",
    ] {
        match parse_config_layer(text).unwrap_err() {
            ConfigError::InvalidField { details, .. } => assert_eq!(
                details, "network A2A is not available in this build; A2A runs on the local socket",
                "{text}"
            ),
            other => panic!("{text}: {other:?}"),
        }
    }
    let layer = parse_config_layer(
        "a2a_network_listener = false\nallow_insecure_remote_agents = false\nagent_binding = \"local\"",
    )
    .expect("false and local load");
    assert_eq!(layer.a2a_network_listener, Some(false));
    assert_eq!(layer.allow_insecure_remote_agents, Some(false));
    assert_eq!(
        layer.agent_binding,
        Some(AgentNetworkBinding::LocalLoopback)
    );
}
