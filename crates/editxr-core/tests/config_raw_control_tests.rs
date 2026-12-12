//! B12-02-01..03: raw control-byte refusal in the bounded configuration grammar.
use editxr_core::config::{ConfigError, Theme};
use editxr_core::config_file::parse_config_layer;

fn fixture(position: usize, control: char) -> (String, &'static str) {
    match position {
        0 => (
            format!("# fixture\ntab_width = 4\ntheme = \"Light{control}PRIVATE\"\n"),
            "theme (line 3)",
        ),
        1 => (
            format!("# fixture\ntab_width = 4\nagent_binding = \"remote:PRIVATE{control}host\"\n"),
            "agent_binding (line 3)",
        ),
        2 => (
            format!("# fixture\ntab_width = 4\n[keybindings]\n\"Ctrl+PRIVATE{control}K\" = \"save\"\n"),
            "keybindings (line 4)",
        ),
        3 => (
            format!("# fixture\ntab_width = 4\n[keybindings]\n\"Ctrl+K\" = \"PRIVATE{control}action\"\n"),
            "keybindings (line 4)",
        ),
        _ => unreachable!("four supported quoted-string positions"),
    }
}

fn refusal(text: &str, expected_field: &str, control: char) {
    let error = parse_config_layer(text).expect_err("control must not yield even a partial layer");
    let ConfigError::InvalidField { field, details } = error else {
        panic!("expected named InvalidField")
    };
    assert_eq!(field, expected_field);
    assert!(
        details.contains("control"),
        "missing control class: {details:?}"
    );
    assert!(
        !details.contains("PRIVATE"),
        "diagnostic echoed supplied value"
    );
    assert!(!details.contains(control), "diagnostic echoed raw control");
}

// traceability: untraced - B12-02-01 NUL binding refusal before returning a partial layer (EX-r1083-253-rcb).
// mutant: M1 remove the raw-control guard.
#[test]
fn rcb_01_nul_binding_refuses_instead_of_returning_a_partial_layer() {
    let (text, field) = fixture(1, '\0');
    refusal(&text, field, '\0');
}

// traceability: untraced - B12-02-01 ESC cannot enter a keybinding action (EX-r1083-253-rcb).
// mutant: M2-ESC omit ESC from the refused set.
#[test]
fn rcb_01_escape_action_refuses_with_field_and_line() {
    let (text, field) = fixture(3, '\u{1b}');
    refusal(&text, field, '\u{1b}');
}

// traceability: untraced - B12-02-01/03 the complete non-linebreaking forbidden set covers each string position (EX-r1083-253-rcb).
// mutant: M2-DEL omit DEL from the refused set.
#[test]
fn rcb_01_forbidden_set_covers_settings_chords_and_actions() {
    for byte in (0u8..=8).chain(11..=31).chain([127]) {
        for position in 0..4 {
            let control = char::from(byte);
            let (text, field) = fixture(position, control);
            refusal(&text, field, control);
        }
    }
}

// traceability: untraced - B12-02-03 control diagnostics cannot echo a supplied address or terminal sequence (EX-r1083-253-rcb).
// mutant: M3 include the supplied string in the control diagnostic.
#[test]
fn rcb_03_diagnostic_names_class_without_echoing_address_or_escape() {
    let text = "# fixture\nagent_binding = \"remote:PRIVATE\u{1b}[31msecret\"\n";
    refusal(text, "agent_binding (line 2)", '\u{1b}');
}

// traceability: untraced - B12-02-02 Unicode, raw tab, quoted hash, comments and chord normalization retain their values (EX-r1083-253-rcb).
// mutants: M4-TAB reject permitted tab; M4-UNICODE reject non-ASCII values.
#[test]
fn rcb_02_unicode_tab_hash_and_normalization_remain_valid() {
    let text = "theme = \"Light\" # comment\nagent_binding = \"remote:例\t#\u{85}host\"\n[keybindings]\n\" \tCTRL+\u{212a}\t \" = \"动作\t#\u{85}save\" # comment\n";
    // E19: a remote binding is refused at load, but only AFTER the quoted value passed the raw-byte rules (tab, hash and
    // Unicode are permitted), so the refusal is the network-A2A one and not a control-byte one.
    let refused = parse_config_layer(text).unwrap_err();
    assert!(
        matches!(&refused, ConfigError::InvalidField { details, .. } if details.starts_with("network A2A is not available")),
        "{refused:?}"
    );
    let layer =
        parse_config_layer(&text.replace("agent_binding = \"remote:例\t#\u{85}host\"\n", ""))
            .expect("permitted quoted values");
    assert_eq!(layer.theme, Some(Theme::Light));
    assert_eq!(layer.keybindings.len(), 1);
    assert_eq!(
        layer.keybindings.get("ctrl+k").map(String::as_str),
        Some("动作\t#\u{85}save")
    );
}

// traceability: untraced - B12-02-01 existing LF/CRLF line-syntax refusals remain honest retained controls (EX-r1083-253-rcb).
#[test]
fn rcb_01_line_breaks_keep_existing_line_syntax_refusal() {
    // LF splits the quoted input before parse_string can see a whole string.
    // These cases already refuse on the base; they are not missing-behavior RED.
    for line_break in ["\n", "\r\n"] {
        for position in 0..4 {
            let (text, field) = fixture(position, '\n');
            let text = if line_break == "\r\n" {
                text.replace("PRIVATE\n", "PRIVATE\r\n")
                    .replace("Light\n", "Light\r\n")
            } else {
                text
            };
            let error = parse_config_layer(&text).expect_err("line break must refuse");
            let ConfigError::InvalidField {
                field: actual,
                details,
            } = error
            else {
                panic!("expected line-syntax InvalidField")
            };
            assert_eq!(
                actual,
                if position == 2 {
                    "syntax (line 4)"
                } else {
                    field
                }
            );
            assert!(!details.contains("PRIVATE"));
        }
    }
}

// traceability: untraced - B12-02-02 the no-escape grammar is unchanged (EX-r1083-253-rcb).
#[test]
fn rcb_02_unsupported_escapes_and_quotes_still_refuse() {
    for text in [
        r#"agent_binding = "remote:host\n""#,
        r"agent_binding = 'remote:host'",
        r#"agent_binding = "remote:ho"st""#,
    ] {
        assert!(matches!(
            parse_config_layer(text),
            Err(ConfigError::InvalidField { .. })
        ));
    }
}
