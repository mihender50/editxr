//! #422 QEC: quote-aware assignment separator selection in `parse_config_layer` so escape-free
//! quoted chords containing `=` parse cleanly while preserving quoted `=`/`#` action data,
//! comments, duplicate normalized chord refusal, raw-control refusal, and config bounds.

use editxr_core::config::{AgentNetworkBinding, ConfigError, ConfigLayer, Theme};
use editxr_core::config_file::{
    parse_config_layer, MAX_CONFIG_BYTES, MAX_CONFIG_KEYBINDINGS, MAX_CONFIG_LINES,
};
use editxr_core::{resolve_configuration, ConfigSourceLayer, WorkspaceTrust};
use std::collections::HashMap;
use std::fmt::Write as _;

fn invalid(field: impl Into<String>, details: impl Into<String>) -> ConfigError {
    ConfigError::InvalidField {
        field: field.into(),
        details: details.into(),
    }
}

fn layer_with_keybindings(pairs: &[(&str, &str)]) -> ConfigLayer {
    let mut keybindings = HashMap::new();
    for (chord, action) in pairs {
        keybindings.insert((*chord).to_string(), (*action).to_string());
    }
    ConfigLayer {
        keybindings,
        ..ConfigLayer::default()
    }
}

// traceability: untraced - #422 QEC-01 quoted chords containing '=' select the first '=' outside quotes and preserve exact normalized forward maps (EX-422).
#[test]
fn qec_01_equals_chords_reach_the_forward_layer() {
    // Normal chord control (already valid on unchanged source).
    let control = "[keybindings]\n\"Ctrl+K\" = \"custom.action\"\n";
    assert_eq!(
        parse_config_layer(control).expect("normal chord control must parse"),
        layer_with_keybindings(&[("ctrl+k", "custom.action")])
    );

    // Separate fixtures for "=", "ctrl+=", and "shift+=" plus multi-equals and normalization.
    let single_cases = [
        (
            "bare equals",
            "[keybindings]\n\"=\" = \"zoom.reset\"\n",
            vec![("=", "zoom.reset")],
        ),
        (
            "ctrl+=",
            "[keybindings]\n\"ctrl+=\" = \"zoom.in\"\n",
            vec![("ctrl+=", "zoom.in")],
        ),
        (
            "shift+=",
            "[keybindings]\n\"Shift+=\" = \"zoom.plus\"\n",
            vec![("shift+=", "zoom.plus")],
        ),
        (
            "trimmed and double equals",
            "[keybindings]\n\" Ctrl+= \"=\"zoom.in\"\n\"==\" = \"align.eq\"\n",
            vec![("==", "align.eq"), ("ctrl+=", "zoom.in")],
        ),
        (
            "all three together with normal chord",
            "[keybindings]\n\"=\" = \"zoom.reset\"\n\"ctrl+=\" = \"zoom.in\"\n\"shift+=\" = \"zoom.plus\"\n\"ctrl+k\" = \"custom.action\"\n",
            vec![
                ("=", "zoom.reset"),
                ("ctrl+=", "zoom.in"),
                ("ctrl+k", "custom.action"),
                ("shift+=", "zoom.plus"),
            ],
        ),
    ];

    for (label, text, expected_pairs) in single_cases {
        let layer = parse_config_layer(text)
            .unwrap_or_else(|err| panic!("QEC-01 case '{label}' must parse cleanly: {err:?}"));
        let expected = layer_with_keybindings(&expected_pairs);
        assert_eq!(
            layer, expected,
            "QEC-01 case '{label}' must produce the complete exact forward layer"
        );
    }

    // Verify resolved configuration retains the equals-chord bindings unchanged.
    let eq_layer = parse_config_layer(
        "[keybindings]\n\"=\" = \"zoom.reset\"\n\"ctrl+=\" = \"zoom.in\"\n\"shift+=\" = \"zoom.plus\"\n",
    )
    .expect("equals chords must parse for resolution");
    let (resolved, diagnostics) = resolve_configuration(
        &[(ConfigSourceLayer::User, eq_layer)],
        Some("fixture"),
        WorkspaceTrust::Restricted,
    )
    .expect("resolution must succeed");
    assert!(diagnostics.is_empty());
    assert_eq!(
        resolved.keybindings.get("=").map(String::as_str),
        Some("zoom.reset")
    );
    assert_eq!(
        resolved.keybindings.get("ctrl+=").map(String::as_str),
        Some("zoom.in")
    );
    assert_eq!(
        resolved.keybindings.get("shift+=").map(String::as_str),
        Some("zoom.plus")
    );
}

fn assert_qec_refusals() {
    let refusal_cases = [
        (
            "duplicate normalized ctrl+=",
            "[keybindings]\n\"Ctrl+=\" = \"zoom.in\"\n# comment\n\" ctrl+= \" = \"zoom.other\"\n",
            invalid(
                "keybindings (line 4)",
                "duplicate keybinding chord \"ctrl+=\"",
            ),
        ),
        (
            "duplicate normalized bare =",
            "[keybindings]\n\"=\" = \"zoom.reset\"\n\" = \" = \"zoom.reset\"\n",
            invalid("keybindings (line 3)", "duplicate keybinding chord \"=\""),
        ),
        (
            "unclosed chord quote before =",
            "[keybindings]\n\"ctrl+= = \"zoom.in\"\n",
            invalid("syntax (line 2)", "unclosed double quote '\"' at column 19"),
        ),
        (
            "unclosed action quote after =",
            "[keybindings]\n\"ctrl+=\" = \"unclosed\n",
            invalid(
                "keybindings (line 2)",
                "expected a double-quoted string without escapes",
            ),
        ),
        (
            "unclosed chord with no separator",
            "[keybindings]\n\"ctrl+=\n",
            invalid("syntax (line 2)", "unclosed double quote '\"' at column 1"),
        ),
        (
            "backslash escape in equals chord refused",
            "[keybindings]\n\"ctrl+\\=\" = \"zoom.in\"\n",
            invalid(
                "keybindings (line 2)",
                "expected a double-quoted string without escapes",
            ),
        ),
        (
            "raw control byte in equals chord refused",
            "[keybindings]\n\"ctrl+\x07=\" = \"zoom.in\"\n",
            invalid(
                "keybindings (line 2)",
                "string contains a forbidden raw control byte",
            ),
        ),
        (
            "double-quoted split key refused",
            "[keybindings]\n\"a\" \"b\" = \"act\"\n",
            invalid(
                "keybindings (line 2)",
                "expected a double-quoted string without escapes",
            ),
        ),
        (
            "quoted setting key with equals refused",
            "\"tab=width\" = 4\n",
            invalid("\"tab=width\" (line 1)", "unknown configuration key"),
        ),
    ];

    for (label, text, expected) in refusal_cases {
        assert_eq!(
            parse_config_layer(text),
            Err(expected),
            "QEC-02/03 refusal case '{label}'"
        );
    }
}

fn assert_qec_bounds() {
    let mut table = String::from("[keybindings]\n");
    for idx in 0..MAX_CONFIG_KEYBINDINGS {
        writeln!(table, "\"ctrl+={idx}\" = \"act={idx}#tag\"").unwrap();
    }
    let at_limit = parse_config_layer(&table).expect("exact MAX_CONFIG_KEYBINDINGS must parse");
    assert_eq!(at_limit.keybindings.len(), MAX_CONFIG_KEYBINDINGS);
    assert_eq!(at_limit.keybindings["ctrl+=0"], "act=0#tag");

    writeln!(table, "\"ctrl+=overflow\" = \"act=over\"").unwrap();
    assert_eq!(
        parse_config_layer(&table),
        Err(invalid(
            "keybindings",
            format!("more than {MAX_CONFIG_KEYBINDINGS} entries")
        ))
    );
    assert_eq!(
        parse_config_layer(&"#".repeat(MAX_CONFIG_BYTES + 1)),
        Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_BYTES} byte limit")
        ))
    );
    assert_eq!(
        parse_config_layer(&"\n".repeat(MAX_CONFIG_LINES + 1)),
        Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_LINES} line limit")
        ))
    );
}

// traceability: untraced - #422 QEC-02/03 quoted '=' and '#' action values, comments, settings, duplicate normalized chords, unclosed quotes, and bounds stay exact (EX-422).
#[test]
fn qec_02_quote_comment_and_refusal_controls() {
    let text = concat!(
        "# header comment\n",
        "theme = \"Light\" # trailing theme comment\n",
        "tab_width = 4 # trailing width comment\n",
        "autosave_interval_secs = 45\n",
        "a2a_network_listener = false\n",
        "allow_insecure_remote_agents = false\n",
        "agent_binding = \"local\" # trailing binding comment\n",
        "\n",
        "[keybindings] # table comment\n",
        "\"=\" = \"a=b#c\" # trailing after quoted value\n",
        "\"ctrl+=\" = \"x==y#z\"\n",
        "\"ctrl+k\" = \"a=b#c\" # normal chord with = and #\n",
        "\"ctrl+=#h\" = \"val=1#2\" # hash in both chord and action\n",
    );
    let layer = parse_config_layer(text).expect("valid quoted =/# actions and comments must parse");
    let expected = ConfigLayer {
        theme: Some(Theme::Light),
        tab_width: Some(4),
        soft_wrap: None,
        autosave_interval_secs: Some(45),
        a2a_network_listener: Some(false),
        allow_insecure_remote_agents: Some(false),
        agent_binding: Some(AgentNetworkBinding::LocalLoopback),
        keybindings: HashMap::from([
            ("=".to_string(), "a=b#c".to_string()),
            ("ctrl+=".to_string(), "x==y#z".to_string()),
            ("ctrl+=#h".to_string(), "val=1#2".to_string()),
            ("ctrl+k".to_string(), "a=b#c".to_string()),
        ]),
    };
    assert_eq!(
        layer, expected,
        "quoted = and # inside actions and trailing comments must match exact ConfigLayer"
    );

    // Partial error layer never mutates or replaces an already-known good layer.
    let bad = "tab_width = 8\n[keybindings]\n\"ctrl+=\" = \"good\"\n\" ctrl+= \" = \"dup\"\n";
    let err = parse_config_layer(bad).expect_err("duplicate equals chord must error cleanly");
    assert_eq!(
        err,
        invalid(
            "keybindings (line 4)",
            "duplicate keybinding chord \"ctrl+=\""
        )
    );
    assert_eq!(layer.tab_width, Some(4));

    assert_qec_refusals();
    assert_qec_bounds();
}

// traceability: untraced - #422 R1098B-01 an unclosed double quote before '=' fails naming the unclosed quote and its 1-based character column while preserving closed-quote MissingEquals cases (EX-422).
#[test]
fn qec_03_unclosed_quote_before_equals_names_quote_and_column() {
    // Gherkin scenario: `key "a = b` and leading-whitespace `  key "a = b`.
    assert_eq!(
        parse_config_layer("key \"a = b"),
        Err(invalid(
            "syntax (line 1)",
            "unclosed double quote '\"' at column 5"
        ))
    );
    assert_eq!(
        parse_config_layer("  key \"a = b"),
        Err(invalid(
            "syntax (line 1)",
            "unclosed double quote '\"' at column 7"
        ))
    );

    let unclosed_cases = [
        ("bare quote equals", "\"=", 1, 1),
        ("utf8 prefix before quote", "é \"a = b", 1, 3),
        (
            "comment line then unclosed keybinding",
            "# comment\n[keybindings]\n\"Ctrl+K = \"run\"\n",
            3,
            15,
        ),
        (
            "closed pair then unclosed quote before =",
            "\"ok\" \"unclosed = 1",
            1,
            6,
        ),
        (
            "hash inside unclosed quote is not stripped",
            "theme \"Dark # = still unclosed",
            1,
            7,
        ),
    ];
    for (label, text, line_no, col) in unclosed_cases {
        assert_eq!(
            parse_config_layer(text),
            Err(invalid(
                format!("syntax (line {line_no})"),
                format!("unclosed double quote '\"' at column {col}")
            )),
            "R1098B-01 unclosed quote case '{label}'"
        );
    }

    // Closed quotes with no outside '=' still report missing key = value, and comments with quotes are stripped first.
    for (label, text) in [
        ("bare words", "just words"),
        ("closed string containing =", "\"a = b\""),
        ("key and closed string without =", "key \"a = b\""),
        (
            "quote inside trailing comment only",
            "just words # \"unclosed in comment = 1",
        ),
    ] {
        assert_eq!(
            parse_config_layer(text),
            Err(invalid("syntax (line 1)", "expected key = value")),
            "closed/no-quote syntax control '{label}'"
        );
    }
}

// traceability: untraced - #422 R1098B-02 splitting uses the first '=' outside quotes rather than the last in both settings and keybindings (EX-422).
#[test]
fn qec_04_first_outside_equals_pins_against_last_equals() {
    // Settings: first '=' isolates known key `theme` / `tab_width` (value fails type check), whereas last '=' would produce an unknown key containing '='.
    assert_eq!(
        parse_config_layer("theme = \"Dark\" = \"Light\"\n"),
        Err(invalid(
            "theme (line 1)",
            "expected a double-quoted string without escapes"
        ))
    );
    assert_eq!(
        parse_config_layer("tab_width = 4 = 8\n"),
        Err(invalid(
            "tab_width (line 1)",
            "expected a non-negative integer in range"
        ))
    );

    // Keybindings: first '=' isolates chord `"Ctrl+K"` so duplicate-chord detection fires on `"ctrl+k"` before action parsing, whereas last '=' would fail chord quote parsing on `"Ctrl+K" = "a"`.
    let dup_with_two_outside_eq =
        "[keybindings]\n\"ctrl+k\" = \"zoom.in\"\n\"Ctrl+K\" = \"a\" = \"b\"\n";
    assert_eq!(
        parse_config_layer(dup_with_two_outside_eq),
        Err(invalid(
            "keybindings (line 3)",
            "duplicate keybinding chord \"ctrl+k\""
        ))
    );

    // Valid multiple '=' inside quoted action still splits on the single outside '='.
    let valid = "[keybindings]\n\"=\" = \"x = y = z\"\n";
    assert_eq!(
        parse_config_layer(valid).expect("quoted '=' in value must parse"),
        layer_with_keybindings(&[("=", "x = y = z")])
    );
}
