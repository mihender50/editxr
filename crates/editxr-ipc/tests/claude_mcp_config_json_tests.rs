//! Bounded MCP profile JSON data encoding, not a live provider or reach witness.

use editxr_ipc::claude::{ClaudeMcpProfile, ClaudeMcpProfileError};
use editxr_ipc::json::JsonValue;
use std::path::PathBuf;

fn profile() -> ClaudeMcpProfile {
    ClaudeMcpProfile {
        command: "launcher".into(),
        args: vec!["mcp".into()],
        workspace_root: PathBuf::from("workspace"),
    }
}

fn assert_keys(value: &JsonValue, expected: &[&str]) {
    let actual: Vec<_> = value
        .as_object()
        .expect("object")
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        actual, expected,
        "generated schema has exactly the declared keys"
    );
}

fn assert_profile(p: &ClaudeMcpProfile) {
    let output = p.generate_mcp_config_json().expect("explicit launcher");
    // The crate parser permits raw C0 bytes; independently pin JSON string validity.
    let mut in_string = false;
    let mut escaped = false;
    for ch in output.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            } else {
                assert!(ch >= '\u{20}', "raw control character inside JSON string");
            }
        } else if ch == '"' {
            in_string = true;
        }
    }
    assert!(!in_string && !escaped, "terminated JSON strings");
    let root = JsonValue::parse(&output).expect("valid JSON");
    assert_keys(&root, &["mcpServers"]);
    let servers = root.get("mcpServers").expect("servers");
    assert_keys(servers, &["editxr"]);
    let server = servers.get("editxr").expect("editxr");
    assert_keys(server, &["command", "args", "env"]);
    assert_eq!(
        server.get("command").and_then(JsonValue::as_str),
        Some(p.command.as_str())
    );
    let args = server
        .get("args")
        .and_then(JsonValue::as_array)
        .expect("ordered args");
    let expected: Vec<_> = p
        .args
        .iter()
        .map(|a| JsonValue::String(a.clone()))
        .collect();
    assert_eq!(
        args,
        expected.as_slice(),
        "empty elements and ordering round-trip"
    );
    let env = server.get("env").expect("env");
    assert_keys(env, &["EDITXR_WORKSPACE"]);
    let workspace = p.workspace_root.display().to_string();
    assert_eq!(
        env.get("EDITXR_WORKSPACE").and_then(JsonValue::as_str),
        Some(workspace.as_str())
    );
}

fn special_values() -> Vec<String> {
    vec![
        "quoted\"value".into(),
        r"C:\workspace\new\test".into(),
        "line\nbreak\ttab\rreturn\0nul\u{8}back\u{c}form".into(),
        (0_u8..32).map(char::from).collect(),
        "é e\u{301} 中文 👩‍💻".into(),
        " spaces ".into(),
        String::new(),
    ]
}

// traceability: untraced - CMJ-01/02 bounded profile serialization hardening; no F-020 reach or manifest change (EX-412).
#[test]
fn command_special_values_round_trip() {
    for value in special_values() {
        let mut p = profile();
        p.command = value;
        assert_profile(&p);
    }
}

// traceability: untraced - CMJ-01/02 argument encoding, not provider execution (EX-412).
#[test]
fn argument_special_values_round_trip() {
    for value in special_values() {
        let mut p = profile();
        p.args = vec!["first".into(), value, "last".into()];
        assert_profile(&p);
    }
}

// traceability: untraced - CMJ-01/02 displayed UTF-8 workspace encoding, no config writes (EX-412).
#[test]
fn workspace_special_values_round_trip() {
    for value in special_values() {
        let mut p = profile();
        p.workspace_root = PathBuf::from(value);
        assert_profile(&p);
    }
}

// traceability: untraced - CMJ-02 valid-JSON command-key injection must remain data (EX-412).
#[test]
fn command_valid_json_injection_is_data() {
    let mut p = profile();
    p.command = r#"launcher", "injected": "owned"#.into();
    assert_profile(&p);
}

// traceability: untraced - CMJ-02 valid-JSON argument injection must not add an argument (EX-412).
#[test]
fn argument_valid_json_injection_is_data() {
    let mut p = profile();
    p.args = vec![r#"first", "injected"#.into()];
    assert_profile(&p);
}

// traceability: untraced - CMJ-02 valid-JSON environment-key injection must remain workspace data (EX-412).
#[test]
fn workspace_valid_json_injection_is_data() {
    let mut p = profile();
    p.workspace_root = PathBuf::from(r#"root", "INJECTED": "owned"#);
    assert_profile(&p);
}

// traceability: untraced - CMJ-03/04 existing explicit schema/order/empty-element and pretty-layout controls (EX-412).
#[test]
fn ordinary_profile_preserves_schema_order_and_empty_elements() {
    let mut p = profile();
    p.args = vec!["first".into(), String::new(), "last".into()];
    assert_profile(&p);
    assert_eq!(profile().generate_mcp_config_json().unwrap(), "{\n  \"mcpServers\": {\n    \"editxr\": {\n      \"command\": \"launcher\",\n      \"args\": [\"mcp\"],\n      \"env\": {\n        \"EDITXR_WORKSPACE\": \"workspace\"\n      }\n    }\n  }\n}");
}

// traceability: untraced - CMJ-04 default and explicit empty args retain NoStdioLauncher (EX-412).
#[test]
fn empty_args_still_refuse_no_stdio_launcher() {
    assert_eq!(
        ClaudeMcpProfile::default_editxr("workspace").generate_mcp_config_json(),
        Err(ClaudeMcpProfileError::NoStdioLauncher)
    );
    let mut p = profile();
    p.args.clear();
    assert_eq!(
        p.generate_mcp_config_json(),
        Err(ClaudeMcpProfileError::NoStdioLauncher)
    );
}
