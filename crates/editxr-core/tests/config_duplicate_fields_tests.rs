//! CLD-01..04: one-layer ambiguity hardening for #253; no protected manifest change.
use editxr_core::config::{AgentNetworkBinding, ConfigError, ConfigLayer, Theme};
use editxr_core::config_file::{
    parse_config_layer, MAX_CONFIG_BYTES, MAX_CONFIG_KEYBINDINGS, MAX_CONFIG_LINES,
};
use editxr_core::{resolve_configuration, ConfigSourceLayer, WorkspaceTrust};
use std::fmt::Write as _;

fn invalid(field: impl Into<String>, details: impl Into<String>) -> ConfigError {
    ConfigError::InvalidField {
        field: field.into(),
        details: details.into(),
    }
}

// traceability: untraced - CLD-01 #253 parser ambiguity hardening without protected catalog edits (EX-r1079-253-cld).
#[test]
fn cld_01_duplicate_recognized_scalars_name_the_later_line() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (key, first, different) in [
        ("theme", "\"Light\"", "\"Dark\""),
        ("tab_width", "2", "8"),
        ("autosave_interval_secs", "30", "60"),
        ("a2a_network_listener", "false", "true"),
        ("allow_insecure_remote_agents", "false", "true"),
        ("agent_binding", "\"local\"", "\"remote:fixture\""),
    ] {
        for second in [first, different] {
            let text = format!("# heading\n{key} = {first}\n\n# gap\n {key} = {second} # later\n");
            actual.push((text.clone(), parse_config_layer(&text)));
            expected.push((
                text,
                Err(invalid(
                    format!("{key} (line 5)"),
                    "duplicate configuration key",
                )),
            ));
        }
    }
    assert_eq!(actual, expected);
}

// traceability: untraced - CLD-02 #253 normalized chord duplicates are rejected even for the same action (EX-r1079-253-cld).
#[test]
fn cld_02_normalized_duplicate_chords_name_the_later_line() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (first, second, normalized) in [
        ("Ctrl+S", "Ctrl+S", "ctrl+s"),
        ("Ctrl+S", " ctrl+s ", "ctrl+s"),
        (" \u{212a} ", "k", "k"),
        ("İ", "i\u{307}", "i\u{307}"),
    ] {
        for action in ["save#buffer", "different.action"] {
            let text = format!("[keybindings]\n\"{first}\" = \"save#buffer\"\n# gap\n\n\"{second}\" = \"{action}\" # later\n");
            actual.push((text.clone(), parse_config_layer(&text)));
            expected.push((
                text,
                Err(invalid(
                    "keybindings (line 5)",
                    format!("duplicate keybinding chord {normalized:?}"),
                )),
            ));
        }
    }
    let mut full = String::from("[keybindings]\n");
    for index in 0..MAX_CONFIG_KEYBINDINGS {
        writeln!(full, "\"ctrl+{index}\" = \"action.{index}\"").unwrap();
    }
    writeln!(full, "\" CTRL+0 \" = \"action.0\"").unwrap();
    actual.push((full.clone(), parse_config_layer(&full)));
    expected.push((
        full,
        Err(invalid(
            format!("keybindings (line {})", MAX_CONFIG_KEYBINDINGS + 2),
            "duplicate keybinding chord \"ctrl+0\"",
        )),
    ));
    assert_eq!(actual, expected);
}

// traceability: untraced - CLD-03 #253 repeated tables refuse before accepting empty or distinct entries (EX-r1079-253-cld).
#[test]
fn cld_03_repeated_keybindings_table_names_the_later_line() {
    let cases = [
        ("[keybindings]\n# gap\n[keybindings]\n", 3),
        ("[keybindings]\n\"ctrl+a\" = \"one\"\n\n[keybindings] # repeated\n\"ctrl+b\" = \"two\"\n", 4),
        ("[keybindings]\n\n[keybindings]\n\"ctrl+a\" = \"one\"\n", 3),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(text, _)| parse_config_layer(text))
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(_, line)| {
            Err(invalid(
                format!("keybindings (line {line})"),
                "duplicate keybindings table",
            ))
        })
        .collect();
    assert_eq!(actual, expected);
}

// traceability: untraced - CLD-04 #253 unique syntax, existing bounds and independent-layer precedence remain valid (EX-r1079-253-cld).
#[test]
fn cld_04_unique_layers_keep_syntax_limits_and_precedence() {
    let text = "# [keybindings]\n# tab_width = bogus\n theme = \"Dark\" # comment\n tab_width=8\n autosave_interval_secs=60\n a2a_network_listener=false\n allow_insecure_remote_agents=false\n agent_binding=\"local\"\n\n [keybindings] # one table\n \" Ctrl+# \"=\"save#buffer\" # retained quoted hash\n \"ctrl+s\"=\"save.other\"\n";
    let layer = parse_config_layer(text).expect("unique settings and distinct chords");
    assert_eq!(layer.theme, Some(Theme::Dark));
    assert_eq!(layer.tab_width, Some(8));
    assert_eq!(layer.autosave_interval_secs, Some(60));
    assert_eq!(layer.a2a_network_listener, Some(false));
    assert_eq!(layer.allow_insecure_remote_agents, Some(false));
    assert_eq!(
        layer.agent_binding,
        Some(AgentNetworkBinding::LocalLoopback)
    );
    assert_eq!(layer.keybindings.len(), 2);
    assert_eq!(layer.keybindings["ctrl+#"], "save#buffer");
    assert_eq!(layer.keybindings["ctrl+s"], "save.other");
    assert_eq!(
        parse_config_layer("\n# comment only\n").unwrap(),
        ConfigLayer::default()
    );

    for n in [MAX_CONFIG_BYTES - 1, MAX_CONFIG_BYTES] {
        assert!(parse_config_layer(&"#".repeat(n)).is_ok());
    }
    assert_eq!(
        parse_config_layer(&"#".repeat(MAX_CONFIG_BYTES + 1)),
        Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_BYTES} byte limit")
        ))
    );

    assert_existing_limits();

    let lower =
        parse_config_layer("tab_width=2\n[keybindings]\n\"Ctrl+S\"=\"save.lower\"\n").unwrap();
    let upper =
        parse_config_layer("tab_width=8\n[keybindings]\n\" ctrl+s \"=\"save.upper\"\n").unwrap();
    let layers = [
        (ConfigSourceLayer::Cli, upper),
        (ConfigSourceLayer::User, lower),
    ];
    let original = layers.clone();
    let (resolved, diagnostics) =
        resolve_configuration(&layers, Some("fixture"), WorkspaceTrust::Restricted).unwrap();
    assert_eq!(resolved.tab_width, 8);
    assert_eq!(resolved.keybindings["ctrl+s"], "save.upper");
    assert!(diagnostics.is_empty());
    assert_eq!(layers, original);
}

fn assert_existing_limits() {
    for n in [MAX_CONFIG_LINES - 1, MAX_CONFIG_LINES] {
        assert!(parse_config_layer(&"\n".repeat(n)).is_ok());
    }
    assert_eq!(
        parse_config_layer(&"\n".repeat(MAX_CONFIG_LINES + 1)),
        Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_LINES} line limit")
        ))
    );
    for n in [MAX_CONFIG_KEYBINDINGS - 1, MAX_CONFIG_KEYBINDINGS] {
        let mut table = String::from("[keybindings]\n");
        for index in 0..n {
            writeln!(table, "\"ctrl+{index}\" = \"action.{index}\"").unwrap();
        }
        assert_eq!(parse_config_layer(&table).unwrap().keybindings.len(), n);
        if n == MAX_CONFIG_KEYBINDINGS {
            writeln!(table, "\"ctrl+new\" = \"new.action\"").unwrap();
            assert_eq!(
                parse_config_layer(&table),
                Err(invalid(
                    "keybindings",
                    format!("more than {MAX_CONFIG_KEYBINDINGS} entries")
                ))
            );
        }
    }
}
