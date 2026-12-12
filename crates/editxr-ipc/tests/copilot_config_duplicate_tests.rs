//! Supplemental CMD-01..03 coverage for the existing in-memory merge API (EX-413).
use editxr_ipc::copilot::{ConfigMergeError, CopilotConfigManager};
use editxr_ipc::json::JsonValue;

fn merge(input: &str) -> Result<String, ConfigMergeError> {
    CopilotConfigManager::safe_merge(input, "editxr", &["mcp", "--stdio"], "/workspace")
}

fn pairs(value: &JsonValue) -> &[(String, JsonValue)] {
    match value {
        JsonValue::Object(pairs) => pairs,
        other => panic!("expected object, got {other:?}"),
    }
}

fn count(value: &JsonValue, key: &str) -> usize {
    pairs(value).iter().filter(|(name, _)| name == key).count()
}

// traceability: untraced - CMD-01 supplemental merge-boundary contract, no feature status claim (EX-413).
// Mutant M-ROOT: omit the root duplicate guard.
#[test]
fn cmd_01_decoded_root_duplicates_return_named_conflict() {
    for (input, key) in [
        (r#"{"mcpServers":{},"mcpServers":{}}"#, "mcpServers"),
        (
            r#"{"setting":true,"mcpServers":{},"setting":false}"#,
            "setting",
        ),
        (r#"{"setting":null,"setting":null}"#, "setting"),
        (r#"{"mcpServers":{},"\u006dcpServers":{}}"#, "mcpServers"),
        (r#"{"":1,"":2}"#, ""),
        (r#"{"mcpServers":false,"mcpServers":{}}"#, "mcpServers"),
    ] {
        assert_eq!(
            merge(input),
            Err(ConfigMergeError::Conflict(format!(
                "Duplicate root key: {key:?}"
            ))),
            "source: {input}"
        );
    }
}

// traceability: untraced - CMD-02 supplemental decoded server-name uniqueness (EX-413).
// Mutant M-SERVER: omit the immediate mcpServers duplicate guard.
#[test]
fn cmd_02_decoded_server_duplicates_refuse_before_update() {
    for (input, name) in [
        (r#"{"mcpServers":{"editxr":{},"editxr":{}}}"#, "editxr"),
        (
            r#"{"mcpServers":{"foreign":null,"editxr":{},"foreign":null}}"#,
            "foreign",
        ),
        (
            r#"{"mcpServers":{"editxr":{"command":"old"},"\u0065ditxr":{}}}"#,
            "editxr",
        ),
        (
            r#"{"mcpServers":{"foreign":1,"\u0066oreign":2}}"#,
            "foreign",
        ),
        (r#"{"mcpServers":{"":{},"":{}}}"#, ""),
    ] {
        assert_eq!(
            merge(input),
            Err(ConfigMergeError::Conflict(format!(
                "Duplicate server name: {name:?}"
            ))),
            "source: {input}"
        );
    }
}

// traceability: untraced - CMD-03 supplemental intentional update and opaque foreign data (EX-413).
// Mutants M-FOREIGN and M-NESTED: discard foreign values or reject their nested duplicates.
#[test]
fn cmd_03_update_preserves_unrelated_and_nested_opaque_values() {
    let input = r#"{"settings":{"flag":1,"flag":2},"enabled":false,"mcpServers":{"foreign":{"command":"foreign","env":{"X":1,"X":2}},"editxr":{"command":"old","args":["old"]}}}"#;
    let before = JsonValue::parse(input).expect("fixture parses");
    let merged =
        JsonValue::parse(&merge(input).expect("unique scoped keys merge")).expect("output");
    assert_eq!(merged.get("settings"), before.get("settings"));
    assert_eq!(merged.get("enabled"), before.get("enabled"));
    let servers = merged.get("mcpServers").expect("servers");
    assert_eq!(
        servers.get("foreign"),
        before.get("mcpServers").unwrap().get("foreign")
    );
    assert_eq!(count(&merged, "mcpServers"), 1);
    assert_eq!(count(servers, "editxr"), 1);
    assert_eq!(pairs(servers).len(), 2);
    assert_eq!(
        servers
            .get("editxr")
            .unwrap()
            .get("command")
            .and_then(JsonValue::as_str),
        Some("editxr")
    );
    assert_eq!(
        servers.get("editxr").unwrap().get("args"),
        Some(&JsonValue::Array(vec![
            JsonValue::String("mcp".into()),
            JsonValue::String("--stdio".into())
        ]))
    );
    assert_eq!(
        servers
            .get("editxr")
            .unwrap()
            .get("env")
            .unwrap()
            .get("EDITXR_WORKSPACE")
            .and_then(JsonValue::as_str),
        Some("/workspace")
    );
}

// traceability: untraced - CMD-03 supplemental exact value/order preservation and absent targets (EX-413).
// Mutants M-ARGS and M-WORKSPACE: reverse args or alter the workspace string.
#[test]
fn cmd_03_missing_targets_preserve_command_args_and_workspace() {
    let command = "tool\\bin\"雪";
    let args = ["--stdio", "quoted\"arg", "slash\\arg", "雪😀"];
    let workspace = "C:\\work\\\"雪😀\"";
    for input in [
        "{}",
        r#"{"setting":null}"#,
        r#"{"mcpServers":{}}"#,
        r#"{"mcpServers":{"foreign":null}}"#,
    ] {
        let output =
            CopilotConfigManager::safe_merge(input, command, &args, workspace).expect("merge");
        let value = JsonValue::parse(&output).expect("valid output JSON");
        let servers = value.get("mcpServers").expect("servers");
        let entry = servers.get("editxr").expect("entry");
        assert_eq!(
            entry.get("command").and_then(JsonValue::as_str),
            Some(command)
        );
        assert_eq!(
            entry.get("args"),
            Some(&JsonValue::Array(
                args.iter()
                    .map(|s| JsonValue::String((*s).into()))
                    .collect()
            ))
        );
        assert_eq!(
            entry
                .get("env")
                .unwrap()
                .get("EDITXR_WORKSPACE")
                .and_then(JsonValue::as_str),
            Some(workspace)
        );
        assert_eq!(count(&value, "mcpServers"), 1);
        assert_eq!(count(servers, "editxr"), 1);
        if input.contains("foreign") {
            assert_eq!(servers.get("foreign"), Some(&JsonValue::Null));
        }
        if input.contains("setting") {
            assert_eq!(value.get("setting"), Some(&JsonValue::Null));
        }
    }
}

// traceability: untraced - CMD-03 supplemental existing syntax/root/server type refusal categories (EX-413).
// Mutant M-CATEGORY: map malformed JSON to Conflict instead of ParseError.
#[test]
fn cmd_03_existing_refusal_categories_are_preserved() {
    for input in ["{", "{} trailing", "[]", "null", "true", "1", r#""text""#] {
        assert!(
            matches!(merge(input), Err(ConfigMergeError::ParseError(_))),
            "{input}"
        );
    }
    for input in [
        r#"{"mcpServers":null}"#,
        r#"{"mcpServers":[]}"#,
        r#"{"mcpServers":true}"#,
        r#"{"mcpServers":1}"#,
        r#"{"mcpServers":"bad"}"#,
    ] {
        assert_eq!(
            merge(input),
            Err(ConfigMergeError::Conflict(
                "Existing 'mcpServers' is not an object".into()
            ))
        );
    }
}

// traceability: untraced - CMD-03 supplemental uniqueness is per object, not a global key registry (EX-413).
// Mutant M-GLOBAL: combine root and immediate server names into one uniqueness set.
#[test]
fn cmd_03_equal_names_in_distinct_objects_are_valid() {
    let input = r#"{"editxr":17,"foreign":true,"mcpServers":{"foreign":{"foreign":1},"mcpServers":{},"editxr":{}}}"#;
    let value = JsonValue::parse(&merge(input).expect("distinct object scopes")).expect("output");
    assert_eq!(value.get("editxr"), Some(&JsonValue::Number(17.0)));
    assert_eq!(value.get("foreign"), Some(&JsonValue::Bool(true)));
    assert_eq!(
        value
            .get("mcpServers")
            .unwrap()
            .get("foreign")
            .unwrap()
            .get("foreign"),
        Some(&JsonValue::Number(1.0))
    );
}
